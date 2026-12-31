//! Software mixer: 1 BGM voice + 1 BGS ambience voice + up to [`MAX_SE_VOICES`] concurrent SE voices.
//!
//! The mixer is completely independent of any audio device. `render(frames)` produces the next
//! chunk of interleaved f32 output, so it can be unit-tested offline and also drives the cpal
//! callback. Sample-rate conversion and pitch scaling are done per voice with linear
//! interpolation, so sources whose sample rate or pitch differs from the output device mix
//! cleanly whether backed by a buffered [`DecodedAudio`] or a [`StreamingAudio`] source.
//!
//! Contract (pinned by `tests/mixer_contract.rs` and `tests/streaming_and_lru.rs`):
//! * per-voice volume (clamped to 0..=1) and master BGM/SE volume (clamped to
//!   `0..=MAX_MASTER_VOLUME`) multiply;
//! * BGM is a single replaceable voice; a non-looping voice ends and is dropped;
//! * a BGM started with a fade-in ramps monotonically from near-silence up to full gain and
//!   then stays there; an SE started with a delay stays silent (and does not advance its
//!   source cursor) until the delay elapses;
//! * a fading BGM ramps monotonically to silence and is then dropped;
//! * once a voice reports `done` inside a render chunk it contributes silence for the rest of
//!   that chunk (a finished one-shot SE must not hold its last sample as a DC tail);
//! * the BGS ambience bus shares the BGM master volume bus (`bgm_volume`);
//! * while paused, rendering emits silence without advancing voice cursors or envelopes;
//! * output samples are clamped to [-1.0, 1.0]; mono sources fan out to all output channels,
//!   and channel-count reductions mix source channels instead of dropping them.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use crate::decode::DecodedAudio;
use crate::stream::{StreamVoiceSource, StreamingAudio};

/// The rate at which WOLF RPG Editor advances game frames. Used to translate `SoundCmd.frames`
/// (a fade length in game frames) into output samples.
pub const GAME_FPS: f32 = 60.0;

/// Maximum number of concurrent SE voices.
///
/// When the bus is full, the oldest voice is dropped to make room for the new
/// one: a script that fires dozens of one-frame UI sounds must not grow the mix
/// without bound, and dropping a tail is less audible than rejecting a new cue.
pub const MAX_SE_VOICES: usize = 32;

/// Pre-allocated capacity for voices retired on the real-time audio callback thread and
/// deferred for drop on a non-real-time control thread.
const MAX_RETIRED_VOICES: usize = 256;

/// Maximum allowed master bus volume gain (`120%`), aligned with the game's `0..=120%`
/// volume sliders while output clipping (`[-1.0, 1.0]`) prevents distortion.
pub const MAX_MASTER_VOLUME: f32 = 1.2;

/// Minimum allowed playback pitch ratio (25% speed).
pub const MIN_PITCH: f32 = 0.25;

/// Maximum allowed playback pitch ratio (400% speed).
pub const MAX_PITCH: f32 = 4.0;

/// Master output gain multiplier applied while audio focus ducking is active.
pub const DUCK_GAIN: f32 = 0.25;

/// Linear ramp duration (in milliseconds) when transitioning between unducked (`1.0`) and
/// ducked ([`DUCK_GAIN`]) master gain to avoid audible clicks.
pub const DUCK_RAMP_MS: f32 = 30.0;

/// Clamp a master bus volume into `[0.0, MAX_MASTER_VOLUME]`, mapping `NaN` to `0.0` so
/// a non-finite gain can never poison mixed output.
fn sanitize_master_volume(volume: f32) -> f32 {
    if volume.is_nan() {
        0.0
    } else {
        volume.clamp(0.0, MAX_MASTER_VOLUME)
    }
}

/// Clamp a per-voice volume into `[0.0, 1.0]`, mapping `NaN` to `0.0`.
fn sanitize_voice_volume(volume: f32) -> f32 {
    if volume.is_nan() {
        0.0
    } else {
        volume.clamp(0.0, 1.0)
    }
}

/// Clamp a playback pitch ratio into `[MIN_PITCH, MAX_PITCH]`, falling back to `1.0` for
/// non-positive or non-finite values.
pub fn sanitize_pitch(pitch: f32) -> f32 {
    if !pitch.is_finite() || pitch <= 0.0 {
        1.0
    } else {
        pitch.clamp(MIN_PITCH, MAX_PITCH)
    }
}

/// Convert a WOLF `SoundCmd.pitch` percentage (`100` = normal speed) to a clamped playback ratio.
///
/// Values `<= 0` safely map to `1.0`.
pub fn wolf_pitch_to_ratio(wolf_pitch: i32) -> f32 {
    if wolf_pitch <= 0 {
        1.0
    } else {
        sanitize_pitch(wolf_pitch as f32 / 100.0)
    }
}

/// Translate a length in game frames (60 fps) to output frames at `out_rate` Hz.
///
/// Returns at least 1 so a non-zero fade/delay is always observable.
fn game_frames_to_output(game_frames: u32, out_rate: u32) -> u32 {
    let total = ((game_frames as f64 * out_rate as f64) / GAME_FPS as f64).round() as u32;
    total.max(1)
}

/// Rescale an output-frame duration by `ratio`, keeping any non-zero duration at least 1 frame.
fn scale_output_frames(frames: u32, ratio: f64) -> u32 {
    if frames == 0 {
        return 0;
    }
    let scaled = (f64::from(frames) * ratio).round();
    if !scaled.is_finite() || scaled >= f64::from(u32::MAX) {
        u32::MAX
    } else {
        (scaled as u32).max(1)
    }
}

struct FadeOut {
    frames_left: u32,
    frames_total: u32,
}

impl FadeOut {
    /// Consume one output frame, returning the gain to apply to it.
    fn next_gain(&mut self) -> f32 {
        if self.frames_total == 0 {
            return 0.0;
        }
        let gain = self.frames_left as f32 / self.frames_total as f32;
        if self.frames_left > 0 {
            self.frames_left -= 1;
        }
        gain
    }

    fn is_done(&self) -> bool {
        self.frames_left == 0
    }
}

/// Linear fade-in envelope for a BGM/BGS voice. One step per output frame so it reaches full
/// gain exactly after `frames_total` output frames.
struct FadeIn {
    frames_left: u32,
    frames_total: u32,
}

impl FadeIn {
    /// Consume one output frame, returning the gain to apply to it. The first sample is
    /// `1/total` and the value climbs to `1.0` on the final sample, so the envelope is
    /// strictly monotonic and never exceeds unity.
    fn next_gain(&mut self) -> f32 {
        if self.frames_total == 0 {
            return 1.0;
        }
        let gain = (self.frames_total - self.frames_left + 1) as f32 / self.frames_total as f32;
        if self.frames_left > 0 {
            self.frames_left -= 1;
        }
        gain
    }

    fn is_done(&self) -> bool {
        self.frames_left == 0
    }
}

enum VoiceSource {
    Buffered {
        audio: Arc<DecodedAudio>,
        /// Playback position in source frames (fractional for resampling).
        pos: f64,
    },
    Streaming(StreamVoiceSource),
}

impl VoiceSource {
    fn sample_rate(&self) -> u32 {
        match self {
            VoiceSource::Buffered { audio, .. } => audio.sample_rate,
            VoiceSource::Streaming(stream) => stream.sample_rate(),
        }
    }

    fn prepare(&mut self, wait_for_stream: bool) {
        if let VoiceSource::Streaming(stream) = self {
            stream.prepare(wait_for_stream);
        }
    }

    fn sample(&self, out_ch: usize, out_channels: usize) -> f32 {
        match self {
            VoiceSource::Buffered { audio, pos } => {
                let total = audio.frames();
                if total == 0 {
                    return 0.0;
                }
                let pos = pos.max(0.0);
                let i0 = (pos.floor() as usize).min(total - 1);
                let frac = (pos - i0 as f64) as f32;
                let i1 = (i0 + 1).min(total - 1);
                let s0 = audio.sample_mixed(i0, out_ch, out_channels);
                let s1 = audio.sample_mixed(i1, out_ch, out_channels);
                s0 + (s1 - s0) * frac
            }
            VoiceSource::Streaming(stream) => stream.sample(out_ch, out_channels),
        }
    }

    fn advance(&mut self, step: f64, looping: bool, wait_for_stream: bool) -> bool {
        match self {
            VoiceSource::Buffered { audio, pos } => {
                *pos += step;
                let total = audio.frames() as f64;
                if total <= 0.0 {
                    return false;
                }
                if looping {
                    *pos = wrap_loop_position(*pos, audio.loop_start, audio.loop_end, total);
                    true
                } else {
                    *pos < total
                }
            }
            VoiceSource::Streaming(stream) => stream.advance(step, wait_for_stream),
        }
    }

    fn stream_memory_bytes(&self) -> Option<usize> {
        match self {
            VoiceSource::Buffered { .. } => None,
            VoiceSource::Streaming(stream) => Some(stream.ring_memory_bytes()),
        }
    }

    fn stream_generation(&self) -> Option<u64> {
        match self {
            VoiceSource::Buffered { .. } => None,
            VoiceSource::Streaming(stream) => Some(stream.generation()),
        }
    }

    fn cancel_stream_rt(&self) {
        if let VoiceSource::Streaming(stream) = self {
            stream.cancel_rt();
        }
    }
}

