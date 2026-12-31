//! Keeps one session running. When the phone removes this device, the old
//! sign-in is erased and linking starts again with a new code.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use whatsrust_store::Store;
use tokio::sync::mpsc;
use whatsapp_rust::DeregistrationOutcome;
use whatsapp_rust::bot::EventDelivery;
use whatsapp_rust::prelude::*;
use whatsapp_rust::store::SqliteDatabase;
use whatsapp_rust::wacore::types::events::{ConnectFailureReason, EventHandler};

use crate::{AnyError, Command, Context, Update, handle_event, pictures, run_commands};

pub(crate) const DEVICE: i32 = 1;
/// How long a session must last before a repeated unlink counts as a new event.
const SETTLED: Duration = Duration::from_secs(120);
const LONGEST_WAIT: Duration = Duration::from_secs(60);

const RUNNING: u8 = 0;
const UNLINKED: u8 = 1;
const LOCKED: u8 = 2;
const REPLACED: u8 = 3;
/// Nobody scanned any of the codes, and the library shut the session down.
const EXPIRED: u8 = 4;

/// Remembers why the session ended. The bus calls this before the run loop
/// returns, unlike the queued handler, which could still be behind.
struct Ending {
    reason: AtomicU8,
    log: PathBuf,
}

impl Ending {
    /// Keeps the server's reason, which it states only once. No IDs or content.
    fn note(&self, what: &str) {
        let now = whatsapp_rust::time::now_utc();
        let saved = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
            .and_then(|mut file| writeln!(file, "{} {what}", now.as_secs()));
        if let Err(error) = saved {
            log::error!("could not write the session log: {error}");
        }
    }
}

impl EventHandler for Ending {
    fn handle_event(&self, event: Arc<Event>) {
        match &*event {
            Event::LoggedOut(info) => self.note(&format!(
                "logged out: reason {:?}, {}",
                info.reason,
                if info.on_connect { "refused while connecting" } else { "removed while online" },
            )),
            Event::ReachoutTimelockUpdate(update) => self.note(&format!(
                "account restriction: active {:?}, type {:?}",
                update.state.is_active, update.state.enforcement_type,
            )),
            Event::StreamReplaced(_) => self.note("replaced by another copy of this sign-in"),
            _ => {}
        }
        let ending = match &*event {
            Event::LoggedOut(info) if info.reason == ConnectFailureReason::AccountLocked => LOCKED,
            Event::LoggedOut(_) => UNLINKED,
            Event::StreamReplaced(_) => REPLACED,
            Event::PairingQrCodesExhausted(_) => EXPIRED,
            _ => return,
        };
        self.reason.store(ending, Ordering::SeqCst);
    }
}

pub(crate) async fn build(context: &Context, database: &SqliteDatabase) -> Result<Bot, AnyError> {
    let context = context.clone();
    Ok(Bot::builder()
        .with_backend(database.store(DEVICE))
        // Edits and reactions must be applied after the message they refer to.
        .with_event_delivery(EventDelivery::Ordered { capacity: 4096 })
        .on_event(move |event, client| {
            let context = context.clone();
            async move { handle_event(&context, &event, &client).await }
        })
        .build()
        .await?)
}

