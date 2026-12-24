//! Decoding layer: turn an audio file (or in-memory bytes) into interleaved f32 PCM.
//!
//! Uses Symphonia 0.6 with the `ogg`/`vorbis`/`mp3`/`wav`/`pcm` features enabled. Every
//! container sample format is normalised to interleaved `f32` in the range -1.0..=1.0.

use std::fs::File;
use std::path::Path;

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;

use crate::AudioError;

/// Maximum number of channels accepted from a decoded stream.
pub const MAX_CHANNELS: u16 = 8;
/// Lowest sample rate accepted from a decoded stream.
pub const MIN_SAMPLE_RATE: u32 = 4_000;
/// Highest sample rate accepted from a decoded stream.
pub const MAX_SAMPLE_RATE: u32 = 384_000;
/// Maximum decoded duration in seconds.
pub const MAX_DURATION_SECS: f64 = 1_800.0;
/// Maximum total decoded frames (one frame spans every channel).
pub const MAX_FRAMES: u64 = 64 * 1024 * 1024;
/// Maximum total interleaved samples retained in memory (64 Mi f32 = 256 MiB).
pub const MAX_SAMPLES: usize = 64 * 1024 * 1024;

/// Decoded audio, always stored as interleaved `f32` samples.
#[derive(Clone, Debug)]
pub struct DecodedAudio {
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Number of channels (1 = mono, 2 = stereo, ...).
    pub channels: u16,
    /// Interleaved samples: `samples[frame * channels + channel]`.
    pub samples: Vec<f32>,
    /// Optional loop start, in frames (one frame = one sample per channel).
    pub loop_start: Option<u64>,
    /// Optional loop end (exclusive), in frames.
    pub loop_end: Option<u64>,
}

/// Alias so callers can talk about an "audio source" without caring about the concrete type.
pub type AudioSource = DecodedAudio;

impl DecodedAudio {
    /// Number of frames (one frame spans all channels).
    pub fn frames(&self) -> usize {
        if self.channels == 0 {
            0
        } else {
            self.samples.len() / self.channels as usize
        }
    }

    /// Duration in seconds.
    pub fn duration_secs(&self) -> f32 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.frames() as f32 / self.sample_rate as f32
        }
    }

    /// True when Vorbis-comment loop points were found and are usable.
    pub fn has_loop_points(&self) -> bool {
        match (self.loop_start, self.loop_end) {
            (Some(s), Some(e)) => e > s && (s as usize) < self.frames(),
            _ => false,
        }
    }

    /// Fetch one sample for `frame` / `channel`, clamped to valid bounds. Mono sources are
    /// fanned out to every output channel; extra output channels are clamped onto the last
    /// available source channel.
    pub fn sample(&self, frame: usize, channel: usize) -> f32 {
        let ch = self.channels as usize;
        if ch == 0 || self.samples.is_empty() {
            return 0.0;
        }
        let frames = self.samples.len() / ch;
        if frames == 0 {
            return 0.0;
        }
        let frame = frame.min(frames - 1);
        let src_ch = if ch == 1 { 0 } else { channel.min(ch - 1) };
        self.samples[frame * ch + src_ch]
    }
}

/// Validate a sample rate reported by the container or a decoded packet.
pub(crate) fn validate_sample_rate(sample_rate: u32) -> Result<(), AudioError> {
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
        return Err(AudioError::Limit(format!(
            "sample rate {sample_rate} Hz is outside {MIN_SAMPLE_RATE}..={MAX_SAMPLE_RATE} Hz"
        )));
    }
    Ok(())
}

/// Validate a channel count reported by the container or a decoded packet.
pub(crate) fn validate_channel_count(channels: usize) -> Result<(), AudioError> {
    if channels == 0 || channels > usize::from(MAX_CHANNELS) {
        return Err(AudioError::Limit(format!(
            "channel count {channels} is outside 1..={MAX_CHANNELS}"
        )));
    }
    Ok(())
}

