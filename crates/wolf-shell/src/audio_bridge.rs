//! Audio bridge connecting `wolf_game::Game` sound commands and volume settings
//! to `wolf_audio::Engine` with `overlays > loose files > media.pak` resolution.
//!
//! An opened `media.pak` lives on a single lightweight reader thread driven over
//! `mpsc` and joined cleanly when [`AudioBridge`] drops, isolating blocking pack
//! I/O from `wolf_audio::AudioLoader` callers without reparsing the pack index
//! per sound.

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};

use wolf_audio::{AudioError, AudioLoader, AudioOutputBackend, Engine};
use wolf_format::media_pack::{MediaPack, MediaPackError, PackSource};
use wolf_game::Game;
use wolf_vm::SoundCmd;

/// Upper bound of WOLF's 0..=120 volume scale (`wolf_game::settings::VOLUME_MAX`).
const VOLUME_MAX_PERCENT: i32 = 120;

/// High-frequency UI sound effects prewarmed into the SE LRU cache once per session.
pub const PREWARM_UI_SE_FILES: &[&str] = &[
    "SE/decision9.mp3",
    "SE/[System]Cancel02_panop.ogg",
    "SE/cancel1_b_.mp3",
    "SE/[System]Cursor01_default.ogg",
    "SE/[System]Cursor03_panop.ogg",
    "SE/[System]Cursor06_default.ogg",
    "SE/decision6.mp3",
];

enum PackCommand {
    Read {
        key: String,
        reply: mpsc::SyncSender<Result<Vec<u8>, AudioError>>,
    },
    Shutdown,
}

struct PackWorkerHandle {
    sender: Arc<Mutex<Option<mpsc::Sender<PackCommand>>>>,
    handle: Option<JoinHandle<()>>,
}

impl PackWorkerHandle {
    /// Signals `"wolf-audio-pack"` to exit, drops the channel sender, and joins the thread.
    ///
    /// Explicit shutdown prevents deadlock even if an external `AudioLoader` clone outlives
    /// the bridge.
    fn shutdown_and_join(&mut self) {
        if let Some(tx) = self
            .sender
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            let _ = tx.send(PackCommand::Shutdown);
            drop(tx);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }

    #[cfg(test)]
    fn join(mut self) -> thread::Result<()> {
        if let Some(tx) = self
            .sender
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            let _ = tx.send(PackCommand::Shutdown);
            drop(tx);
        }
        if let Some(handle) = self.handle.take() {
            handle.join()
        } else {
            Ok(())
        }
    }
}

/// Spawns a single `"wolf-audio-pack"` worker thread owning an opened [`MediaPack`]
/// and returns a thread-safe [`AudioLoader`] paired with its worker handle.
///
/// Returns `None` if opening the pack fails (logging a single diagnostic line on
/// failure so loose files and overlays keep working).
fn spawn_media_pack_loader<F>(
    display_label: String,
    open_pack: F,
) -> Option<(AudioLoader, PackWorkerHandle)>
where
    F: FnOnce() -> Result<MediaPack, MediaPackError> + Send + 'static,
{
    let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    let (req_tx, req_rx) = mpsc::channel::<PackCommand>();

    let handle = thread::Builder::new()
        .name("wolf-audio-pack".to_owned())
        .spawn(move || {
            let pack = match open_pack() {
                Ok(pack) => {
                    let _ = init_tx.send(Ok(()));
                    pack
                }
                Err(err) => {
                    let _ = init_tx.send(Err(err.to_string()));
                    return;
                }
            };

            while let Ok(cmd) = req_rx.recv() {
                match cmd {
                    PackCommand::Read { key, reply } => {
                        let normalized = key.trim_start_matches("./");
                        let result = match pack.read(normalized) {
                            Ok(Some(bytes)) => Ok(bytes),
                            Ok(None) => Err(AudioError::Io(format!(
                                "audio entry not found in media.pak: {key}"
                            ))),
                            Err(err) => Err(AudioError::Io(format!(
                                "media.pak read failed for {key}: {err}"
                            ))),
                        };
                        let _ = reply.send(result);
                    }
                    PackCommand::Shutdown => break,
                }
            }
        })
        .ok()?;

    match init_rx.recv() {
        Ok(Ok(())) => {
            let sender = Arc::new(Mutex::new(Some(req_tx)));
            let loader_sender = Arc::clone(&sender);
            let loader: AudioLoader = Arc::new(move |key: &str| {
                let (reply_tx, reply_rx) = mpsc::sync_channel(1);
                let send_ok = loader_sender
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .as_ref()
                    .is_some_and(|tx| {
                        tx.send(PackCommand::Read {
                            key: key.to_owned(),
                            reply: reply_tx,
                        })
                        .is_ok()
                    });
                if !send_ok {
                    return Err(AudioError::Io(
                        "media.pak audio reader thread is stopped".to_owned(),
                    ));
                }
                reply_rx.recv().map_err(|_| {
                    AudioError::Io("media.pak audio reader thread disconnected".to_owned())
                })?
            });
            Some((
                loader,
                PackWorkerHandle {
                    sender,
                    handle: Some(handle),
                },
            ))
        }
        Ok(Err(err)) => {
            eprintln!("[wolf-shell] cannot open audio media pack {display_label}: {err}");
            let _ = handle.join();
            None
        }
        Err(_) => {
            let _ = handle.join();
            None
        }
    }
}

/// Spawns a single reader thread owning an opened filesystem [`MediaPack`] and returns
/// a thread-safe [`AudioLoader`] paired with its worker handle.
///
/// Returns `None` if `pak_path` does not exist or fails to open.
fn open_media_pak_loader(pak_path: PathBuf) -> Option<(AudioLoader, PackWorkerHandle)> {
    if !pak_path.is_file() {
        return None;
    }
    let label = pak_path.display().to_string();
    spawn_media_pack_loader(label, move || MediaPack::open(&pak_path))
}

