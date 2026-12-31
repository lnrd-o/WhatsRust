//! Local chat database. Knows nothing about the network protocol or the UI.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Row, params};

pub type Result<T> = rusqlite::Result<T>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum Kind {
    Text = 0,
    Image = 1,
    Video = 2,
    Voice = 3,
    Audio = 4,
    Document = 5,
    Sticker = 6,
    Call = 7,
    Deleted = 8,
    Unsupported = 9,
}

impl Kind {
    fn from_i64(value: i64) -> Self {
        match value {
            0 => Self::Text,
            1 => Self::Image,
            2 => Self::Video,
            3 => Self::Voice,
            4 => Self::Audio,
            5 => Self::Document,
            6 => Self::Sticker,
            7 => Self::Call,
            8 => Self::Deleted,
            _ => Self::Unsupported,
        }
    }
}

/// Ordered so that a later delivery state always compares greater.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(i64)]
pub enum Delivery {
    Failed = 0,
    Pending = 1,
    Sent = 2,
    Delivered = 3,
    Read = 4,
    Played = 5,
}

impl Delivery {
    fn from_i64(value: i64) -> Self {
        match value {
            0 => Self::Failed,
            1 => Self::Pending,
            2 => Self::Sent,
            3 => Self::Delivered,
            4 => Self::Read,
            _ => Self::Played,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub chat: String,
    pub id: String,
    pub sender: String,
    pub from_me: bool,
    /// Unix seconds.
    pub timestamp: i64,
    pub kind: Kind,
    pub text: String,
    pub quoted_id: Option<String>,
    pub quoted_text: Option<String>,
    pub delivery: Delivery,
    pub edited: bool,
    pub duration_secs: u32,
    /// Encoded protocol message, kept only for media so it can be downloaded later.
    pub media_ref: Option<Vec<u8>>,
    pub thumbnail: Option<Vec<u8>>,
    pub media_path: Option<String>,
}

impl Message {
    pub fn text(chat: &str, id: &str, sender: &str, from_me: bool, ts: i64, text: &str) -> Self {
        Self {
            chat: chat.into(),
            id: id.into(),
            sender: sender.into(),
            from_me,
            timestamp: ts,
            kind: Kind::Text,
            text: text.into(),
            quoted_id: None,
            quoted_text: None,
            delivery: if from_me { Delivery::Pending } else { Delivery::Delivered },
            edited: false,
            duration_secs: 0,
            media_ref: None,
            thumbnail: None,
            media_path: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatSummary {
    pub jid: String,
    pub name: String,
    pub unread: u32,
    pub pinned: bool,
    pub muted: bool,
    pub archived: bool,
    pub last: Option<Message>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reaction {
    pub message_id: String,
    pub sender: String,
    pub emoji: String,
}

/// What the server last said about someone's profile picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    /// Absent when they have none, or do not share it with this account.
    pub id: Option<String>,
    /// Unix seconds.
    pub checked: i64,
}

/// One finished or missed call.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub peer: String,
    pub outgoing: bool,
    pub video: bool,
    /// Unix seconds.
    pub started: i64,
    /// Absent when nobody answered.
    pub duration_secs: Option<u32>,
    /// Where the first part of its recording was saved.
    pub recording: Option<String>,
}

/// Position of the oldest loaded message; pass it back to fetch older ones.
#[derive(Debug, Clone, PartialEq)]
pub struct Cursor {
    pub timestamp: i64,
    pub id: String,
}

impl From<&Message> for Cursor {
    fn from(message: &Message) -> Self {
        Self { timestamp: message.timestamp, id: message.id.clone() }
    }
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS names (
    jid TEXT PRIMARY KEY,
    saved TEXT,
    push TEXT
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS chats (
    jid TEXT PRIMARY KEY,
    unread INTEGER NOT NULL DEFAULT 0,
    pinned INTEGER NOT NULL DEFAULT 0,
    muted INTEGER NOT NULL DEFAULT 0,
    archived INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS messages (
    chat TEXT NOT NULL,
    id TEXT NOT NULL,
    sender TEXT NOT NULL,
    from_me INTEGER NOT NULL,
    ts INTEGER NOT NULL,
    kind INTEGER NOT NULL,
    body TEXT NOT NULL,
    quoted_id TEXT,
    quoted_text TEXT,
    delivery INTEGER NOT NULL,
    edited INTEGER NOT NULL DEFAULT 0,
    duration INTEGER NOT NULL DEFAULT 0,
    media_ref BLOB,
    thumbnail BLOB,
    media_path TEXT,
    PRIMARY KEY (chat, id)
);
CREATE INDEX IF NOT EXISTS messages_by_time ON messages (chat, ts, id);
CREATE TABLE IF NOT EXISTS reactions (
    chat TEXT NOT NULL,
    message_id TEXT NOT NULL,
    sender TEXT NOT NULL,
    emoji TEXT NOT NULL,
    PRIMARY KEY (chat, message_id, sender)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS pictures (
    jid TEXT PRIMARY KEY,
    picture_id TEXT,
    checked INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS calls (
    id INTEGER PRIMARY KEY,
    peer TEXT NOT NULL,
    outgoing INTEGER NOT NULL,
    video INTEGER NOT NULL,
    started INTEGER NOT NULL,
    duration INTEGER,
    recording TEXT
);
PRAGMA user_version = 1;
";

const COLUMNS: &str = "chat, id, sender, from_me, ts, kind, body, quoted_id, quoted_text, \
     delivery, edited, duration, media_ref, thumbnail, media_path";

fn read_message(row: &Row<'_>) -> Result<Message> {
    Ok(Message {
        chat: row.get(0)?,
        id: row.get(1)?,
        sender: row.get(2)?,
        from_me: row.get(3)?,
        timestamp: row.get(4)?,
        kind: Kind::from_i64(row.get(5)?),
        text: row.get(6)?,
        quoted_id: row.get(7)?,
        quoted_text: row.get(8)?,
        delivery: Delivery::from_i64(row.get(9)?),
        edited: row.get(10)?,
        duration_secs: row.get(11)?,
        media_ref: row.get(12)?,
        thumbnail: row.get(13)?,
        media_path: row.get(14)?,
    })
}

pub struct Store {
    db: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(db: Connection) -> Result<Self> {
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        // Negative means KiB: keep SQLite's page cache to 2 MiB.
        db.pragma_update(None, "cache_size", -2048)?;
        db.execute_batch(SCHEMA)?;
        Ok(Self { db })
    }

    /// Runs `work` in one transaction. History sync inserts thousands of rows.
    pub fn batch<T>(&mut self, work: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        self.db.execute_batch("BEGIN IMMEDIATE")?;
        match work(self) {
            Ok(value) => {
                self.db.execute_batch("COMMIT")?;
                Ok(value)
            }
            Err(error) => {
                let _ = self.db.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    pub fn ensure_chat(&self, jid: &str) -> Result<()> {
        self.db
            .prepare_cached("INSERT OR IGNORE INTO chats (jid) VALUES (?1)")?
            .execute([jid])?;
        Ok(())
    }

    /// Inserts a message once. Returns false when it was already stored, so a
    /// redelivery never bumps the unread count or overwrites local state.
    pub fn insert_message(&self, m: &Message, count_unread: bool) -> Result<bool> {
        self.ensure_chat(&m.chat)?;
        let added = self
            .db
            .prepare_cached(&format!(
                "INSERT OR IGNORE INTO messages ({COLUMNS}) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)"
            ))?
            .execute(params![
                m.chat, m.id, m.sender, m.from_me, m.timestamp, m.kind as i64, m.text,
                m.quoted_id, m.quoted_text, m.delivery as i64, m.edited, m.duration_secs,
                m.media_ref, m.thumbnail, m.media_path,
            ])?
            == 1;
        if added && count_unread && !m.from_me {
            self.db
                .prepare_cached("UPDATE chats SET unread = unread + 1 WHERE jid = ?1")?
                .execute([&m.chat])?;
        }
        Ok(added)
    }

    pub fn message(&self, chat: &str, id: &str) -> Result<Option<Message>> {
        self.db
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM messages WHERE chat = ?1 AND id = ?2"
            ))?
            .query_row([chat, id], read_message)
            .optional()
    }

    /// One page of messages, oldest first, ending just before `before`.
    pub fn page(&self, chat: &str, before: Option<&Cursor>, limit: u32) -> Result<Vec<Message>> {
        let (ts, id) = before.map_or((i64::MAX, ""), |c| (c.timestamp, c.id.as_str()));
        let mut rows = self
            .db
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM messages WHERE chat = ?1 AND (ts, id) < (?2, ?3) \
                 ORDER BY ts DESC, id DESC LIMIT ?4"
            ))?
            .query_map(params![chat, ts, id, limit], read_message)?
            .collect::<Result<Vec<_>>>()?;
        rows.reverse();
        Ok(rows)
    }

    pub fn search(&self, query: &str, limit: u32) -> Result<Vec<Message>> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let escaped = query.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        self.db
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM messages WHERE body LIKE ?1 ESCAPE '\\' \
                 ORDER BY ts DESC LIMIT ?2"
            ))?
            .query_map(params![format!("%{escaped}%"), limit], read_message)?
            .collect()
    }

    /// Moves delivery forward only: a late "delivered" never undoes "read".
    pub fn advance_delivery(&self, chat: &str, id: &str, state: Delivery) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached(
                "UPDATE messages SET delivery = ?3 \
                 WHERE chat = ?1 AND id = ?2 AND from_me = 1 AND delivery < ?3",
            )?
            .execute(params![chat, id, state as i64])?
            == 1)
    }

    /// Marks a send as failed unless the server already accepted it.
    pub fn mark_failed(&self, chat: &str, id: &str) -> Result<bool> {
        Ok(self.db.execute(
            "UPDATE messages SET delivery = ?3 WHERE chat = ?1 AND id = ?2 AND delivery = ?4",
            params![chat, id, Delivery::Failed as i64, Delivery::Pending as i64],
        )? == 1)
    }

    /// Only the original author may edit; `sender` is checked for that reason.
    pub fn edit(&self, chat: &str, id: &str, sender: &str, text: &str) -> Result<bool> {
        Ok(self.db.execute(
            "UPDATE messages SET body = ?4, edited = 1 \
             WHERE chat = ?1 AND id = ?2 AND sender = ?3 AND kind != ?5",
            params![chat, id, sender, text, Kind::Deleted as i64],
        )? == 1)
    }

    /// Replaces the message with a tombstone and drops its content.
    pub fn revoke(&self, chat: &str, id: &str) -> Result<bool> {
        self.db.execute(
            "DELETE FROM reactions WHERE chat = ?1 AND message_id = ?2",
            [chat, id],
        )?;
        Ok(self.db.execute(
            "UPDATE messages SET kind = ?3, body = '', quoted_id = NULL, quoted_text = NULL, \
             media_ref = NULL, thumbnail = NULL, media_path = NULL WHERE chat = ?1 AND id = ?2",
            params![chat, id, Kind::Deleted as i64],
        )? == 1)
    }

    pub fn set_media_path(&self, chat: &str, id: &str, path: Option<&str>) -> Result<()> {
        self.db.execute(
            "UPDATE messages SET media_path = ?3 WHERE chat = ?1 AND id = ?2",
            params![chat, id, path],
        )?;
        Ok(())
    }

    /// Records where an uploaded attachment can be downloaded from.
    pub fn set_media_ref(&self, chat: &str, id: &str, media_ref: &[u8]) -> Result<()> {
        self.db.execute(
            "UPDATE messages SET media_ref = ?3 WHERE chat = ?1 AND id = ?2",
            params![chat, id, media_ref],
        )?;
        Ok(())
    }

    /// An empty emoji removes the sender's reaction.
    pub fn react(&self, chat: &str, id: &str, sender: &str, emoji: &str) -> Result<()> {
        if emoji.is_empty() {
            self.db.execute(
                "DELETE FROM reactions WHERE chat = ?1 AND message_id = ?2 AND sender = ?3",
                [chat, id, sender],
            )?;
        } else {
            self.db.execute(
                "INSERT INTO reactions (chat, message_id, sender, emoji) VALUES (?1,?2,?3,?4) \
                 ON CONFLICT DO UPDATE SET emoji = excluded.emoji",
                [chat, id, sender, emoji],
            )?;
        }
        Ok(())
    }

    pub fn reactions(&self, chat: &str, id: &str) -> Result<Vec<Reaction>> {
        self.db
            .prepare_cached(
                "SELECT message_id, sender, emoji FROM reactions \
                 WHERE chat = ?1 AND message_id = ?2 ORDER BY sender",
            )?
            .query_map([chat, id], |row| {
                Ok(Reaction { message_id: row.get(0)?, sender: row.get(1)?, emoji: row.get(2)? })
            })?
            .collect()
    }

    /// Name from the address book. Takes priority over the push name.
    pub fn set_saved_name(&self, jid: &str, name: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO names (jid, saved) VALUES (?1, ?2) \
             ON CONFLICT DO UPDATE SET saved = excluded.saved",
            [jid, name],
        )?;
        Ok(())
    }

    /// Name the contact chose for themself.
    pub fn set_push_name(&self, jid: &str, name: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO names (jid, push) VALUES (?1, ?2) \
             ON CONFLICT DO UPDATE SET push = excluded.push",
            [jid, name],
        )?;
        Ok(())
    }

    pub fn display_name(&self, jid: &str) -> Result<String> {
        let found: Option<Option<String>> = self
            .db
            .prepare_cached(
                "SELECT COALESCE(NULLIF(saved, ''), NULLIF(push, '')) FROM names WHERE jid = ?1",
            )?
            .query_row([jid], |row| row.get(0))
            .optional()?;
        Ok(found.flatten().unwrap_or_else(|| fallback_name(jid)))
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        self.db
            .prepare_cached("SELECT value FROM settings WHERE key = ?1")?
            .query_row([key], |row| row.get(0))
            .optional()
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) \
             ON CONFLICT DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    pub fn settings(&self) -> Result<Vec<(String, String)>> {
        self.db
            .prepare_cached("SELECT key, value FROM settings")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect()
    }

    pub fn add_call(&self, call: &Call) -> Result<()> {
        self.db
            .prepare_cached(
                "INSERT INTO calls (peer, outgoing, video, started, duration, recording) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                call.peer, call.outgoing, call.video, call.started, call.duration_secs,
                call.recording,
            ])?;
        Ok(())
    }

