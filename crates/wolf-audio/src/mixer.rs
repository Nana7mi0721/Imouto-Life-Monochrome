//! Software mixer: 1 looping BGM voice + up to [`MAX_SE_VOICES`] concurrent SE voices.
//!
//! The mixer is completely independent of any audio device. `render(frames)` produces the next
//! chunk of interleaved f32 output, so it can be unit-tested offline and also drives the cpal
//! callback. Sample-rate conversion is done per voice with linear interpolation, so sources whose
//! sample rate differs from the output device mix correctly.
//!
//! Contract (pinned by `tests/mixer_contract.rs`):
//! * per-voice volume and the master BGM/SE volumes multiply, and both are clamped to 0..=1;
//! * BGM is a single replaceable voice; a non-looping voice ends and is dropped;
//! * a BGM started with a fade-in ramps monotonically from near-silence up to full gain and
//!   then stays there; an SE started with a delay stays silent (and does not advance its
//!   source cursor) until the delay elapses;
//! * a fading BGM ramps monotonically to silence and is then dropped;
//! * once a voice reports `done` inside a render chunk it contributes silence for the rest of
//!   that chunk (a finished one-shot SE must not hold its last sample as a DC tail);
//! * the BGM master volume multiplies only the BGM bus; the BGS ambience bus has its own
//!   per-voice gain and is never muted by the BGM master;
//! * output samples are clamped to [-1.0, 1.0]; mono sources fan out to all output channels.

use std::sync::Arc;

use crate::decode::DecodedAudio;

/// The rate at which WOLF RPG Editor advances game frames. Used to translate `SoundCmd.frames`
/// (a fade length in game frames) into output samples.
pub const GAME_FPS: f32 = 60.0;

/// Maximum number of concurrent SE voices.
///
/// When the bus is full, the oldest voice is dropped to make room for the new
/// one: a script that fires dozens of one-frame UI sounds must not grow the mix
/// without bound, and dropping a tail is less audible than rejecting a new cue.
pub const MAX_SE_VOICES: usize = 32;

