//! Camera, H.264 and MP4 recording, all through the codecs built into Windows.
//! Nothing here is loaded or opened until a video call or a recording needs it.

mod camera;
mod codec;
mod frame;
mod media;
mod recorder;
mod sound;

pub use camera::{Camera, cameras};
pub use codec::{Decoder, Encoded, Encoder};
pub use frame::{Frame, Rgb};
pub use recorder::{BLOCK, Recorder, finish_recordings};
pub use sound::{Sound, read_sound};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
