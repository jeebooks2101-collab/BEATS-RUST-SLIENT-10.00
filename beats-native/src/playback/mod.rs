//! Beats offline audio playback core (powered by rodio 0.23.0).

pub mod decoder;
pub mod engine;
pub mod error;
pub mod state;

pub use engine::{PlaybackEngine, ReleasedPlayback};
pub use state::{format_time, PlaybackStatus, RepeatMode, TrackInfo};
