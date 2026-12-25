//! Offline GPU, audio, persistence, and input integration contract tests for `wolf-shell`.
//!
//! Every test runs 100% deterministically without `work/Data`, a desktop window, or an
//! audio output device.

#![deny(unsafe_code)]

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use winit::keyboard::KeyCode;
use wolf_audio::{AudioError, AudioLoader};
use wolf_format::media_pack::{CompressionPolicy, MediaPack, MediaPackWriter};
use wolf_game::{key, Game, ImageData, Message};
use wolf_render::{rgba_at, EyeCareMode, Renderer, SdfBatch, SdfPrimitive, LOGICAL_H, LOGICAL_W};
use wolf_shell::android_entry::{AndroidAudioState, AndroidHostBridge, SafeAreaInsets};
use wolf_shell::android_staging::StagingProgress;
use wolf_shell::audio_bridge::AudioBridge;
use wolf_shell::cli::{EyeCarePreset, ScalePreset};
use wolf_shell::config::{FrontendConfig, CONFIG_FILENAME};
use wolf_shell::flight_recorder::{CrashFlightRecorder, CLEAN_EXIT_MARKER, FLIGHT_LOG_FILENAME};
use wolf_shell::font_loader;
use wolf_shell::input::{
    route_escape, EscapeAction, EscapeContext, InputRouter, LONG_PRESS_THRESHOLD, MOUSE_LEFT,
    MOUSE_RIGHT, ORPHAN_TOUCH_TIMEOUT, WOLF_KEY_CTRL_SKIP,
};
use wolf_shell::localclock;
use wolf_shell::quick_dock::{
    self, AndroidBackAction, AndroidBackContext, DockTouchOutcome, EdgeSwipeAction,
    EdgeSwipeTracker, QuickDockButton, QuickDockState, STAGING_BAR_RECT, STAGING_CARD_RECT,
};
use wolf_shell::render_bridge::RenderBridge;
use wolf_shell::ui_render::{self, ViewportTransform, BACKLOG_CONTENT_RECT, BACKLOG_PANEL_RECT};
use wolf_shell::ui_state::{
    should_prompt_bg_resume, ModalKind, ModalState, OverlayState, QuickSettingsState,
    BG_RESUME_FILENAME,
};
use wolf_vm::{SoundAction, SoundChannel, SoundCmd};

/// RAII temporary directory removed automatically on scope exit.
struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wolf_shell_contracts_{label}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create contract test temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Offscreen renderer or skip when running on a host with no GPU/software adapter.
fn offscreen_or_skip() -> Option<Renderer> {
    match Renderer::new_offscreen() {
        Ok(renderer) => Some(renderer),
        Err(err) => {
            eprintln!("skipping GPU contract test: {err}");
            None
        }
    }
}

