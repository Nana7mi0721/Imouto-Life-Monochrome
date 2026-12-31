//! M2a automated desktop parity regression test suite for `wolf-shell`.
//!
//! Replaces Godot's headless verification scripts for the pure-Rust host shell:
//! 1. Title -> Day 1 room -> save -> fresh-session load + offscreen render roundtrip.
//! 2. Background suspension (`_bg_resume.sav`) snapshot, title recovery prompt,
//!    confirmation reload into Day 1, and formal save cleanup.
//! 3. Live Day 1 overlays (clean-view AP HUD suppression, quick settings, warm-paper
//!    eye-care GPU filter shift, and dialogue backlog SDF + text generation).
//! 4. Static-scene idle throttle reaching `IDLE_THROTTLE_AFTER_FRAMES` (180) and
//!    immediately waking on input.
//!
//! All real-data tests skip gracefully when `WOLF_DATA_ROOT` is unset or invalid and
//! copy ONLY `System.sav` into a unique temp directory under `std::env::temp_dir()` so
//! `work/Data/Save/` is never mutated.

#![deny(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use wolf_audio::{AudioError, AudioLoader};
use wolf_render::{Renderer, LOGICAL_H, LOGICAL_W};
use wolf_save::SaveFile;
use wolf_shell::android_entry::{SafExportResult, SafImportResult};
use wolf_shell::audio_bridge::AudioBridge;
use wolf_shell::cli::{EntryMode, EyeCarePreset, FpsTier, LaunchOptions};
use wolf_shell::config::{FrontendConfig, CONFIG_FILENAME};
use wolf_shell::flight_recorder::{CLEAN_EXIT_MARKER, FLIGHT_LOG_FILENAME};
use wolf_shell::input::{EscapeAction, WOLF_KEY_CTRL_SKIP};
use wolf_shell::quick_dock::{AndroidBackOutcome, QuickDockButton};
use wolf_shell::session::{ShellSession, IDLE_THROTTLE_AFTER_FRAMES};
use wolf_shell::ui_render::{build_logical_hud, build_ui_overlay, ViewportTransform};
use wolf_shell::ui_state::{
    should_prompt_bg_resume, ModalDecision, ModalKind, ModalState, QuickSettingsChange,
    BG_RESUME_FILENAME,
};
use wolf_vm::{SoundAction, SoundChannel, SoundCmd};

/// Upper frame bound when auto-advancing from `EntryMode::MenuPrimed` into Day 1 room.
const MAX_DAY1_ADVANCE_FRAMES: u64 = 3200;

struct IsolatedEnv {
    root: PathBuf,
    save_dir: PathBuf,
    config_dir: PathBuf,
}

impl IsolatedEnv {
    fn new(label: &str, data_root: &Path) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "wolf_shell_m2a_{label}_{}_{}",
            std::process::id(),
            seq
        ));
        let _ = fs::remove_dir_all(&root);
        let save_dir = root.join("Save");
        let config_dir = root.join("Config");
        fs::create_dir_all(&save_dir).expect("create isolated save dir");
        fs::create_dir_all(&config_dir).expect("create isolated config dir");

        // Copy ONLY System.sav from the data root so work/Data/Save/ is never touched.
        let src_system_sav = data_root.join("Save").join("System.sav");
        if src_system_sav.is_file() {
            fs::copy(&src_system_sav, save_dir.join("System.sav"))
                .expect("copy System.sav into isolated save dir");
        }

        Self {
            root,
            save_dir,
            config_dir,
        }
    }
}

impl Drop for IsolatedEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn data_root_or_skip() -> Option<PathBuf> {
    let Some(raw) = std::env::var_os("WOLF_DATA_ROOT").filter(|v| !v.is_empty()) else {
        eprintln!("skipping: WOLF_DATA_ROOT not set");
        return None;
    };
    let root = PathBuf::from(raw);
    if !root.join("BasicData").join("Game.dat").is_file() {
        eprintln!(
            "skipping: BasicData/Game.dat missing under {}",
            root.display()
        );
        return None;
    }
    Some(root)
}

/// Fast-forwards an `--auto-new-game` session until Day 1 room is active
/// (`!on_title_screen()` and `hud_action_points().is_some()`), then disables auto-play
/// so the session stays parked in Day 1 for deterministic assertions.
fn advance_to_day1_room(session: &mut ShellSession, max_frames: u64) -> u64 {
    for step in 1..=max_frames {
        session.step_logic_only(false);
        if step >= 850
            && !session.game.on_title_screen()
            && session.game.hud_action_points().is_some()
            && session.game.screen_overlays().is_empty()
        {
            session.game.auto_advance = false;
            session.game.auto_choice = false;
            return step;
        }
    }
    panic!(
        "failed to reach Day 1 room within {max_frames} frames \
         (on_title_screen={}, hud_action_points={:?}, frame_index={})",
        session.game.on_title_screen(),
        session.game.hud_action_points(),
        session.frame_index,
    );
}

fn count_non_black_pixels(rgba: &[u8]) -> usize {
    rgba.chunks_exact(4)
        .filter(|px| px[0] > 8 || px[1] > 8 || px[2] > 8)
        .count()
}

