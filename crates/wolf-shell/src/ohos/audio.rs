//! `OHAudio` implementation of [`wolf_audio::AudioOutputBackend`] and [`AudioOutputStream`].
//!
//! Real-time callback invariants:
//! - `on_write_data` performs ZERO heap allocations, ZERO blocking locks (`try_lock`),
//!   ZERO logging/I/O, and wraps its body in `catch_unwind` so panics never cross FFI.
//! - `on_interrupt` and `on_error` only perform lock-free atomic operations.
//! - `OhosAudioStream::drop` strictly calls `OH_AudioRenderer_Stop` then
//!   `OH_AudioRenderer_Release` before dropping the heap-allocated `CallbackContext`,
//!   guaranteeing callbacks can never observe a freed context pointer.

use core::ffi::c_void;
use core::ptr;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use wolf_audio::{AudioOutputBackend, AudioOutputStream, Mixer};

use super::ffi;
use super::log;

const PREFERRED_SAMPLE_RATE: i32 = 48_000;
const PREFERRED_CHANNELS: i32 = 2;
const RT_SCRATCH_SAMPLES: usize = 512;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InterruptState {
    Active = 0,
    Paused = 1,
    Stopped = 2,
    Ducked = 3,
}

impl InterruptState {
    fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Paused,
            2 => Self::Stopped,
            3 => Self::Ducked,
            _ => Self::Active,
        }
    }
}

fn next_interrupt_state(
    current: InterruptState,
    hint: ffi::OH_AudioInterrupt_Hint,
) -> InterruptState {
    match hint {
        ffi::AUDIOSTREAM_INTERRUPT_HINT_RESUME => InterruptState::Active,
        ffi::AUDIOSTREAM_INTERRUPT_HINT_PAUSE => InterruptState::Paused,
        ffi::AUDIOSTREAM_INTERRUPT_HINT_STOP => InterruptState::Stopped,
        ffi::AUDIOSTREAM_INTERRUPT_HINT_DUCK => InterruptState::Ducked,
        ffi::AUDIOSTREAM_INTERRUPT_HINT_UNDUCK => {
            if current == InterruptState::Ducked {
                InterruptState::Active
            } else {
                current
            }
        }
        _ => current,
    }
}

