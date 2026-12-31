//! Output engine: owns an [`AudioOutputStream`] (cpal when `backend-cpal` is enabled, or a
//! silent null backend), a [`Mixer`], a bounded SE LRU cache, and optional byte-source loader
//! fallback (`media.pak`).
//!
//! `Engine::new()` never fails. If no audio device is available it logs a line and falls back to
//! a null backend whose [`Engine::render_offline`] still produces mixed samples, so a headless CI
//! run and a desktop run share the same code path.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[cfg(feature = "backend-cpal")]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
#[cfg(feature = "backend-cpal")]
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};

use wolf_vm::{SoundAction, SoundChannel, SoundCmd};

use crate::decode::{
    decode_bytes_with_hint, decode_file, DecodedAudio, MAX_CHANNELS, MAX_SAMPLE_RATE,
    MIN_SAMPLE_RATE,
};
use crate::mixer::{wolf_pitch_to_ratio, Mixer};
use crate::stream::StreamingAudio;
use crate::AudioError;

/// Byte-source loader callback for reading audio assets from packed archives (e.g. `media.pak`).
///
/// Called only when a safe relative path is not found in mod overlays or loose files under
/// `asset_root` (`overlays > loose files > loader`).
pub type AudioLoader = Arc<dyn Fn(&str) -> Result<Vec<u8>, AudioError> + Send + Sync>;

/// Handle to a live platform audio output stream. Dropping the handle stops the stream.
pub trait AudioOutputStream: Send {
    /// Pause stream playback without discarding mixer state.
    fn pause(&self) -> Result<(), String>;
    /// Start or resume stream playback.
    fn play(&self) -> Result<(), String>;
}

/// Platform audio output backend factory used by [`Engine`] to open and recover live streams.
pub trait AudioOutputBackend: Send + Sync {
    /// Open a live output stream fed from `mixer`.
    ///
    /// Implementations should call `set_output_format(sample_rate, channels)` on `mixer` and
    /// respect `paused` before starting playback. On success, returns `(stream, sample_rate, channels)`.
    fn open(
        &self,
        mixer: &Arc<Mutex<Mixer>>,
        error_flag: Arc<AtomicBool>,
        error_count: Arc<AtomicU64>,
        paused: bool,
    ) -> Result<(Box<dyn AudioOutputStream>, u32, u16), String>;
}

/// Maximum number of decoded SE entries retained in the engine's LRU cache.
pub const SE_CACHE_MAX_ENTRIES: usize = 64;

/// Maximum resident PCM byte budget for the engine's SE LRU cache (24 MiB).
pub const SE_CACHE_MAX_BYTES: usize = 24 * 1024 * 1024;

enum Backend {
    Live,
    Null,
}

/// Maximum distinct missing-audio warnings tracked per engine instance.
const MAX_WARNED_PATHS: usize = 512;

/// Maximum consecutive stream recovery attempts before degrading to silent null output
/// until the next lifecycle [`Engine::resume`].
const RECOVERY_MAX_ATTEMPTS: u32 = 8;

/// Initial backoff after a failed (or immediately flapping) stream recovery attempt.
const RECOVERY_BASE_BACKOFF: Duration = Duration::from_millis(500);

/// Upper bound on exponential recovery backoff (`500 ms -> 1 s -> 2 s -> 4 s`).
const RECOVERY_MAX_BACKOFF: Duration = Duration::from_millis(4_000);

/// Minimum healthy playback duration after a successful rebuild before resetting the
/// consecutive recovery attempt budget.
const RECOVERY_STABLE_WINDOW: Duration = Duration::from_secs(2);

enum ResolvedSource {
    File(PathBuf),
    Bytes { data: Vec<u8>, ext: Option<String> },
}

struct SeCacheEntry {
    audio: Arc<DecodedAudio>,
    bytes: usize,
    last_used: u64,
}

/// Bounded LRU cache for short decoded SE buffers (`SE_CACHE_MAX_ENTRIES` / `SE_CACHE_MAX_BYTES`).
struct SeLruCache {
    entries: HashMap<String, SeCacheEntry>,
    total_bytes: usize,
    tick: u64,
}

impl SeLruCache {
    fn new() -> Self {
        SeLruCache {
            entries: HashMap::new(),
            total_bytes: 0,
            tick: 0,
        }
    }

    fn stats(&self) -> (usize, usize) {
        (self.entries.len(), self.total_bytes)
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }

    fn get(&mut self, key: &str) -> Option<Arc<DecodedAudio>> {
        let entry = self.entries.get_mut(key)?;
        self.tick = self.tick.wrapping_add(1);
        entry.last_used = self.tick;
        Some(Arc::clone(&entry.audio))
    }

    fn insert(&mut self, key: String, audio: Arc<DecodedAudio>) {
        let bytes = decoded_audio_bytes(&audio);
        if bytes > SE_CACHE_MAX_BYTES {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }
        while self.entries.len() >= SE_CACHE_MAX_ENTRIES
            || self.total_bytes.saturating_add(bytes) > SE_CACHE_MAX_BYTES
        {
            if !self.evict_lru() {
                break;
            }
        }
        if self.entries.len() >= SE_CACHE_MAX_ENTRIES
            || self.total_bytes.saturating_add(bytes) > SE_CACHE_MAX_BYTES
        {
            return;
        }
        self.tick = self.tick.wrapping_add(1);
        self.total_bytes += bytes;
        self.entries.insert(
            key,
            SeCacheEntry {
                audio,
                bytes,
                last_used: self.tick,
            },
        );
    }

    fn evict_lru(&mut self) -> bool {
        let victim = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(k, _)| k.clone());
        let Some(victim_key) = victim else {
            return false;
        };
        if let Some(removed) = self.entries.remove(&victim_key) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            true
        } else {
            false
        }
    }
}

fn decoded_audio_bytes(audio: &DecodedAudio) -> usize {
    audio
        .samples
        .len()
        .saturating_mul(std::mem::size_of::<f32>())
}

/// The audio engine.
pub struct Engine {
    // Declared before `mixer` so the output stream stops and drops its callback's
    // `Arc<Mutex<Mixer>>` clone before the engine releases the mixer and active streams.
    stream: Option<Box<dyn AudioOutputStream>>,
    mixer: Arc<Mutex<Mixer>>,
    sample_rate: u32,
    channels: u16,
    backend: Backend,
    output_backend: Option<Arc<dyn AudioOutputBackend>>,
    asset_root: PathBuf,
    /// Optional mod roots, highest priority last (a later overlay wins a name clash).
    overlays: Vec<PathBuf>,
    loader: Option<AudioLoader>,
    se_cache: SeLruCache,
    warned: HashSet<String>,
    warned_suppressed: bool,
    /// Normalized path of the track currently on the BGM bus (for same-track no-restart).
    bgm_file: Option<String>,
    /// Normalized path of the track currently on the BGS bus.
    bgs_file: Option<String>,
    /// Monotonic generation counter assigned to each opened streaming voice.
    next_generation: u64,
    paused: bool,
    stream_error: Arc<AtomicBool>,
    stream_error_count: Arc<AtomicU64>,
    logged_stream_errors: u64,
    rebuild_requested: bool,
    has_retired: Arc<AtomicBool>,
    retired_overflow_count: Arc<AtomicU64>,
    recovery_attempts: u32,
    next_recovery_at: Option<Instant>,
    last_recovery_ok: Option<Instant>,
    recovery_exhausted: bool,
}

impl Engine {
    /// Create an engine for the current working directory, using the default output device when
    /// available and a silent null backend otherwise.
    pub fn new() -> Self {
        let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::with_asset_root(root)
    }

    /// Create an engine rooted at `root` (the directory that contains `BGM/` and `SE/`).
    pub fn with_asset_root(root: impl Into<PathBuf>) -> Self {
        Self::with_overlays(root, Vec::new())
    }

    /// Create an engine rooted at `root` with zero or more mod overlay roots.
    ///
    /// Overlays mirror the data tree (`overlay/BGM/theme.ogg`, `overlay/SE/click.ogg`);
    /// a later overlay has priority over an earlier one, and all overlays have priority
    /// over the base root. The first existing file wins.
    pub fn with_overlays(root: impl Into<PathBuf>, overlays: Vec<PathBuf>) -> Self {
        Self::with_optional_loader(root.into(), overlays, None)
    }

    /// Create an engine rooted at `root` with mod overlays and a byte-source fallback loader
    /// (e.g. `media.pak` via `Game::read_media_bytes`).
    ///
    /// Lookup priority is `overlays > loose files under asset_root > loader`.
    pub fn with_loader(
        root: impl Into<PathBuf>,
        overlays: Vec<PathBuf>,
        loader: AudioLoader,
    ) -> Self {
        Self::with_optional_loader(root.into(), overlays, Some(loader))
    }

    /// Create an engine rooted at `root` with mod overlays, an optional byte-source fallback
    /// loader, and a host-supplied [`AudioOutputBackend`] (e.g. a platform OHAudio bridge).
    ///
    /// Lookup priority is `overlays > loose files under asset_root > loader`. If opening the
    /// backend fails, the engine logs the error and falls back to the silent null backend while
    /// retaining `backend` so [`Engine::poll_recovery`] can retry on route change or resume.
    pub fn with_backend(
        root: impl Into<PathBuf>,
        overlays: Vec<PathBuf>,
        loader: Option<AudioLoader>,
        backend: Arc<dyn AudioOutputBackend>,
    ) -> Self {
        Self::with_optional_backend(root.into(), overlays, loader, Some(backend))
    }

    fn with_optional_loader(
        root: PathBuf,
        overlays: Vec<PathBuf>,
        loader: Option<AudioLoader>,
    ) -> Self {
        Self::with_optional_backend(root, overlays, loader, default_output_backend())
    }

    fn with_optional_backend(
        root: PathBuf,
        overlays: Vec<PathBuf>,
        loader: Option<AudioLoader>,
        backend: Option<Arc<dyn AudioOutputBackend>>,
    ) -> Self {
        let Some(backend) = backend else {
            return Self::null_with_root_and(48_000, 2, root, overlays, loader, None);
        };
        match Self::try_backend(
            root.clone(),
            overlays.clone(),
            loader.clone(),
            Arc::clone(&backend),
        ) {
            Ok(engine) => engine,
            Err(err) => {
                eprintln!(
                    "[wolf-audio] audio output unavailable ({err}); using silent null backend"
                );
                Self::null_with_root_and(48_000, 2, root, overlays, loader, Some(backend))
            }
        }
    }

    /// Create an engine that never touches the audio device (useful for tests / headless).
    pub fn null() -> Self {
        Self::null_with(48_000, 2)
    }

    pub fn null_with(sample_rate: u32, channels: u16) -> Self {
        Self::null_with_root_and(
            sample_rate,
            channels,
            PathBuf::from("."),
            Vec::new(),
            None,
            None,
        )
    }

    /// A silent engine rooted at `root` with mod overlays; deterministic for tests.
    pub fn null_with_overlays(root: impl Into<PathBuf>, overlays: Vec<PathBuf>) -> Self {
        Self::null_with_root_and(48_000, 2, root.into(), overlays, None, None)
    }

