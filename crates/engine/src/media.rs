//! Sending files, and downloading attachments into a cache of limited size.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use whatsrust_store::Kind;
use whatsapp_rust::download::{DownloadLimits, MediaType};
use whatsapp_rust::media::{
    AudioOptions, DocumentOptions, ImageOptions, VideoOptions, audio_message, document_message,
    image_message, video_message,
};
use whatsapp_rust::prelude::*;
use whatsapp_rust::protobuf::MessageField;
use whatsapp_rust::{UploadOptions, waproto};

use crate::{AnyError, convert};

/// Files are read whole before encryption, so this also bounds memory use.
const LARGEST_UPLOAD: u64 = 64 * 1024 * 1024;
pub const CACHE_LIMIT: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Outgoing {
    pub kind: Kind,
    pub bytes: Vec<u8>,
    pub file_name: String,
    pub caption: String,
    pub thumbnail: Option<Vec<u8>>,
    pub seconds: u32,
    pub waveform: Vec<u8>,
}

/// Decides how a picked file is sent, from its extension.
pub fn kind_for(path: &Path) -> Kind {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
    match extension.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "png" => Kind::Image,
        "mp4" => Kind::Video,
        "webp" => Kind::Sticker,
        _ => Kind::Document,
    }
}

pub fn read_file(path: &Path, caption: String) -> Result<Outgoing, AnyError> {
    let size = std::fs::metadata(path)?.len();
    if size > LARGEST_UPLOAD {
        return Err("Files larger than 64 MB cannot be sent yet.".into());
    }
    Ok(Outgoing {
        kind: kind_for(path),
        bytes: std::fs::read(path)?,
        file_name: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        caption,
        thumbnail: None,
        seconds: 0,
        waveform: Vec::new(),
    })
}

/// Uploads the file and builds the message that refers to it.
pub async fn upload(client: &Client, file: Outgoing) -> Result<wa::Message, AnyError> {
    let media_type = match file.kind {
        Kind::Image => MediaType::Image,
        Kind::Video => MediaType::Video,
        Kind::Voice | Kind::Audio => MediaType::Audio,
        Kind::Sticker => MediaType::Sticker,
        _ => MediaType::Document,
    };
    let png = file.bytes.starts_with(b"\x89PNG");
    let picture = match file.kind {
        Kind::Sticker => Some(sticker_details(&file.bytes)?),
        _ => None,
    };
    let sent = client.upload(file.bytes, media_type, UploadOptions::default()).await?;
    let thumbnail = file.thumbnail;

    Ok(match file.kind {
        Kind::Image => {
            let mut options = ImageOptions::default().with_caption(file.caption);
            options.jpeg_thumbnail = thumbnail;
            if png {
                options = options.with_mimetype("image/png");
            }
            image_message(sent, options)
        }
        Kind::Video => {
            let mut options = VideoOptions::default().with_caption(file.caption);
            options.jpeg_thumbnail = thumbnail;
            video_message(sent, options)
        }
        Kind::Voice | Kind::Audio => audio_message(
            sent,
            AudioOptions::default()
                .with_ptt(file.kind == Kind::Voice)
                .with_duration_seconds(file.seconds)
                .with_waveform(file.waveform),
        ),
        Kind::Sticker => {
            let mut sticker = wa::message::StickerMessage::default();
            sticker.url = Some(sent.url);
            sticker.direct_path = Some(sent.direct_path);
            sticker.media_key = Some(sent.media_key.to_vec());
            sticker.file_sha256 = Some(sent.file_sha256.to_vec());
            sticker.file_enc_sha256 = Some(sent.file_enc_sha256.to_vec());
            sticker.file_length = Some(sent.file_length);
            sticker.media_key_timestamp = Some(sent.media_key_timestamp);
            sticker.mimetype = Some("image/webp".into());
            if let Some((width, height, animated)) = picture {
                sticker.width = Some(width);
                sticker.height = Some(height);
                sticker.is_animated = Some(animated);
            }
            let mut message = waproto::whatsapp::Message::default();
            message.sticker_message = MessageField::some(sticker);
            message
        }
        _ => document_message(
            sent,
            DocumentOptions::default().with_file_name(file.file_name).with_caption(file.caption),
        ),
    })
}

/// Width, height, and whether it moves.
fn sticker_details(bytes: &[u8]) -> Result<(u32, u32, bool), AnyError> {
    let picture = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes))
        .map_err(|_| "This file is not a WebP picture, so it cannot be sent as a sticker.")?;
    let (width, height) = picture.dimensions();
    Ok((width, height, picture.is_animated()))
}

/// The sound that comes with some stickers, and the file extension it needs.
fn sound_of(media_ref: &[u8]) -> Option<(wa::message::AudioMessage, &'static str)> {
    use wa::message::sticker_message::Audio;
    let message = convert::decode(media_ref)?;
    let Some(Audio::AudioMessage(audio)) = message.sticker_message.as_option()?.audio.clone()
    else {
        return None;
    };
    let extension = match audio.mimetype.as_deref().unwrap_or_default() {
        kind if kind.starts_with("audio/mpeg") => "mp3",
        kind if kind.starts_with("audio/mp4") || kind.starts_with("audio/aac") => "m4a",
        kind if kind.contains("wav") => "wav",
        _ => "ogg",
    };
    Some((*audio, extension))
}

pub async fn sticker_sound(
    client: &Client,
    media_ref: &[u8],
) -> Result<Option<(Vec<u8>, &'static str)>, AnyError> {
    let Some((audio, extension)) = sound_of(media_ref) else { return Ok(None) };
    Ok(Some((client.download(&audio, DownloadLimits::default()).await?, extension)))
}

