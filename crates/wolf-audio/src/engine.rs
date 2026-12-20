//! Output engine: owns a cpal output stream (or a silent null backend) and a [`Mixer`].
//!
//! `Engine::new()` never fails. If no audio device is available it logs a line and falls back to
//! a null backend whose [`Engine::render_offline`] still produces mixed samples, so a headless CI
//! run and a desktop run share the same code path.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};

use wolf_vm::{SoundAction, SoundChannel, SoundCmd};

use crate::decode::{decode_file, DecodedAudio};
use crate::mixer::Mixer;
use crate::AudioError;

enum Backend {
    Cpal,
    Null,
}

/// Maximum distinct missing-audio warnings tracked per engine instance.
const MAX_WARNED_PATHS: usize = 512;

/// The M4 audio engine.
pub struct Engine {
    mixer: Arc<Mutex<Mixer>>,
    sample_rate: u32,
    channels: u16,
    backend: Backend,
    asset_root: PathBuf,
    /// Optional mod roots, highest priority last (a later overlay wins a name clash).
    overlays: Vec<PathBuf>,
    _stream: Option<Stream>,
    warned: HashSet<String>,
    warned_suppressed: bool,
    /// Path of the track currently on the BGM bus (for same-track no-restart).
    bgm_file: Option<String>,
    /// Path of the track currently on the BGS bus.
    bgs_file: Option<String>,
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
        let root = root.into();
        match Self::try_cpal(root.clone(), overlays.clone()) {
            Ok(engine) => engine,
            Err(err) => {
                eprintln!(
                    "[wolf-audio] audio output unavailable ({err}); using silent null backend"
                );
                Self::null_with_root_and(48_000, 2, root, overlays)
            }
        }
    }

    /// Create an engine that never touches the audio device (useful for tests / headless).
    pub fn null() -> Self {
        Self::null_with(48_000, 2)
    }

    pub fn null_with(sample_rate: u32, channels: u16) -> Self {
        Self::null_with_root_and(sample_rate, channels, PathBuf::from("."), Vec::new())
    }

    /// A silent engine rooted at `root` with mod overlays; deterministic for tests.
    pub fn null_with_overlays(root: impl Into<PathBuf>, overlays: Vec<PathBuf>) -> Self {
        Self::null_with_root_and(48_000, 2, root.into(), overlays)
    }

    fn null_with_root_and(
        sample_rate: u32,
        channels: u16,
        root: PathBuf,
        overlays: Vec<PathBuf>,
    ) -> Self {
        Engine {
            mixer: Arc::new(Mutex::new(Mixer::new(sample_rate, channels))),
            sample_rate,
            channels,
            backend: Backend::Null,
            asset_root: root,
            overlays,
            _stream: None,
            warned: HashSet::new(),
            warned_suppressed: false,
            bgm_file: None,
            bgs_file: None,
        }
    }

    fn try_cpal(root: PathBuf, overlays: Vec<PathBuf>) -> Result<Self, String> {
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

        let mixer = Arc::new(Mutex::new(Mixer::new(sample_rate, channels)));
        let stream = build_stream(&device, &config, mixer.clone(), sample_format)?;
        stream.play().map_err(|e| format!("play: {e}"))?;

        Ok(Engine {
            mixer,
            sample_rate,
            channels,
            backend: Backend::Cpal,
            asset_root: root,
            overlays,
            _stream: Some(stream),
            warned: HashSet::new(),
            warned_suppressed: false,
            bgm_file: None,
            bgs_file: None,
        })
    }

    // --- configuration -------------------------------------------------------

    /// Change the directory used to resolve relative audio paths (`BGM/foo.ogg`).
    pub fn set_asset_root(&mut self, root: impl Into<PathBuf>) {
        self.asset_root = root.into();
    }

    pub fn asset_root(&self) -> &Path {
        &self.asset_root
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

    // --- BGM ----------------------------------------------------------------

    /// Start (replace) the BGM from a path relative to the asset root (or absolute).
    pub fn play_bgm(&mut self, file: &str, looping: bool) -> Result<(), AudioError> {
        self.play_bgm_with_volume(file, looping, 1.0)
    }

    pub fn play_bgm_with_volume(
        &mut self,
        file: &str,
        looping: bool,
        volume: f32,
    ) -> Result<(), AudioError> {
        // Retail scripts re-issue the same BGM command from several update branches.
        // Restarting the voice each time would produce an audible retrigger; only a
        // genuinely different track replaces the current one. Volume-only repeats still
        // take effect.
        {
            let mut mixer = self.lock();
            if mixer.bgm_playing() && self.bgm_file.as_deref() == Some(file) {
                mixer.set_bgm_voice_volume(volume);
                return Ok(());
            }
        }
        let audio = self.load(file)?;
        self.lock().play_bgm(audio, looping, volume);
        self.bgm_file = Some(file.to_owned());
        Ok(())
    }

    /// Play an already-decoded BGM buffer.
    pub fn play_bgm_audio(&mut self, audio: DecodedAudio, looping: bool, volume: f32) {
        self.lock().play_bgm(audio, looping, volume);
        // A decoded buffer has no path to compare against; force the next path play.
        self.bgm_file = None;
    }

    /// Start (replace) the BGM from a path with a linear fade-in of `fade_frames` game frames
    /// (0 = immediate, the historical behaviour).
    pub fn play_bgm_with_fade(
        &mut self,
        file: &str,
        looping: bool,
        volume: f32,
        fade_frames: u32,
    ) -> Result<(), AudioError> {
        {
            let mut mixer = self.lock();
            if mixer.bgm_playing() && self.bgm_file.as_deref() == Some(file) {
                mixer.set_bgm_voice_volume(volume);
                return Ok(());
            }
        }
        let audio = self.load(file)?;
        self.lock()
            .play_bgm_with_fade(audio, looping, volume, fade_frames);
        self.bgm_file = Some(file.to_owned());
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
        self.lock().stop_bgm(fade_frames);
        self.bgm_file = None;
    }

    pub fn set_bgm_volume(&mut self, volume: f32) {
        self.lock().set_bgm_volume(volume);
    }

    // --- BGS ----------------------------------------------------------------

    /// Start (replace) the BGS ambience from a path with an optional linear fade-in.
    pub fn play_bgs_with_fade(
        &mut self,
        file: &str,
        looping: bool,
        volume: f32,
        fade_frames: u32,
    ) -> Result<(), AudioError> {
        if self.lock().bgs_playing() && self.bgs_file.as_deref() == Some(file) {
            self.lock().set_bgs_voice_volume(volume);
            return Ok(());
        }
        let audio = self.load(file)?;
        self.lock()
            .play_bgs_with_fade(audio, looping, volume, fade_frames);
        self.bgs_file = Some(file.to_owned());
        Ok(())
    }

    /// Stop the BGS. `fade_frames` is in game frames (60 fps); 0 stops immediately.
    pub fn stop_bgs(&mut self, fade_frames: u32) {
        self.lock().stop_bgs(fade_frames);
        self.bgs_file = None;
    }

    // --- SE ----------------------------------------------------------------

    /// Play a one-shot SE from a path relative to the asset root (or absolute).
    pub fn play_se(&mut self, file: &str) -> Result<(), AudioError> {
        self.play_se_with_volume(file, 1.0)
    }

    pub fn play_se_with_volume(&mut self, file: &str, volume: f32) -> Result<(), AudioError> {
        let audio = self.load(file)?;
        self.lock().play_se(audio, volume);
        Ok(())
    }

    /// Play an already-decoded SE buffer.
    pub fn play_se_audio(&mut self, audio: DecodedAudio, volume: f32) {
        self.lock().play_se(audio, volume);
    }

    /// Start a one-shot SE from a path after a `delay_frames` game-frame start delay
    /// (0 = immediate, the historical behaviour).
    pub fn play_se_with_delay(
        &mut self,
        file: &str,
        volume: f32,
        delay_frames: u32,
    ) -> Result<(), AudioError> {
        let audio = self.load(file)?;
        self.lock().play_se_delayed(audio, volume, delay_frames);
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

    pub fn se_count(&self) -> usize {
        self.lock().se_count()
    }

    /// Pull mixed samples without an audio device (used by tests and headless runs).
    pub fn render_offline(&self, frames: usize) -> Vec<f32> {
        self.lock().render(frames)
    }

    // --- SoundCmd adapter ---------------------------------------------------

    /// Translate a VM [`SoundCmd`] (opcode 140 `Sound`) into play/stop calls.
    ///
    /// * BGM Play  -> `play_bgm_with_fade(file, looping = true, frames)`
    /// * BGM Stop  -> `stop_bgm(frames)` (fade-out length in game frames)
    /// * SE  Play  -> `play_se_with_delay(file, frames)` (concurrent; frames = start delay)
    /// * SE  Stop  -> `stop_all_se()` (stop-all by design, see below)
    ///
    /// `SoundCmd.frames` (opcode 140 intArgs[1], the "fade time / delay" slot) is honoured
    /// on Play as well as Stop: a BGM Play fades in linearly over that many game frames, an
    /// SE Play stays silent for that many game frames first, and a BGM Stop fades out over
    /// them. `frames == 0` reproduces the old immediate-start behaviour. An SE Stop ignores
    /// `frames`: retail encodes opcode 140 stops as `SoundFreeAll` / `SoundFreeAllVariable`,
    /// which carry no file name or voice id (all 73 stops in the shipped data have empty
    /// string lists), so a stop clears every concurrent SE on the channel.
    pub fn apply_sound_cmd(&mut self, cmd: &SoundCmd) {
        let volume = (cmd.volume.clamp(0, 100) as f32) / 100.0;
        let frames = cmd.frames.max(0) as u32;
        match (cmd.channel, cmd.action) {
            (SoundChannel::Bgm, SoundAction::Play) => {
                if let Err(err) = self.play_bgm_with_fade(&cmd.file, true, volume, frames) {
                    self.warn_once(&cmd.file, &err);
                }
            }
            (SoundChannel::Bgm, SoundAction::Stop) => {
                self.stop_bgm(frames);
            }
            (SoundChannel::Bgs, SoundAction::Play) => {
                if let Err(err) = self.play_bgs_with_fade(&cmd.file, true, volume, frames) {
                    self.warn_once(&cmd.file, &err);
                }
            }
            (SoundChannel::Bgs, SoundAction::Stop) => {
                self.stop_bgs(frames);
            }
            (SoundChannel::Se, SoundAction::Play) => {
                if let Err(err) = self.play_se_with_delay(&cmd.file, volume, frames) {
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

    fn load(&self, file: &str) -> Result<DecodedAudio, AudioError> {
        let path = self.resolve(file).ok_or_else(|| {
            AudioError::Io(format!(
                "audio file not found: {file} (asset root {})",
                self.asset_root.display()
            ))
        })?;
        decode_file(&path)
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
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

fn build_stream(
    device: &cpal::Device,
    config: &StreamConfig,
    mixer: Arc<Mutex<Mixer>>,
    sample_format: SampleFormat,
) -> Result<Stream, String> {
    match sample_format {
        SampleFormat::F32 => build_generic::<f32>(device, *config, mixer),
        SampleFormat::I16 => build_generic::<i16>(device, *config, mixer),
        SampleFormat::U16 => build_generic::<u16>(device, *config, mixer),
        SampleFormat::I32 => build_generic::<i32>(device, *config, mixer),
        SampleFormat::U32 => build_generic::<u32>(device, *config, mixer),
        SampleFormat::I8 => build_generic::<i8>(device, *config, mixer),
        SampleFormat::U8 => build_generic::<u8>(device, *config, mixer),
        SampleFormat::F64 => build_generic::<f64>(device, *config, mixer),
        other => Err(format!("unsupported output sample format: {other}")),
    }
}

fn build_generic<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mixer: Arc<Mutex<Mixer>>,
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
            |err: cpal::Error| eprintln!("[wolf-audio] stream error: {err}"),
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
}
