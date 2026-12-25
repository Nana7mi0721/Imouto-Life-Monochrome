//! Bounded-memory background streaming decoder for BGM and BGS tracks.
//!
//! Instead of retaining an entire decoded BGM/BGS track in memory (which can exceed
//! 80–120 MiB per track for long OGG/MP3 files), [`StreamingAudio`] decodes packets on a
//! dedicated background thread into a fixed-capacity interleaved `f32` ring buffer
//! strictly bounded below 2 MiB per active voice.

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
    check_stream_format, normalize_nonstandard_pcm_wav_slice, open_file_media_source,
    read_loop_tags, validate_channel_count, validate_sample_rate, MAX_CHANNELS,
    MAX_CONSECUTIVE_NON_PROGRESS,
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

#[cfg(test)]
pub(crate) static STREAM_THREAD_TEST_LOCK: Mutex<()> = Mutex::new(());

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
                if let Some(normalized) = normalize_nonstandard_pcm_wav_slice(data) {
                    hint.with_extension("wav");
                    Ok((Box::new(Cursor::new(normalized)), hint))
                } else {
                    if let Some(ext) = ext.as_deref().filter(|s| !s.is_empty()) {
                        hint.with_extension(ext);
                    }
                    Ok((Box::new(Cursor::new(SharedBytes(Arc::clone(data)))), hint))
                }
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
    ring_free_frames: AtomicUsize,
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
        let initial_free_frames = ring.free_frames();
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
            ring_free_frames: AtomicUsize::new(initial_free_frames),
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
        {
            let mut ring = self
                .shared
                .ring
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            ring.eof = true;
        }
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

    /// Pop up to `dst.len() / channels` interleaved frames from the ring buffer.
    ///
    /// When `wait == false` (real-time audio callback), never blocks and never invokes
    /// `Condvar` wakeups: uses `try_lock` and updates only the atomic ring watermark.
    /// When `wait == true` (offline rendering), waits for the background thread to refill.
    /// Returns `(frames_popped, reached_eof)`.
    fn pop_batch(&self, dst: &mut [f32], wait: bool) -> (usize, bool) {
        if !wait {
            let mut ring_guard = None;
            for _ in 0..64 {
                if let Ok(guard) = self.shared.ring.try_lock() {
                    ring_guard = Some(guard);
                    break;
                }
                std::hint::spin_loop();
            }
            let Some(mut ring) = ring_guard else {
                return (0, false);
            };
            let popped = ring.pop_frames(dst);
            if popped > 0 {
                self.shared
                    .ring_free_frames
                    .store(ring.free_frames(), Ordering::Release);
                return (popped, false);
            }
            let eof = ring.eof || self.shared.cancel.load(Ordering::Acquire);
            return (0, eof);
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
                self.shared
                    .ring_free_frames
                    .store(ring.free_frames(), Ordering::Release);
                drop(ring);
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
        let mut ring = shared
            .ring
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if shared.cancel.load(Ordering::Acquire) {
                return false;
            }
            let pushed = ring.push_frames(slice);
            if pushed > 0 {
                slice = &slice[pushed * channels..];
                shared
                    .ring_free_frames
                    .store(ring.free_frames(), Ordering::Release);
                drop(ring);
                shared.not_empty.notify_one();
                break;
            }
            // Bounded wait eliminates RT `Condvar::notify_one()` syscalls while keeping
            // wake latency (<= DECODER_FULL_WAIT) far below the 256 KiB ring capacity.
            let (guard, _) = shared
                .not_full
                .wait_timeout(ring, DECODER_FULL_WAIT)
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

    #[test]
    fn streaming_audio_decodes_nonstandard_26b_fmt_wav_from_bytes_and_file() {
        let _serial = STREAM_THREAD_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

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

        let drain_stream = |stream: StreamingAudio| -> Vec<f32> {
            assert_eq!(stream.sample_rate(), rate);
            assert_eq!(stream.channels(), channels);
            let mut mixer = Mixer::new(rate, channels);
            mixer.play_bgm_stream(stream, 1.0, 0, 1.0);
            mixer.render(frames)
        };

        // Bytes path: with "wav" hint, without hint, and with unrelated ".bin" hint.
        let shared26 = Arc::new(wav26.clone());
        for (gen, ext) in [(101, Some("wav")), (102, None), (103, Some("bin"))] {
            let stream = StreamingAudio::open_bytes(Arc::clone(&shared26), ext, false, gen)
                .unwrap_or_else(|e| panic!("open_bytes(ext={ext:?}) failed: {e}"));
            let rendered = drain_stream(stream);
            assert_eq!(rendered, expected.samples);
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
            let rendered = drain_stream(stream);
            assert_eq!(rendered, expected.samples);
        }

        let _ = std::fs::remove_dir_all(&scratch);

        let deadline = Instant::now() + Duration::from_millis(200);
        while StreamingAudio::active_decoder_threads() != 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(StreamingAudio::active_decoder_threads(), 0);
    }

    #[test]
    fn rt_streaming_consumption_and_midstream_cancel_exits_decoder_promptly() {
        let _serial = STREAM_THREAD_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // 1 second of 48 kHz stereo PCM (96,000 samples > 65,536 ring capacity).
        let wav = Arc::new(const_wav_bytes(0.5, 48_000, 48_000, 2));
        let stream = StreamingAudio::open_bytes(Arc::clone(&wav), Some("wav"), true, 1)
            .expect("open streaming audio");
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

        // Mid-stream cancellation via RT fade-out completion -> control-thread retirement drop.
        mixer.stop_bgm(1);
        let mut fade_buf = vec![0.0f32; 1_024 * 2];
        mixer.render_into(&mut fade_buf);
        assert!(!mixer.bgm_playing());
        assert_eq!(mixer.retired_voice_count(), 1);
        assert_eq!(mixer.retired_overflow_count(), 0);

        let t0 = Instant::now();
        let retired = mixer.take_retired();
        drop(retired);

        let deadline = t0 + Duration::from_millis(100);
        while StreamingAudio::active_decoder_threads() != 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            StreamingAudio::active_decoder_threads(),
            0,
            "decoder thread must exit within < 100 ms after control-thread drop (elapsed {:?})",
            t0.elapsed()
        );

        // Also verify pure atomic `cancel_rt()` (no Condvar wakeup at all) terminates a
        // full-ring decoder thread within < 100 ms via `DECODER_FULL_WAIT`.
        let stream2 = StreamingAudio::open_bytes(wav, Some("wav"), true, 2)
            .expect("open second streaming audio");
        std::thread::sleep(Duration::from_millis(20));
        let t1 = Instant::now();
        stream2.cancel_rt();
        let deadline2 = t1 + Duration::from_millis(100);
        while !stream2.is_finished() && Instant::now() < deadline2 {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            stream2.is_finished(),
            "cancel_rt() alone must stop a full-ring decoder within < 100 ms (elapsed {:?})",
            t1.elapsed()
        );
        drop(stream2);
        let deadline3 = Instant::now() + Duration::from_millis(100);
        while StreamingAudio::active_decoder_threads() != 0 && Instant::now() < deadline3 {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(StreamingAudio::active_decoder_threads(), 0);
    }

    #[test]
    fn parked_streaming_bgm_defers_drop_when_retired_queue_is_full() {
        let _serial = STREAM_THREAD_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let wav = Arc::new(const_wav_bytes(0.4, 48_000, 48_000, 2));
        let stream =
            StreamingAudio::open_bytes(wav, Some("wav"), true, 3).expect("open streaming audio");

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
        let t0 = Instant::now();
        let taken = mixer.take_retired();
        assert_eq!(taken.len(), filled + 1);
        assert_eq!(mixer.retired_voice_count(), 0);
        drop(taken);

        let deadline = t0 + Duration::from_millis(100);
        while StreamingAudio::active_decoder_threads() != 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            StreamingAudio::active_decoder_threads(),
            0,
            "parked streaming decoder thread must exit within < 100 ms after drain"
        );
    }

    #[test]
    fn stream_voice_source_advance_clamps_extreme_and_non_finite_steps() {
        let _serial = STREAM_THREAD_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // Non-looping 2,000-frame mono WAV so a clamped single advance of 10_000 frames
        // consumes at most MAX_ADVANCE_FRAMES_PER_SAMPLE (512) and does not jump to EOF.
        let wav = Arc::new(const_wav_bytes(0.25, 2_000, 48_000, 1));
        let stream = StreamingAudio::open_bytes(wav, Some("wav"), false, 301)
            .expect("open non-looping stream");
        let mut src = StreamVoiceSource::new(stream);
        src.prepare(true);

        let t0 = Instant::now();
        assert!(
            src.advance(10_000.0, true),
            "extreme step must clamp to <= MAX_ADVANCE_FRAMES_PER_SAMPLE instead of jumping past 2,000 frames"
        );
        assert!(
            t0.elapsed() < Duration::from_millis(50),
            "clamped advance must return promptly"
        );
        assert!(src.frac.is_finite() && (0.0..1.0).contains(&src.frac));
        assert!(src.sample(0).is_finite());

        // Non-finite and negative steps must never hang or poison `frac`.
        for bad_step in [f64::INFINITY, f64::NAN, -100.0, 1e12] {
            let _ = src.advance(bad_step, false);
            assert!(
                src.frac.is_finite() && (0.0..1.0).contains(&src.frac),
                "frac poisoned after step {bad_step:?}: {}",
                src.frac
            );
            assert!(src.sample(0).is_finite());
        }

        drop(src);
        let deadline = Instant::now() + Duration::from_millis(200);
        while StreamingAudio::active_decoder_threads() != 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(StreamingAudio::active_decoder_threads(), 0);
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

        let _serial = STREAM_THREAD_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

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

            let ring = RingBuffer::new(1);
            let free = ring.free_frames();
            let cap = ring.capacity_samples();
            let shared = Arc::new(StreamShared {
                ring: Mutex::new(ring),
                not_full: Condvar::new(),
                not_empty: Condvar::new(),
                cancel: AtomicBool::new(false),
                worker_exited: AtomicBool::new(false),
                ring_free_frames: AtomicUsize::new(free),
                ring_capacity_samples: cap,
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
            assert_eq!(StreamingAudio::active_decoder_threads(), 0);
        }
    }
}