#[test]
fn damaged_day_one_slot_preserves_last_export_and_recovers_into_a_reloadable_zip() {
    use wolf_shell::save_transfer::{export_save_zip, import_save_zip, inspect_save_zip};

    let Some(data_root) = data_root_or_skip() else {
        return;
    };
    let env = IsolatedEnv::new("day1_restore", &data_root);
    let opts = LaunchOptions {
        data_root: Some(data_root),
        save_dir: Some(env.save_dir.clone()),
        config_dir: Some(env.config_dir.clone()),
        entry: EntryMode::MenuPrimed,
        auto_new_game: true,
        no_audio: true,
        ..LaunchOptions::default()
    };
    let mut session = ShellSession::open(&opts, true).unwrap();
    advance_to_day1_room(&mut session, MAX_DAY1_ADVANCE_FRAMES);
    let slot = env.save_dir.join("SaveData01.sav");
    let previous = slot.with_extension("sav.prev");
    let archive = env.root.join("backup.zip");
    session.game.save_to(&slot).unwrap();
    let original = fs::read(&slot).unwrap();
    session.step_logic_only(false);
    session.game.save_to(&slot).unwrap();
    assert_eq!(fs::read(&previous).unwrap(), original);
    export_save_zip(&env.save_dir, &archive).unwrap();
    let good_zip = fs::read(&archive).unwrap();
    fs::write(&slot, b"truncated").unwrap();
    assert!(export_save_zip(&env.save_dir, &archive).is_err());
    assert_eq!(fs::read(&archive).unwrap(), good_zip);
    for confirm in [false, true] {
        session.game.request_load(&slot).unwrap();
        session.step_logic_only(false);
        let prompt = session.overlay.modal.as_ref().expect("recovery prompt");
        assert_eq!(prompt.kind, ModalKind::RecoverSaveSlot { slot: 1 });
        assert_eq!(prompt.confirm_selected(), ModalDecision::Cancel);
        if confirm {
            session.handle_modal_decision(ModalDecision::Confirm);
        } else {
            assert_eq!(session.handle_escape(), EscapeAction::CloseModal);
            assert_eq!(fs::read(&slot).unwrap(), b"truncated");
        }
        assert_eq!(fs::read(&previous).unwrap(), original);
    }
    session.step_logic_only(false);
    assert!(!session.overlay.any_blocking_overlay());
    assert_eq!(fs::read(&slot).unwrap(), original);
    assert!(session.game.hud_action_points().is_some());
    export_save_zip(&env.save_dir, &archive).unwrap();
    let dest = env.root.join("restored");
    assert_eq!(inspect_save_zip(&archive).unwrap(), 2);
    import_save_zip(&dest, &archive).unwrap();
    assert_eq!(fs::read(dest.join("SaveData01.sav")).unwrap(), original);
    assert_eq!(
        fs::read(dest.join("System.sav")).unwrap(),
        fs::read(env.save_dir.join("System.sav")).unwrap()
    );
    session.shutdown_clean();
}

#[test]
fn parity_title_to_day1_save_and_load_roundtrip() {
    let Some(data_root) = data_root_or_skip() else {
        return;
    };
    let env = IsolatedEnv::new("save_roundtrip", &data_root);
    let viewport = ViewportTransform::identity();

    let opts = LaunchOptions {
        data_root: Some(data_root.clone()),
        save_dir: Some(env.save_dir.clone()),
        config_dir: Some(env.config_dir.clone()),
        entry: EntryMode::MenuPrimed,
        auto_new_game: true,
        no_audio: true,
        ..LaunchOptions::default()
    };

    let mut session = ShellSession::open(&opts, true).expect("open MenuPrimed session");
    let mut renderer = Renderer::new_offscreen().expect("create offscreen renderer");
    session.install_renderer_font(&mut renderer);

    let arrived_at = advance_to_day1_room(&mut session, MAX_DAY1_ADVANCE_FRAMES);
    let summary = session.step_and_render(&mut renderer, false, viewport, None);
    assert!(
        !session.game.on_title_screen(),
        "Day 1 room must not be on title screen"
    );
    assert!(
        session.game.hud_action_points().is_some(),
        "Day 1 room must report active hud_action_points"
    );
    assert!(
        summary.sprite_count > 0,
        "Day 1 rendered frame must draw sprites"
    );

    let slot1 = env.save_dir.join("SaveData01.sav");
    let written_bytes = session
        .game
        .save_to(&slot1)
        .expect("save_to SaveData01.sav must succeed");
    assert!(written_bytes > 0, "written save byte count must be > 0");
    assert!(slot1.is_file(), "SaveData01.sav must exist on disk");

    let raw_bytes = fs::read(&slot1).expect("read written SaveData01.sav");
    let parsed = SaveFile::parse(&raw_bytes).expect("SaveFile::parse must accept written save");
    assert!(
        parsed.checksum_ok(),
        "written save checksum must be valid (stored={}, computed={})",
        parsed.stored_checksum,
        parsed.computed_checksum
    );

    session.shutdown_clean();

    // Second fresh session: Boot entry keeps the title boot chain on MAP_SELF_BASE so
    // `resume_loaded_map` cleanly stops it while installing the saved Day 1 map.
    let reload_opts = LaunchOptions {
        data_root: Some(data_root),
        save_dir: Some(env.save_dir.clone()),
        config_dir: Some(env.config_dir.clone()),
        entry: EntryMode::Boot,
        auto_new_game: false,
        no_audio: true,
        ..LaunchOptions::default()
    };

    let mut reloaded = ShellSession::open(&reload_opts, true).expect("open fresh reload session");
    let mut renderer2 = Renderer::new_offscreen().expect("create second offscreen renderer");
    reloaded.install_renderer_font(&mut renderer2);

    reloaded.game.prime_engine();
    let load_info = reloaded
        .game
        .load_save(&slot1)
        .expect("load_save must succeed on saved Day 1 slot");
    assert!(load_info.checksum_valid, "loaded save checksum must verify");
    let resumed_map = reloaded
        .game
        .resume_loaded_map()
        .expect("resume_loaded_map must match saved Day 1 map");
    assert!(
        !resumed_map.is_empty(),
        "resumed map name must not be empty"
    );

    let mut last_sprites = 0usize;
    for _ in 0..5 {
        let step = reloaded.step_and_render(&mut renderer2, false, viewport, None);
        last_sprites = step.sprite_count;
    }

    assert!(
        last_sprites > 0,
        "reloaded Day 1 session must render > 0 sprites"
    );
    assert!(
        !reloaded.game.on_title_screen(),
        "reloaded Day 1 session must not remain on title screen"
    );
    assert!(
        reloaded.game.hud_action_points().is_some(),
        "reloaded Day 1 session must restore hud_action_points"
    );

    let rgba = renderer2
        .capture_rgba()
        .expect("capture_rgba on reloaded Day 1 frame");
    assert_eq!(rgba.len(), (LOGICAL_W * LOGICAL_H * 4) as usize);
    let non_black = count_non_black_pixels(&rgba);
    assert!(
        non_black > 10_000,
        "expected non-black reloaded Day 1 framebuffer, got only {non_black} non-black pixels"
    );

    reloaded.shutdown_clean();
    eprintln!(
        "parity_title_to_day1_save_and_load_roundtrip: arrived_frame={arrived_at} \
         save_bytes={written_bytes} map={resumed_map} sprites={last_sprites} non_black_px={non_black}"
    );
}

