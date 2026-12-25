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
fn attach_parent_console_if_cli() {
    if std::env::args_os().len() <= 1 {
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

#[cfg(not(all(
    not(debug_assertions),
    target_os = "windows",
    feature = "windows-subsystem"
)))]
fn attach_parent_console_if_cli() {}

fn main() -> ExitCode {
    attach_parent_console_if_cli();

    let opts = match cli::parse_args(std::env::args().skip(1)) {
        Ok(opts) => opts,
        Err(err) => {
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
                println!(
                    "headless: frames={} sprites={} texts={} atlas_pages={} avg_frame_us={} max_frame_us={}",
                    report.frames_run,
                    report.last_sprites,
                    report.last_texts,
                    report.atlas_pages,
                    report.avg_frame_us,
                    report.max_frame_us,
                );
                if let Some(path) = report.captured_path {
                    println!("capture: {}", path.display());
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("wolf-shell: {err}");
                ExitCode::FAILURE
            }
        }
    } else {
        match app::run_windowed(opts) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("wolf-shell: {err}");
                ExitCode::FAILURE
            }
        }
    }
}
