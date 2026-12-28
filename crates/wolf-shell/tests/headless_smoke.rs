//! Headless integration smoke tests for `wolf-shell`'s `ShellSession::run_headless`.

#![deny(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use wolf_render::{LOGICAL_H, LOGICAL_W};
use wolf_shell::cli::{EntryMode, LaunchOptions};
use wolf_shell::flight_recorder::{CLEAN_EXIT_MARKER, FLIGHT_LOG_FILENAME};
use wolf_shell::session::ShellSession;

fn unique_temp_dir(label: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "wolf_shell_headless_{label}_{}_{}",
        std::process::id(),
        n
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test directory");
    dir
}

#[test]
fn headless_session_rejects_missing_data_cleanly() {
    let dir = unique_temp_dir("missing");
    let missing_data = dir.join("no_such_data_root");
    let opts = LaunchOptions {
        data_root: Some(missing_data),
        save_dir: Some(dir.join("save")),
        config_dir: Some(dir.join("config")),
        frames: Some(5),
        no_audio: true,
        ..LaunchOptions::default()
    };

    let err = ShellSession::run_headless(&opts).expect_err("missing data root must return Err");
    assert!(
        err.contains("CommonEvent.dat") && err.contains("--data-root"),
        "unexpected error message: {err}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn headless_menu_capture_renders_non_black_frame() {
    let Some(data_root_raw) = std::env::var_os("WOLF_DATA_ROOT").filter(|v| !v.is_empty()) else {
        eprintln!("skipping: WOLF_DATA_ROOT not set");
        return;
    };
    let data_root = PathBuf::from(data_root_raw);
    if !data_root.join("BasicData").join("Game.dat").is_file() {
        eprintln!(
            "skipping: BasicData/Game.dat missing under {}",
            data_root.display()
        );
        return;
    }

    let tmp = unique_temp_dir("menu_capture");
    let save_dir = tmp.join("Save");
    let config_dir = tmp.join("Config");
    let capture_path = tmp.join("menu_120.png");
    fs::create_dir_all(&save_dir).expect("create isolated save dir");
    fs::create_dir_all(&config_dir).expect("create isolated config dir");

    // Copy ONLY System.sav from the data root so work/Data/Save/ is never mutated.
    let src_system_sav = data_root.join("Save").join("System.sav");
    if src_system_sav.is_file() {
        fs::copy(&src_system_sav, save_dir.join("System.sav"))
            .expect("copy System.sav into isolated save dir");
    }

    let opts = LaunchOptions {
        data_root: Some(data_root),
        save_dir: Some(save_dir),
        config_dir: Some(config_dir.clone()),
        entry: EntryMode::Menu,
        frames: Some(120),
        capture: Some(capture_path.clone()),
        no_audio: true,
        ..LaunchOptions::default()
    };

    let report = ShellSession::run_headless(&opts).expect("headless menu capture must succeed");
    assert_eq!(report.frames_run, 120);
    // Title menu in Imouto Life Monochrome draws background + 3 image buttons (CE43 menu1/2/3),
    // so the P0 baseline is >= 4 sprites with image-based menu labels rather than text choices.
    assert!(
        report.last_sprites >= 4,
        "expected >= 4 sprites on title menu, got {}",
        report.last_sprites
    );
    assert!(
        report.atlas_pages >= 1,
        "expected >= 1 uploaded GPU atlas page on title menu, got {}",
        report.atlas_pages
    );
    assert_eq!(
        report.captured_path.as_deref(),
        Some(Path::new(&capture_path))
    );
    assert!(capture_path.is_file(), "capture PNG was not written");

    let img = image::open(&capture_path)
        .expect("decode capture PNG")
        .into_rgba8();
    assert_eq!(img.dimensions(), (LOGICAL_W, LOGICAL_H));
    let non_black_pixels = img
        .pixels()
        .filter(|px| px[0] > 8 || px[1] > 8 || px[2] > 8)
        .count();
    assert!(
        non_black_pixels > 10_000,
        "expected visibly rendered non-black frame, got only {non_black_pixels} non-black pixels"
    );

    let flight_log_path = config_dir.join(FLIGHT_LOG_FILENAME);
    let flight_log = fs::read_to_string(&flight_log_path).expect("read flight_recorder.log");
    assert!(
        flight_log.contains(CLEAN_EXIT_MARKER),
        "flight_recorder.log missing {CLEAN_EXIT_MARKER}: {flight_log}"
    );

    eprintln!(
        "headless_menu_capture stats: frames={} sprites={} texts={} atlas_pages={} avg_frame_us={} max_frame_us={} non_black_px={}",
        report.frames_run,
        report.last_sprites,
        report.last_texts,
        report.atlas_pages,
        report.avg_frame_us,
        report.max_frame_us,
        non_black_pixels
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn headless_auto_new_game_reaches_text_rendering() {
    let Some(data_root_raw) = std::env::var_os("WOLF_DATA_ROOT").filter(|v| !v.is_empty()) else {
        eprintln!("skipping: WOLF_DATA_ROOT not set");
        return;
    };
    let data_root = PathBuf::from(data_root_raw);
    if !data_root.join("BasicData").join("Game.dat").is_file() {
        eprintln!(
            "skipping: BasicData/Game.dat missing under {}",
            data_root.display()
        );
        return;
    }

    let tmp = unique_temp_dir("auto_new_game");
    let save_dir = tmp.join("Save");
    let config_dir = tmp.join("Config");
    fs::create_dir_all(&save_dir).expect("create isolated save dir");
    fs::create_dir_all(&config_dir).expect("create isolated config dir");

    let src_system_sav = data_root.join("Save").join("System.sav");
    if src_system_sav.is_file() {
        fs::copy(&src_system_sav, save_dir.join("System.sav"))
            .expect("copy System.sav into isolated save dir");
    }

    let opts = LaunchOptions {
        data_root: Some(data_root),
        save_dir: Some(save_dir),
        config_dir: Some(config_dir),
        entry: EntryMode::MenuPrimed,
        auto_new_game: true,
        frames: Some(360),
        no_audio: true,
        ..LaunchOptions::default()
    };

    let report = ShellSession::run_headless(&opts).expect("headless auto-new-game must succeed");
    assert_eq!(report.frames_run, 360);
    assert!(
        report.last_sprites >= 4,
        "expected >= 4 sprites in auto-new-game, got {}",
        report.last_sprites
    );
    assert!(
        report.last_texts > 0,
        "expected > 0 rendered text items in auto-new-game, got {}",
        report.last_texts
    );

    eprintln!(
        "headless_auto_new_game stats: frames={} sprites={} texts={} atlas_pages={} avg_frame_us={} max_frame_us={}",
        report.frames_run,
        report.last_sprites,
        report.last_texts,
        report.atlas_pages,
        report.avg_frame_us,
        report.max_frame_us,
    );

    let _ = fs::remove_dir_all(&tmp);
}