#[test]
fn parity_bg_resume_lifecycle_with_real_data() {
    let Some(data_root) = data_root_or_skip() else {
        return;
    };
    let env = IsolatedEnv::new("bg_resume", &data_root);
    let viewport = ViewportTransform::identity();

    // Open with `headless = false` and `no_audio = true` so `on_focus_lost(true)` writes
    // `_bg_resume.sav` without opening an audio device or touching work/Data/Save/.
    let play_opts = LaunchOptions {
        data_root: Some(data_root.clone()),
        save_dir: Some(env.save_dir.clone()),
        config_dir: Some(env.config_dir.clone()),
        entry: EntryMode::MenuPrimed,
        auto_new_game: true,
        no_audio: true,
        ..LaunchOptions::default()
    };

    let mut session =
        ShellSession::open(&play_opts, false).expect("open interactive Day 1 session");
    let arrived_at = advance_to_day1_room(&mut session, MAX_DAY1_ADVANCE_FRAMES);
    assert!(!session.game.on_title_screen());
    assert!(session.game.hud_action_points().is_some());

    session.on_focus_lost(true);
    let bg_resume_path = env.save_dir.join(BG_RESUME_FILENAME);
    assert!(
        bg_resume_path.is_file(),
        "on_focus_lost(true) in Day 1 must create {}",
        bg_resume_path.display()
    );
    let bg_bytes = fs::read(&bg_resume_path).expect("read _bg_resume.sav");
    let bg_parsed = SaveFile::parse(&bg_bytes).expect("_bg_resume.sav must be a valid WOLF save");
    assert!(bg_parsed.checksum_ok(), "_bg_resume.sav checksum must pass");

    // Simulate OS kill while backgrounded (without calling `shutdown_clean`): `_bg_resume.sav`
    // remains on disk for recovery on next launch.
    drop(session);

    // Detection: `_bg_resume.sav` must be detected while only `System.sav` exists alongside it.
    assert_eq!(
        should_prompt_bg_resume(&env.save_dir).as_deref(),
        Some(bg_resume_path.as_path()),
        "_bg_resume.sav must be offered when no newer SaveData*.sav exists"
    );

    // Reopen on title screen (`frames = None`, `capture = None`, `no_audio = true`) and verify
    // the recovery modal is automatically queued, then confirm it to restore Day 1 room.
    let title_opts = LaunchOptions {
        data_root: Some(data_root.clone()),
        save_dir: Some(env.save_dir.clone()),
        config_dir: Some(env.config_dir.clone()),
        entry: EntryMode::MenuPrimed,
        auto_new_game: false,
        frames: None,
        capture: None,
        no_audio: true,
        ..LaunchOptions::default()
    };

    let mut recovered =
        ShellSession::open(&title_opts, false).expect("open title recovery session");
    let mut renderer = Renderer::new_offscreen().expect("create recovery offscreen renderer");
    recovered.install_renderer_font(&mut renderer);

    assert!(
        matches!(
            recovered.overlay.modal.as_ref().map(|m| &m.kind),
            Some(ModalKind::RecoverBgResume { path }) if path == &bg_resume_path
        ),
        "title session must automatically prompt RecoverBgResume for _bg_resume.sav"
    );

    let should_exit = recovered.handle_modal_decision(ModalDecision::Confirm);
    assert!(
        !should_exit,
        "confirming RecoverBgResume must not request exit"
    );
    assert!(
        recovered.overlay.modal.is_none(),
        "confirming modal must close it"
    );

    // Step several frames so the queued `request_load` executes and deletes `_bg_resume.sav`.
    for _ in 0..5 {
        recovered.step_and_render(&mut renderer, false, viewport, None);
    }
    assert!(
        !recovered.game.on_title_screen(),
        "confirming RecoverBgResume must load back into Day 1 room"
    );
    assert!(
        recovered.game.hud_action_points().is_some(),
        "recovered Day 1 session must restore hud_action_points"
    );
    assert!(
        !bg_resume_path.exists(),
        "_bg_resume.sav must be cleaned up after recovery load executes"
    );

    // Returning to foreground (`on_focus_gained`) cleans up `_bg_resume.sav` and `.prev`.
    recovered.on_focus_lost(true);
    let bg_prev_path = env.save_dir.join(format!("{BG_RESUME_FILENAME}.prev"));
    fs::write(&bg_prev_path, b"stale prev").expect("write stale .prev");
    assert!(bg_resume_path.is_file());
    recovered.on_focus_gained();
    assert!(
        !bg_resume_path.exists() && !bg_prev_path.exists(),
        "on_focus_gained must clean both _bg_resume.sav and _bg_resume.sav.prev"
    );

    // Write a new `_bg_resume.sav`, then write a formal `SaveData01.sav` via the shell save
    // modal path and step to verify `_bg_resume.sav` is removed and no longer prompted.
    recovered.on_focus_lost(true);
    assert!(
        bg_resume_path.is_file(),
        "second on_focus_lost(true) in Day 1 must recreate _bg_resume.sav"
    );

    recovered.overlay.modal = Some(ModalState::new(ModalKind::OverwriteSave {
        slot: 1,
        label: String::new(),
    }));
    let exit_after_save = recovered.handle_modal_decision(ModalDecision::Confirm);
    assert!(!exit_after_save);
    recovered.step_and_render(&mut renderer, false, viewport, None);

    let slot1 = env.save_dir.join("SaveData01.sav");
    assert!(slot1.is_file(), "formal SaveData01.sav must be written");
    assert!(
        !bg_resume_path.exists(),
        "formal SaveData01.sav write must remove _bg_resume.sav cleanly"
    );
    assert_eq!(
        should_prompt_bg_resume(&env.save_dir),
        None,
        "should_prompt_bg_resume must return None once _bg_resume.sav is cleaned up"
    );

    // Clean shutdown (`shutdown_clean`) must also delete `_bg_resume.sav` and record marker.
    recovered.on_focus_lost(true);
    assert!(bg_resume_path.is_file());
    recovered.shutdown_clean();
    assert!(
        !bg_resume_path.exists(),
        "shutdown_clean must remove _bg_resume.sav on clean exit"
    );
    let flight_log =
        fs::read_to_string(env.config_dir.join(FLIGHT_LOG_FILENAME)).expect("read flight log");
    assert!(
        flight_log.contains(CLEAN_EXIT_MARKER),
        "shutdown_clean must record {CLEAN_EXIT_MARKER}"
    );

    // Corrupt `_bg_resume.sav` must be discarded with a toast rather than opening a modal.
    let corrupt_env = IsolatedEnv::new("bg_resume_corrupt", &data_root);
    let corrupt_bg = corrupt_env.save_dir.join(BG_RESUME_FILENAME);
    fs::write(&corrupt_bg, b"corrupt wolf save payload").expect("write corrupt bg resume");
    let corrupt_opts = LaunchOptions {
        data_root: Some(data_root),
        save_dir: Some(corrupt_env.save_dir.clone()),
        config_dir: Some(corrupt_env.config_dir.clone()),
        entry: EntryMode::MenuPrimed,
        auto_new_game: false,
        frames: None,
        capture: None,
        no_audio: true,
        ..LaunchOptions::default()
    };
    let mut corrupt_session =
        ShellSession::open(&corrupt_opts, false).expect("open corrupt bg resume session");
    assert!(
        corrupt_session.overlay.modal.is_none(),
        "corrupt _bg_resume.sav must not open RecoverBgResume modal"
    );
    assert!(
        !corrupt_bg.exists(),
        "corrupt _bg_resume.sav must be cleaned automatically"
    );
    assert!(
        corrupt_session
            .overlay
            .toast
            .as_ref()
            .is_some_and(|t| t.message.contains("损坏")),
        "corrupt _bg_resume.sav must notify player via toast"
    );
    corrupt_session.shutdown_clean();
    eprintln!("parity_bg_resume_lifecycle_with_real_data: arrived_frame={arrived_at} PASS");
}

