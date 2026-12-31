//! Finds out what people are called. WhatsApp knows each person by a phone
//! number and by a private ID, and names may arrive under either one.

use std::collections::HashMap;
use std::sync::Arc;

use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::store::traits::ProtocolStore;

use crate::{AnyError, Context, Update};

/// Business names are asked for at most this often, in seconds.
const PAUSE: i64 = 24 * 60 * 60;
/// Most recent chats that are asked about at once.
const MOST: usize = 100;
const ASKED: &str = "names_asked";

pub fn is_pair(lid: &str, pn: &str) -> bool {
    lid.ends_with("@lid") && pn.ends_with("@s.whatsapp.net")
}

/// Accepts the two IDs in either order.
pub fn same_person(context: &Context, one: &str, other: &str) {
    let (lid, pn) = if is_pair(one, other) { (one, other) } else { (other, one) };
    if is_pair(lid, pn) {
        let saved = context.store().set_alias(lid, pn);
        context.check("contact number", saved);
    }
}

/// Copies the pairs of IDs that the session has collected.
pub async fn learn_ids(context: &Context, session: &(impl ProtocolStore + ?Sized)) {
    let pairs = match session.get_all_lid_mappings().await {
        Ok(pairs) => pairs,
        Err(error) => return log::warn!("contact numbers were unreadable: {error}"),
    };
    let mut store = context.store();
    let saved = store.batch(|store| {
        for pair in &pairs {
            let lid = format!("{}@lid", pair.lid);
            store.set_alias(&lid, &format!("{}@s.whatsapp.net", pair.phone_number))?;
        }
        Ok(())
    });
    drop(store);
    context.check("contact numbers", saved);
}

pub async fn refresh(context: &Context, client: &Arc<Client>) {
    learn_ids(context, &*client.persistence_manager().backend()).await;
    context.emit(Update::ChatsChanged);
    let (context, client) = (context.clone(), client.clone());
    // New messages must not wait for the answer.
    tokio::spawn(async move {
        match ask_businesses(&context, &client).await {
            Ok(true) => context.emit(Update::ChatsChanged),
            Ok(false) => {}
            // The phone number stays in place, so nobody needs to be told.
            Err(error) => log::warn!("business names: {error}"),
        }
    });
}

/// Businesses register a public name. One request covers everyone without one.
async fn ask_businesses(context: &Context, client: &Client) -> Result<bool, AnyError> {
    let now = whatsapp_rust::time::now_utc().as_secs();
    let nameless = {
        let store = context.store();
        let last = store.setting(ASKED)?.and_then(|time| time.parse::<i64>().ok());
        if last.is_some_and(|last| (0..PAUSE).contains(&(now - last))) {
            return Ok(false);
        }
        let nameless = store.nameless_chats(MOST)?;
        if nameless.is_empty() {
            return Ok(false);
        }
        store.set_setting(ASKED, &now.to_string())?;
        nameless
    };
    let people: Vec<Jid> = nameless.iter().filter_map(|jid| jid.parse().ok()).collect();
    let found: HashMap<Jid, _> = client.contacts().get_user_info(&people).await?;
    let store = context.store();
    let mut any = false;
    for (jid, info) in &found {
        let name = info.verified_name.as_ref().and_then(|it| it.name.as_deref());
        if let Some(name) = name.filter(|name| !name.is_empty()) {
            store.set_push_name_if_missing(&jid.to_non_ad_string(), name)?;
            any = true;
        }
    }
    Ok(any)
}