#[inline]
fn sanitize_f32_sample(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

struct CallbackContext {
    mixer: Arc<Mutex<Mixer>>,
    error_flag: Arc<AtomicBool>,
    error_count: Arc<AtomicU64>,
    interrupt_state: AtomicU8,
    interrupt_muted: AtomicBool,
    sample_format: i32,
    channels: usize,
}

#[allow(unsafe_code)]
unsafe extern "C" fn on_write_data(
    _renderer: *mut ffi::OH_AudioRenderer,
    user_data: *mut c_void,
    audio_data: *mut c_void,
    audio_data_size: i32,
) -> ffi::OH_AudioData_Callback_Result {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if user_data.is_null() || audio_data.is_null() || audio_data_size <= 0 {
            return ffi::AUDIO_DATA_CALLBACK_RESULT_INVALID;
        }
        let byte_len = audio_data_size as usize;
        // SAFETY: `user_data` points to `CallbackContext` owned by `OhosAudioStream`,
        // which calls `OH_AudioRenderer_Stop` + `OH_AudioRenderer_Release` before freeing it.
        let ctx = unsafe { &*(user_data as *const CallbackContext) };
        // SAFETY: OHAudio guarantees `audio_data` is writable for `byte_len` bytes during this callback.
        let out_bytes =
            unsafe { core::slice::from_raw_parts_mut(audio_data.cast::<u8>(), byte_len) };

        let Ok(mut mixer) = ctx.mixer.try_lock() else {
            out_bytes.fill(0);
            return ffi::AUDIO_DATA_CALLBACK_RESULT_VALID;
        };

        let ch = ctx.channels.max(1);
        let mut scratch = [0.0_f32; RT_SCRATCH_SAMPLES];

        match ctx.sample_format {
            ffi::AUDIOSTREAM_SAMPLE_F32LE => {
                let sample_bytes = core::mem::size_of::<f32>();
                let total_samples = byte_len / sample_bytes;
                let frame_aligned_samples = (total_samples / ch) * ch;
                let mut written_bytes = 0usize;
                let mut remaining = frame_aligned_samples;
                while remaining > 0 {
                    let chunk = remaining.min((RT_SCRATCH_SAMPLES / ch).max(1) * ch);
                    let buf = &mut scratch[..chunk];
                    mixer.render_into(buf);
                    let chunk_bytes = chunk * sample_bytes;
                    // Copy sample-by-sample via `to_le_bytes` so unaligned `audio_data` is always UB-free.
                    for (i, &s) in buf.iter().enumerate() {
                        let clamped = sanitize_f32_sample(s);
                        let off = written_bytes + i * sample_bytes;
                        out_bytes[off..off + sample_bytes].copy_from_slice(&clamped.to_le_bytes());
                    }
                    written_bytes += chunk_bytes;
                    remaining -= chunk;
                }
                if written_bytes < byte_len {
                    out_bytes[written_bytes..].fill(0);
                }
                ffi::AUDIO_DATA_CALLBACK_RESULT_VALID
            }
            ffi::AUDIOSTREAM_SAMPLE_S16LE => {
                let sample_bytes = core::mem::size_of::<i16>();
                let total_samples = byte_len / sample_bytes;
                let frame_aligned_samples = (total_samples / ch) * ch;
                let mut written_bytes = 0usize;
                let mut remaining = frame_aligned_samples;
                while remaining > 0 {
                    let chunk = remaining.min((RT_SCRATCH_SAMPLES / ch).max(1) * ch);
                    let buf = &mut scratch[..chunk];
                    mixer.render_into(buf);
                    let chunk_bytes = chunk * sample_bytes;
                    for (i, &s) in buf.iter().enumerate() {
                        let pcm = (sanitize_f32_sample(s) * i16::MAX as f32) as i16;
                        let off = written_bytes + i * sample_bytes;
                        out_bytes[off..off + sample_bytes].copy_from_slice(&pcm.to_le_bytes());
                    }
                    written_bytes += chunk_bytes;
                    remaining -= chunk;
                }
                if written_bytes < byte_len {
                    out_bytes[written_bytes..].fill(0);
                }
                ffi::AUDIO_DATA_CALLBACK_RESULT_VALID
            }
            _ => {
                out_bytes.fill(0);
                ctx.error_count.fetch_add(1, Ordering::Release);
                ctx.error_flag.store(true, Ordering::Release);
                ffi::AUDIO_DATA_CALLBACK_RESULT_VALID
            }
        }
    }));
    result.unwrap_or(ffi::AUDIO_DATA_CALLBACK_RESULT_INVALID)
}

#[allow(unsafe_code)]
unsafe extern "C" fn on_interrupt(
    _renderer: *mut ffi::OH_AudioRenderer,
    user_data: *mut c_void,
    _force_type: ffi::OH_AudioInterrupt_ForceType,
    hint: ffi::OH_AudioInterrupt_Hint,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if user_data.is_null() {
            return;
        }
        // SAFETY: Context lifetime strictly outlives `OH_AudioRenderer_Release`.
        let ctx = unsafe { &*(user_data as *const CallbackContext) };
        match hint {
            ffi::AUDIOSTREAM_INTERRUPT_HINT_MUTE => {
                ctx.interrupt_muted.store(true, Ordering::Release);
            }
            ffi::AUDIOSTREAM_INTERRUPT_HINT_UNMUTE => {
                ctx.interrupt_muted.store(false, Ordering::Release);
            }
            _ => {
                let mut current = ctx.interrupt_state.load(Ordering::Acquire);
                loop {
                    let next = next_interrupt_state(InterruptState::from_u8(current), hint) as u8;
                    if next == current {
                        break;
                    }
                    match ctx.interrupt_state.compare_exchange_weak(
                        current,
                        next,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => break,
                        Err(actual) => current = actual,
                    }
                }
            }
        }
    }));
}