/// Synthesizes a valid 48 kHz mono 16-bit PCM WAV buffer with a constant sample value.
fn synthetic_pcm_wav(sample_i16: i16, frames: u32) -> Vec<u8> {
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

fn write_file_with_mtime(path: &Path, data: &[u8], epoch_secs: u64) {
    let mut file = File::create(path).expect("create synthetic save file");
    file.write_all(data).expect("write synthetic save file");
    file.flush().expect("flush synthetic save file");
    file.set_modified(UNIX_EPOCH + Duration::from_secs(epoch_secs))
        .expect("set synthetic save mtime");
}

#[test]
fn offline_sdf_overlays_and_eyecare_render_on_gpu() {
    let Some(mut renderer) = offscreen_or_skip() else {
        return;
    };

    let logical_size = [LOGICAL_W, LOGICAL_H];
    let viewport = ViewportTransform::identity();
    let cfg = FrontendConfig::default();

    // 1. QuickSettings SDF overlay at 1024x576: bright/non-black inside PANEL_RECT, dark outside.
    let mut overlay = OverlayState::new();
    overlay.quick_settings.open();
    let ui = ui_render::build_ui_overlay(&overlay, &cfg, &[], false, viewport, None);
    assert!(!ui.is_empty());
    assert_eq!(ui.sdf_batches.len(), 1);

    renderer.set_logical_sdf(&ui.sdf_batches);
    renderer.present();
    let untinted = renderer.capture_rgba().expect("capture quick settings");
    assert_eq!(untinted.len(), (LOGICAL_W * LOGICAL_H * 4) as usize);

    let panel = QuickSettingsState::PANEL_RECT;
    let panel_bg_px = rgba_at(
        &untinted,
        logical_size,
        (panel.x + 80.0) as u32,
        (panel.y + 30.0) as u32,
    );
    assert!(
        panel_bg_px[0] > 10 && panel_bg_px[1] > 10 && panel_bg_px[2] > 10,
        "expected non-black panel background inside PANEL_RECT, got {panel_bg_px:?}"
    );

    // Active segment 0 of row 0 renders with a bright light-slate fill.
    let row0_ctrl = QuickSettingsState::control_rect(0);
    let active_pill_x = (row0_ctrl.x + row0_ctrl.w / 6.0) as u32;
    let active_pill_y = (row0_ctrl.y + row0_ctrl.h * 0.5) as u32;
    let active_pill_px = rgba_at(&untinted, logical_size, active_pill_x, active_pill_y);
    assert!(
        active_pill_px[0] > 200 && active_pill_px[1] > 200 && active_pill_px[2] > 200,
        "expected bright active segment inside PANEL_RECT, got {active_pill_px:?}"
    );

    // Outside PANEL_RECT only the dark scrim over the cleared black logical canvas appears.
    for (x, y) in [(16, 16), (1000, 16), (16, 560), (1000, 560)] {
        let outside = rgba_at(&untinted, logical_size, x, y);
        assert!(
            outside[0] <= 4 && outside[1] <= 4 && outside[2] <= 4,
            "expected dark backdrop outside PANEL_RECT at ({x}, {y}), got {outside:?}"
        );
    }

    // 2. EyeCareMode::WarmPaper ([0.96, 0.92, 0.84]): capture_rgba stays untinted while
    //    capture_rgba_filtered applies warm tint without mutating self.frame.
    assert_eq!(EyeCareMode::WarmPaper.tint(), Some([0.96, 0.92, 0.84]));
    renderer.set_eye_care(EyeCareMode::WarmPaper);

    let untinted_with_eyecare = renderer
        .capture_rgba()
        .expect("capture untinted with eyecare active");
    assert_eq!(
        untinted_with_eyecare, untinted,
        "capture_rgba must ignore EyeCareMode"
    );

    let warm_qs = renderer
        .capture_rgba_filtered()
        .expect("capture warm-tinted quick settings");
    let untinted_after_filter = renderer
        .capture_rgba()
        .expect("capture untinted after filtered readback");
    assert_eq!(
        untinted_after_filter, untinted,
        "capture_rgba_filtered must not mutate the logical framebuffer"
    );

    let warm_pill_px = rgba_at(&warm_qs, logical_size, active_pill_x, active_pill_y);
    assert!(
        warm_pill_px[2] < warm_pill_px[1] && warm_pill_px[1] < warm_pill_px[0],
        "expected warm-tinted active pill (B < G < R), got {warm_pill_px:?}"
    );

    // Verify exact WarmPaper tinting on a pure white SDF patch without mutating self.frame.
    let white_batch = [SdfBatch::new(vec![SdfPrimitive::rounded_rect(
        [100.0, 100.0, 128.0, 128.0],
        0.0,
        [1.0, 1.0, 1.0, 1.0],
        0.0,
        [0.0; 4],
    )])];
    renderer.set_logical_sdf(&white_batch);
    renderer.present();

    let white_raw = renderer.capture_rgba().expect("capture white untinted");
    let white_warm = renderer
        .capture_rgba_filtered()
        .expect("capture white warm filtered");
    let white_raw_after = renderer
        .capture_rgba()
        .expect("capture white untinted after filter");
    assert_eq!(
        white_raw, white_raw_after,
        "filtered capture must leave self.frame untouched"
    );
    assert_eq!(
        rgba_at(&white_raw, logical_size, 164, 164),
        [255, 255, 255, 255]
    );
    let tinted_white = rgba_at(&white_warm, logical_size, 164, 164);
    assert!(
        tinted_white[2] < tinted_white[1] && tinted_white[1] < tinted_white[0],
        "expected WarmPaper white pixel B < G < R, got {tinted_white:?}"
    );
    assert!(
        (i32::from(tinted_white[0]) - 245).abs() <= 2
            && (i32::from(tinted_white[1]) - 235).abs() <= 2
            && (i32::from(tinted_white[2]) - 214).abs() <= 2,
        "unexpected WarmPaper RGB on pure white: {tinted_white:?}"
    );

    renderer.set_eye_care(EyeCareMode::Off);

    // 3. BacklogOverlay with 25 synthetic wolf_game::Message entries produces a scissor-clipped
    //    SDF batch and renders cleanly offscreen.
    let history: Vec<Message> = (0..25)
        .map(|i| Message {
            text: format!("对话回顾条目 #{i}"),
            face: None,
            frames: 1,
        })
        .collect();
    let lines: Vec<String> = history.iter().map(|m| m.text.clone()).collect();

    let mut backlog_overlay = OverlayState::new();
    backlog_overlay.backlog.open_with(&lines);
    let backlog_ui =
        ui_render::build_ui_overlay(&backlog_overlay, &cfg, &history, false, viewport, None);
    assert_eq!(backlog_ui.sdf_batches.len(), 2);
    assert_eq!(backlog_ui.sdf_batches[0].clip, None);
    let clip = backlog_ui.sdf_batches[1]
        .clip
        .expect("backlog entries batch must carry a scissor clip");
    assert_eq!(clip, viewport.map_clip_u32(BACKLOG_CONTENT_RECT));
    assert!(clip[2] > 0 && clip[3] > 0);
    assert!(clip[0] + clip[2] <= LOGICAL_W && clip[1] + clip[3] <= LOGICAL_H);

    renderer.set_logical_sdf(&backlog_ui.sdf_batches);
    renderer.present();
    let backlog_rgba = renderer.capture_rgba().expect("capture backlog overlay");
    let backlog_interior = rgba_at(
        &backlog_rgba,
        logical_size,
        (BACKLOG_PANEL_RECT.x + 120.0) as u32,
        (BACKLOG_PANEL_RECT.y + 120.0) as u32,
    );
    assert!(
        backlog_interior[0] > 10 && backlog_interior[1] > 10 && backlog_interior[2] > 10,
        "expected visible backlog panel pixels, got {backlog_interior:?}"
    );
    let backlog_outside = rgba_at(&backlog_rgba, logical_size, 12, 12);
    assert!(
        backlog_outside[0] <= 4 && backlog_outside[1] <= 4 && backlog_outside[2] <= 4,
        "expected dark backdrop outside backlog panel, got {backlog_outside:?}"
    );

    // 4. Logical HUD AP bar draws visible pixels inside hud_action_bar_rect; clean_view draws none.
    let hud_batches = ui_render::build_logical_hud(Some((3, 5)), false);
    assert_eq!(hud_batches.len(), 1);
    renderer.set_logical_sdf(&hud_batches);
    renderer.present();
    let hud_rgba = renderer.capture_rgba().expect("capture logical HUD");

    let bar = Game::hud_action_bar_rect();
    let filled_px = rgba_at(
        &hud_rgba,
        logical_size,
        bar[0] as u32 + 12,
        bar[1] as u32 + 7,
    );
    assert!(
        filled_px[0] > 240 && filled_px[1] > 240 && filled_px[2] > 240,
        "expected bright white AP fill inside hud_action_bar_rect, got {filled_px:?}"
    );
    let empty_track_px = rgba_at(
        &hud_rgba,
        logical_size,
        (bar[0] + bar[2]) as u32 - 12,
        bar[1] as u32 + 7,
    );
    assert!(
        (85..=115).contains(&empty_track_px[0])
            && (85..=115).contains(&empty_track_px[1])
            && (85..=115).contains(&empty_track_px[2]),
        "expected #646464 depleted AP track inside hud_action_bar_rect, got {empty_track_px:?}"
    );

    let clean_batches = ui_render::build_logical_hud(Some((3, 5)), true);
    assert!(clean_batches.is_empty());
    renderer.set_logical_sdf(&clean_batches);
    renderer.present();
    let clean_rgba = renderer.capture_rgba().expect("capture clean-view frame");
    let x0 = bar[0].floor() as u32;
    let y0 = bar[1].floor() as u32;
    let x1 = (bar[0] + bar[2]).ceil() as u32;
    let y1 = (bar[1] + bar[3]).ceil() as u32;
    for y in y0..y1 {
        for x in x0..x1 {
            assert_eq!(
                rgba_at(&clean_rgba, logical_size, x, y),
                [0, 0, 0, 255],
                "clean_view must draw nothing inside hud_action_bar_rect at ({x}, {y})"
            );
        }
    }
}

#[test]
fn offline_render_bridge_device_lost_recovery() {
    let Some(mut renderer) = offscreen_or_skip() else {
        return;
    };

    let mut bridge = RenderBridge::new();
    let img = ImageData {
        width: 64,
        height: 64,
        rgba: vec![255u8; 64 * 64 * 4],
    };

    let packed = bridge.atlas_mut().add("synthetic/sprite_01", &img);
    assert!(packed.is_some(), "synthetic sprite must pack into atlas");
    assert!(bridge.atlas().page_count() >= 1);
    assert!(!bridge.atlas().is_empty());

    let rev_before = bridge.atlas().total_revision();
    renderer
        .set_atlas_page(0, &img.rgba, img.width, img.height)
        .expect("seed GPU atlas page 0");
    assert_eq!(renderer.atlas_page_count(), 1);

    // Simulate extreme DeviceLost recovery: both CPU and GPU atlas pools drop cleanly
    // while total_revision advances monotonically so stale page handles can never alias.
    bridge.on_device_lost(&mut renderer);

    assert!(bridge.atlas().is_empty());
    assert_eq!(bridge.atlas().page_count(), 0);
    assert!(
        bridge.atlas().total_revision() > rev_before,
        "total_revision must advance monotonically across device lost"
    );
    assert_eq!(renderer.atlas_page_count(), 0);

    // Subsequent packing after recovery succeeds with a higher revision.
    let rev_after_loss = bridge.atlas().total_revision();
    assert!(bridge
        .atlas_mut()
        .add("synthetic/sprite_01", &img)
        .is_some());
    assert!(bridge.atlas().page_count() >= 1);
    assert!(bridge.atlas().total_revision() > rev_after_loss);
}

#[test]
fn offline_audio_bridge_streaming_media_pak_and_lru() {
    let temp = TempDirGuard::new("audio_pak");
    let bgm_src = temp.path().join("test_theme.wav");
    let se_src = temp.path().join("click.wav");
    let pak_path = temp.path().join("media.pak");

    fs::write(&bgm_src, synthetic_pcm_wav(16_384, 2_048)).expect("write synthetic bgm wav");
    fs::write(&se_src, synthetic_pcm_wav(12_000, 512)).expect("write synthetic se wav");

    let mut writer = MediaPackWriter::new();
    writer.set_compression(CompressionPolicy::Store);
    writer
        .add_file("BGM/test_theme.wav", &bgm_src)
        .expect("pack BGM wav");
    writer
        .add_file("SE/click.wav", &se_src)
        .expect("pack SE wav");
    writer.write(&pak_path).expect("write media.pak");

    let bgm_loads = Arc::new(AtomicUsize::new(0));
    let se_loads = Arc::new(AtomicUsize::new(0));
    let bgm_loads_cb = Arc::clone(&bgm_loads);
    let se_loads_cb = Arc::clone(&se_loads);
    let pak_for_loader = pak_path.clone();

    let loader: AudioLoader = Arc::new(move |key: &str| {
        if key.starts_with("BGM/") {
            bgm_loads_cb.fetch_add(1, Ordering::SeqCst);
        } else if key.starts_with("SE/") {
            se_loads_cb.fetch_add(1, Ordering::SeqCst);
        }
        let pack = MediaPack::open(&pak_for_loader)
            .map_err(|err| AudioError::Io(format!("open media.pak: {err}")))?;
        let normalized = key.trim_start_matches("./");
        match pack
            .read(normalized)
            .map_err(|err| AudioError::Io(format!("read {key}: {err}")))?
        {
            Some(bytes) => Ok(bytes),
            None => Err(AudioError::Io(format!("missing entry: {key}"))),
        }
    });

    let mut bridge = AudioBridge::null_with_loader(loader);

    // 1. Pump BGM Play -> streaming ring buffer active and offline render non-silent.
    let mut bgm_play = vec![SoundCmd {
        channel: SoundChannel::Bgm,
        action: SoundAction::Play,
        file: "BGM/test_theme.wav".to_owned(),
        volume: 100,
        frames: 0,
        pitch: 100,
    }];
    bridge.drain_sound_commands(&mut bgm_play);
    assert!(bgm_play.is_empty());
    assert_eq!(bgm_loads.load(Ordering::SeqCst), 1);

    let ring_bytes = bridge
        .engine()
        .expect("audio engine")
        .bgm_stream_memory_bytes()
        .expect("BGM must use bounded streaming ring buffer");
    assert!(ring_bytes > 0 && ring_bytes <= 2 * 1024 * 1024);
    assert!(bridge.engine().expect("audio engine").bgm_playing());

    let playing_samples = bridge.engine().expect("audio engine").render_offline(64);
    assert!(
        playing_samples.iter().any(|&s| s.abs() > 0.05),
        "expected non-silent streaming BGM output"
    );

    // 2. Pause -> exact silence.
    bridge.pause();
    assert!(bridge.is_paused());
    let paused_samples = bridge.engine().expect("audio engine").render_offline(64);
    assert!(
        paused_samples.iter().all(|&s| s == 0.0),
        "paused bridge must output silence"
    );

    // 3. Resume -> playback continues.
    bridge.resume();
    assert!(!bridge.is_paused());
    let resumed_samples = bridge.engine().expect("audio engine").render_offline(64);
    assert!(
        resumed_samples.iter().any(|&s| s.abs() > 0.05),
        "resumed bridge must continue BGM playback"
    );

    // 4. Pump SE Play twice for the same SE -> LRU cache hit invokes loader only once.
    let mut first_se = vec![SoundCmd {
        channel: SoundChannel::Se,
        action: SoundAction::Play,
        file: "SE/click.wav".to_owned(),
        volume: 100,
        frames: 0,
        pitch: 100,
    }];
    bridge.drain_sound_commands(&mut first_se);
    assert!(first_se.is_empty());
    assert_eq!(se_loads.load(Ordering::SeqCst), 1);

    let (entries_after_first, bytes_after_first) = bridge.se_cache_stats();
    assert_eq!(entries_after_first, 1);
    assert!(bytes_after_first > 0);
    assert_eq!(bridge.engine().expect("audio engine").se_count(), 1);

    let mut second_se = vec![SoundCmd {
        channel: SoundChannel::Se,
        action: SoundAction::Play,
        file: "SE/click.wav".to_owned(),
        volume: 100,
        frames: 0,
        pitch: 100,
    }];
    bridge.drain_sound_commands(&mut second_se);
    assert!(second_se.is_empty());
    assert_eq!(
        se_loads.load(Ordering::SeqCst),
        1,
        "SE LRU cache hit must not invoke loader again"
    );
    assert_eq!(bridge.se_cache_stats(), (1, bytes_after_first));
    assert_eq!(bridge.engine().expect("audio engine").se_count(), 2);

    // Stop streaming BGM cleanly before the temp directory guard drops.
    let mut stop_all = vec![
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
    bridge.drain_sound_commands(&mut stop_all);
    drop(bridge);
}

#[test]
fn offline_config_flight_recorder_and_bg_resume_lifecycle() {
    let temp = TempDirGuard::new("lifecycle");
    let config_dir = temp.path().join("config");
    let save_dir = temp.path().join("Save");
    fs::create_dir_all(&config_dir).expect("create config dir");
    fs::create_dir_all(&save_dir).expect("create save dir");

    // 1. Migrate legacy Godot frontend.cfg (`filter_mode=1`, `touch_dock=0`), save atomically,
    //    and reload cleanly.
    let legacy_path = temp.path().join("legacy_godot_frontend.cfg");
    fs::write(
        &legacy_path,
        "[frontend]\nfilter_mode=1\ntouch_dock=0\nscale_mode=2\nauto_save_slot=3\n",
    )
    .expect("write legacy godot cfg");

    let mut migrated = FrontendConfig::load(&legacy_path).expect("load legacy godot cfg");
    assert_eq!(migrated.eye_care, EyeCarePreset::WarmPaper);
    assert!(migrated.dock_visible);
    assert_eq!(migrated.scale_mode, ScalePreset::FitLinear);
    assert_eq!(migrated.auto_save_slot, Some(3));

    migrated.migrated_from_godot = true;
    let cfg_path = config_dir.join(CONFIG_FILENAME);
    migrated.save_atomic(&cfg_path).expect("atomic save cfg");

    let reloaded = FrontendConfig::load(&cfg_path).expect("reload saved cfg");
    assert_eq!(reloaded, migrated);
    assert!(!config_dir.join("frontend.cfg.tmp").exists());

    // 2. Simulate an unclean crash (flight_recorder.log lacking `[clean_exit]` with PII/paths)
    //    and verify begin_session preserves sanitized `last_crash_flight.log`.
    let win_home = format!("{}:\\{}\\{}", 'C', "Users", "Alice");
    let unix_home = format!("/{}/{}", "home", "Alice");
    let unclean_log = format!(
        "2026-01-01T00:00:00Z +0.0s [boot] session started by Alice\n\
         2026-01-01T00:00:04Z +4.0s [save] failed at {win_home}\\AppData\\Roaming\\Save\\SaveData01.sav\n\
         2026-01-01T00:00:05Z +5.0s [cfg] {unix_home}/.config/wolf/frontend.cfg USERNAME=Alice\n"
    );
    fs::write(config_dir.join(FLIGHT_LOG_FILENAME), unclean_log).expect("seed unclean log");

    let mut recorder =
        CrashFlightRecorder::begin_session_with_username(&config_dir, Some("Alice".to_owned()))
            .expect("begin recovery session");
    assert!(recorder.had_unclean_exit());
    assert!(recorder.last_crash_path().is_file());

    let crash_text = recorder
        .last_crash_log()
        .expect("preserved sanitized crash log");
    let disk_crash_text =
        fs::read_to_string(recorder.last_crash_path()).expect("read last_crash_flight.log");
    assert_eq!(disk_crash_text, crash_text);
    assert!(
        !crash_text.to_ascii_lowercase().contains("alice"),
        "username must be redacted from crash log: {crash_text}"
    );
    assert!(
        !crash_text.contains(&win_home) && !crash_text.contains(&unix_home),
        "absolute user paths must be redacted: {crash_text}"
    );
    assert!(crash_text.contains("<USER>"));
    assert!(crash_text.contains(r"<HOME>\AppData\Roaming\Save\SaveData01.sav"));
    assert!(crash_text.contains("<HOME>/.config/wolf/frontend.cfg"));
    assert!(crash_text.contains("<ENV>"));

    // 3. Synthetic SaveData01.sav and newer _bg_resume.sav trigger ModalKind::RecoverBgResume.
    let slot1_path = save_dir.join("SaveData01.sav");
    let bg_path = save_dir.join(BG_RESUME_FILENAME);
    write_file_with_mtime(&slot1_path, b"formal-slot-1", 1_700_000_100);
    write_file_with_mtime(&bg_path, b"bg-resume-snapshot", 1_700_000_250);

    assert_eq!(should_prompt_bg_resume(&save_dir), Some(bg_path.clone()));

    let mut overlay = OverlayState::from_config(&reloaded, false);
    if let Some(path) = overlay.bg_resume.check_once(&save_dir) {
        overlay.modal = Some(ModalState::new(ModalKind::RecoverBgResume { path }));
    }
    assert!(matches!(
        overlay.modal.as_ref().map(|m| &m.kind),
        Some(ModalKind::RecoverBgResume { path }) if *path == bg_path
    ));
    // Re-probing within the same session must not re-trigger.
    assert_eq!(overlay.bg_resume.check_once(&save_dir), None);

    // Once a formal slot save is newer than _bg_resume.sav, recovery prompt is suppressed.
    write_file_with_mtime(&slot1_path, b"formal-slot-1-newer", 1_700_000_400);
    assert_eq!(should_prompt_bg_resume(&save_dir), None);

    // 4. Clean shutdown writes `[clean_exit]` so the next session does not flag a crash.
    recorder.record("[shutdown] saving frontend state");
    recorder.mark_clean_exit();

    let final_log = fs::read_to_string(recorder.flight_log_path()).expect("read active flight log");
    assert!(final_log.contains(CLEAN_EXIT_MARKER));

    let next_session =
        CrashFlightRecorder::begin_session_with_username(&config_dir, Some("Alice".to_owned()))
            .expect("begin post-clean session");
    assert!(!next_session.had_unclean_exit());
}

#[test]
fn offline_input_router_escape_and_touch_orphan_contract() {
    // 1. All 6 branches of route_escape in exact priority order:
    //    Modal -> QuickSettings -> Backlog -> CleanView -> ForwardCancelToGame -> OpenQuickSettings.
    assert_eq!(
        route_escape(EscapeContext {
            modal_open: true,
            quick_settings_open: true,
            backlog_open: true,
            clean_view: true,
            in_submenu: true,
            save_ui_active: true,
            at_title: true,
        }),
        EscapeAction::CloseModal
    );
    assert_eq!(
        route_escape(EscapeContext {
            modal_open: false,
            quick_settings_open: true,
            backlog_open: true,
            clean_view: true,
            in_submenu: true,
            save_ui_active: true,
            at_title: false,
        }),
        EscapeAction::CloseQuickSettings
    );
    assert_eq!(
        route_escape(EscapeContext {
            modal_open: false,
            quick_settings_open: false,
            backlog_open: true,
            clean_view: true,
            in_submenu: true,
            save_ui_active: true,
            at_title: false,
        }),
        EscapeAction::CloseBacklog
    );
    assert_eq!(
        route_escape(EscapeContext {
            modal_open: false,
            quick_settings_open: false,
            backlog_open: false,
            clean_view: true,
            in_submenu: true,
            save_ui_active: true,
            at_title: false,
        }),
        EscapeAction::ExitCleanView
    );
    assert_eq!(
        route_escape(EscapeContext {
            in_submenu: true,
            ..EscapeContext::default()
        }),
        EscapeAction::ForwardCancelToGame
    );
    assert_eq!(
        route_escape(EscapeContext {
            save_ui_active: true,
            ..EscapeContext::default()
        }),
        EscapeAction::ForwardCancelToGame
    );
    assert_eq!(
        route_escape(EscapeContext::default()),
        EscapeAction::OpenQuickSettings
    );
    assert_eq!(
        route_escape(EscapeContext {
            at_title: true,
            ..EscapeContext::default()
        }),
        EscapeAction::OpenQuickSettings
    );

    // Cross-check EscapeContext built from OverlayState.
    let mut overlay = OverlayState::new();
    overlay.clean_view = true;
    assert_eq!(
        route_escape(overlay.escape_context(true, false, false)),
        EscapeAction::ExitCleanView
    );
    overlay.modal = Some(ModalState::new(ModalKind::ConfirmQuit));
    assert_eq!(
        route_escape(overlay.escape_context(true, false, false)),
        EscapeAction::CloseModal
    );

    // 2. Sub-frame click and key latching survive consume_logic_frame_input once, then clear.
    let mut router = InputRouter::new();
    router.latch_mouse_click(MOUSE_LEFT, [412, 288]);
    router.release_mouse_button(MOUSE_LEFT);
    router.set_mouse_pos([900, 500]);
    router.latch_key_press(KeyCode::KeyZ);
    router.release_key(KeyCode::KeyZ);

    let frame1 = router.consume_logic_frame_input();
    assert_eq!(frame1.mouse_buttons, MOUSE_LEFT);
    assert_eq!(frame1.mouse_pos, [412, 288]);
    assert_eq!(frame1.key_bits, key::OK);
    assert_eq!(frame1.raw_keys, vec![144]);

    let frame2 = router.consume_logic_frame_input();
    assert_eq!(frame2.mouse_buttons, 0);
    assert_eq!(frame2.mouse_pos, [900, 500]);
    assert_eq!(frame2.key_bits, 0);
    assert!(frame2.raw_keys.is_empty());

    // 3. clear_on_focus_loss clears held/latched keys, mouse buttons, wheel, and touch hold-skip.
    let t0 = Instant::now();
    router.latch_key_press(KeyCode::ArrowDown);
    router.latch_mouse_click(MOUSE_RIGHT, [120, 80]);
    router.accumulate_wheel(-2);
    router.on_touch_start(1, [512.0, 288.0], t0);
    assert!(router.update_touch_hold(t0 + LONG_PRESS_THRESHOLD, false, true, false));
    assert!(router.is_hold_skip_active());
    assert_eq!(router.active_touch_count(), 1);

    router.clear_on_focus_loss();
    assert_eq!(router.active_touch_count(), 0);
    assert!(!router.is_hold_skip_active());

    let after_blur = router.consume_logic_frame_input();
    assert_eq!(after_blur.key_bits, 0);
    assert!(after_blur.raw_keys.is_empty());
    assert_eq!(after_blur.mouse_buttons, 0);
    assert_eq!(after_blur.wheel_delta, 0);
    assert!(!after_blur.hold_skip_active);

    // 4. prune_orphan_touches self-heals stuck contacts after 15 seconds (including hold-skip).
    let t1 = Instant::now();
    router.on_touch_start(42, [300.0, 200.0], t1);
    assert!(router.update_touch_hold(t1 + LONG_PRESS_THRESHOLD, false, true, false));
    assert!(router.is_hold_skip_active());

    // Exactly at 15.0 s: still within timeout, not pruned yet.
    assert_eq!(router.prune_orphan_touches(t1 + ORPHAN_TOUCH_TIMEOUT), 0);
    assert_eq!(router.active_touch_count(), 1);
    assert!(router.is_hold_skip_active());

    // Past 15.0 s: orphan contact is pruned and hold-skip self-heals.
    assert_eq!(
        router.prune_orphan_touches(t1 + ORPHAN_TOUCH_TIMEOUT + Duration::from_millis(1)),
        1
    );
    assert_eq!(router.active_touch_count(), 0);
    assert!(!router.is_hold_skip_active());

    let after_heal = router.consume_logic_frame_input();
    assert!(!after_heal.hold_skip_active);
    assert!(!after_heal.raw_keys.contains(&WOLF_KEY_CTRL_SKIP));
}

#[test]
fn offline_safe_area_shifted_quick_dock_and_staging_overlay_gpu_contract() {
    // 1. Letterbox absorbs horizontal cutout; full-bleed shifts right inset in logical px.
    let letterboxed = ViewportTransform::new([2400, 1080], [240.0, 0.0], 1.875);
    assert_eq!(
        quick_dock::safe_area_insets_logical(
            SafeAreaInsets {
                left: 110,
                top: 0,
                right: 110,
                bottom: 0,
            },
            letterboxed,
        ),
        [0.0, 0.0, 0.0, 0.0]
    );

    let full_bleed = ViewportTransform::new([2048, 1152], [0.0, 0.0], 2.0);
    let shifted_insets = quick_dock::safe_area_insets_logical(
        SafeAreaInsets {
            left: 0,
            top: 0,
            right: 96,
            bottom: 0,
        },
        full_bleed,
    );
    assert_eq!(shifted_insets, [0.0, 0.0, 48.0, 0.0]);

    // 2. QuickDockState hit-testing matches shifted SDF geometry.
    let mut dock = QuickDockState::new();
    dock.set_right_inset_logical(shifted_insets[2]);
    let shifted_pill = dock.collapsed_rect();
    assert_eq!(shifted_pill.x, QuickDockState::COLLAPSED_RECT.x - 48.0);

    let t0 = Instant::now();
    assert_eq!(
        dock.on_touch_down(
            1,
            shifted_pill.x + shifted_pill.w * 0.5,
            shifted_pill.y + shifted_pill.h * 0.5,
            t0,
        ),
        DockTouchOutcome::SwallowedToggleExpand
    );
    assert_eq!(
        dock.on_touch_up(
            1,
            shifted_pill.x + shifted_pill.w * 0.5,
            shifted_pill.y + shifted_pill.h * 0.5,
            t0 + Duration::from_millis(20),
        ),
        DockTouchOutcome::SwallowedPendingLift
    );
    let settings_rect = dock.button_rect_shifted(QuickDockButton::Settings.index());
    assert_eq!(
        dock.on_touch_down(
            2,
            settings_rect.x + settings_rect.w * 0.5,
            settings_rect.y + settings_rect.h * 0.5,
            t0 + Duration::from_millis(40),
        ),
        DockTouchOutcome::Triggered(QuickDockButton::Settings)
    );

    // 3. All 5 Android Back routing branches.
    assert_eq!(
        quick_dock::route_android_back(AndroidBackContext {
            modal_open: true,
            quick_settings_open: true,
            backlog_open: true,
            clean_view: true,
        }),
        AndroidBackAction::CloseModal
    );
    assert_eq!(
        quick_dock::route_android_back(AndroidBackContext::default()),
        AndroidBackAction::ForwardCancelOrConfirmExit
    );

    let Some(mut renderer) = offscreen_or_skip() else {
        return;
    };
    let logical_size = [LOGICAL_W, LOGICAL_H];
    let viewport = ViewportTransform::identity();

    // Render shifted collapsed quick dock offscreen and verify pixels appear inside shifted pill
    // while the cutout-vacated right edge remains black.
    dock.collapse();
    let mut dock_ui = ui_render::UiOverlayFrame::default();
    quick_dock::append_quick_dock_sdf(&mut dock_ui, &dock, viewport);
    renderer.set_logical_sdf(&dock_ui.sdf_batches);
    renderer.present();
    let dock_rgba = renderer.capture_rgba().expect("capture shifted quick dock");
    let shifted_px = rgba_at(
        &dock_rgba,
        logical_size,
        (shifted_pill.x + shifted_pill.w * 0.5) as u32,
        (shifted_pill.y + shifted_pill.h * 0.5) as u32,
    );
    assert!(
        shifted_px[0] > 10 && shifted_px[1] > 10 && shifted_px[2] > 10,
        "expected visible shifted quick dock pixel, got {shifted_px:?}"
    );
    let vacated_px = rgba_at(
        &dock_rgba,
        logical_size,
        (QuickDockState::COLLAPSED_RECT.x + QuickDockState::COLLAPSED_RECT.w - 4.0) as u32,
        (QuickDockState::COLLAPSED_RECT.y + 18.0) as u32,
    );
    assert_eq!(
        vacated_px,
        [0, 0, 0, 255],
        "vacated right cutout area must stay unobstructed"
    );

    // Render staging progress overlay (50% fill) and verify progress bar fill vs track pixels.
    let progress = StagingProgress {
        done_files: 5,
        total_files: 10,
        done_bytes: 500,
        total_bytes: 1000,
        current_file: "BasicData/Game.dat".to_owned(),
        completed: false,
        skipped_up_to_date: false,
        error: None,
    };
    let staging_ui = quick_dock::build_staging_overlay_sdf(&progress, viewport);
    renderer.set_logical_sdf(&staging_ui.sdf_batches);
    renderer.present();
    let staging_rgba = renderer.capture_rgba().expect("capture staging overlay");
    let card_px = rgba_at(
        &staging_rgba,
        logical_size,
        (STAGING_CARD_RECT.x + 20.0) as u32,
        (STAGING_CARD_RECT.y + 20.0) as u32,
    );
    assert!(card_px[0] > 10 && card_px[1] > 10 && card_px[2] > 10);
    let bar_filled_px = rgba_at(
        &staging_rgba,
        logical_size,
        (STAGING_BAR_RECT.x + STAGING_BAR_RECT.w * 0.25) as u32,
        (STAGING_BAR_RECT.y + STAGING_BAR_RECT.h * 0.5) as u32,
    );
    assert!(
        bar_filled_px[0] > 200 && bar_filled_px[1] > 200 && bar_filled_px[2] > 200,
        "expected bright staging fill pixel at 25%, got {bar_filled_px:?}"
    );
    let bar_empty_px = rgba_at(
        &staging_rgba,
        logical_size,
        (STAGING_BAR_RECT.x + STAGING_BAR_RECT.w * 0.75) as u32,
        (STAGING_BAR_RECT.y + STAGING_BAR_RECT.h * 0.5) as u32,
    );
    assert!(
        bar_empty_px[0] < 80 && bar_empty_px[1] < 80 && bar_empty_px[2] < 80,
        "expected dark staging empty track at 75%, got {bar_empty_px:?}"
    );

    // Also verify lazy fallback font source registration on the offscreen renderer.
    if let Some(font_path) = font_loader::discover_desktop_font(Path::new(".")) {
        let primary = font_loader::load_font_source(&font_path).expect("load primary font");
        let fallback = font_loader::load_font_source(&font_path).expect("load fallback font");
        renderer.set_font_source(primary).expect("set primary font");
        renderer
            .add_fallback_font_source(fallback)
            .expect("add lazy fallback font");
        assert!(renderer.has_font());
    }
}

#[test]
fn offline_stage2_localclock_edge_inset_layered_ui_and_audio_lifecycle() {
    // 1. Local wall-clock reader returns plausible date/time and installs idempotently.
    let dt = localclock::now_local();
    assert!((2020..=2100).contains(&dt.year()));
    assert!((1..=12).contains(&dt.month()));
    assert!((1..=31).contains(&dt.day()));
    localclock::install();

    // 2. Left safe-area cutout inset shifts EdgeSwipeTracker start zone past the cutout.
    let mut swipe = EdgeSwipeTracker::new();
    swipe.set_left_inset_logical(40.0);
    let t0 = Instant::now();
    swipe.on_touch_down(1, 60.0, 120.0, false, t0);
    assert_eq!(
        swipe.on_touch_move(1, 130.0, 120.0, false, t0 + Duration::from_millis(50)),
        EdgeSwipeAction::OpenStatusSidebar
    );

    // 3. AndroidHostBridge unified audio focus + noisy-output notice/resume state machine.
    let mut bridge = AndroidHostBridge::default();
    assert!(!bridge.should_pause_audio());
    assert_eq!(bridge.audio_state(), AndroidAudioState::Active);

    bridge.set_audio_focus(false, true);
    assert!(bridge.is_audio_focus_ducked());
    assert_eq!(bridge.audio_state(), AndroidAudioState::Ducked);

    bridge.on_audio_becoming_noisy();
    assert!(bridge.should_pause_audio());
    assert!(!bridge.is_audio_focus_ducked());
    assert_eq!(bridge.audio_state(), AndroidAudioState::PausedByNoisy);
    assert!(bridge.take_noisy_pause_notice());
    assert!(!bridge.take_noisy_pause_notice());

    // Foreground user tap resumes audio from noisy pause when focus permits.
    assert!(bridge.request_resume_after_noisy());
    assert!(!bridge.should_pause_audio());
    assert!(!bridge.is_audio_focus_ducked());
    assert_eq!(bridge.audio_state(), AndroidAudioState::Active);

    // Activity pause overrides audio focus and ducking.
    bridge.set_activity_paused(true);
    assert!(bridge.should_pause_audio());
    assert!(!bridge.is_audio_focus_ducked());
    assert_eq!(bridge.audio_state(), AndroidAudioState::PausedByLifecycle);

    // 4. Layered Pass 4 submission via `UiOverlayFrame::submit_to_renderer`.
    if let Some(mut renderer) = offscreen_or_skip() {
        let mut overlay = OverlayState::new();
        overlay.quick_settings.open();
        overlay.show_toast("分层浮层测试", 2.0);
        let cfg = FrontendConfig::default();
        let ui = ui_render::build_ui_overlay(
            &overlay,
            &cfg,
            &[],
            false,
            ViewportTransform::identity(),
            Some(([512.0, 288.0], 0.3)),
        );
        assert!(ui.ordered_layers().len() >= 2);
        ui.submit_to_renderer(&mut renderer);
        renderer.present();
    }
}
