//! Integration tests for `wolf-shell` W1/W2/W3/W4 stability and observability contracts:
//! full `flight_recorder.log` lifecycle milestones, `--exit-reason-file`, `--no-error-dialog`,
//! and `--bench-state-file`.

#![deny(unsafe_code)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use wolf_shell::flight_recorder::{CLEAN_EXIT_MARKER, FLIGHT_LOG_FILENAME};

fn unique_temp_dir(label: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "wolf_shell_observability_{label}_{}_{}",
        std::process::id(),
        n
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test directory");
    dir
}

#[test]
fn cli_error_writes_exit_reason_json_without_blocking() {
    let dir = unique_temp_dir("cli_error");
    let exit_reason_path = dir.join("exit_cli_error.json");

    let output = Command::new(env!("CARGO_BIN_EXE_wolf-shell"))
        .arg("--exit-reason-file")
        .arg(&exit_reason_path)
        .arg("--window-size")
        .arg("not-a-size")
        .output()
        .expect("spawn wolf-shell");

    assert!(
        !output.status.success(),
        "invalid --window-size must exit non-zero"
    );
    let json = fs::read_to_string(&exit_reason_path).expect("read exit reason json");
    assert!(
        json.contains("\"reason\": \"cli_error\""),
        "expected cli_error in exit reason json: {json}"
    );
    assert!(
        json.contains("\"exit_code\": 1"),
        "expected exit_code 1 in exit reason json: {json}"
    );
    assert!(
        json.contains("\"last_stage\": \"cli_parse\""),
        "expected cli_parse last_stage in exit reason json: {json}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn session_open_error_writes_exit_reason_json_without_blocking() {
    let dir = unique_temp_dir("session_open_error");
    let exit_reason_path = dir.join("exit_session_open_error.json");
    let missing_data = dir.join("missing_data_root");

    let output = Command::new(env!("CARGO_BIN_EXE_wolf-shell"))
        .arg("--data-root")
        .arg(&missing_data)
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--no-error-dialog")
        .arg("--exit-reason-file")
        .arg(&exit_reason_path)
        .output()
        .expect("spawn wolf-shell");

    assert!(
        !output.status.success(),
        "missing data root must exit non-zero"
    );
    let json = fs::read_to_string(&exit_reason_path).expect("read exit reason json");
    assert!(
        json.contains("\"reason\": \"session_open_error\""),
        "expected session_open_error in exit reason json: {json}"
    );
    assert!(
        json.contains("\"exit_code\": 1"),
        "expected exit_code 1 in exit reason json: {json}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn headless_capture_records_full_flight_stages_exit_reason_and_bench_state() {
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

    let tmp = unique_temp_dir("headless_full");
    let save_dir = tmp.join("Save");
    let config_dir = tmp.join("Config");
    let capture_path = tmp.join("frame.png");
    let exit_reason_path = tmp.join("exit_reason.json");
    let bench_state_path = tmp.join("bench_state.json");
    fs::create_dir_all(&save_dir).expect("create isolated save dir");
    fs::create_dir_all(&config_dir).expect("create isolated config dir");

    let src_system_sav = data_root.join("Save").join("System.sav");
    if src_system_sav.is_file() {
        fs::copy(&src_system_sav, save_dir.join("System.sav"))
            .expect("copy System.sav into isolated save dir");
    }

    let output = Command::new(env!("CARGO_BIN_EXE_wolf-shell"))
        .arg("--data-root")
        .arg(&data_root)
        .arg("--save-dir")
        .arg(&save_dir)
        .arg("--config-dir")
        .arg(&config_dir)
        .arg("--entry")
        .arg("menu")
        .arg("--frames")
        .arg("10")
        .arg("--capture")
        .arg(&capture_path)
        .arg("--no-audio")
        .arg("--no-error-dialog")
        .arg("--exit-reason-file")
        .arg(&exit_reason_path)
        .arg("--bench-state-file")
        .arg(&bench_state_path)
        .output()
        .expect("spawn wolf-shell headless");

    assert!(
        output.status.success(),
        "wolf-shell headless failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let flight_log =
        fs::read_to_string(config_dir.join(FLIGHT_LOG_FILENAME)).expect("read flight_recorder.log");
    for expected in [
        "open entry=menu headless=true",
        "game_data_loaded",
        "font_loaded primary=",
        "audio_init_done enabled=false",
        "boot_done entry=menu",
        "renderer_init_begin",
        "renderer_init_done backend=",
        "first_frame_done",
        "shutdown reason=frames_limit",
        CLEAN_EXIT_MARKER,
    ] {
        assert!(
            flight_log.contains(expected),
            "flight_recorder.log missing '{expected}':\n{flight_log}"
        );
    }

    let exit_json = fs::read_to_string(&exit_reason_path).expect("read exit_reason.json");
    assert!(
        exit_json.contains("\"reason\": \"clean_exit\""),
        "unexpected exit_reason.json: {exit_json}"
    );
    assert!(
        exit_json.contains("\"exit_code\": 0"),
        "unexpected exit_code in exit_reason.json: {exit_json}"
    );
    assert!(
        exit_json.contains("\"last_stage\": \"first_frame_done\""),
        "unexpected last_stage in exit_reason.json: {exit_json}"
    );

    let state_json = fs::read_to_string(&bench_state_path).expect("read bench_state.json");
    assert!(
        state_json.contains("\"phase\":")
            && state_json.contains("\"frame_index\":")
            && state_json.contains("\"on_title\": true")
            && state_json.contains("\"elapsed_ms\":"),
        "unexpected bench_state.json: {state_json}"
    );

    let _ = fs::remove_dir_all(&tmp);
}
