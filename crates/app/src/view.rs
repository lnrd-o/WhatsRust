//! Turns stored data into rows the UI can draw.

use std::error::Error;

use whatsrust_engine::Activity;
use whatsrust_store::{Call, ChatSummary, Delivery, Kind, Message, Reaction};
use jiff::{Timestamp, tz::TimeZone};
use slint::{Color, Image, Rgb8Pixel, SharedPixelBuffer};

use crate::{CallRow, ChatRow, MessageRow, Person};

const TINTS: [(u8, u8, u8); 6] =
    [(154, 82, 52), (62, 104, 128), (112, 88, 140), (78, 112, 82), (146, 74, 98), (120, 100, 48)];

pub fn tint(jid: &str) -> Color {
    let sum = jid.bytes().fold(0usize, |sum, byte| sum.wrapping_mul(31).wrapping_add(byte.into()));
    let (red, green, blue) = TINTS[sum % TINTS.len()];
    Color::from_rgb_u8(red, green, blue)
}

pub fn initials(name: &str) -> String {
    let letters: String = name
        .split_whitespace()
        .filter_map(|word| word.chars().find(|c| c.is_alphanumeric()))
        .take(2)
        .flat_map(char::to_uppercase)
        .collect();
    if letters.is_empty() { "#".into() } else { letters }
}

fn local(seconds: i64) -> Option<jiff::ZonedDateTime> {
    Timestamp::from_second(seconds).ok().map(|time| time.to_zoned_datetime(TimeZone::system()))
}

fn clock(seconds: i64) -> String {
    local(seconds).map(|time| time.strftime("%H:%M").to_string()).unwrap_or_default()
}

fn day(seconds: i64) -> String {
    local(seconds).map(|time| time.strftime("%A, %d %B %Y").to_string()).unwrap_or_default()
}

/// Time today, otherwise the date.
fn short_time(seconds: i64) -> String {
    let today = day(Timestamp::now().as_second());
    if day(seconds) == today {
        clock(seconds)
    } else {
        local(seconds).map(|time| time.strftime("%d/%m/%y").to_string()).unwrap_or_default()
    }
}

pub fn length(seconds: u32) -> String {
    if seconds >= 3600 {
        return format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60);
    }
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// Label for anything that is not plain text.
fn attachment(message: &Message) -> String {
    match message.kind {
        Kind::Image => "Photo".into(),
        Kind::Video => format!("Video {}", length(message.duration_secs)),
        Kind::Voice => format!("Voice note {}", length(message.duration_secs)),
        Kind::Audio => format!("Audio {}", length(message.duration_secs)),
        Kind::Document => "Open document".into(),
        Kind::Sticker => "Sticker".into(),
        Kind::Call => "Call".into(),
        Kind::Text | Kind::Deleted | Kind::Unsupported => String::new(),
    }
}

fn body(message: &Message) -> String {
    match message.kind {
        Kind::Deleted => "This message was deleted".into(),
        Kind::Unsupported => "Open your phone to see this message".into(),
        _ => message.text.clone(),
    }
}

pub fn preview(message: &Message) -> String {
    let text = body(message);
    let summary = if text.is_empty() { attachment(message) } else { text };
    let line = summary.lines().next().unwrap_or_default();
    if message.from_me { format!("You: {line}") } else { line.into() }
}

fn attachment_icon(kind: Kind) -> &'static str {
    match kind {
        Kind::Image | Kind::Sticker => "photo",
        Kind::Video | Kind::Voice | Kind::Audio => "play",
        _ => "file",
    }
}

/// The phone number behind an ID, when the ID contains one.
pub fn number(jid: &str) -> String {
    match jid.split_once('@') {
        Some(("0", _)) => String::new(),
        Some((user, "s.whatsapp.net")) => format!("+{user}"),
        Some((_, "g.us")) => "Group".into(),
        _ => String::new(),
    }
}

pub fn chat_row(
    chat: &ChatSummary,
    picture: Option<Image>,
    activity: Activity,
    online: bool,
    active: bool,
) -> ChatRow {
    let busy = activity != Activity::Idle;
    let preview = if busy {
        presence_text(activity, online, None)
    } else {
        chat.last.as_ref().map(preview).unwrap_or_default()
    };
    ChatRow {
        jid: chat.jid.as_str().into(),
        name: chat.name.as_str().into(),
        initials: initials(&chat.name).into(),
        tint: tint(&chat.jid),
        has_picture: picture.is_some(),
        picture: picture.unwrap_or_default(),
        preview: preview.into(),
        busy,
        time: chat.last.as_ref().map(|last| short_time(last.timestamp)).unwrap_or_default().into(),
        unread: chat.unread as i32,
        pinned: chat.pinned,
        muted: chat.muted,
        online,
        active,
    }
}