    /// Newest first.
    pub fn calls(&self, limit: u32) -> Result<Vec<Call>> {
        self.db
            .prepare_cached(
                "SELECT peer, outgoing, video, started, duration, recording FROM calls \
                 ORDER BY started DESC, id DESC LIMIT ?1",
            )?
            .query_map([limit], |row| {
                Ok(Call {
                    peer: row.get(0)?,
                    outgoing: row.get(1)?,
                    video: row.get(2)?,
                    started: row.get(3)?,
                    duration_secs: row.get(4)?,
                    recording: row.get(5)?,
                })
            })?
            .collect()
    }

    /// Forgets every call. Recordings stay where they are.
    pub fn clear_calls(&self) -> Result<()> {
        self.db.execute("DELETE FROM calls", [])?;
        Ok(())
    }

    pub fn picture(&self, jid: &str) -> Result<Option<Picture>> {
        self.db
            .prepare_cached("SELECT picture_id, checked FROM pictures WHERE jid = ?1")?
            .query_row([jid], |row| Ok(Picture { id: row.get(0)?, checked: row.get(1)? }))
            .optional()
    }

    pub fn set_picture(&self, jid: &str, picture: &Picture) -> Result<()> {
        self.db.execute(
            "INSERT INTO pictures (jid, picture_id, checked) VALUES (?1, ?2, ?3) \
             ON CONFLICT DO UPDATE SET picture_id = excluded.picture_id, \
             checked = excluded.checked",
            params![jid, picture.id, picture.checked],
        )?;
        Ok(())
    }

