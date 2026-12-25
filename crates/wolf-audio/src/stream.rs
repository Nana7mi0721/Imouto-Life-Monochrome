//! Bounded-memory background streaming decoder for BGM and BGS tracks.
//!
//! Instead of retaining an entire decoded BGM/BGS track in memory (which can exceed
//! 80–120 MiB per track for long OGG/MP3 files), [`StreamingAudio`] decodes packets on a
//! dedicated background thread into a fixed-capacity interleaved `f32` ring buffer
//! strictly bounded below 2 MiB per active voice.

use std::fs::File;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
    check_stream_format, read_loop_tags, validate_channel_count, validate_sample_rate, MAX_CHANNELS,
};
use crate::AudioError;

/// Maximum number of interleaved `f32` samples held in each streaming voice's ring buffer.
///
/// 65,536 `f32` samples = 256 KiB (~0.68 s of 48 kHz stereo audio), keeping total per-track
/// resident memory well under the 2 MiB budget even with decoder state and scratch buffers.
pub const STREAM_RING_CAPACITY_SAMPLES: usize = 65_536;

/// Target number of frames decoded synchronously during [`StreamingAudio::open_file`] /
/// [`StreamingAudio::open_bytes`] before spawning the background decoder thread, so immediate
/// offline renders and the first audio callback read real decoded PCM without racing startup.
pub const STREAM_PREFILL_FRAMES: usize = 4_096;

/// Batch size (in frames) pulled per lock acquisition by [`StreamVoiceSource`].
const LOCAL_BATCH_FRAMES: usize = 256;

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

#[derive(Clone)]
enum StreamOrigin {
    File(PathBuf),
    Bytes {
        data: Arc<Vec<u8>>,
        ext: Option<String>,
    },
}

