//! Output engine: owns a cpal output stream (or a silent null backend), a [`Mixer`],
//! a bounded SE LRU cache, and optional byte-source loader fallback (`media.pak`).
//!
//! `Engine::new()` never fails. If no audio device is available it logs a line and falls back to
//! a null backend whose [`Engine::render_offline`] still produces mixed samples, so a headless CI
//! run and a desktop run share the same code path.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};

use wolf_vm::{SoundAction, SoundChannel, SoundCmd};

use crate::decode::{decode_bytes_with_hint, decode_file, DecodedAudio};
use crate::mixer::{wolf_pitch_to_ratio, Mixer};
use crate::stream::StreamingAudio;
use crate::AudioError;

/// Byte-source loader callback for reading audio assets from packed archives (e.g. `media.pak`).
///
/// Called only when a safe relative path is not found in mod overlays or loose files under
/// `asset_root` (`overlays > loose files > loader`).
pub type AudioLoader = Arc<dyn Fn(&str) -> Result<Vec<u8>, AudioError> + Send + Sync>;

/// Maximum number of decoded SE entries retained in the engine's LRU cache.
pub const SE_CACHE_MAX_ENTRIES: usize = 64;

/// Maximum resident PCM byte budget for the engine's SE LRU cache (24 MiB).
pub const SE_CACHE_MAX_BYTES: usize = 24 * 1024 * 1024;

enum Backend {
    Cpal,
    Null,
}

