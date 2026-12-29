//! Audio format handling and decoder creation powered by `rodio` 0.23.0 (Symphonia backend).
//!
//! Supported formats: MP3, FLAC, WAV/PCM, OGG (Vorbis), M4A (AAC).
//! Opus is NOT decoded by Symphonia 0.5 without an external C Opus library;
//! attempting to open `.opus` files returns a clear `UnsupportedFormat` error.

use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;
use std::time::Duration;

use rodio::{Decoder, Source};

use super::error::PlaybackError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFormat {
    Mp3,
    Flac,
    Wav,
    OggVorbis,
    M4aAac,
    Opus,
}

impl AudioFormat {
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "mp3" => Some(Self::Mp3),
            "flac" => Some(Self::Flac),
            "wav" => Some(Self::Wav),
            "ogg" | "oga" => Some(Self::OggVorbis),
            "m4a" => Some(Self::M4aAac),
            "opus" => Some(Self::Opus),
            _ => None,
        }
    }

    pub fn extension_hint(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Flac => "flac",
            Self::Wav => "wav",
            Self::OggVorbis => "ogg",
            Self::M4aAac => "m4a",
            Self::Opus => "opus",
        }
    }

    pub fn is_supported(self) -> bool {
        !matches!(self, Self::Opus)
    }
}

pub fn opus_unsupported_message() -> &'static str {
    "Opus (.opus) cannot be decoded with rodio's built-in Symphonia backend. Convert to MP3, FLAC, WAV, OGG Vorbis, or M4A AAC."
}

pub struct OpenedDecoder<R: Read + Seek + Send + Sync + 'static> {
    pub source: Decoder<R>,
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_secs: f64,
}

/// Open and probe an audio file on disk using `rodio::Decoder::builder()`.
pub fn open_file(path: &Path) -> Result<OpenedDecoder<File>, PlaybackError> {
    if !path.exists() {
        return Err(PlaybackError::FileNotFound(path.to_path_buf()));
    }

    let format = AudioFormat::from_path(path).ok_or_else(|| PlaybackError::UnsupportedFormat {
        path: path.to_path_buf(),
        reason: "Unsupported file extension. Supported: mp3, flac, wav, ogg, m4a.".to_owned(),
    })?;

    if !format.is_supported() {
        return Err(PlaybackError::UnsupportedFormat {
            path: path.to_path_buf(),
            reason: opus_unsupported_message().to_owned(),
        });
    }

    let file = File::open(path).map_err(|err| {
        PlaybackError::DecodeError(format!("Failed to open {}: {}", path.display(), err))
    })?;

    let byte_len = file.metadata().map(|m| m.len()).unwrap_or(0);

    open_source(file, byte_len, format.extension_hint(), path)
}