    /// A silent engine backed by a byte-source loader; deterministic for tests and headless runs.
    pub fn null_with_loader(sample_rate: u32, channels: u16, loader: AudioLoader) -> Self {
        Self::null_with_root_and(
            sample_rate,
            channels,
            PathBuf::from("."),
            Vec::new(),
            Some(loader),
            None,
        )
    }

    fn null_with_root_and(
        sample_rate: u32,
        channels: u16,
        root: PathBuf,
        overlays: Vec<PathBuf>,
        loader: Option<AudioLoader>,
        output_backend: Option<Arc<dyn AudioOutputBackend>>,
    ) -> Self {
        let has_retired = Arc::new(AtomicBool::new(false));
        let retired_overflow_count = Arc::new(AtomicU64::new(0));
        Engine {
            stream: None,
            mixer: Arc::new(Mutex::new(Mixer::new_with_retired_state(
                sample_rate,
                channels,
                Arc::clone(&has_retired),
                Arc::clone(&retired_overflow_count),
            ))),
            sample_rate,
            channels,
            backend: Backend::Null,
            output_backend,
            asset_root: root,
            overlays,
            loader,
            se_cache: SeLruCache::new(),
            warned: HashSet::new(),
            warned_suppressed: false,
            bgm_file: None,
            bgs_file: None,
            next_generation: 0,
            paused: false,
            stream_error: Arc::new(AtomicBool::new(false)),
            stream_error_count: Arc::new(AtomicU64::new(0)),
            logged_stream_errors: 0,
            rebuild_requested: false,
            has_retired,
            retired_overflow_count,
            recovery_attempts: 0,
            next_recovery_at: None,
            last_recovery_ok: None,
            recovery_exhausted: false,
        }
    }

    fn try_backend(
        root: PathBuf,
        overlays: Vec<PathBuf>,
        loader: Option<AudioLoader>,
        output_backend: Arc<dyn AudioOutputBackend>,
    ) -> Result<Self, String> {
        let stream_error = Arc::new(AtomicBool::new(false));
        let stream_error_count = Arc::new(AtomicU64::new(0));
        let has_retired = Arc::new(AtomicBool::new(false));
        let retired_overflow_count = Arc::new(AtomicU64::new(0));
        let mixer = Arc::new(Mutex::new(Mixer::new_with_retired_state(
            48_000,
            2,
            Arc::clone(&has_retired),
            Arc::clone(&retired_overflow_count),
        )));
        let (stream, sample_rate, channels) = output_backend.open(
            &mixer,
            Arc::clone(&stream_error),
            Arc::clone(&stream_error_count),
            false,
        )?;
        validate_output_config(sample_rate, channels)?;

        Ok(Engine {
            stream: Some(stream),
            mixer,
            sample_rate,
            channels,
            backend: Backend::Live,
            output_backend: Some(output_backend),
            asset_root: root,
            overlays,
            loader,
            se_cache: SeLruCache::new(),
            warned: HashSet::new(),
            warned_suppressed: false,
            bgm_file: None,
            bgs_file: None,
            next_generation: 0,
            paused: false,
            stream_error,
            stream_error_count,
            logged_stream_errors: 0,
            rebuild_requested: false,
            has_retired,
            retired_overflow_count,
            recovery_attempts: 0,
            next_recovery_at: None,
            last_recovery_ok: None,
            recovery_exhausted: false,
        })
    }

    // --- configuration -------------------------------------------------------

    /// Change the directory used to resolve relative audio paths (`BGM/foo.ogg`).
    pub fn set_asset_root(&mut self, root: impl Into<PathBuf>) {
        self.asset_root = root.into();
        self.se_cache.clear();
    }

    pub fn asset_root(&self) -> &Path {
        &self.asset_root
    }

    /// Install or replace the byte-source fallback loader (`overlays > loose files > loader`).
    pub fn set_loader(&mut self, loader: AudioLoader) {
        self.loader = Some(loader);
        self.se_cache.clear();
    }

    /// Remove any configured byte-source fallback loader.
    pub fn clear_loader(&mut self) {
        self.loader = None;
        self.se_cache.clear();
    }

    /// The mod overlay roots, lowest priority first.
    pub fn overlays(&self) -> &[PathBuf] {
        &self.overlays
    }

    /// Output sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Output channel count.
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// True when running on the silent null backend.
    pub fn is_silent(&self) -> bool {
        matches!(self.backend, Backend::Null)
    }

    // --- lifecycle & recovery -----------------------------------------------

    /// Pause audio output and freeze all mixer cursors/envelopes.
    pub fn pause(&mut self) {
        self.paused = true;
        let retired = self.lock().set_paused_detached(true);
        drop(retired);
        if matches!(self.backend, Backend::Live) {
            if let Some(stream) = &self.stream {
                if let Err(err) = stream.pause() {
                    eprintln!("[wolf-audio] pause stream error: {err}");
                    self.stream_error.store(true, Ordering::Release);
                }
            }
        }
    }

    /// Resume audio output and unfreeze mixer playback from the exact paused position.
    ///
    /// If previous stream recovery attempts were exhausted, resuming resets the retry budget
    /// and re-arms recovery so newly reconnected devices can be picked up on the next poll.
    pub fn resume(&mut self) {
        self.paused = false;
        let retired = self.lock().set_paused_detached(false);
        drop(retired);
        if self.recovery_exhausted {
            self.recovery_exhausted = false;
            self.recovery_attempts = 0;
            self.next_recovery_at = None;
            self.last_recovery_ok = None;
            self.rebuild_requested = true;
        } else if self.rebuild_requested || self.stream_error.load(Ordering::Acquire) {
            self.recovery_attempts = 0;
            self.next_recovery_at = None;
            self.last_recovery_ok = None;
        }
        if matches!(self.backend, Backend::Live)
            && !self.rebuild_requested
            && !self.stream_error.load(Ordering::Acquire)
        {
            if let Some(stream) = &self.stream {
                if let Err(err) = stream.play() {
                    eprintln!("[wolf-audio] resume stream error: {err}");
                    self.stream_error.store(true, Ordering::Release);
                }
            } else {
                self.rebuild_requested = true;
            }
        }
    }

    /// Resume audio output and optionally request an immediate stream rebuild on the next
    /// [`Engine::poll_recovery`] call (useful when the audio route may have changed while suspended).
    pub fn resume_with_rebuild(&mut self, rebuild_stream: bool) {
        if rebuild_stream {
            self.request_stream_rebuild();
        }
        self.resume();
    }

    /// Explicitly request rebuilding the output stream on the next [`Engine::poll_recovery`]
    /// call (e.g. after an OS audio route change). Resets any recovery backoff or exhaustion state.
    pub fn request_stream_rebuild(&mut self) {
        self.recovery_exhausted = false;
        self.recovery_attempts = 0;
        self.next_recovery_at = None;
        self.last_recovery_ok = None;
        self.rebuild_requested = true;
    }

    /// Notify the engine that the system audio route changed (headphones, Bluetooth, USB).
    ///
    /// Schedules an immediate output stream rebuild on the next [`Engine::poll_recovery`] tick.
    pub fn on_route_changed(&mut self) {
        self.request_stream_rebuild();
    }

    /// True when the engine is currently paused.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Enable or disable master audio focus ducking (smoothly attenuates output toward
    /// [`crate::mixer::DUCK_GAIN`]). Works on both live and silent null engines.
    pub fn set_ducked(&self, ducked: bool) {
        let retired = self.lock().set_ducked_detached(ducked);
        drop(retired);
    }

    /// True when master audio focus ducking is currently active.
    pub fn is_ducked(&self) -> bool {
        self.lock().is_ducked()
    }

    /// Drop any voices retired by the real-time audio callback thread outside `Mutex<Mixer>`.
    ///
    /// Uses a single atomic load fast path so idle frames never contend on the mixer lock.
    pub fn drain_retired_voices(&self) {
        if !self.has_retired.load(Ordering::Acquire) {
            return;
        }
        let retired = self.lock().take_retired();
        drop(retired);
    }

    /// Number of times real-time voice retirement encountered a full `retired_voices` buffer.
    pub fn retired_overflow_count(&self) -> u64 {
        self.retired_overflow_count.load(Ordering::Acquire)
    }

    /// True when the underlying output stream reported an error or an explicit rebuild is pending.
    pub fn needs_recovery(&self) -> bool {
        self.rebuild_requested || self.stream_error.load(Ordering::Acquire)
    }

    /// Attempt to rebuild the output stream after a stream error or route change, using
    /// exponential backoff (`500 ms -> 1 s -> 2 s -> 4 s`, up to 8 attempts) so transient device
    /// switches (e.g. plugging/unplugging headphones) recover automatically without permanently
    /// muting or spinning at 60 Hz.
    ///
    /// Returns `true` if a live output stream was successfully rebuilt on this call.
    pub fn poll_recovery(&mut self) -> bool {
        let Some(backend) = self.output_backend.as_ref().map(Arc::clone) else {
            return false;
        };
        let error_count = Arc::clone(&self.stream_error_count);
        self.poll_recovery_with(Instant::now(), |mixer, err_flag, paused| {
            backend
                .open(mixer, err_flag, error_count, paused)
                .map(|(stream, rate, ch)| (Some(stream), rate, ch))
        })
    }

