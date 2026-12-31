//! Decoding layer: turn an audio file (or in-memory bytes) into interleaved f32 PCM.
//!
//! Uses Symphonia 0.6 with the `ogg`/`vorbis`/`mp3`/`wav`/`pcm` features enabled. Every
//! container sample format is normalised to interleaved `f32` in the range -1.0..=1.0.

use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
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
/// Maximum input size (128 MiB) accepted for in-memory non-standard PCM WAV
/// normalization. Disk files bypass in-memory buffering via [`PatchedWavMediaSource`].
pub const MAX_WAV_NORMALIZE_BYTES: usize = 128 * 1024 * 1024;
/// Maximum consecutive non-progressing packets (non-target track, `DecodeError`,
/// `ResetRequired`, or zero-frame packets) tolerated before ending decode cleanly.
pub(crate) const MAX_CONSECUTIVE_NON_PROGRESS: usize = 256;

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

    /// Fetch raw source channel `channel` of `frame`, clamped to valid bounds. `channel` is an
    /// index into the source layout, not an output layout; use [`Self::sample_mixed`] to map
    /// a source frame onto `out_channels` output channels.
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

    /// Fetch `frame` mapped onto output channel `out_ch` of an `out_channels`-channel output,
    /// clamped to valid frame bounds, using [`downmix_channel`].
    pub fn sample_mixed(&self, frame: usize, out_ch: usize, out_channels: usize) -> f32 {
        let ch = self.channels as usize;
        if ch == 0 || self.samples.is_empty() || out_channels == 0 {
            return 0.0;
        }
        let frames = self.samples.len() / ch;
        if frames == 0 {
            return 0.0;
        }
        let frame = frame.min(frames - 1);
        let start = frame * ch;
        downmix_channel(&self.samples[start..start + ch], out_ch, out_channels)
    }
}

/// Map one interleaved source frame onto `out_ch` of an `out_channels`-channel output frame.
/// Equal channel counts pass through unchanged; mono fans out to every output channel;
/// stereo-to-mono is `(L + R) * 0.5`; larger-to-mono reductions average all source channels;
/// larger-to-stereo reductions average even-indexed channels into L and odd-indexed into R.
pub(crate) fn downmix_channel(frame: &[f32], out_ch: usize, out_channels: usize) -> f32 {
    let in_ch = frame.len();
    if in_ch == 0 || out_channels == 0 {
        return 0.0;
    }
    if in_ch == 1 {
        return frame[0];
    }
    let out_ch = out_ch.min(out_channels - 1);
    if in_ch == out_channels {
        return frame[out_ch.min(in_ch - 1)];
    }
    if out_channels == 1 {
        if in_ch == 2 {
            return (frame[0] + frame[1]) * 0.5;
        }
        return frame.iter().sum::<f32>() / in_ch as f32;
    }
    if out_channels == 2 && in_ch > 2 {
        let (start, count) = if out_ch == 0 {
            (0, in_ch.div_ceil(2))
        } else {
            (1, in_ch / 2)
        };
        return frame.iter().skip(start).step_by(2).sum::<f32>() / count as f32;
    }
    frame[out_ch.min(in_ch - 1)]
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

#[cfg(test)]
pub(crate) fn is_nonstandard_pcm_wav(bytes: &[u8]) -> bool {
    nonstandard_pcm_wav_span(bytes).is_some()
}

/// Locate a PCM `fmt ` chunk needing rewrite as `(fmt_payload_start, tail_start)`, where
/// `tail_start` is the original `fmt ` end including its odd-size pad byte. Returns `None`
/// on non-WAVE input, `ckSize <= 18`, non-PCM `audio_format != 1`, or any RIFF chunk whose
/// header, payload, or pad byte falls outside `bytes`.
fn nonstandard_pcm_wav_span(bytes: &[u8]) -> Option<(usize, usize)> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }

    let mut offset = 12usize;
    loop {
        let header_end = offset.checked_add(8)?;
        if header_end > bytes.len() {
            return None;
        }
        let ck_size = u32::from_le_bytes(bytes[offset + 4..header_end].try_into().ok()?) as usize;
        let payload_start = header_end;
        let padded_size = ck_size.checked_add(ck_size & 1)?;
        let padded_end = payload_start.checked_add(padded_size)?;
        if padded_end > bytes.len() {
            return None;
        }

        if &bytes[offset..offset + 4] == b"fmt " {
            if ck_size <= 18 {
                return None;
            }
            let format_tag =
                u16::from_le_bytes(bytes[payload_start..payload_start + 2].try_into().ok()?);
            if format_tag != 1 {
                return None;
            }
            return Some((payload_start, padded_end));
        }

        offset = padded_end;
    }
}

/// Maximum RIFF chunks inspected before `fmt ` when sniffing a disk file for
/// non-standard PCM WAV headers, bounding syscalls on malformed inputs.
const MAX_WAV_SNIFF_CHUNKS: usize = 4_096;

/// Byte-level patch descriptor turning a non-standard PCM WAV (`fmt ` `ckSize > 18`)
/// into a standard `ckSize = 16` view on the fly without copying the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PcmWavPatch {
    physical_len: u64,
    virtual_len: u64,
    riff_size: u32,
    fmt_payload_start: u64,
    tail_start: u64,
    removed: u64,
}

impl PcmWavPatch {
    fn new(physical_len: u64, fmt_payload_start: u64, tail_start: u64) -> Option<Self> {
        let fmt_keep_end = fmt_payload_start.checked_add(16)?;
        if fmt_payload_start < 20 || tail_start < fmt_keep_end || tail_start > physical_len {
            return None;
        }
        let removed = tail_start - fmt_keep_end;
        let virtual_len = physical_len.checked_sub(removed)?;
        let riff_size = u32::try_from(virtual_len.checked_sub(8)?).ok()?;
        Some(Self {
            physical_len,
            virtual_len,
            riff_size,
            fmt_payload_start,
            tail_start,
            removed,
        })
    }

    #[inline]
    fn fmt_size_start(&self) -> u64 {
        self.fmt_payload_start - 4
    }

    #[inline]
    fn fmt_keep_end(&self) -> u64 {
        self.fmt_payload_start + 16
    }

    #[inline]
    fn virtual_len(&self) -> u64 {
        self.virtual_len
    }
}

/// Streaming [`MediaSource`] wrapper that patches the RIFF size and `fmt ` `ckSize`
/// bytes on the fly and skips the extra `fmt ` payload bytes beyond the 16-byte PCM
/// header, avoiding full-file buffering and allocation during open and seek/reopen.
pub(crate) struct PatchedWavMediaSource<S> {
    inner: S,
    inner_pos: u64,
    pos: u64,
    patch: PcmWavPatch,
}

