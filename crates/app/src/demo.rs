//! Invented chats for running the UI without an account (`whatsrust --demo`).

use whatsrust_store::{Call, Delivery, Kind, Message, Result, Store};
use slint::{Image, Rgb8Pixel, SharedPixelBuffer};

use crate::{MainWindow, view};

/// Generated landscapes that stand in for profile pictures.
pub fn pictures() -> Vec<(&'static str, Image)> {
    let scenes = [
        ("demo-1@s.whatsapp.net", [236, 170, 120], [70, 84, 120]),
        ("demo-4@g.us", [150, 200, 220], [60, 104, 84]),
        ("me", [240, 210, 160], [150, 80, 60]),
    ];
    scenes.map(|(jid, sky, hill)| (jid, landscape(sky, hill))).into()
}

fn landscape(sky: [u8; 3], hill: [u8; 3]) -> Image {
    const SIDE: u32 = 96;
    let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(SIDE, SIDE);
    for (index, pixel) in buffer.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (index as f32 % SIDE as f32, (index as u32 / SIDE) as f32);
        let ridge = 58.0 + (x / 13.0).sin() * 9.0;
        let sun = (x - 64.0).hypot(y - 30.0) < 12.0;
        let [red, green, blue] = if y > ridge { hill } else if sun { [255, 244, 214] } else { sky };
        *pixel = Rgb8Pixel::new(red, green, blue);
    }
    Image::from_rgb8(buffer)
}

pub fn fill(store: &mut Store, now: i64) -> Result<()> {
    const ME: &str = "me";
    let people = [
        ("demo-1@s.whatsapp.net", "Marisol Vega"),
        ("demo-2@s.whatsapp.net", "Tomasz Lind"),
        ("demo-3@s.whatsapp.net", "Priya Anand"),
        ("demo-4@g.us", "Sunday hikers"),
    ];
    store.batch(|store| {
        for (jid, name) in people {
            store.set_saved_name(jid, name)?;
        }
        let [marisol, tomasz, priya, hikers] = people.map(|(jid, _)| jid);

        let lines = [
            (marisol, false, "Did the parcel arrive?"),
            (marisol, true, "Yes, this morning. The box was a bit dented but everything works."),
            (marisol, false, "Great! Can you send me a photo of the shelf when it is up?"),
            (tomasz, true, "The build is green again."),
            (tomasz, false, "Nice, what was it?"),
            (priya, false, "Table for four at eight?"),
            (hikers, false, "Rain until ten, so let's start at eleven."),
        ];
        for (index, (chat, mine, text)) in lines.iter().enumerate() {
            let sender = match (*mine, *chat == hikers) {
                (true, _) => ME,
                (false, true) => priya,
                (false, false) => chat,
            };
            let time = now - 3600 + index as i64 * 120;
            let mut message =
                Message::text(chat, &format!("demo-{index}"), sender, *mine, time, text);
            if *mine {
                message.delivery = Delivery::Read;
            }
            store.insert_message(&message, *chat != marisol)?;
        }

        let mut voice = Message::text(marisol, "demo-voice", marisol, false, now - 60, "");
        voice.kind = Kind::Voice;
        voice.duration_secs = 14;
        store.insert_message(&voice, true)?;
        store.react(marisol, "demo-1", marisol, "🎉")?;
        store.set_flags(marisol, true, false, false)?;
        store.set_flags(hikers, false, true, false)?;

        let status =
            Message::text("status@broadcast", "demo-status", tomasz, false, now - 900, "First snow!");
        store.insert_message(&status, false)?;

        for (peer, outgoing, video, ago, duration_secs) in [
            (marisol, false, true, 1_200, Some(745)),
            (tomasz, true, false, 5_400, Some(62)),
            (priya, false, false, 9_000, None),
            (tomasz, true, true, 100_000, None),
        ] {
            let (peer, started) = (peer.into(), now - ago);
            store.add_call(&Call { peer, outgoing, video, started, duration_secs, recording: None })?;
        }

        // A long history makes paging and memory use measurable.
        for index in 0..5000 {
            let message = Message::text(
                hikers,
                &format!("demo-old-{index}"),
                priya,
                false,
                now - 900_000 + index * 60,
                &format!("Trail note {index}"),
            );
            store.insert_message(&message, false)?;
        }
        Ok(())
    })
}

/// Fills the call screen for a snapshot. `--phase ringing` shows an incoming call.
pub fn show_call(window: &MainWindow) {
    let given = |name: &str| std::env::args().any(|arg| arg == name);
    let face = landscape([236, 170, 120], [70, 84, 120]);
    window.set_caller(view::person("demo-1@s.whatsapp.net", "Marisol Vega", Some(face)));
    window.set_call_asks_video(true);
    window.set_call_time("4:05".into());
    window.set_call_phase(if given("--ringing") { "ringing" } else { "connected" }.into());
    window.set_video_asked(given("--asked"));
    window.set_microphone_silent(given("--silent"));
    window.set_call_small(given("--small"));
    if given("--video") {
        window.set_peer_picture(landscape([150, 200, 220], [60, 104, 84]));
        window.set_has_peer_picture(true);
        window.set_own_picture(landscape([240, 210, 160], [150, 80, 60]));
        window.set_has_own_picture(true);
        window.set_camera_on(true);
        window.set_call_recording(true);
    }
}
