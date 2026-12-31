# WhatsRust

A lightweight native Windows client for WhatsApp, written in Rust. It links to
your account as a companion device. There is no browser engine inside: with a
small test account it used about 40 MB of memory.

![Chat window, Lagoon theme](docs/images/chat-lagoon.png)

> **Unofficial.** WhatsRust is not affiliated with or endorsed by WhatsApp or
> Meta. Using it may violate Meta's terms and could get your account restricted
> or suspended. During testing, WhatsApp's server ended our test login once and
> we do not know why. Use a spare number.

## Download

Get the Windows `.exe` from the Releases page. It needs no installer. The file is
not code-signed, so Windows may warn you before opening it.

| Midnight | Theme settings |
|---|---|
| ![Midnight theme](docs/images/chat-midnight.png) | ![Theme settings](docs/images/themes.png) |

The screenshots show invented chats.

## Build from source

```powershell
cargo run --release -p whatsrust              # link an account by QR code
cargo run --release -p whatsrust -- --demo    # invented chats, no account
cargo run --release -p whatsrust -- --data D:\other   # keep a separate profile
```

Building needs Rust 1.95+, the Microsoft C++ Build Tools, and `cmake` on `PATH`.

## Your data

Everything is in `%LOCALAPPDATA%\WhatsRust`, including downloaded files (`media`)
and profile pictures (`pictures`). `session.db` holds the keys that keep
you signed in: anyone who copies it may be able to use your account. The
databases are not encrypted. `session.log` notes when and why WhatsApp ended a
login, without message content or phone numbers.

## Calls

One-to-one voice and video calls, with a history page that keeps calls made or
received here. The microphone can be cleaned of background noise (off, normal or
strong), and you can choose the microphone, speaker and camera.

You can record a call to an MP4 in `Videos\WhatsRust calls`. Recording never
starts by itself. **The other person is not told by the app: get their agreement
first.** In many places recording without it is illegal. Recordings are not
encrypted. While you are muted, your side is recorded as silence.

## Notifications and sounds

Closing the window keeps WhatsRust in the tray, next to the clock, so messages and
calls still reach you. Quit from the tray icon, or turn this off in Settings.
Notifications can hide the message text. Calls can be answered or declined from
the notification.

New messages and incoming calls have their own sounds, chosen in Settings. They
were made for this app. You can switch them off or use a sound file of your own.

## Names and stickers

Chats show the name from your address book, else the name the person or business
chose, else their phone number. Once a day, WhatsRust asks WhatsApp for the public
business names of up to 100 recent chats that have no name.

Stickers in the open chat are downloaded and shown by themselves. The latest
three move for a few rounds; press any other to play it. A speaker badge marks a
sticker with a sound, which plays only when you press it. Attach a `.webp` file to
send it as a sticker. Vector (Lottie) stickers are not drawn yet.

## Status

Tried on a live account: linking, history, reconnecting after a restart, and
profile pictures.

Written, not yet tried against a live account: sending, receipts, reactions,
presence and typing, sending and opening media, voice notes, viewing status
posts, voice and video calls, call recording, unlinking.

If the login ends, WhatsRust shows a new QR code by itself. Linking a different
number keeps each number's chats in a separate file.

Settings cover 12 themes, accent colour, chat backdrop, text size, read receipts,
online status, typing status and downloaded files. They are saved in `chats.db`
and apply to this computer only.

Not built yet: posting status, group calls, background blur, replying to a
specific message, sticker picker, making a sticker with a sound, changing your own name or photo,
installer.

## Layout

- `crates/store`: chat database
- `crates/engine`: network session, media transfer, calls
- `crates/audio`: microphone, speaker, noise control, voice-note files
- `crates/video`: camera, H.264 through Windows' own codecs, call recorder
- `crates/app`: Slint window

## License

[MIT](LICENSE). The libraries inside the `.exe` keep their own licenses, listed in
[THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt). The interface is made with
[Slint](https://slint.dev), used under its Royalty-free license, and the protocol
comes from [whatsapp-rust](https://github.com/oxidezap/whatsapp-rust).