#[allow(unsafe_code)]
unsafe extern "C" fn on_error(
    _renderer: *mut ffi::OH_AudioRenderer,
    user_data: *mut c_void,
    _error: ffi::OH_AudioStream_Result,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if user_data.is_null() {
            return;
        }
        // SAFETY: Context lifetime strictly outlives `OH_AudioRenderer_Release`.
        let ctx = unsafe { &*(user_data as *const CallbackContext) };
        ctx.error_count.fetch_add(1, Ordering::Release);
        ctx.error_flag.store(true, Ordering::Release);
    }));
}

pub struct OhosAudioStream {
    renderer: *mut ffi::OH_AudioRenderer,
    ctx: *mut CallbackContext,
}

// SAFETY: `OH_AudioRenderer*` control calls (`Start`, `Pause`, `Stop`, `Release`) are
// serialized through `&self`/`Drop` on the owning `Engine`; callbacks only share immutable
// access to `CallbackContext`'s `Sync` fields.
#[allow(unsafe_code)]
unsafe impl Send for OhosAudioStream {}

impl AudioOutputStream for OhosAudioStream {
    #[allow(unsafe_code)]
    fn pause(&self) -> Result<(), String> {
        // SAFETY: `self.renderer` is live for the entire lifetime of `self`.
        let rc = unsafe { ffi::OH_AudioRenderer_Pause(self.renderer) };
        if rc == ffi::AUDIOSTREAM_SUCCESS {
            Ok(())
        } else {
            Err(format!("OH_AudioRenderer_Pause failed: {rc}"))
        }
    }

    #[allow(unsafe_code)]
    fn play(&self) -> Result<(), String> {
        // SAFETY: `self.renderer` is live for the entire lifetime of `self`.
        let rc = unsafe { ffi::OH_AudioRenderer_Start(self.renderer) };
        if rc == ffi::AUDIOSTREAM_SUCCESS {
            Ok(())
        } else {
            Err(format!("OH_AudioRenderer_Start failed: {rc}"))
        }
    }
}

impl Drop for OhosAudioStream {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if !self.renderer.is_null() {
            // SAFETY: Strict teardown order: stop playback, then release renderer so all
            // in-flight callbacks finish before `self.ctx` is freed below.
            unsafe {
                let _ = ffi::OH_AudioRenderer_Stop(self.renderer);
                let _ = ffi::OH_AudioRenderer_Release(self.renderer);
            }
            self.renderer = ptr::null_mut();
        }
        if !self.ctx.is_null() {
            // SAFETY: Pairs 1:1 with `Box::into_raw` after `OH_AudioRenderer_Release` returned.
            unsafe {
                drop(Box::from_raw(self.ctx));
            }
            self.ctx = ptr::null_mut();
        }
    }
}

#[derive(Default)]
pub struct OhosAudioBackend;

impl OhosAudioBackend {
    pub fn new() -> Self {
        Self
    }

