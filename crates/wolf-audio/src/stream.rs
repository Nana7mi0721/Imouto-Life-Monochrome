//! Bounded-memory background streaming decoder for BGM and BGS tracks.
//!
//! Instead of retaining an entire decoded BGM/BGS track in memory (which can exceed
//! 80–120 MiB per track for long OGG/MP3 files), [`StreamingAudio`] decodes packets on a
//! dedicated background thread into a fixed-capacity interleaved `f32` ring buffer
//! strictly bounded below 2 MiB per active voice.

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{TimeBase, Timestamp};

use crate::decode::{
    check_stream_format, downmix_channel, normalize_nonstandard_pcm_wav_slice,
    open_file_media_source, read_loop_tags, validate_channel_count, validate_sample_rate,
    MAX_CHANNELS, MAX_CONSECUTIVE_NON_PROGRESS,
};
use crate::AudioError;

/// Maximum number of interleaved `f32` samples held in each streaming voice's ring buffer.
///
/// 65,536 `f32` samples = 256 KiB (~0.68 s of 48 kHz stereo audio), keeping total per-track
/// resident memory well under the 2 MiB budget even with decoder state and scratch buffers.
pub const STREAM_RING_CAPACITY_SAMPLES: usize = 65_536;

/// Upper bound on interleaved `f32` samples accepted from a single decoded packet.
///
/// 1,048,576 `f32` samples = 4 MiB (~5.4 s of 48 kHz stereo audio), well above any
/// legitimate codec packet while guarding against malformed headers causing OOM.
pub(crate) const MAX_STREAM_PACKET_SAMPLES: usize = 1_048_576;

/// Target number of frames decoded synchronously during [`StreamingAudio::open_file`] /
/// [`StreamingAudio::open_bytes`] before spawning the background decoder thread, so immediate
/// offline renders and the first audio callback read real decoded PCM without racing startup.
pub const STREAM_PREFILL_FRAMES: usize = 4_096;

/// Batch size (in frames) pulled per refill by [`StreamVoiceSource`].
const LOCAL_BATCH_FRAMES: usize = 256;

/// Upper bound on source frames consumed per output sample in [`StreamVoiceSource::advance`].
///
/// Accommodates the maximum valid resampling and pitch ratio (`384_000 / 4_000 * 4.0 = 384`)
/// while preventing extreme or malformed ratios from looping millions of times on the RT thread.
const MAX_ADVANCE_FRAMES_PER_SAMPLE: usize = 512;

/// Bounded sleep interval when the streaming ring buffer is full.
///
/// The 256 KiB ring holds > 680 ms of 48 kHz stereo PCM (> 350 ms even at 44.1 kHz
/// stereo / 2x pitch), so a 5 ms wake bound lets the real-time `pop_batch(..., false)`
/// path avoid `Condvar` syscalls without risking underruns or hung decoder threads.
const DECODER_FULL_WAIT: Duration = Duration::from_millis(5);

/// Live count of background streaming decoder threads across the process.
static ACTIVE_DECODER_THREADS: AtomicUsize = AtomicUsize::new(0);

/// Explicit loop region in source frames (`start` inclusive, `end` exclusive).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct StreamLoop {
    /// Loop start frame (inclusive).
    pub start: u64,
    /// Optional loop end frame (exclusive). When `None`, loops at container EOF.
    pub end: Option<u64>,
}

/// Wrapper implementing `AsRef<[u8]>` so `Cursor<SharedBytes>` satisfies Symphonia's `MediaSource`.
#[derive(Clone)]
struct SharedBytes(Arc<Vec<u8>>);

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

#[cfg(test)]
thread_local! {
    static BYTES_NORMALIZE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn normalize_bytes_origin(data: &[u8]) -> Option<Vec<u8>> {
    #[cfg(test)]
    BYTES_NORMALIZE_CALLS.with(|c| c.set(c.get() + 1));
    normalize_nonstandard_pcm_wav_slice(data)
}

#[derive(Clone)]
enum StreamOrigin {
    File(PathBuf),
    Bytes {
        data: Arc<Vec<u8>>,
        ext: Option<String>,
    },
}

impl StreamOrigin {
    /// Normalize non-standard PCM WAV headers once on construction so looping `reopen()`
    /// calls share the prepared `Arc<Vec<u8>>` without reallocating on every loop.
    fn from_bytes(data: Arc<Vec<u8>>, ext: Option<&str>) -> Self {
        if let Some(normalized) = normalize_bytes_origin(&data) {
            StreamOrigin::Bytes {
                data: Arc::new(normalized),
                ext: Some("wav".to_owned()),
            }
        } else {
            StreamOrigin::Bytes {
                data,
                ext: ext.map(str::to_owned),
            }
        }
    }

    fn open_source(&self) -> Result<(Box<dyn MediaSource>, Hint), AudioError> {
        let mut hint = Hint::new();
        match self {
            StreamOrigin::File(path) => {
                let (source, is_normalized_wav) = open_file_media_source(path)?;
                if is_normalized_wav {
                    hint.with_extension("wav");
                } else if let Some(ext) = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .filter(|s| !s.is_empty())
                {
                    hint.with_extension(ext);
                }
                Ok((source, hint))
            }
            StreamOrigin::Bytes { data, ext } => {
                if let Some(ext) = ext.as_deref().filter(|s| !s.is_empty()) {
                    hint.with_extension(ext);
                }
                Ok((Box::new(Cursor::new(SharedBytes(Arc::clone(data)))), hint))
            }
        }
    }
}

/// Lock-free single-producer, single-consumer fixed-capacity interleaved `f32` ring buffer.
///
/// Stores samples as `AtomicU32` bit patterns (`f32::to_bits` / `from_bits`) so both
/// producer and consumer share the backing slice with `#![forbid(unsafe_code)]`.
/// Indices live in `0..2 * capacity_frames` (double-range indexing), supporting any
/// `capacity_frames >= 1` (including non-power-of-two channel counts) without losing a
/// sentinel slot or risking `usize` wraparound jumps.
struct SpscRingBuffer {
    data: Box<[AtomicU32]>,
    channels: usize,
    capacity_frames: usize,
    /// Double-range read cursor in `0..2 * capacity_frames` (owned by consumer).
    read_idx: AtomicUsize,
    /// Double-range write cursor in `0..2 * capacity_frames` (owned by producer).
    write_idx: AtomicUsize,
}

impl SpscRingBuffer {
    fn new(channels: usize) -> Self {
        Self::with_capacity_frames(
            (STREAM_RING_CAPACITY_SAMPLES / channels.max(1)).max(1),
            channels,
        )
    }

    fn with_capacity_frames(capacity_frames: usize, channels: usize) -> Self {
        let channels = channels.max(1);
        let capacity_frames = capacity_frames.max(1);
        let total_samples = capacity_frames * channels;
        let data: Box<[AtomicU32]> = (0..total_samples).map(|_| AtomicU32::new(0)).collect();
        SpscRingBuffer {
            data,
            channels,
            capacity_frames,
            read_idx: AtomicUsize::new(0),
            write_idx: AtomicUsize::new(0),
        }
    }

    fn capacity_samples(&self) -> usize {
        self.data.len()
    }

    #[inline]
    fn span(&self) -> usize {
        self.capacity_frames * 2
    }

    #[inline]
    fn used_frames(&self, read: usize, write: usize) -> usize {
        if write >= read {
            write - read
        } else {
            self.span() - read + write
        }
    }

    #[inline]
    fn slot(&self, idx: usize) -> usize {
        if idx >= self.capacity_frames {
            idx - self.capacity_frames
        } else {
            idx
        }
    }

    #[inline]
    fn advance(&self, idx: usize, delta: usize) -> usize {
        let next = idx + delta;
        let span = self.span();
        if next >= span {
            next - span
        } else {
            next
        }
    }

    fn free_frames(&self) -> usize {
        let r = self.read_idx.load(Ordering::Acquire);
        let w = self.write_idx.load(Ordering::Acquire);
        self.capacity_frames - self.used_frames(r, w)
    }

    /// Producer-only: push up to `interleaved.len() / channels` frames without locking.
    fn push_frames(&self, interleaved: &[f32]) -> usize {
        let avail_frames = interleaved.len() / self.channels;
        if avail_frames == 0 {
            return 0;
        }
        // Only the producer writes `write_idx`, so Relaxed load is valid here.
        let w = self.write_idx.load(Ordering::Relaxed);
        let r = self.read_idx.load(Ordering::Acquire);
        let used = self.used_frames(r, w);
        let to_push = avail_frames.min(self.capacity_frames - used);
        if to_push == 0 {
            return 0;
        }

        let write_frame = self.slot(w);
        let first_frames = to_push.min(self.capacity_frames - write_frame);
        let first_samples = first_frames * self.channels;
        let dst_start = write_frame * self.channels;
        for (dst, &src) in self.data[dst_start..dst_start + first_samples]
            .iter()
            .zip(&interleaved[..first_samples])
        {
            dst.store(src.to_bits(), Ordering::Relaxed);
        }

        let second_frames = to_push - first_frames;
        if second_frames > 0 {
            let second_samples = second_frames * self.channels;
            for (dst, &src) in self.data[..second_samples]
                .iter()
                .zip(&interleaved[first_samples..first_samples + second_samples])
            {
                dst.store(src.to_bits(), Ordering::Relaxed);
            }
        }

        let new_w = self.advance(w, to_push);
        self.write_idx.store(new_w, Ordering::Release);
        to_push
    }

    /// Consumer-only: pop up to `dst.len() / channels` frames without locking.
    fn pop_frames(&self, dst: &mut [f32]) -> usize {
        let want_frames = dst.len() / self.channels;
        if want_frames == 0 {
            return 0;
        }
        // Only the consumer writes `read_idx`, so Relaxed load is valid here.
        let r = self.read_idx.load(Ordering::Relaxed);
        let w = self.write_idx.load(Ordering::Acquire);
        let used = self.used_frames(r, w);
        let to_pop = want_frames.min(used);
        if to_pop == 0 {
            return 0;
        }

        let read_frame = self.slot(r);
        let first_frames = to_pop.min(self.capacity_frames - read_frame);
        let first_samples = first_frames * self.channels;
        let src_start = read_frame * self.channels;
        for (out, src) in dst[..first_samples]
            .iter_mut()
            .zip(&self.data[src_start..src_start + first_samples])
        {
            *out = f32::from_bits(src.load(Ordering::Relaxed));
        }

        let second_frames = to_pop - first_frames;
        if second_frames > 0 {
            let second_samples = second_frames * self.channels;
            for (out, src) in dst[first_samples..first_samples + second_samples]
                .iter_mut()
                .zip(&self.data[..second_samples])
            {
                *out = f32::from_bits(src.load(Ordering::Relaxed));
            }
        }

        let new_r = self.advance(r, to_pop);
        self.read_idx.store(new_r, Ordering::Release);
        to_pop
    }
}

struct StreamShared {
    /// Lock-free SPSC ring buffer (RT audio callback touches only this and atomics).
    ring: SpscRingBuffer,
    /// Used exclusively by background decoder backpressure and offline `wait == true`
    /// rendering to coordinate `Condvar` sleeps; never acquired on the RT path.
    wake_mu: Mutex<()>,
    not_full: Condvar,
    not_empty: Condvar,
    eof: AtomicBool,
    cancel: AtomicBool,
    worker_exited: Arc<AtomicBool>,
}

struct ThreadGuard {
    shared: Arc<StreamShared>,
}

impl ThreadGuard {
    fn enter(shared: Arc<StreamShared>) -> Self {
        ACTIVE_DECODER_THREADS.fetch_add(1, Ordering::AcqRel);
        ThreadGuard { shared }
    }
}

impl Drop for ThreadGuard {
    fn drop(&mut self) {
        self.shared.eof.store(true, Ordering::Release);
        // Decrement the global counter before publishing `worker_exited` so any observer
        // seeing `worker_exited == true` also sees the updated process-wide count.
        ACTIVE_DECODER_THREADS.fetch_sub(1, Ordering::AcqRel);
        self.shared.worker_exited.store(true, Ordering::Release);
        // Hold `wake_mu` briefly so an offline consumer cannot miss this final notification.
        let _guard = self
            .shared
            .wake_mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.shared.not_empty.notify_all();
    }
}

fn validate_packet_samples(packet_samples: usize, channels: usize) -> Result<(), AudioError> {
    if packet_samples > MAX_STREAM_PACKET_SAMPLES {
        return Err(AudioError::Limit(format!(
            "decoded packet of {packet_samples} samples exceeds the \
             {MAX_STREAM_PACKET_SAMPLES}-sample cap"
        )));
    }
    if channels == 0 || !packet_samples.is_multiple_of(channels) {
        return Err(AudioError::Limit(format!(
            "decoded packet of {packet_samples} samples is not a whole number of \
             {channels}-channel frames"
        )));
    }
    Ok(())
}

fn append_prefill_chunk(
    prefill: &mut Vec<f32>,
    overflow: &mut Vec<f32>,
    chunk: &[f32],
    channels: usize,
) {
    let ch = channels.max(1);
    let ring_cap_frames = (STREAM_RING_CAPACITY_SAMPLES / ch).max(1);
    let max_prefill_samples = ring_cap_frames * ch;
    let room = max_prefill_samples.saturating_sub(prefill.len());
    let take = chunk.len().min(room);
    prefill.extend_from_slice(&chunk[..take]);
    if take < chunk.len() {
        let rest = &chunk[take..];
        let overflow_room = MAX_STREAM_PACKET_SAMPLES.saturating_sub(overflow.len());
        let overflow_take = rest.len().min(overflow_room);
        overflow.extend_from_slice(&rest[..overflow_take]);
    }
}

struct ProbedStream {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    start_ts: Timestamp,
    tag_loop_start: Option<u64>,
    tag_loop_length: Option<u64>,
    header_rate: u32,
    header_channels: usize,
}

fn probe_stream(origin: &StreamOrigin) -> Result<ProbedStream, AudioError> {
    let (source, hint) = origin.open_source()?;
    let mss = MediaSourceStream::new(source, Default::default());

    let mut format: Box<dyn FormatReader> = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| AudioError::Unsupported(format!("probe: {e}")))?;

    let (tag_loop_start, tag_loop_length) = read_loop_tags(&mut format);

    let (track_id, params, time_base, start_ts) = {
        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| AudioError::Unsupported("no audio track found".into()))?;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .cloned()
            .ok_or_else(|| AudioError::Unsupported("track has no audio codec parameters".into()))?;
        (track.id, params, track.time_base, track.start_ts)
    };

    let header_rate = params.sample_rate.unwrap_or(0);
    let header_channels = params.channels.as_ref().map(|c| c.count()).unwrap_or(0);
    if header_rate != 0 {
        validate_sample_rate(header_rate)?;
    }
    if header_channels != 0 {
        validate_channel_count(header_channels)?;
    }

    let decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| AudioError::Unsupported(format!("decoder: {e}")))?;

    Ok(ProbedStream {
        format,
        decoder,
        track_id,
        time_base,
        start_ts,
        tag_loop_start,
        tag_loop_length,
        header_rate,
        header_channels,
    })
}

