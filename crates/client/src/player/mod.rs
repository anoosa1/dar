//! Playing sound and video. `Player` holds the audio queue for the whole client, so music goes on
//! while other apps are open; `VideoSource` feeds one video element. Both report progress.

pub mod audio;
pub mod bar;
pub mod progress;
pub mod video;

pub use audio::{Player, Repeat, Sleep, Track, use_player};
pub use bar::PlaybackBar;
pub use video::{Marker, Plan, VideoSource, browser, markers};