pub(crate) struct Voice {
    source: VoiceSource,
    looping: bool,
    volume: f32,
    pitch: f32,
    fade: Option<FadeOut>,
    /// Fade-in envelope (None = play at full gain immediately).
    fade_in: Option<FadeIn>,
    /// SE start delay in output frames: the voice emits silence and does not advance while
    /// this is non-zero (0 = start immediately).
    delay_left: u32,
    done: bool,
    /// Set if the real-time callback parked this finished voice in-place because
    /// `retired_voices` was already at capacity.
    retirement_deferred: bool,
}

impl Voice {
    fn from_shared_audio(audio: Arc<DecodedAudio>, looping: bool, volume: f32, pitch: f32) -> Self {
        Voice {
            source: VoiceSource::Buffered { audio, pos: 0.0 },
            looping,
            volume: sanitize_voice_volume(volume),
            pitch: sanitize_pitch(pitch),
            fade: None,
            fade_in: None,
            delay_left: 0,
            done: false,
            retirement_deferred: false,
        }
    }

    fn from_stream(stream: StreamingAudio, volume: f32, pitch: f32) -> Self {
        Voice {
            source: VoiceSource::Streaming(StreamVoiceSource::new(stream)),
            // StreamingAudio's background decoder owns looping and EOF.
            looping: false,
            volume: sanitize_voice_volume(volume),
            pitch: sanitize_pitch(pitch),
            fade: None,
            fade_in: None,
            delay_left: 0,
            done: false,
            retirement_deferred: false,
        }
    }

    fn with_fade_in(mut self, fade_frames: u32, out_rate: u32) -> Self {
        if fade_frames > 0 {
            let total = game_frames_to_output(fade_frames, out_rate);
            self.fade_in = Some(FadeIn {
                frames_left: total,
                frames_total: total,
            });
        }
        self
    }

    fn refresh(&mut self, volume: f32, pitch: f32, fade_in_frames: u32, out_rate: u32) {
        self.volume = sanitize_voice_volume(volume);
        self.pitch = sanitize_pitch(pitch);
        let was_fading_out = self.fade.take().is_some();
        if fade_in_frames == 0 {
            self.fade_in = None;
        } else if was_fading_out {
            let total = game_frames_to_output(fade_in_frames, out_rate);
            self.fade_in = Some(FadeIn {
                frames_left: total,
                frames_total: total,
            });
        }
    }

    fn rescale_output_frames(&mut self, ratio: f64) {
        self.delay_left = scale_output_frames(self.delay_left, ratio);
        if let Some(fade) = self.fade.as_mut() {
            fade.frames_left = scale_output_frames(fade.frames_left, ratio);
            fade.frames_total = scale_output_frames(fade.frames_total, ratio)
                .max(fade.frames_left)
                .max(1);
        }
        if let Some(fade_in) = self.fade_in.as_mut() {
            fade_in.frames_left = scale_output_frames(fade_in.frames_left, ratio);
            fade_in.frames_total = scale_output_frames(fade_in.frames_total, ratio)
                .max(fade_in.frames_left)
                .max(1);
        }
    }

    /// Read the interpolated sample at the current position for output channel `out_ch` of
    /// an `out_channels`-channel output frame.
    fn sample(&self, out_ch: usize, out_channels: usize) -> f32 {
        self.source.sample(out_ch, out_channels)
    }

    /// Advance the playback cursor. Returns `false` when a non-looping voice has finished.
    fn advance(&mut self, out_rate: u32, wait_for_stream: bool) -> bool {
        let base_step = if out_rate == 0 {
            1.0
        } else {
            self.source.sample_rate() as f64 / out_rate as f64
        };
        let step = base_step * f64::from(self.pitch);
        self.source.advance(step, self.looping, wait_for_stream)
    }
}

/// Wrap a playback cursor into the active loop region, or the whole track.
///
/// Euclidean remainder keeps the wrap O(1) even when one resampling step is
/// larger than the loop, and it maps a negative or non-finite cursor back into
/// `[0, total)` instead of relying on a potentially huge `while` loop.
fn wrap_loop_position(pos: f64, loop_start: Option<u64>, loop_end: Option<u64>, total: f64) -> f64 {
    if total <= 0.0 || !pos.is_finite() {
        return 0.0;
    }
    if let (Some(start), Some(end)) = (loop_start, loop_end) {
        let start = start as f64;
        let end = (end as f64).min(total);
        if end > start {
            if pos >= end {
                return start + (pos - start).rem_euclid(end - start);
            }
            return pos.max(0.0);
        }
    }
    if pos >= total {
        return pos.rem_euclid(total);
    }
    pos.max(0.0)
}

/// Software mixer. Output is always interleaved f32.
pub struct Mixer {
    out_rate: u32,
    out_channels: u16,
    bgm: Option<Voice>,
    /// Background ambience (`140` BGS): a second looping bus under the BGM.
    bgs: Option<Voice>,
    ses: Vec<Voice>,
    /// Bounded queue of voices finished during real-time `render_into` callbacks,
    /// deferred here so `drop(Voice)` never runs on the OS audio callback thread.
    retired_voices: Vec<Voice>,
    /// Shared flag set whenever `retired_voices` becomes non-empty or a finished voice is
    /// parked awaiting control-thread cleanup, allowing `Engine` to skip locking `Mixer` on
    /// idle frames.
    has_retired: Arc<AtomicBool>,
    /// Count of real-time voice retirements that encountered a full `retired_voices` buffer
    /// and had to park the finished voice in-place until the control thread drained it.
    retired_overflow_count: Arc<AtomicU64>,
    bgm_volume: f32,
    se_volume: f32,
    paused: bool,
    ducked: bool,
    duck_gain: f32,
}