    #[allow(unsafe_code)]
    fn try_open_format(
        format: ffi::OH_AudioStream_SampleFormat,
        mixer: &Arc<Mutex<Mixer>>,
        error_flag: Arc<AtomicBool>,
        error_count: Arc<AtomicU64>,
        paused: bool,
    ) -> Result<(Box<dyn AudioOutputStream>, u32, u16), String> {
        let mut builder: *mut ffi::OH_AudioStreamBuilder = ptr::null_mut();
        // SAFETY: Valid out-pointer for builder creation.
        let rc = unsafe {
            ffi::OH_AudioStreamBuilder_Create(&mut builder, ffi::AUDIOSTREAM_TYPE_RENDERER)
        };
        if rc != ffi::AUDIOSTREAM_SUCCESS || builder.is_null() {
            return Err(format!("OH_AudioStreamBuilder_Create failed: {rc}"));
        }

        let ctx_box = Box::new(CallbackContext {
            mixer: Arc::clone(mixer),
            error_flag,
            error_count,
            interrupt_state: AtomicU8::new(InterruptState::Active as u8),
            interrupt_muted: AtomicBool::new(false),
            sample_format: format,
            channels: PREFERRED_CHANNELS as usize,
        });
        let ctx_ptr = Box::into_raw(ctx_box);

        // SAFETY: `builder` is valid and non-null until destroyed below.
        let setup_rc = unsafe {
            let mut r = ffi::OH_AudioStreamBuilder_SetSamplingRate(builder, PREFERRED_SAMPLE_RATE);
            if r == ffi::AUDIOSTREAM_SUCCESS {
                r = ffi::OH_AudioStreamBuilder_SetChannelCount(builder, PREFERRED_CHANNELS);
            }
            if r == ffi::AUDIOSTREAM_SUCCESS {
                r = ffi::OH_AudioStreamBuilder_SetSampleFormat(builder, format);
            }
            if r == ffi::AUDIOSTREAM_SUCCESS {
                r = ffi::OH_AudioStreamBuilder_SetEncodingType(
                    builder,
                    ffi::AUDIOSTREAM_ENCODING_TYPE_RAW,
                );
            }
            if r == ffi::AUDIOSTREAM_SUCCESS {
                r = ffi::OH_AudioStreamBuilder_SetLatencyMode(
                    builder,
                    ffi::AUDIOSTREAM_LATENCY_MODE_NORMAL,
                );
            }
            if r == ffi::AUDIOSTREAM_SUCCESS {
                r = ffi::OH_AudioStreamBuilder_SetRendererInfo(
                    builder,
                    ffi::AUDIOSTREAM_USAGE_GAME,
                );
            }
            if r == ffi::AUDIOSTREAM_SUCCESS {
                r = ffi::OH_AudioStreamBuilder_SetRendererWriteDataCallback(
                    builder,
                    Some(on_write_data),
                    ctx_ptr.cast(),
                );
            }
            if r == ffi::AUDIOSTREAM_SUCCESS {
                r = ffi::OH_AudioStreamBuilder_SetRendererInterruptCallback(
                    builder,
                    Some(on_interrupt),
                    ctx_ptr.cast(),
                );
            }
            if r == ffi::AUDIOSTREAM_SUCCESS {
                r = ffi::OH_AudioStreamBuilder_SetRendererErrorCallback(
                    builder,
                    Some(on_error),
                    ctx_ptr.cast(),
                );
            }
            r
        };

        if setup_rc != ffi::AUDIOSTREAM_SUCCESS {
            // SAFETY: No renderer was generated, so callbacks cannot run; safe to free both.
            unsafe {
                let _ = ffi::OH_AudioStreamBuilder_Destroy(builder);
                drop(Box::from_raw(ctx_ptr));
            }
            return Err(format!(
                "OHAudio builder setup (fmt={format}) failed: {setup_rc}"
            ));
        }

        let mut renderer: *mut ffi::OH_AudioRenderer = ptr::null_mut();
        // SAFETY: `builder` is fully configured and `&mut renderer` is valid.
        let gen_rc = unsafe { ffi::OH_AudioStreamBuilder_GenerateRenderer(builder, &mut renderer) };
        // SAFETY: Builder is no longer needed once `GenerateRenderer` returns.
        unsafe {
            let _ = ffi::OH_AudioStreamBuilder_Destroy(builder);
        }
        if gen_rc != ffi::AUDIOSTREAM_SUCCESS || renderer.is_null() {
            // SAFETY: Renderer creation failed, so callbacks will never fire.
            unsafe {
                drop(Box::from_raw(ctx_ptr));
            }
            return Err(format!(
                "OH_AudioStreamBuilder_GenerateRenderer (fmt={format}) failed: {gen_rc}"
            ));
        }

        let mut actual_rate: i32 = PREFERRED_SAMPLE_RATE;
        let mut actual_ch: i32 = PREFERRED_CHANNELS;
        let mut actual_fmt: ffi::OH_AudioStream_SampleFormat = format;
        // SAFETY: `renderer` is live and non-null.
        unsafe {
            let _ = ffi::OH_AudioRenderer_GetSamplingRate(renderer, &mut actual_rate);
            let _ = ffi::OH_AudioRenderer_GetChannelCount(renderer, &mut actual_ch);
            let _ = ffi::OH_AudioRenderer_GetSampleFormat(renderer, &mut actual_fmt);
        }
        let rate_u32 = actual_rate.max(8_000) as u32;
        let ch_u16 = actual_ch.clamp(1, 8) as u16;
        // SAFETY: Stream has not been started yet, so no callback thread can race on `ctx_ptr`.
        unsafe {
            (*ctx_ptr).channels = ch_u16 as usize;
            (*ctx_ptr).sample_format = actual_fmt;
        }
        mixer
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .set_output_format(rate_u32, ch_u16);

        let stream = OhosAudioStream {
            renderer,
            ctx: ctx_ptr,
        };
        if !paused {
            stream.play()?;
        }
        log::info(&format!(
            "OHAudio stream ready: rate={rate_u32} ch={ch_u16} fmt={actual_fmt}"
        ));
        Ok((Box::new(stream), rate_u32, ch_u16))
    }
}