/// Spawns a single reader thread owning a [`MediaPack`] opened from a caller-provided
/// [`PackSource`] (e.g. an Android APK `OffsetReadPackSource<File>`).
fn open_pack_source_loader(
    name: String,
    source: Box<dyn PackSource + Send>,
) -> Option<(AudioLoader, PackWorkerHandle)> {
    let label = name.clone();
    spawn_media_pack_loader(label, move || {
        let source: Box<dyn PackSource> = source;
        MediaPack::open_source(&name, source)
    })
}

/// Host audio bridge owning the live or null [`Engine`] and volume sync state.
pub struct AudioBridge {
    engine: Option<Engine>,
    pack_worker: Option<PackWorkerHandle>,
    last_bgm_vol: i32,
    last_se_vol: i32,
    prewarmed: bool,
    last_ducked: bool,
    duck_cache_valid: bool,
    recovery_exhausted: bool,
    last_paused: bool,
}

impl Drop for AudioBridge {
    fn drop(&mut self) {
        // Explicitly stop all playing tracks and cancel streaming decoders before
        // tearing down the engine and shutting down the pack reader thread.
        self.stop_all();
        self.engine = None;
        if let Some(mut worker) = self.pack_worker.take() {
            worker.shutdown_and_join();
        }
    }
}

impl AudioBridge {
    fn disabled() -> Self {
        Self {
            engine: None,
            pack_worker: None,
            last_bgm_vol: -1,
            last_se_vol: -1,
            prewarmed: false,
            last_ducked: false,
            duck_cache_valid: true,
            recovery_exhausted: false,
            last_paused: false,
        }
    }

    fn from_loader_opt(
        data_root: &Path,
        overlays: &[PathBuf],
        loader_opt: Option<(AudioLoader, PackWorkerHandle)>,
        backend: Option<Arc<dyn AudioOutputBackend>>,
    ) -> Self {
        let (engine, pack_worker) = match (loader_opt, backend) {
            (Some((loader, handle)), Some(backend)) => (
                Engine::with_backend(data_root, overlays.to_vec(), Some(loader), backend),
                Some(handle),
            ),
            (None, Some(backend)) => (
                Engine::with_backend(data_root, overlays.to_vec(), None, backend),
                None,
            ),
            (Some((loader, handle)), None) => (
                Engine::with_loader(data_root, overlays.to_vec(), loader),
                Some(handle),
            ),
            (None, None) => (Engine::with_overlays(data_root, overlays.to_vec()), None),
        };

        Self {
            engine: Some(engine),
            pack_worker,
            last_bgm_vol: -1,
            last_se_vol: -1,
            prewarmed: false,
            last_ducked: false,
            duck_cache_valid: true,
            recovery_exhausted: false,
            last_paused: false,
        }
    }

    /// Creates a new audio bridge.
    ///
    /// * When `enabled` is `false`, returns a disabled silent bridge (`engine: None`).
    /// * Otherwise opens `media_pak` (or auto-probes `<data_root>/media.pak` when
    ///   `media_pak` is `None`) as a byte-source fallback loader so lookup follows
    ///   `overlays > loose files > media.pak`.
    #[must_use]
    pub fn new(
        enabled: bool,
        data_root: &Path,
        overlays: &[PathBuf],
        media_pak: Option<PathBuf>,
    ) -> Self {
        if !enabled {
            return Self::disabled();
        }

        let resolved_pak = media_pak.or_else(|| {
            let candidate = data_root.join("media.pak");
            candidate.is_file().then_some(candidate)
        });

        Self::from_loader_opt(
            data_root,
            overlays,
            resolved_pak.and_then(open_media_pak_loader),
            None,
        )
    }

    /// Creates a new audio bridge backed by a caller-provided [`PackSource`] (for
    /// example an Android zero-copy `OffsetReadPackSource<File>` pointing directly
    /// at an uncompressed `media.pak` entry inside the APK).
    ///
    /// * When `enabled` is `false`, behaves identically to [`Self::new(false, ...)`].
    /// * When `pack_source` is `Some((name, source))`, opens `MediaPack::open_source`
    ///   inside the dedicated `"wolf-audio-pack"` worker thread so lookup follows
    ///   `overlays > loose files > pack_source` without copying the pack.
    /// * When `pack_source` is `None`, falls back to auto-probing `<data_root>/media.pak`.
    #[must_use]
    pub fn new_with_pack_source(
        enabled: bool,
        data_root: &Path,
        overlays: &[PathBuf],
        pack_source: Option<(String, Box<dyn PackSource + Send>)>,
    ) -> Self {
        Self::new_with_pack_source_and_backend(enabled, data_root, overlays, pack_source, None)
    }

    /// Creates a new audio bridge backed by an optional [`PackSource`] and an optional
    /// host-supplied [`AudioOutputBackend`] (for example a platform OHAudio bridge).
    ///
    /// When `backend` is `None`, selects the default platform audio backend (identical to
    /// [`Self::new_with_pack_source`]).
    #[must_use]
    pub fn new_with_pack_source_and_backend(
        enabled: bool,
        data_root: &Path,
        overlays: &[PathBuf],
        pack_source: Option<(String, Box<dyn PackSource + Send>)>,
        backend: Option<Arc<dyn AudioOutputBackend>>,
    ) -> Self {
        if !enabled {
            return Self::disabled();
        }

        let loader_opt = match pack_source {
            Some((name, source)) => open_pack_source_loader(name, source),
            None => {
                let candidate = data_root.join("media.pak");
                candidate
                    .is_file()
                    .then_some(candidate)
                    .and_then(open_media_pak_loader)
            }
        };

        Self::from_loader_opt(data_root, overlays, loader_opt, backend)
    }