    fn poll_recovery_with<F>(&mut self, now: Instant, open_fn: F) -> bool
    where
        F: FnOnce(
            &Arc<Mutex<Mixer>>,
            Arc<AtomicBool>,
            bool,
        ) -> Result<(Option<Box<dyn AudioOutputStream>>, u32, u16), String>,
    {
        let callback_error = self.stream_error.load(Ordering::Acquire);
        let explicit_rebuild = self.rebuild_requested;
        if !callback_error && !explicit_rebuild {
            return false;
        }
        // Deferred control-thread logging for errors recorded in the lock-free/I/O-free
        // RT error callback.
        let observed_errors = self.stream_error_count.load(Ordering::Acquire);
        if observed_errors > self.logged_stream_errors {
            let delta = observed_errors - self.logged_stream_errors;
            self.logged_stream_errors = observed_errors;
            eprintln!(
                "[wolf-audio] output stream error callback fired {delta} time(s) (total {observed_errors}); recovering"
            );
        }
        // If a previously recovered stream ran cleanly beyond the stability window,
        // treat this error as a fresh incident with a full retry budget.
        if let Some(last_ok) = self.last_recovery_ok {
            if now.saturating_duration_since(last_ok) >= RECOVERY_STABLE_WINDOW {
                self.recovery_attempts = 0;
                self.next_recovery_at = None;
                self.last_recovery_ok = None;
            }
        }
        if let Some(deadline) = self.next_recovery_at {
            if now < deadline {
                return false;
            }
        }
        if self.recovery_attempts >= RECOVERY_MAX_ATTEMPTS {
            self.stream_error.store(false, Ordering::Release);
            self.rebuild_requested = false;
            self.recovery_exhausted = true;
            self.next_recovery_at = None;
            self.backend = Backend::Null;
            self.stream = None;
            return false;
        }

        self.recovery_attempts += 1;
        // Release the broken/stale stream before opening the replacement device stream.
        self.stream = None;
        self.stream_error.store(false, Ordering::Release);
        self.rebuild_requested = false;

        let open_result = open_fn(&self.mixer, Arc::clone(&self.stream_error), self.paused)
            .and_then(|(stream, sample_rate, channels)| {
                validate_output_config(sample_rate, channels)
                    .map(|()| (stream, sample_rate, channels))
            });
        match open_result {
            Ok((stream, sample_rate, channels)) => {
                self.stream = stream;
                self.sample_rate = sample_rate;
                self.channels = channels;
                self.backend = Backend::Live;
                self.recovery_exhausted = false;
                self.last_recovery_ok = Some(now);
                // Keep a short backoff scheduled in case a flapping device errors again
                // immediately; cleared automatically once healthy for RECOVERY_STABLE_WINDOW.
                self.next_recovery_at = Some(now + recovery_backoff(self.recovery_attempts));
                true
            }
            Err(err) => {
                self.backend = Backend::Null;
                if self.recovery_attempts >= RECOVERY_MAX_ATTEMPTS {
                    eprintln!(
                        "[wolf-audio] stream recovery exhausted after {} attempts ({err}); falling back to silent null backend until resume",
                        self.recovery_attempts
                    );
                    self.recovery_exhausted = true;
                    self.next_recovery_at = None;
                    self.stream_error.store(false, Ordering::Release);
                    self.rebuild_requested = false;
                } else {
                    let backoff = recovery_backoff(self.recovery_attempts);
                    eprintln!(
                        "[wolf-audio] stream recovery attempt {}/{} failed ({err}); retrying in {} ms",
                        self.recovery_attempts,
                        RECOVERY_MAX_ATTEMPTS,
                        backoff.as_millis()
                    );
                    self.next_recovery_at = Some(now + backoff);
                    // Retain `stream_error = true` so subsequent frames continue polling.
                    self.stream_error.store(true, Ordering::Release);
                }
                false
            }
        }
    }

    // --- BGM ----------------------------------------------------------------

    /// Start (replace) the BGM from a path relative to the asset root (or loader/absolute).
    pub fn play_bgm(&mut self, file: &str, looping: bool) -> Result<(), AudioError> {
        self.play_bgm_with_volume(file, looping, 1.0)
    }

    pub fn play_bgm_with_volume(
        &mut self,
        file: &str,
        looping: bool,
        volume: f32,
    ) -> Result<(), AudioError> {
        self.play_bgm_with_options(file, looping, volume, 0, 1.0)
    }

    /// Play an already-decoded BGM buffer.
    pub fn play_bgm_audio(&mut self, audio: DecodedAudio, looping: bool, volume: f32) {
        let retired = self
            .lock()
            .replace_bgm_with_options(audio, looping, volume, 0, 1.0);
        drop(retired);
        // A decoded buffer has no path to compare against; force the next path play.
        self.bgm_file = None;
    }

    /// Start (replace) the BGM from a path with a linear fade-in of `fade_frames` game frames
    /// (0 = immediate). Uses bounded-memory streaming decoding by default.
    pub fn play_bgm_with_fade(
        &mut self,
        file: &str,
        looping: bool,
        volume: f32,
        fade_frames: u32,
    ) -> Result<(), AudioError> {
        self.play_bgm_with_options(file, looping, volume, fade_frames, 1.0)
    }

    /// Start (replace) the BGM from a path with full playback options (looping, volume,
    /// fade-in in game frames, and pitch ratio). Uses streaming decoding by default.
    pub fn play_bgm_with_options(
        &mut self,
        file: &str,
        looping: bool,
        volume: f32,
        fade_frames: u32,
        pitch: f32,
    ) -> Result<(), AudioError> {
        let key = normalize_key(file);
        // Retail scripts re-issue the same BGM command from several update branches.
        // Restarting the voice each time would produce an audible retrigger; only a
        // genuinely different track replaces the current one. Volume/pitch repeats still
        // take effect.
        {
            let mut mixer = self.lock();
            if mixer.bgm_playing() && self.bgm_file.as_deref() == Some(key.as_str()) {
                mixer.refresh_bgm_voice(volume, pitch, fade_frames);
                let retired = mixer.take_retired();
                drop(mixer);
                drop(retired);
                return Ok(());
            }
        }
        let stream = self.open_stream(file, looping)?;
        let retired = self
            .lock()
            .replace_bgm_stream(stream, volume, fade_frames, pitch);
        drop(retired);
        self.bgm_file = Some(key);
        Ok(())
    }

    /// Play an already-decoded BGM buffer with a linear fade-in of `fade_frames` game frames.
    pub fn play_bgm_audio_with_fade(
        &mut self,
        audio: DecodedAudio,
        looping: bool,
        volume: f32,
        fade_frames: u32,
    ) {
        let retired =
            self.lock()
                .replace_bgm_with_options(audio, looping, volume, fade_frames, 1.0);
        drop(retired);
        self.bgm_file = None;
    }

    /// Stop the BGM. `fade_frames` is in game frames (60 fps); 0 stops immediately.
    pub fn stop_bgm(&mut self, fade_frames: u32) {
        self.next_generation = self.next_generation.wrapping_add(1);
        let retired = self.lock().stop_bgm_detached(fade_frames);
        drop(retired);
        if fade_frames == 0 {
            self.bgm_file = None;
        }
    }

    pub fn set_bgm_volume(&mut self, volume: f32) {
        let retired = self.lock().set_bgm_volume_detached(volume);
        drop(retired);
    }

    // --- BGS ----------------------------------------------------------------

    /// Start (replace) the BGS ambience from a path with an optional linear fade-in.
    /// Uses bounded-memory streaming decoding by default.
    pub fn play_bgs_with_fade(
        &mut self,
        file: &str,
        looping: bool,
        volume: f32,
        fade_frames: u32,
    ) -> Result<(), AudioError> {
        self.play_bgs_with_options(file, looping, volume, fade_frames, 1.0)
    }

    /// Start (replace) the BGS ambience from a path with full playback options (looping,
    /// volume, fade-in in game frames, and pitch ratio). Uses streaming decoding by default.
    pub fn play_bgs_with_options(
        &mut self,
        file: &str,
        looping: bool,
        volume: f32,
        fade_frames: u32,
        pitch: f32,
    ) -> Result<(), AudioError> {
        let key = normalize_key(file);
        {
            let mut mixer = self.lock();
            if mixer.bgs_playing() && self.bgs_file.as_deref() == Some(key.as_str()) {
                mixer.refresh_bgs_voice(volume, pitch, fade_frames);
                let retired = mixer.take_retired();
                drop(mixer);
                drop(retired);
                return Ok(());
            }
        }
        let stream = self.open_stream(file, looping)?;
        let retired = self
            .lock()
            .replace_bgs_stream(stream, volume, fade_frames, pitch);
        drop(retired);
        self.bgs_file = Some(key);
        Ok(())
    }

    /// Stop the BGS. `fade_frames` is in game frames (60 fps); 0 stops immediately.
    pub fn stop_bgs(&mut self, fade_frames: u32) {
        self.next_generation = self.next_generation.wrapping_add(1);
        let retired = self.lock().stop_bgs_detached(fade_frames);
        drop(retired);
        if fade_frames == 0 {
            self.bgs_file = None;
        }
    }

    // --- SE ----------------------------------------------------------------

    /// Play a one-shot SE from a path relative to the asset root (or loader/absolute).
    pub fn play_se(&mut self, file: &str) -> Result<(), AudioError> {
        self.play_se_with_volume(file, 1.0)
    }

    pub fn play_se_with_volume(&mut self, file: &str, volume: f32) -> Result<(), AudioError> {
        self.play_se_with_options(file, volume, 0, 1.0)
    }

    /// Play an already-decoded SE buffer.
    pub fn play_se_audio(&mut self, audio: DecodedAudio, volume: f32) {
        let retired = self.lock().push_se_shared(Arc::new(audio), volume, 0, 1.0);
        drop(retired);
    }

    /// Start a one-shot SE from a path after a `delay_frames` game-frame start delay
    /// (0 = immediate).
    pub fn play_se_with_delay(
        &mut self,
        file: &str,
        volume: f32,
        delay_frames: u32,
    ) -> Result<(), AudioError> {
        self.play_se_with_options(file, volume, delay_frames, 1.0)
    }

    /// Start a one-shot SE from a path with volume, start delay in game frames, and pitch ratio.
    ///
    /// Decoded PCM is retained in the bounded SE LRU cache (`SE_CACHE_MAX_ENTRIES` /
    /// `SE_CACHE_MAX_BYTES`) so repeated cues share `Arc<DecodedAudio>` without re-decoding or
    /// cloning sample buffers.
    pub fn play_se_with_options(
        &mut self,
        file: &str,
        volume: f32,
        delay_frames: u32,
        pitch: f32,
    ) -> Result<(), AudioError> {
        let audio = self.load_se_cached(file)?;
        let retired = self
            .lock()
            .push_se_shared(audio, volume, delay_frames, pitch);
        drop(retired);
        Ok(())
    }

    /// Play an already-decoded SE buffer after a `delay_frames` game-frame start delay.
    pub fn play_se_audio_with_delay(
        &mut self,
        audio: DecodedAudio,
        volume: f32,
        delay_frames: u32,
    ) {
        let retired = self
            .lock()
            .push_se_shared(Arc::new(audio), volume, delay_frames, 1.0);
        drop(retired);
    }

    /// Decode and insert high-frequency SE files into the bounded LRU cache ahead of playback.
    ///
    /// Returns the number of files from `files` successfully decoded (or already cached).
    pub fn prewarm_se(&mut self, files: &[&str]) -> usize {
        let mut warmed = 0usize;
        for &file in files {
            if self.load_se_cached(file).is_ok() {
                warmed += 1;
            }
        }
        warmed
    }

    /// Current `(entries, bytes)` occupancy of the bounded SE LRU cache.
    pub fn se_cache_stats(&self) -> (usize, usize) {
        self.se_cache.stats()
    }

    pub fn stop_all_se(&mut self) {
        let retired = self.lock().stop_all_se_detached();
        drop(retired);
    }

    pub fn set_se_volume(&mut self, volume: f32) {
        let retired = self.lock().set_se_volume_detached(volume);
        drop(retired);
    }

    // --- introspection / offline rendering ---------------------------------

    pub fn bgm_playing(&self) -> bool {
        self.lock().bgm_playing()
    }

    pub fn bgs_playing(&self) -> bool {
        self.lock().bgs_playing()
    }

    pub fn se_count(&self) -> usize {
        self.lock().se_count()
    }

    /// Ring-buffer byte size of the active streaming BGM voice, if any.
    pub fn bgm_stream_memory_bytes(&self) -> Option<usize> {
        self.lock().bgm_stream_memory_bytes()
    }