pub fn person(jid: &str, name: &str, picture: Option<Image>) -> Person {
    Person {
        name: name.into(),
        initials: initials(name).into(),
        tint: tint(jid),
        has_picture: picture.is_some(),
        picture: picture.unwrap_or_default(),
    }
}

pub fn call_row(call: &Call, name: &str, picture: Option<Image>) -> CallRow {
    let detail = match (call.duration_secs, call.outgoing) {
        (Some(seconds), _) => length(seconds),
        (None, true) => "No answer".into(),
        (None, false) => "Missed".into(),
    };
    let Person { name, initials, tint, picture, has_picture } = person(&call.peer, name, picture);
    // The file may have been moved or deleted since.
    let recording =
        call.recording.as_deref().filter(|path| std::path::Path::new(path).is_file());
    CallRow {
        jid: call.peer.as_str().into(),
        name,
        initials,
        tint,
        picture,
        has_picture,
        outgoing: call.outgoing,
        missed: !call.outgoing && call.duration_secs.is_none(),
        video: call.video,
        detail: detail.into(),
        time: short_time(call.started).into(),
        recording: recording.unwrap_or_default().into(),
    }
}

/// A file name such as "Marisol Vega 2026-12-31 14-05-09.mp4".
pub fn recording_name(name: &str, seconds: i64) -> String {
    let safe: String = name
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { ' ' } else { c })
        .take(60)
        .collect();
    let time = local(seconds).map(|time| time.strftime("%Y-%m-%d %H-%M-%S").to_string());
    format!("{} {}.mp4", safe.trim(), time.unwrap_or_default()).trim_start().to_owned()
}

pub fn video_image(picture: &whatsrust_video::Rgb) -> Image {
    Image::from_rgb8(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
        &picture.data,
        picture.width,
        picture.height,
    ))
}

pub fn status_row(post: &Message, name: &str, picture: Option<Image>) -> ChatRow {
    ChatRow {
        jid: post.sender.as_str().into(),
        name: name.into(),
        initials: initials(name).into(),
        tint: tint(&post.sender),
        has_picture: picture.is_some(),
        picture: picture.unwrap_or_default(),
        preview: preview(post).into(),
        time: short_time(post.timestamp).into(),
        ..Default::default()
    }
}

/// Longest text, in characters, that shares its line with the time.
const COMPACT: usize = 36;

/// A pause this long, in seconds, starts a new group of messages.
const RUN_GAP: i64 = 10 * 60;

pub fn message_row(
    message: &Message,
    previous: Option<&Message>,
    sender: &str,
    reactions: &[Reaction],
) -> MessageRow {
    let today = day(message.timestamp);
    let new_day = previous.is_none_or(|before| day(before.timestamp) != today);
    let first = new_day
        || previous.is_none_or(|before| {
            before.from_me != message.from_me
                || before.sender != message.sender
                || message.timestamp - before.timestamp > RUN_GAP
        });
    let state = match message.delivery {
        _ if !message.from_me || message.kind == Kind::Deleted => "",
        Delivery::Failed => "failed",
        Delivery::Pending => "waiting",
        Delivery::Sent => "sent",
        Delivery::Delivered => "delivered",
        Delivery::Read | Delivery::Played => "seen",
    };
    let thumbnail = message.thumbnail.as_deref().and_then(|bytes| decode_image(bytes).ok());
    let time = clock(message.timestamp);
    MessageRow {
        id: message.id.as_str().into(),
        sender: sender.into(),
        text: body(message).into(),
        time: if message.edited { format!("edited {time}") } else { time }.into(),
        mine: message.from_me,
        first,
        compact: message.kind == Kind::Text
            && reactions.is_empty()
            && message.delivery != Delivery::Failed
            && !message.text.contains('\n')
            && message.text.chars().count() <= COMPACT,
        state: state.into(),
        quote: message.quoted_text.as_deref().unwrap_or_default().into(),
        reactions: reaction_summary(reactions).into(),
        attachment: attachment(message).into(),
        attachment_icon: attachment_icon(message.kind).into(),
        has_sticker: false,
        has_sound: false,
        sticker: Image::default(),
        has_preview: thumbnail.is_some(),
        preview: thumbnail.unwrap_or_default(),
        day: if new_day { today } else { String::new() }.into(),
        faded: matches!(message.kind, Kind::Deleted | Kind::Unsupported),
    }
}

fn reaction_summary(reactions: &[Reaction]) -> String {
    let mut counts: Vec<(&str, u32)> = Vec::new();
    for reaction in reactions {
        match counts.iter_mut().find(|(emoji, _)| *emoji == reaction.emoji) {
            Some((_, count)) => *count += 1,
            None => counts.push((&reaction.emoji, 1)),
        }
    }
    counts
        .iter()
        .map(|(emoji, count)| if *count == 1 { (*emoji).into() } else { format!("{emoji} {count}") })
        .collect::<Vec<String>>()
        .join("  ")
}