    pub fn mark_read(&self, chat: &str) -> Result<()> {
        self.db.execute("UPDATE chats SET unread = 0 WHERE jid = ?1", [chat])?;
        Ok(())
    }

    /// Takes the count the phone reported during history sync.
    pub fn set_unread(&self, chat: &str, count: u32) -> Result<()> {
        self.db.execute("UPDATE chats SET unread = ?2 WHERE jid = ?1", params![chat, count])?;
        Ok(())
    }

    pub fn set_flags(&self, chat: &str, pinned: bool, muted: bool, archived: bool) -> Result<()> {
        self.ensure_chat(chat)?;
        self.db.execute(
            "UPDATE chats SET pinned = ?2, muted = ?3, archived = ?4 WHERE jid = ?1",
            params![chat, pinned, muted, archived],
        )?;
        Ok(())
    }

    /// Chats with pinned ones first, then most recent activity.
    pub fn chats(&self) -> Result<Vec<ChatSummary>> {
        let rows = self
            .db
            .prepare_cached(
                "SELECT jid, unread, pinned, muted, archived FROM chats \
                 WHERE jid != 'status@broadcast'",
            )?
            .query_map([], |row| {
                Ok(ChatSummary {
                    jid: row.get(0)?,
                    name: String::new(),
                    unread: row.get(1)?,
                    pinned: row.get(2)?,
                    muted: row.get(3)?,
                    archived: row.get(4)?,
                    last: None,
                })
            })?
            .collect::<Result<Vec<_>>>()?;
        let mut chats = Vec::with_capacity(rows.len());
        for mut chat in rows {
            chat.name = self.display_name(&chat.jid)?;
            chat.last = self.page(&chat.jid, None, 1)?.pop();
            chats.push(chat);
        }
        chats.sort_by_key(|c| {
            std::cmp::Reverse((c.pinned, c.last.as_ref().map_or(0, |m| m.timestamp)))
        });
        Ok(chats)
    }