    /// Ring-buffer byte size of the active streaming BGS voice, if any.
    pub fn bgs_stream_memory_bytes(&self) -> Option<usize> {
        self.lock().bgs_stream_memory_bytes()
    }

    /// Generation token of the active streaming BGM voice, if any.
    pub fn bgm_stream_generation(&self) -> Option<u64> {
        self.lock().bgm_stream_generation()
    }

    /// Generation token of the active streaming BGS voice, if any.
    pub fn bgs_stream_generation(&self) -> Option<u64> {
        self.lock().bgs_stream_generation()
    }

    /// Pull mixed samples without an audio device (used by tests and headless runs).
    pub fn render_offline(&self, frames: usize) -> Vec<f32> {
        self.lock().render(frames)
    }

    // --- SoundCmd adapter ---------------------------------------------------

    /// Translate a VM [`SoundCmd`] (opcode 140 `Sound`) into play/stop calls.
    ///
    /// * BGM Play  -> `play_bgm_with_options(file, looping = true, volume, frames, pitch)`
    /// * BGM Stop  -> `stop_bgm(frames)` (fade-out length in game frames)
    /// * BGS Play  -> `play_bgs_with_options(file, looping = true, volume, frames, pitch)`
    /// * BGS Stop  -> `stop_bgs(frames)`
    /// * SE  Play  -> `play_se_with_options(file, volume, frames, pitch)` (frames = start delay)
    /// * SE  Stop  -> `stop_all_se()` (stop-all by design: retail encodes SE stops as FreeAll)
    pub fn apply_sound_cmd(&mut self, cmd: &SoundCmd) {
        let volume = (cmd.volume.clamp(0, 100) as f32) / 100.0;
        let frames = cmd.frames.max(0) as u32;
        let pitch = wolf_pitch_to_ratio(cmd.pitch);
        match (cmd.channel, cmd.action) {
            (SoundChannel::Bgm, SoundAction::Play) => {
                // Retail saves represent "no BGM" with the 6.64 MiB silent placeholder
                // `BGM/none.mp3` at volume 0. Treat it as a BGM stop so we never load
                // or decode the silent placeholder track.
                if is_silent_placeholder_bgm(&cmd.file, cmd.volume) {
                    self.stop_bgm(frames);
                } else if let Err(err) =
                    self.play_bgm_with_options(&cmd.file, true, volume, frames, pitch)
                {
                    self.warn_once(&cmd.file, &err);
                }
            }
            (SoundChannel::Bgm, SoundAction::Stop) => {
                self.stop_bgm(frames);
            }
            (SoundChannel::Bgs, SoundAction::Play) => {
                if let Err(err) = self.play_bgs_with_options(&cmd.file, true, volume, frames, pitch)
                {
                    self.warn_once(&cmd.file, &err);
                }
            }
            (SoundChannel::Bgs, SoundAction::Stop) => {
                self.stop_bgs(frames);
            }
            (SoundChannel::Se, SoundAction::Play) => {
                if let Err(err) = self.play_se_with_options(&cmd.file, volume, frames, pitch) {
                    self.warn_once(&cmd.file, &err);
                }
            }
            (SoundChannel::Se, SoundAction::Stop) => {
                self.stop_all_se();
            }
        }
    }

    // --- internals ----------------------------------------------------------

    fn lock(&self) -> MutexGuard<'_, Mixer> {
        self.mixer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn alloc_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1);
        self.next_generation
    }

    fn warn_once(&mut self, file: &str, err: &AudioError) {
        if self.warned.contains(file) {
            return;
        }
        if self.warned.len() >= MAX_WARNED_PATHS {
            if !self.warned_suppressed {
                self.warned_suppressed = true;
                eprintln!(
                    "[wolf-audio] warning limit reached ({MAX_WARNED_PATHS}); suppressing further missing-audio warnings"
                );
            }
            return;
        }
        self.warned.insert(file.to_string());
        eprintln!("[wolf-audio] cannot play {file}: {err}");
    }

    /// Resolve a WOLF-relative audio path against the mod overlays and the asset root.
    ///
    /// Overlays are searched newest first, then the base root and `root/Data`. The
    /// process working directory is deliberately never searched. Paths containing a
    /// `..` component, NUL bytes or an empty name are rejected, and an absolute path
    /// is only accepted when it resolves inside one of the configured roots: a
    /// SoundCmd must not be able to read arbitrary files outside the game data.
    pub fn resolve(&self, file: &str) -> Option<PathBuf> {
        if file.is_empty() || file.contains('\0') {
            return None;
        }
        let normalised = file.replace('\\', "/");
        let path = Path::new(&normalised);

        // Windows drive-relative spellings ("C:foo") and rooted-but-not-absolute
        // paths ("\foo") would make `Path::join` replace the configured root, so
        // they are treated as absolute and rejected unless fully qualified.
        let rooted = path
            .components()
            .any(|component| matches!(component, Component::Prefix(_) | Component::RootDir));
        if rooted || path.is_absolute() {
            if !path.is_absolute() {
                return None;
            }
            return self.resolve_absolute(path);
        }
        if path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            return None;
        }

        for overlay in self.overlays.iter().rev() {
            if let Some(found) = contained_relative(overlay, path) {
                return Some(found);
            }
            if let Some(found) = contained_relative(&overlay.join("Data"), path) {
                return Some(found);
            }
        }
        if let Some(found) = contained_relative(&self.asset_root, path) {
            return Some(found);
        }
        contained_relative(&self.asset_root.join("Data"), path)
    }

    /// Accept an absolute path only when it canonicalises inside a configured root.
    fn resolve_absolute(&self, path: &Path) -> Option<PathBuf> {
        let canonical = std::fs::canonicalize(path).ok()?;
        if !canonical.is_file() {
            return None;
        }
        let roots = self
            .overlays
            .iter()
            .map(PathBuf::as_path)
            .chain(std::iter::once(self.asset_root.as_path()));
        for root in roots {
            if let Ok(root) = std::fs::canonicalize(root) {
                if canonical.starts_with(root) {
                    return Some(canonical);
                }
            }
        }
        None
    }

    /// Resolve a file according to `overlays > loose files under asset_root > loader`.
    fn resolve_source(&self, file: &str) -> Result<ResolvedSource, AudioError> {
        if let Some(path) = self.resolve(file) {
            return Ok(ResolvedSource::File(path));
        }
        if let Some(loader) = &self.loader {
            if let Some(safe_key) = safe_relative_key(file) {
                let data = loader(&safe_key)?;
                let ext = Path::new(&safe_key)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_owned);
                return Ok(ResolvedSource::Bytes { data, ext });
            }
        }
        Err(AudioError::Io(format!(
            "audio file not found: {file} (asset root {})",
            self.asset_root.display()
        )))
    }

    fn open_stream(&mut self, file: &str, looping: bool) -> Result<StreamingAudio, AudioError> {
        let generation = self.alloc_generation();
        match self.resolve_source(file)? {
            ResolvedSource::File(path) => StreamingAudio::open_file(path, looping, generation),
            ResolvedSource::Bytes { data, ext } => {
                StreamingAudio::open_bytes(Arc::new(data), ext.as_deref(), looping, generation)
            }
        }
    }

    fn load_se_cached(&mut self, file: &str) -> Result<Arc<DecodedAudio>, AudioError> {
        let key = normalize_key(file);
        if let Some(hit) = self.se_cache.get(&key) {
            return Ok(hit);
        }
        let mut decoded = match self.resolve_source(file)? {
            ResolvedSource::File(path) => decode_file(&path)?,
            ResolvedSource::Bytes { data, ext } => decode_bytes_with_hint(data, ext.as_deref())?,
        };
        decoded.samples.shrink_to_fit();
        let shared = Arc::new(decoded);
        self.se_cache.insert(key, Arc::clone(&shared));
        Ok(shared)
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

fn recovery_backoff(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(4);
    let ms = RECOVERY_BASE_BACKOFF
        .as_millis()
        .saturating_mul(1u128 << shift)
        .min(RECOVERY_MAX_BACKOFF.as_millis());
    Duration::from_millis(ms as u64)
}

/// Returns true for the retail silent-BGM placeholder (`BGM/none.mp3`) played at volume 0.
fn is_silent_placeholder_bgm(file: &str, volume: i32) -> bool {
    if volume > 0 {
        return false;
    }
    let normalized = file.trim().replace('\\', "/");
    let stripped = normalized.trim_start_matches("./");
    stripped.eq_ignore_ascii_case("BGM/none.mp3")
        || stripped.eq_ignore_ascii_case("Data/BGM/none.mp3")
        || stripped.eq_ignore_ascii_case("none.mp3")
}

fn normalize_key(file: &str) -> String {
    file.replace('\\', "/")
}

/// Validate that `file` is a safe relative path before passing it to a byte-source loader.
fn safe_relative_key(file: &str) -> Option<String> {
    if file.is_empty() || file.contains('\0') {
        return None;
    }
    let normalized = normalize_key(file);
    let path = Path::new(&normalized);
    if path.is_absolute() {
        return None;
    }
    for component in path.components() {
        if matches!(
            component,
            Component::Prefix(_) | Component::RootDir | Component::ParentDir
        ) {
            return None;
        }
    }
    Some(normalized)
}

/// `root/relative` if it is an existing file whose canonical path stays under `root`.
///
/// Canonicalisation resolves `..` and symlinks, so a symlinked directory cannot
/// smuggle a file outside the configured root even though the lexical path looks
/// relative.
fn contained_relative(root: &Path, relative: &Path) -> Option<PathBuf> {
    let candidate = root.join(relative);
    let canonical_root = std::fs::canonicalize(root).ok()?;
    let canonical_candidate = std::fs::canonicalize(&candidate).ok()?;
    if !canonical_candidate.is_file() {
        return None;
    }
    canonical_candidate
        .starts_with(&canonical_root)
        .then_some(canonical_candidate)
}

fn validate_output_config(sample_rate: u32, channels: u16) -> Result<(), String> {
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
        return Err(format!(
            "invalid output sample_rate {sample_rate} Hz (expected {MIN_SAMPLE_RATE}..={MAX_SAMPLE_RATE})"
        ));
    }
    if channels == 0 || channels > MAX_CHANNELS {
        return Err(format!(
            "invalid output channel count {channels} (expected 1..={MAX_CHANNELS})"
        ));
    }
    Ok(())
}

#[cfg(feature = "backend-cpal")]
fn default_output_backend() -> Option<Arc<dyn AudioOutputBackend>> {
    Some(Arc::new(CpalBackend))
}

#[cfg(not(feature = "backend-cpal"))]
fn default_output_backend() -> Option<Arc<dyn AudioOutputBackend>> {
    None
}

#[cfg(feature = "backend-cpal")]
struct CpalOutputStream(Stream);

#[cfg(feature = "backend-cpal")]
impl AudioOutputStream for CpalOutputStream {
    fn pause(&self) -> Result<(), String> {
        self.0.pause().map_err(|e| e.to_string())
    }