pub fn presence_text(activity: Activity, online: bool, last_seen: Option<i64>) -> String {
    match (activity, online, last_seen) {
        (Activity::Typing, ..) => "Writing…".into(),
        (Activity::Recording, ..) => "Recording a voice note…".into(),
        (Activity::Idle, true, _) => "Online".into(),
        (Activity::Idle, false, Some(time)) => format!("Last online {}", short_time(time)),
        (Activity::Idle, false, None) => String::new(),
    }
}

/// Profile pictures are drawn small, so nothing larger is kept in memory.
pub fn avatar(bytes: &[u8]) -> Result<Image, Box<dyn Error>> {
    const SIDE: u32 = 128;
    let mut picture = image::load_from_memory(bytes)?;
    if picture.width().max(picture.height()) > SIDE {
        picture = picture.thumbnail(SIDE, SIDE);
    }
    Ok(to_slint(picture))
}

fn decode_image(bytes: &[u8]) -> Result<Image, Box<dyn Error>> {
    Ok(to_slint(image::load_from_memory(bytes)?))
}

fn to_slint(picture: image::DynamicImage) -> Image {
    let pixels = picture.into_rgb8();
    let (width, height) = pixels.dimensions();
    Image::from_rgb8(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
        pixels.as_raw(),
        width,
        height,
    ))
}

pub fn qr_image(code: &str) -> Result<Image, Box<dyn Error>> {
    const QUIET: usize = 4;
    let qr = qrcode::QrCode::new(code)?;
    let modules = qr.width();
    let side = modules + QUIET * 2;
    let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(side as u32, side as u32);
    let pixels = buffer.make_mut_slice();
    pixels.fill(Rgb8Pixel::new(255, 255, 255));
    for (index, color) in qr.to_colors().into_iter().enumerate() {
        if color == qrcode::Color::Dark {
            let (x, y) = (index % modules + QUIET, index / modules + QUIET);
            pixels[y * side + x] = Rgb8Pixel::new(0, 0, 0);
        }
    }
    Ok(Image::from_rgb8(buffer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_names_are_safe_file_names() {
        let name = recording_name("Ana/Bea: \"work\"?", 0);
        assert!(name.starts_with("Ana Bea   work") && name.ends_with(".mp4"), "{name}");
        assert!(!name.contains(['/', ':', '"', '?', '\\']), "{name}");
        assert!(!recording_name("", 0).starts_with(' '));
    }

    #[test]
    fn long_calls_show_hours() {
        assert_eq!(length(245), "4:05");
        assert_eq!(length(3_725), "1:02:05");
    }

    #[test]
    fn initials_handle_numbers_and_symbols() {
        assert_eq!(initials("Marisol Vega"), "MV");
        assert_eq!(initials("+1000"), "1");
        assert_eq!(initials("…"), "#");
    }

    #[test]
    fn activity_wins_over_online_and_last_seen() {
        assert_eq!(presence_text(Activity::Typing, true, Some(1)), "Writing…");
        assert_eq!(presence_text(Activity::Idle, true, Some(1)), "Online");
        assert_eq!(presence_text(Activity::Idle, false, None), "");
    }

    #[test]
    fn only_phone_numbers_are_shown_as_numbers() {
        assert_eq!(number("1000@s.whatsapp.net"), "+1000");
        assert_eq!(number("1000@lid"), "");
        assert_eq!(number("0@s.whatsapp.net"), "");
        assert_eq!(number("1000@g.us"), "Group");
    }

    #[test]
    fn messages_group_by_sender_and_time() {
        let message = |sender: &str, time| Message::text("c", "i", sender, false, time, "x");
        let first = |before: &Message, after: &Message| message_row(after, Some(before), "", &[]).first;
        let start = message("a", 1_700_000_000);
        assert!(message_row(&start, None, "", &[]).first);
        assert!(!first(&start, &message("a", 1_700_000_060)));
        assert!(first(&start, &message("b", 1_700_000_060)));
        assert!(first(&start, &message("a", 1_700_000_000 + RUN_GAP + 1)));
    }

    #[test]
    fn damaged_or_huge_pictures_are_handled() {
        assert!(avatar(b"not a picture").is_err());
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(900, 600).write_to(&mut png, image::ImageFormat::Png).unwrap();
        assert_eq!(avatar(png.get_ref()).unwrap().size().width, 128);
    }

    #[test]
    fn matching_reactions_are_counted() {
        let reaction = |sender: &str, emoji: &str| Reaction {
            message_id: "a".into(),
            sender: sender.into(),
            emoji: emoji.into(),
        };
        let all = [reaction("x", "👍"), reaction("y", "🎉"), reaction("z", "👍")];
        assert_eq!(reaction_summary(&all), "👍 2  🎉");
    }
}