/// Account for one decoded packet and enforce the decoding resource caps.
///
/// Pure so the limit paths are testable without building a multi-hundred-MiB
/// media fixture. Returns the new cumulative frame count.
fn check_decode_budget(
    samples_so_far: usize,
    frames_so_far: u64,
    packet_samples: usize,
    sample_rate: u32,
    channels: usize,
) -> Result<u64, AudioError> {
    if channels == 0 || !packet_samples.is_multiple_of(channels) {
        return Err(AudioError::Limit(format!(
            "decoded packet of {packet_samples} samples is not a whole number of \
             {channels}-channel frames"
        )));
    }
    let packet_frames = u64::try_from(packet_samples / channels)
        .map_err(|_| AudioError::Limit("decoded frame count does not fit u64".into()))?;
    let total_frames = frames_so_far
        .checked_add(packet_frames)
        .ok_or_else(|| AudioError::Limit("decoded frame count overflowed".into()))?;
    let total_samples = samples_so_far
        .checked_add(packet_samples)
        .ok_or_else(|| AudioError::Limit("decoded sample count overflowed".into()))?;
    if total_samples > MAX_SAMPLES {
        return Err(AudioError::Limit(format!(
            "decoded sample count {total_samples} exceeds the {MAX_SAMPLES}-sample cap"
        )));
    }
    if total_frames > MAX_FRAMES {
        return Err(AudioError::Limit(format!(
            "decoded frame count {total_frames} exceeds the {MAX_FRAMES}-frame cap"
        )));
    }
    if sample_rate != 0 && total_frames as f64 / f64::from(sample_rate) > MAX_DURATION_SECS {
        return Err(AudioError::Limit(format!(
            "decoded duration exceeds the {MAX_DURATION_SECS}-second cap"
        )));
    }
    Ok(total_frames)
}

/// Decode an audio file from disk.
pub fn decode_file(path: impl AsRef<Path>) -> Result<DecodedAudio, AudioError> {
    let path = path.as_ref();
    let file =
        File::open(path).map_err(|e| AudioError::Io(format!("open {}: {e}", path.display())))?;
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    decode_source(Box::new(file), &hint)
}

/// Decode audio from an in-memory byte buffer (format probed by content).
pub fn decode_bytes(bytes: Vec<u8>) -> Result<DecodedAudio, AudioError> {
    decode_bytes_with_hint(bytes, None)
}

/// Decode audio from an in-memory byte buffer with an optional file extension hint
/// (e.g. `"ogg"`, `"mp3"`, `"wav"`, `"flac"`).
pub fn decode_bytes_with_hint(
    bytes: Vec<u8>,
    ext: Option<&str>,
) -> Result<DecodedAudio, AudioError> {
    let mut hint = Hint::new();
    if let Some(ext) = ext.filter(|s| !s.is_empty()) {
        hint.with_extension(ext);
    }
    decode_source(Box::new(std::io::Cursor::new(bytes)), &hint)
}