/// Translate a length in game frames (60 fps) to output frames at `out_rate` Hz.
///
/// Returns at least 1 so a non-zero fade/delay is always observable.
fn game_frames_to_output(game_frames: u32, out_rate: u32) -> u32 {
    let total = ((game_frames as f64 * out_rate as f64) / GAME_FPS as f64).round() as u32;
    total.max(1)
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

/// Linear fade-in envelope for a BGM voice. One step per output frame so it reaches full
/// gain exactly after `frames_total` output frames (a SoundCmd fade length in game frames,
/// converted by the mixer when the voice is created).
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

struct Voice {
    audio: Arc<DecodedAudio>,
    /// Playback position in source frames (fractional for resampling).
    pos: f64,
    looping: bool,
    volume: f32,
    fade: Option<FadeOut>,
    /// BGM fade-in envelope (None = play at full gain immediately).
    fade_in: Option<FadeIn>,
    /// SE start delay in output frames: the voice emits silence and does not advance while
    /// this is non-zero (0 = start immediately).
    delay_left: u32,
    done: bool,
}

impl Voice {
    fn new(audio: DecodedAudio, looping: bool, volume: f32) -> Self {
        Voice {
            audio: Arc::new(audio),
            pos: 0.0,
            looping,
            volume: volume.clamp(0.0, 1.0),
            fade: None,
            fade_in: None,
            delay_left: 0,
            done: false,
        }
    }

    /// Read the interpolated sample at the current position for output channel `out_ch`.
    fn sample(&self, out_ch: usize) -> f32 {
        let audio = &*self.audio;
        let total = audio.frames();
        if total == 0 {
            return 0.0;
        }
        let pos = self.pos.max(0.0);
        let i0 = (pos.floor() as usize).min(total - 1);
        let frac = (pos - i0 as f64) as f32;
        let i1 = (i0 + 1).min(total - 1);
        let s0 = audio.sample(i0, out_ch);
        let s1 = audio.sample(i1, out_ch);
        s0 + (s1 - s0) * frac
    }

    /// Advance the playback cursor. Returns `false` when a non-looping voice has finished.
    fn advance(&mut self, out_rate: u32) -> bool {
        let step = if out_rate == 0 {
            1.0
        } else {
            self.audio.sample_rate as f64 / out_rate as f64
        };
        self.pos += step;
        let total = self.audio.frames() as f64;
        if total <= 0.0 {
            return false;
        }

        if self.looping {
            self.pos =
                wrap_loop_position(self.pos, self.audio.loop_start, self.audio.loop_end, total);
            true
        } else {
            self.pos < total
        }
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
    bgm_volume: f32,
    se_volume: f32,
}

impl Mixer {
    /// Create a mixer targeting `out_rate` Hz and `out_channels` channels.
    pub fn new(out_rate: u32, out_channels: u16) -> Self {
        Mixer {
            out_rate,
            out_channels: out_channels.max(1),
            bgm: None,
            bgs: None,
            ses: Vec::new(),
            bgm_volume: 1.0,
            se_volume: 1.0,
        }
    }

    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }

    pub fn out_channels(&self) -> u16 {
        self.out_channels
    }

    /// Start (or replace) the single BGM voice at full gain immediately.
    pub fn play_bgm(&mut self, audio: DecodedAudio, looping: bool, volume: f32) {
        self.play_bgm_with_fade(audio, looping, volume, 0);
    }

    /// Start (or replace) the single BGM voice with an optional linear fade-in.
    ///
    /// `fade_frames` is a length in game frames (60 fps), matching `SoundCmd.frames`; 0 plays
    /// at full gain immediately (the historical behaviour).
    pub fn play_bgm_with_fade(
        &mut self,
        audio: DecodedAudio,
        looping: bool,
        volume: f32,
        fade_frames: u32,
    ) {
        let mut voice = Voice::new(audio, looping, volume);
        if fade_frames > 0 {
            let total = game_frames_to_output(fade_frames, self.out_rate);
            voice.fade_in = Some(FadeIn {
                frames_left: total,
                frames_total: total,
            });
        }
        self.bgm = Some(voice);
    }

    /// Start a new SE voice; multiple SE voices play concurrently.
    pub fn play_se(&mut self, audio: DecodedAudio, volume: f32) {
        self.play_se_delayed(audio, volume, 0);
    }

    /// Start a new SE voice that stays silent for `delay_frames` game frames before it begins.
    ///
    /// `delay_frames` is the `SoundCmd.frames` start delay in game frames (60 fps); 0 starts
    /// immediately (the historical behaviour). The source cursor is not advanced while the
    /// voice is still delayed, so no audio is skipped. At [`MAX_SE_VOICES`] concurrent
    /// voices the oldest one is dropped to make room for this one.
    pub fn play_se_delayed(&mut self, audio: DecodedAudio, volume: f32, delay_frames: u32) {
        let mut voice = Voice::new(audio, false, volume);
        if delay_frames > 0 {
            voice.delay_left = game_frames_to_output(delay_frames, self.out_rate);
        }
        if self.ses.len() >= MAX_SE_VOICES {
            self.ses.remove(0);
        }
        self.ses.push(voice);
    }

    /// Stop the BGM. `fade_frames` is a length in game frames (60 fps); 0 stops immediately.
    pub fn stop_bgm(&mut self, fade_frames: u32) {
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
        let mut voice = Voice::new(audio, looping, volume);
        if fade_frames > 0 {
            let total = game_frames_to_output(fade_frames, self.out_rate);
            voice.fade_in = Some(FadeIn {
                frames_left: total,
                frames_total: total,
            });
        }
        self.bgs = Some(voice);
    }

    /// Stop the BGS. `fade_frames` is a length in game frames (60 fps); 0 stops immediately.
    pub fn stop_bgs(&mut self, fade_frames: u32) {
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

    /// Immediately stop every SE voice.
    ///
    /// Retail opcode 140 SE stops decode to `State::FreeAll` with no file name or voice
    /// id, so they clear the whole SE bus; there is no per-file stop in the data to model.
    pub fn stop_all_se(&mut self) {
        self.ses.clear();
    }

    pub fn set_bgm_volume(&mut self, volume: f32) {
        self.bgm_volume = volume.clamp(0.0, 1.0);
    }

    /// Update the gain of the currently playing BGM voice without restarting it.
    ///
    /// This is the per-track volume carried by a `SoundCmd`; it is independent of the
    /// master BGM gain set by [`Mixer::set_bgm_volume`]. Repeating a command for the
    /// track that is already playing must use this instead of the master gain, or a
    /// second repeat would attenuate the track twice.
    pub fn set_bgm_voice_volume(&mut self, volume: f32) {
        if let Some(voice) = self.bgm.as_mut() {
            voice.volume = volume.clamp(0.0, 1.0);
        }
    }

    /// Update the gain of the currently playing BGS voice without restarting it.
    pub fn set_bgs_voice_volume(&mut self, volume: f32) {
        if let Some(voice) = self.bgs.as_mut() {
            voice.volume = volume.clamp(0.0, 1.0);
        }
    }

    pub fn set_se_volume(&mut self, volume: f32) {
        self.se_volume = volume.clamp(0.0, 1.0);
    }

    pub fn bgm_volume(&self) -> f32 {
        self.bgm_volume
    }

    pub fn se_volume(&self) -> f32 {
        self.se_volume
    }

    pub fn bgm_playing(&self) -> bool {
        self.bgm.is_some()
    }

    pub fn bgs_playing(&self) -> bool {
        self.bgs.is_some()
    }

    pub fn se_count(&self) -> usize {
        self.ses.len()
    }

    /// Render the next frames of interleaved output into `out` without allocating.
    ///
    /// `out.len()` is treated as `frames * out_channels`; a trailing partial frame is
    /// zeroed. The buffer is overwritten, not mixed into. Mixed samples are clamped to
    /// [-1.0, 1.0].
    pub fn render_into(&mut self, out: &mut [f32]) {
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

        for frame in out[..used].chunks_exact_mut(ch) {
            frame.fill(0.0);
            if let Some(voice) = self.bgm.as_mut() {
                mix_voice(voice, bgm_volume, frame, out_rate);
            }
            if let Some(voice) = self.bgs.as_mut() {
                // BGS is its own ambience bus: the BGM master gain must not mute it.
                mix_voice(voice, 1.0, frame, out_rate);
            }
            for voice in self.ses.iter_mut() {
                mix_voice(voice, se_volume, frame, out_rate);
            }
            for sample in frame.iter_mut() {
                *sample = sample.clamp(-1.0, 1.0);
            }
        }
        for sample in out[used..].iter_mut() {
            *sample = 0.0;
        }

        if self.bgm.as_ref().is_some_and(|voice| voice.done) {
            self.bgm = None;
        }
        if self.bgs.as_ref().is_some_and(|voice| voice.done) {
            self.bgs = None;
        }
        self.ses.retain(|voice| !voice.done);
    }

    /// Render the next `frames` frames of interleaved output. Length is
    /// `frames * out_channels`, or empty if the sample count overflows `usize`.
    /// Mixed samples are clamped to [-1.0, 1.0].
    pub fn render(&mut self, frames: usize) -> Vec<f32> {
        let ch = self.out_channels as usize;
        let Some(total) = frames.checked_mul(ch) else {
            return Vec::new();
        };
        let mut out = vec![0.0f32; total];
        self.render_into(&mut out);
        out
    }
}

/// Mix one voice into one interleaved output frame.
fn mix_voice(voice: &mut Voice, master: f32, frame: &mut [f32], out_rate: u32) {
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
    for (channel, sample) in frame.iter_mut().enumerate() {
        *sample += voice.sample(channel) * gain;
    }
    if !voice.advance(out_rate) {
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
}