enum StepOutcome {
    /// Decoded `emit_frames` frames starting at `offset_frames` inside `scratch`.
    Frames {
        offset_frames: usize,
        emit_frames: usize,
    },
    /// Stream permanently ended (non-looping EOF, empty loop, or fatal format error).
    Finished,
}

struct DecoderState {
    origin: StreamOrigin,
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    start_ts: Timestamp,
    fixed_format: Option<(u32, usize)>,
    sample_rate: u32,
    channels: usize,
    looping: bool,
    loop_start: Option<u64>,
    loop_end: Option<u64>,
    decoded_frame: u64,
    skip_frames: u64,
    frames_since_rewind: u64,
    scratch: Vec<f32>,
}

impl DecoderState {
    fn new(
        origin: StreamOrigin,
        probed: ProbedStream,
        looping: bool,
        loop_override: Option<StreamLoop>,
    ) -> Self {
        let (loop_start, loop_end) = match loop_override {
            Some(explicit) => {
                let end = explicit.end.filter(|&e| e > explicit.start);
                (Some(explicit.start), end)
            }
            None => {
                let ls = probed.tag_loop_start;
                let le = match (ls, probed.tag_loop_length) {
                    (Some(start), Some(len)) if len > 0 => Some(start.saturating_add(len)),
                    _ => None,
                };
                (ls, le)
            }
        };

        DecoderState {
            origin,
            format: probed.format,
            decoder: probed.decoder,
            track_id: probed.track_id,
            time_base: probed.time_base,
            start_ts: probed.start_ts,
            fixed_format: None,
            sample_rate: probed.header_rate,
            channels: probed.header_channels,
            looping,
            loop_start,
            loop_end,
            decoded_frame: 0,
            skip_frames: 0,
            frames_since_rewind: 0,
            scratch: Vec::new(),
        }
    }

    fn reopen(&mut self, target_frame: u64) -> Result<(), AudioError> {
        // File-backed non-standard PCM WAVs reopen via `PatchedWavMediaSource<File>`,
        // patching only header bytes on the fly without re-reading the file into RAM.
        let probed = probe_stream(&self.origin)?;
        self.format = probed.format;
        self.decoder = probed.decoder;
        self.track_id = probed.track_id;
        self.time_base = probed.time_base;
        self.start_ts = probed.start_ts;
        self.decoded_frame = 0;
        self.skip_frames = target_frame;
        Ok(())
    }

    fn rewind_to(&mut self, target_frame: u64) -> Result<(), AudioError> {
        // Attempt container-level accurate seek when timebase is 1 tick per audio frame.
        let can_direct_seek = self
            .time_base
            .is_some_and(|tb| tb.numer.get() == 1 && tb.denom.get() == self.sample_rate)
            && self.start_ts.get() >= 0;

        if can_direct_seek {
            if let Some(target_ts_i64) = i64::try_from(target_frame)
                .ok()
                .and_then(|f| self.start_ts.get().checked_add(f))
            {
                if let Ok(seeked) = self.format.seek(
                    SeekMode::Accurate,
                    SeekTo::Timestamp {
                        ts: Timestamp::new(target_ts_i64),
                        track_id: self.track_id,
                    },
                ) {
                    let actual = seeked.actual_ts.get();
                    if actual >= self.start_ts.get() && actual <= target_ts_i64 {
                        self.decoder.reset();
                        let actual_frame = (actual - self.start_ts.get()) as u64;
                        self.decoded_frame = actual_frame;
                        self.skip_frames = target_frame - actual_frame;
                        return Ok(());
                    }
                }
            }
        }

        // Fallback: re-open the underlying MediaSource and skip to `target_frame`.
        self.reopen(target_frame)
    }