fn decode_source(source: Box<dyn MediaSource>, hint: &Hint) -> Result<DecodedAudio, AudioError> {
    let mss = MediaSourceStream::new(source, Default::default());

    let mut format: Box<dyn FormatReader> = symphonia::default::get_probe()
        .probe(
            hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| AudioError::Unsupported(format!("probe: {e}")))?;

    let (loop_start, loop_length) = read_loop_tags(&mut format);

    let (track_id, params) = {
        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| AudioError::Unsupported("no audio track found".into()))?;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .cloned()
            .ok_or_else(|| AudioError::Unsupported("track has no audio codec parameters".into()))?;
        (track.id, params)
    };

    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| AudioError::Unsupported(format!("decoder: {e}")))?;

    let mut samples: Vec<f32> = Vec::new();
    let mut scratch: Vec<f32> = Vec::new();
    let mut sample_rate = params.sample_rate.unwrap_or(0);
    let mut channels = params.channels.as_ref().map(|c| c.count()).unwrap_or(0);
    if sample_rate != 0 {
        validate_sample_rate(sample_rate)?;
    }
    if channels != 0 {
        validate_channel_count(channels)?;
    }
    let mut fixed_format: Option<(u32, usize)> = None;
    let mut frames_decoded: u64 = 0;

    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            // Any read error after probing is treated as end-of-stream: whatever decoded so far
            // is returned. Malformed tail data should not discard a mostly-good track.
            Err(_) => break,
        };

        if packet.track_id != track_id {
            continue;
        }

        match decoder.decode(&packet) {
            Ok(buf) => {
                if buf.frames() == 0 {
                    continue;
                }
                let spec = buf.spec();
                validate_sample_rate(spec.rate())?;
                let packet_channels = spec.channels().count();
                validate_channel_count(packet_channels)?;
                check_stream_format(&mut fixed_format, spec.rate(), packet_channels)?;
                sample_rate = spec.rate();
                channels = packet_channels;
                let packet_samples = buf.samples_interleaved();
                frames_decoded = check_decode_budget(
                    samples.len(),
                    frames_decoded,
                    packet_samples,
                    sample_rate,
                    packet_channels,
                )?;
                scratch.resize(packet_samples, 0.0);
                buf.copy_to_slice_interleaved(&mut scratch);
                samples.extend_from_slice(&scratch);
            }
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(SymphoniaError::ResetRequired) => continue,
            Err(e) => return Err(AudioError::Unsupported(format!("decode: {e}"))),
        }
    }

    if samples.is_empty() || channels == 0 || sample_rate == 0 {
        return Err(AudioError::Empty("no audio frames decoded".into()));
    }

    let channels = u16::try_from(channels)
        .map_err(|_| AudioError::Limit(format!("channel count {channels} does not fit u16")))?;
    let total_frames = samples.len() / usize::from(channels);
    let (mut ls, mut le) = (None, None);
    if let Some(start) = loop_start.and_then(|value| usize::try_from(value).ok()) {
        if start < total_frames {
            let end = loop_length
                .and_then(|len| usize::try_from(len).ok())
                .map(|len| start.saturating_add(len))
                .unwrap_or(total_frames)
                .min(total_frames);
            if end > start {
                ls = Some(start as u64);
                le = Some(end as u64);
            }
        }
    }

    Ok(DecodedAudio {
        sample_rate,
        channels,
        samples,
        loop_start: ls,
        loop_end: le,
    })
}

pub(crate) fn check_stream_format(
    fixed: &mut Option<(u32, usize)>,
    packet_rate: u32,
    packet_channels: usize,
) -> Result<(), AudioError> {
    match *fixed {
        None => {
            *fixed = Some((packet_rate, packet_channels));
            Ok(())
        }
        Some((rate, channels)) => {
            if packet_rate != rate {
                return Err(AudioError::Unsupported(format!(
                    "sample rate changed mid-stream from {rate} to {packet_rate}"
                )));
            }
            if packet_channels != channels {
                return Err(AudioError::Unsupported(format!(
                    "channel count changed mid-stream from {channels} to {packet_channels}"
                )));
            }
            Ok(())
        }
    }
}

/// Read `LOOPSTART` / `LOOPLENGTH` Vorbis-comment tags (in frames) from the container metadata.
///
/// Returns `(loop_start, loop_length)` in frames. Handles keys with irregular spacing/case,
/// integer values (the common case) and both media-level and per-track tag containers.
pub(crate) fn read_loop_tags(format: &mut Box<dyn FormatReader>) -> (Option<u64>, Option<u64>) {
    let mut start = None;
    let mut length = None;

    let metadata = format.metadata();
    if let Some(revision) = metadata.current() {
        for tag in &revision.media.tags {
            scan_tag(tag, &mut start, &mut length);
        }
        for per_track in &revision.per_track {
            for tag in &per_track.metadata.tags {
                scan_tag(tag, &mut start, &mut length);
            }
        }
    }
    (start, length)
}