/// Downloads the attachment described by a stored `media_ref`.
pub async fn download(client: &Client, media_ref: &[u8]) -> Result<Vec<u8>, AnyError> {
    let message = convert::decode(media_ref).ok_or("the attachment details are damaged")?;
    let limits = DownloadLimits::default();
    let bytes = if let Some(image) = message.image_message.as_option() {
        client.download(image, limits).await?
    } else if let Some(video) = message.video_message.as_option() {
        client.download(video, limits).await?
    } else if let Some(audio) = message.audio_message.as_option() {
        client.download(audio, limits).await?
    } else if let Some(document) = message.document_message.as_option() {
        client.download(document, limits).await?
    } else if let Some(sticker) = message.sticker_message.as_option() {
        client.download(sticker, limits).await?
    } else {
        return Err("this message has no attachment".into());
    };
    Ok(bytes)
}

/// A cache name built only from safe characters. Both the ID and the file name
/// come from other people, so neither may influence the folder.
pub fn cache_name(id: &str, kind: Kind, file_name: &str) -> String {
    let safe = |text: &str, limit: usize| -> String {
        text.chars().filter(char::is_ascii_alphanumeric).take(limit).collect()
    };
    let extension = match kind {
        Kind::Image => "jpg".into(),
        Kind::Video => "mp4".into(),
        Kind::Voice | Kind::Audio => "ogg".into(),
        Kind::Sticker => "webp".into(),
        _ => {
            let extension = file_name.rsplit_once('.').map_or("", |(_, extension)| extension);
            Some(safe(extension, 8)).filter(|e| !e.is_empty()).unwrap_or_else(|| "bin".into())
        }
    };
    format!("{}.{extension}", safe(id, 64))
}

/// Deletes the least recently modified files until the cache fits `limit`.
pub fn trim_cache(folder: &Path, limit: u64) -> std::io::Result<Vec<PathBuf>> {
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let details = entry.metadata()?;
        if details.is_file() {
            files.push((details.modified()?, details.len(), entry.path()));
        }
    }
    files.sort();
    let mut total: u64 = files.iter().map(|(_, size, _)| size).sum();
    let mut removed = Vec::new();
    for (_, size, path) in files {
        if total <= limit {
            break;
        }
        std::fs::remove_file(&path)?;
        total -= size;
        removed.push(path);
    }
    Ok(removed)
}

/// Total size of the downloaded attachments.
pub fn cache_size(folder: &Path) -> std::io::Result<u64> {
    let mut total = 0;
    for entry in std::fs::read_dir(folder)? {
        let details = entry?.metadata()?;
        if details.is_file() {
            total += details.len();
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_names_cannot_leave_the_cache_folder() {
        let name = cache_name("..\\..\\evil/ID", Kind::Document, "a.p/../d f");
        assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.'), "{name}");
        assert_eq!(name.matches('.').count(), 1);
        assert_eq!(cache_name("A1", Kind::Document, "report.pdf"), "A1.pdf");
        assert_eq!(cache_name("A1", Kind::Document, "report"), "A1.bin");
        assert_eq!(cache_name("A1", Kind::Voice, "x.exe"), "A1.ogg");
    }

    #[test]
    fn a_sticker_keeps_its_sound_when_stored() {
        use wa::message::sticker_message::Audio;
        let stored = |audio| {
            let mut sticker = wa::message::StickerMessage::default();
            sticker.audio = audio;
            let mut message = wa::Message::default();
            message.sticker_message = MessageField::some(sticker);
            convert::encode(&message)
        };
        let mut audio = wa::message::AudioMessage::default();
        audio.mimetype = Some("audio/mp4".into());
        audio.seconds = Some(3);
        let (found, extension) =
            sound_of(&stored(Some(Audio::AudioMessage(Box::new(audio))))).unwrap();
        assert_eq!((found.seconds, extension), (Some(3), "m4a"));
        assert!(sound_of(&stored(None)).is_none());
    }

    #[test]
    fn only_real_webp_pictures_become_stickers() {
        let mut webp = Vec::new();
        image_webp::WebPEncoder::new(&mut webp)
            .encode(&[9; 4 * 6], 3, 2, image_webp::ColorType::Rgba8)
            .unwrap();
        assert_eq!(sticker_details(&webp).unwrap(), (3, 2, false));
        assert!(sticker_details(b"RIFF\x08\0\0\0WEBPnope").is_err());
    }

    #[test]
    fn file_kind_follows_the_extension() {
        assert_eq!(kind_for(Path::new("a.JPG")), Kind::Image);
        assert_eq!(kind_for(Path::new("a.webp")), Kind::Sticker);
        assert_eq!(kind_for(Path::new("a")), Kind::Document);
    }

    #[test]
    fn cache_drops_oldest_files_first() {
        let folder = std::env::temp_dir().join(format!("whatsrust-cache-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for (age, name) in [(30, "old"), (20, "mid"), (10, "new")] {
            let path = folder.join(name);
            std::fs::write(&path, [0; 100]).unwrap();
            let time = SystemTime::now() - std::time::Duration::from_secs(age);
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
        }
        assert_eq!(cache_size(&folder).unwrap(), 300);
        let removed = trim_cache(&folder, 250).unwrap();
        let left = std::fs::read_dir(&folder).unwrap().count();
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(removed, [folder.join("old")]);
        assert_eq!(left, 2);
    }
}
