//! Entry point for the standalone `wolf-shell` binary.
//!
//! Parses `LaunchOptions`, dispatches `--capture` runs through the offscreen headless
//! bench/capture driver, and launches the interactive desktop `winit` event loop otherwise.

#![cfg_attr(
    all(
        not(debug_assertions),
        target_os = "windows",
        feature = "windows-subsystem"
    ),
    windows_subsystem = "windows"
)]
#![deny(unsafe_code)]

use std::process::ExitCode;

use wolf_shell::app;
use wolf_shell::cli;
use wolf_shell::session::ShellSession;

#[cfg(all(
    not(debug_assertions),
    target_os = "windows",
    feature = "windows-subsystem"
))]
#[allow(unsafe_code)]
fn attach_parent_console_once() {
    use std::sync::atomic::{AtomicBool, Ordering};

    static ATTEMPTED: AtomicBool = AtomicBool::new(false);
    if ATTEMPTED.swap(true, Ordering::Relaxed) {
        return;
    }

    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;

    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
    }

    // SAFETY: `AttachConsole` is a Win32 kernel32 FFI call that takes a process ID
    // scalar (`ATTACH_PARENT_PROCESS` = `u32::MAX`) and accesses no Rust memory.
    // Failure (return value 0, e.g. launched via shortcut without a parent console)
    // is intentionally ignored.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(all(
    not(debug_assertions),
    target_os = "windows",
    feature = "windows-subsystem"
))]
fn attach_parent_console_if_cli() {
    if std::env::args_os().len() > 1 {
        attach_parent_console_once();
    }
}

#[cfg(all(
    not(debug_assertions),
    target_os = "windows",
    feature = "windows-subsystem"
))]
fn ensure_parent_console_for_error() {
    attach_parent_console_once();
}

#[cfg(not(all(
    not(debug_assertions),
    target_os = "windows",
    feature = "windows-subsystem"
)))]
fn attach_parent_console_if_cli() {}

#[cfg(not(all(
    not(debug_assertions),
    target_os = "windows",
    feature = "windows-subsystem"
)))]
fn ensure_parent_console_for_error() {}

fn main() -> ExitCode {
    attach_parent_console_if_cli();

    let opts = match cli::parse_args_os(std::env::args_os().skip(1)) {
        Ok(opts) => opts,
        Err(err) => {
            ensure_parent_console_for_error();
            eprintln!("wolf-shell: {err}\n\n{}", cli::usage());
            return ExitCode::FAILURE;
        }
    };

    if opts.help {
        println!("{}", cli::usage());
        return ExitCode::SUCCESS;
    }

    if opts.capture.is_some() {
        match ShellSession::run_headless(&opts) {
            Ok(report) => {
                let peak_rss_suffix = match report.peak_rss_bytes {
                    Some(bytes) => format!(" peak_rss_mb={:.1}", bytes as f64 / (1024.0 * 1024.0)),
                    None => String::new(),
                };
                let bench_json_suffix = match report.bench_json_path.as_ref() {
                    Some(path) => format!(" bench_json={}", path.display()),
                    None => String::new(),
                };
                println!(
                    "headless: frames={} sprites={} texts={} atlas_pages={} startup_ms={:.2} avg_frame_us={} p99_us={} max_frame_us={} 1%_low_fps={:.1} spikes={}{}{}",
                    report.frames_run,
                    report.last_sprites,
                    report.last_texts,
                    report.atlas_pages,
                    report.startup_ms,
                    report.avg_frame_us,
                    report.p99_frame_us,
                    report.max_frame_us,
                    report.one_percent_low_fps,
                    report.perf_spike_count,
                    peak_rss_suffix,
                    bench_json_suffix,
                );
                if let Some(path) = report.captured_path {
                    println!("capture: {}", path.display());
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                ensure_parent_console_for_error();
                eprintln!("wolf-shell: {err}");
                ExitCode::FAILURE
            }
        }
    } else {
        match app::run_windowed(opts) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                ensure_parent_console_for_error();
                eprintln!("wolf-shell: {err}");
                ExitCode::FAILURE
            }
        }
    }
}