    /// Status posts newer than `since`, grouped by author and oldest first.
    pub fn statuses(&self, since: i64) -> Result<Vec<Message>> {
        self.db
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM messages \
                 WHERE chat = 'status@broadcast' AND ts > ?1 AND kind != ?2 ORDER BY sender, ts"
            ))?
            .query_map(params![since, Kind::Deleted as i64], read_message)?
            .collect()
    }
}

/// Phone-number identities read as a number; anything else shows its user part.
fn fallback_name(jid: &str) -> String {
    match jid.split_once('@') {
        // The service's own announcements account.
        Some(("0", "s.whatsapp.net")) => "WhatsApp".into(),
        Some((user, "s.whatsapp.net")) => format!("+{user}"),
        Some((user, _)) => user.to_owned(),
        None => jid.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANA: &str = "10000000001@s.whatsapp.net";
    const ME: &str = "10000000009@s.whatsapp.net";

    #[test]
    fn calls_are_listed_newest_first_until_cleared() {
        let store = Store::in_memory().unwrap();
        let missed = Call {
            peer: ANA.into(),
            outgoing: false,
            video: false,
            started: 10,
            duration_secs: None,
            recording: None,
        };
        let answered = Call {
            outgoing: true,
            video: true,
            started: 20,
            duration_secs: Some(65),
            recording: Some("a.mp4".into()),
            ..missed.clone()
        };
        store.add_call(&answered).unwrap();
        store.add_call(&missed).unwrap();
        assert_eq!(store.calls(9).unwrap(), [answered.clone(), missed]);
        assert_eq!(store.calls(1).unwrap(), [answered]);
        store.clear_calls().unwrap();
        assert!(store.calls(9).unwrap().is_empty());
    }

    fn incoming(id: &str, ts: i64) -> Message {
        Message::text(ANA, id, ANA, false, ts, id)
    }

    fn outgoing(id: &str, ts: i64) -> Message {
        Message::text(ANA, id, ME, true, ts, id)
    }

    #[test]
    fn redelivery_is_ignored_and_not_counted() {
        let s = Store::in_memory().unwrap();
        assert!(s.insert_message(&incoming("a", 1), true).unwrap());
        assert!(!s.insert_message(&incoming("a", 1), true).unwrap());
        assert_eq!(s.chats().unwrap()[0].unread, 1);
        s.mark_read(ANA).unwrap();
        assert_eq!(s.chats().unwrap()[0].unread, 0);
    }

    #[test]
    fn paging_covers_equal_timestamps_without_gaps_or_repeats() {
        let s = Store::in_memory().unwrap();
        for i in 0..25 {
            s.insert_message(&incoming(&format!("m{i:02}"), i / 10), false).unwrap();
        }
        let mut seen = Vec::new();
        let mut cursor = None;
        loop {
            let page = s.page(ANA, cursor.as_ref(), 7).unwrap();
            let Some(first) = page.first() else { break };
            cursor = Some(Cursor::from(first));
            seen.splice(0..0, page.into_iter().map(|m| m.id));
        }
        let expected: Vec<_> = (0..25).map(|i| format!("m{i:02}")).collect();
        assert_eq!(seen, expected);
    }

    #[test]
    fn delivery_never_goes_backwards() {
        let s = Store::in_memory().unwrap();
        s.insert_message(&outgoing("a", 1), false).unwrap();
        assert!(s.advance_delivery(ANA, "a", Delivery::Read).unwrap());
        assert!(!s.advance_delivery(ANA, "a", Delivery::Delivered).unwrap());
        assert!(!s.mark_failed(ANA, "a").unwrap());
        assert_eq!(s.message(ANA, "a").unwrap().unwrap().delivery, Delivery::Read);
    }

    #[test]
    fn failed_send_can_later_succeed() {
        let s = Store::in_memory().unwrap();
        s.insert_message(&outgoing("a", 1), false).unwrap();
        assert!(s.mark_failed(ANA, "a").unwrap());
        assert!(s.advance_delivery(ANA, "a", Delivery::Sent).unwrap());
    }

    #[test]
    fn reactions_replace_and_clear() {
        let s = Store::in_memory().unwrap();
        s.react(ANA, "a", ME, "👍").unwrap();
        s.react(ANA, "a", ME, "🎉").unwrap();
        let all = s.reactions(ANA, "a").unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].emoji, "🎉");
        s.react(ANA, "a", ME, "").unwrap();
        assert!(s.reactions(ANA, "a").unwrap().is_empty());
    }

    #[test]
    fn revoke_drops_content_and_blocks_edits() {
        let s = Store::in_memory().unwrap();
        s.insert_message(&incoming("a", 1), false).unwrap();
        assert!(!s.edit(ANA, "a", ME, "forged").unwrap());
        assert!(s.edit(ANA, "a", ANA, "fixed").unwrap());
        s.revoke(ANA, "a").unwrap();
        assert!(!s.edit(ANA, "a", ANA, "again").unwrap());
        let m = s.message(ANA, "a").unwrap().unwrap();
        assert_eq!((m.kind, m.text.as_str()), (Kind::Deleted, ""));
    }

    #[test]
    fn saved_name_beats_push_name_beats_number() {
        let s = Store::in_memory().unwrap();
        assert_eq!(s.display_name(ANA).unwrap(), "+10000000001");
        s.set_push_name(ANA, "ana!").unwrap();
        assert_eq!(s.display_name(ANA).unwrap(), "ana!");
        s.set_saved_name(ANA, "Ana").unwrap();
        s.set_push_name(ANA, "ana2").unwrap();
        assert_eq!(s.display_name(ANA).unwrap(), "Ana");
    }

    #[test]
    fn the_service_account_is_named() {
        let s = Store::in_memory().unwrap();
        assert_eq!(s.display_name("0@s.whatsapp.net").unwrap(), "WhatsApp");
    }

    #[test]
    fn settings_and_pictures_are_replaced() {
        let s = Store::in_memory().unwrap();
        assert_eq!(s.setting("theme").unwrap(), None);
        s.set_setting("theme", "dark").unwrap();
        s.set_setting("theme", "light").unwrap();
        assert_eq!(s.setting("theme").unwrap().as_deref(), Some("light"));

        assert_eq!(s.picture(ANA).unwrap(), None);
        s.set_picture(ANA, &Picture { id: Some("7".into()), checked: 1 }).unwrap();
        let gone = Picture { id: None, checked: 2 };
        s.set_picture(ANA, &gone).unwrap();
        assert_eq!(s.picture(ANA).unwrap(), Some(gone));
    }

    #[test]
    fn pinned_chats_sort_first_and_status_is_separate() {
        let s = Store::in_memory().unwrap();
        s.insert_message(&incoming("old", 1), false).unwrap();
        s.insert_message(&Message::text("g@g.us", "new", ANA, false, 9, "hi"), false).unwrap();
        s.insert_message(&Message::text("status@broadcast", "st", ANA, false, 9, "x"), false)
            .unwrap();
        s.set_flags(ANA, true, false, false).unwrap();
        let order: Vec<_> = s.chats().unwrap().into_iter().map(|c| c.jid).collect();
        assert_eq!(order, [ANA, "g@g.us"]);
        assert_eq!(s.statuses(5).unwrap().len(), 1);
        assert!(s.statuses(9).unwrap().is_empty());
    }

    #[test]
    fn search_treats_wildcards_literally() {
        let s = Store::in_memory().unwrap();
        s.insert_message(&Message::text(ANA, "a", ANA, false, 1, "100% sure"), false).unwrap();
        s.insert_message(&Message::text(ANA, "b", ANA, false, 2, "1000 sure"), false).unwrap();
        assert_eq!(s.search("100%", 10).unwrap().len(), 1);
        assert!(s.search("  ", 10).unwrap().is_empty());
    }

    #[test]
    fn failed_batch_rolls_back() {
        let mut s = Store::in_memory().unwrap();
        let result: Result<()> = s.batch(|s| {
            s.insert_message(&incoming("a", 1), true)?;
            Err(rusqlite::Error::InvalidQuery)
        });
        assert!(result.is_err());
        assert!(s.message(ANA, "a").unwrap().is_none());
    }

    #[test]
    fn data_survives_reopen() {
        let path = std::env::temp_dir().join(format!("whatsrust-store-{}.db", std::process::id()));
        Store::open(&path).unwrap().insert_message(&incoming("a", 1), true).unwrap();
        let found = Store::open(&path).unwrap().message(ANA, "a").unwrap();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
        assert_eq!(found.unwrap().text, "a");
    }
}