#[test]
fn parity_overlays_eyecare_and_clean_view_on_real_day1_frame() {
    let Some(data_root) = data_root_or_skip() else {
        return;
    };
    let env = IsolatedEnv::new("overlays_eyecare", &data_root);
    let viewport = ViewportTransform::identity();

    let opts = LaunchOptions {
        data_root: Some(data_root),
        save_dir: Some(env.save_dir.clone()),
        config_dir: Some(env.config_dir.clone()),
        entry: EntryMode::MenuPrimed,
        auto_new_game: true,
        no_audio: true,
        ..LaunchOptions::default()
    };

    let mut session = ShellSession::open(&opts, true).expect("open Day 1 overlay session");
    let mut renderer = Renderer::new_offscreen().expect("create overlay offscreen renderer");
    session.install_renderer_font(&mut renderer);

    let arrived_at = advance_to_day1_room(&mut session, MAX_DAY1_ADVANCE_FRAMES);
    for _ in 0..3 {
        session.step_and_render(&mut renderer, false, viewport, None);
    }

    let ap = session.game.hud_action_points();
    assert!(ap.is_some(), "Day 1 room must expose hud_action_points");
    assert!(
        !build_logical_hud(ap, false).is_empty(),
        "logical AP HUD must emit SDF batch when clean_view is false"
    );

    // 1. Toggle clean_view on -> logical AP HUD disappears -> toggle back off -> restores.
    assert!(
        session.toggle_clean_view(),
        "toggle_clean_view must activate clean_view"
    );
    assert!(session.overlay.clean_view);
    assert!(
        build_logical_hud(ap, session.overlay.clean_view).is_empty(),
        "logical AP HUD must be empty when clean_view is true"
    );
    session.step_and_render(&mut renderer, false, viewport, None);

    assert!(
        !session.toggle_clean_view(),
        "second toggle_clean_view must deactivate clean_view"
    );
    assert!(!session.overlay.clean_view);
    assert!(
        !build_logical_hud(session.game.hud_action_points(), session.overlay.clean_view).is_empty(),
        "logical AP HUD must restore after leaving clean_view"
    );
    session.step_and_render(&mut renderer, false, viewport, None);

    // 2. Open QuickSettings and switch eye-care preset to WarmPaper.
    assert!(
        session.toggle_quick_settings(),
        "toggle_quick_settings must open quick settings"
    );
    session.apply_quick_settings_change(
        QuickSettingsChange::EyeCare(EyeCarePreset::WarmPaper),
        Some(&mut renderer),
    );
    assert_eq!(session.config.eye_care, EyeCarePreset::WarmPaper);

    let qs_ui = build_ui_overlay(
        &session.overlay,
        &session.config,
        session.game.message_history(),
        session.idle_throttle_effective,
        viewport,
        None,
    );
    assert!(
        !qs_ui.sdf_batches.is_empty() && !qs_ui.text_items.is_empty(),
        "QuickSettings overlay must emit non-empty SDF batches and text items"
    );
    session.step_and_render(&mut renderer, false, viewport, None);

    // 3. Close QuickSettings, open Backlog populated from live `game.message_history()`.
    assert!(
        !session.toggle_quick_settings(),
        "second toggle_quick_settings must close quick settings"
    );
    session.open_backlog();
    assert!(
        session.overlay.backlog.open,
        "open_backlog must open backlog overlay"
    );

    let backlog_ui = build_ui_overlay(
        &session.overlay,
        &session.config,
        session.game.message_history(),
        session.idle_throttle_effective,
        viewport,
        None,
    );
    assert!(
        !backlog_ui.sdf_batches.is_empty() && !backlog_ui.text_items.is_empty(),
        "Backlog overlay must emit non-empty SDF batches and text items"
    );

    session.step_and_render(&mut renderer, false, viewport, None);

    // 4. Compare untinted logical framebuffer vs WarmPaper GPU-filtered framebuffer.
    let untinted = renderer
        .capture_rgba()
        .expect("capture untinted Day 1 framebuffer");
    let filtered = renderer
        .capture_rgba_filtered()
        .expect("capture WarmPaper-filtered Day 1 framebuffer");
    assert_eq!(untinted.len(), (LOGICAL_W * LOGICAL_H * 4) as usize);
    assert_eq!(filtered.len(), untinted.len());
    assert_ne!(
        untinted, filtered,
        "WarmPaper eye-care pass must modify the captured framebuffer"
    );

    // On bright neutral monochrome pixels, WarmPaper ([0.96, 0.92, 0.84]) produces B < G < R.
    let mut bright_neutral_count = 0usize;
    let mut warm_ordered_count = 0usize;
    for (src, dst) in untinted.chunks_exact(4).zip(filtered.chunks_exact(4)) {
        let (r0, g0, b0) = (src[0], src[1], src[2]);
        let neutral = (i32::from(r0) - i32::from(g0)).abs() <= 4
            && (i32::from(g0) - i32::from(b0)).abs() <= 4;
        if r0 >= 120 && g0 >= 120 && b0 >= 120 && neutral {
            bright_neutral_count += 1;
            if dst[2] < dst[1] && dst[1] < dst[0] {
                warm_ordered_count += 1;
            }
        }
    }
    assert!(
        bright_neutral_count > 1_000,
        "expected > 1000 bright neutral pixels on Day 1 frame, found {bright_neutral_count}"
    );
    assert_eq!(
        warm_ordered_count, bright_neutral_count,
        "every bright neutral pixel under WarmPaper must satisfy B < G < R \
         ({warm_ordered_count}/{bright_neutral_count})"
    );

    session.shutdown_clean();
    eprintln!(
        "parity_overlays_eyecare_and_clean_view_on_real_day1_frame: arrived_frame={arrived_at} \
         history_len={} qs_batches={} qs_texts={} backlog_batches={} backlog_texts={} \
         warm_px={warm_ordered_count}",
        session.game.message_history().len(),
        qs_ui.sdf_batches.len(),
        qs_ui.text_items.len(),
        backlog_ui.sdf_batches.len(),
        backlog_ui.text_items.len(),
    );
}