    /// Decode the next usable chunk of frames into `self.scratch`, applying skip/loop rules.
    fn next_chunk(&mut self) -> Result<StepOutcome, AudioError> {
        let mut consecutive_non_progress: usize = 0;
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) | Err(_) => {
                    if !self.looping || self.frames_since_rewind == 0 {
                        return Ok(StepOutcome::Finished);
                    }
                    let target = match self.loop_start {
                        Some(start) if start < self.decoded_frame => start,
                        _ => {
                            // Out-of-bounds loop_start tag: fall back to full-track loop.
                            self.loop_start = None;
                            self.loop_end = None;
                            0
                        }
                    };
                    self.frames_since_rewind = 0;
                    if self.rewind_to(target).is_err() {
                        return Ok(StepOutcome::Finished);
                    }
                    continue;
                }
            };

            if packet.track_id != self.track_id {
                consecutive_non_progress += 1;
                if consecutive_non_progress >= MAX_CONSECUTIVE_NON_PROGRESS {
                    return Ok(StepOutcome::Finished);
                }
                continue;
            }

            let decoded = match self.decoder.decode(&packet) {
                Ok(buf) => buf,
                Err(SymphoniaError::DecodeError(_)) => {
                    consecutive_non_progress += 1;
                    if consecutive_non_progress >= MAX_CONSECUTIVE_NON_PROGRESS {
                        return Ok(StepOutcome::Finished);
                    }
                    continue;
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    consecutive_non_progress += 1;
                    if consecutive_non_progress >= MAX_CONSECUTIVE_NON_PROGRESS {
                        return Ok(StepOutcome::Finished);
                    }
                    continue;
                }
                Err(e) => return Err(AudioError::Unsupported(format!("decode: {e}"))),
            };

            let packet_frames = decoded.frames();
            if packet_frames == 0 {
                consecutive_non_progress += 1;
                if consecutive_non_progress >= MAX_CONSECUTIVE_NON_PROGRESS {
                    return Ok(StepOutcome::Finished);
                }
                continue;
            }
            consecutive_non_progress = 0;

            let spec = decoded.spec();
            let rate = spec.rate();
            let ch = spec.channels().count();
            validate_sample_rate(rate)?;
            validate_channel_count(ch)?;
            check_stream_format(&mut self.fixed_format, rate, ch)?;
            self.sample_rate = rate;
            self.channels = ch;

            let packet_samples = decoded.samples_interleaved();
            validate_packet_samples(packet_samples, ch)?;

            self.scratch.resize(packet_samples, 0.0);
            decoded.copy_to_slice_interleaved(&mut self.scratch);

            let mut offset_frames = 0usize;
            let mut remaining_frames = packet_frames;

            // Discard frames skipped after a seek or source reopen.
            if self.skip_frames > 0 {
                let to_skip = usize::try_from(self.skip_frames)
                    .unwrap_or(usize::MAX)
                    .min(remaining_frames);
                offset_frames += to_skip;
                remaining_frames -= to_skip;
                self.skip_frames -= to_skip as u64;
                self.decoded_frame += to_skip as u64;
                if remaining_frames == 0 {
                    continue;
                }
            }

            // Enforce explicit / Vorbis LOOPEND when looping.
            let mut rewound_after = false;
            if self.looping {
                if let Some(end) = self.loop_end {
                    let until_end = end.saturating_sub(self.decoded_frame);
                    if (remaining_frames as u64) >= until_end {
                        remaining_frames = until_end as usize;
                        rewound_after = true;
                    }
                }
            }

            self.decoded_frame += remaining_frames as u64;
            self.frames_since_rewind += remaining_frames as u64;

            if rewound_after {
                let target = self.loop_start.unwrap_or(0);
                if self.frames_since_rewind == 0 {
                    return Ok(StepOutcome::Finished);
                }
                self.frames_since_rewind = 0;
                // Rewind now; the current packet's prefix in `self.scratch` is untouched
                // because `rewind_to` only touches `format`/`decoder`.
                if self.rewind_to(target).is_err() {
                    if remaining_frames == 0 {
                        return Ok(StepOutcome::Finished);
                    }
                    self.looping = false;
                }
            }

            if remaining_frames > 0 {
                return Ok(StepOutcome::Frames {
                    offset_frames,
                    emit_frames: remaining_frames,
                });
            }
        }
    }
}

/// A streaming audio handle backed by a bounded ring buffer and a background decoder thread.
pub struct StreamingAudio {
    sample_rate: u32,
    channels: u16,
    loop_start: Option<u64>,
    loop_end: Option<u64>,
    generation: u64,
    shared: Arc<StreamShared>,
    worker: Option<JoinHandle<()>>,
}

impl StreamingAudio {
    /// Open a streaming track from a disk file.
    pub fn open_file(path: PathBuf, looping: bool, generation: u64) -> Result<Self, AudioError> {
        Self::open_file_with_loop(path, looping, None, generation)
    }

    /// Open a streaming track from a disk file with an optional explicit loop override.
    pub fn open_file_with_loop(
        path: PathBuf,
        looping: bool,
        loop_override: Option<StreamLoop>,
        generation: u64,
    ) -> Result<Self, AudioError> {
        Self::open_origin(StreamOrigin::File(path), looping, loop_override, generation)
    }

    /// Open a streaming track from an in-memory compressed byte buffer.
    pub fn open_bytes(
        data: Arc<Vec<u8>>,
        ext: Option<&str>,
        looping: bool,
        generation: u64,
    ) -> Result<Self, AudioError> {
        Self::open_bytes_with_loop(data, ext, looping, None, generation)
    }

    /// Open a streaming track from in-memory bytes with an optional explicit loop override.
    pub fn open_bytes_with_loop(
        data: Arc<Vec<u8>>,
        ext: Option<&str>,
        looping: bool,
        loop_override: Option<StreamLoop>,
        generation: u64,
    ) -> Result<Self, AudioError> {
        Self::open_origin(
            StreamOrigin::from_bytes(data, ext),
            looping,
            loop_override,
            generation,
        )
    }

    fn open_origin(
        origin: StreamOrigin,
        looping: bool,
        loop_override: Option<StreamLoop>,
        generation: u64,
    ) -> Result<Self, AudioError> {
        let probed = probe_stream(&origin)?;
        let mut state = DecoderState::new(origin, probed, looping, loop_override);

        // Decode an initial chunk synchronously so format validation errors surface on open
        // and immediate offline renders read real decoded PCM without racing thread startup.
        let mut prefill_samples: Vec<f32> = Vec::new();
        let mut overflow_samples: Vec<f32> = Vec::new();
        let mut prefill_frames: usize = 0;
        let mut hit_eof = false;

        // Bound prefill to both STREAM_PREFILL_FRAMES and the ring capacity once channels are known.
        loop {
            match state.next_chunk()? {
                StepOutcome::Frames {
                    offset_frames,
                    emit_frames,
                    ..
                } => {
                    let ch = state.channels;
                    let start = offset_frames * ch;
                    let end = (offset_frames + emit_frames) * ch;
                    append_prefill_chunk(
                        &mut prefill_samples,
                        &mut overflow_samples,
                        &state.scratch[start..end],
                        ch,
                    );
                    prefill_frames += emit_frames;

                    let ring_cap_frames = (STREAM_RING_CAPACITY_SAMPLES / ch).max(1);
                    let target_frames = STREAM_PREFILL_FRAMES.min(ring_cap_frames);
                    if prefill_frames >= target_frames {
                        break;
                    }
                }
                StepOutcome::Finished => {
                    hit_eof = true;
                    break;
                }
            }
        }

        if prefill_frames == 0 || state.channels == 0 || state.sample_rate == 0 {
            return Err(AudioError::Empty("no audio frames decoded".into()));
        }

        let channels_u16 = u16::try_from(state.channels).map_err(|_| {
            AudioError::Limit(format!("channel count {} does not fit u16", state.channels))
        })?;
        let sample_rate = state.sample_rate;
        let loop_start = state.loop_start;
        let loop_end = state.loop_end;

        let ring = SpscRingBuffer::new(state.channels);
        let pushed_frames = ring.push_frames(&prefill_samples);
        if pushed_frames * state.channels < prefill_samples.len() {
            let mut combined = prefill_samples[pushed_frames * state.channels..].to_vec();
            combined.extend_from_slice(&overflow_samples);
            overflow_samples = combined;
        }
        let needs_worker = !hit_eof || !overflow_samples.is_empty();

        let shared = Arc::new(StreamShared {
            ring,
            wake_mu: Mutex::new(()),
            not_full: Condvar::new(),
            not_empty: Condvar::new(),
            eof: AtomicBool::new(!needs_worker),
            cancel: AtomicBool::new(false),
            worker_exited: Arc::new(AtomicBool::new(!needs_worker)),
        });

        let worker = if needs_worker {
            let worker_shared = Arc::clone(&shared);
            let handle = std::thread::Builder::new()
                .name(format!("wolf-audio-stream-{generation}"))
                .spawn(move || {
                    run_decoder_thread(state, worker_shared, overflow_samples, hit_eof);
                })
                .map_err(|e| AudioError::Io(format!("spawn audio decoder thread: {e}")))?;
            Some(handle)
        } else {
            None
        };

        Ok(StreamingAudio {
            sample_rate,
            channels: channels_u16,
            loop_start,
            loop_end,
            generation,
            shared,
            worker,
        })
    }

    /// Sample rate of the decoded audio in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Channel count of the decoded audio.
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Loop start frame if present in tags or override.
    pub fn loop_start(&self) -> Option<u64> {
        self.loop_start
    }

    /// Loop end frame (exclusive) if present in tags or override.
    pub fn loop_end(&self) -> Option<u64> {
        self.loop_end
    }