/// Runs until the UI goes away.
pub(crate) async fn supervise(
    context: Context,
    database: SqliteDatabase,
    first: Bot,
    mut commands: mpsc::UnboundedReceiver<Command>,
    mut wanted: mpsc::UnboundedReceiver<pictures::Wanted>,
) {
    let mut next = Some(first);
    let mut wait = Duration::from_secs(1);
    loop {
        let bot = match next.take() {
            Some(bot) => bot,
            None => match build(&context, &database).await {
                Ok(bot) => bot,
                Err(error) => {
                    log::error!("could not start a session: {error}");
                    context.emit(Update::Failed("Could not start linking. Trying again.".into()));
                    tokio::time::sleep(LONGEST_WAIT).await;
                    continue;
                }
            },
        };
        let started = tokio::time::Instant::now();
        let client = bot.client();
        let ending = Arc::new(Ending {
            reason: AtomicU8::new(RUNNING),
            log: context.data.join("session.log"),
        });
        let subscription = client.subscribe_handler(ending.clone());
        let mut running = std::pin::pin!(bot.run());

        tokio::select! {
            _ = &mut running => {}
            asked = run_commands(&context, &client, &mut commands) => {
                if !asked {
                    let report = client.shutdown().await;
                    log::debug!("closed: {report:?}");
                    return;
                }
                let (report, _) = tokio::join!(client.logout(), &mut running);
                ending.reason.store(UNLINKED, Ordering::SeqCst);
                if !matches!(report.deregistration, DeregistrationOutcome::Confirmed) {
                    context.emit(Update::Failed(
                        "Your phone was not told. Remove WhatsRust under Linked devices there.".into(),
                    ));
                }
            }
            () = pictures::run(&context, &client, &mut wanted) => return,
        }

        let report = client.shutdown().await;
        log::debug!("session ended: {report:?}");
        drop(subscription);
        // Late writes from the old session must not land in the new one.
        let released = client.store_release();
        drop(client);
        if tokio::time::timeout(Duration::from_secs(5), released.wait()).await.is_err() {
            log::warn!("the old session is still holding its storage");
        }

        match ending.reason.load(Ordering::SeqCst) {
            UNLINKED => {}
            EXPIRED => {
                context.emit(Update::LinkCodesExpired);
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            LOCKED => context.emit(Update::Failed(
                "Your account is locked. Open WhatsApp on your phone to see why.".into(),
            )),
            other => {
                context.emit(Update::Stopped(if other == REPLACED {
                    "WhatsRust is running somewhere else with this sign-in. Close it, then restart."
                        .into()
                } else {
                    "The server closed the session. Restart WhatsRust to try again.".into()
                }));
                // The saved sign-in may still be good, so leave it alone.
                while commands.recv().await.is_some() {}
                return;
            }
        }

        context.calls.reset(&context);
        context.emit(Update::LoggedOut);
        if let Err(error) = database.reset_device(DEVICE).await {
            log::error!("could not erase the old sign-in: {error}");
            context.emit(Update::Stopped("Could not erase the old sign-in. Restart WhatsRust.".into()));
            while commands.recv().await.is_some() {}
            return;
        }
        // Never hammer a server that keeps refusing.
        wait = if started.elapsed() > SETTLED {
            Duration::from_secs(1)
        } else {
            (wait * 2).min(LONGEST_WAIT)
        };
        tokio::time::sleep(wait).await;
    }
}

/// Keeps each account's chats apart: linking a different number puts the
/// previous number's chats aside, and brings back that number's own if it was
/// used here before. Returns whether the chats changed.
pub(crate) fn use_account(context: &Context, id: &Jid) -> Result<bool, AnyError> {
    let id = id.to_non_ad_string();
    let mut store = context.store.lock().unwrap_or_else(PoisonError::into_inner);
    switch_account(&mut store, &context.data, id.split('@').next().unwrap_or_default())
}

fn switch_account(store: &mut Store, folder: &Path, number: &str) -> Result<bool, AnyError> {
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("the account number is not usable".into());
    }
    let previous = store.setting("account")?;
    let Some(previous) = previous.filter(|previous| previous != number) else {
        store.set_setting("account", number)?;
        return Ok(false);
    };
    let settings = store.settings()?;
    let current = folder.join("chats.db");
    let aside = |number: &str| folder.join(format!("chats-{number}.db"));

    // Closes the file, which Windows requires before renaming it.
    *store = Store::in_memory()?;
    let moved = std::fs::rename(&current, aside(&previous)).and_then(|()| {
        let own = aside(number);
        if own.exists() { std::fs::rename(own, &current) } else { Ok(()) }
    });
    *store = Store::open(&current)?;
    moved?;
    for (key, value) in settings {
        store.set_setting(&key, &value)?;
    }
    store.set_setting("account", number)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use whatsrust_store::Message;

    #[test]
    fn each_account_keeps_its_own_chats() {
        let folder = std::env::temp_dir().join(format!("whatsrust-accounts-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut store = Store::open(&folder.join("chats.db")).unwrap();
        store.set_setting("theme", "lagoon").unwrap();

        assert!(!switch_account(&mut store, &folder, "100").unwrap());
        store.insert_message(&Message::text("a@g.us", "1", "x", false, 1, "hi"), false).unwrap();
        assert!(!switch_account(&mut store, &folder, "100").unwrap());
        assert_eq!(store.chats().unwrap().len(), 1);

        assert!(switch_account(&mut store, &folder, "200").unwrap());
        assert!(store.chats().unwrap().is_empty());
        assert_eq!(store.setting("theme").unwrap().as_deref(), Some("lagoon"));

        assert!(switch_account(&mut store, &folder, "100").unwrap());
        assert_eq!(store.chats().unwrap().len(), 1);
        assert!(switch_account(&mut store, &folder, "../x").is_err());

        drop(store);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Resetting must leave a sign-in that is unlinked and has new keys.
    #[tokio::test]
    async fn resetting_makes_a_fresh_sign_in() {
        let folder = std::env::temp_dir().join(format!("whatsrust-reset-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("session.db");
        let database = open(&path).await.unwrap();
        let old = Bot::builder().with_backend(database.store(DEVICE)).build().await.unwrap();
        let key = |bot: &Bot| {
            let device = bot.client().persistence_manager().get_device_snapshot();
            (device.pn.is_some(), device.identity_key.public_key.serialize().to_vec())
        };
        let before = key(&old);
        drop(old);
        database.reset_device(DEVICE).await.unwrap();
        let new = Bot::builder().with_backend(database.store(DEVICE)).build().await.unwrap();
        let after = key(&new);
        assert!(!after.0);
        assert_ne!(before.1, after.1);
        drop((new, database));
        // The pool may close a moment later; the temp folder is cleaned up by Windows then.
        let _ = std::fs::remove_dir_all(&folder);
    }
}

pub(crate) async fn open(path: &Path) -> Result<SqliteDatabase, AnyError> {
    Ok(SqliteStore::open(&path.to_string_lossy()).await?.database())
}
