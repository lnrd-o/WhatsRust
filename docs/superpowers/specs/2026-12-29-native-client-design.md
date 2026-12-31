# Native Rust messaging client: design and plan

**Goal:** a Windows desktop client that links to a WhatsApp account, keeps its
session across restarts, covers everyday features, and uses far less RAM than a
WebView-based client.

**Identity:** the app is named WhatsRust (first called Ferrite). It uses a conventional two-pane
messenger layout with its own icon, palette, wallpaper and sounds. It does not
ship WhatsApp logos, artwork or sticker packs. It is unofficial.

## Approaches considered

| Approach | RAM | Verdict |
|---|---|---|
| Native UI in Slint + `whatsapp-rust` | Low, no browser engine | **Chosen** |
| Tauri + web UI | WebView2 processes remain, the cost we want to avoid | Rejected |
| egui + `whatsapp-rust` | Low, but weaker text and list styling | Rejected |

## Known constraints

- The protocol library is unofficial. Its README warns that use may violate
  Meta's terms and could lead to account suspension.
- The library lists Windows as "unqualified": it may work but is not in its
  tested matrix. The first milestone proves this before UI work goes further.
- Video calls take H.264 frames supplied by the application, so camera capture,
  encoding and decoding are our work (planned: Windows Media Foundation).
- Presence depends on each contact's privacy settings. "Online", "last seen"
  and "typing" appear only when the server sends them.

## Architecture

One process, one Cargo workspace:

- `crates/store`: SQLite for chats, messages, reactions, contacts, statuses and
  media metadata. Paged queries; no protocol or UI types.
- `crates/engine`: owns the protocol client and session database. Accepts
  `Command`s and emits `Event`s over channels. Reconnects with backoff.
- `crates/media`: disk cache with a size limit, thumbnails, voice-note
  recording and playback.
- `crates/app`: Slint UI and view models.

Data flow: network -> engine -> store -> event -> UI reloads the affected rows.
Outgoing messages are stored as pending first, then marked sent or failed.

## Memory rules

- Load messages a page at a time and virtualise lists.
- Keep only visible thumbnails decoded, in a bounded LRU cache.
- Stream media to disk; decode full images only while they are open.
- Start audio, camera and call components on demand.
- Target: under 120 MB working set when idle with a chat open. This is a target
  to be measured, not a result.

## Session and privacy

- Data lives in the user's local application data directory.
- Session keys can grant account access. Restrict the directory to the current
  user, never log keys or message bodies, and wipe local data on logout.

## Milestones

1. **Foundation:** workspace, store with tests, QR linking, session restored
   after restart.
2. **Core chat:** chat list, history, text, replies, receipts, search, unread.
3. **Presence and reactions:** online, last seen, typing, recording, reactions,
   profile panel.
4. **Media:** images, video, documents, stickers, voice notes with waveform.
5. **Status:** view, post text and media, seen state.
6. **Calls:** incoming and outgoing audio, then video and group calls.
7. **Desktop polish:** tray, notifications, light and dark themes, packaging.

## Verification

- Unit tests for store, paging, event mapping and cache eviction.
- A demo mode with invented contacts, so the UI can be run without an account.
- Manual tests against a linked account for messaging, media and calls. The
  user scans the QR code; messages go only to chats the user approves.
- RAM measured in a release build, idle and after scrolling, next to the
  official app on the same machine.