    /// Monotonic generation token assigned when this stream was opened.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Resident heap size of the bounded PCM ring buffer in bytes.
    pub fn ring_memory_bytes(&self) -> usize {
        self.shared.ring.capacity_samples() * std::mem::size_of::<f32>()
    }

    /// Lock-free, syscall-free cancellation signal safe to call on a real-time audio
    /// callback thread. Only sets the atomic cancellation flag; waking blocked condition
    /// variables is deferred to control-thread [`Self::notify_cancel`] / [`Drop`].
    pub fn cancel_rt(&self) {
        self.shared.cancel.store(true, Ordering::Release);
    }

    /// Complete cancellation on a non-real-time control thread and wake any blocked
    /// background decoder or offline consumer thread immediately.
    pub fn notify_cancel(&self) {
        self.shared.cancel.store(true, Ordering::Release);
        self.shared.eof.store(true, Ordering::Release);
        let _guard = self
            .shared
            .wake_mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.shared.not_full.notify_all();
        self.shared.not_empty.notify_all();
    }

    /// Signal the background decoder thread to stop and wake it immediately (control thread).
    pub fn cancel(&self) {
        self.notify_cancel();
    }

    /// True once the background decoder thread has exited (or no thread was spawned).
    pub fn is_finished(&self) -> bool {
        self.shared.worker_exited.load(Ordering::Acquire)
    }

    /// Instance-scoped exit flag that remains queryable after `StreamingAudio` is dropped.
    #[cfg(test)]
    pub(crate) fn decoder_thread_exited_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.shared.worker_exited)
    }

    /// Cancel and synchronously join the background decoder thread (for deterministic teardown).
    pub fn join(&mut self) {
        self.notify_cancel();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }

    /// Total number of currently live streaming decoder threads across the process.
    pub fn active_decoder_threads() -> usize {
        ACTIVE_DECODER_THREADS.load(Ordering::Acquire)
    }

    /// Pop up to `dst.len() / channels` interleaved frames from the lock-free SPSC ring.
    ///
    /// When `wait == false` (real-time audio callback), performs zero locks, zero spins,
    /// and zero `Condvar` syscalls — only atomic `Acquire`/`Release` index operations.
    /// When `wait == true` (offline rendering), waits on `wake_mu`/`not_empty` for the
    /// background decoder thread to refill.
    /// Returns `(frames_popped, reached_eof)`.
    fn pop_batch(&self, dst: &mut [f32], wait: bool) -> (usize, bool) {
        let popped = self.shared.ring.pop_frames(dst);
        if popped > 0 {
            if wait {
                self.shared.not_full.notify_one();
            }
            return (popped, false);
        }
        if self.shared.cancel.load(Ordering::Acquire) {
            return (0, true);
        }
        if self.shared.eof.load(Ordering::Acquire) {
            // Re-check once after observing EOF so frames published just before EOF
            // are never dropped.
            let final_pop = self.shared.ring.pop_frames(dst);
            return (final_pop, final_pop == 0);
        }
        if !wait {
            return (0, false);
        }

        let mut guard = self
            .shared
            .wake_mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut waited_ms = 0u64;
        loop {
            let popped = self.shared.ring.pop_frames(dst);
            if popped > 0 {
                drop(guard);
                self.shared.not_full.notify_one();
                return (popped, false);
            }
            if self.shared.cancel.load(Ordering::Acquire) {
                return (0, true);
            }
            if self.shared.eof.load(Ordering::Acquire) {
                let final_pop = self.shared.ring.pop_frames(dst);
                return (final_pop, final_pop == 0);
            }
            self.shared.not_full.notify_one();
            let (next_guard, timeout) = self
                .shared
                .not_empty
                .wait_timeout(guard, Duration::from_millis(50))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard = next_guard;
            if timeout.timed_out() {
                waited_ms += 50;
                if waited_ms >= 2_000 {
                    return (0, self.shared.eof.load(Ordering::Acquire));
                }
            }
        }
    }
}

impl Drop for StreamingAudio {
    fn drop(&mut self) {
        // Voices are retired to the control thread before drop; notify without joining
        // so teardown wakes the background decoder immediately without blocking on I/O.
        self.notify_cancel();
    }
}