/// Maximum distinct missing-audio warnings tracked per engine instance.
const MAX_WARNED_PATHS: usize = 512;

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
    // Declared before `mixer` so the cpal output stream stops and drops its callback's
    // `Arc<Mutex<Mixer>>` clone before the engine releases the mixer and active streams.
    stream: Option<Stream>,
    mixer: Arc<Mutex<Mixer>>,
    sample_rate: u32,
    channels: u16,
    backend: Backend,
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

    fn with_optional_loader(
        root: PathBuf,
        overlays: Vec<PathBuf>,
        loader: Option<AudioLoader>,
    ) -> Self {
        match Self::try_cpal(root.clone(), overlays.clone(), loader.clone()) {
            Ok(engine) => engine,
            Err(err) => {
                eprintln!(
                    "[wolf-audio] audio output unavailable ({err}); using silent null backend"
                );
                Self::null_with_root_and(48_000, 2, root, overlays, loader)
            }
        }
    }

    /// Create an engine that never touches the audio device (useful for tests / headless).
    pub fn null() -> Self {
        Self::null_with(48_000, 2)
    }

    pub fn null_with(sample_rate: u32, channels: u16) -> Self {
        Self::null_with_root_and(sample_rate, channels, PathBuf::from("."), Vec::new(), None)
    }

    /// A silent engine rooted at `root` with mod overlays; deterministic for tests.
    pub fn null_with_overlays(root: impl Into<PathBuf>, overlays: Vec<PathBuf>) -> Self {
        Self::null_with_root_and(48_000, 2, root.into(), overlays, None)
    }

    /// A silent engine backed by a byte-source loader; deterministic for tests and headless runs.
    pub fn null_with_loader(sample_rate: u32, channels: u16, loader: AudioLoader) -> Self {
        Self::null_with_root_and(
            sample_rate,
            channels,
            PathBuf::from("."),
            Vec::new(),
            Some(loader),
        )
    }

    fn null_with_root_and(
        sample_rate: u32,
        channels: u16,
        root: PathBuf,
        overlays: Vec<PathBuf>,
        loader: Option<AudioLoader>,
    ) -> Self {
        Engine {
            stream: None,
            mixer: Arc::new(Mutex::new(Mixer::new(sample_rate, channels))),
            sample_rate,
            channels,
            backend: Backend::Null,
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
        }
    }

    fn try_cpal(
        root: PathBuf,
        overlays: Vec<PathBuf>,
        loader: Option<AudioLoader>,
    ) -> Result<Self, String> {
        let stream_error = Arc::new(AtomicBool::new(false));
        let mixer = Arc::new(Mutex::new(Mixer::new(48_000, 2)));
        let (stream, sample_rate, channels) =
            open_cpal_stream(&mixer, Arc::clone(&stream_error), false)?;

        Ok(Engine {
            stream: Some(stream),
            mixer,
            sample_rate,
            channels,
            backend: Backend::Cpal,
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
        self.lock().set_paused(true);
        if matches!(self.backend, Backend::Cpal) {
            if let Some(stream) = &self.stream {
                if let Err(err) = stream.pause() {
                    eprintln!("[wolf-audio] pause stream error: {err}");
                    self.stream_error.store(true, Ordering::Release);
                }
            }
        }
    }

    /// Resume audio output and unfreeze mixer playback from the exact paused position.
    pub fn resume(&mut self) {
        self.paused = false;
        self.lock().set_paused(false);
        if matches!(self.backend, Backend::Cpal) {
            if let Some(stream) = &self.stream {
                if let Err(err) = stream.play() {
                    eprintln!("[wolf-audio] resume stream error: {err}");
                    self.stream_error.store(true, Ordering::Release);
                }
            }
        }
    }

    /// True when the engine is currently paused.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Enable or disable master audio focus ducking (smoothly attenuates output toward
    /// [`crate::mixer::DUCK_GAIN`]). Works on both live cpal and silent null engines.
    pub fn set_ducked(&self, ducked: bool) {
        self.lock().set_ducked(ducked);
    }

    /// True when master audio focus ducking is currently active.
    pub fn is_ducked(&self) -> bool {
        self.lock().is_ducked()
    }

    /// True when the underlying cpal stream reported an error and needs recovery.
    pub fn needs_recovery(&self) -> bool {
        self.stream_error.load(Ordering::Acquire)
    }

    /// Attempt to rebuild the cpal output stream after a stream error.
    ///
    /// Returns `true` if a live cpal output stream was successfully rebuilt, or `false` if no
    /// recovery was needed or no output device was available (in which case the engine falls
    /// back to the silent null backend and clears the error flag).
    pub fn poll_recovery(&mut self) -> bool {
        if !self.stream_error.swap(false, Ordering::AcqRel) {
            return false;
        }
        // Release the broken stream before opening the replacement device stream.
        self.stream = None;
        match open_cpal_stream(&self.mixer, Arc::clone(&self.stream_error), self.paused) {
            Ok((stream, sample_rate, channels)) => {
                self.stream = Some(stream);
                self.sample_rate = sample_rate;
                self.channels = channels;
                self.backend = Backend::Cpal;
                true
            }
            Err(err) => {
                eprintln!(
                    "[wolf-audio] stream recovery unavailable ({err}); falling back to silent null backend"
                );
                self.backend = Backend::Null;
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
        self.lock().play_bgm(audio, looping, volume);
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
                mixer.set_bgm_voice_volume(volume);
                mixer.set_bgm_voice_pitch(pitch);
                return Ok(());
            }
        }
        let stream = self.open_stream(file, looping)?;
        self.lock()
            .play_bgm_stream(stream, volume, fade_frames, pitch);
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
        self.lock()
            .play_bgm_with_fade(audio, looping, volume, fade_frames);
        self.bgm_file = None;
    }

    /// Stop the BGM. `fade_frames` is in game frames (60 fps); 0 stops immediately.
    pub fn stop_bgm(&mut self, fade_frames: u32) {
        self.next_generation = self.next_generation.wrapping_add(1);
        self.lock().stop_bgm(fade_frames);
        self.bgm_file = None;
    }

    pub fn set_bgm_volume(&mut self, volume: f32) {
        self.lock().set_bgm_volume(volume);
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
                mixer.set_bgs_voice_volume(volume);
                mixer.set_bgs_voice_pitch(pitch);
                return Ok(());
            }
        }
        let stream = self.open_stream(file, looping)?;
        self.lock()
            .play_bgs_stream(stream, volume, fade_frames, pitch);
        self.bgs_file = Some(key);
        Ok(())
    }

    /// Stop the BGS. `fade_frames` is in game frames (60 fps); 0 stops immediately.
    pub fn stop_bgs(&mut self, fade_frames: u32) {
        self.next_generation = self.next_generation.wrapping_add(1);
        self.lock().stop_bgs(fade_frames);
        self.bgs_file = None;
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
        self.lock().play_se(audio, volume);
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
        self.lock()
            .play_se_shared(audio, volume, delay_frames, pitch);
        Ok(())
    }

    /// Play an already-decoded SE buffer after a `delay_frames` game-frame start delay.
    pub fn play_se_audio_with_delay(
        &mut self,
        audio: DecodedAudio,
        volume: f32,
        delay_frames: u32,
    ) {
        self.lock().play_se_delayed(audio, volume, delay_frames);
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
        self.lock().stop_all_se();
    }

    pub fn set_se_volume(&mut self, volume: f32) {
        self.lock().set_se_volume(volume);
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
                if let Err(err) = self.play_bgm_with_options(&cmd.file, true, volume, frames, pitch)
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

fn open_cpal_stream(
    mixer: &Arc<Mutex<Mixer>>,
    stream_error: Arc<AtomicBool>,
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

    {
        let mut guard = mixer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.set_output_format(sample_rate, channels);
        guard.set_paused(paused);
    }

    let stream = build_stream(
        &device,
        &config,
        Arc::clone(mixer),
        sample_format,
        stream_error,
    )?;
    if !paused {
        stream.play().map_err(|e| format!("play: {e}"))?;
    }
    Ok((stream, sample_rate, channels))
}

fn build_stream(
    device: &cpal::Device,
    config: &StreamConfig,
    mixer: Arc<Mutex<Mixer>>,
    sample_format: SampleFormat,
    stream_error: Arc<AtomicBool>,
) -> Result<Stream, String> {
    match sample_format {
        SampleFormat::F32 => build_generic::<f32>(device, *config, mixer, stream_error),
        SampleFormat::I16 => build_generic::<i16>(device, *config, mixer, stream_error),
        SampleFormat::U16 => build_generic::<u16>(device, *config, mixer, stream_error),
        SampleFormat::I32 => build_generic::<i32>(device, *config, mixer, stream_error),
        SampleFormat::U32 => build_generic::<u32>(device, *config, mixer, stream_error),
        SampleFormat::I8 => build_generic::<i8>(device, *config, mixer, stream_error),
        SampleFormat::U8 => build_generic::<u8>(device, *config, mixer, stream_error),
        SampleFormat::F64 => build_generic::<f64>(device, *config, mixer, stream_error),
        other => Err(format!("unsupported output sample format: {other}")),
    }
}

fn build_generic<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mixer: Arc<Mutex<Mixer>>,
    stream_error: Arc<AtomicBool>,
) -> Result<Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    // Owned by the callback closure and reused, so steady-state callbacks do not
    // allocate while converting the mixer's f32 output to the device format.
    let mut scratch: Vec<f32> = Vec::with_capacity(4096);
    let stream = device
        .build_output_stream::<T, _, _>(
            config,
            move |data: &mut [T], _info: &cpal::OutputCallbackInfo| {
                fill_output(&mixer, &mut scratch, channels, data);
            },
            move |err: cpal::Error| {
                eprintln!("[wolf-audio] stream error: {err}");
                stream_error.store(true, Ordering::Release);
            },
            None,
        )
        .map_err(|e| format!("build_output_stream: {e}"))?;
    Ok(stream)
}