    fn play(&self) -> Result<(), String> {
        self.0.play().map_err(|e| e.to_string())
    }
}

#[cfg(feature = "backend-cpal")]
struct CpalBackend;

#[cfg(feature = "backend-cpal")]
impl AudioOutputBackend for CpalBackend {
    fn open(
        &self,
        mixer: &Arc<Mutex<Mixer>>,
        error_flag: Arc<AtomicBool>,
        error_count: Arc<AtomicU64>,
        paused: bool,
    ) -> Result<(Box<dyn AudioOutputStream>, u32, u16), String> {
        open_cpal_stream(mixer, error_flag, error_count, paused).map(|(stream, rate, ch)| {
            (
                Box::new(CpalOutputStream(stream)) as Box<dyn AudioOutputStream>,
                rate,
                ch,
            )
        })
    }
}

#[cfg(feature = "backend-cpal")]
fn open_cpal_stream(
    mixer: &Arc<Mutex<Mixer>>,
    stream_error: Arc<AtomicBool>,
    stream_error_count: Arc<AtomicU64>,
    paused: bool,
) -> Result<(Stream, u32, u16), String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "no default output device".to_string())?;
    let supported = device
        .default_output_config()
        .map_err(|e| format!("default_output_config: {e}"))?;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let sample_rate = config.sample_rate;
    let channels = config.channels;
    validate_output_config(sample_rate, channels)?;

    let retired = {
        let mut guard = mixer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.set_output_format(sample_rate, channels);
        guard.set_paused_detached(paused)
    };
    drop(retired);

    let stream = build_stream(
        &device,
        &config,
        Arc::clone(mixer),
        sample_format,
        stream_error,
        stream_error_count,
    )?;
    if !paused {
        stream.play().map_err(|e| format!("play: {e}"))?;
    }
    Ok((stream, sample_rate, channels))
}

#[cfg(feature = "backend-cpal")]
fn build_stream(
    device: &cpal::Device,
    config: &StreamConfig,
    mixer: Arc<Mutex<Mixer>>,
    sample_format: SampleFormat,
    stream_error: Arc<AtomicBool>,
    stream_error_count: Arc<AtomicU64>,
) -> Result<Stream, String> {
    match sample_format {
        SampleFormat::F32 => {
            build_generic::<f32>(device, *config, mixer, stream_error, stream_error_count)
        }
        SampleFormat::I16 => {
            build_generic::<i16>(device, *config, mixer, stream_error, stream_error_count)
        }
        SampleFormat::U16 => {
            build_generic::<u16>(device, *config, mixer, stream_error, stream_error_count)
        }
        SampleFormat::I32 => {
            build_generic::<i32>(device, *config, mixer, stream_error, stream_error_count)
        }
        SampleFormat::U32 => {
            build_generic::<u32>(device, *config, mixer, stream_error, stream_error_count)
        }
        SampleFormat::I8 => {
            build_generic::<i8>(device, *config, mixer, stream_error, stream_error_count)
        }
        SampleFormat::U8 => {
            build_generic::<u8>(device, *config, mixer, stream_error, stream_error_count)
        }
        SampleFormat::F64 => {
            build_generic::<f64>(device, *config, mixer, stream_error, stream_error_count)
        }
        other => Err(format!("unsupported output sample format: {other}")),
    }
}

#[cfg(feature = "backend-cpal")]
fn build_generic<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mixer: Arc<Mutex<Mixer>>,
    stream_error: Arc<AtomicBool>,
    stream_error_count: Arc<AtomicU64>,
) -> Result<Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    // Owned by the callback closure and pre-sized up front on the control thread so
    // the RT callback never allocates or grows the buffer even on bursty period sizes.
    let initial_samples = if channels == 0 {
        0
    } else {
        let frames = 16_384usize.div_ceil(channels).max(4096);
        channels.saturating_mul(frames)
    };
    let mut scratch: Vec<f32> = vec![0.0; initial_samples];
    // Both callbacks run on the OS real-time audio thread and must remain strictly
    // lock-free, allocation-free, and I/O-free; error logging is deferred to poll_recovery().
    let stream = device
        .build_output_stream::<T, _, _>(
            config,
            move |data: &mut [T], _info: &cpal::OutputCallbackInfo| {
                fill_output(&mixer, &mut scratch, channels, data);
            },
            move |_err: cpal::Error| {
                stream_error_count.fetch_add(1, Ordering::Relaxed);
                stream_error.store(true, Ordering::Release);
            },
            None,
        )
        .map_err(|e| format!("build_output_stream: {e}"))?;
    Ok(stream)
}

