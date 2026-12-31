//! Profile pictures: looked up one at a time, and kept on disk between runs.

use std::path::{Path, PathBuf};
use std::time::Duration;

use whatsrust_store::Picture;
use tokio::sync::mpsc;
use whatsapp_rust::http::HttpRequest;
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore_binary::jid::JidExt as _;
use whatsapp_rust::{
    ProfilePictureLookup, ProfilePictureRequest, ProfilePictureTarget, ProfilePictureType,
};

use crate::{AnyError, Context, Update};

/// Changes are also announced live, so this only catches ones missed while closed.
const FRESH_FOR: i64 = 24 * 60 * 60;
/// Spreads lookups out: a burst for every chat could look like abuse.
const PAUSE: Duration = Duration::from_millis(300);
const LARGEST: usize = 2 * 1024 * 1024;

pub(crate) struct Wanted {
    pub jid: String,
    /// Look again even if the saved answer is recent.
    pub changed: bool,
}

/// Where this person's picture is kept. The name uses only safe characters.
pub fn path(folder: &Path, jid: &str) -> PathBuf {
    let name: String =
        jid.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).take(96).collect();
    folder.join(format!("{name}.jpg"))
}

pub(crate) async fn run(
    context: &Context,
    client: &Client,
    wanted: &mut mpsc::UnboundedReceiver<Wanted>,
) {
    while let Some(request) = wanted.recv().await {
        match refresh(context, client, &request).await {
            Ok(true) => tokio::time::sleep(PAUSE).await,
            Ok(false) => {}
            // Initials stay in place, so this is not worth interrupting anyone for.
            Err(error) => {
                log::warn!("profile picture lookup failed: {error}");
                tokio::time::sleep(PAUSE * 10).await;
            }
        }
    }
}

fn is_fresh(known: Option<&Picture>, on_disk: bool, now: i64) -> bool {
    known.is_some_and(|known| {
        (known.id.is_none() || on_disk) && (0..FRESH_FOR).contains(&(now - known.checked))
    })
}

/// Returns whether the server was asked.
async fn refresh(context: &Context, client: &Client, wanted: &Wanted) -> Result<bool, AnyError> {
    let jid: Jid = wanted.jid.parse()?;
    let file = path(&context.pictures, &wanted.jid);
    let known = context.store().picture(&wanted.jid)?;
    let now = whatsapp_rust::time::now_utc().as_secs();
    let on_disk = file.is_file();
    if !wanted.changed && is_fresh(known.as_ref(), on_disk, now) {
        return Ok(false);
    }

    let target = if jid.is_group() {
        ProfilePictureTarget::Group(&jid)
    } else {
        ProfilePictureTarget::Contact(&jid)
    };
    let known_id = known.and_then(|known| known.id).filter(|_| on_disk);
    let request = ProfilePictureRequest::new(target, ProfilePictureType::Preview)
        .existing_id(known_id.as_deref());
    let id = match client.pictures().lookup(request).await? {
        ProfilePictureLookup::Found(found) => {
            if !found.url.starts_with("https://") {
                return Err("the picture address is not secure".into());
            }
            let response = client.http_client().execute(HttpRequest::get(found.url)).await?;
            if response.status_code != 200 || response.body.len() > LARGEST {
                return Err(format!("unusable reply, status {}", response.status_code).into());
            }
            std::fs::write(&file, response.body)?;
            Some(found.id)
        }
        ProfilePictureLookup::Unchanged => known_id,
        _ => {
            if on_disk {
                std::fs::remove_file(&file)?;
            }
            None
        }
    };
    context.store().set_picture(&wanted.jid, &Picture { id, checked: now })?;
    context.emit(Update::PictureChanged { jid: wanted.jid.clone() });
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_names_stay_in_their_folder() {
        let folder = Path::new("pictures");
        let file = path(folder, "..\\../x:y@g.us");
        assert_eq!(file.parent(), Some(folder));
        assert_ne!(path(folder, "1@lid"), path(folder, "1@g.us"));
    }

    #[test]
    fn a_missing_file_or_old_answer_is_looked_up_again() {
        let known = |id: Option<&str>| Picture { id: id.map(Into::into), checked: 1000 };
        assert!(!is_fresh(None, false, 1000));
        assert!(is_fresh(Some(&known(Some("a"))), true, 1001));
        assert!(!is_fresh(Some(&known(Some("a"))), false, 1001));
        assert!(is_fresh(Some(&known(None)), false, 1001));
        assert!(!is_fresh(Some(&known(None)), false, 1000 + FRESH_FOR));
    }
}
