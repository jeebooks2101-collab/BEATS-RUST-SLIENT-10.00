//! Error types for the Beats playback core.

use std::fmt;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackError {
    FileNotFound(PathBuf),
    UnsupportedFormat { path: PathBuf, reason: String },
    DecodeError(String),
    AudioOutputError(String),
    SeekError(String),
}

impl fmt::Display for PlaybackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlaybackError::FileNotFound(path) => {
                write!(f, "Audio file not found: {}", path.display())
            }
            PlaybackError::UnsupportedFormat { path, reason } => {
                write!(f, "Cannot play {}: {}", path.display(), reason)
            }
            PlaybackError::DecodeError(msg) => {
                write!(f, "Audio decode error: {}", msg)
            }
            PlaybackError::AudioOutputError(msg) => {
                write!(f, "Audio output error: {}", msg)
            }
            PlaybackError::SeekError(msg) => {
                write!(f, "Seek error: {}", msg)
            }
        }
    }
}

impl std::error::Error for PlaybackError {}