impl AudioOutputBackend for OhosAudioBackend {
    fn open(
        &self,
        mixer: &Arc<Mutex<Mixer>>,
        error_flag: Arc<AtomicBool>,
        error_count: Arc<AtomicU64>,
        paused: bool,
    ) -> Result<(Box<dyn AudioOutputStream>, u32, u16), String> {
        match Self::try_open_format(
            ffi::AUDIOSTREAM_SAMPLE_F32LE,
            mixer,
            Arc::clone(&error_flag),
            Arc::clone(&error_count),
            paused,
        ) {
            Ok(ok) => Ok(ok),
            Err(f32_err) => {
                log::warn(&format!("F32LE unavailable ({f32_err}); retrying S16LE"));
                Self::try_open_format(
                    ffi::AUDIOSTREAM_SAMPLE_S16LE,
                    mixer,
                    error_flag,
                    error_count,
                    paused,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_f32_sample_clamps_and_rejects_non_finite() {
        assert_eq!(sanitize_f32_sample(0.25), 0.25);
        assert_eq!(sanitize_f32_sample(-0.75), -0.75);
        assert_eq!(sanitize_f32_sample(1.5), 1.0);
        assert_eq!(sanitize_f32_sample(-2.0), -1.0);
        assert_eq!(sanitize_f32_sample(f32::NAN), 0.0);
        assert_eq!(sanitize_f32_sample(f32::INFINITY), 0.0);
        assert_eq!(sanitize_f32_sample(f32::NEG_INFINITY), 0.0);
    }

    #[test]
    fn interrupt_state_transitions_without_errors() {
        let mut s = InterruptState::Active;
        s = next_interrupt_state(s, ffi::AUDIOSTREAM_INTERRUPT_HINT_DUCK);
        assert_eq!(s, InterruptState::Ducked);
        s = next_interrupt_state(s, ffi::AUDIOSTREAM_INTERRUPT_HINT_UNDUCK);
        assert_eq!(s, InterruptState::Active);
        s = next_interrupt_state(s, ffi::AUDIOSTREAM_INTERRUPT_HINT_PAUSE);
        assert_eq!(s, InterruptState::Paused);
        // UNDUCK must not resume a paused stream.
        s = next_interrupt_state(s, ffi::AUDIOSTREAM_INTERRUPT_HINT_UNDUCK);
        assert_eq!(s, InterruptState::Paused);
        s = next_interrupt_state(s, ffi::AUDIOSTREAM_INTERRUPT_HINT_RESUME);
        assert_eq!(s, InterruptState::Active);
        s = next_interrupt_state(s, ffi::AUDIOSTREAM_INTERRUPT_HINT_STOP);
        assert_eq!(s, InterruptState::Stopped);
        s = next_interrupt_state(s, ffi::AUDIOSTREAM_INTERRUPT_HINT_NONE);
        assert_eq!(s, InterruptState::Stopped);
        s = next_interrupt_state(s, ffi::AUDIOSTREAM_INTERRUPT_HINT_RESUME);
        assert_eq!(s, InterruptState::Active);
    }
}