#[test]
fn parity_idle_throttle_reaches_180_frame_threshold() {
    let Some(data_root) = data_root_or_skip() else {
        return;
    };
    let env = IsolatedEnv::new("idle_throttle", &data_root);
    let viewport = ViewportTransform::identity();

    let opts = LaunchOptions {
        data_root: Some(data_root),
        save_dir: Some(env.save_dir.clone()),
        config_dir: Some(env.config_dir.clone()),
        entry: EntryMode::Menu,
        auto_new_game: false,
        idle_throttle: Some(true),
        no_audio: true,
        ..LaunchOptions::default()
    };

    let mut session = ShellSession::open(&opts, true).expect("open idle-throttle session");
    let mut renderer = Renderer::new_offscreen().expect("create idle-throttle offscreen renderer");
    session.install_renderer_font(&mut renderer);
    assert!(
        session.idle_throttle_effective,
        "idle_throttle = Some(true) must enable idle_throttle_effective"
    );

    // Wait for title menu fade-in to settle (10 consecutive eligible frames so we do
    // not catch a pre-fade frame before CE42 opens the title choice).
    let mut ready_frame = None;
    let mut stable_eligible = 0u32;
    for step in 1..=360 {
        session.step_logic_only(false);
        if session.game.can_idle_throttle() {
            stable_eligible += 1;
            if stable_eligible >= 10 {
                ready_frame = Some(step);
                break;
            }
        } else {
            stable_eligible = 0;
        }
    }
    let ready_at =
        ready_frame.expect("title menu must reach stable can_idle_throttle() within 360 frames");

    // Reset the idle counter cleanly with one input-bearing rendered frame.
    let reset = session.step_and_render(&mut renderer, true, viewport, None);
    assert!(
        !reset.idle_throttled,
        "input-bearing frame must not be idle_throttled"
    );
    assert_eq!(
        session.idle_frames, 0,
        "had_input=true must reset idle_frames"
    );
    assert!(
        session.game.can_idle_throttle(),
        "scene must remain eligible for idle throttling after input reset"
    );

    // Advance 1..(IDLE_THROTTLE_AFTER_FRAMES - 1) idle frames: still unthrottled.
    for expected_idle in 1..IDLE_THROTTLE_AFTER_FRAMES {
        let summary = session.step_and_render(&mut renderer, false, viewport, None);
        assert!(
            !summary.idle_throttled,
            "idle_throttled engaged early at idle frame {expected_idle}"
        );
        assert_eq!(
            session.idle_frames, expected_idle,
            "idle_frames must count consecutive static frames"
        );
    }

    // Frame 180 (`IDLE_THROTTLE_AFTER_FRAMES`): idle throttling engages.
    let engaged = session.step_and_render(&mut renderer, false, viewport, None);
    assert!(
        engaged.idle_throttled,
        "idle_throttled must engage at frame {IDLE_THROTTLE_AFTER_FRAMES}"
    );
    assert_eq!(session.idle_frames, IDLE_THROTTLE_AFTER_FRAMES);

    // Subsequent idle frame stays throttled.
    let sustained = session.step_and_render(&mut renderer, false, viewport, None);
    assert!(sustained.idle_throttled, "idle_throttled must stay engaged");

    // A single frame with `had_input = true` immediately resets `idle_throttled` to false.
    let wake = session.step_and_render(&mut renderer, true, viewport, None);
    assert!(
        !wake.idle_throttled,
        "single had_input=true frame must immediately wake from idle_throttled"
    );
    assert_eq!(session.idle_frames, 0);

    session.shutdown_clean();
    eprintln!(
        "parity_idle_throttle_reaches_180_frame_threshold: ready_at={ready_at} \
         threshold={IDLE_THROTTLE_AFTER_FRAMES} PASS"
    );
}