impl StreamOrigin {
    fn open_source(&self) -> Result<(Box<dyn MediaSource>, Hint), AudioError> {
        let mut hint = Hint::new();
        match self {
            StreamOrigin::File(path) => {
                let file = File::open(path)
                    .map_err(|e| AudioError::Io(format!("open {}: {e}", path.display())))?;
                if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                    if !ext.is_empty() {
                        hint.with_extension(ext);
                    }
                }
                Ok((Box::new(file), hint))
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

/// Fixed-capacity interleaved `f32` ring buffer; never reallocates after creation.
struct RingBuffer {
    data: Vec<f32>,
    channels: usize,
    capacity_frames: usize,
    read_frame: usize,
    len_frames: usize,
    eof: bool,
}

impl RingBuffer {
    fn new(channels: usize) -> Self {
        let channels = channels.max(1);
        let capacity_frames = (STREAM_RING_CAPACITY_SAMPLES / channels).max(1);
        let total_samples = capacity_frames * channels;
        RingBuffer {
            data: vec![0.0; total_samples],
            channels,
            capacity_frames,
            read_frame: 0,
            len_frames: 0,
            eof: false,
        }
    }

    fn capacity_samples(&self) -> usize {
        self.data.capacity()
    }

    fn free_frames(&self) -> usize {
        self.capacity_frames - self.len_frames
    }

    fn push_frames(&mut self, interleaved: &[f32]) -> usize {
        let avail_frames = interleaved.len() / self.channels;
        let to_push = avail_frames.min(self.free_frames());
        if to_push == 0 {
            return 0;
        }
        let write_frame = (self.read_frame + self.len_frames) % self.capacity_frames;
        let first_frames = to_push.min(self.capacity_frames - write_frame);
        let first_samples = first_frames * self.channels;
        let dst_start = write_frame * self.channels;
        self.data[dst_start..dst_start + first_samples]
            .copy_from_slice(&interleaved[..first_samples]);

        let second_frames = to_push - first_frames;
        if second_frames > 0 {
            let second_samples = second_frames * self.channels;
            self.data[..second_samples]
                .copy_from_slice(&interleaved[first_samples..first_samples + second_samples]);
        }

        self.len_frames += to_push;
        to_push
    }

    fn pop_frames(&mut self, dst: &mut [f32]) -> usize {
        let want_frames = dst.len() / self.channels;
        let to_pop = want_frames.min(self.len_frames);
        if to_pop == 0 {
            return 0;
        }
        let first_frames = to_pop.min(self.capacity_frames - self.read_frame);
        let first_samples = first_frames * self.channels;
        let src_start = self.read_frame * self.channels;
        dst[..first_samples].copy_from_slice(&self.data[src_start..src_start + first_samples]);

        let second_frames = to_pop - first_frames;
        if second_frames > 0 {
            let second_samples = second_frames * self.channels;
            dst[first_samples..first_samples + second_samples]
                .copy_from_slice(&self.data[..second_samples]);
        }

        self.read_frame = (self.read_frame + to_pop) % self.capacity_frames;
        self.len_frames -= to_pop;
        to_pop
    }
}

struct StreamShared {
    ring: Mutex<RingBuffer>,
    not_full: Condvar,
    not_empty: Condvar,
    cancel: AtomicBool,
    worker_exited: AtomicBool,
    ring_capacity_samples: usize,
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
        if let Ok(mut ring) = self.shared.ring.lock() {
            ring.eof = true;
        }
        self.shared.worker_exited.store(true, Ordering::Release);
        self.shared.not_empty.notify_all();
        ACTIVE_DECODER_THREADS.fetch_sub(1, Ordering::AcqRel);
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
                continue;
            }

            let decoded = match self.decoder.decode(&packet) {
                Ok(buf) => buf,
                Err(SymphoniaError::DecodeError(_)) => {
                    continue;
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => return Err(AudioError::Unsupported(format!("decode: {e}"))),
            };

            let packet_frames = decoded.frames();
            if packet_frames == 0 {
                continue;
            }

            let spec = decoded.spec();
            let rate = spec.rate();
            let ch = spec.channels().count();
            validate_sample_rate(rate)?;
            validate_channel_count(ch)?;
            check_stream_format(&mut self.fixed_format, rate, ch)?;
            self.sample_rate = rate;
            self.channels = ch;

            let packet_samples = decoded.samples_interleaved();
            if ch == 0 || !packet_samples.is_multiple_of(ch) {
                return Err(AudioError::Limit(format!(
                    "decoded packet of {packet_samples} samples is not a whole number of \
                     {ch}-channel frames"
                )));
            }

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
            StreamOrigin::Bytes {
                data,
                ext: ext.map(str::to_owned),
            },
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
                    prefill_samples.extend_from_slice(&state.scratch[start..end]);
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

        let mut ring = RingBuffer::new(state.channels);
        let ring_capacity_samples = ring.capacity_samples();
        let pushed_frames = ring.push_frames(&prefill_samples);
        let overflow_samples = prefill_samples[pushed_frames * state.channels..].to_vec();
        let needs_worker = !hit_eof || !overflow_samples.is_empty();
        if !needs_worker {
            ring.eof = true;
        }

        let shared = Arc::new(StreamShared {
            ring: Mutex::new(ring),
            not_full: Condvar::new(),
            not_empty: Condvar::new(),
            cancel: AtomicBool::new(false),
            worker_exited: AtomicBool::new(!needs_worker),
            ring_capacity_samples,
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
        self.shared.ring_capacity_samples * std::mem::size_of::<f32>()
    }

    /// Signal the background decoder thread to stop and wake it immediately.
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::SeqCst);
        if let Ok(mut ring) = self.shared.ring.try_lock() {
            ring.eof = true;
        }
        self.shared.not_full.notify_all();
        self.shared.not_empty.notify_all();
    }

    /// True once the background decoder thread has exited (or no thread was spawned).
    pub fn is_finished(&self) -> bool {
        self.shared.worker_exited.load(Ordering::Acquire)
    }

    /// Cancel and synchronously join the background decoder thread (for deterministic teardown).
    pub fn join(&mut self) {
        self.cancel();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }

    /// Total number of currently live streaming decoder threads across the process.
    pub fn active_decoder_threads() -> usize {
        ACTIVE_DECODER_THREADS.load(Ordering::Acquire)
    }

    /// Pop up to `dst.len() / channels` interleaved frames from the ring buffer.
    ///
    /// When `wait == false` (real-time audio callback), never blocks: uses `try_lock`.
    /// When `wait == true` (offline rendering), waits for the background thread to refill.
    /// Returns `(frames_popped, reached_eof)`.
    fn pop_batch(&self, dst: &mut [f32], wait: bool) -> (usize, bool) {
        if !wait {
            let Ok(mut ring) = self.shared.ring.try_lock() else {
                return (0, false);
            };
            let popped = ring.pop_frames(dst);
            let eof = ring.eof && ring.len_frames == 0;
            if popped > 0 {
                self.shared.not_full.notify_one();
            }
            return (popped, eof);
        }

        let mut ring = self
            .shared
            .ring
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut waited_ms = 0u64;
        loop {
            let popped = ring.pop_frames(dst);
            if popped > 0 {
                self.shared.not_full.notify_one();
                return (popped, false);
            }
            if ring.eof || self.shared.cancel.load(Ordering::Acquire) {
                return (0, true);
            }
            self.shared.not_full.notify_one();
            let (guard, timeout) = self
                .shared
                .not_empty
                .wait_timeout(ring, Duration::from_millis(50))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            ring = guard;
            if timeout.timed_out() {
                waited_ms += 50;
                if waited_ms >= 2_000 {
                    return (0, ring.eof);
                }
            }
        }
    }
}

impl Drop for StreamingAudio {
    fn drop(&mut self) {
        // Never block in Drop because a finished voice may be dropped inside a real-time
        // audio callback; cancelling wakes the background thread to exit promptly.
        self.cancel();
    }
}

fn push_all_or_cancel(shared: &StreamShared, mut slice: &[f32], channels: usize) -> bool {
    while !slice.is_empty() {
        if shared.cancel.load(Ordering::SeqCst) {
            return false;
        }
        let mut ring = shared
            .ring
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if shared.cancel.load(Ordering::SeqCst) {
                return false;
            }
            let pushed = ring.push_frames(slice);
            if pushed > 0 {
                slice = &slice[pushed * channels..];
                shared.not_empty.notify_one();
                break;
            }
            // Timed wait avoids any lost-wakeup window if `cancel()` fired between checking
            // the atomic and entering `wait` while `try_lock` contended.
            let (guard, _) = shared
                .not_full
                .wait_timeout(ring, Duration::from_millis(10))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            ring = guard;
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
        if shared.cancel.load(Ordering::SeqCst) {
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

    /// Non-blocking signal to stop the underlying background decoder thread early.
    pub(crate) fn cancel(&self) {
        self.stream.cancel();
    }

    /// Ensure `curr` and `next` are populated before sampling when recovering from underrun.
    pub(crate) fn prepare(&mut self, wait: bool) {
        if !self.has_curr || !self.has_next {
            self.prime(wait);
        }
    }

    /// Linearly interpolated sample for output channel `out_ch`.
    pub(crate) fn sample(&self, out_ch: usize) -> f32 {
        if !self.has_curr {
            return 0.0;
        }
        let src_ch = if self.channels == 1 {
            0
        } else {
            out_ch.min(self.channels - 1)
        };
        let s0 = self.curr[src_ch];
        let s1 = if self.has_next { self.next[src_ch] } else { s0 };
        s0 + (s1 - s0) * (self.frac as f32)
    }

    /// Advance the stream cursor by `step` source frames. Returns `false` once EOF has
    /// been reached and the final frame has finished playing.
    pub(crate) fn advance(&mut self, step: f64, wait: bool) -> bool {
        if !self.has_curr {
            self.prime(wait);
            return !self.eof || self.has_curr;
        }

        self.frac += step.max(0.0);
        let whole = self.frac.floor() as usize;
        self.frac -= whole as f64;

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