/// Open and probe any seekable `Read + Seek` stream (also used by unit tests).
pub fn open_source<R: Read + Seek + Send + Sync + 'static>(
    data: R,
    byte_len: u64,
    hint_ext: &str,
    display_path: &Path,
) -> Result<OpenedDecoder<R>, PlaybackError> {
    if hint_ext.eq_ignore_ascii_case("opus") {
        return Err(PlaybackError::UnsupportedFormat {
            path: display_path.to_path_buf(),
            reason: opus_unsupported_message().to_owned(),
        });
    }

    let decoder = Decoder::builder()
        .with_data(data)
        .with_byte_len(byte_len)
        .with_seekable(true)
        .with_hint(hint_ext)
        .build()
        .map_err(|err| PlaybackError::DecodeError(format!("Decode failed: {}", err)))?;

    let sample_rate = decoder.sample_rate().get();
    let channels = decoder.channels().get();
    let duration_secs = decoder
        .total_duration()
        .unwrap_or(Duration::ZERO)
        .as_secs_f64();

    Ok(OpenedDecoder {
        source: decoder,
        sample_rate,
        channels,
        duration_secs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn build_test_wav(sample_rate: u32, channels: u16, frames: u32) -> Vec<u8> {
        let bits_per_sample: u16 = 16;
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * block_align as u32;
        let data_size = frames * block_align as u32;
        let riff_size = 36 + data_size;

        let mut buf = Vec::with_capacity((44 + data_size) as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&channels.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&byte_rate.to_le_bytes());
        buf.extend_from_slice(&block_align.to_le_bytes());
        buf.extend_from_slice(&bits_per_sample.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_size.to_le_bytes());

        for i in 0..frames {
            let t = i as f32 / sample_rate as f32;
            let sample = (t * 440.0 * std::f32::consts::TAU).sin() * 0.5;
            let pcm = (sample * i16::MAX as f32) as i16;
            for _ in 0..channels {
                buf.extend_from_slice(&pcm.to_le_bytes());
            }
        }
        buf
    }

    #[test]
    fn recognizes_all_six_formats_and_flags_opus_unsupported() {
        assert_eq!(AudioFormat::from_path(Path::new("a.mp3")), Some(AudioFormat::Mp3));
        assert_eq!(AudioFormat::from_path(Path::new("b.FLAC")), Some(AudioFormat::Flac));
        assert_eq!(AudioFormat::from_path(Path::new("c.wav")), Some(AudioFormat::Wav));
        assert_eq!(AudioFormat::from_path(Path::new("d.ogg")), Some(AudioFormat::OggVorbis));
        assert_eq!(AudioFormat::from_path(Path::new("e.m4a")), Some(AudioFormat::M4aAac));
        assert_eq!(AudioFormat::from_path(Path::new("f.opus")), Some(AudioFormat::Opus));
        assert_eq!(AudioFormat::from_path(Path::new("g.txt")), None);

        assert!(AudioFormat::Mp3.is_supported());
        assert!(AudioFormat::Flac.is_supported());
        assert!(AudioFormat::Wav.is_supported());
        assert!(AudioFormat::OggVorbis.is_supported());
        assert!(AudioFormat::M4aAac.is_supported());
        assert!(!AudioFormat::Opus.is_supported());
    }

    #[test]
    fn opus_returns_clear_unsupported_error() {
        let err = open_source(Cursor::new(vec![0u8; 64]), 64, "opus", Path::new("track.opus"))
            .err()
            .expect("Opus must return an error");
        match err {
            PlaybackError::UnsupportedFormat { reason, .. } => {
                assert!(reason.contains("Opus"));
            }
            other => panic!("Expected UnsupportedFormat, got {:?}", other),
        }
    }

    #[test]
    fn decodes_wav_full_duration_and_seeks_cleanly() {
        let sample_rate = 44_100;
        let frames = sample_rate * 2;
        let wav = build_test_wav(sample_rate, 2, frames);
        let len = wav.len() as u64;

        let mut opened = open_source(Cursor::new(wav), len, "wav", Path::new("sine.wav"))
            .expect("Valid PCM WAV should decode with rodio");

        assert_eq!(opened.sample_rate, sample_rate);
        assert_eq!(opened.channels, 2);
        assert!((opened.duration_secs - 2.0).abs() < 0.05);

        let samples: Vec<f32> = opened.source.by_ref().collect();
        assert!(samples.iter().any(|s| s.abs() > 0.01));
        assert_eq!(samples.len(), (frames * 2) as usize);

        opened
            .source
            .try_seek(Duration::from_secs(1))
            .expect("Seek to 1s should succeed on WAV");
    }

    #[test]
    fn rejects_corrupt_headers_for_compressed_formats() {
        for ext in ["mp3", "flac", "ogg", "m4a"] {
            let garbage = b"not a valid audio file".to_vec();
            let len = garbage.len() as u64;
            let result = open_source(
                Cursor::new(garbage),
                len,
                ext,
                Path::new(&format!("bad.{}", ext)),
            );
            assert!(result.is_err(), "Corrupt .{} must fail cleanly", ext);
        }
    }
}