fn scan_tag(tag: &symphonia::core::meta::Tag, start: &mut Option<u64>, length: &mut Option<u64>) {
    let key = tag.raw.key.trim().to_ascii_uppercase();
    let value = tag.raw.value.to_string();
    let value = value.trim();
    let parsed = value.parse::<u64>().ok().or_else(|| {
        value
            .split_whitespace()
            .last()
            .and_then(|token| token.parse::<u64>().ok())
    });
    match key.as_str() {
        "LOOPSTART" => *start = parsed,
        "LOOPLENGTH" => *length = parsed,
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(channels: u16, samples: Vec<f32>) -> DecodedAudio {
        DecodedAudio {
            sample_rate: 48_000,
            channels,
            samples,
            loop_start: None,
            loop_end: None,
        }
    }

    #[test]
    fn sample_returns_zero_for_empty_or_partial_buffers() {
        let empty = audio(2, Vec::new());
        assert_eq!(empty.sample(0, 0), 0.0);
        assert_eq!(empty.sample(42, 7), 0.0);
        assert_eq!(audio(0, vec![1.0]).sample(0, 0), 0.0);

        // channels > 0 but fewer samples than one frame: frames() == 0, so every
        // read is zero instead of an out-of-bounds panic.
        let partial = audio(2, vec![0.5]);
        assert_eq!(partial.frames(), 0);
        assert_eq!(partial.sample(0, 0), 0.0);
        assert_eq!(partial.sample(3, 1), 0.0);
    }

    #[test]
    fn sample_clamps_frame_and_channel_to_the_valid_range() {
        let source = audio(2, vec![0.1, 0.2, 0.3, 0.4]);
        assert_eq!(source.sample(0, 0), 0.1);
        assert_eq!(source.sample(1, 1), 0.4);
        assert_eq!(source.sample(99, 0), 0.3);
        assert_eq!(source.sample(0, 99), 0.2);
    }

    #[test]
    fn stream_format_limits_are_enforced() {
        assert!(validate_sample_rate(MIN_SAMPLE_RATE).is_ok());
        assert!(validate_sample_rate(MAX_SAMPLE_RATE).is_ok());
        assert!(matches!(
            validate_sample_rate(MIN_SAMPLE_RATE - 1),
            Err(AudioError::Limit(_))
        ));
        assert!(matches!(
            validate_sample_rate(MAX_SAMPLE_RATE + 1),
            Err(AudioError::Limit(_))
        ));

        assert!(validate_channel_count(1).is_ok());
        assert!(validate_channel_count(usize::from(MAX_CHANNELS)).is_ok());
        assert!(matches!(
            validate_channel_count(0),
            Err(AudioError::Limit(_))
        ));
        assert!(matches!(
            validate_channel_count(usize::from(MAX_CHANNELS) + 1),
            Err(AudioError::Limit(_))
        ));
    }

    #[test]
    fn decode_budget_accepts_normal_packets_and_rejects_every_cap() {
        assert_eq!(
            check_decode_budget(0, 0, 960, 48_000, 2).unwrap(),
            480,
            "960 interleaved stereo samples are 480 frames"
        );

        assert!(matches!(
            check_decode_budget(MAX_SAMPLES - 1, 0, 2, 48_000, 1),
            Err(AudioError::Limit(_))
        ));
        assert!(matches!(
            check_decode_budget(0, MAX_FRAMES, 1, 48_000, 1),
            Err(AudioError::Limit(_))
        ));
        // 1,800 s at 4 kHz is exactly at the cap; one extra frame trips it.
        let cap_frames = (MAX_DURATION_SECS * f64::from(MIN_SAMPLE_RATE)) as usize;
        assert!(check_decode_budget(0, 0, cap_frames, MIN_SAMPLE_RATE, 1).is_ok());
        assert!(matches!(
            check_decode_budget(0, 0, cap_frames + 1, MIN_SAMPLE_RATE, 1),
            Err(AudioError::Limit(_))
        ));

        assert!(matches!(
            check_decode_budget(usize::MAX - 1, 0, 4, 48_000, 1),
            Err(AudioError::Limit(_))
        ));
        assert!(matches!(
            check_decode_budget(0, 0, 3, 48_000, 2),
            Err(AudioError::Limit(_))
        ));
    }

    #[test]
    fn mid_stream_format_changes_are_rejected() {
        let mut fixed = None;
        assert!(check_stream_format(&mut fixed, 48_000, 2).is_ok());
        assert!(check_stream_format(&mut fixed, 48_000, 2).is_ok());
        assert!(matches!(
            check_stream_format(&mut fixed, 44_100, 2),
            Err(AudioError::Unsupported(_))
        ));
        assert!(matches!(
            check_stream_format(&mut fixed, 48_000, 1),
            Err(AudioError::Unsupported(_))
        ));
    }
}