impl<S> PatchedWavMediaSource<S> {
    fn new(inner: S, patch: PcmWavPatch) -> Self {
        Self {
            inner,
            inner_pos: 0,
            pos: 0,
            patch,
        }
    }
}

impl<S: Read + Seek> Read for PatchedWavMediaSource<S> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut written = 0usize;
        let fmt_size_start = self.patch.fmt_size_start();
        let fmt_payload_start = self.patch.fmt_payload_start;
        let fmt_keep_end = self.patch.fmt_keep_end();
        let virtual_len = self.patch.virtual_len;
        let riff_bytes = self.patch.riff_size.to_le_bytes();
        let fmt_size_bytes = 16u32.to_le_bytes();

        while written < buf.len() && self.pos < virtual_len {
            let p = self.pos;
            let remaining = buf.len() - written;

            let (phys_pos, region_end) = if p < 4 {
                (p, 4)
            } else if p < 8 {
                let off = (p - 4) as usize;
                let n = remaining.min(4 - off);
                buf[written..written + n].copy_from_slice(&riff_bytes[off..off + n]);
                written += n;
                self.pos += n as u64;
                continue;
            } else if p < fmt_size_start {
                (p, fmt_size_start)
            } else if p < fmt_payload_start {
                let off = (p - fmt_size_start) as usize;
                let n = remaining.min(4 - off);
                buf[written..written + n].copy_from_slice(&fmt_size_bytes[off..off + n]);
                written += n;
                self.pos += n as u64;
                continue;
            } else if p < fmt_keep_end {
                (p, fmt_keep_end)
            } else {
                (p + self.patch.removed, virtual_len)
            };

            let avail = usize::try_from(region_end - p).unwrap_or(usize::MAX);
            let to_read = remaining.min(avail);
            if self.inner_pos != phys_pos {
                if let Err(e) = self.inner.seek(SeekFrom::Start(phys_pos)) {
                    return if written > 0 { Ok(written) } else { Err(e) };
                }
                self.inner_pos = phys_pos;
            }

            match self.inner.read(&mut buf[written..written + to_read]) {
                Ok(0) => break,
                Ok(n) => {
                    self.inner_pos += n as u64;
                    self.pos += n as u64;
                    written += n;
                    if n < to_read {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return if written > 0 { Ok(written) } else { Err(e) },
            }
        }
        Ok(written)
    }
}

impl<S: Seek> Seek for PatchedWavMediaSource<S> {
    fn seek(&mut self, style: SeekFrom) -> std::io::Result<u64> {
        let new_pos = match style {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => i128::from(self.pos)
                .checked_add(i128::from(delta))
                .and_then(|v| u64::try_from(v).ok()),
            SeekFrom::End(delta) => i128::from(self.patch.virtual_len)
                .checked_add(i128::from(delta))
                .and_then(|v| u64::try_from(v).ok()),
        }
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid seek to negative or overflowing offset",
            )
        })?;
        self.pos = new_pos;
        Ok(new_pos)
    }
}

impl<S: MediaSource> MediaSource for PatchedWavMediaSource<S> {
    fn is_seekable(&self) -> bool {
        self.inner.is_seekable()
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.patch.virtual_len())
    }
}

/// Symphonia's PCM `fmt ` parser accepts only `ckSize` 16, 18, or 40 and rejects other sizes
/// (such as 26). Returns `Some(normalized)` with `fmt ` `ckSize = 16` only for PCM
/// `ckSize > 18` whose input fits `max_bytes` and whose rebuilt `riff_size` fits `u32`.
fn normalize_nonstandard_pcm_wav_slice_with_limit(
    bytes: &[u8],
    max_bytes: usize,
) -> Option<Vec<u8>> {
    if bytes.len() > max_bytes {
        return None;
    }
    let (fmt_payload_start, tail_start) = nonstandard_pcm_wav_span(bytes)?;
    let patch = PcmWavPatch::new(
        bytes.len() as u64,
        fmt_payload_start as u64,
        tail_start as u64,
    )?;
    let new_len = usize::try_from(patch.virtual_len()).ok()?;

    let mut out = Vec::with_capacity(new_len);
    out.extend_from_slice(&bytes[..fmt_payload_start]);
    out[4..8].copy_from_slice(&patch.riff_size.to_le_bytes());
    out[fmt_payload_start - 4..fmt_payload_start].copy_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&bytes[fmt_payload_start..fmt_payload_start + 16]);
    out.extend_from_slice(&bytes[tail_start..]);
    debug_assert_eq!(out.len(), new_len);
    Some(out)
}

/// Symphonia's PCM `fmt ` parser accepts only `ckSize` 16, 18, or 40 and rejects other sizes
/// (such as 26). Returns `Some(normalized)` with `fmt ` `ckSize = 16` only for PCM
/// `ckSize > 18` within [`MAX_WAV_NORMALIZE_BYTES`] whose rebuilt `riff_size` fits `u32`;
/// returns `None` without allocating for `ckSize <= 18`, non-PCM WAV, non-WAV, and
/// oversized inputs.
pub(crate) fn normalize_nonstandard_pcm_wav_slice(bytes: &[u8]) -> Option<Vec<u8>> {
    normalize_nonstandard_pcm_wav_slice_with_limit(bytes, MAX_WAV_NORMALIZE_BYTES)
}

/// Symphonia's PCM `fmt ` parser accepts only `ckSize` 16, 18, or 40 and rejects other sizes
/// (such as 26). Keep `ckSize <= 18` and non-PCM WAV byte-identical (zero allocation); for
/// PCM `ckSize > 18` emit `fmt ` with `ckSize = 16` and copy all bytes from `tail_start`
/// onward unchanged so following chunks and odd-size pad bytes keep their alignment.
/// Inputs whose rebuilt `riff_size` would not fit u32 are also returned unchanged.
pub(crate) fn normalize_nonstandard_pcm_wav(bytes: Vec<u8>) -> Vec<u8> {
    normalize_nonstandard_pcm_wav_slice(&bytes).unwrap_or(bytes)
}

