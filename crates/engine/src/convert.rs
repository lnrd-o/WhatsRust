//! Turns protocol messages into changes to the local store.

use whatsrust_store::{Delivery, Kind, Message};
use whatsapp_rust::prelude::*;

/// Where a message sits, independent of whether it arrived live or in history.
#[derive(Debug, Clone)]
pub struct Envelope {
    pub chat: String,
    pub id: String,
    pub sender: String,
    pub from_me: bool,
    pub timestamp: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Add(Box<Message>),
    React { target: String, emoji: String },
    Edit { target: String, text: String },
    Revoke { target: String },
}

/// Returns `None` for protocol traffic that has nothing to show.
pub fn change_from(envelope: &Envelope, raw: &wa::Message) -> Option<Change> {
    let body = raw.get_base_message();

    if let Some(reaction) = body.reaction_message.as_option() {
        let target = reaction.key.as_option()?.id.clone()?;
        return Some(Change::React { target, emoji: reaction.text.clone().unwrap_or_default() });
    }

    if let Some(protocol) = body.protocol_message.as_option() {
        use wa::message::protocol_message::Type;
        let target = protocol.key.as_option().and_then(|key| key.id.clone());
        return match protocol.r#type {
            Some(Type::Revoke) => Some(Change::Revoke { target: target? }),
            Some(Type::MessageEdit) => {
                let edited = protocol.edited_message.as_option()?.get_base_message();
                let text = edited.text_content().or_else(|| edited.get_caption())?;
                Some(Change::Edit { target: target?, text: text.to_owned() })
            }
            _ => None,
        };
    }

    let mut message = Message::text(
        &envelope.chat,
        &envelope.id,
        &envelope.sender,
        envelope.from_me,
        envelope.timestamp,
        "",
    );
    if envelope.from_me {
        // The server has already accepted anything it echoes back to us.
        message.delivery = Delivery::Sent;
    }

    let context;
    if let Some(image) = body.image_message.as_option() {
        message.kind = Kind::Image;
        message.text = image.caption.clone().unwrap_or_default();
        message.thumbnail = image.jpeg_thumbnail.clone();
        context = image.context_info.as_option();
    } else if let Some(video) = body.video_message.as_option() {
        message.kind = Kind::Video;
        message.text = video.caption.clone().unwrap_or_default();
        message.thumbnail = video.jpeg_thumbnail.clone();
        message.duration_secs = video.seconds.unwrap_or_default();
        context = video.context_info.as_option();
    } else if let Some(audio) = body.audio_message.as_option() {
        message.kind = if audio.ptt == Some(true) { Kind::Voice } else { Kind::Audio };
        message.duration_secs = audio.seconds.unwrap_or_default();
        context = audio.context_info.as_option();
    } else if let Some(document) = body.document_message.as_option() {
        message.kind = Kind::Document;
        message.text = document
            .file_name
            .clone()
            .or_else(|| document.title.clone())
            .unwrap_or_default();
        message.thumbnail = document.jpeg_thumbnail.clone();
        context = document.context_info.as_option();
    } else if let Some(sticker) = body.sticker_message.as_option() {
        message.kind = Kind::Sticker;
        context = sticker.context_info.as_option();
    } else if let Some(text) = body.text_content() {
        message.text = text.to_owned();
        context = body
            .extended_text_message
            .as_option()
            .and_then(|extended| extended.context_info.as_option());
    } else if body.sender_key_distribution_message.as_option().is_some() {
        // Group key exchange that carried no user content.
        return None;
    } else {
        message.kind = Kind::Unsupported;
        context = None;
    }

    if let Some(context) = context {
        message.quoted_id = context.stanza_id.clone();
        message.quoted_text = context.quoted_message.as_option().map(|quoted| {
            let quoted = quoted.get_base_message();
            quoted
                .text_content()
                .or_else(|| quoted.get_caption())
                .unwrap_or_default()
                .to_owned()
        });
    }
    if matches!(
        message.kind,
        Kind::Image | Kind::Video | Kind::Voice | Kind::Audio | Kind::Document | Kind::Sticker
    ) {
        message.media_ref = Some(encode(body));
    }
    Some(Change::Add(Box::new(message)))
}

pub fn encode(message: &wa::Message) -> Vec<u8> {
    let mut bytes = Vec::new();
    whatsapp_rust::waproto::codec::message_encode_into(message, &mut bytes);
    bytes
}

pub fn decode(bytes: &[u8]) -> Option<wa::Message> {
    whatsapp_rust::waproto::codec::message_decode(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use whatsapp_rust::protobuf::MessageField;

    fn envelope() -> Envelope {
        Envelope {
            chat: "10000000001@s.whatsapp.net".into(),
            id: "A1".into(),
            sender: "10000000001@s.whatsapp.net".into(),
            from_me: false,
            timestamp: 100,
        }
    }

    fn key(id: &str) -> MessageField<wa::MessageKey> {
        let mut key = wa::MessageKey::default();
        key.id = Some(id.into());
        MessageField::some(key)
    }

    #[test]
    fn plain_text_becomes_a_message() {
        let Some(Change::Add(m)) = change_from(&envelope(), &wa::Message::text("hello")) else {
            panic!("expected a message");
        };
        assert_eq!((m.kind, m.text.as_str(), m.timestamp), (Kind::Text, "hello", 100));
        assert!(m.media_ref.is_none());
    }

    #[test]
    fn voice_note_keeps_a_decodable_media_reference() {
        let mut audio = wa::message::AudioMessage::default();
        audio.ptt = Some(true);
        audio.seconds = Some(7);
        let mut raw = wa::Message::default();
        raw.audio_message = MessageField::some(audio);

        let Some(Change::Add(m)) = change_from(&envelope(), &raw) else {
            panic!("expected a message");
        };
        assert_eq!((m.kind, m.duration_secs), (Kind::Voice, 7));
        let restored = decode(&m.media_ref.unwrap()).unwrap();
        assert_eq!(restored.audio_message.as_option().unwrap().seconds, Some(7));
    }

    #[test]
    fn empty_reaction_is_a_removal_not_a_message() {
        let mut reaction = wa::message::ReactionMessage::default();
        reaction.key = key("T1");
        let mut raw = wa::Message::default();
        raw.reaction_message = MessageField::some(reaction);
        assert_eq!(
            change_from(&envelope(), &raw),
            Some(Change::React { target: "T1".into(), emoji: String::new() })
        );
    }

    #[test]
    fn revoke_targets_the_original_message() {
        let mut protocol = wa::message::ProtocolMessage::default();
        protocol.key = key("T1");
        protocol.r#type = Some(wa::message::protocol_message::Type::Revoke);
        let mut raw = wa::Message::default();
        raw.protocol_message = MessageField::some(protocol);
        assert_eq!(
            change_from(&envelope(), &raw),
            Some(Change::Revoke { target: "T1".into() })
        );
    }
}
