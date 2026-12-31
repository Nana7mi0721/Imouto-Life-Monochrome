//! Audio backend for the WOLF RPG Editor reimplementation.
//!
//! Layers:
//! * [`decode`] — decode ogg-vorbis / mp3 / wav / flac files or byte buffers into interleaved f32 PCM.
//! * [`stream`] — bounded-memory (< 2 MiB/track) background streaming decoder for BGM/BGS.
//! * [`mixer`] — offline-testable software mixer (BGM + BGS + N SE, resampling, pitch, fades, pause).
//! * [`engine`] — output engine backed by an [`AudioOutputBackend`] (cpal when `backend-cpal`
//!   is enabled) with null fallback, byte-source loader, SE LRU cache, pause/resume, and stream
//!   recovery.

#![forbid(unsafe_code)]

pub mod decode;
pub mod engine;
pub mod mixer;
pub mod stream;

pub use decode::{decode_bytes, decode_bytes_with_hint, decode_file, AudioSource, DecodedAudio};
pub use engine::{
    AudioLoader, AudioOutputBackend, AudioOutputStream, Engine, SE_CACHE_MAX_BYTES,
    SE_CACHE_MAX_ENTRIES,
};
pub use mixer::{Mixer, MAX_MASTER_VOLUME, MAX_SE_VOICES};
pub use stream::{StreamLoop, StreamVoiceSource, StreamingAudio, STREAM_RING_CAPACITY_SAMPLES};

use std::fmt;

/// Errors produced by the audio backend.
#[derive(Debug)]
pub enum AudioError {
    /// I/O error opening or reading a media file.
    Io(String),
    /// The container/codec could not be decoded (missing support or malformed data).
    Unsupported(String),
    /// The stream exceeded a decoding resource limit (channels, rate, duration or samples).
    Limit(String),
    /// The file decoded, but contained no usable audio frames.
    Empty(String),
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AudioError::Io(m) => write!(f, "audio io error: {m}"),
            AudioError::Unsupported(m) => write!(f, "unsupported audio: {m}"),
            AudioError::Limit(m) => write!(f, "audio limit exceeded: {m}"),
            AudioError::Empty(m) => write!(f, "empty audio: {m}"),
        }
    }
}

impl std::error::Error for AudioError {}

impl From<std::io::Error> for AudioError {
    fn from(e: std::io::Error) -> Self {
        AudioError::Io(e.to_string())
    }
}