fn read_exact_or_eof(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match file.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

/// Sniff `file` from offset 0 for a `RIFF....WAVE` header with a non-standard PCM `fmt `
/// chunk (`ckSize > 18`, `audio_format == 1`) without reading the full file into memory.
fn file_pcm_wav_patch(file: &mut File) -> std::io::Result<Option<PcmWavPatch>> {
    let mut hdr = [0u8; 12];
    if read_exact_or_eof(file, &mut hdr)? < 12 {
        return Ok(None);
    }
    if &hdr[0..4] != b"RIFF" || &hdr[8..12] != b"WAVE" {
        return Ok(None);
    }

    let file_len = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(12))?;

    let mut offset = 12u64;
    for _ in 0..MAX_WAV_SNIFF_CHUNKS {
        let Some(header_end) = offset.checked_add(8) else {
            return Ok(None);
        };
        if header_end > file_len {
            return Ok(None);
        }
        let mut ck_hdr = [0u8; 8];
        if read_exact_or_eof(file, &mut ck_hdr)? < 8 {
            return Ok(None);
        }
        let ck_size = u64::from(u32::from_le_bytes([
            ck_hdr[4], ck_hdr[5], ck_hdr[6], ck_hdr[7],
        ]));
        let Some(padded_size) = ck_size.checked_add(ck_size & 1) else {
            return Ok(None);
        };
        let Some(padded_end) = header_end.checked_add(padded_size) else {
            return Ok(None);
        };
        if padded_end > file_len {
            return Ok(None);
        }

        if &ck_hdr[0..4] == b"fmt " {
            if ck_size <= 18 {
                return Ok(None);
            }
            let mut fmt_tag = [0u8; 2];
            if read_exact_or_eof(file, &mut fmt_tag)? < 2 {
                return Ok(None);
            }
            if u16::from_le_bytes(fmt_tag) != 1 {
                return Ok(None);
            }
            return Ok(PcmWavPatch::new(file_len, header_end, padded_end));
        }

        offset = padded_end;
        file.seek(SeekFrom::Start(offset))?;
    }
    Ok(None)
}

#[cfg(test)]
fn file_needs_pcm_wav_normalization(file: &mut File) -> std::io::Result<bool> {
    file_pcm_wav_patch(file).map(|patch| patch.is_some())
}

/// Open a disk file as a Symphonia [`MediaSource`], wrapping non-standard PCM WAVs in a
/// streaming [`PatchedWavMediaSource`] that patches the RIFF/`fmt ` header on the fly
/// with zero full-file buffering or heap allocation.
///
/// Returns `(source, is_normalized_wav)`.
pub(crate) fn open_file_media_source(
    path: &Path,
) -> Result<(Box<dyn MediaSource>, bool), AudioError> {
    let mut file =
        File::open(path).map_err(|e| AudioError::Io(format!("open {}: {e}", path.display())))?;
    let patch = file_pcm_wav_patch(&mut file)
        .map_err(|e| AudioError::Io(format!("probe {}: {e}", path.display())))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|e| AudioError::Io(format!("seek {}: {e}", path.display())))?;
    if let Some(patch) = patch {
        return Ok((Box::new(PatchedWavMediaSource::new(file, patch)), true));
    }
    Ok((Box::new(file), false))
}

/// Decode an audio file from disk.
pub fn decode_file(path: impl AsRef<Path>) -> Result<DecodedAudio, AudioError> {
    let path = path.as_ref();
    let (source, is_normalized_wav) = open_file_media_source(path)?;
    let mut hint = Hint::new();
    if is_normalized_wav {
        hint.with_extension("wav");
    } else if let Some(ext) = path
        .extension()
        .and_then(|e| e.to_str())
        .filter(|s| !s.is_empty())
    {
        hint.with_extension(ext);
    }
    decode_source(source, &hint)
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
    let bytes = normalize_nonstandard_pcm_wav(bytes);
    decode_source(Box::new(Cursor::new(bytes)), &hint)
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

    decode_packets(
        format.as_mut(),
        decoder.as_mut(),
        track_id,
        &params,
        loop_start,
        loop_length,
    )
}