fn synthetic_pcm_wav_bytes(sample_i16: i16, frames: u32) -> Vec<u8> {
    let data_bytes = frames * 2;
    let riff_size = 36 + data_bytes;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&48_000u32.to_le_bytes());
    out.extend_from_slice(&(48_000u32 * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for _ in 0..frames {
        out.extend_from_slice(&sample_i16.to_le_bytes());
    }
    out
}

#[test]
fn parity_reload_after_save_transfer_primes_boot_and_stops_audio() {
    let Some(data_root) = data_root_or_skip() else {
        return;
    };
    let env = IsolatedEnv::new("reload_transfer", &data_root);
    let viewport = ViewportTransform::identity();

    let opts = LaunchOptions {
        data_root: Some(data_root),
        save_dir: Some(env.save_dir.clone()),
        config_dir: Some(env.config_dir.clone()),
        entry: EntryMode::MenuPrimed,
        auto_new_game: true,
        no_audio: true,
        ..LaunchOptions::default()
    };

    let mut session = ShellSession::open(&opts, true).expect("open Day 1 session");
    let mut renderer = Renderer::new_offscreen().expect("create offscreen renderer");
    session.install_renderer_font(&mut renderer);
    let _ = advance_to_day1_room(&mut session, MAX_DAY1_ADVANCE_FRAMES);
    session.step_and_render(&mut renderer, false, viewport, None);

    let slot1 = env.save_dir.join("SaveData01.sav");
    session
        .game
        .save_to(&slot1)
        .expect("save Day 1 to SaveData01.sav");

    // Attach a deterministic null audio bridge with an active BGM track to verify S1-06.
    let wav = Arc::new(synthetic_pcm_wav_bytes(12_000, 48_000));
    let wav_clone = Arc::clone(&wav);
    let loader: AudioLoader = Arc::new(move |key: &str| {
        if key == "BGM/test.wav" {
            Ok((*wav_clone).clone())
        } else {
            Err(AudioError::Io("not found".to_owned()))
        }
    });
    session.audio_bridge = AudioBridge::null_with_loader(loader);
    session.audio_bridge.sync_volumes(100, 100);
    session
        .audio_bridge
        .drain_sound_commands(&mut vec![SoundCmd {
            channel: SoundChannel::Bgm,
            action: SoundAction::Play,
            file: "BGM/test.wav".to_owned(),
            volume: 100,
            frames: 0,
            pitch: 100,
        }]);
    let before_reload = session
        .audio_bridge
        .engine()
        .expect("null engine")
        .render_offline(64);
    assert!(
        session
            .audio_bridge
            .engine()
            .expect("null engine")
            .bgm_playing()
            && before_reload.iter().any(|&s| s.abs() > 0.05),
        "synthetic BGM must be playing prior to hot reload"
    );

    // Hot-reload after save transfer: must prime CE48, boot TitleMap.mps (`on_title_screen`),
    // stop prior audio immediately, and schedule GPU atlas clear.
    session.reload_after_save_transfer();
    assert!(
        session.game.on_title_screen(),
        "reloaded game must be on title screen"
    );
    let after_reload = session
        .audio_bridge
        .engine()
        .expect("null engine")
        .render_offline(64);
    assert!(
        !session
            .audio_bridge
            .engine()
            .expect("null engine")
            .bgm_playing()
            && after_reload.iter().all(|&s| s.abs() < 1e-4),
        "reload_after_save_transfer must stop prior BGM immediately"
    );

    // Immediately load the saved Day 1 slot and step 160 frames (> CE48's 138-frame init):
    // Day 1 HUD AP and map must survive intact because CE48 was already primed during reload.
    session
        .game
        .load_save(&slot1)
        .expect("load saved Day 1 slot after reload");
    let _ = session
        .game
        .resume_loaded_map()
        .expect("resume Day 1 map after reload");
    for _ in 0..160 {
        session.step_logic_only(false);
    }
    let rendered = session.step_and_render(&mut renderer, false, viewport, None);
    assert!(!session.game.on_title_screen());
    assert!(session.game.hud_action_points().is_some());
    assert!(rendered.sprite_count > 0);
    session.shutdown_clean();
}

#[test]
fn parity_blocking_overlay_pauses_game_and_input_routing_and_cli_override_isolation() {
    let Some(data_root) = data_root_or_skip() else {
        return;
    };
    let env = IsolatedEnv::new("stage2_contracts", &data_root);
    let viewport = ViewportTransform::identity();

    // Persist a baseline `frontend.cfg` with High FPS and Off eye-care.
    let baseline_cfg = FrontendConfig {
        fps_tier: FpsTier::High,
        eye_care: EyeCarePreset::Off,
        ..FrontendConfig::default()
    };
    let cfg_path = env.config_dir.join(CONFIG_FILENAME);
    baseline_cfg
        .save_atomic(&cfg_path)
        .expect("write baseline frontend.cfg");

    // Launch with one-shot CLI overrides `--fps-tier low --eye-care night` (S1-13).
    let opts = LaunchOptions {
        data_root: Some(data_root.clone()),
        save_dir: Some(env.save_dir.clone()),
        config_dir: Some(env.config_dir.clone()),
        entry: EntryMode::MenuPrimed,
        fps_tier: Some(FpsTier::Low),
        eye_care: Some(EyeCarePreset::Night),
        auto_new_game: false,
        no_audio: true,
        ..LaunchOptions::default()
    };
    let mut session = ShellSession::open(&opts, true).expect("open CLI-override session");
    let mut renderer = Renderer::new_offscreen().expect("create offscreen renderer");
    session.install_renderer_font(&mut renderer);
    assert_eq!(session.config.fps_tier, FpsTier::Low);
    assert_eq!(session.config.eye_care, EyeCarePreset::Night);

    // Step until parked directly on the root title menu (`is_on_root_title_menu()`).
    for _ in 0..180 {
        session.step_logic_only(false);
        if session.game.is_on_root_title_menu() {
            break;
        }
    }
    assert!(
        session.game.is_on_root_title_menu(),
        "MenuPrimed title must reach root title menu"
    );

    // S4-02: Android Back on root title menu opens ConfirmQuit modal; dismissing closes it;
    // Desktop Escape on root title menu opens QuickSettings directly.
    assert_eq!(
        session.handle_android_back(),
        AndroidBackOutcome::ConfirmQuit
    );
    assert!(matches!(
        session.overlay.modal.as_ref().map(|m| &m.kind),
        Some(ModalKind::ConfirmQuit)
    ));
    assert_eq!(
        session.handle_android_back(),
        AndroidBackOutcome::CloseModal
    );
    assert!(session.overlay.modal.is_none());

    assert_eq!(session.handle_escape(), EscapeAction::OpenQuickSettings);
    assert!(session.overlay.quick_settings.open);
    assert_eq!(session.handle_escape(), EscapeAction::CloseQuickSettings);
    assert!(!session.overlay.quick_settings.open);

    // S1-02: Failed SAF import/export or invalid path must clear `release_guard`.
    let bad_sav = env.root.join("broken.sav");
    fs::write(&bad_sav, b"not a valid wolf save").expect("write broken sav");
    session.begin_save_import_from_path(bad_sav);
    assert!(session.overlay.modal.is_none());
    assert!(
        !session.release_guard_active(),
        "failed import validation must clear release_guard"
    );
    let bad_saf_staged = env.config_dir.join("saf_import_staging.tmp");
    fs::write(&bad_saf_staged, b"bad bytes").expect("write broken saf staged file");
    session.handle_saf_import_result(SafImportResult {
        display_name: "corrupt.sav".to_owned(),
        staged_path: Some(bad_saf_staged.clone()),
        error: None,
    });
    assert!(
        !bad_saf_staged.exists(),
        "failed SAF import must clean up staged file"
    );
    assert!(
        !session.release_guard_active(),
        "failed SAF import must clear release_guard"
    );
    session.handle_saf_export_result(SafExportResult {
        success: false,
        error: Some("write_failed".to_owned()),
    });
    assert!(
        !session.release_guard_active(),
        "failed SAF export must clear release_guard"
    );

    // S1-05: Polling `take_load_failure()` shows a toast when a corrupt save is requested.
    let corrupt_slot = env.save_dir.join("SaveData02.sav");
    fs::write(&corrupt_slot, b"corrupt save slot payload").expect("write corrupt slot");
    session.overlay.toast = None;
    session
        .game
        .request_load(&corrupt_slot)
        .expect("queue load of corrupt slot");
    session.step_logic_only(false);
    assert!(
        session
            .overlay
            .toast
            .as_ref()
            .is_some_and(|t| t.message.contains("SaveData02.sav")),
        "corrupt slot load failure must notify player via toast"
    );

    // S1-13: Shutting down without interactive edits must NOT persist CLI overrides.
    session.shutdown_clean();
    let saved_cfg = FrontendConfig::load(&cfg_path).expect("reload frontend.cfg");
    assert_eq!(
        saved_cfg.fps_tier,
        FpsTier::High,
        "one-shot --fps-tier CLI override must not overwrite persisted frontend.cfg"
    );
    assert_eq!(
        saved_cfg.eye_care,
        EyeCarePreset::Off,
        "one-shot --eye-care CLI override must not overwrite persisted frontend.cfg"
    );

    // S1-08 & S4-01: Blocking overlay pauses `Game::frame()` (freezing playtime & auto_advance),
    // and fast-forward skip never injects `WOLF_KEY_CTRL_SKIP` into `game.raw_keys`.
    let play_opts = LaunchOptions {
        data_root: Some(data_root),
        save_dir: Some(env.save_dir.clone()),
        config_dir: Some(env.config_dir.clone()),
        entry: EntryMode::MenuPrimed,
        auto_new_game: true,
        touch_mode: true,
        no_audio: true,
        ..LaunchOptions::default()
    };
    let mut play = ShellSession::open(&play_opts, true).expect("open Day 1 pause test");
    let _ = advance_to_day1_room(&mut play, MAX_DAY1_ADVANCE_FRAMES);

    let playtime_before = play.game.playtime_frames();
    play.game.auto_advance = true;
    assert!(play.toggle_quick_settings());
    for _ in 0..30 {
        play.step_and_render(&mut renderer, false, viewport, None);
    }
    assert_eq!(
        play.game.playtime_frames(),
        playtime_before,
        "blocking QuickSettings overlay must pause Game::frame() and freeze playtime_frames"
    );
    assert!(!play.toggle_quick_settings());

    // After closing overlay, Game::frame() resumes advancing playtime_frames.
    for _ in 0..5 {
        play.step_logic_only(false);
    }
    assert!(
        play.game.playtime_frames() > playtime_before,
        "closing blocking overlay must resume Game::frame()"
    );

    // S4-01: Engaging touch/gamepad fast-forward skip never injects WOLF_KEY_CTRL_SKIP.
    play.game.auto_advance = false;
    play.handle_quick_dock_button(QuickDockButton::Skip);
    play.set_gamepad_skip_held(true);
    play.step_logic_only(false);
    assert!(
        !play.game.raw_keys.contains(&WOLF_KEY_CTRL_SKIP),
        "fast-forward skip must never inject synthetic WOLF_KEY_CTRL_SKIP into raw_keys"
    );
    assert!(
        !play.game.auto_advance,
        "transient fast-forward must restore user's auto_advance flag after Game::frame()"
    );
    play.shutdown_clean();
}