    /// Creates a silent null-backend bridge backed by `loader`, for deterministic
    /// offline tests and headless runs.
    #[must_use]
    pub fn null_with_loader(loader: AudioLoader) -> Self {
        Self {
            engine: Some(Engine::null_with_loader(48_000, 2, loader)),
            pack_worker: None,
            last_bgm_vol: -1,
            last_se_vol: -1,
            prewarmed: false,
            last_ducked: false,
            duck_cache_valid: true,
            recovery_exhausted: false,
            last_paused: false,
        }
    }

    /// Borrows the underlying audio engine, if enabled.
    #[must_use]
    pub fn engine(&self) -> Option<&Engine> {
        self.engine.as_ref()
    }

    /// Mutably borrows the underlying audio engine, if enabled.
    pub fn engine_mut(&mut self) -> Option<&mut Engine> {
        self.engine.as_mut()
    }

    /// Last synced `(bgm_percent, se_percent)`, or `(-1, -1)` before the first sync.
    #[must_use]
    pub const fn last_volumes(&self) -> (i32, i32) {
        (self.last_bgm_vol, self.last_se_vol)
    }

    /// Applies BGM and SE master volume percentages (`0..=120`) to the mixer only
    /// when a value changed since the previous sync.
    pub fn sync_volumes(&mut self, bgm_percent: i32, se_percent: i32) {
        let bgm = bgm_percent.clamp(0, VOLUME_MAX_PERCENT);
        let se = se_percent.clamp(0, VOLUME_MAX_PERCENT);
        let Some(engine) = self.engine.as_mut() else {
            self.last_bgm_vol = bgm;
            self.last_se_vol = se;
            return;
        };
        if bgm != self.last_bgm_vol {
            engine.set_bgm_volume(bgm as f32 / 100.0);
            self.last_bgm_vol = bgm;
        }
        if se != self.last_se_vol {
            engine.set_se_volume(se as f32 / 100.0);
            self.last_se_vol = se;
        }
    }

    /// Syncs master volumes from `game`, drains `game.sounds` into the audio engine,
    /// and attempts stream recovery when the output device reported an error.
    pub fn pump_game_sounds(&mut self, game: &mut Game) {
        let bgm_vol = game.bgm_volume() as i32;
        let se_vol = game.se_volume() as i32;
        self.sync_volumes(bgm_vol, se_vol);
        self.drain_sound_commands(&mut game.sounds);
    }

    /// Drains queued [`SoundCmd`] entries into the audio engine, drops retired voices off
    /// the real-time thread, and polls device recovery.
    pub fn drain_sound_commands(&mut self, sounds: &mut Vec<SoundCmd>) {
        let Some(engine) = self.engine.as_mut() else {
            sounds.clear();
            return;
        };
        for cmd in sounds.drain(..) {
            engine.apply_sound_cmd(&cmd);
        }
        engine.drain_retired_voices();
        if !engine.is_paused() && engine.needs_recovery() {
            if engine.poll_recovery() {
                self.invalidate_stream_cache();
                self.recovery_exhausted = false;
            } else if !engine.needs_recovery() && engine.is_silent() {
                self.recovery_exhausted = true;
            }
        }
    }

    pub fn take_recovery_exhausted(&mut self) -> bool {
        std::mem::take(&mut self.recovery_exhausted)
    }

    /// Clears cached volume, pause, and ducking state so subsequent sync calls replay
    /// current values cleanly onto a newly rebuilt output stream.
    pub fn invalidate_stream_cache(&mut self) {
        self.last_bgm_vol = -1;
        self.last_se_vol = -1;
        self.last_paused = false;
        self.last_ducked = false;
        self.duck_cache_valid = false;
    }

    /// Requests an output stream rebuild on the underlying engine and clears cached
    /// volume, pause, and ducking state so current values replay cleanly afterward.
    pub fn request_stream_rebuild(&mut self) {
        self.invalidate_stream_cache();
        if let Some(engine) = self.engine.as_mut() {
            // Repeated route notifications must not reset the engine's retry budget.
            if !engine.needs_recovery() {
                engine.request_stream_rebuild();
            }
        }
    }

    /// Immediately stops BGM, BGS, and all SE voices and advances streaming cancellation
    /// generations. Used by hot-reload paths (e.g. save transfer) without depending on
    /// queued `Game` sound commands.
    pub fn stop_all(&mut self) {
        if let Some(engine) = self.engine.as_mut() {
            engine.stop_bgm(0);
            engine.stop_bgs(0);
            engine.stop_all_se();
            engine.drain_retired_voices();
        }
    }

    /// Decodes high-frequency UI sound effects into the SE LRU cache once per session.
    pub fn prewarm_common_se(&mut self) {
        if self.prewarmed {
            return;
        }
        self.prewarmed = true;
        if let Some(engine) = self.engine.as_mut() {
            let _ = engine.prewarm_se(PREWARM_UI_SE_FILES);
        }
    }

    /// Pauses audio playback and freezes mixer cursors/envelopes.
    ///
    /// Returns immediately without locking the mixer when already paused.
    pub fn pause(&mut self) {
        if self.last_paused {
            return;
        }
        self.last_paused = true;
        if let Some(engine) = self.engine.as_mut() {
            engine.pause();
        }
    }

    /// Resumes audio playback from the exact paused position.
    ///
    /// Returns immediately without locking the mixer when already running.
    pub fn resume(&mut self) {
        // The mixer survives stream replacement, including its paused cursor.
        if !self.last_paused && !self.is_paused() {
            return;
        }
        self.last_paused = false;
        if let Some(engine) = self.engine.as_mut() {
            engine.resume();
        }
    }