/// Fill one output callback from the mixer without heap allocation or blocking.
///
/// `try_lock` instead of `lock`: this runs on the audio thread, and blocking there
/// while another thread holds the mixer can glitch the device. If the lock is busy,
/// the callback emits silence instead of waiting.
///
/// `scratch` is pre-allocated on the control thread; if a callback buffer exceeds
/// `scratch.capacity()`, output is rendered in channel-aligned chunks within the
/// existing capacity so the RT thread never reallocates.
#[cfg(feature = "backend-cpal")]
fn fill_output<T>(mixer: &Mutex<Mixer>, scratch: &mut Vec<f32>, channels: usize, data: &mut [T])
where
    T: SizedSample + FromSample<f32>,
{
    if channels == 0 || data.len() < channels {
        for sample in data.iter_mut() {
            *sample = T::from_sample(0.0f32);
        }
        return;
    }
    let frames = data.len() / channels;
    let samples = frames * channels;
    let mut guard = match mixer.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            for sample in data.iter_mut() {
                *sample = T::from_sample(0.0f32);
            }
            return;
        }
    };
    let cap_aligned = (scratch.capacity() / channels) * channels;
    if cap_aligned >= channels {
        let chunk_samples = cap_aligned.min(samples);
        if scratch.len() < chunk_samples {
            // `chunk_samples <= cap_aligned <= scratch.capacity()`, so this never reallocates.
            scratch.resize(chunk_samples, 0.0);
        }
        // Slice once to the chunk size so `n <= chunk_samples` makes every `[..n]`
        // below trivially in bounds, instead of re-bounds-checking each chunk.
        let scratch = &mut scratch[..chunk_samples];
        for dst_chunk in data[..samples].chunks_mut(chunk_samples) {
            let n = dst_chunk.len();
            guard.render_into(&mut scratch[..n]);
            for (dst, &src) in dst_chunk.iter_mut().zip(scratch[..n].iter()) {
                *dst = T::from_sample(src);
            }
        }
    } else if channels <= usize::from(crate::decode::MAX_CHANNELS) {
        // Under-capacity scratch buffer: render frame-by-frame on the stack so RT
        // callbacks stay strictly allocation-free and cannot loop indefinitely.
        let mut frame_buf = [0.0f32; crate::decode::MAX_CHANNELS as usize];
        for dst_frame in data[..samples].chunks_exact_mut(channels) {
            guard.render_into(&mut frame_buf[..channels]);
            for (dst, &src) in dst_frame.iter_mut().zip(frame_buf[..channels].iter()) {
                *dst = T::from_sample(src);
            }
        }
    } else {
        for dst in data[..samples].iter_mut() {
            *dst = T::from_sample(0.0f32);
        }
    }
    drop(guard);
    for dst in data[samples..].iter_mut() {
        *dst = T::from_sample(0.0f32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn constant(value: f32, frames: usize, rate: u32, channels: u16) -> DecodedAudio {
        DecodedAudio {
            sample_rate: rate,
            channels,
            samples: vec![value; frames * channels as usize],
            loop_start: None,
            loop_end: None,
        }
    }

    #[cfg(feature = "backend-cpal")]
    #[test]
    fn a_busy_mixer_lock_emits_silence_without_blocking() {
        let mixer = Mutex::new(Mixer::new(48_000, 1));
        let guard = mixer.lock().expect("lock for the test");
        let mut scratch = Vec::new();
        let mut data = [1.0f32; 8];

        fill_output(&mixer, &mut scratch, 1, &mut data);

        assert_eq!(data, [0.0f32; 8]);
        assert!(
            scratch.is_empty(),
            "a skipped callback must not touch the scratch buffer"
        );
        drop(guard);
    }

    #[cfg(feature = "backend-cpal")]
    #[test]
    fn an_unlocked_mixer_fills_the_callback_and_zeroes_partial_frames() {
        let mut mixer = Mixer::new(48_000, 2);
        mixer.play_se(constant(0.25, 64, 48_000, 1), 1.0);
        let mixer = Mutex::new(mixer);
        let mut scratch = vec![0.0f32; 8];
        let cap_before = scratch.capacity();
        let mut data = [9.0f32; 5]; // two stereo frames plus one stranded sample

        fill_output(&mixer, &mut scratch, 2, &mut data);

        assert_eq!(&data[..4], &[0.25f32; 4]);
        assert_eq!(data[4], 0.0);
        assert_eq!(scratch.capacity(), cap_before);
    }

    #[cfg(feature = "backend-cpal")]
    #[test]
    fn fill_output_chunks_large_buffers_without_reallocating_scratch() {
        let make_audio = |rate: u32, channels: u16, frames: usize, phase: f32| DecodedAudio {
            sample_rate: rate,
            channels,
            samples: (0..frames * usize::from(channels))
                .map(|i| ((i as f32 * 0.13 + phase).sin()) * 0.4)
                .collect(),
            loop_start: None,
            loop_end: None,
        };
        let make_mixer = || {
            let mut m = Mixer::new(48_000, 2);
            m.play_bgm_with_options(make_audio(44_100, 2, 256, 0.0), true, 0.8, 2, 1.05);
            m.play_se_shared(Arc::new(make_audio(48_000, 1, 90, 1.0)), 0.6, 1, 0.95);
            m
        };

        let total_frames = 137;
        let channels = 2usize;
        let total_samples = total_frames * channels;
        let mut expected = vec![0.0f32; total_samples];
        make_mixer().render_into(&mut expected);

        // Unaligned small capacity (11 samples -> 10 sample chunks = 5 stereo frames per chunk),
        // with one trailing partial sample in `data` to verify tail zeroing too.
        let mixer = Mutex::new(make_mixer());
        let mut scratch = Vec::with_capacity(11);
        let cap_before = scratch.capacity();
        let ptr_before = scratch.as_ptr();
        let mut data = vec![9.0f32; total_samples + 1];

        fill_output(&mixer, &mut scratch, channels, &mut data);

        assert_eq!(&data[..total_samples], expected.as_slice());
        assert_eq!(data[total_samples], 0.0);
        assert_eq!(
            scratch.capacity(),
            cap_before,
            "RT fill_output must never grow scratch capacity"
        );
        assert_eq!(
            scratch.as_ptr(),
            ptr_before,
            "RT fill_output must not reallocate scratch buffer"
        );

        // Also verify under-capacity scratch (`capacity < channels`) renders identically
        // without allocating or looping indefinitely.
        for cap in [0usize, 1] {
            let mixer_small = Mutex::new(make_mixer());
            let mut tiny_scratch = Vec::with_capacity(cap);
            let tiny_cap = tiny_scratch.capacity();
            let mut tiny_data = vec![9.0f32; total_samples + 1];

            fill_output(&mixer_small, &mut tiny_scratch, channels, &mut tiny_data);

            assert_eq!(&tiny_data[..total_samples], expected.as_slice());
            assert_eq!(tiny_data[total_samples], 0.0);
            assert_eq!(tiny_scratch.capacity(), tiny_cap);
        }
    }

    #[test]
    fn warned_paths_are_capped_at_max_warned_paths() {
        let mut engine = Engine::null();
        let err = AudioError::Io("missing".into());
        for i in 0..(MAX_WARNED_PATHS + 10) {
            engine.warn_once(&format!("BGM/missing_{i}.ogg"), &err);
        }
        assert_eq!(engine.warned.len(), MAX_WARNED_PATHS);
        assert!(engine.warned_suppressed);
    }

    #[test]
    fn se_lru_cache_evicts_least_recently_used_and_skips_oversized() {
        let mut cache = SeLruCache::new();
        let a = Arc::new(constant(0.1, 16, 48_000, 1));
        let b = Arc::new(constant(0.2, 16, 48_000, 1));
        cache.insert("a".into(), Arc::clone(&a));
        cache.insert("b".into(), Arc::clone(&b));
        assert_eq!(cache.stats(), (2, 2 * 16 * 4));

        // Touch `a` so `b` becomes least recently used.
        assert!(cache.get("a").is_some());
        for i in 0..SE_CACHE_MAX_ENTRIES {
            cache.insert(format!("k{i}"), Arc::new(constant(0.3, 4, 48_000, 1)));
        }
        assert_eq!(cache.stats().0, SE_CACHE_MAX_ENTRIES);
        assert!(cache.get("b").is_none());

        // Single audio larger than SE_CACHE_MAX_BYTES is skipped without evicting cache.
        let before = cache.stats();
        let huge = Arc::new(DecodedAudio {
            sample_rate: 48_000,
            channels: 1,
            samples: vec![0.0; SE_CACHE_MAX_BYTES / 4 + 1],
            loop_start: None,
            loop_end: None,
        });
        cache.insert("huge".into(), huge);
        assert_eq!(cache.stats(), before);

        // Byte-budget eviction deducts exact evicted bytes and clear() resets to (0, 0).
        cache.clear();
        assert_eq!(cache.stats(), (0, 0));

        let mib = 1024 * 1024;
        let samples_per_mib = mib / std::mem::size_of::<f32>();
        let ten_a = Arc::new(constant(0.1, 10 * samples_per_mib, 48_000, 1));
        let ten_b = Arc::new(constant(0.2, 10 * samples_per_mib, 48_000, 1));
        let eight_c = Arc::new(constant(0.3, 8 * samples_per_mib, 48_000, 1));
        let sixteen_d = Arc::new(constant(0.4, 16 * samples_per_mib, 48_000, 1));

        cache.insert("a".into(), ten_a);
        cache.insert("b".into(), ten_b);
        assert_eq!(cache.stats(), (2, 20 * mib));

        // Touch `a` so `b` is evicted when `c` pushes total over 24 MiB.
        assert!(cache.get("a").is_some());
        assert_eq!(cache.stats(), (2, 20 * mib));
        cache.insert("c".into(), eight_c);
        assert_eq!(cache.stats(), (2, 18 * mib));
        assert!(cache.get("b").is_none());
        assert!(cache.get("a").is_some());

        // Touch `c` so `a` (10 MiB) is LRU; inserting `d` (16 MiB) evicts `a` and lands
        // cleanly on `SE_CACHE_MAX_BYTES` (8 + 16 = 24 MiB).
        assert!(cache.get("c").is_some());
        cache.insert("d".into(), sixteen_d);
        assert_eq!(cache.stats(), (2, SE_CACHE_MAX_BYTES));
        assert!(cache.get("a").is_none());
        assert!(cache.get("c").is_some());
        assert!(cache.get("d").is_some());

        cache.clear();
        assert_eq!(cache.stats(), (0, 0));
    }

    #[test]
    fn engine_se_cache_stats_tracks_insert_hit_eviction_and_clear() {
        use std::sync::atomic::AtomicUsize;

        let rate = 48_000u32;
        let wav_a = constant_wav_bytes(0.2, 100, rate); // 100 f32 = 400 bytes
        let wav_b = constant_wav_bytes(0.3, 250, rate); // 250 f32 = 1_000 bytes
        let wav_small = constant_wav_bytes(0.4, 10, rate); // 10 f32 = 40 bytes

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = Arc::clone(&calls);
        let loader: AudioLoader = Arc::new(move |key: &str| {
            calls_clone.fetch_add(1, Ordering::SeqCst);
            match key {
                "SE/a.wav" => Ok(wav_a.clone()),
                "SE/b.wav" => Ok(wav_b.clone()),
                k if k.starts_with("SE/k") && k.ends_with(".wav") => Ok(wav_small.clone()),
                _ => Err(AudioError::Io(format!("missing {key}"))),
            }
        });

        let mut engine = Engine::null_with_loader(rate, 1, Arc::clone(&loader));
        assert_eq!(engine.se_cache_stats(), (0, 0));

        // First load populates cache with exact PCM byte size.
        engine.play_se("SE/a.wav").expect("load SE/a.wav");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(engine.se_cache_stats(), (1, 100 * 4));

        // Cache hit (including backslash-normalized spelling) does not reload or double-count.
        engine.play_se("SE/a.wav").expect("hit SE/a.wav");
        engine.play_se("SE\\a.wav").expect("hit SE\\a.wav");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(engine.se_cache_stats(), (1, 100 * 4));

        // Second distinct SE adds its exact PCM bytes.
        assert_eq!(engine.prewarm_se(&["SE/b.wav"]), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(engine.se_cache_stats(), (2, (100 + 250) * 4));

        // Touch SE/a.wav so SE/b.wav becomes LRU, then fill up to SE_CACHE_MAX_ENTRIES.
        engine.play_se("SE/a.wav").expect("touch SE/a.wav");
        let fill_count = SE_CACHE_MAX_ENTRIES - 2;
        for i in 0..fill_count {
            engine
                .play_se(&format!("SE/k{i}.wav"))
                .expect("load filler SE");
        }
        assert_eq!(
            engine.se_cache_stats(),
            (SE_CACHE_MAX_ENTRIES, (100 + 250 + fill_count * 10) * 4)
        );

        // One more distinct SE evicts LRU SE/b.wav and deducts its exact 1_000 bytes.
        engine
            .play_se(&format!("SE/k{fill_count}.wav"))
            .expect("evict SE/b.wav");
        assert_eq!(
            engine.se_cache_stats(),
            (SE_CACHE_MAX_ENTRIES, (100 + (fill_count + 1) * 10) * 4)
        );

        // SE/a.wav is still cached (no loader call); SE/b.wav was evicted (triggers reload).
        let calls_before_probe = calls.load(Ordering::SeqCst);
        engine.play_se("SE/a.wav").expect("SE/a.wav still cached");
        assert_eq!(calls.load(Ordering::SeqCst), calls_before_probe);

        engine.play_se("SE/b.wav").expect("reload evicted SE/b.wav");
        assert_eq!(calls.load(Ordering::SeqCst), calls_before_probe + 1);
        assert_eq!(
            engine.se_cache_stats(),
            (SE_CACHE_MAX_ENTRIES, (100 + 250 + fill_count * 10) * 4)
        );

        // Clearing loader or changing asset root clears the SE cache back to (0, 0).
        engine.clear_loader();
        assert_eq!(engine.se_cache_stats(), (0, 0));

        engine.set_loader(loader);
        engine.play_se("SE/a.wav").expect("reload after set_loader");
        assert_eq!(engine.se_cache_stats(), (1, 100 * 4));
        engine.set_asset_root(".");
        assert_eq!(engine.se_cache_stats(), (0, 0));
    }

    #[test]
    fn recovery_backoff_retries_transient_failure_and_recovers() {
        let mut engine = Engine::null();
        let t0 = Instant::now();
        assert!(!engine.needs_recovery());
        assert!(!engine.poll_recovery_with(t0, |_, _, _| Ok((None, 48_000, 2))));

        engine.stream_error.store(true, Ordering::Release);
        assert!(engine.needs_recovery());

        let mut calls = 0u32;
        // Attempt 1 fails -> backoff 500 ms, stream_error remains true.
        assert!(!engine.poll_recovery_with(t0, |_, _, _| {
            calls += 1;
            Err("device switching".into())
        }));
        assert_eq!(calls, 1);
        assert!(engine.needs_recovery());

        // Inside 500 ms backoff window -> skipped without calling open_fn.
        assert!(
            !engine.poll_recovery_with(t0 + Duration::from_millis(499), |_, _, _| {
                calls += 1;
                Ok((None, 48_000, 2))
            })
        );
        assert_eq!(calls, 1);
        assert!(engine.needs_recovery());

        // At 500 ms -> Attempt 2 fails -> backoff 1000 ms.
        let t1 = t0 + Duration::from_millis(500);
        assert!(!engine.poll_recovery_with(t1, |_, _, _| {
            calls += 1;
            Err("still switching".into())
        }));
        assert_eq!(calls, 2);
        assert!(engine.needs_recovery());

        // Inside 1000 ms backoff -> skipped.
        assert!(
            !engine.poll_recovery_with(t1 + Duration::from_millis(999), |_, _, _| {
                calls += 1;
                Ok((None, 48_000, 2))
            })
        );
        assert_eq!(calls, 2);

        // At +1000 ms -> Attempt 3 succeeds -> Live backend restored, needs_recovery cleared.
        let t2 = t1 + Duration::from_millis(1000);
        assert!(engine.poll_recovery_with(t2, |_, _, _| {
            calls += 1;
            Ok((None, 44_100, 2))
        }));
        assert_eq!(calls, 3);
        assert!(!engine.needs_recovery());
        assert!(!engine.is_silent());
        assert_eq!(engine.sample_rate(), 44_100);
    }

    #[test]
    fn recovery_exhausts_after_max_attempts_and_resets_on_resume() {
        let mut engine = Engine::null();
        engine.stream_error.store(true, Ordering::Release);

        let mut now = Instant::now();
        let expected_backoffs_ms = [500u64, 1_000, 2_000, 4_000, 4_000, 4_000, 4_000];
        let mut calls = 0u32;

        for attempt in 1..=RECOVERY_MAX_ATTEMPTS {
            let ok = engine.poll_recovery_with(now, |_, _, _| {
                calls += 1;
                Err("no device".into())
            });
            assert!(!ok);
            assert_eq!(calls, attempt);
            if attempt < RECOVERY_MAX_ATTEMPTS {
                assert!(engine.needs_recovery());
                let wait = Duration::from_millis(expected_backoffs_ms[(attempt - 1) as usize]);
                // One millisecond early must not retry.
                assert!(!engine.poll_recovery_with(
                    now + wait - Duration::from_millis(1),
                    |_, _, _| {
                        calls += 1;
                        Err("should not run".into())
                    }
                ));
                assert_eq!(calls, attempt);
                now += wait;
            }
        }

        // Exhausted: silently degraded to null, no longer polling.
        assert!(!engine.needs_recovery());
        assert!(engine.is_silent());
        assert!(engine.recovery_exhausted);

        // Lifecycle resume resets retry count and re-arms recovery.
        engine.resume();
        assert!(!engine.recovery_exhausted);
        assert!(engine.needs_recovery());
        assert!(
            engine.poll_recovery_with(now + Duration::from_millis(10), |_, _, _| {
                calls += 1;
                Ok((None, 48_000, 2))
            })
        );
        assert_eq!(calls, RECOVERY_MAX_ATTEMPTS + 1);
        assert!(!engine.is_silent());
        assert!(!engine.needs_recovery());
    }

    #[test]
    fn flapping_recovery_is_throttled_by_backoff_and_stable_run_resets_budget() {
        let mut engine = Engine::null();
        let mut now = Instant::now();
        engine.stream_error.store(true, Ordering::Release);

        // First recovery succeeds, then errors again 16 ms later (simulating 60 Hz flap).
        assert!(engine.poll_recovery_with(now, |_, _, _| Ok((None, 48_000, 2))));
        engine.stream_error.store(true, Ordering::Release);

        let mut flap_calls = 0u32;
        assert!(
            !engine.poll_recovery_with(now + Duration::from_millis(16), |_, _, _| {
                flap_calls += 1;
                Ok((None, 48_000, 2))
            })
        );
        assert_eq!(
            flap_calls, 0,
            "immediate post-rebuild error must wait for backoff instead of rebuilding at 60 Hz"
        );

        // Once healthy for >= RECOVERY_STABLE_WINDOW, the next error recovers immediately.
        now += RECOVERY_STABLE_WINDOW + Duration::from_millis(10);
        assert!(engine.poll_recovery_with(now, |_, _, _| {
            flap_calls += 1;
            Ok((None, 48_000, 2))
        }));
        assert_eq!(flap_calls, 1);
        assert_eq!(engine.recovery_attempts, 1);
    }

    #[test]
    fn silent_placeholder_bgm_stops_current_track_without_calling_loader() {
        use std::sync::atomic::AtomicUsize;

        let loader_calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = Arc::clone(&loader_calls);
        let loader: AudioLoader = Arc::new(move |key: &str| {
            calls_clone.fetch_add(1, Ordering::SeqCst);
            Err(AudioError::Io(format!("unexpected load of {key}")))
        });

        let mut engine = Engine::null_with_loader(48_000, 2, loader);
        engine.play_bgm_audio(constant(0.6, 128, 48_000, 1), true, 1.0);
        assert!(engine.bgm_playing());

        engine.apply_sound_cmd(&SoundCmd {
            channel: SoundChannel::Bgm,
            action: SoundAction::Play,
            file: "BGM/none.mp3".to_owned(),
            volume: 0,
            frames: 0,
            pitch: 100,
        });
        assert!(
            !engine.bgm_playing(),
            "BGM/none.mp3 at volume 0 must stop old BGM"
        );
        assert_eq!(
            loader_calls.load(Ordering::SeqCst),
            0,
            "BGM/none.mp3 at volume 0 must never invoke the loader"
        );

        // Non-zero volume still goes through normal resolution.
        engine.apply_sound_cmd(&SoundCmd {
            channel: SoundChannel::Bgm,
            action: SoundAction::Play,
            file: "BGM/none.mp3".to_owned(),
            volume: 70,
            frames: 0,
            pitch: 100,
        });
        assert_eq!(loader_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn drain_retired_voices_releases_finished_voices_and_clears_flag() {
        let mut engine = Engine::null_with(48_000, 1);
        let se = constant(0.5, 4, 48_000, 1);
        engine.play_se_audio(se, 1.0);

        let _ = engine.render_offline(8);
        assert_eq!(engine.se_count(), 0);
        assert!(engine.has_retired.load(Ordering::Acquire));

        engine.drain_retired_voices();
        assert!(!engine.has_retired.load(Ordering::Acquire));
        assert_eq!(engine.lock().retired_voice_count(), 0);
        assert_eq!(engine.retired_overflow_count(), 0);
    }

    #[test]
    fn engine_se_burst_over_64_voices_never_overflows_rt_retirement() {
        let mut engine = Engine::null_with(48_000, 1);
        for i in 0..80 {
            engine.play_se_audio(constant(0.1, 4, 48_000, 1), 1.0);
            if i % 16 == 15 {
                let mut buf = [0.0f32; 8];
                engine.lock().render_into(&mut buf);
            }
        }
        let mut buf = [0.0f32; 8];
        engine.lock().render_into(&mut buf);
        assert_eq!(engine.se_count(), 0);
        assert_eq!(engine.retired_overflow_count(), 0);

        engine.drain_retired_voices();
        assert!(!engine.has_retired.load(Ordering::Acquire));
        assert_eq!(engine.lock().retired_voice_count(), 0);
        assert_eq!(engine.retired_overflow_count(), 0);
    }

    #[test]
    fn null_engine_supports_audio_focus_ducking() {
        let mut engine = Engine::null_with(48_000, 2);
        assert!(!engine.is_ducked());

        engine.play_bgm_audio(constant(0.8, 64, 48_000, 1), true, 1.0);
        let baseline = engine.render_offline(32);
        assert!(baseline.iter().all(|&s| (s - 0.8).abs() < 1e-5));

        engine.set_ducked(true);
        assert!(engine.is_ducked());
        let ducked = engine.render_offline(2000);
        let expected_ducked = 0.8 * crate::mixer::DUCK_GAIN;
        assert!((ducked[ducked.len() - 1] - expected_ducked).abs() < 1e-5);

        engine.set_ducked(false);
        assert!(!engine.is_ducked());
        let restored = engine.render_offline(2000);
        assert!((restored[restored.len() - 1] - 0.8).abs() < 1e-5);
    }

    fn constant_wav_bytes(value: f32, frames: usize, rate: u32) -> Vec<u8> {
        let sample = (value.clamp(-1.0, 1.0) * 32_768.0)
            .round()
            .clamp(-32_768.0, 32_767.0) as i16;
        let data_len = (frames * 2) as u32;
        let mut out = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 2).to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for _ in 0..frames {
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    fn single_file_loader(
        expected_key: &'static str,
        bytes: Vec<u8>,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    ) -> AudioLoader {
        Arc::new(move |key: &str| {
            calls.fetch_add(1, Ordering::SeqCst);
            if key == expected_key {
                Ok(bytes.clone())
            } else {
                Err(AudioError::Io(format!("missing {key}")))
            }
        })
    }

    #[test]
    fn replaying_same_bgm_during_fade_out_with_zero_fade_cancels_fade_and_restores_volume() {
        use std::sync::atomic::AtomicUsize;

        let rate = 48_000u32;
        let frames_10 = (rate as usize / 60) * 10;
        let frames_120 = (rate as usize / 60) * 120;
        let calls = Arc::new(AtomicUsize::new(0));
        let loader = single_file_loader(
            "BGM/theme.wav",
            constant_wav_bytes(0.8, 4_096, rate),
            Arc::clone(&calls),
        );
        let mut engine = Engine::null_with_loader(rate, 1, loader);

        engine
            .play_bgm_with_options("BGM/theme.wav", true, 1.0, 0, 1.0)
            .expect("initial bgm");
        let gen0 = engine.bgm_stream_generation();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Fade out over 60 game frames, advance 10 game frames mid-fade.
        engine.stop_bgm(60);
        let mid = engine.render_offline(frames_10);
        assert!(engine.bgm_playing());
        assert!(
            mid[mid.len() - 1] < 0.72,
            "BGM should be attenuating mid-fade: {}",
            mid[mid.len() - 1]
        );

        // Replay the same track with fade_frames = 0: must cancel fade-out in place.
        engine
            .play_bgm_with_options("BGM/theme.wav", true, 0.75, 0, 1.0)
            .expect("replay same bgm");
        assert_eq!(
            engine.bgm_stream_generation(),
            gen0,
            "same-track replay during fade-out must keep the live voice"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Render 120 game frames (well past the original 60-frame fade-out).
        let after = engine.render_offline(frames_120);
        assert!(
            engine.bgm_playing(),
            "BGM must remain playing after old fade-out window passes"
        );
        let expected = 0.8 * 0.75;
        assert!(
            (after[0] - expected).abs() < 1e-2,
            "BGM volume should recover immediately: got {}, want {expected}",
            after[0]
        );
        assert!(
            (after[after.len() - 1] - expected).abs() < 1e-2,
            "BGM volume should stay at target: got {}, want {expected}",
            after[after.len() - 1]
        );
    }

    #[test]
    fn replaying_same_bgs_during_fade_out_with_zero_fade_cancels_fade_and_restores_volume() {
        use std::sync::atomic::AtomicUsize;

        let rate = 48_000u32;
        let frames_10 = (rate as usize / 60) * 10;
        let frames_120 = (rate as usize / 60) * 120;
        let calls = Arc::new(AtomicUsize::new(0));
        let loader = single_file_loader(
            "BGS/rain.wav",
            constant_wav_bytes(0.8, 4_096, rate),
            Arc::clone(&calls),
        );
        let mut engine = Engine::null_with_loader(rate, 1, loader);

        engine
            .play_bgs_with_options("BGS/rain.wav", true, 1.0, 0, 1.0)
            .expect("initial bgs");
        let gen0 = engine.bgs_stream_generation();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        engine.stop_bgs(60);
        let mid = engine.render_offline(frames_10);
        assert!(engine.bgs_playing());
        assert!(mid[mid.len() - 1] < 0.72);

        engine
            .play_bgs_with_options("BGS/rain.wav", true, 0.75, 0, 1.0)
            .expect("replay same bgs");
        assert_eq!(engine.bgs_stream_generation(), gen0);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let after = engine.render_offline(frames_120);
        assert!(engine.bgs_playing());
        let expected = 0.8 * 0.75;
        assert!((after[0] - expected).abs() < 1e-2);
        assert!((after[after.len() - 1] - expected).abs() < 1e-2);
    }

    #[test]
    fn replaying_same_bgm_and_bgs_during_fade_out_with_positive_fade_restarts_fade_in() {
        use std::sync::atomic::AtomicUsize;

        let rate = 48_000u32;
        let frames_10 = (rate as usize / 60) * 10;
        let frames_30 = (rate as usize / 60) * 30;
        let frames_120 = (rate as usize / 60) * 120;
        let expected = 0.8 * 0.75;

        // BGM case
        let calls = Arc::new(AtomicUsize::new(0));
        let loader = single_file_loader(
            "BGM/theme.wav",
            constant_wav_bytes(0.8, 4_096, rate),
            Arc::clone(&calls),
        );
        let mut bgm = Engine::null_with_loader(rate, 1, loader);
        bgm.play_bgm_with_options("BGM/theme.wav", true, 1.0, 0, 1.0)
            .expect("initial bgm");
        let bgm_gen = bgm.bgm_stream_generation();
        bgm.stop_bgm(60);
        let _ = bgm.render_offline(frames_10);
        bgm.play_bgm_with_options("BGM/theme.wav", true, 0.75, 30, 1.0)
            .expect("replay bgm with fade-in");
        assert_eq!(bgm.bgm_stream_generation(), bgm_gen);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let bgm_ramp = bgm.render_offline(frames_30);
        assert!(bgm_ramp[0] > 0.0 && bgm_ramp[0] < 0.01);
        assert!(bgm_ramp.windows(2).all(|w| w[1] >= w[0] - 1e-4));
        assert!((bgm_ramp[bgm_ramp.len() - 1] - expected).abs() < 1e-2);
        let bgm_steady = bgm.render_offline(frames_120);
        assert!(bgm.bgm_playing());
        assert!((bgm_steady[bgm_steady.len() - 1] - expected).abs() < 1e-2);

        // BGS case
        let bgs_calls = Arc::new(AtomicUsize::new(0));
        let bgs_loader = single_file_loader(
            "BGS/rain.wav",
            constant_wav_bytes(0.8, 4_096, rate),
            Arc::clone(&bgs_calls),
        );
        let mut bgs = Engine::null_with_loader(rate, 1, bgs_loader);
        bgs.play_bgs_with_options("BGS/rain.wav", true, 1.0, 0, 1.0)
            .expect("initial bgs");
        let bgs_gen = bgs.bgs_stream_generation();
        bgs.stop_bgs(60);
        let _ = bgs.render_offline(frames_10);
        bgs.play_bgs_with_options("BGS/rain.wav", true, 0.75, 30, 1.0)
            .expect("replay bgs with fade-in");
        assert_eq!(bgs.bgs_stream_generation(), bgs_gen);
        assert_eq!(bgs_calls.load(Ordering::SeqCst), 1);

        let bgs_ramp = bgs.render_offline(frames_30);
        assert!(bgs_ramp[0] > 0.0 && bgs_ramp[0] < 0.01);
        assert!(bgs_ramp.windows(2).all(|w| w[1] >= w[0] - 1e-4));
        assert!((bgs_ramp[bgs_ramp.len() - 1] - expected).abs() < 1e-2);
        let bgs_steady = bgs.render_offline(frames_120);
        assert!(bgs.bgs_playing());
        assert!((bgs_steady[bgs_steady.len() - 1] - expected).abs() < 1e-2);
    }

    #[test]
    fn validate_output_config_rejects_out_of_range_rates_and_channels() {
        for (rate, ch) in [
            (MIN_SAMPLE_RATE, 1),
            (44_100, 2),
            (48_000, 2),
            (MAX_SAMPLE_RATE, MAX_CHANNELS),
        ] {
            assert!(
                validate_output_config(rate, ch).is_ok(),
                "expected ({rate}, {ch}) to be valid"
            );
        }

        for (rate, ch) in [
            (0, 2),
            (MIN_SAMPLE_RATE - 1, 2),
            (MAX_SAMPLE_RATE + 1, 2),
            (u32::MAX, 2),
            (48_000, 0),
            (48_000, MAX_CHANNELS + 1),
            (48_000, u16::MAX),
        ] {
            assert!(
                validate_output_config(rate, ch).is_err(),
                "expected ({rate}, {ch}) to be rejected"
            );
        }
    }

    #[test]
    fn route_change_and_resume_with_rebuild_trigger_immediate_stream_rebuild() {
        let mut engine = Engine::null();
        let t0 = Instant::now();

        // Normal resume on a healthy null engine must not arm recovery.
        engine.pause();
        engine.resume();
        assert!(!engine.needs_recovery());

        // Route change schedules an immediate rebuild, bypassing backoff and exhaustion.
        engine.recovery_exhausted = true;
        engine.recovery_attempts = RECOVERY_MAX_ATTEMPTS;
        engine.next_recovery_at = Some(t0 + Duration::from_secs(60));
        engine.on_route_changed();
        assert!(engine.needs_recovery());
        assert!(!engine.recovery_exhausted);

        let mut rebuild_calls = 0u32;
        assert!(engine.poll_recovery_with(t0, |_, _, paused| {
            rebuild_calls += 1;
            assert!(!paused);
            Ok((None, 96_000, 2))
        }));
        assert_eq!(rebuild_calls, 1);
        assert!(!engine.needs_recovery());
        assert_eq!(engine.sample_rate(), 96_000);
        assert_eq!(engine.channels(), 2);

        // Route change while paused + resume_with_rebuild(true) rebuilds immediately on poll.
        engine.pause();
        engine.resume_with_rebuild(true);
        assert!(!engine.is_paused());
        assert!(engine.needs_recovery());
        assert!(
            engine.poll_recovery_with(t0 + Duration::from_millis(5), |_, _, paused| {
                rebuild_calls += 1;
                assert!(!paused);
                Ok((None, 44_100, 2))
            })
        );
        assert_eq!(rebuild_calls, 2);
        assert!(!engine.needs_recovery());
        assert_eq!(engine.sample_rate(), 44_100);
    }

    #[cfg(feature = "backend-cpal")]
    #[test]
    fn cpal_rt_callbacks_contain_no_io_or_blocking_locks() {
        let src = include_str!("engine.rs");
        let build_start = src
            .find("fn build_generic<T>(")
            .expect("build_generic present");
        let fill_start = src.find("fn fill_output<T>(").expect("fill_output present");
        let tests_start = src.find("#[cfg(test)]").expect("tests module present");

        let strip_comments = |section: &str| -> String {
            section
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n")
        };

        let build_body = strip_comments(&src[build_start..fill_start]);
        let callback_start = build_body
            .find(".build_output_stream")
            .expect("build_output_stream call present");
        let callback_region = &build_body[callback_start..];
        assert!(
            !callback_region.contains("eprintln!"),
            "cpal callbacks must not call eprintln!"
        );
        assert!(
            !callback_region.contains("println!"),
            "cpal callbacks must not call println!"
        );
        assert!(
            !callback_region.contains(".lock("),
            "cpal callbacks must not acquire blocking locks"
        );

        let fill_body = strip_comments(&src[fill_start..tests_start]);
        assert!(
            !fill_body.contains("eprintln!") && !fill_body.contains("println!"),
            "fill_output must not perform stdio I/O"
        );
        assert!(
            !fill_body.contains(".lock("),
            "fill_output must only use try_lock(), never blocking lock()"
        );
    }

    #[test]
    fn custom_output_backend_lifecycle_and_drop_ordering() {
        use std::sync::atomic::AtomicUsize;

        #[derive(Debug, Default)]
        struct MockState {
            events: Vec<String>,
            error_flag: Option<Arc<AtomicBool>>,
            error_count: Option<Arc<AtomicU64>>,
            last_mixer: Option<std::sync::Weak<Mutex<Mixer>>>,
        }

        struct MockStream {
            id: usize,
            state: Arc<Mutex<MockState>>,
            mixer_weak: std::sync::Weak<Mutex<Mixer>>,
        }

        impl AudioOutputStream for MockStream {
            fn pause(&self) -> Result<(), String> {
                self.state
                    .lock()
                    .unwrap()
                    .events
                    .push(format!("pause:{id}", id = self.id));
                Ok(())
            }

            fn play(&self) -> Result<(), String> {
                self.state
                    .lock()
                    .unwrap()
                    .events
                    .push(format!("play:{id}", id = self.id));
                Ok(())
            }
        }

        impl Drop for MockStream {
            fn drop(&mut self) {
                let mixer_alive = self.mixer_weak.strong_count() > 0;
                self.state
                    .lock()
                    .unwrap()
                    .events
                    .push(format!("drop:{id}:mixer_alive={mixer_alive}", id = self.id));
            }
        }

        struct MockBackend {
            next_id: AtomicUsize,
            state: Arc<Mutex<MockState>>,
        }

        impl AudioOutputBackend for MockBackend {
            fn open(
                &self,
                mixer: &Arc<Mutex<Mixer>>,
                error_flag: Arc<AtomicBool>,
                error_count: Arc<AtomicU64>,
                paused: bool,
            ) -> Result<(Box<dyn AudioOutputStream>, u32, u16), String> {
                let id = self.next_id.fetch_add(1, Ordering::SeqCst);
                let rate = if id == 0 { 48_000 } else { 44_100 };
                let channels = 2;
                let retired = {
                    let mut guard = mixer.lock().unwrap();
                    guard.set_output_format(rate, channels);
                    guard.set_paused_detached(paused)
                };
                drop(retired);

                let mixer_weak = Arc::downgrade(mixer);
                {
                    let mut st = self.state.lock().unwrap();
                    st.events
                        .push(format!("open:{id}:paused={paused}:rate={rate}"));
                    st.error_flag = Some(error_flag);
                    st.error_count = Some(error_count);
                    st.last_mixer = Some(mixer_weak.clone());
                }

                Ok((
                    Box::new(MockStream {
                        id,
                        state: Arc::clone(&self.state),
                        mixer_weak,
                    }),
                    rate,
                    channels,
                ))
            }
        }

        let state = Arc::new(Mutex::new(MockState::default()));
        let backend: Arc<dyn AudioOutputBackend> = Arc::new(MockBackend {
            next_id: AtomicUsize::new(0),
            state: Arc::clone(&state),
        });

        let mut engine = Engine::with_backend(".", Vec::new(), None, backend);
        assert!(!engine.is_silent());
        assert_eq!(engine.sample_rate(), 48_000);
        assert_eq!(engine.channels(), 2);

        engine.pause();
        assert!(engine.is_paused());
        engine.resume();
        assert!(!engine.is_paused());

        // Simulate a stream error from the audio thread and verify poll_recovery rebuilds via the
        // injected backend (dropping stream 0 before opening stream 1).
        {
            let st = state.lock().unwrap();
            st.error_count
                .as_ref()
                .unwrap()
                .fetch_add(1, Ordering::Relaxed);
            st.error_flag
                .as_ref()
                .unwrap()
                .store(true, Ordering::Release);
        }
        assert!(engine.needs_recovery());
        assert!(engine.poll_recovery());
        assert!(!engine.needs_recovery());
        assert!(!engine.is_silent());
        assert_eq!(engine.sample_rate(), 44_100);

        let mixer_weak = state
            .lock()
            .unwrap()
            .last_mixer
            .clone()
            .expect("mock recorded mixer weak ref");
        assert_eq!(mixer_weak.strong_count(), 1);

        drop(engine);
        assert_eq!(mixer_weak.strong_count(), 0);

        let events = state.lock().unwrap().events.clone();
        assert_eq!(
            events,
            vec![
                "open:0:paused=false:rate=48000",
                "pause:0",
                "play:0",
                "drop:0:mixer_alive=true",
                "open:1:paused=false:rate=44100",
                "drop:1:mixer_alive=true",
            ]
        );
    }
}