impl Mixer {
    /// Create a mixer targeting `out_rate` Hz and `out_channels` channels.
    pub fn new(out_rate: u32, out_channels: u16) -> Self {
        Self::new_with_retired_state(
            out_rate,
            out_channels,
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicU64::new(0)),
        )
    }

    pub(crate) fn new_with_retired_state(
        out_rate: u32,
        out_channels: u16,
        has_retired: Arc<AtomicBool>,
        retired_overflow_count: Arc<AtomicU64>,
    ) -> Self {
        Mixer {
            out_rate,
            out_channels: out_channels.max(1),
            bgm: None,
            bgs: None,
            ses: Vec::with_capacity(MAX_SE_VOICES),
            retired_voices: Vec::with_capacity(MAX_RETIRED_VOICES),
            has_retired,
            retired_overflow_count,
            bgm_volume: 1.0,
            se_volume: 1.0,
            paused: false,
            ducked: false,
            duck_gain: 1.0,
        }
    }

    fn has_retirement_slot(&self) -> bool {
        self.retired_voices.len() < self.retired_voices.capacity()
    }

    fn parked_done_count(&self) -> usize {
        usize::from(self.bgm.as_ref().is_some_and(|v| v.done))
            + usize::from(self.bgs.as_ref().is_some_and(|v| v.done))
            + self.ses.iter().filter(|v| v.done).count()
    }

    /// Move a finished voice into `retired_voices` without reallocating, blocking, or
    /// invoking `Condvar` wakeups on the real-time callback thread.
    ///
    /// Returns `Err(voice)` when the pre-allocated queue is full so the caller never
    /// drops a `Voice` on the real-time audio thread.
    // Returned unboxed because boxing on overflow would allocate on the RT audio thread.
    #[allow(clippy::result_large_err)]
    fn retire_voice(&mut self, mut voice: Voice) -> Result<(), Voice> {
        voice.source.cancel_stream_rt();
        if self.retired_voices.len() < self.retired_voices.capacity() {
            self.retired_voices.push(voice);
            self.has_retired.store(true, Ordering::Release);
            Ok(())
        } else {
            if !voice.retirement_deferred {
                voice.retirement_deferred = true;
                self.retired_overflow_count.fetch_add(1, Ordering::Relaxed);
            }
            self.has_retired.store(true, Ordering::Release);
            Err(voice)
        }
    }

    /// Park a finished voice in-place when `retired_voices` is full so the real-time
    /// callback never drops heap or streaming state on the OS audio thread.
    fn defer_parked_voice(
        voice: &mut Voice,
        has_retired: &AtomicBool,
        retired_overflow_count: &AtomicU64,
    ) {
        if !voice.retirement_deferred {
            voice.retirement_deferred = true;
            voice.source.cancel_stream_rt();
            retired_overflow_count.fetch_add(1, Ordering::Relaxed);
            has_retired.store(true, Ordering::Release);
        }
    }

    fn sweep_parked_into(&mut self, out: &mut Vec<Voice>) {
        if self.bgm.as_ref().is_some_and(|v| v.done) {
            if let Some(voice) = self.bgm.take() {
                voice.source.cancel_stream_rt();
                out.push(voice);
            }
        }
        if self.bgs.as_ref().is_some_and(|v| v.done) {
            if let Some(voice) = self.bgs.take() {
                voice.source.cancel_stream_rt();
                out.push(voice);
            }
        }
        let mut idx = 0;
        while idx < self.ses.len() {
            if self.ses[idx].done {
                let voice = self.ses.remove(idx);
                voice.source.cancel_stream_rt();
                out.push(voice);
            } else {
                idx += 1;
            }
        }
    }

    /// Number of finished voices currently awaiting control-thread drop (both queued in
    /// `retired_voices` and any overflow voices parked in-place).
    pub fn retired_voice_count(&self) -> usize {
        self.retired_voices.len() + self.parked_done_count()
    }

    /// Number of times real-time retirement encountered a full `retired_voices` queue.
    pub fn retired_overflow_count(&self) -> u64 {
        self.retired_overflow_count.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn fill_retired_for_test(&mut self) -> usize {
        let silent = Arc::new(DecodedAudio {
            sample_rate: self.out_rate,
            channels: 1,
            samples: vec![0.0; 2],
            loop_start: None,
            loop_end: None,
        });
        while self.retired_voices.len() < self.retired_voices.capacity() {
            let mut v = Voice::from_shared_audio(Arc::clone(&silent), false, 1.0, 1.0);
            v.done = true;
            self.retired_voices.push(v);
        }
        self.has_retired.store(true, Ordering::Release);
        self.retired_voices.len()
    }

    /// Drop all retired and parked finished voices on the caller's (non-real-time) thread,
    /// returning how many were released. Preserves `retired_voices`'s pre-allocated capacity.
    pub fn drain_retired(&mut self) -> usize {
        let mut count = self.retired_voices.len();
        self.retired_voices.clear();
        if self.bgm.as_ref().is_some_and(|v| v.done) {
            self.bgm = None;
            count += 1;
        }
        if self.bgs.as_ref().is_some_and(|v| v.done) {
            self.bgs = None;
            count += 1;
        }
        let before = self.ses.len();
        self.ses.retain(|v| !v.done);
        count += before - self.ses.len();
        self.has_retired.store(false, Ordering::Release);
        count
    }

    /// Extract retired and parked finished voices for dropping *outside* the `Mutex<Mixer>`
    /// critical section, while preserving `retired_voices`'s pre-allocated capacity inside
    /// `Mixer`.
    pub(crate) fn take_retired(&mut self) -> Vec<Voice> {
        self.has_retired.store(false, Ordering::Release);
        let parked = self.parked_done_count();
        if self.retired_voices.is_empty() && parked == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(self.retired_voices.len() + parked);
        out.append(&mut self.retired_voices);
        if parked > 0 {
            self.sweep_parked_into(&mut out);
        }
        out
    }

    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }

    pub fn out_channels(&self) -> u16 {
        self.out_channels
    }

    /// Update the output sample rate and channel count (used after audio device recovery).
    /// In-flight fade and start-delay frame counts are rescaled by `out_rate / old_rate` so
    /// their wall-clock durations survive a sample-rate change.
    pub fn set_output_format(&mut self, out_rate: u32, out_channels: u16) {
        let old_rate = self.out_rate;
        if out_rate != old_rate && old_rate > 0 {
            let ratio = f64::from(out_rate) / f64::from(old_rate);
            if let Some(voice) = self.bgm.as_mut() {
                voice.rescale_output_frames(ratio);
            }
            if let Some(voice) = self.bgs.as_mut() {
                voice.rescale_output_frames(ratio);
            }
            for voice in self.ses.iter_mut() {
                voice.rescale_output_frames(ratio);
            }
        }
        self.out_rate = out_rate;
        self.out_channels = out_channels.max(1);
    }

    /// Pause or resume mixing. While paused, `render` / `render_into` emit silence without
    /// advancing any voice cursors, fades, or start delays.
    pub fn set_paused(&mut self, paused: bool) {
        self.drain_retired();
        self.paused = paused;
    }

    pub(crate) fn set_paused_detached(&mut self, paused: bool) -> Vec<Voice> {
        self.paused = paused;
        self.take_retired()
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Enable or disable master audio focus ducking.
    ///
    /// When ducked, the master output smoothly ramps linearly over [`DUCK_RAMP_MS`] toward
    /// [`DUCK_GAIN`]; when unducked, it ramps back toward `1.0`.
    pub fn set_ducked(&mut self, ducked: bool) {
        self.drain_retired();
        self.ducked = ducked;
    }

    pub(crate) fn set_ducked_detached(&mut self, ducked: bool) -> Vec<Voice> {
        self.ducked = ducked;
        self.take_retired()
    }

    /// True when master audio focus ducking is currently requested.
    pub fn is_ducked(&self) -> bool {
        self.ducked
    }

    /// Current smoothed master ducking multiplier in `[DUCK_GAIN, 1.0]`.
    pub fn duck_gain(&self) -> f32 {
        self.duck_gain
    }

    /// Start (or replace) the single BGM voice at full gain immediately.
    pub fn play_bgm(&mut self, audio: DecodedAudio, looping: bool, volume: f32) {
        self.play_bgm_with_fade(audio, looping, volume, 0);
    }

    /// Start (or replace) the single BGM voice with an optional linear fade-in.
    ///
    /// `fade_frames` is a length in game frames (60 fps), matching `SoundCmd.frames`; 0 plays
    /// at full gain immediately.
    pub fn play_bgm_with_fade(
        &mut self,
        audio: DecodedAudio,
        looping: bool,
        volume: f32,
        fade_frames: u32,
    ) {
        self.play_bgm_with_options(audio, looping, volume, fade_frames, 1.0);
    }

    /// Start (or replace) the single BGM voice from a buffered [`DecodedAudio`] with fade-in
    /// and pitch scaling.
    pub fn play_bgm_with_options(
        &mut self,
        audio: DecodedAudio,
        looping: bool,
        volume: f32,
        fade_frames: u32,
        pitch: f32,
    ) {
        self.drain_retired();
        let voice = Voice::from_shared_audio(Arc::new(audio), looping, volume, pitch)
            .with_fade_in(fade_frames, self.out_rate);
        self.bgm = Some(voice);
    }

    pub(crate) fn replace_bgm_with_options(
        &mut self,
        audio: DecodedAudio,
        looping: bool,
        volume: f32,
        fade_frames: u32,
        pitch: f32,
    ) -> Vec<Voice> {
        let mut out = self.take_retired();
        let voice = Voice::from_shared_audio(Arc::new(audio), looping, volume, pitch)
            .with_fade_in(fade_frames, self.out_rate);
        if let Some(old) = self.bgm.replace(voice) {
            old.source.cancel_stream_rt();
            out.push(old);
        }
        out
    }

    /// Start (or replace) the single BGM voice from a bounded-memory [`StreamingAudio`] source.
    pub fn play_bgm_stream(
        &mut self,
        stream: StreamingAudio,
        volume: f32,
        fade_frames: u32,
        pitch: f32,
    ) {
        self.drain_retired();
        let voice =
            Voice::from_stream(stream, volume, pitch).with_fade_in(fade_frames, self.out_rate);
        self.bgm = Some(voice);
    }

    pub(crate) fn replace_bgm_stream(
        &mut self,
        stream: StreamingAudio,
        volume: f32,
        fade_frames: u32,
        pitch: f32,
    ) -> Vec<Voice> {
        let mut out = self.take_retired();
        let voice =
            Voice::from_stream(stream, volume, pitch).with_fade_in(fade_frames, self.out_rate);
        if let Some(old) = self.bgm.replace(voice) {
            old.source.cancel_stream_rt();
            out.push(old);
        }
        out
    }

    /// Start a new SE voice; multiple SE voices play concurrently.
    pub fn play_se(&mut self, audio: DecodedAudio, volume: f32) {
        self.play_se_delayed(audio, volume, 0);
    }

    /// Start a new SE voice that stays silent for `delay_frames` game frames before it begins.
    ///
    /// `delay_frames` is the `SoundCmd.frames` start delay in game frames (60 fps); 0 starts
    /// immediately. The source cursor is not advanced while the voice is still delayed, so no
    /// audio is skipped. At [`MAX_SE_VOICES`] concurrent voices the oldest one is dropped to
    /// make room for this one.
    pub fn play_se_delayed(&mut self, audio: DecodedAudio, volume: f32, delay_frames: u32) {
        self.play_se_shared(Arc::new(audio), volume, delay_frames, 1.0);
    }

    /// Start a new SE voice backed by a shared `Arc<DecodedAudio>` without cloning PCM samples.
    pub fn play_se_shared(
        &mut self,
        audio: Arc<DecodedAudio>,
        volume: f32,
        delay_frames: u32,
        pitch: f32,
    ) {
        self.drain_retired();
        let mut voice = Voice::from_shared_audio(audio, false, volume, pitch);
        if delay_frames > 0 {
            voice.delay_left = game_frames_to_output(delay_frames, self.out_rate);
        }
        if self.ses.len() >= MAX_SE_VOICES {
            self.ses.remove(0);
        }
        self.ses.push(voice);
    }

    pub(crate) fn push_se_shared(
        &mut self,
        audio: Arc<DecodedAudio>,
        volume: f32,
        delay_frames: u32,
        pitch: f32,
    ) -> Vec<Voice> {
        let mut out = self.take_retired();
        let mut voice = Voice::from_shared_audio(audio, false, volume, pitch);
        if delay_frames > 0 {
            voice.delay_left = game_frames_to_output(delay_frames, self.out_rate);
        }
        if self.ses.len() >= MAX_SE_VOICES {
            out.push(self.ses.remove(0));
        }
        self.ses.push(voice);
        out
    }

    /// Stop the BGM. `fade_frames` is a length in game frames (60 fps); 0 stops immediately.
    pub fn stop_bgm(&mut self, fade_frames: u32) {
        self.drain_retired();
        if fade_frames == 0 {
            self.bgm = None;
            return;
        }
        if let Some(voice) = self.bgm.as_mut() {
            let total =
                ((fade_frames as f64 * self.out_rate as f64) / GAME_FPS as f64).round() as u32;
            voice.fade = Some(FadeOut {
                frames_left: total.max(1),
                frames_total: total.max(1),
            });
        }
    }

    pub(crate) fn stop_bgm_detached(&mut self, fade_frames: u32) -> Vec<Voice> {
        let mut out = self.take_retired();
        if fade_frames == 0 {
            if let Some(old) = self.bgm.take() {
                old.source.cancel_stream_rt();
                out.push(old);
            }
            return out;
        }
        if let Some(voice) = self.bgm.as_mut() {
            let total =
                ((fade_frames as f64 * self.out_rate as f64) / GAME_FPS as f64).round() as u32;
            voice.fade = Some(FadeOut {
                frames_left: total.max(1),
                frames_total: total.max(1),
            });
        }
        out
    }

    /// Start (or replace) the single BGS voice with an optional linear fade-in.
    ///
    /// BGS is WOLF's ambience bus (rain, wind, cicadas). It plays alongside the BGM
    /// rather than replacing it, so it needs its own voice.
    pub fn play_bgs_with_fade(
        &mut self,
        audio: DecodedAudio,
        looping: bool,
        volume: f32,
        fade_frames: u32,
    ) {
        self.play_bgs_with_options(audio, looping, volume, fade_frames, 1.0);
    }

    /// Start (or replace) the single BGS voice from a buffered [`DecodedAudio`] with fade-in
    /// and pitch scaling.
    pub fn play_bgs_with_options(
        &mut self,
        audio: DecodedAudio,
        looping: bool,
        volume: f32,
        fade_frames: u32,
        pitch: f32,
    ) {
        self.drain_retired();
        let voice = Voice::from_shared_audio(Arc::new(audio), looping, volume, pitch)
            .with_fade_in(fade_frames, self.out_rate);
        self.bgs = Some(voice);
    }

    /// Start (or replace) the single BGS voice from a bounded-memory [`StreamingAudio`] source.
    pub fn play_bgs_stream(
        &mut self,
        stream: StreamingAudio,
        volume: f32,
        fade_frames: u32,
        pitch: f32,
    ) {
        self.drain_retired();
        let voice =
            Voice::from_stream(stream, volume, pitch).with_fade_in(fade_frames, self.out_rate);
        self.bgs = Some(voice);
    }

    pub(crate) fn replace_bgs_stream(
        &mut self,
        stream: StreamingAudio,
        volume: f32,
        fade_frames: u32,
        pitch: f32,
    ) -> Vec<Voice> {
        let mut out = self.take_retired();
        let voice =
            Voice::from_stream(stream, volume, pitch).with_fade_in(fade_frames, self.out_rate);
        if let Some(old) = self.bgs.replace(voice) {
            old.source.cancel_stream_rt();
            out.push(old);
        }
        out
    }

    /// Stop the BGS. `fade_frames` is a length in game frames (60 fps); 0 stops immediately.
    pub fn stop_bgs(&mut self, fade_frames: u32) {
        self.drain_retired();
        if fade_frames == 0 {
            self.bgs = None;
            return;
        }
        if let Some(voice) = self.bgs.as_mut() {
            let total =
                ((fade_frames as f64 * self.out_rate as f64) / GAME_FPS as f64).round() as u32;
            voice.fade = Some(FadeOut {
                frames_left: total.max(1),
                frames_total: total.max(1),
            });
        }
    }

    pub(crate) fn stop_bgs_detached(&mut self, fade_frames: u32) -> Vec<Voice> {
        let mut out = self.take_retired();
        if fade_frames == 0 {
            if let Some(old) = self.bgs.take() {
                old.source.cancel_stream_rt();
                out.push(old);
            }
            return out;
        }
        if let Some(voice) = self.bgs.as_mut() {
            let total =
                ((fade_frames as f64 * self.out_rate as f64) / GAME_FPS as f64).round() as u32;
            voice.fade = Some(FadeOut {
                frames_left: total.max(1),
                frames_total: total.max(1),
            });
        }
        out
    }

    /// Immediately stop every SE voice.
    ///
    /// Retail opcode 140 SE stops decode to `State::FreeAll` with no file name or voice
    /// id, so they clear the whole SE bus; there is no per-file stop in the data to model.
    pub fn stop_all_se(&mut self) {
        self.drain_retired();
        self.ses.clear();
    }

    pub(crate) fn stop_all_se_detached(&mut self) -> Vec<Voice> {
        let mut out = self.take_retired();
        out.append(&mut self.ses);
        out
    }

    pub fn set_bgm_volume(&mut self, volume: f32) {
        self.drain_retired();
        self.bgm_volume = sanitize_master_volume(volume);
    }

    pub(crate) fn set_bgm_volume_detached(&mut self, volume: f32) -> Vec<Voice> {
        self.bgm_volume = sanitize_master_volume(volume);
        self.take_retired()
    }

    /// Update the gain of the currently playing BGM voice without restarting it.
    ///
    /// This is the per-track volume carried by a `SoundCmd`; it is independent of the
    /// master BGM gain set by [`Mixer::set_bgm_volume`]. Repeating a command for the
    /// track that is already playing must use this instead of the master gain, or a
    /// second repeat would attenuate the track twice.
    pub fn set_bgm_voice_volume(&mut self, volume: f32) {
        if let Some(voice) = self.bgm.as_mut().filter(|v| !v.done) {
            voice.volume = sanitize_voice_volume(volume);
        }
    }

    /// Update the playback pitch of the currently playing BGM voice without restarting it.
    pub fn set_bgm_voice_pitch(&mut self, pitch: f32) {
        if let Some(voice) = self.bgm.as_mut().filter(|v| !v.done) {
            voice.pitch = sanitize_pitch(pitch);
        }
    }

    /// Refresh the currently playing BGM voice in place for a same-track replay.
    ///
    /// Updates per-voice volume and pitch, cancels any active fade-out so the track is not
    /// stopped by a stale fade, clears an active fade-in when `fade_in_frames == 0`, and
    /// restarts fade-in over `fade_in_frames` game frames when reviving a fading-out voice.
    pub fn refresh_bgm_voice(&mut self, volume: f32, pitch: f32, fade_in_frames: u32) {
        let out_rate = self.out_rate;
        if let Some(voice) = self.bgm.as_mut().filter(|v| !v.done) {
            voice.refresh(volume, pitch, fade_in_frames, out_rate);
        }
    }

    /// Update the gain of the currently playing BGS voice without restarting it.
    pub fn set_bgs_voice_volume(&mut self, volume: f32) {
        if let Some(voice) = self.bgs.as_mut().filter(|v| !v.done) {
            voice.volume = sanitize_voice_volume(volume);
        }
    }

    /// Update the playback pitch of the currently playing BGS voice without restarting it.
    pub fn set_bgs_voice_pitch(&mut self, pitch: f32) {
        if let Some(voice) = self.bgs.as_mut().filter(|v| !v.done) {
            voice.pitch = sanitize_pitch(pitch);
        }
    }

    /// Refresh the currently playing BGS voice in place for a same-track replay.
    ///
    /// Same envelope semantics as [`Mixer::refresh_bgm_voice`].
    pub fn refresh_bgs_voice(&mut self, volume: f32, pitch: f32, fade_in_frames: u32) {
        let out_rate = self.out_rate;
        if let Some(voice) = self.bgs.as_mut().filter(|v| !v.done) {
            voice.refresh(volume, pitch, fade_in_frames, out_rate);
        }
    }

    pub fn set_se_volume(&mut self, volume: f32) {
        self.drain_retired();
        self.se_volume = sanitize_master_volume(volume);
    }

    pub(crate) fn set_se_volume_detached(&mut self, volume: f32) -> Vec<Voice> {
        self.se_volume = sanitize_master_volume(volume);
        self.take_retired()
    }

    pub fn bgm_volume(&self) -> f32 {
        self.bgm_volume
    }

    pub fn se_volume(&self) -> f32 {
        self.se_volume
    }

    pub fn bgm_playing(&self) -> bool {
        self.bgm.as_ref().is_some_and(|v| !v.done)
    }

    pub fn bgs_playing(&self) -> bool {
        self.bgs.as_ref().is_some_and(|v| !v.done)
    }

    pub fn se_count(&self) -> usize {
        self.ses.iter().filter(|v| !v.done).count()
    }

    /// Ring-buffer byte size of the active BGM voice when backed by a streaming decoder.
    pub fn bgm_stream_memory_bytes(&self) -> Option<usize> {
        self.bgm
            .as_ref()
            .filter(|v| !v.done)?
            .source
            .stream_memory_bytes()
    }

    /// Ring-buffer byte size of the active BGS voice when backed by a streaming decoder.
    pub fn bgs_stream_memory_bytes(&self) -> Option<usize> {
        self.bgs
            .as_ref()
            .filter(|v| !v.done)?
            .source
            .stream_memory_bytes()
    }

    /// Generation token of the active BGM voice when backed by a streaming decoder.
    pub fn bgm_stream_generation(&self) -> Option<u64> {
        self.bgm
            .as_ref()
            .filter(|v| !v.done)?
            .source
            .stream_generation()
    }

    /// Generation token of the active BGS voice when backed by a streaming decoder.
    pub fn bgs_stream_generation(&self) -> Option<u64> {
        self.bgs
            .as_ref()
            .filter(|v| !v.done)?
            .source
            .stream_generation()
    }

    /// Render the next frames of interleaved output into `out` without allocating or blocking.
    ///
    /// `out.len()` is treated as `frames * out_channels`; a trailing partial frame is
    /// zeroed. The buffer is overwritten, not mixed into. Mixed samples are clamped to
    /// [-1.0, 1.0]. Used directly by the real-time cpal callback.
    pub fn render_into(&mut self, out: &mut [f32]) {
        self.render_into_inner(out, false);
    }

    /// Render the next `frames` frames of interleaved output for offline / deterministic use.
    ///
    /// Length is `frames * out_channels`, or empty if the sample count overflows `usize`.
    /// Mixed samples are clamped to [-1.0, 1.0]. Streaming voices wait briefly for their
    /// background decoder to refill the ring buffer so offline renders never race decoding.
    pub fn render(&mut self, frames: usize) -> Vec<f32> {
        let ch = self.out_channels as usize;
        let Some(total) = frames.checked_mul(ch) else {
            return Vec::new();
        };
        let mut out = vec![0.0f32; total];
        self.render_into_inner(&mut out, true);
        out
    }

    fn render_into_inner(&mut self, out: &mut [f32], wait_for_stream: bool) {
        if self.paused {
            out.fill(0.0);
            return;
        }
        let ch = self.out_channels as usize;
        if ch == 0 {
            out.fill(0.0);
            return;
        }
        let frames = out.len() / ch;
        let Some(used) = frames.checked_mul(ch) else {
            out.fill(0.0);
            return;
        };
        let out_rate = self.out_rate;
        let bgm_volume = self.bgm_volume;
        let se_volume = self.se_volume;
        let duck_target = if self.ducked { DUCK_GAIN } else { 1.0 };
        let duck_step = if out_rate == 0 {
            1.0
        } else {
            let ramp_frames = (out_rate as f32 * (DUCK_RAMP_MS / 1000.0)).max(1.0);
            (1.0 - DUCK_GAIN) / ramp_frames
        };

        for frame in out[..used].chunks_exact_mut(ch) {
            if self.duck_gain < duck_target {
                self.duck_gain = (self.duck_gain + duck_step).min(duck_target);
            } else if self.duck_gain > duck_target {
                self.duck_gain = (self.duck_gain - duck_step).max(duck_target);
            }
            let duck_gain = self.duck_gain;

            frame.fill(0.0);
            if let Some(voice) = self.bgm.as_mut() {
                mix_voice(voice, bgm_volume, frame, out_rate, wait_for_stream);
            }
            if let Some(voice) = self.bgs.as_mut() {
                // BGS ambience shares the BGM master volume bus (the game exposes only BGM/SE sliders).
                mix_voice(voice, bgm_volume, frame, out_rate, wait_for_stream);
            }
            for voice in self.ses.iter_mut() {
                mix_voice(voice, se_volume, frame, out_rate, wait_for_stream);
            }
            for sample in frame.iter_mut() {
                let s = *sample * duck_gain;
                *sample = if s.is_finite() {
                    s.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
            }
        }
        for sample in out[used..].iter_mut() {
            *sample = 0.0;
        }

        if self.bgm.as_ref().is_some_and(|voice| voice.done) {
            if self.has_retirement_slot() {
                if let Some(voice) = self.bgm.take() {
                    if let Err(voice) = self.retire_voice(voice) {
                        self.bgm = Some(voice);
                    }
                }
            } else if let Some(voice) = self.bgm.as_mut() {
                Self::defer_parked_voice(voice, &self.has_retired, &self.retired_overflow_count);
            }
        }
        if self.bgs.as_ref().is_some_and(|voice| voice.done) {
            if self.has_retirement_slot() {
                if let Some(voice) = self.bgs.take() {
                    if let Err(voice) = self.retire_voice(voice) {
                        self.bgs = Some(voice);
                    }
                }
            } else if let Some(voice) = self.bgs.as_mut() {
                Self::defer_parked_voice(voice, &self.has_retired, &self.retired_overflow_count);
            }
        }
        let mut idx = 0;
        while idx < self.ses.len() {
            if self.ses[idx].done {
                if self.has_retirement_slot() {
                    let voice = self.ses.remove(idx);
                    if let Err(voice) = self.retire_voice(voice) {
                        self.ses.insert(idx, voice);
                        idx += 1;
                    }
                } else {
                    Self::defer_parked_voice(
                        &mut self.ses[idx],
                        &self.has_retired,
                        &self.retired_overflow_count,
                    );
                    idx += 1;
                }
            } else {
                idx += 1;
            }
        }
    }
}

/// Mix one voice into one interleaved output frame.
fn mix_voice(
    voice: &mut Voice,
    master: f32,
    frame: &mut [f32],
    out_rate: u32,
    wait_for_stream: bool,
) {
    // A voice that ended earlier in this chunk must not hold its clamped last
    // sample for the rest of the buffer: that would emit a DC tail (up to a whole
    // callback) after a one-shot SE has finished.
    if voice.done {
        return;
    }
    // A delayed SE stays silent and does not move its source cursor.
    if voice.delay_left > 0 {
        voice.delay_left -= 1;
        return;
    }
    voice.source.prepare(wait_for_stream);
    let fade_gain = match voice.fade.as_mut() {
        Some(fade) => fade.next_gain(),
        None => 1.0,
    };
    let mut fade_in_gain = 1.0f32;
    if let Some(fade_in) = voice.fade_in.as_mut() {
        fade_in_gain = fade_in.next_gain();
    }
    if voice.fade_in.as_ref().is_some_and(|fade| fade.is_done()) {
        voice.fade_in = None;
    }
    let gain = voice.volume * master * fade_gain * fade_in_gain;
    let out_channels = frame.len();
    for (channel, sample) in frame.iter_mut().enumerate() {
        let contribution = voice.sample(channel, out_channels) * gain;
        if contribution.is_finite() {
            *sample += contribution;
        }
    }
    if !voice.advance(out_rate, wait_for_stream) {
        voice.done = true;
    }
    if voice.fade.as_ref().is_some_and(|fade| fade.is_done()) {
        voice.done = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_loop_position_handles_negative_and_non_finite_cursors() {
        assert_eq!(wrap_loop_position(-1.0, None, None, 4.0), 0.0);
        assert_eq!(wrap_loop_position(-5.0, Some(1), Some(3), 4.0), 0.0);
        assert_eq!(wrap_loop_position(f64::NAN, None, None, 4.0), 0.0);
        assert_eq!(wrap_loop_position(f64::INFINITY, None, None, 4.0), 0.0);
    }

    #[test]
    fn wrap_loop_position_uses_euclidean_remainder() {
        assert_eq!(wrap_loop_position(4.0, None, None, 4.0), 0.0);
        assert_eq!(wrap_loop_position(9.0, None, None, 4.0), 1.0);
        assert_eq!(wrap_loop_position(5.0, Some(1), Some(3), 4.0), 1.0);
        assert_eq!(wrap_loop_position(2.5, Some(1), Some(3), 4.0), 2.5);
    }

    #[test]
    fn render_overflow_returns_empty_without_panicking() {
        let mut mixer = Mixer::new(48_000, 2);
        assert!(mixer.render(usize::MAX).is_empty());
    }

    #[test]
    fn pitch_helpers_clamp_and_handle_non_positive_values() {
        assert_eq!(wolf_pitch_to_ratio(100), 1.0);
        assert_eq!(wolf_pitch_to_ratio(200), 2.0);
        assert_eq!(wolf_pitch_to_ratio(50), 0.5);
        assert_eq!(wolf_pitch_to_ratio(0), 1.0);
        assert_eq!(wolf_pitch_to_ratio(-50), 1.0);
        assert_eq!(wolf_pitch_to_ratio(1000), MAX_PITCH);
        assert_eq!(wolf_pitch_to_ratio(5), MIN_PITCH);
        assert_eq!(sanitize_pitch(f32::NAN), 1.0);
        assert_eq!(sanitize_pitch(f32::INFINITY), 1.0);
    }

    fn constant_audio(value: f32, frames: usize, rate: u32) -> DecodedAudio {
        DecodedAudio {
            sample_rate: rate,
            channels: 1,
            samples: vec![value; frames],
            loop_start: None,
            loop_end: None,
        }
    }

    #[test]
    fn ducking_ramps_smoothly_to_duck_gain_and_back_to_unity() {
        let rate = 48_000;
        let mut mixer = Mixer::new(rate, 2);
        assert!(!mixer.is_ducked());
        assert_eq!(mixer.duck_gain(), 1.0);

        mixer.play_bgm(constant_audio(0.8, 64, rate), true, 1.0);

        // Unducked steady state stays at full amplitude.
        let unducked = mixer.render(32);
        assert!(unducked.iter().all(|&s| (s - 0.8).abs() < 1e-5));

        // Engage ducking and render across the ~30 ms ramp (1440 frames at 48 kHz) plus margin.
        mixer.set_ducked(true);
        assert!(mixer.is_ducked());
        let duck_ramp = mixer.render(2000);
        // First frame must be close to unity (no hard step click), last frame converged to 0.8 * DUCK_GAIN.
        assert!(duck_ramp[0] > 0.79 && duck_ramp[0] < 0.8);
        let expected_ducked = 0.8 * DUCK_GAIN;
        let tail = &duck_ramp[duck_ramp.len() - 64..];
        assert!(tail.iter().all(|&s| (s - expected_ducked).abs() < 1e-5));
        assert!((mixer.duck_gain() - DUCK_GAIN).abs() < 1e-6);

        // Monotonic non-increasing on left channel during ramp down.
        let left_down: Vec<f32> = duck_ramp.iter().step_by(2).copied().collect();
        assert!(left_down.windows(2).all(|w| w[1] <= w[0] + 1e-6));

        // Release ducking and verify smooth convergence back to 1.0.
        mixer.set_ducked(false);
        assert!(!mixer.is_ducked());
        let unduck_ramp = mixer.render(2000);
        assert!(unduck_ramp[0] > expected_ducked && unduck_ramp[0] < expected_ducked + 0.01);
        let restored_tail = &unduck_ramp[unduck_ramp.len() - 64..];
        assert!(restored_tail.iter().all(|&s| (s - 0.8).abs() < 1e-5));
        assert!((mixer.duck_gain() - 1.0).abs() < 1e-6);

        // Monotonic non-decreasing on left channel during ramp up.
        let left_up: Vec<f32> = unduck_ramp.iter().step_by(2).copied().collect();
        assert!(left_up.windows(2).all(|w| w[1] >= w[0] - 1e-6));
    }

    #[test]
    fn ducking_attenuates_bgs_and_se_buses_too() {
        let rate = 48_000;
        let mut mixer = Mixer::new(rate, 1);
        mixer.play_bgs_with_fade(constant_audio(0.4, 64, rate), true, 1.0, 0);
        mixer.play_se(constant_audio(0.4, 4000, rate), 1.0);

        mixer.set_ducked(true);
        let rendered = mixer.render(2000);
        let expected = 0.8 * DUCK_GAIN;
        assert!((rendered[rendered.len() - 1] - expected).abs() < 1e-5);
    }

    #[test]
    fn render_into_defers_voice_drop_to_control_plane_without_reallocating() {
        let mut mixer = Mixer::new(48_000, 1);
        let initial_cap = mixer.retired_voices.capacity();
        assert!(initial_cap >= MAX_RETIRED_VOICES);

        let se_audio = Arc::new(constant_audio(0.5, 4, 48_000));
        let bgm_audio = constant_audio(0.3, 4, 48_000);
        let bgs_audio = constant_audio(0.2, 4, 48_000);

        mixer.play_se_shared(Arc::clone(&se_audio), 1.0, 0, 1.0);
        mixer.play_bgm(bgm_audio, false, 1.0);
        mixer.play_bgs_with_fade(bgs_audio, false, 1.0, 0);
        assert_eq!(Arc::strong_count(&se_audio), 2);

        // Real-time render finishes all three voices without dropping them.
        let mut buf = [0.0f32; 8];
        mixer.render_into(&mut buf);
        assert!(!mixer.bgm_playing());
        assert!(!mixer.bgs_playing());
        assert_eq!(mixer.se_count(), 0);
        assert_eq!(mixer.retired_voice_count(), 3);
        assert_eq!(
            Arc::strong_count(&se_audio),
            2,
            "finished SE Arc must still be held in retired_voices during render_into"
        );
        assert_eq!(mixer.retired_voices.capacity(), initial_cap);

        // Control-plane call drains retired_voices and releases the Arc.
        mixer.set_ducked(false);
        assert_eq!(mixer.retired_voice_count(), 0);
        assert_eq!(Arc::strong_count(&se_audio), 1);
        assert_eq!(mixer.retired_voices.capacity(), initial_cap);
    }

    #[test]
    fn retired_voices_stay_bounded_and_park_overflow_without_rt_drop() {
        let mut mixer = Mixer::new(48_000, 1);
        let cap = mixer.retired_voices.capacity();
        assert!(cap >= 128);

        let shared = Arc::new(constant_audio(0.1, 2, 48_000));
        let total_voices = MAX_RETIRED_VOICES + 10;

        // Finish more voices than capacity without draining in between:
        // first `cap` enter `retired_voices`, remaining 10 park in-place with zero RT drops.
        let mut buf = [0.0f32; 4];
        for _ in 0..total_voices {
            mixer.ses.push(Voice::from_shared_audio(
                Arc::clone(&shared),
                false,
                1.0,
                1.0,
            ));
            mixer.render_into(&mut buf);
        }
        assert_eq!(mixer.se_count(), 0);
        assert_eq!(mixer.retired_voices.len(), cap);
        assert_eq!(mixer.retired_voices.capacity(), cap);
        assert_eq!(mixer.retired_voice_count(), total_voices);
        assert_eq!(mixer.retired_overflow_count(), 10);
        assert_eq!(
            Arc::strong_count(&shared),
            1 + total_voices,
            "zero voices may be dropped on the RT thread even when retired_voices saturates"
        );

        let taken = mixer.take_retired();
        assert_eq!(taken.len(), total_voices);
        assert_eq!(mixer.retired_voice_count(), 0);
        assert_eq!(mixer.retired_voices.capacity(), cap);
        assert!(mixer.ses.is_empty());
        drop(taken);
        assert_eq!(Arc::strong_count(&shared), 1);
    }

    #[test]
    fn retire_voice_returns_err_voice_when_full_without_dropping() {
        let mut mixer = Mixer::new(48_000, 1);
        let filled = mixer.fill_retired_for_test();
        let shared = Arc::new(constant_audio(0.2, 2, 48_000));
        let mut voice = Voice::from_shared_audio(Arc::clone(&shared), false, 1.0, 1.0);
        voice.done = true;

        assert_eq!(Arc::strong_count(&shared), 2);
        let returned = mixer
            .retire_voice(voice)
            .expect_err("full retired queue must return Err(voice)");
        assert!(returned.retirement_deferred);
        assert_eq!(mixer.retired_overflow_count(), 1);
        assert_eq!(mixer.retired_voices.len(), filled);
        assert_eq!(
            Arc::strong_count(&shared),
            2,
            "voice must still be alive inside Err(voice)"
        );

        // Calling again with the already-deferred voice must not double-count overflow.
        let returned = mixer
            .retire_voice(returned)
            .expect_err("queue is still full");
        assert_eq!(mixer.retired_overflow_count(), 1);
        drop(returned);
        assert_eq!(Arc::strong_count(&shared), 1);
        let _ = mixer.drain_retired();
    }

    #[test]
    fn burst_of_over_64_short_se_voices_has_zero_rt_drops_and_single_drain_reclaims_all() {
        let mut mixer = Mixer::new(48_000, 1);
        let initial_cap = mixer.retired_voices.capacity();
        assert!(initial_cap >= 128);

        let shared = Arc::new(constant_audio(0.25, 2, 48_000));
        let mut buf = [0.0f32; 4];

        // 1) Control-thread preemption burst: push 80 short SEs without rendering; the first
        // 48 preemptions return evicted voices directly to the control thread (never filling
        // `retired_voices`).
        let mut preempted = Vec::new();
        for _ in 0..80 {
            preempted.extend(mixer.push_se_shared(Arc::clone(&shared), 1.0, 0, 1.0));
        }
        assert_eq!(preempted.len(), 80 - MAX_SE_VOICES);
        assert_eq!(mixer.se_count(), MAX_SE_VOICES);
        assert_eq!(mixer.retired_overflow_count(), 0);
        drop(preempted);

        // 2) RT completion burst of > 64 (96) short SE voices without draining in between.
        mixer.render_into(&mut buf);
        assert_eq!(mixer.retired_voice_count(), MAX_SE_VOICES);
        for _ in 0..64 {
            mixer.ses.push(Voice::from_shared_audio(
                Arc::clone(&shared),
                false,
                1.0,
                1.0,
            ));
            mixer.render_into(&mut buf);
        }
        assert_eq!(mixer.se_count(), 0);
        assert_eq!(mixer.retired_voice_count(), MAX_SE_VOICES + 64);
        assert_eq!(mixer.retired_overflow_count(), 0);
        assert_eq!(mixer.retired_voices.capacity(), initial_cap);
        assert_eq!(
            Arc::strong_count(&shared),
            1 + MAX_SE_VOICES + 64,
            "all 96 finished SE voices must remain deferred until control-thread drain"
        );

        // Single control-thread drain reclaims every retired voice cleanly.
        let drained = mixer.drain_retired();
        assert_eq!(drained, MAX_SE_VOICES + 64);
        assert_eq!(mixer.retired_voice_count(), 0);
        assert_eq!(mixer.retired_voices.capacity(), initial_cap);
        assert_eq!(Arc::strong_count(&shared), 1);
    }

    #[test]
    fn bgs_follows_bgm_master_volume() {
        let rate = 48_000;
        let mut mixer = Mixer::new(rate, 1);
        mixer.play_bgs_with_fade(constant_audio(0.6, 64, rate), true, 1.0, 0);

        mixer.set_bgm_volume(0.0);
        let muted = mixer.render(8);
        assert!(muted.iter().all(|&s| s == 0.0));

        mixer.set_bgm_volume(0.5);
        let halved = mixer.render(8);
        assert!(halved.iter().all(|&s| (s - 0.3).abs() < 1e-6));

        mixer.set_bgm_volume(1.0);
        let full = mixer.render(8);
        assert!(full.iter().all(|&s| (s - 0.6).abs() < 1e-6));
    }

    #[test]
    fn master_volume_boost_120_percent_applies_to_bgm_bgs_and_se_with_clipping() {
        let rate = 48_000;

        // BGM boosted by 1.2x (0.5 * 1.2 = 0.6).
        let mut bgm = Mixer::new(rate, 1);
        bgm.play_bgm(constant_audio(0.5, 64, rate), true, 1.0);
        bgm.set_bgm_volume(MAX_MASTER_VOLUME);
        assert!((bgm.bgm_volume() - 1.2).abs() < 1e-6);
        assert!(bgm.render(8).iter().all(|&s| (s - 0.6).abs() < 1e-6));

        // BGS boosted by 1.2x via BGM master bus (0.5 * 1.2 = 0.6).
        let mut bgs = Mixer::new(rate, 1);
        bgs.play_bgs_with_fade(constant_audio(0.5, 64, rate), true, 1.0, 0);
        bgs.set_bgm_volume(MAX_MASTER_VOLUME);
        assert!(bgs.render(8).iter().all(|&s| (s - 0.6).abs() < 1e-6));

        // SE boosted by 1.2x (0.5 * 1.2 = 0.6).
        let mut se = Mixer::new(rate, 1);
        se.play_se(constant_audio(0.5, 64, rate), 1.0);
        se.set_se_volume(MAX_MASTER_VOLUME);
        assert!((se.se_volume() - 1.2).abs() < 1e-6);
        assert!(se.render(8).iter().all(|&s| (s - 0.6).abs() < 1e-6));

        // Output clipping protects [-1.0, 1.0] when boosted samples exceed unity.
        let mut clip_pos = Mixer::new(rate, 1);
        clip_pos.play_bgm(constant_audio(0.9, 64, rate), true, 1.0);
        clip_pos.set_bgm_volume(MAX_MASTER_VOLUME);
        assert!(clip_pos.render(8).iter().all(|&s| (s - 1.0).abs() < 1e-6));

        let mut clip_neg = Mixer::new(rate, 1);
        clip_neg.play_se(constant_audio(-0.9, 64, rate), 1.0);
        clip_neg.set_se_volume(MAX_MASTER_VOLUME);
        assert!(clip_neg.render(8).iter().all(|&s| (s + 1.0).abs() < 1e-6));
    }

    #[test]
    fn master_volume_clamps_out_of_range_and_non_finite_values() {
        let rate = 48_000;
        let mut mixer = Mixer::new(rate, 1);
        mixer.play_bgm(constant_audio(0.5, 64, rate), true, 1.0);
        mixer.play_se(constant_audio(0.5, 64, rate), 1.0);

        for (input, expected) in [
            (2.0, MAX_MASTER_VOLUME),
            (f32::INFINITY, MAX_MASTER_VOLUME),
            (-0.5, 0.0),
            (f32::NEG_INFINITY, 0.0),
            (f32::NAN, 0.0),
        ] {
            mixer.set_bgm_volume(input);
            assert_eq!(mixer.bgm_volume(), expected);
            mixer.set_se_volume(input);
            assert_eq!(mixer.se_volume(), expected);

            let _ = mixer.set_bgm_volume_detached(input);
            assert_eq!(mixer.bgm_volume(), expected);
            let _ = mixer.set_se_volume_detached(input);
            assert_eq!(mixer.se_volume(), expected);

            let out = mixer.render(4);
            assert!(
                out.iter().all(|s| s.is_finite()),
                "non-finite master volume {input:?} must never poison output"
            );
        }
    }

    #[test]
    fn refresh_bgm_and_bgs_cancel_active_fade_out() {
        let rate = 48_000;
        let ten_game_frames = game_frames_to_output(10, rate) as usize;
        let fade_in_30 = game_frames_to_output(30, rate) as usize;
        let long_run = game_frames_to_output(120, rate) as usize;

        // 1) BGM: fade_in_frames == 0 cancels active fade-out and jumps to target volume.
        let mut bgm = Mixer::new(rate, 1);
        bgm.play_bgm(constant_audio(0.8, 64, rate), true, 1.0);
        bgm.stop_bgm(60);
        let mid = bgm.render(ten_game_frames);
        assert!(mid[mid.len() - 1] < 0.7);
        bgm.refresh_bgm_voice(0.75, 1.0, 0);
        let after = bgm.render(long_run);
        assert!(bgm.bgm_playing());
        assert!((after[0] - 0.6).abs() < 1e-5);
        assert!((after[after.len() - 1] - 0.6).abs() < 1e-5);

        // 2) BGS: fade_in_frames > 0 cancels active fade-out and ramps back in cleanly.
        let mut bgs = Mixer::new(rate, 1);
        bgs.play_bgs_with_fade(constant_audio(0.8, 64, rate), true, 1.0, 0);
        bgs.stop_bgs(60);
        let _ = bgs.render(ten_game_frames);
        bgs.refresh_bgs_voice(0.75, 1.0, 30);
        let ramp = bgs.render(fade_in_30);
        assert!(ramp[0] > 0.0 && ramp[0] < 0.01);
        assert!(ramp.windows(2).all(|w| w[1] >= w[0] - 1e-6));
        assert!((ramp[ramp.len() - 1] - 0.6).abs() < 1e-5);
        let steady = bgs.render(long_run);
        assert!(bgs.bgs_playing());
        assert!((steady[steady.len() - 1] - 0.6).abs() < 1e-5);
    }

    #[test]
    fn mixer_sanitizes_nan_and_infinity_samples_to_finite_unit_range() {
        let rate = 48_000;
        let poisoned = DecodedAudio {
            sample_rate: rate,
            channels: 1,
            samples: vec![
                f32::NAN,
                f32::INFINITY,
                f32::NEG_INFINITY,
                2.5,
                -2.5,
                0.5,
                0.5,
                f32::NAN,
            ],
            loop_start: None,
            loop_end: None,
        };

        let mut mixer = Mixer::new(rate, 2);
        mixer.play_bgm(poisoned.clone(), false, 1.0);
        mixer.play_se(
            DecodedAudio {
                sample_rate: rate,
                channels: 1,
                samples: vec![0.25, f32::NAN, 0.25, 0.0, 0.0, 0.0, 0.0, f32::INFINITY],
                loop_start: None,
                loop_end: None,
            },
            1.0,
        );

        let rendered = mixer.render(8);
        assert_eq!(rendered.len(), 16);
        for (idx, &sample) in rendered.iter().enumerate() {
            assert!(
                sample.is_finite() && (-1.0..=1.0).contains(&sample),
                "sample {idx} out of finite [-1.0, 1.0]: {sample:?}"
            );
        }
        // Frame 0: BGM is NaN and SE interpolates 0.25 toward frame 1 NaN -> both non-finite -> 0.0.
        assert_eq!(rendered[0], 0.0);
        assert_eq!(rendered[1], 0.0);
        // Frame 1: +inf and NaN are both skipped -> 0.0.
        assert_eq!(rendered[2], 0.0);
        // Frame 2: BGM -inf is skipped per voice, preserving SE 0.25.
        assert!((rendered[4] - 0.25).abs() < 1e-6);
        // Frame 3: 2.5 -> clamped to 1.0.
        assert_eq!(rendered[6], 1.0);
        // Frame 4: -2.5 -> clamped to -1.0.
        assert_eq!(rendered[8], -1.0);
        // Frame 5: finite 0.5 -> preserved.
        assert!((rendered[10] - 0.5).abs() < 1e-6);
        // Frame 6: 0.5 with next=NaN -> interpolation produces NaN -> sanitized to 0.0.
        assert_eq!(rendered[12], 0.0);
        // Frame 7: NaN + +inf -> sanitized to 0.0.
        assert_eq!(rendered[14], 0.0);

        // Also verify the real-time `render_into` path with ducking active.
        let mut rt_mixer = Mixer::new(rate, 1);
        rt_mixer.set_ducked(true);
        rt_mixer.play_bgm(poisoned, false, 1.0);
        let mut rt_out = [9.0f32; 8];
        rt_mixer.render_into(&mut rt_out);
        for (idx, &sample) in rt_out.iter().enumerate() {
            assert!(
                sample.is_finite() && (-1.0..=1.0).contains(&sample),
                "rt sample {idx} out of finite [-1.0, 1.0]: {sample:?}"
            );
        }
        assert_eq!(rt_out[0], 0.0);
        assert_eq!(rt_out[1], 0.0);
        assert_eq!(rt_out[2], 0.0);
    }

    #[test]
    fn nan_voice_does_not_silence_healthy_voice() {
        let rate = 48_000;
        let mut mixer = Mixer::new(rate, 2);
        mixer.play_bgm(
            DecodedAudio {
                sample_rate: rate,
                channels: 1,
                samples: vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN],
                loop_start: None,
                loop_end: None,
            },
            false,
            1.0,
        );
        mixer.play_se(constant_audio(0.25, 4, rate), 1.0);

        let rendered = mixer.render(4);
        assert_eq!(rendered.len(), 8);
        for (idx, &sample) in rendered.iter().enumerate() {
            assert!(
                (sample - 0.25).abs() < 1e-6,
                "sample {idx} should preserve healthy voice 0.25, got {sample:?}"
            );
        }
    }

    #[test]
    fn set_output_format_scales_fade_and_delay_frames_proportionally() {
        for (old_rate, new_rate) in [(48_000u32, 44_100u32), (44_100, 48_000)] {
            let mut mixer = Mixer::new(old_rate, 2);
            let audio = constant_audio(0.5, 1_000_000, old_rate);
            mixer.play_bgm(audio.clone(), true, 1.0);
            mixer.stop_bgm(30);
            mixer.play_bgs_with_fade(audio.clone(), true, 1.0, 45);
            mixer.stop_bgs(25);
            let _ = mixer.render(321);
            mixer.play_se_delayed(audio.clone(), 1.0, 20);
            mixer.play_se_delayed(audio, 1.0, 0);

            let bgm_fade = mixer.bgm.as_ref().unwrap().fade.as_ref().unwrap();
            let (fo_left, fo_total) = (bgm_fade.frames_left, bgm_fade.frames_total);
            let bgs_voice = mixer.bgs.as_ref().unwrap();
            let bgs_fade = bgs_voice.fade.as_ref().unwrap();
            let (bfo_left, bfo_total) = (bgs_fade.frames_left, bgs_fade.frames_total);
            let bgs_fi = bgs_voice.fade_in.as_ref().unwrap();
            let (fi_left, fi_total) = (bgs_fi.frames_left, bgs_fi.frames_total);
            let se_delay = mixer.ses[0].delay_left;
            assert!(fo_left > 0 && bfo_left > 0 && fi_left > 0 && se_delay > 0);
            assert_eq!(mixer.ses[1].delay_left, 0);

            mixer.set_output_format(new_rate, 1);
            assert_eq!(mixer.out_rate(), new_rate);
            assert_eq!(mixer.out_channels(), 1);

            let ratio = f64::from(new_rate) / f64::from(old_rate);
            let check_scaled = |before: u32, after: u32| {
                let expected = ((f64::from(before) * ratio).round() as u32).max(1);
                assert_eq!(after, expected, "before={before} ratio={ratio}");
                assert!((f64::from(after) - f64::from(before) * ratio).abs() <= 1.0);
                if new_rate < old_rate {
                    assert!(after < before, "expected scale down: {before} -> {after}");
                } else {
                    assert!(after > before, "expected scale up: {before} -> {after}");
                }
                let before_secs = f64::from(before) / f64::from(old_rate);
                let after_secs = f64::from(after) / f64::from(new_rate);
                let tol = 0.5 / f64::from(old_rate) + 0.5 / f64::from(new_rate) + 1e-9;
                assert!(
                    (after_secs - before_secs).abs() <= tol,
                    "duration changed: {before_secs} s -> {after_secs} s"
                );
            };

            let bgm_fade = mixer.bgm.as_ref().unwrap().fade.as_ref().unwrap();
            check_scaled(fo_left, bgm_fade.frames_left);
            check_scaled(fo_total, bgm_fade.frames_total);
            assert!(bgm_fade.frames_total >= bgm_fade.frames_left);

            let bgs_voice = mixer.bgs.as_ref().unwrap();
            let bgs_fade = bgs_voice.fade.as_ref().unwrap();
            check_scaled(bfo_left, bgs_fade.frames_left);
            check_scaled(bfo_total, bgs_fade.frames_total);
            assert!(bgs_fade.frames_total >= bgs_fade.frames_left);

            let bgs_fi = bgs_voice.fade_in.as_ref().unwrap();
            check_scaled(fi_left, bgs_fi.frames_left);
            check_scaled(fi_total, bgs_fi.frames_total);
            assert!(bgs_fi.frames_total >= bgs_fi.frames_left);

            check_scaled(se_delay, mixer.ses[0].delay_left);
            assert_eq!(mixer.ses[1].delay_left, 0);
        }
    }

    #[test]
    fn set_output_format_preserves_fade_and_delay_wall_clock_completion() {
        for (old_rate, new_rate) in [(48_000u32, 44_100u32), (44_100, 48_000)] {
            let ratio = f64::from(new_rate) / f64::from(old_rate);

            let mut mixer = Mixer::new(old_rate, 1);
            mixer.play_bgm(constant_audio(0.5, 1_000_000, old_rate), true, 1.0);
            mixer.stop_bgm(60);
            let _ = mixer.render(12_345);
            let before_left = mixer
                .bgm
                .as_ref()
                .unwrap()
                .fade
                .as_ref()
                .unwrap()
                .frames_left;
            let before_secs = f64::from(before_left) / f64::from(old_rate);
            mixer.set_output_format(new_rate, 1);
            let after_left = mixer
                .bgm
                .as_ref()
                .unwrap()
                .fade
                .as_ref()
                .unwrap()
                .frames_left;
            assert!(after_left > 0);
            let expected_left = (f64::from(before_left) * ratio).round() as u32;
            assert!((i64::from(after_left) - i64::from(expected_left)).abs() <= 1);
            let after_secs = f64::from(after_left) / f64::from(new_rate);
            assert!(
                (after_secs - before_secs).abs() <= 1.0 / f64::from(new_rate),
                "remaining fade seconds changed: {before_secs} -> {after_secs}"
            );

            let _ = mixer.render((after_left - 1) as usize);
            assert!(
                mixer.bgm_playing(),
                "fade-out must still be active one scaled frame early"
            );
            let _ = mixer.render(1);
            assert!(
                !mixer.bgm_playing(),
                "fade-out must finish exactly after scaled remaining frames"
            );

            let mut mixer_in = Mixer::new(old_rate, 1);
            mixer_in.play_bgs_with_fade(constant_audio(1.0, 1_000_000, old_rate), true, 1.0, 60);
            let _ = mixer_in.render(7_777);
            let fi_before = mixer_in.bgs.as_ref().unwrap().fade_in.as_ref().unwrap();
            let (fi_left_before, fi_total_before) = (fi_before.frames_left, fi_before.frames_total);
            mixer_in.set_output_format(new_rate, 1);
            let fi_after = mixer_in.bgs.as_ref().unwrap().fade_in.as_ref().unwrap();
            let (fi_left_after, fi_total_after) = (fi_after.frames_left, fi_after.frames_total);
            assert_eq!(
                fi_total_after,
                (f64::from(fi_total_before) * ratio).round() as u32
            );
            assert!(fi_left_after > 0 && fi_left_after <= fi_total_after);
            assert!(
                (f64::from(fi_left_after) / f64::from(new_rate)
                    - f64::from(fi_left_before) / f64::from(old_rate))
                .abs()
                    <= 1.0 / f64::from(new_rate)
            );
            let tail = mixer_in.render(fi_left_after as usize);
            assert!(mixer_in.bgs_playing());
            assert!(
                mixer_in.bgs.as_ref().unwrap().fade_in.is_none(),
                "fade-in must clear after scaled remaining frames"
            );
            assert!((tail[tail.len() - 1] - 1.0).abs() < 1e-5);

            let mut mixer_se = Mixer::new(old_rate, 1);
            mixer_se.play_se_delayed(constant_audio(0.4, 1_000_000, old_rate), 1.0, 30);
            mixer_se.set_output_format(new_rate, 1);
            let delay_after = mixer_se.ses[0].delay_left;
            assert!(delay_after > 0);
            let _ = mixer_se.render((delay_after - 1) as usize);
            assert_eq!(mixer_se.ses[0].delay_left, 1);
            let last_delay_frame = mixer_se.render(1);
            assert_eq!(last_delay_frame[0], 0.0);
            assert_eq!(mixer_se.ses[0].delay_left, 0);
            let after_delay = mixer_se.render(4);
            assert!(after_delay.iter().all(|&s| (s - 0.4).abs() < 1e-5));
        }
    }

    #[test]
    fn set_output_format_min_frame_guards_and_noop_cases() {
        let mut tiny = Mixer::new(48_000, 1);
        tiny.play_bgm(constant_audio(0.5, 1_000, 48_000), true, 1.0);
        {
            let voice = tiny.bgm.as_mut().unwrap();
            voice.fade = Some(FadeOut {
                frames_left: 1,
                frames_total: 1,
            });
            voice.delay_left = 1;
        }
        tiny.set_output_format(8_000, 1);
        let voice = tiny.bgm.as_ref().unwrap();
        let fade = voice.fade.as_ref().unwrap();
        assert_eq!(fade.frames_left, 1);
        assert!(fade.frames_total >= 1 && fade.frames_total >= fade.frames_left);
        assert_eq!(voice.delay_left, 1);

        let mut same_rate = Mixer::new(48_000, 2);
        same_rate.play_bgm(constant_audio(0.5, 1_000_000, 48_000), true, 1.0);
        same_rate.stop_bgm(30);
        same_rate.play_se_delayed(constant_audio(0.2, 1_000_000, 48_000), 1.0, 10);
        let before_fade = {
            let f = same_rate.bgm.as_ref().unwrap().fade.as_ref().unwrap();
            (f.frames_left, f.frames_total)
        };
        let before_delay = same_rate.ses[0].delay_left;
        same_rate.set_output_format(48_000, 1);
        let after_fade = {
            let f = same_rate.bgm.as_ref().unwrap().fade.as_ref().unwrap();
            (f.frames_left, f.frames_total)
        };
        assert_eq!(before_fade, after_fade);
        assert_eq!(before_delay, same_rate.ses[0].delay_left);

        let mut zero_old_rate = Mixer::new(0, 1);
        zero_old_rate.play_bgm(constant_audio(0.5, 1_000, 48_000), true, 1.0);
        {
            let voice = zero_old_rate.bgm.as_mut().unwrap();
            voice.fade = Some(FadeOut {
                frames_left: 10,
                frames_total: 20,
            });
            voice.delay_left = 7;
        }
        zero_old_rate.set_output_format(48_000, 2);
        let voice = zero_old_rate.bgm.as_ref().unwrap();
        let fade = voice.fade.as_ref().unwrap();
        assert_eq!((fade.frames_left, fade.frames_total), (10, 20));
        assert_eq!(voice.delay_left, 7);
    }

    #[test]
    fn set_output_format_does_not_rescale_source_cursor() {
        let mut mixer = Mixer::new(48_000, 1);
        mixer.play_bgm(constant_audio(0.25, 480_000, 48_000), true, 1.0);
        let _ = mixer.render(4_800);
        let read_pos = |m: &Mixer| match &m.bgm.as_ref().unwrap().source {
            VoiceSource::Buffered { pos, .. } => *pos,
            VoiceSource::Streaming(_) => panic!("expected buffered BGM source"),
        };
        assert!((read_pos(&mixer) - 4_800.0).abs() < 1e-6);

        mixer.set_output_format(24_000, 2);
        assert!((read_pos(&mixer) - 4_800.0).abs() < 1e-6);
        let _ = mixer.render(2_400);
        assert!((read_pos(&mixer) - 9_600.0).abs() < 1e-6);
    }
}