/// Fill one output callback from the mixer.
///
/// `try_lock` instead of `lock`: this runs on the audio thread, and blocking there
/// while another thread holds the mixer can glitch the device. If the lock is busy,
/// the callback emits silence instead of waiting. `scratch` is owned by the stream
/// closure and reused across callbacks, so there is no per-callback allocation once
/// it has grown to the largest callback seen.
fn fill_output<T>(mixer: &Mutex<Mixer>, scratch: &mut Vec<f32>, channels: usize, data: &mut [T])
where
    T: SizedSample + FromSample<f32>,
{
    if channels == 0 {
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
    if scratch.len() < samples {
        scratch.resize(samples, 0.0);
    }
    guard.render_into(&mut scratch[..samples]);
    drop(guard);
    for (dst, &src) in data[..samples].iter_mut().zip(scratch[..samples].iter()) {
        *dst = T::from_sample(src);
    }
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

    #[test]
    fn an_unlocked_mixer_fills_the_callback_and_zeroes_partial_frames() {
        let mut mixer = Mixer::new(48_000, 2);
        mixer.play_se(constant(0.25, 64, 48_000, 1), 1.0);
        let mixer = Mutex::new(mixer);
        let mut scratch = Vec::new();
        let mut data = [9.0f32; 5]; // two stereo frames plus one stranded sample

        fill_output(&mixer, &mut scratch, 2, &mut data);

        assert_eq!(&data[..4], &[0.25f32; 4]);
        assert_eq!(data[4], 0.0);
        assert_eq!(scratch.len(), 4);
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
    }

    #[test]
    fn recovery_flag_is_cleared_by_poll_recovery() {
        let mut engine = Engine::null();
        assert!(!engine.needs_recovery());
        assert!(!engine.poll_recovery());

        engine.stream_error.store(true, Ordering::Release);
        assert!(engine.needs_recovery());
        let _ = engine.poll_recovery();
        assert!(!engine.needs_recovery());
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
}