fn push_all_or_cancel(shared: &StreamShared, mut slice: &[f32], channels: usize) -> bool {
    while !slice.is_empty() {
        if shared.cancel.load(Ordering::Acquire) {
            return false;
        }
        let pushed = shared.ring.push_frames(slice);
        if pushed > 0 {
            slice = &slice[pushed * channels..];
            let _guard = shared
                .wake_mu
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            shared.not_empty.notify_one();
            continue;
        }
        // Bounded wait eliminates RT `Condvar::notify_one()` syscalls while keeping
        // wake latency (<= DECODER_FULL_WAIT) far below the 256 KiB ring capacity.
        let guard = shared
            .wake_mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if shared.cancel.load(Ordering::Acquire) {
            return false;
        }
        if shared.ring.free_frames() == 0 {
            let _ = shared
                .not_full
                .wait_timeout(guard, DECODER_FULL_WAIT)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
    true
}

fn run_decoder_thread(
    mut state: DecoderState,
    shared: Arc<StreamShared>,
    overflow_samples: Vec<f32>,
    already_eof: bool,
) {
    let _guard = ThreadGuard::enter(Arc::clone(&shared));
    let channels = state.channels;

    if !overflow_samples.is_empty() && !push_all_or_cancel(&shared, &overflow_samples, channels) {
        return;
    }
    if already_eof {
        return;
    }

    loop {
        if shared.cancel.load(Ordering::Acquire) {
            return;
        }
        match state.next_chunk() {
            Ok(StepOutcome::Frames {
                offset_frames,
                emit_frames,
                ..
            }) => {
                let start = offset_frames * channels;
                let end = (offset_frames + emit_frames) * channels;
                if !push_all_or_cancel(&shared, &state.scratch[start..end], channels) {
                    return;
                }
            }
            Ok(StepOutcome::Finished) | Err(_) => return,
        }
    }
}

/// Consumer-side streaming voice source held inside [`crate::mixer::Mixer`].
///
/// Pulls batches from [`StreamingAudio`] into a small local slice so steady-state
/// per-sample mixing does not contend on the ring buffer mutex, and maintains a
/// two-frame interpolation window `(curr, next)` matching `DecodedAudio`'s linear
/// interpolation semantics frame for frame.
pub struct StreamVoiceSource {
    stream: StreamingAudio,
    channels: usize,
    local: Vec<f32>,
    local_pos_frames: usize,
    local_len_frames: usize,
    curr: [f32; MAX_CHANNELS as usize],
    next: [f32; MAX_CHANNELS as usize],
    has_curr: bool,
    has_next: bool,
    eof: bool,
    frac: f64,
}

enum PopResult {
    Frame,
    Underrun,
    Eof,
}

impl StreamVoiceSource {
    /// Wrap a prefilled [`StreamingAudio`] handle for mixer playback.
    pub fn new(stream: StreamingAudio) -> Self {
        let channels = (stream.channels() as usize).clamp(1, MAX_CHANNELS as usize);
        let mut src = StreamVoiceSource {
            stream,
            channels,
            local: vec![0.0; LOCAL_BATCH_FRAMES * channels],
            local_pos_frames: 0,
            local_len_frames: 0,
            curr: [0.0; MAX_CHANNELS as usize],
            next: [0.0; MAX_CHANNELS as usize],
            has_curr: false,
            has_next: false,
            eof: false,
            frac: 0.0,
        };
        // Prime the two-frame interpolation window from the prefilled ring buffer.
        src.prime(false);
        src
    }

    pub fn sample_rate(&self) -> u32 {
        self.stream.sample_rate()
    }

    pub fn ring_memory_bytes(&self) -> usize {
        self.stream.ring_memory_bytes()
    }

    pub fn generation(&self) -> u64 {
        self.stream.generation()
    }

    /// Lock-free, syscall-free cancellation signal safe for real-time audio callbacks.
    pub(crate) fn cancel_rt(&self) {
        self.stream.cancel_rt();
    }

    /// Ensure `curr` and `next` are populated before sampling when recovering from underrun.
    pub(crate) fn prepare(&mut self, wait: bool) {
        if !self.has_curr || !self.has_next {
            self.prime(wait);
        }
    }

    /// Linearly interpolated sample for output channel `out_ch` of an `out_channels`-channel
    /// output frame; source channels are mapped with the shared downmix rules.
    pub(crate) fn sample(&self, out_ch: usize, out_channels: usize) -> f32 {
        if !self.has_curr || out_channels == 0 {
            return 0.0;
        }
        let s0 = downmix_channel(&self.curr[..self.channels], out_ch, out_channels);
        let s1 = if self.has_next {
            downmix_channel(&self.next[..self.channels], out_ch, out_channels)
        } else {
            s0
        };
        s0 + (s1 - s0) * (self.frac as f32)
    }

    /// Advance the stream cursor by `step` source frames. Returns `false` once EOF has
    /// been reached and the final frame has finished playing.
    pub(crate) fn advance(&mut self, step: f64, wait: bool) -> bool {
        if !self.has_curr {
            self.prime(wait);
            return !self.eof || self.has_curr;
        }

        if !self.frac.is_finite() || self.frac < 0.0 {
            self.frac = 0.0;
        }
        let safe_step = if step.is_nan() || step <= 0.0 {
            0.0
        } else {
            step.min(MAX_ADVANCE_FRAMES_PER_SAMPLE as f64)
        };
        self.frac += safe_step;
        let raw_whole = self.frac.floor();
        let whole = (raw_whole as usize).min(MAX_ADVANCE_FRAMES_PER_SAMPLE);
        self.frac = (self.frac - raw_whole).clamp(0.0, 1.0 - f64::EPSILON);

        if whole == 0 {
            if !self.has_next && !self.eof {
                self.prime(wait);
            }
            return true;
        }

        for _ in 0..whole {
            if self.has_next {
                self.curr = self.next;
                match self.pop_frame(wait) {
                    PopResult::Frame => self.has_next = true,
                    PopResult::Underrun => self.has_next = false,
                    PopResult::Eof => {
                        self.has_next = false;
                        self.eof = true;
                    }
                }
            } else if self.eof {
                self.has_curr = false;
                return false;
            } else {
                // Real-time underrun: emit silence until the producer catches up.
                self.has_curr = false;
                return true;
            }
        }

        true
    }

    fn prime(&mut self, wait: bool) {
        if !self.has_curr && !self.eof {
            match self.pop_frame_into_curr(wait) {
                PopResult::Frame => self.has_curr = true,
                PopResult::Underrun => return,
                PopResult::Eof => {
                    self.eof = true;
                    return;
                }
            }
        }
        if self.has_curr && !self.has_next && !self.eof {
            match self.pop_frame(wait) {
                PopResult::Frame => self.has_next = true,
                PopResult::Underrun => {}
                PopResult::Eof => self.eof = true,
            }
        }
    }

    fn pop_frame_into_curr(&mut self, wait: bool) -> PopResult {
        if !self.refill_local_if_needed(wait) {
            return if self.eof {
                PopResult::Eof
            } else {
                PopResult::Underrun
            };
        }
        let start = self.local_pos_frames * self.channels;
        self.curr[..self.channels].copy_from_slice(&self.local[start..start + self.channels]);
        self.local_pos_frames += 1;
        PopResult::Frame
    }

    fn pop_frame(&mut self, wait: bool) -> PopResult {
        if !self.refill_local_if_needed(wait) {
            return if self.eof {
                PopResult::Eof
            } else {
                PopResult::Underrun
            };
        }
        let start = self.local_pos_frames * self.channels;
        self.next[..self.channels].copy_from_slice(&self.local[start..start + self.channels]);
        self.local_pos_frames += 1;
        PopResult::Frame
    }

    fn refill_local_if_needed(&mut self, wait: bool) -> bool {
        if self.local_pos_frames < self.local_len_frames {
            return true;
        }
        let (popped, eof) = self.stream.pop_batch(&mut self.local, wait);
        self.local_pos_frames = 0;
        self.local_len_frames = popped;
        if popped > 0 {
            true
        } else {
            if eof {
                self.eof = true;
            }
            false
        }
    }
}

impl From<StreamingAudio> for StreamVoiceSource {
    fn from(stream: StreamingAudio) -> Self {
        Self::new(stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mixer::Mixer;
    use std::time::Instant;

    fn wav_bytes_with_fmt_size(
        samples: &[i16],
        rate: u32,
        channels: u16,
        fmt_ck_size: u32,
    ) -> Vec<u8> {
        assert!(fmt_ck_size >= 16);
        let data_len = (samples.len() * 2) as u32;
        let byte_rate = rate * u32::from(channels) * 2;
        let block_align = channels * 2;
        let fmt_pad = (fmt_ck_size & 1) as usize;
        let mut out =
            Vec::with_capacity(12 + 8 + fmt_ck_size as usize + fmt_pad + 8 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&fmt_ck_size.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        for i in 16..fmt_ck_size {
            out.push(0xA0 ^ (i as u8));
        }
        if fmt_pad == 1 {
            out.push(0);
        }
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for &s in samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        let riff_size = (out.len() - 8) as u32;
        out[4..8].copy_from_slice(&riff_size.to_le_bytes());
        out
    }

    fn const_wav_bytes(value: f32, frames: usize, rate: u32, channels: u16) -> Vec<u8> {
        let sample = (value.clamp(-1.0, 1.0) * 32_768.0)
            .round()
            .clamp(-32_768.0, 32_767.0) as i16;
        let samples = vec![sample; frames * channels as usize];
        wav_bytes_with_fmt_size(&samples, rate, channels, 16)
    }

    fn wait_for_decoder_exit(exited: &AtomicBool, context: &str) {
        let t0 = Instant::now();
        let deadline = t0 + Duration::from_secs(2);
        while !exited.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            exited.load(Ordering::Acquire),
            "{context} (elapsed {:?})",
            t0.elapsed()
        );
    }

    #[test]
    fn streaming_audio_decodes_nonstandard_26b_fmt_wav_from_bytes_and_file() {
        let frames = 6_000usize;
        let channels = 2u16;
        let rate = 44_100u32;
        let samples: Vec<i16> = (0..frames * usize::from(channels))
            .map(|i| (((i * 3571 + 777) % 65_536) as i32 - 32_768) as i16)
            .collect();
        let wav16 = wav_bytes_with_fmt_size(&samples, rate, channels, 16);
        let wav26 = wav_bytes_with_fmt_size(&samples, rate, channels, 26);

        let expected = crate::decode::decode_bytes_with_hint(wav16, Some("wav"))
            .expect("standard 16B fmt wav reference");

        let drain_stream = |stream: StreamingAudio| -> (Vec<f32>, Arc<AtomicBool>) {
            assert_eq!(stream.sample_rate(), rate);
            assert_eq!(stream.channels(), channels);
            let exited = stream.decoder_thread_exited_handle();
            let mut mixer = Mixer::new(rate, channels);
            mixer.play_bgm_stream(stream, 1.0, 0, 1.0);
            (mixer.render(frames), exited)
        };

        let mut exited_handles = Vec::new();

        // Bytes path: with "wav" hint, without hint, and with unrelated ".bin" hint.
        let shared26 = Arc::new(wav26.clone());
        for (gen, ext) in [(101, Some("wav")), (102, None), (103, Some("bin"))] {
            let stream = StreamingAudio::open_bytes(Arc::clone(&shared26), ext, false, gen)
                .unwrap_or_else(|e| panic!("open_bytes(ext={ext:?}) failed: {e}"));
            let (rendered, exited) = drain_stream(stream);
            assert_eq!(rendered, expected.samples);
            exited_handles.push(exited);
        }

        // File path: standard `.wav` extension and extensionless / `.bin` files.
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-scratch/stream_nonstandard_wav")
            .join(format!("{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&scratch).expect("create scratch dir");

        let wav_path = scratch.join("track26.wav");
        let bin_path = scratch.join("track26.bin");
        let noext_path = scratch.join("track26");
        std::fs::write(&wav_path, &wav26).expect("write track26.wav");
        std::fs::write(&bin_path, &wav26).expect("write track26.bin");
        std::fs::write(&noext_path, &wav26).expect("write track26");

        for (idx, path) in [&wav_path, &bin_path, &noext_path].iter().enumerate() {
            let stream = StreamingAudio::open_file((*path).clone(), false, 200 + idx as u64)
                .unwrap_or_else(|e| panic!("open_file({}) failed: {e}", path.display()));
            let (rendered, exited) = drain_stream(stream);
            assert_eq!(rendered, expected.samples);
            exited_handles.push(exited);
        }

        let _ = std::fs::remove_dir_all(&scratch);

        for exited in &exited_handles {
            wait_for_decoder_exit(exited, "drained stream decoder thread must exit within 2 s");
        }
    }

    #[test]
    fn file_origin_nonstandard_wav_reopens_and_loops_streaming() {
        let frames = 1_024usize;
        let channels = 2u16;
        let rate = 44_100u32;
        let samples: Vec<i16> = (0..frames * usize::from(channels))
            .map(|i| (((i * 2503 + 131) % 65_536) as i32 - 32_768) as i16)
            .collect();
        let wav16 = wav_bytes_with_fmt_size(&samples, rate, channels, 16);
        let wav26 = wav_bytes_with_fmt_size(&samples, rate, channels, 26);
        let expected = crate::decode::decode_bytes_with_hint(wav16, Some("wav"))
            .expect("standard 16B fmt wav reference");

        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-scratch/stream_nonstandard_wav_reopen")
            .join(format!("{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&scratch).expect("create scratch dir");
        let wav_path = scratch.join("loop26.wav");
        std::fs::write(&wav_path, &wav26).expect("write loop26.wav");

        let origin = StreamOrigin::File(wav_path.clone());
        let probed = probe_stream(&origin).expect("initial probe_stream on file");
        let mut state = DecoderState::new(origin, probed, true, None);
        for _ in 0..3 {
            state.reopen(128).expect("streaming file reopen succeeds");
        }
        drop(state);

        let stream = StreamingAudio::open_file_with_loop(
            wav_path,
            true,
            Some(StreamLoop {
                start: 128,
                end: Some(512),
            }),
            501,
        )
        .expect("open_file_with_loop on 26B fmt wav");
        let exited = stream.decoder_thread_exited_handle();
        let mut mixer = Mixer::new(rate, channels);
        mixer.play_bgm_stream(stream, 1.0, 0, 1.0);
        let rendered = mixer.render(1_200);
        let ch = usize::from(channels);
        assert_eq!(&rendered[..512 * ch], &expected.samples[..512 * ch]);
        assert_eq!(
            &rendered[512 * ch..(512 + 384) * ch],
            &expected.samples[128 * ch..512 * ch]
        );
        drop(mixer);
        let _ = std::fs::remove_dir_all(&scratch);
        wait_for_decoder_exit(
            &exited,
            "looping file 26B fmt wav decoder must exit after drop",
        );
    }

    #[test]
    fn bytes_origin_normalizes_nonstandard_wav_once_and_reuses_arc_on_reopen() {
        let frames = 1_024usize;
        let channels = 2u16;
        let rate = 44_100u32;
        let samples: Vec<i16> = (0..frames * usize::from(channels))
            .map(|i| (((i * 2503 + 131) % 65_536) as i32 - 32_768) as i16)
            .collect();
        let wav26 = wav_bytes_with_fmt_size(&samples, rate, channels, 26);
        let expected_norm = normalize_nonstandard_pcm_wav_slice(&wav26)
            .expect("26B fmt wav requires normalization");

        // Non-standard PCM WAV: normalized once at StreamOrigin construction; repeated
        // open_source() and DecoderState::reopen() calls share the prepared Arc without copying.
        BYTES_NORMALIZE_CALLS.with(|c| c.set(0));
        let raw_arc = Arc::new(wav26.clone());
        let origin = StreamOrigin::from_bytes(Arc::clone(&raw_arc), Some("bin"));
        assert_eq!(BYTES_NORMALIZE_CALLS.with(|c| c.get()), 1);

        let prepared_arc = match &origin {
            StreamOrigin::Bytes { data, ext } => {
                assert_eq!(ext.as_deref(), Some("wav"));
                assert!(!crate::decode::is_nonstandard_pcm_wav(data));
                assert_eq!(data.as_slice(), expected_norm.as_slice());
                assert!(!Arc::ptr_eq(data, &raw_arc));
                Arc::clone(data)
            }
            StreamOrigin::File(_) => unreachable!(),
        };
        assert_eq!(Arc::strong_count(&prepared_arc), 2);

        let mut opened = Vec::new();
        for i in 0..4 {
            let (source, _hint) = origin.open_source().expect("open_source succeeds");
            opened.push(source);
            assert_eq!(
                Arc::strong_count(&prepared_arc),
                2 + i + 1,
                "open_source() must clone the prepared Arc without copying"
            );
        }
        assert_eq!(
            BYTES_NORMALIZE_CALLS.with(|c| c.get()),
            1,
            "open_source() must never re-run WAV normalization"
        );
        drop(opened);
        assert_eq!(Arc::strong_count(&prepared_arc), 2);

        // Simulate looping DecoderState::reopen() multiple times on the same StreamOrigin.
        let probed = probe_stream(&origin).expect("initial probe_stream");
        let mut state = DecoderState::new(origin, probed, true, None);
        assert_eq!(Arc::strong_count(&prepared_arc), 3);
        for _ in 0..3 {
            state.reopen(0).expect("reopen succeeds");
            assert_eq!(Arc::strong_count(&prepared_arc), 3);
        }
        assert_eq!(BYTES_NORMALIZE_CALLS.with(|c| c.get()), 1);
        drop(state);
        assert_eq!(Arc::strong_count(&prepared_arc), 1);

        // open_bytes_with_loop() also normalizes exactly once on the calling thread and loops cleanly.
        BYTES_NORMALIZE_CALLS.with(|c| c.set(0));
        let loop_region = Some(StreamLoop {
            start: 128,
            end: Some(512),
        });
        let stream = StreamingAudio::open_bytes_with_loop(
            Arc::clone(&raw_arc),
            Some("bin"),
            true,
            loop_region,
            401,
        )
        .expect("open_bytes_with_loop on 26B fmt wav");
        assert_eq!(BYTES_NORMALIZE_CALLS.with(|c| c.get()), 1);
        let exited = stream.decoder_thread_exited_handle();
        let mut mixer = Mixer::new(rate, channels);
        mixer.play_bgm_stream(stream, 1.0, 0, 1.0);
        // Render > 3 loop iterations (512 + 3 * 384 = 1,664 frames).
        let rendered = mixer.render(1_800);
        assert_eq!(rendered.len(), 1_800 * usize::from(channels));
        assert!(rendered.iter().any(|&s| s.abs() > 0.01));
        drop(mixer);
        wait_for_decoder_exit(&exited, "looping 26B fmt wav decoder must exit after drop");

        // Standard 16B PCM WAV and non-WAV bytes must keep the caller's Arc untouched (zero copy).
        let wav16 = Arc::new(wav_bytes_with_fmt_size(&samples, rate, channels, 16));
        match StreamOrigin::from_bytes(Arc::clone(&wav16), Some("wav")) {
            StreamOrigin::Bytes { data, ext } => {
                assert!(
                    Arc::ptr_eq(&data, &wav16),
                    "standard WAV must retain original Arc without copying"
                );
                assert_eq!(ext.as_deref(), Some("wav"));
            }
            StreamOrigin::File(_) => unreachable!(),
        }

        let ogg_like = Arc::new(b"OggS\x00\x02dummy".to_vec());
        match StreamOrigin::from_bytes(Arc::clone(&ogg_like), Some("ogg")) {
            StreamOrigin::Bytes { data, ext } => {
                assert!(
                    Arc::ptr_eq(&data, &ogg_like),
                    "non-WAV bytes must retain original Arc without copying"
                );
                assert_eq!(ext.as_deref(), Some("ogg"));
            }
            StreamOrigin::File(_) => unreachable!(),
        }
    }

    #[test]
    fn rt_streaming_consumption_and_midstream_cancel_exits_decoder_promptly() {
        // 1 second of 48 kHz stereo PCM (96,000 samples > 65,536 ring capacity).
        let wav = Arc::new(const_wav_bytes(0.5, 48_000, 48_000, 2));
        let stream = StreamingAudio::open_bytes(Arc::clone(&wav), Some("wav"), true, 1)
            .expect("open streaming audio");
        let exited1 = stream.decoder_thread_exited_handle();
        assert!(stream.ring_memory_bytes() < 2 * 1024 * 1024);

        let mut mixer = Mixer::new(48_000, 2);
        mixer.play_bgm_stream(stream, 1.0, 0, 1.0);

        // Consume > 1.1x the full ring capacity exclusively through the RT `render_into`
        // (`wait == false`) path with zero `Condvar::notify_one()` calls from the consumer.
        // 1,024 frames at 48 kHz is 21.3 ms of real audio; 6 ms pacing (~3.5x real-time)
        // stresses refilling without outrunning OS scheduler/timer granularity under load.
        let mut buf = vec![0.0f32; 1_024 * 2];
        let mut total_frames = 0usize;
        for iter in 0..38 {
            mixer.render_into(&mut buf);
            for (idx, &sample) in buf.iter().enumerate() {
                assert!(
                    (sample - 0.5).abs() < 1e-2,
                    "underrun/stall at iter {iter} sample {idx}: got {sample}, expected ~0.5"
                );
            }
            total_frames += 1_024;
            std::thread::sleep(Duration::from_millis(6));
        }
        assert!(total_frames * 2 > STREAM_RING_CAPACITY_SAMPLES);
        assert!(mixer.bgm_playing());
        assert!(
            StreamingAudio::active_decoder_threads() >= 1,
            "live looping stream must register in active_decoder_threads()"
        );

        // Mid-stream cancellation via RT fade-out completion -> control-thread retirement drop.
        mixer.stop_bgm(1);
        let mut fade_buf = vec![0.0f32; 1_024 * 2];
        mixer.render_into(&mut fade_buf);
        assert!(!mixer.bgm_playing());
        assert_eq!(mixer.retired_voice_count(), 1);
        assert_eq!(mixer.retired_overflow_count(), 0);

        let retired = mixer.take_retired();
        drop(retired);
        wait_for_decoder_exit(
            &exited1,
            "decoder thread must exit within 2 s after control-thread drop",
        );

        // Also verify pure atomic `cancel_rt()` (no Condvar wakeup at all) terminates a
        // full-ring decoder thread promptly via `DECODER_FULL_WAIT`.
        let stream2 = StreamingAudio::open_bytes(wav, Some("wav"), true, 2)
            .expect("open second streaming audio");
        let exited2 = stream2.decoder_thread_exited_handle();
        std::thread::sleep(Duration::from_millis(20));
        stream2.cancel_rt();
        wait_for_decoder_exit(
            &exited2,
            "cancel_rt() alone must stop a full-ring decoder within 2 s",
        );
        assert!(stream2.is_finished());
        drop(stream2);
        assert!(exited2.load(Ordering::Acquire));
    }

    #[test]
    fn parked_streaming_bgm_defers_drop_when_retired_queue_is_full() {
        let wav = Arc::new(const_wav_bytes(0.4, 48_000, 48_000, 2));
        let stream =
            StreamingAudio::open_bytes(wav, Some("wav"), true, 3).expect("open streaming audio");
        let exited = stream.decoder_thread_exited_handle();

        let mut mixer = Mixer::new(48_000, 2);
        mixer.play_bgm_stream(stream, 1.0, 0, 1.0);
        // Arm fade-out first, then fill `retired_voices` to capacity so the RT callback
        // encounters a full retirement queue when the fade finishes.
        mixer.stop_bgm(1);
        let filled = mixer.fill_retired_for_test();

        let mut buf = vec![0.0f32; 1_024 * 2];
        mixer.render_into(&mut buf);

        assert!(!mixer.bgm_playing());
        assert_eq!(mixer.retired_voice_count(), filled + 1);
        assert_eq!(mixer.retired_overflow_count(), 1);

        // Subsequent RT callback emits complete silence and does not double-count overflow.
        mixer.render_into(&mut buf);
        assert!(buf.iter().all(|&s| s == 0.0));
        assert_eq!(mixer.retired_overflow_count(), 1);

        // Control-thread drain reclaims all retired + parked voices and exits decoder promptly.
        let taken = mixer.take_retired();
        assert_eq!(taken.len(), filled + 1);
        assert_eq!(mixer.retired_voice_count(), 0);
        drop(taken);

        wait_for_decoder_exit(
            &exited,
            "parked streaming decoder thread must exit within 2 s after drain",
        );
    }

    #[test]
    fn stream_voice_source_advance_clamps_extreme_and_non_finite_steps() {
        // Non-looping 2,000-frame mono WAV so a clamped single advance of 10_000 frames
        // consumes at most MAX_ADVANCE_FRAMES_PER_SAMPLE (512) and does not jump to EOF.
        let wav = Arc::new(const_wav_bytes(0.25, 2_000, 48_000, 1));
        let stream = StreamingAudio::open_bytes(wav, Some("wav"), false, 301)
            .expect("open non-looping stream");
        let exited = stream.decoder_thread_exited_handle();
        let mut src = StreamVoiceSource::new(stream);
        src.prepare(true);

        let t0 = Instant::now();
        assert!(
            src.advance(10_000.0, true),
            "extreme step must clamp to <= MAX_ADVANCE_FRAMES_PER_SAMPLE instead of jumping past 2,000 frames"
        );
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "clamped advance must return promptly (elapsed {:?})",
            t0.elapsed()
        );
        assert!(src.frac.is_finite() && (0.0..1.0).contains(&src.frac));
        assert!(src.sample(0, 1).is_finite());

        // Non-finite and negative steps must never hang or poison `frac`.
        for bad_step in [f64::INFINITY, f64::NAN, -100.0, 1e12] {
            let _ = src.advance(bad_step, false);
            assert!(
                src.frac.is_finite() && (0.0..1.0).contains(&src.frac),
                "frac poisoned after step {bad_step:?}: {}",
                src.frac
            );
            assert!(src.sample(0, 1).is_finite());
        }

        drop(src);
        wait_for_decoder_exit(
            &exited,
            "non-looping decoder thread must exit within 2 s after drop",
        );
    }

    #[test]
    fn stream_voice_source_downmixes_stereo_and_preserves_passthrough() {
        let pcm = vec![0i16; 8];
        let wav = Arc::new(wav_bytes_with_fmt_size(&pcm, 48_000, 2, 16));
        let stream = StreamingAudio::open_bytes(wav, Some("wav"), false, 9_101)
            .expect("open stereo stream for downmix test");
        let exited = stream.decoder_thread_exited_handle();
        let mut src = StreamVoiceSource::new(stream);

        src.channels = 2;
        src.curr = [0.0; MAX_CHANNELS as usize];
        src.curr[0] = 0.8;
        src.curr[1] = 0.2;
        src.has_curr = true;
        src.has_next = false;
        src.frac = 0.0;
        assert!((src.sample(0, 1) - (0.8f32 + 0.2) * 0.5).abs() < 1e-6);
        assert!((src.sample(0, 1) - 0.5).abs() < 1e-6);

        src.curr[0] = 1.0;
        src.curr[1] = -1.0;
        assert_eq!(src.sample(0, 1), 0.0);

        src.curr[0] = 0.2;
        src.curr[1] = 0.4;
        src.next = [0.0; MAX_CHANNELS as usize];
        src.next[0] = 0.4;
        src.next[1] = 0.6;
        src.has_next = true;
        src.frac = 0.5;
        assert!((src.sample(0, 1) - 0.4).abs() < 1e-6);

        src.curr[0] = 0.25;
        src.curr[1] = -0.75;
        src.has_next = false;
        src.frac = 0.0;
        assert_eq!(src.sample(0, 2), 0.25);
        assert_eq!(src.sample(1, 2), -0.75);

        src.channels = 1;
        src.curr[0] = 0.4;
        assert_eq!(src.sample(0, 2), 0.4);
        assert_eq!(src.sample(1, 2), 0.4);

        src.channels = 4;
        src.curr[..4].copy_from_slice(&[0.2, 0.4, 0.6, 0.8]);
        assert!((src.sample(0, 1) - 0.5).abs() < 1e-6);
        assert!((src.sample(0, 2) - 0.4).abs() < 1e-6);
        assert!((src.sample(1, 2) - 0.6).abs() < 1e-6);
        for ch in 0..4 {
            assert_eq!(src.sample(ch, 4), src.curr[ch]);
        }
        assert_eq!(src.sample(0, 0), 0.0);

        drop(src);
        wait_for_decoder_exit(
            &exited,
            "stereo downmix stream decoder thread must exit within 2 s after drop",
        );
    }

    #[test]
    fn mixer_downmixes_stereo_sources_to_mono_for_buffered_and_streaming() {
        let pairs: [(i16, i16); 32] = core::array::from_fn(|i| {
            if i % 2 == 0 {
                (26_214, 6_554)
            } else {
                (32_767, -32_767)
            }
        });
        let pcm: Vec<i16> = pairs.into_iter().flat_map(|(l, r)| [l, r]).collect();
        let wav = wav_bytes_with_fmt_size(&pcm, 48_000, 2, 16);

        let decoded = crate::decode::decode_bytes_with_hint(wav.clone(), Some("wav"))
            .expect("decode stereo wav");
        assert_eq!(decoded.channels, 2);
        let mut mono_buffered = Mixer::new(48_000, 1);
        mono_buffered.play_bgm(decoded, false, 1.0);
        let out = mono_buffered.render(8);
        assert_eq!(out.len(), 8);
        for pair in 0..4 {
            assert!((out[pair * 2] - 0.5).abs() < 1e-6, "pair {pair}: {out:?}");
            assert!(out[pair * 2 + 1].abs() < 1e-6, "pair {pair}: {out:?}");
        }

        let mut stereo_buffered = Mixer::new(48_000, 2);
        let decoded_stereo = crate::decode::decode_bytes_with_hint(wav.clone(), Some("wav"))
            .expect("decode stereo wav");
        stereo_buffered.play_bgm(decoded_stereo, false, 1.0);
        let stereo_out = stereo_buffered.render(2);
        let l0 = 26_214.0f32 / 32_768.0;
        let r0 = 6_554.0f32 / 32_768.0;
        assert!((stereo_out[0] - l0).abs() < 1e-6);
        assert!((stereo_out[1] - r0).abs() < 1e-6);
        assert!((stereo_out[2] - 32_767.0 / 32_768.0).abs() < 1e-6);
        assert!((stereo_out[3] - -32_767.0 / 32_768.0).abs() < 1e-6);

        let stream = StreamingAudio::open_bytes(Arc::new(wav), Some("wav"), false, 9_102)
            .expect("open stereo stream");
        let exited = stream.decoder_thread_exited_handle();
        let mut mono_streaming = Mixer::new(48_000, 1);
        mono_streaming.play_bgm_stream(stream, 1.0, 0, 1.0);
        let streamed = mono_streaming.render(8);
        assert_eq!(streamed.len(), 8);
        for pair in 0..4 {
            assert!(
                (streamed[pair * 2] - 0.5).abs() < 1e-6,
                "streaming pair {pair}: {streamed:?}"
            );
            assert!(
                streamed[pair * 2 + 1].abs() < 1e-6,
                "streaming pair {pair}: {streamed:?}"
            );
        }
        drop(mono_streaming);
        wait_for_decoder_exit(
            &exited,
            "streaming downmix decoder thread must exit within 2 s after drop",
        );
    }

    #[test]
    fn corrupted_stream_terminates_decoder_thread_within_non_progress_cap() {
        use symphonia::core::audio::{AudioBuffer, AudioSpec, Channels, GenericAudioBufferRef};
        use symphonia::core::codecs::audio::{AudioCodecParameters, FinalizeResult};
        use symphonia::core::codecs::CodecInfo;
        use symphonia::core::errors::Result as SymphoniaResult;
        use symphonia::core::formats::{FormatInfo, MediaInfo, SeekedTo, Track, FORMAT_ID_NULL};
        use symphonia::core::meta::{Metadata, MetadataLog};
        use symphonia::core::packet::{Packet, PacketRef};
        use symphonia::core::units::Duration as SymDuration;

        #[derive(Clone, Copy)]
        enum Mode {
            DecodeError,
            ZeroFrames,
            ResetRequired,
            OtherTrack,
        }

        struct InfiniteCorruptReader {
            format_info: FormatInfo,
            media_info: MediaInfo,
            metadata: MetadataLog,
            tracks: Vec<Track>,
            mode: Mode,
            reads: Arc<AtomicUsize>,
        }

        impl FormatReader for InfiniteCorruptReader {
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
                self.reads.fetch_add(1, Ordering::SeqCst);
                let track_id = match self.mode {
                    Mode::OtherTrack => 99,
                    _ => 0,
                };
                Ok(Some(Packet::new(
                    track_id,
                    Timestamp::new(0),
                    SymDuration::ZERO,
                    vec![0u8],
                )))
            }
            fn into_inner<'s>(self: Box<Self>) -> MediaSourceStream<'s>
            where
                Self: 's,
            {
                MediaSourceStream::new(Box::new(Cursor::new(Vec::<u8>::new())), Default::default())
            }
        }

        struct CorruptDecoder {
            codec_info: CodecInfo,
            params: AudioCodecParameters,
            empty_buf: AudioBuffer<f32>,
            mode: Mode,
            resets: Arc<AtomicUsize>,
        }

        impl AudioDecoder for CorruptDecoder {
            fn reset(&mut self) {
                self.resets.fetch_add(1, Ordering::SeqCst);
            }
            fn codec_info(&self) -> &CodecInfo {
                &self.codec_info
            }
            fn codec_params(&self) -> &AudioCodecParameters {
                &self.params
            }
            fn decode_ref(
                &mut self,
                _packet: &PacketRef<'_>,
            ) -> SymphoniaResult<GenericAudioBufferRef<'_>> {
                match self.mode {
                    Mode::DecodeError | Mode::OtherTrack => {
                        Err(SymphoniaError::DecodeError("corrupt"))
                    }
                    Mode::ResetRequired => Err(SymphoniaError::ResetRequired),
                    Mode::ZeroFrames => Ok(GenericAudioBufferRef::F32(&self.empty_buf)),
                }
            }
            fn finalize(&mut self) -> FinalizeResult {
                FinalizeResult::default()
            }
            fn last_decoded(&self) -> GenericAudioBufferRef<'_> {
                GenericAudioBufferRef::F32(&self.empty_buf)
            }
        }

        for mode in [
            Mode::DecodeError,
            Mode::ZeroFrames,
            Mode::ResetRequired,
            Mode::OtherTrack,
        ] {
            let reads = Arc::new(AtomicUsize::new(0));
            let resets = Arc::new(AtomicUsize::new(0));
            let spec = AudioSpec::new(48_000, Channels::Discrete(1));
            let mut params = AudioCodecParameters::new();
            params
                .with_sample_rate(48_000)
                .with_channels(Channels::Discrete(1));

            let reader = InfiniteCorruptReader {
                format_info: FormatInfo {
                    format: FORMAT_ID_NULL,
                    short_name: "mock",
                    long_name: "mock corrupt",
                },
                media_info: MediaInfo::default(),
                metadata: MetadataLog::default(),
                tracks: vec![Track::new(0)],
                mode,
                reads: Arc::clone(&reads),
            };
            let decoder = CorruptDecoder {
                codec_info: CodecInfo {
                    short_name: "mock",
                    long_name: "mock corrupt decoder",
                    profiles: &[],
                },
                params,
                empty_buf: AudioBuffer::new(spec, 16),
                mode,
                resets: Arc::clone(&resets),
            };

            let state = DecoderState {
                origin: StreamOrigin::Bytes {
                    data: Arc::new(Vec::new()),
                    ext: None,
                },
                format: Box::new(reader),
                decoder: Box::new(decoder),
                track_id: 0,
                time_base: None,
                start_ts: Timestamp::new(0),
                fixed_format: Some((48_000, 1)),
                sample_rate: 48_000,
                channels: 1,
                looping: true,
                loop_start: None,
                loop_end: None,
                decoded_frame: 0,
                skip_frames: 0,
                frames_since_rewind: 0,
                scratch: Vec::new(),
            };

            let ring = SpscRingBuffer::new(1);
            let shared = Arc::new(StreamShared {
                ring,
                wake_mu: Mutex::new(()),
                not_full: Condvar::new(),
                not_empty: Condvar::new(),
                eof: AtomicBool::new(false),
                cancel: AtomicBool::new(false),
                worker_exited: Arc::new(AtomicBool::new(false)),
            });
            let worker_shared = Arc::clone(&shared);
            let handle = std::thread::spawn(move || {
                run_decoder_thread(state, worker_shared, Vec::new(), false);
            });
            handle.join().expect("decoder thread must exit cleanly");

            assert!(shared.worker_exited.load(Ordering::Acquire));
            assert_eq!(reads.load(Ordering::SeqCst), MAX_CONSECUTIVE_NON_PROGRESS);
            if matches!(mode, Mode::ResetRequired) {
                assert_eq!(resets.load(Ordering::SeqCst), MAX_CONSECUTIVE_NON_PROGRESS);
            }
        }
    }

    #[test]
    fn validate_packet_samples_caps_oversized_and_misaligned_packets() {
        assert!(validate_packet_samples(MAX_STREAM_PACKET_SAMPLES, 2).is_ok());
        assert!(matches!(
            validate_packet_samples(MAX_STREAM_PACKET_SAMPLES + 2, 2),
            Err(AudioError::Limit(_))
        ));
        assert!(matches!(
            validate_packet_samples(5, 2),
            Err(AudioError::Limit(_))
        ));
        assert!(matches!(
            validate_packet_samples(4, 0),
            Err(AudioError::Limit(_))
        ));
    }

    #[test]
    fn append_prefill_chunk_truncates_prefill_to_ring_capacity_and_caps_overflow() {
        let ch = 2;
        let max_prefill = (STREAM_RING_CAPACITY_SAMPLES / ch) * ch;
        let mut prefill = Vec::new();
        let mut overflow = Vec::new();
        let huge_len = max_prefill + 1024;
        let chunk: Vec<f32> = (0..huge_len).map(|i| i as f32).collect();

        append_prefill_chunk(&mut prefill, &mut overflow, &chunk, ch);
        assert_eq!(prefill.len(), max_prefill);
        assert_eq!(overflow.len(), 1024);
        assert_eq!(prefill[0], 0.0);
        assert_eq!(overflow[0], max_prefill as f32);

        // Overflow itself cannot exceed MAX_STREAM_PACKET_SAMPLES.
        let rest = vec![1.0f32; MAX_STREAM_PACKET_SAMPLES];
        append_prefill_chunk(&mut prefill, &mut overflow, &rest, ch);
        assert_eq!(prefill.len(), max_prefill);
        assert_eq!(overflow.len(), MAX_STREAM_PACKET_SAMPLES);
    }

    #[test]
    fn spsc_ring_handles_empty_full_wraparound_and_odd_channels() {
        for (cap, ch) in [(1, 1), (4, 2), (7, 3)] {
            let ring = SpscRingBuffer::with_capacity_frames(cap, ch);
            assert_eq!(ring.capacity_samples(), cap * ch);
            assert_eq!(ring.free_frames(), cap);

            let mut out = vec![-1.0f32; cap * ch];
            assert_eq!(ring.pop_frames(&mut out), 0, "empty pop must return 0");

            // Fill completely and verify extra push is rejected.
            let fill: Vec<f32> = (0..(cap + 2) * ch).map(|i| i as f32 + 0.5).collect();
            assert_eq!(ring.push_frames(&fill), cap);
            assert_eq!(ring.free_frames(), 0);
            assert_eq!(ring.push_frames(&fill), 0, "full push must return 0");

            // Repeated partial pop + push wraps across both halves of double-range indices.
            let mut expected = std::collections::VecDeque::from(fill[..cap * ch].to_vec());
            let mut seq = 10_000usize;
            for cycle in 0..10 {
                let pop_n = (cycle % cap) + 1;
                let mut pop_buf = vec![0.0f32; pop_n * ch];
                assert_eq!(ring.pop_frames(&mut pop_buf), pop_n);
                for (idx, &sample) in pop_buf.iter().enumerate() {
                    let want = expected.pop_front().expect("queued sample");
                    assert_eq!(sample, want, "cap={cap} ch={ch} cycle={cycle} idx={idx}");
                }
                let push_buf: Vec<f32> = (0..pop_n * ch)
                    .map(|i| {
                        let v = (seq + i) as f32 + 0.25;
                        expected.push_back(v);
                        v
                    })
                    .collect();
                seq += pop_n * ch;
                assert_eq!(ring.push_frames(&push_buf), pop_n);
                assert_eq!(ring.free_frames(), 0);
            }

            // Drain remaining frames completely and verify FIFO order.
            assert_eq!(ring.pop_frames(&mut out), cap);
            for (idx, &sample) in out.iter().enumerate() {
                let want = expected.pop_front().expect("remaining sample");
                assert_eq!(sample, want, "drain cap={cap} ch={ch} idx={idx}");
            }
            assert!(expected.is_empty());
            assert_eq!(ring.free_frames(), cap);
            assert_eq!(ring.pop_frames(&mut out), 0);
        }

        // Exact FIFO verification across wraparound with concurrent producer/consumer threads.
        let ring = Arc::new(SpscRingBuffer::with_capacity_frames(17, 3));
        let total_frames = 20_000usize;
        let prod_ring = Arc::clone(&ring);
        let producer = std::thread::spawn(move || {
            let mut sent = 0usize;
            let mut batch = Vec::with_capacity(11 * 3);
            while sent < total_frames {
                let n = (total_frames - sent).min(11);
                batch.clear();
                for f in 0..n {
                    for c in 0..3 {
                        batch.push(((sent + f) * 3 + c) as f32);
                    }
                }
                let mut offset = 0;
                while offset < batch.len() {
                    let pushed = prod_ring.push_frames(&batch[offset..]);
                    if pushed == 0 {
                        std::thread::yield_now();
                    } else {
                        offset += pushed * 3;
                    }
                }
                sent += n;
            }
        });

        let mut received = 0usize;
        let mut buf = vec![0.0f32; 7 * 3];
        while received < total_frames {
            let popped = ring.pop_frames(&mut buf);
            if popped == 0 {
                std::thread::yield_now();
                continue;
            }
            for f in 0..popped {
                for c in 0..3 {
                    let got = buf[f * 3 + c];
                    let want = ((received + f) * 3 + c) as f32;
                    assert_eq!(got, want, "FIFO mismatch at frame={} ch={c}", received + f);
                }
            }
            received += popped;
        }
        producer.join().expect("producer join");
        assert_eq!(ring.free_frames(), 17);
    }
}
