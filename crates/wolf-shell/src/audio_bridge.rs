//! Audio bridge connecting `wolf_game::Game` sound commands and volume settings
//! to `wolf_audio::Engine` with `overlays > loose files > media.pak` resolution.
//!
//! `wolf_format::media_pack::MediaPack` holds a host-agnostic `!Send` `PackSource`,
//! while `wolf_audio::AudioLoader` requires `Send + Sync`. To stay 100% safe under
//! `#![deny(unsafe_code)]` without reparsing the pack index per sound, an opened
//! `media.pak` lives on a single lightweight reader thread driven over `mpsc` and
//! joined cleanly when [`AudioBridge`] drops.

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};

use wolf_audio::{AudioError, AudioLoader, Engine};
use wolf_format::media_pack::MediaPack;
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

struct PackReadRequest {
    key: String,
    reply: mpsc::SyncSender<Result<Vec<u8>, AudioError>>,
}

/// Spawns a single reader thread owning an opened [`MediaPack`] and returns a
/// thread-safe [`AudioLoader`] paired with its worker handle.
///
/// Returns `None` if `pak_path` does not exist or fails to open (logging a single
/// diagnostic line on failure so loose files and overlays keep working).
fn open_media_pak_loader(pak_path: PathBuf) -> Option<(AudioLoader, JoinHandle<()>)> {
    if !pak_path.is_file() {
        return None;
    }

    let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    let (req_tx, req_rx) = mpsc::channel::<PackReadRequest>();
    let display_path = pak_path.clone();

    let handle = thread::Builder::new()
        .name("wolf-audio-pack".to_owned())
        .spawn(move || {
            let pack = match MediaPack::open(&pak_path) {
                Ok(pack) => {
                    let _ = init_tx.send(Ok(()));
                    pack
                }
                Err(err) => {
                    let _ = init_tx.send(Err(err.to_string()));
                    return;
                }
            };

            while let Ok(req) = req_rx.recv() {
                let normalized = req.key.trim_start_matches("./");
                let result = match pack.read(normalized) {
                    Ok(Some(bytes)) => Ok(bytes),
                    Ok(None) => Err(AudioError::Io(format!(
                        "audio entry not found in media.pak: {}",
                        req.key
                    ))),
                    Err(err) => Err(AudioError::Io(format!(
                        "media.pak read failed for {}: {err}",
                        req.key
                    ))),
                };
                let _ = req.reply.send(result);
            }
        })
        .ok()?;

    match init_rx.recv() {
        Ok(Ok(())) => {
            let sender = Mutex::new(req_tx);
            let loader: AudioLoader = Arc::new(move |key: &str| {
                let (reply_tx, reply_rx) = mpsc::sync_channel(1);
                let send_ok = sender
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .send(PackReadRequest {
                        key: key.to_owned(),
                        reply: reply_tx,
                    })
                    .is_ok();
                if !send_ok {
                    return Err(AudioError::Io(
                        "media.pak audio reader thread is stopped".to_owned(),
                    ));
                }
                reply_rx.recv().map_err(|_| {
                    AudioError::Io("media.pak audio reader thread disconnected".to_owned())
                })?
            });
            Some((loader, handle))
        }
        Ok(Err(err)) => {
            eprintln!(
                "[wolf-shell] cannot open audio media pack {}: {err}",
                display_path.display()
            );
            let _ = handle.join();
            None
        }
        Err(_) => {
            let _ = handle.join();
            None
        }
    }
}

/// Host audio bridge owning the live or null [`Engine`] and volume sync state.
pub struct AudioBridge {
    engine: Option<Engine>,
    pack_worker: Option<JoinHandle<()>>,
    last_bgm_vol: i32,
    last_se_vol: i32,
    prewarmed: bool,
}

impl Drop for AudioBridge {
    fn drop(&mut self) {
        // Release the engine (and its AudioLoader channel sender) before joining
        // the pack reader thread so its recv loop exits promptly and closes the file.
        self.engine = None;
        if let Some(handle) = self.pack_worker.take() {
            let _ = handle.join();
        }
    }
}

impl AudioBridge {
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
            return Self {
                engine: None,
                pack_worker: None,
                last_bgm_vol: -1,
                last_se_vol: -1,
                prewarmed: false,
            };
        }

        let resolved_pak = media_pak.or_else(|| {
            let candidate = data_root.join("media.pak");
            candidate.is_file().then_some(candidate)
        });

        let (engine, pack_worker) = match resolved_pak.and_then(open_media_pak_loader) {
            Some((loader, handle)) => (
                Engine::with_loader(data_root, overlays.to_vec(), loader),
                Some(handle),
            ),
            None => (Engine::with_overlays(data_root, overlays.to_vec()), None),
        };

        Self {
            engine: Some(engine),
            pack_worker,
            last_bgm_vol: -1,
            last_se_vol: -1,
            prewarmed: false,
        }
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

    /// Drains queued [`SoundCmd`] entries into the audio engine and polls device recovery.
    pub fn drain_sound_commands(&mut self, sounds: &mut Vec<SoundCmd>) {
        let Some(engine) = self.engine.as_mut() else {
            sounds.clear();
            return;
        };
        for cmd in sounds.drain(..) {
            engine.apply_sound_cmd(&cmd);
        }
        if engine.needs_recovery() {
            let _ = engine.poll_recovery();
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
    pub fn pause(&mut self) {
        if let Some(engine) = self.engine.as_mut() {
            engine.pause();
        }
    }

    /// Resumes audio playback from the exact paused position.
    pub fn resume(&mut self) {
        if let Some(engine) = self.engine.as_mut() {
            engine.resume();
        }
    }

    /// Returns `true` when the engine is enabled and currently paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.engine.as_ref().is_some_and(Engine::is_paused)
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
    use std::path::Path;
    use std::sync::Arc;

    use wolf_audio::{AudioError, AudioLoader};
    use wolf_format::media_pack::{CompressionPolicy, MediaPackWriter};
    use wolf_vm::{SoundAction, SoundChannel, SoundCmd};

    use super::{open_media_pak_loader, AudioBridge};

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
}