    /// Returns `true` when the engine is enabled and currently paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.engine.as_ref().is_some_and(Engine::is_paused)
    }

    /// Enables or disables master audio focus ducking.
    ///
    /// Returns immediately without locking the mixer when `ducked` matches the cached state.
    /// Tracks the ducking state even when audio is disabled (`engine: None`) and forwards
    /// changes to [`Engine::set_ducked`] whenever an engine is present.
    pub fn set_ducked(&mut self, ducked: bool) {
        if self.duck_cache_valid && self.last_ducked == ducked {
            return;
        }
        self.duck_cache_valid = true;
        self.last_ducked = ducked;
        if let Some(engine) = self.engine.as_ref() {
            engine.set_ducked(ducked);
        }
    }

    /// Returns `true` when master audio focus ducking is currently active.
    #[must_use]
    pub const fn is_ducked(&self) -> bool {
        self.last_ducked
    }

    /// Current `(entries, bytes)` occupancy of the SE LRU cache, or `(0, 0)` when disabled.
    #[must_use]
    pub fn se_cache_stats(&self) -> (usize, usize) {
        self.engine.as_ref().map_or((0, 0), Engine::se_cache_stats)
    }

    /// Returns `true` when audio is disabled or running on the silent null backend.
    #[must_use]
    pub fn is_silent(&self) -> bool {
        self.engine.as_ref().is_none_or(Engine::is_silent)
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use wolf_audio::{AudioError, AudioLoader};
    use wolf_format::media_pack::{CompressionPolicy, MediaPackWriter};
    use wolf_vm::{SoundAction, SoundChannel, SoundCmd};

    use crate::android_staging::OffsetReadPackSource;

    use super::{open_media_pak_loader, AudioBridge};

    fn unique_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wolf_shell_audio_{label}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// Synthesizes a minimal valid 48 kHz mono 16-bit PCM WAV buffer with constant amplitude.
    fn constant_pcm_wav(sample_i16: i16, frames: u32) -> Vec<u8> {
        let data_bytes = frames * 2;
        let riff_size = 36 + data_bytes;
        let mut out = Vec::with_capacity(44 + data_bytes as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_size.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&1u16.to_le_bytes()); // mono
        out.extend_from_slice(&48_000u32.to_le_bytes());
        out.extend_from_slice(&(48_000u32 * 2).to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes()); // block align
        out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_bytes.to_le_bytes());
        for _ in 0..frames {
            out.extend_from_slice(&sample_i16.to_le_bytes());
        }
        out
    }

    fn memory_wav_loader(wav: Vec<u8>) -> AudioLoader {
        Arc::new(move |key: &str| {
            if key.ends_with(".wav") {
                Ok(wav.clone())
            } else {
                Err(AudioError::Io(format!("not found: {key}")))
            }
        })
    }

    #[test]
    fn disabled_bridge_is_silent_and_drains_commands() {
        let mut bridge = AudioBridge::new(false, Path::new("."), &[], None);
        assert!(bridge.is_silent());
        assert!(!bridge.is_paused());
        assert_eq!(bridge.se_cache_stats(), (0, 0));

        bridge.sync_volumes(80, 60);
        assert_eq!(bridge.last_volumes(), (80, 60));

        let mut cmds = vec![SoundCmd {
            channel: SoundChannel::Se,
            action: SoundAction::Play,
            file: "SE/test.wav".to_owned(),
            volume: 100,
            frames: 0,
            pitch: 100,
        }];
        bridge.drain_sound_commands(&mut cmds);
        assert!(cmds.is_empty());
        bridge.pause();
        assert!(!bridge.is_paused());
    }

    #[test]
    fn null_with_loader_drains_commands_and_populates_se_cache() {
        let wav = constant_pcm_wav(16_384, 256);
        let mut bridge = AudioBridge::null_with_loader(memory_wav_loader(wav));
        assert!(bridge.is_silent());

        let mut cmds = vec![
            SoundCmd {
                channel: SoundChannel::Bgm,
                action: SoundAction::Play,
                file: "BGM/theme.wav".to_owned(),
                volume: 100,
                frames: 0,
                pitch: 100,
            },
            SoundCmd {
                channel: SoundChannel::Se,
                action: SoundAction::Play,
                file: "SE/click.wav".to_owned(),
                volume: 100,
                frames: 0,
                pitch: 100,
            },
        ];
        bridge.drain_sound_commands(&mut cmds);
        assert!(cmds.is_empty());
        assert_eq!(bridge.se_cache_stats().0, 1);
        assert!(bridge.se_cache_stats().1 > 0);
        assert!(bridge.engine().expect("engine").bgm_playing());
        assert_eq!(bridge.engine().expect("engine").se_count(), 1);

        let rendered = bridge.engine().expect("engine").render_offline(32);
        assert!(rendered.iter().any(|&s| s.abs() > 0.01));

        let mut stops = vec![
            SoundCmd {
                channel: SoundChannel::Bgm,
                action: SoundAction::Stop,
                file: String::new(),
                volume: 0,
                frames: 0,
                pitch: 100,
            },
            SoundCmd {
                channel: SoundChannel::Se,
                action: SoundAction::Stop,
                file: String::new(),
                volume: 0,
                frames: 0,
                pitch: 100,
            },
        ];
        bridge.drain_sound_commands(&mut stops);
        assert!(stops.is_empty());
        assert!(!bridge.engine().expect("engine").bgm_playing());
        assert_eq!(bridge.engine().expect("engine").se_count(), 0);
    }

    #[test]
    fn volume_sync_clamps_and_mutes_output() {
        let wav = constant_pcm_wav(16_384, 512);
        let mut bridge = AudioBridge::null_with_loader(memory_wav_loader(wav));

        let mut cmds = vec![SoundCmd {
            channel: SoundChannel::Se,
            action: SoundAction::Play,
            file: "SE/ping.wav".to_owned(),
            volume: 100,
            frames: 0,
            pitch: 100,
        }];
        bridge.drain_sound_commands(&mut cmds);

        bridge.sync_volumes(150, -5);
        assert_eq!(bridge.last_volumes(), (120, 0));
        let muted = bridge.engine().expect("engine").render_offline(16);
        assert!(muted.iter().all(|&s| s == 0.0));

        bridge.sync_volumes(100, 100);
        assert_eq!(bridge.last_volumes(), (100, 100));
        let audible = bridge.engine().expect("engine").render_offline(16);
        assert!(audible.iter().any(|&s| s.abs() > 0.1));
    }

    #[test]
    fn pause_and_resume_freeze_and_restore_playback() {
        let wav = constant_pcm_wav(16_384, 512);
        let mut bridge = AudioBridge::null_with_loader(memory_wav_loader(wav));
        let mut cmds = vec![SoundCmd {
            channel: SoundChannel::Se,
            action: SoundAction::Play,
            file: "SE/hold.wav".to_owned(),
            volume: 100,
            frames: 0,
            pitch: 100,
        }];
        bridge.drain_sound_commands(&mut cmds);

        assert!(!bridge.is_paused());
        bridge.pause();
        assert!(bridge.is_paused());
        let paused_samples = bridge.engine().expect("engine").render_offline(16);
        assert!(paused_samples.iter().all(|&s| s == 0.0));

        bridge.resume();
        assert!(!bridge.is_paused());
        let resumed_samples = bridge.engine().expect("engine").render_offline(16);
        assert!(resumed_samples.iter().any(|&s| s.abs() > 0.1));
    }

    #[test]
    fn media_pak_loader_reads_packed_audio_and_joins_cleanly() {
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-scratch/wolf-shell-audio-pack")
            .join(std::process::id().to_string());
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(&scratch).expect("create scratch dir");

        let wav = constant_pcm_wav(8_192, 64);
        let src_wav = scratch.join("packed.wav");
        std::fs::write(&src_wav, &wav).expect("write source wav");
        let pak_path = scratch.join("media.pak");

        let mut writer = MediaPackWriter::new();
        writer.set_compression(CompressionPolicy::Store);
        writer
            .add_file("SE/packed.wav", &src_wav)
            .expect("add wav to pack");
        writer.write(&pak_path).expect("write media.pak");

        let (loader, handle) = open_media_pak_loader(pak_path).expect("open media.pak loader");
        let loaded = loader("SE/packed.wav").expect("read packed wav");
        assert_eq!(loaded, wav);
        assert!(loader("SE/missing.wav").is_err());

        drop(loader);
        handle.join().expect("reader thread exits cleanly");
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn new_with_pack_source_offset_reader_honors_precedence_and_joins_on_drop() {
        let dir = unique_temp_dir("offset_pack_source");
        let staging = dir.join("staging");
        let data_root = dir.join("Data");
        let overlay = dir.join("Overlay");
        fs::create_dir_all(&staging).expect("create staging dir");
        fs::create_dir_all(data_root.join("SE")).expect("create data SE dir");
        fs::create_dir_all(overlay.join("SE")).expect("create overlay SE dir");

        // Distinct frame counts distinguish pack (300) vs loose (200) vs overlay (100)
        // via decoded PCM byte sizes in `se_cache_stats()`.
        let pack_wav = constant_pcm_wav(4_096, 300);
        let loose_wav = constant_pcm_wav(8_192, 200);
        let overlay_wav = constant_pcm_wav(12_288, 100);

        let src_pack = staging.join("pack_src.wav");
        fs::write(&src_pack, &pack_wav).expect("write pack source wav");

        let raw_pak = dir.join("raw.pak");
        let mut writer = MediaPackWriter::new();
        writer.set_compression(CompressionPolicy::Store);
        writer
            .add_file("SE/pack_only.wav", &src_pack)
            .expect("add pack_only");
        writer
            .add_file("SE/loose_wins.wav", &src_pack)
            .expect("add loose_wins");
        writer
            .add_file("SE/overlay_wins.wav", &src_pack)
            .expect("add overlay_wins");
        writer.write(&raw_pak).expect("write raw media.pak");

        let pak_bytes = fs::read(&raw_pak).expect("read raw media.pak");
        let pak_len = pak_bytes.len() as u64;
        let base_offset: u64 = 4096;

        // Embed `media.pak` at a non-zero offset inside a simulated APK container.
        let container_path = dir.join("simulated.apk");
        {
            let mut container = File::create(&container_path).expect("create container");
            container
                .write_all(&vec![0x5Au8; base_offset as usize])
                .expect("write prefix padding");
            container.write_all(&pak_bytes).expect("write pak payload");
            container
                .write_all(&[0xA5u8; 256])
                .expect("write suffix padding");
            container.sync_all().expect("sync container");
        }

        // Loose files and overlay overrides.
        fs::write(data_root.join("SE").join("loose_wins.wav"), &loose_wav)
            .expect("write loose_wins");
        fs::write(data_root.join("SE").join("overlay_wins.wav"), &loose_wav)
            .expect("write loose overlay_wins");
        fs::write(overlay.join("SE").join("overlay_wins.wav"), &overlay_wav)
            .expect("write overlay overlay_wins");

        // Disabled mode must behave identically to `AudioBridge::new(false, ...)`.
        let disabled_file = File::open(&container_path).expect("open container for disabled");
        let disabled_src =
            OffsetReadPackSource::checked(disabled_file, base_offset, pak_len).expect("checked");
        let disabled = AudioBridge::new_with_pack_source(
            false,
            &data_root,
            std::slice::from_ref(&overlay),
            Some(("apk://assets/media.pak".to_owned(), Box::new(disabled_src))),
        );
        assert!(disabled.engine().is_none());
        assert!(disabled.pack_worker.is_none());
        assert!(disabled.is_silent());
        drop(disabled);

        // Live pack source mode.
        let file = File::open(&container_path).expect("open container");
        let source = OffsetReadPackSource::checked(file, base_offset, pak_len)
            .expect("checked offset source");
        let mut bridge = AudioBridge::new_with_pack_source(
            true,
            &data_root,
            &[overlay],
            Some(("apk://assets/media.pak".to_owned(), Box::new(source))),
        );
        assert!(bridge.pack_worker.is_some());
        bridge.pause();
        bridge.sync_volumes(0, 0);

        let engine = bridge.engine_mut().expect("audio engine");
        let f32_bytes = std::mem::size_of::<f32>();

        assert_eq!(engine.prewarm_se(&["SE/pack_only.wav"]), 1);
        assert_eq!(engine.se_cache_stats(), (1, 300 * f32_bytes));

        assert_eq!(engine.prewarm_se(&["SE/loose_wins.wav"]), 1);
        assert_eq!(engine.se_cache_stats(), (2, (300 + 200) * f32_bytes));

        assert_eq!(engine.prewarm_se(&["SE/overlay_wins.wav"]), 1);
        assert_eq!(engine.se_cache_stats(), (3, (300 + 200 + 100) * f32_bytes));

        assert_eq!(engine.prewarm_se(&["SE/nonexistent.wav"]), 0);
        assert_eq!(engine.se_cache_stats(), (3, (300 + 200 + 100) * f32_bytes));

        // Dropping the bridge must join the worker thread and release the container file handle.
        drop(bridge);
        fs::remove_file(&container_path).expect("container file must be closed after Drop");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_pack_source_degrades_gracefully_and_preserves_loose_and_overlays() {
        let dir = unique_temp_dir("corrupt_pack_source");
        let data_root = dir.join("Data");
        let overlay = dir.join("Overlay");
        fs::create_dir_all(data_root.join("SE")).expect("create data SE dir");
        fs::create_dir_all(overlay.join("SE")).expect("create overlay SE dir");

        let corrupt_path = dir.join("corrupt.pak");
        let garbage = b"not-a-valid-wolf-media-pack-header-at-all";
        fs::write(&corrupt_path, garbage).expect("write corrupt file");

        let loose_wav = constant_pcm_wav(4_096, 128);
        let overlay_wav = constant_pcm_wav(8_192, 64);
        fs::write(data_root.join("SE").join("loose.wav"), &loose_wav).expect("write loose wav");
        fs::write(data_root.join("SE").join("override.wav"), &loose_wav)
            .expect("write loose override wav");
        fs::write(overlay.join("SE").join("override.wav"), &overlay_wav)
            .expect("write overlay override wav");

        let corrupt_file = File::open(&corrupt_path).expect("open corrupt file");
        let corrupt_source = OffsetReadPackSource::new(corrupt_file, 0, garbage.len() as u64);

        let mut bridge = AudioBridge::new_with_pack_source(
            true,
            &data_root,
            &[overlay],
            Some((
                "apk://assets/corrupt.pak".to_owned(),
                Box::new(corrupt_source),
            )),
        );
        // Invalid pack source joins its worker and degrades to loose + overlay resolution.
        assert!(bridge.pack_worker.is_none());
        bridge.pause();
        bridge.sync_volumes(0, 0);

        // Corrupt file handle is already released even while the bridge is alive.
        fs::remove_file(&corrupt_path).expect("corrupt pack file must already be closed");

        let engine = bridge.engine_mut().expect("audio engine");
        let f32_bytes = std::mem::size_of::<f32>();
        assert_eq!(engine.prewarm_se(&["SE/loose.wav"]), 1);
        assert_eq!(engine.se_cache_stats(), (1, 128 * f32_bytes));
        assert_eq!(engine.prewarm_se(&["SE/override.wav"]), 1);
        assert_eq!(engine.se_cache_stats(), (2, (128 + 64) * f32_bytes));

        drop(bridge);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_with_pack_source_none_auto_probes_data_root_media_pak() {
        let dir = unique_temp_dir("auto_probe_pak");
        let data_root = dir.join("Data");
        fs::create_dir_all(&data_root).expect("create data dir");

        let wav = constant_pcm_wav(6_000, 96);
        let src_wav = dir.join("auto.wav");
        fs::write(&src_wav, &wav).expect("write wav");
        let pak_path = data_root.join("media.pak");

        let mut writer = MediaPackWriter::new();
        writer.set_compression(CompressionPolicy::Store);
        writer
            .add_file("SE/auto.wav", &src_wav)
            .expect("add auto wav");
        writer.write(&pak_path).expect("write data_root media.pak");

        let mut bridge = AudioBridge::new_with_pack_source(true, &data_root, &[], None);
        assert!(bridge.pack_worker.is_some());
        bridge.pause();
        bridge.sync_volumes(0, 0);

        let engine = bridge.engine_mut().expect("audio engine");
        assert_eq!(engine.prewarm_se(&["SE/auto.wav"]), 1);
        assert_eq!(
            engine.se_cache_stats(),
            (1, 96 * std::mem::size_of::<f32>())
        );

        drop(bridge);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn disabled_bridge_tracks_ducked_state() {
        let mut bridge = AudioBridge::new(false, Path::new("."), &[], None);
        assert!(!bridge.is_ducked());
        bridge.set_ducked(true);
        assert!(bridge.is_ducked());
        bridge.set_ducked(false);
        assert!(!bridge.is_ducked());
    }

    #[test]
    fn null_bridge_forwards_ducking_to_mixer_output() {
        let wav = constant_pcm_wav(16_384, 512);
        let mut bridge = AudioBridge::null_with_loader(memory_wav_loader(wav));
        let mut cmds = vec![SoundCmd {
            channel: SoundChannel::Bgm,
            action: SoundAction::Play,
            file: "BGM/duck_test.wav".to_owned(),
            volume: 100,
            frames: 0,
            pitch: 100,
        }];
        bridge.drain_sound_commands(&mut cmds);

        let full = bridge.engine().expect("engine").render_offline(32);
        let full_amp = full[full.len() - 1];
        assert!(full_amp > 0.45);

        bridge.set_ducked(true);
        assert!(bridge.is_ducked());
        assert!(bridge.engine().expect("engine").is_ducked());
        let ducked = bridge.engine().expect("engine").render_offline(2000);
        let ducked_amp = ducked[ducked.len() - 1];
        assert!(
            (ducked_amp - full_amp * wolf_audio::mixer::DUCK_GAIN).abs() < 1e-3,
            "expected ~{}, got {ducked_amp}",
            full_amp * wolf_audio::mixer::DUCK_GAIN
        );

        bridge.set_ducked(false);
        assert!(!bridge.is_ducked());
        assert!(!bridge.engine().expect("engine").is_ducked());
        let restored = bridge.engine().expect("engine").render_offline(2000);
        let restored_amp = restored[restored.len() - 1];
        assert!(
            (restored_amp - full_amp).abs() < 1e-3,
            "expected ~{full_amp}, got {restored_amp}"
        );
    }

    #[test]
    fn stop_all_stops_bgm_bgs_and_se_and_advances_generation() {
        let wav = constant_pcm_wav(16_384, 512);
        let mut bridge = AudioBridge::null_with_loader(memory_wav_loader(wav));
        let mut cmds = vec![
            SoundCmd {
                channel: SoundChannel::Bgm,
                action: SoundAction::Play,
                file: "BGM/theme.wav".to_owned(),
                volume: 100,
                frames: 0,
                pitch: 100,
            },
            SoundCmd {
                channel: SoundChannel::Bgs,
                action: SoundAction::Play,
                file: "BGS/rain.wav".to_owned(),
                volume: 100,
                frames: 0,
                pitch: 100,
            },
            SoundCmd {
                channel: SoundChannel::Se,
                action: SoundAction::Play,
                file: "SE/click.wav".to_owned(),
                volume: 100,
                frames: 0,
                pitch: 100,
            },
        ];
        bridge.drain_sound_commands(&mut cmds);
        let gen_before = bridge
            .engine()
            .expect("engine")
            .bgm_stream_generation()
            .expect("bgm generation");
        assert!(bridge.engine().expect("engine").bgm_playing());
        assert!(bridge.engine().expect("engine").bgs_playing());
        assert_eq!(bridge.engine().expect("engine").se_count(), 1);

        bridge.stop_all();
        assert!(!bridge.engine().expect("engine").bgm_playing());
        assert!(!bridge.engine().expect("engine").bgs_playing());
        assert_eq!(bridge.engine().expect("engine").se_count(), 0);
        let silent = bridge.engine().expect("engine").render_offline(16);
        assert!(silent.iter().all(|&s| s == 0.0));

        // Replaying the same BGM after stop_all starts a new stream with a higher generation.
        let mut replay = vec![SoundCmd {
            channel: SoundChannel::Bgm,
            action: SoundAction::Play,
            file: "BGM/theme.wav".to_owned(),
            volume: 100,
            frames: 0,
            pitch: 100,
        }];
        bridge.drain_sound_commands(&mut replay);
        let gen_after = bridge
            .engine()
            .expect("engine")
            .bgm_stream_generation()
            .expect("replayed bgm generation");
        assert!(gen_after > gen_before);
    }

    #[test]
    fn redundant_pause_resume_and_set_ducked_calls_short_circuit_cleanly() {
        let wav = constant_pcm_wav(16_384, 512);
        let mut bridge = AudioBridge::null_with_loader(memory_wav_loader(wav));

        // Initial redundant resume/unduck are no-ops.
        bridge.resume();
        bridge.set_ducked(false);
        assert!(!bridge.is_paused());
        assert!(!bridge.is_ducked());

        // Repeated pause / duck keep state consistent.
        bridge.pause();
        bridge.pause();
        assert!(bridge.is_paused());
        bridge.set_ducked(true);
        bridge.set_ducked(true);
        assert!(bridge.is_ducked());
        assert!(bridge.engine().expect("engine").is_ducked());

        // Transitioning back clears both states.
        bridge.resume();
        bridge.resume();
        assert!(!bridge.is_paused());
        bridge.set_ducked(false);
        bridge.set_ducked(false);
        assert!(!bridge.is_ducked());
        assert!(!bridge.engine().expect("engine").is_ducked());
    }

    #[test]
    fn drain_sound_commands_treats_silent_none_mp3_as_bgm_stop_without_loading() {
        let wav = constant_pcm_wav(16_384, 512);
        let load_calls = Arc::new(AtomicU64::new(0));
        let calls_clone = Arc::clone(&load_calls);
        let loader: AudioLoader = Arc::new(move |key: &str| {
            calls_clone.fetch_add(1, Ordering::SeqCst);
            if key.ends_with(".wav") {
                Ok(wav.clone())
            } else {
                Err(AudioError::Io(format!("unexpected load: {key}")))
            }
        });

        let mut bridge = AudioBridge::null_with_loader(loader);
        let mut play = vec![SoundCmd {
            channel: SoundChannel::Bgm,
            action: SoundAction::Play,
            file: "BGM/theme.wav".to_owned(),
            volume: 100,
            frames: 0,
            pitch: 100,
        }];
        bridge.drain_sound_commands(&mut play);
        assert!(bridge.engine().expect("engine").bgm_playing());
        assert_eq!(load_calls.load(Ordering::SeqCst), 1);

        let mut placeholder = vec![SoundCmd {
            channel: SoundChannel::Bgm,
            action: SoundAction::Play,
            file: "BGM/none.mp3".to_owned(),
            volume: 0,
            frames: 0,
            pitch: 100,
        }];
        bridge.drain_sound_commands(&mut placeholder);
        assert!(!bridge.engine().expect("engine").bgm_playing());
        assert_eq!(
            load_calls.load(Ordering::SeqCst),
            1,
            "BGM/none.mp3 at volume 0 must not invoke the pack loader"
        );
    }

    #[test]
    fn pack_worker_shutdown_joins_even_while_loader_clone_is_alive() {
        let dir = unique_temp_dir("explicit_shutdown");
        let wav = constant_pcm_wav(8_192, 64);
        let src_wav = dir.join("packed.wav");
        fs::write(&src_wav, &wav).expect("write wav");
        let pak_path = dir.join("media.pak");

        let mut writer = MediaPackWriter::new();
        writer.set_compression(CompressionPolicy::Store);
        writer.add_file("SE/packed.wav", &src_wav).expect("add wav");
        writer.write(&pak_path).expect("write pak");

        let (loader, mut worker) = open_media_pak_loader(pak_path).expect("open loader");
        assert_eq!(loader("SE/packed.wav").expect("read before shutdown"), wav);

        // Shut down and join BEFORE dropping `loader` — must not deadlock.
        worker.shutdown_and_join();
        assert!(
            loader("SE/packed.wav").is_err(),
            "stale loader must fail cleanly after worker shutdown"
        );
        drop(loader);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn request_stream_rebuild_and_invalidate_clear_cached_state() {
        let wav = constant_pcm_wav(16_384, 256);
        let mut bridge = AudioBridge::null_with_loader(memory_wav_loader(wav));
        bridge.sync_volumes(75, 40);
        bridge.pause();
        bridge.set_ducked(true);
        assert_eq!(bridge.last_volumes(), (75, 40));
        assert!(bridge.is_paused());
        assert!(bridge.is_ducked());

        bridge.request_stream_rebuild();
        assert_eq!(bridge.last_volumes(), (-1, -1));
        assert!(!bridge.last_paused);
        assert!(!bridge.is_ducked());
        assert!(bridge.engine().expect("engine").needs_recovery());

        // Subsequent sync calls must replay the values onto the engine even when unchanged.
        bridge.sync_volumes(75, 40);
        assert_eq!(bridge.last_volumes(), (75, 40));
        bridge.set_ducked(true);
        assert!(bridge.is_ducked());
        bridge.resume();
        assert!(!bridge.last_paused);
    }

    #[test]
    fn new_with_pack_source_and_backend_opens_stream_loads_pack_and_renders() {
        use std::sync::atomic::AtomicBool;
        use std::sync::Mutex;
        use wolf_audio::{AudioOutputBackend, AudioOutputStream, Mixer};

        struct RecordingStream {
            paused: Arc<AtomicBool>,
        }

        impl AudioOutputStream for RecordingStream {
            fn pause(&self) -> Result<(), String> {
                self.paused.store(true, Ordering::SeqCst);
                Ok(())
            }

            fn play(&self) -> Result<(), String> {
                self.paused.store(false, Ordering::SeqCst);
                Ok(())
            }
        }

        struct RecordingBackend {
            open_calls: Arc<AtomicU64>,
            stream_paused: Arc<AtomicBool>,
            captured_mixer: Arc<Mutex<Option<Arc<Mutex<Mixer>>>>>,
        }

        impl AudioOutputBackend for RecordingBackend {
            fn open(
                &self,
                mixer: &Arc<Mutex<Mixer>>,
                _error_flag: Arc<AtomicBool>,
                _error_count: Arc<AtomicU64>,
                paused: bool,
            ) -> Result<(Box<dyn AudioOutputStream>, u32, u16), String> {
                self.open_calls.fetch_add(1, Ordering::SeqCst);
                self.stream_paused.store(paused, Ordering::SeqCst);
                mixer
                    .lock()
                    .expect("mixer lock")
                    .set_output_format(48_000, 2);
                *self.captured_mixer.lock().expect("captured mixer lock") = Some(Arc::clone(mixer));
                Ok((
                    Box::new(RecordingStream {
                        paused: Arc::clone(&self.stream_paused),
                    }),
                    48_000,
                    2,
                ))
            }
        }

        let dir = unique_temp_dir("custom_backend_pack");
        let data_root = dir.join("Data");
        fs::create_dir_all(&data_root).expect("create data root");

        let wav = constant_pcm_wav(16_384, 256);
        let src_wav = dir.join("backend_test.wav");
        fs::write(&src_wav, &wav).expect("write source wav");
        let pak_path = dir.join("media.pak");

        let mut writer = MediaPackWriter::new();
        writer.set_compression(CompressionPolicy::Store);
        writer
            .add_file("SE/backend_test.wav", &src_wav)
            .expect("add wav to pack");
        writer.write(&pak_path).expect("write media.pak");

        let pak_len = fs::metadata(&pak_path).expect("pak metadata").len();
        let pak_file = File::open(&pak_path).expect("open media.pak");
        let pack_source =
            OffsetReadPackSource::checked(pak_file, 0, pak_len).expect("checked offset source");

        let open_calls = Arc::new(AtomicU64::new(0));
        let stream_paused = Arc::new(AtomicBool::new(false));
        let captured_mixer = Arc::new(Mutex::new(None));
        let backend: Arc<dyn AudioOutputBackend> = Arc::new(RecordingBackend {
            open_calls: Arc::clone(&open_calls),
            stream_paused: Arc::clone(&stream_paused),
            captured_mixer: Arc::clone(&captured_mixer),
        });

        let mut bridge = AudioBridge::new_with_pack_source_and_backend(
            true,
            &data_root,
            &[],
            Some(("ohos://rawfile/media.pak".to_owned(), Box::new(pack_source))),
            Some(backend),
        );

        assert_eq!(open_calls.load(Ordering::SeqCst), 1);
        assert!(!bridge.is_silent());
        assert!(bridge.pack_worker.is_some());

        let mut cmds = vec![SoundCmd {
            channel: SoundChannel::Se,
            action: SoundAction::Play,
            file: "SE/backend_test.wav".to_owned(),
            volume: 100,
            frames: 0,
            pitch: 100,
        }];
        bridge.drain_sound_commands(&mut cmds);
        assert!(cmds.is_empty());
        assert_eq!(bridge.se_cache_stats().0, 1);

        let mixer = captured_mixer
            .lock()
            .expect("captured mixer lock")
            .clone()
            .expect("backend captured mixer");
        let samples = mixer.lock().expect("mixer lock").render(32);
        assert!(samples.iter().any(|&s| s.abs() > 0.1));

        drop(bridge);
        fs::remove_file(&pak_path).expect("pack file closed after Drop");
        let _ = fs::remove_dir_all(&dir);
    }
}