fn decode_packets(
    format: &mut dyn FormatReader,
    decoder: &mut dyn AudioDecoder,
    track_id: u32,
    params: &AudioCodecParameters,
    loop_start: Option<u64>,
    loop_length: Option<u64>,
) -> Result<DecodedAudio, AudioError> {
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
    let mut consecutive_non_progress: usize = 0;

    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            // Any read error after probing is treated as end-of-stream: whatever decoded so far
            // is returned. Malformed tail data should not discard a mostly-good track.
            Err(_) => break,
        };

        if packet.track_id != track_id {
            consecutive_non_progress += 1;
            if consecutive_non_progress >= MAX_CONSECUTIVE_NON_PROGRESS {
                break;
            }
            continue;
        }

        match decoder.decode(&packet) {
            Ok(buf) => {
                if buf.frames() == 0 {
                    consecutive_non_progress += 1;
                    if consecutive_non_progress >= MAX_CONSECUTIVE_NON_PROGRESS {
                        break;
                    }
                    continue;
                }
                consecutive_non_progress = 0;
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
            Err(SymphoniaError::DecodeError(_)) => {
                consecutive_non_progress += 1;
                if consecutive_non_progress >= MAX_CONSECUTIVE_NON_PROGRESS {
                    break;
                }
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                consecutive_non_progress += 1;
                if consecutive_non_progress >= MAX_CONSECUTIVE_NON_PROGRESS {
                    break;
                }
            }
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
    fn sample_mixed_stereo_to_mono_averages_left_and_right() {
        let source = audio(2, vec![0.8, 0.2, 1.0, -1.0, -0.4, 0.6]);
        assert!((source.sample_mixed(0, 0, 1) - (0.8f32 + 0.2) * 0.5).abs() < 1e-7);
        assert!((source.sample_mixed(0, 0, 1) - 0.5).abs() < 1e-6);
        assert_eq!(source.sample_mixed(1, 0, 1), (1.0f32 + -1.0) * 0.5);
        assert!((source.sample_mixed(2, 0, 1) - 0.1).abs() < 1e-6);
        assert!((source.sample_mixed(99, 0, 1) - 0.1).abs() < 1e-6);
        assert_eq!(source.sample(0, 0), 0.8);
        assert_eq!(source.sample(0, 1), 0.2);
    }

    #[test]
    fn sample_mixed_multichannel_matrix_and_passthrough() {
        let mono = audio(1, vec![0.3]);
        for out_channels in [1usize, 2, 4] {
            for out_ch in 0..out_channels {
                assert_eq!(mono.sample_mixed(0, out_ch, out_channels), 0.3);
            }
        }

        let stereo = audio(2, vec![0.25, -0.75]);
        assert_eq!(stereo.sample_mixed(0, 0, 2), 0.25);
        assert_eq!(stereo.sample_mixed(0, 1, 2), -0.75);

        let quad = audio(4, vec![0.2, 0.4, 0.6, 0.8]);
        assert!((quad.sample_mixed(0, 0, 1) - 0.5).abs() < 1e-6);
        assert!((quad.sample_mixed(0, 0, 2) - 0.4).abs() < 1e-6);
        assert!((quad.sample_mixed(0, 1, 2) - 0.6).abs() < 1e-6);
        for ch in 0..4 {
            assert_eq!(quad.sample_mixed(0, ch, 4), quad.samples[ch]);
        }

        let six = audio(6, vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6]);
        let expected_mean = six.samples.iter().sum::<f32>() / 6.0;
        assert!((six.sample_mixed(0, 0, 1) - expected_mean).abs() < 1e-6);
        assert!((six.sample_mixed(0, 0, 2) - (0.1 + 0.3 + 0.5) / 3.0).abs() < 1e-6);
        assert!((six.sample_mixed(0, 1, 2) - (0.2 + 0.4 + 0.6) / 3.0).abs() < 1e-6);

        assert_eq!(quad.sample_mixed(0, 0, 0), 0.0);
        assert_eq!(audio(0, vec![1.0]).sample_mixed(0, 0, 1), 0.0);
        assert_eq!(audio(2, vec![0.5]).sample_mixed(0, 0, 1), 0.0);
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

    fn push_test_chunk(out: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(id);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0x5A);
        }
    }

    fn build_test_wav(
        samples: &[i16],
        rate: u32,
        channels: u16,
        format_tag: u16,
        fmt_ck_size: u32,
        pre_fmt_chunks: &[(&[u8; 4], &[u8])],
        post_data_chunks: &[(&[u8; 4], &[u8])],
    ) -> Vec<u8> {
        assert!(fmt_ck_size >= 16);
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(b"WAVE");

        for &(id, payload) in pre_fmt_chunks {
            push_test_chunk(&mut out, id, payload);
        }

        let mut fmt = Vec::new();
        fmt.extend_from_slice(&format_tag.to_le_bytes());
        fmt.extend_from_slice(&channels.to_le_bytes());
        fmt.extend_from_slice(&rate.to_le_bytes());
        let block_align = channels * 2;
        fmt.extend_from_slice(&(rate * u32::from(block_align)).to_le_bytes());
        fmt.extend_from_slice(&block_align.to_le_bytes());
        fmt.extend_from_slice(&16u16.to_le_bytes());
        if fmt_ck_size >= 18 {
            fmt.extend_from_slice(&0u16.to_le_bytes());
        } else if fmt_ck_size == 17 {
            fmt.push(0);
        }
        while (fmt.len() as u32) < fmt_ck_size {
            let idx = fmt.len() as u8;
            fmt.push(0xA0 ^ idx);
        }
        assert_eq!(fmt.len() as u32, fmt_ck_size);
        push_test_chunk(&mut out, b"fmt ", &fmt);

        let mut data = Vec::with_capacity(samples.len() * 2);
        for &s in samples {
            data.extend_from_slice(&s.to_le_bytes());
        }
        push_test_chunk(&mut out, b"data", &data);

        for &(id, payload) in post_data_chunks {
            push_test_chunk(&mut out, id, payload);
        }

        let riff_size = u32::try_from(out.len() - 8).unwrap();
        out[4..8].copy_from_slice(&riff_size.to_le_bytes());
        out
    }

    fn test_wav(samples: &[i16], rate: u32, channels: u16, fmt_ck_size: u32) -> Vec<u8> {
        build_test_wav(samples, rate, channels, 1, fmt_ck_size, &[], &[])
    }

    fn pcm_samples(frames: usize, channels: u16) -> Vec<i16> {
        (0..frames * usize::from(channels))
            .map(|i| (((i * 7919 + 1234) % 65536) as i32 - 32768) as i16)
            .collect()
    }

    fn assert_passthrough_untouched(original: Vec<u8>) {
        assert!(!is_nonstandard_pcm_wav(&original));
        let ptr = original.as_ptr();
        let cap = original.capacity();
        let out = normalize_nonstandard_pcm_wav(original);
        assert_eq!(
            out.as_ptr(),
            ptr,
            "pass-through must reuse the same allocation"
        );
        assert_eq!(out.capacity(), cap);
    }

    #[test]
    fn nonstandard_pcm_wav_cksize_26_matches_standard_fmt() {
        for (rate, channels, frames) in [
            (8_000u32, 1u16, 1_000usize),
            (44_100, 1, 3_000),
            (44_100, 2, 2_500),
        ] {
            let samples = pcm_samples(frames, channels);
            let standard = test_wav(&samples, rate, channels, 16);
            let expected = decode_bytes_with_hint(standard, Some("wav")).expect("standard PCM wav");
            assert_eq!(expected.sample_rate, rate);
            assert_eq!(expected.channels, channels);
            assert_eq!(expected.frames(), frames);
            assert_eq!(expected.samples.len(), samples.len());
            assert!((expected.samples[0] - f32::from(samples[0]) / 32768.0).abs() < 1e-6);

            let nonstd = test_wav(&samples, rate, channels, 26);
            assert!(is_nonstandard_pcm_wav(&nonstd));
            let mut hint = Hint::new();
            hint.with_extension("wav");
            assert!(
                decode_source(Box::new(Cursor::new(nonstd.clone())), &hint).is_err(),
                "raw ckSize=26 fixture must reproduce Symphonia's fmt_pcm rejection"
            );

            let normalized = normalize_nonstandard_pcm_wav(nonstd.clone());
            assert_eq!(normalized.len(), nonstd.len() - 10);
            assert_eq!(&normalized[0..4], b"RIFF");
            assert_eq!(&normalized[8..12], b"WAVE");
            assert_eq!(&normalized[12..16], b"fmt ");
            assert_eq!(
                u32::from_le_bytes(normalized[16..20].try_into().unwrap()),
                16
            );
            assert_eq!(
                u32::from_le_bytes(normalized[4..8].try_into().unwrap()) as usize,
                normalized.len() - 8
            );
            assert_eq!(&normalized[20..36], &nonstd[20..36]);
            assert_eq!(&normalized[36..], &nonstd[46..]);
            assert!(!is_nonstandard_pcm_wav(&normalized));
            assert_eq!(
                normalize_nonstandard_pcm_wav(normalized.clone()),
                normalized
            );

            let decoded = decode_bytes_with_hint(nonstd.clone(), Some("wav"))
                .expect("ckSize=26 wav decodes via decode_bytes_with_hint");
            assert_eq!(decoded.sample_rate, expected.sample_rate);
            assert_eq!(decoded.channels, expected.channels);
            assert_eq!(decoded.frames(), expected.frames());
            assert_eq!(decoded.samples.len(), expected.samples.len());
            assert_eq!(decoded.samples, expected.samples);

            let no_hint = decode_bytes(nonstd).expect("ckSize=26 wav decodes with no hint");
            assert_eq!(no_hint.samples, expected.samples);
        }
    }

    #[test]
    fn nonstandard_pcm_wav_odd_cksize_27_and_surrounding_chunks() {
        let samples = pcm_samples(777, 2);
        let pre: &[(&[u8; 4], &[u8])] = &[(b"JUNK", b"abc"), (b"LIST", b"INFOtail")];
        let post: &[(&[u8; 4], &[u8])] = &[(b"smpl", b"1234567"), (b"LIST", b"odd")];
        let standard = build_test_wav(&samples, 22_050, 2, 1, 16, pre, post);
        let expected = decode_bytes_with_hint(standard, Some("wav")).expect("standard reference");
        assert_eq!(expected.frames(), 777);
        assert_eq!(expected.channels, 2);

        let nonstd = build_test_wav(&samples, 22_050, 2, 1, 27, pre, post);
        assert!(is_nonstandard_pcm_wav(&nonstd));
        let fmt_header = 12
            + pre
                .iter()
                .map(|(_, p)| 8 + p.len() + (p.len() & 1))
                .sum::<usize>();
        assert_eq!(&nonstd[fmt_header..fmt_header + 4], b"fmt ");
        let tail_start = fmt_header + 8 + 28;

        let norm = normalize_nonstandard_pcm_wav(nonstd.clone());
        assert_eq!(norm.len(), nonstd.len() - 12);
        assert_eq!(
            u32::from_le_bytes(norm[4..8].try_into().unwrap()) as usize,
            norm.len() - 8
        );
        assert_eq!(&norm[..4], b"RIFF");
        assert_eq!(&norm[8..fmt_header], &nonstd[8..fmt_header]);
        assert_eq!(&norm[fmt_header..fmt_header + 8], b"fmt \x10\x00\x00\x00");
        assert_eq!(
            &norm[fmt_header + 8..fmt_header + 24],
            &nonstd[fmt_header + 8..fmt_header + 24]
        );
        assert_eq!(&norm[fmt_header + 24..], &nonstd[tail_start..]);
        assert_eq!((fmt_header + 24) % 2, 0);

        let decoded =
            decode_bytes_with_hint(nonstd.clone(), Some("wav")).expect("odd ckSize=27 wav decodes");
        assert_eq!(decoded.sample_rate, 22_050);
        assert_eq!(decoded.channels, 2);
        assert_eq!(decoded.frames(), 777);
        assert_eq!(decoded.samples, expected.samples);
    }

    #[test]
    fn nonstandard_pcm_wav_pass_through_is_allocation_free() {
        let samples = pcm_samples(64, 2);
        assert_passthrough_untouched(test_wav(&samples, 44_100, 2, 16));

        let wav18 = test_wav(&samples, 44_100, 2, 18);
        let decoded18 = decode_bytes_with_hint(wav18.clone(), Some("wav"))
            .expect("Symphonia accepts standard ckSize=18 WAVEFORMATEX");
        assert_eq!(decoded18.frames(), 64);
        assert_passthrough_untouched(wav18);

        assert_passthrough_untouched(test_wav(&samples, 44_100, 2, 17));

        let float_fmt26 = build_test_wav(&samples, 44_100, 2, 3, 26, &[], &[]);
        assert_passthrough_untouched(float_fmt26);
        let extensible_fmt40 = build_test_wav(&samples, 44_100, 2, 0xFFFE, 40, &[], &[]);
        assert_passthrough_untouched(extensible_fmt40);

        let mut ogg = b"OggS\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00".to_vec();
        ogg.extend(0u8..100);
        assert_passthrough_untouched(ogg);
        assert_passthrough_untouched(b"RIFF\x04\x00\x00\x00AVI LIST".to_vec());
        assert_passthrough_untouched(b"RIFX\x00\x00\x00\x04WAVE".to_vec());
        assert_passthrough_untouched(Vec::new());
        assert_passthrough_untouched(b"RIFF".to_vec());
        assert_passthrough_untouched(b"RIFF\x00\x00\x00\x00WAV".to_vec());
        assert_passthrough_untouched(vec![0x55; 512]);
    }

    #[test]
    fn nonstandard_pcm_wav_truncated_and_malformed_are_safe() {
        let samples = pcm_samples(10, 1);
        let wav = build_test_wav(
            &samples,
            16_000,
            1,
            1,
            27,
            &[(b"JUNK", b"xyz")],
            &[(b"LIST", b"abcde")],
        );
        let fmt_header = 12 + (8 + 3 + 1);
        let fmt_padded_end = fmt_header + 8 + 28;
        for len in 0..=wav.len() {
            let prefix = wav[..len].to_vec();
            if len < fmt_padded_end {
                assert_passthrough_untouched(prefix.clone());
            } else {
                let _ = normalize_nonstandard_pcm_wav(prefix.clone());
            }
            let _ = decode_bytes_with_hint(prefix, Some("wav"));
        }

        let mut huge_fmt = test_wav(&samples, 16_000, 1, 26);
        huge_fmt[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_passthrough_untouched(huge_fmt.clone());
        assert!(decode_bytes_with_hint(huge_fmt, Some("wav")).is_err());

        let mut huge_junk = test_wav(&samples, 16_000, 1, 26);
        let mut with_junk = Vec::new();
        with_junk.extend_from_slice(&huge_junk[..12]);
        push_test_chunk(&mut with_junk, b"JUNK", b"1234");
        let junk_size_offset = 12 + 4;
        with_junk[junk_size_offset..junk_size_offset + 4]
            .copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        with_junk.extend_from_slice(&huge_junk[12..]);
        huge_junk = with_junk;
        assert_passthrough_untouched(huge_junk.clone());
        assert!(decode_bytes_with_hint(huge_junk, Some("wav")).is_err());
    }

    #[test]
    fn se_paths_decode_nonstandard_pcm_wav_from_disk_and_loader() {
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        use crate::engine::{AudioLoader, Engine};

        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-scratch/decode_nonstandard_wav")
            .join(format!("{}-{unique}", std::process::id()));
        std::fs::create_dir_all(scratch.join("SE")).expect("create scratch SE dir");

        let samples = pcm_samples(900, 1);
        let wav26 = test_wav(&samples, 44_100, 1, 26);
        let wav27 = test_wav(&samples, 44_100, 1, 27);
        std::fs::write(scratch.join("SE/jump26.wav"), &wav26).expect("write jump26.wav");
        std::fs::write(scratch.join("SE/jump27.wav"), &wav27).expect("write jump27.wav");

        let expected = decode_bytes_with_hint(test_wav(&samples, 44_100, 1, 16), Some("wav"))
            .expect("standard reference");
        let from_disk = decode_file(scratch.join("SE/jump26.wav")).expect("decode_file ckSize=26");
        assert_eq!(from_disk.samples, expected.samples);
        assert_eq!(from_disk.frames(), 900);

        let mut engine = Engine::null_with_overlays(&scratch, Vec::new());
        assert_eq!(engine.prewarm_se(&["SE/jump26.wav", "SE/jump27.wav"]), 2);
        engine
            .play_se_with_options("SE/jump26.wav", 1.0, 0, 1.0)
            .expect("engine play_se on disk ckSize=26");
        assert_eq!(engine.se_count(), 1);

        let mut pak = HashMap::new();
        pak.insert("SE/pak_jump26.wav".to_owned(), wav26);
        pak.insert("SE/pak_noext".to_owned(), wav27);
        let pak = Arc::new(pak);
        let loader: AudioLoader = Arc::new(move |key: &str| {
            pak.get(key)
                .cloned()
                .ok_or_else(|| AudioError::Io(format!("not in pak: {key}")))
        });
        let empty_root = scratch.join("no_loose_files");
        let mut pak_engine = Engine::null_with_loader(48_000, 2, loader);
        pak_engine.set_asset_root(&empty_root);
        assert_eq!(pak_engine.prewarm_se(&["SE/pak_jump26.wav"]), 1);
        pak_engine
            .play_se_with_options("SE/pak_jump26.wav", 1.0, 0, 1.0)
            .expect("engine play_se from loader bytes ckSize=26");
        assert_eq!(pak_engine.se_count(), 1);
        pak_engine
            .play_se("SE/pak_noext")
            .expect("engine play_se from loader bytes without extension");

        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn decode_file_sniffs_riff_wave_magic_without_wav_extension() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-scratch/decode_sniff_magic")
            .join(format!("{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&scratch).expect("create scratch dir");

        let samples = pcm_samples(640, 2);
        let standard_bytes = test_wav(&samples, 44_100, 2, 16);
        let expected =
            decode_bytes_with_hint(standard_bytes.clone(), Some("wav")).expect("standard ref");
        let wav26 = build_test_wav(
            &samples,
            44_100,
            2,
            1,
            26,
            &[(b"JUNK", b"pad")],
            &[(b"LIST", b"end")],
        );

        let bin_path = scratch.join("sound.bin");
        let noext_path = scratch.join("sound_noext");
        let upper_path = scratch.join("SOUND.WAV");
        let std_path = scratch.join("standard.bin");
        let ogg_magic_path = scratch.join("not_wav.ogg");

        std::fs::write(&bin_path, &wav26).expect("write .bin");
        std::fs::write(&noext_path, &wav26).expect("write noext");
        std::fs::write(&upper_path, &wav26).expect("write .WAV");
        std::fs::write(&std_path, &standard_bytes).expect("write standard .bin");
        std::fs::write(
            &ogg_magic_path,
            b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00",
        )
        .expect("write non-wav");

        // Verify sniffing avoids full-file buffering on standard WAV and non-WAV files.
        let mut std_file = File::open(&std_path).expect("open standard");
        assert!(!file_needs_pcm_wav_normalization(&mut std_file).expect("sniff standard"));
        let mut ogg_file = File::open(&ogg_magic_path).expect("open ogg");
        assert!(!file_needs_pcm_wav_normalization(&mut ogg_file).expect("sniff ogg"));
        let mut nonstd_file = File::open(&bin_path).expect("open nonstd");
        assert!(file_needs_pcm_wav_normalization(&mut nonstd_file).expect("sniff nonstd"));

        for path in [&bin_path, &noext_path, &upper_path, &std_path] {
            let decoded = decode_file(path)
                .unwrap_or_else(|e| panic!("decode_file {} failed: {e}", path.display()));
            assert_eq!(decoded.sample_rate, expected.sample_rate);
            assert_eq!(decoded.channels, expected.channels);
            assert_eq!(decoded.frames(), expected.frames());
            assert_eq!(decoded.samples, expected.samples);
        }

        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn patched_wav_media_source_matches_normalized_bytes_across_reads_and_seeks() {
        let samples = pcm_samples(320, 2);
        let pre: &[(&[u8; 4], &[u8])] = &[(b"JUNK", b"abc"), (b"LIST", b"INFOtail")];
        let post: &[(&[u8; 4], &[u8])] = &[(b"smpl", b"1234567"), (b"LIST", b"odd")];
        let raw = build_test_wav(&samples, 44_100, 2, 1, 27, pre, post);
        let expected =
            normalize_nonstandard_pcm_wav_slice(&raw).expect("non-standard WAV normalizes");
        let (fmt_payload_start, tail_start) = nonstandard_pcm_wav_span(&raw).expect("span located");
        let patch = PcmWavPatch::new(
            raw.len() as u64,
            fmt_payload_start as u64,
            tail_start as u64,
        )
        .expect("valid patch");

        // Full sequential read with varied chunk sizes (1, 3, 7, 13, 64 bytes).
        for chunk in [1usize, 3, 7, 13, 64, expected.len() + 16] {
            let mut src = PatchedWavMediaSource::new(Cursor::new(raw.clone()), patch);
            assert_eq!(src.byte_len(), Some(expected.len() as u64));
            assert!(src.is_seekable());
            let mut got = Vec::new();
            let mut buf = vec![0u8; chunk];
            loop {
                let n = src.read(&mut buf).expect("read patched wav");
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
            }
            assert_eq!(got, expected, "chunk={chunk} mismatch");
        }

        // Targeted seeks into every region boundary (Start / Current / End / negative).
        let mut src = PatchedWavMediaSource::new(Cursor::new(raw), patch);
        let key_offsets = [
            0usize,
            3,
            4,
            5,
            7,
            8,
            fmt_payload_start - 5,
            fmt_payload_start - 4,
            fmt_payload_start - 1,
            fmt_payload_start,
            fmt_payload_start + 15,
            fmt_payload_start + 16,
            fmt_payload_start + 17,
            expected.len().saturating_sub(1),
        ];
        for &off in &key_offsets {
            let pos = src.seek(SeekFrom::Start(off as u64)).expect("seek start");
            assert_eq!(pos, off as u64);
            let mut win = [0u8; 9];
            let n = src.read(&mut win).expect("read window");
            let end = (off + win.len()).min(expected.len());
            assert_eq!(n, end - off, "offset={off} length mismatch");
            assert_eq!(
                &win[..n],
                &expected[off..end],
                "offset={off} bytes mismatch"
            );
        }

        // Relative seeks forward/backward and end-relative seek.
        assert_eq!(src.seek(SeekFrom::Start(2)).unwrap(), 2);
        assert_eq!(src.seek(SeekFrom::Current(3)).unwrap(), 5);
        let mut b = [0u8; 4];
        let n = src.read(&mut b).unwrap();
        assert_eq!(&b[..n], &expected[5..9]);
        assert_eq!(src.seek(SeekFrom::Current(-6)).unwrap(), 3);
        let n = src.read(&mut b).unwrap();
        assert_eq!(&b[..n], &expected[3..7]);

        assert_eq!(
            src.seek(SeekFrom::End(-8)).unwrap(),
            (expected.len() - 8) as u64
        );
        let mut tail = [0u8; 16];
        let n = src.read(&mut tail).unwrap();
        assert_eq!(n, 8);
        assert_eq!(&tail[..n], &expected[expected.len() - 8..]);

        assert_eq!(
            src.seek(SeekFrom::End(4)).unwrap(),
            expected.len() as u64 + 4
        );
        assert_eq!(src.read(&mut tail).unwrap(), 0);
        assert!(src.seek(SeekFrom::Start(0)).is_ok());
        assert!(src.seek(SeekFrom::Current(-1)).is_err());
        assert!(src
            .seek(SeekFrom::End(-(expected.len() as i64) - 1))
            .is_err());
    }

    #[test]
    fn normalize_nonstandard_pcm_wav_slice_enforces_size_cap() {
        let samples = pcm_samples(64, 1);
        let wav26 = test_wav(&samples, 44_100, 1, 26);
        assert!(normalize_nonstandard_pcm_wav_slice_with_limit(&wav26, wav26.len() - 1).is_none());
        assert!(normalize_nonstandard_pcm_wav_slice_with_limit(&wav26, wav26.len()).is_some());
        assert_eq!(MAX_WAV_NORMALIZE_BYTES, 128 * 1024 * 1024);
    }

    #[test]
    fn retail_se_directory_decodes_all_214() {
        use std::path::PathBuf;

        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let data_root = std::env::var_os("WOLF_DATA_ROOT")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| repo_root.join("work/Data"));
        let se_dir = data_root.join("SE");
        if !se_dir.is_dir() {
            eprintln!(
                "skipping retail_se_directory_decodes_all_214: SE directory missing at {}",
                se_dir.display()
            );
            return;
        }

        let mut files: Vec<PathBuf> = std::fs::read_dir(&se_dir)
            .expect("read SE directory")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.is_file())
            .filter(|path| {
                path.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| {
                        matches!(
                            e.to_ascii_lowercase().as_str(),
                            "wav" | "mp3" | "ogg" | "flac"
                        )
                    })
                    .unwrap_or(false)
            })
            .collect();
        files.sort();
        assert_eq!(
            files.len(),
            214,
            "expected 214 audio files in {}",
            se_dir.display()
        );

        let mut disk_ok = 0usize;
        let mut failures: Vec<String> = Vec::new();
        for path in &files {
            match decode_file(path) {
                Ok(audio) => {
                    if audio.sample_rate == 0 || audio.channels == 0 || audio.samples.is_empty() {
                        failures.push(format!("{}: empty decoded audio", path.display()));
                    } else {
                        disk_ok += 1;
                    }
                }
                Err(err) => failures.push(format!("{}: {err}", path.display())),
            }
        }
        assert!(
            failures.is_empty(),
            "SE decode_file failures ({}):\n{}",
            failures.len(),
            failures.join("\n")
        );
        assert_eq!(disk_ok, 214);

        let wav_files: Vec<&PathBuf> = files
            .iter()
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
            })
            .collect();
        let mut wav_bytes_ok = 0usize;
        for path in &wav_files {
            let bytes = std::fs::read(path).expect("read wav bytes");
            let decoded = decode_bytes_with_hint(bytes, Some("wav"))
                .unwrap_or_else(|err| panic!("decode_bytes_with_hint {}: {err}", path.display()));
            assert!(decoded.sample_rate > 0 && decoded.channels > 0);
            assert!(!decoded.samples.is_empty());
            wav_bytes_ok += 1;
        }
        eprintln!(
            "SE decode summary: decode_file {disk_ok}/{} OK; decode_bytes_with_hint {wav_bytes_ok}/{} WAV OK",
            files.len(),
            wav_files.len()
        );

        for name in [
            "(Action)jump.wav",
            "\u{ff08}Action\u{ff09}\u{8df3}\u{306d}.wav",
        ] {
            let path = se_dir.join(name);
            assert!(path.is_file(), "missing target SE file {}", path.display());
            let from_disk = decode_file(&path).expect("decode target via decode_file");
            let raw_bytes = std::fs::read(&path).expect("read target bytes");
            let from_bytes = decode_bytes_with_hint(raw_bytes, Some("wav"))
                .expect("decode target via decode_bytes_with_hint");
            for audio in [&from_disk, &from_bytes] {
                assert_eq!(audio.sample_rate, 44_100);
                assert_eq!(audio.channels, 1);
                assert_eq!(audio.samples.len(), 36_824);
                assert_eq!(audio.frames(), 36_824);
                assert!((audio.duration_secs() - 36_824.0 / 44_100.0).abs() < 1e-3);
                assert!(audio.samples.iter().any(|&s| s.abs() > 1e-3));
            }
            assert_eq!(from_disk.samples, from_bytes.samples);
        }
    }

    mod non_progress_guard_tests {
        use super::*;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use symphonia::core::audio::{AudioBuffer, AudioSpec, Channels, GenericAudioBufferRef};
        use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoder, FinalizeResult};
        use symphonia::core::codecs::CodecInfo;
        use symphonia::core::errors::{Error as SymphoniaError, Result as SymphoniaResult};
        use symphonia::core::formats::{
            FormatInfo, FormatReader, MediaInfo, SeekMode, SeekTo, SeekedTo, Track, FORMAT_ID_NULL,
        };
        use symphonia::core::meta::{Metadata, MetadataLog};
        use symphonia::core::packet::{Packet, PacketRef};
        use symphonia::core::units::{Duration, Timestamp};

        #[derive(Clone, Copy)]
        enum MockStep {
            OtherTrack,
            DecodeError,
            ResetRequired,
            ZeroFrames,
            ValidFrames(usize),
            Eof,
        }

        struct MockReader {
            format_info: FormatInfo,
            media_info: MediaInfo,
            metadata: MetadataLog,
            tracks: Vec<Track>,
            target_track_id: u32,
            script: Vec<MockStep>,
            repeat_last: bool,
            index: usize,
            reads: Arc<AtomicUsize>,
        }

        impl MockReader {
            fn new(
                target_track_id: u32,
                script: Vec<MockStep>,
                repeat_last: bool,
                reads: Arc<AtomicUsize>,
            ) -> Self {
                Self {
                    format_info: FormatInfo {
                        format: FORMAT_ID_NULL,
                        short_name: "mock",
                        long_name: "mock format",
                    },
                    media_info: MediaInfo::default(),
                    metadata: MetadataLog::default(),
                    tracks: vec![Track::new(target_track_id)],
                    target_track_id,
                    script,
                    repeat_last,
                    index: 0,
                    reads,
                }
            }
        }

        impl FormatReader for MockReader {
            fn format_info(&self) -> &FormatInfo {
                &self.format_info
            }
            fn media_info(&self) -> &MediaInfo {
                &self.media_info
            }
            fn metadata(&mut self) -> Metadata<'_> {
                self.metadata.metadata()
            }
            fn seek(&mut self, _mode: SeekMode, _to: SeekTo) -> SymphoniaResult<SeekedTo> {
                Err(SymphoniaError::Unsupported("mock seek"))
            }
            fn tracks(&self) -> &[Track] {
                &self.tracks
            }
            fn next_packet(&mut self) -> SymphoniaResult<Option<Packet>> {
                let step = if self.index < self.script.len() {
                    let s = self.script[self.index];
                    self.index += 1;
                    s
                } else if self.repeat_last {
                    *self.script.last().unwrap_or(&MockStep::Eof)
                } else {
                    MockStep::Eof
                };
                if matches!(step, MockStep::Eof) {
                    return Ok(None);
                }
                self.reads.fetch_add(1, Ordering::SeqCst);
                let (track_id, tag) = match step {
                    MockStep::OtherTrack => (self.target_track_id.wrapping_add(1), 0u8),
                    MockStep::DecodeError => (self.target_track_id, 1u8),
                    MockStep::ResetRequired => (self.target_track_id, 2u8),
                    MockStep::ZeroFrames => (self.target_track_id, 3u8),
                    MockStep::ValidFrames(n) => (self.target_track_id, 100u8 + (n as u8)),
                    MockStep::Eof => unreachable!(),
                };
                Ok(Some(Packet::new(
                    track_id,
                    Timestamp::new(0),
                    Duration::ZERO,
                    vec![tag],
                )))
            }
            fn into_inner<'s>(self: Box<Self>) -> MediaSourceStream<'s>
            where
                Self: 's,
            {
                MediaSourceStream::new(Box::new(Cursor::new(Vec::<u8>::new())), Default::default())
            }
        }

        struct MockDecoder {
            codec_info: CodecInfo,
            params: AudioCodecParameters,
            buf: AudioBuffer<f32>,
            resets: Arc<AtomicUsize>,
        }

        impl MockDecoder {
            fn new(resets: Arc<AtomicUsize>) -> Self {
                let spec = AudioSpec::new(48_000, Channels::Discrete(1));
                let mut params = AudioCodecParameters::new();
                params
                    .with_sample_rate(48_000)
                    .with_channels(Channels::Discrete(1));
                Self {
                    codec_info: CodecInfo {
                        short_name: "mock",
                        long_name: "mock decoder",
                        profiles: &[],
                    },
                    params,
                    buf: AudioBuffer::new(spec, 64),
                    resets,
                }
            }
        }

        impl AudioDecoder for MockDecoder {
            fn reset(&mut self) {
                self.resets.fetch_add(1, Ordering::SeqCst);
                self.buf.clear();
            }
            fn codec_info(&self) -> &CodecInfo {
                &self.codec_info
            }
            fn codec_params(&self) -> &AudioCodecParameters {
                &self.params
            }
            fn decode_ref(
                &mut self,
                packet: &PacketRef<'_>,
            ) -> SymphoniaResult<GenericAudioBufferRef<'_>> {
                match packet.data.first().copied().unwrap_or(1) {
                    1 => {
                        self.buf.clear();
                        Err(SymphoniaError::DecodeError("corrupted packet"))
                    }
                    2 => {
                        self.buf.clear();
                        Err(SymphoniaError::ResetRequired)
                    }
                    3 => {
                        self.buf.clear();
                        Ok(GenericAudioBufferRef::F32(&self.buf))
                    }
                    code if code >= 100 => {
                        let frames = usize::from(code - 100);
                        self.buf.resize_with_sample(frames, 0.25);
                        Ok(GenericAudioBufferRef::F32(&self.buf))
                    }
                    _ => Err(SymphoniaError::DecodeError("unexpected")),
                }
            }
            fn finalize(&mut self) -> FinalizeResult {
                FinalizeResult::default()
            }
            fn last_decoded(&self) -> GenericAudioBufferRef<'_> {
                GenericAudioBufferRef::F32(&self.buf)
            }
        }

        #[test]
        fn decode_packets_bounds_continuous_non_progress_conditions() {
            for (name, step, expect_resets) in [
                ("DecodeError", MockStep::DecodeError, 0usize),
                ("ZeroFrames", MockStep::ZeroFrames, 0usize),
                ("OtherTrack", MockStep::OtherTrack, 0usize),
                (
                    "ResetRequired",
                    MockStep::ResetRequired,
                    MAX_CONSECUTIVE_NON_PROGRESS,
                ),
            ] {
                let reads = Arc::new(AtomicUsize::new(0));
                let resets = Arc::new(AtomicUsize::new(0));
                let mut reader = MockReader::new(0, vec![step], true, Arc::clone(&reads));
                let mut decoder = MockDecoder::new(Arc::clone(&resets));
                let params = decoder.params.clone();

                let res = decode_packets(&mut reader, &mut decoder, 0, &params, None, None);
                assert!(
                    matches!(res, Err(AudioError::Empty(_))),
                    "{name}: expected Empty error, got {res:?}"
                );
                assert_eq!(
                    reads.load(Ordering::SeqCst),
                    MAX_CONSECUTIVE_NON_PROGRESS,
                    "{name}: decode loop must stop at MAX_CONSECUTIVE_NON_PROGRESS"
                );
                assert_eq!(
                    resets.load(Ordering::SeqCst),
                    expect_resets,
                    "{name}: unexpected decoder.reset() count"
                );
            }
        }

        #[test]
        fn decode_packets_resets_counter_on_valid_frames_and_calls_decoder_reset() {
            let reads = Arc::new(AtomicUsize::new(0));
            let resets = Arc::new(AtomicUsize::new(0));
            let mut script = Vec::new();
            // 200 ResetRequired -> valid packet (resets counter!) -> 200 DecodeError -> valid packet -> EOF.
            script.extend(std::iter::repeat_n(MockStep::ResetRequired, 200));
            script.push(MockStep::ValidFrames(4));
            script.extend(std::iter::repeat_n(MockStep::DecodeError, 200));
            script.push(MockStep::ValidFrames(4));

            let mut reader = MockReader::new(0, script, false, Arc::clone(&reads));
            let mut decoder = MockDecoder::new(Arc::clone(&resets));
            let params = decoder.params.clone();

            let decoded = decode_packets(&mut reader, &mut decoder, 0, &params, None, None)
                .expect("interleaved errors below cap must still decode");
            assert_eq!(decoded.frames(), 8);
            assert_eq!(resets.load(Ordering::SeqCst), 200);
            assert_eq!(reads.load(Ordering::SeqCst), 402);
        }
    }
}
