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

use std::ffi::OsString;
use std::process::ExitCode;

#[cfg(not(target_env = "ohos"))]
use wolf_shell::app;
use wolf_shell::cli;
use wolf_shell::lifecycle::{self, ExitReason};
use wolf_shell::session::ShellSession;

const STARTUP_ERROR_DIALOG_TITLE: &str = "妹！生活 ～単色～ - 启动失败";

fn is_non_gui_cli_arg(arg: &OsString) -> bool {
    let raw = arg.to_string_lossy();
    let flag = raw.split_once('=').map_or(raw.as_ref(), |(k, _)| k);
    matches!(
        flag,
        "--headless"
            | "--bench"
            | "--bench-json"
            | "--capture"
            | "--capture-out"
            | "--frames"
            | "--auto-new-game"
            | "--no-error-dialog"
            | "--exit-reason-file"
            | "--help"
            | "-h"
            | "--version"
            | "-V"
    )
}

fn should_show_startup_error_dialog(attached_to_parent_console: bool, args: &[OsString]) -> bool {
    if attached_to_parent_console {
        return false;
    }
    !args.iter().any(is_non_gui_cli_arg)
}

#[cfg(all(
    not(debug_assertions),
    target_os = "windows",
    feature = "windows-subsystem"
))]
#[allow(unsafe_code)]
fn attach_parent_console_once() -> bool {
    use std::sync::OnceLock;

    static ATTACHED: OnceLock<bool> = OnceLock::new();
    *ATTACHED.get_or_init(|| {
        const ATTACH_PARENT_PROCESS: u32 = u32::MAX;

        #[link(name = "kernel32")]
        extern "system" {
            fn AttachConsole(dw_process_id: u32) -> i32;
        }

        // SAFETY: `AttachConsole` is a Win32 kernel32 FFI call that takes a process ID
        // scalar (`ATTACH_PARENT_PROCESS` = `u32::MAX`) and accesses no Rust memory.
        // A zero return value means no parent console was attached (e.g. launched via
        // Explorer or a desktop shortcut).
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) != 0 }
    })
}

#[cfg(all(
    not(debug_assertions),
    target_os = "windows",
    feature = "windows-subsystem"
))]
fn attach_parent_console_if_cli() {
    if std::env::args_os().len() > 1 {
        let _ = attach_parent_console_once();
    }
}

#[cfg(all(
    not(debug_assertions),
    target_os = "windows",
    feature = "windows-subsystem"
))]
fn ensure_parent_console_for_error() -> bool {
    attach_parent_console_once()
}

#[cfg(all(
    not(debug_assertions),
    target_os = "windows",
    feature = "windows-subsystem"
))]
#[allow(unsafe_code)]
fn show_startup_error_dialog(title: &str, message: &str) {
    const MB_OK: u32 = 0x0000_0000;
    const MB_ICONERROR: u32 = 0x0000_0010;

    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(
            hwnd: *mut core::ffi::c_void,
            lp_text: *const u16,
            lp_caption: *const u16,
            u_type: u32,
        ) -> i32;
    }

    let text_wide: Vec<u16> = message
        .encode_utf16()
        .filter(|&u| u != 0)
        .chain(core::iter::once(0))
        .collect();
    let title_wide: Vec<u16> = title
        .encode_utf16()
        .filter(|&u| u != 0)
        .chain(core::iter::once(0))
        .collect();

    // SAFETY: `text_wide` and `title_wide` are NUL-terminated UTF-16 buffers that
    // outlive the synchronous `MessageBoxW` call, and `hwnd` is null (desktop-owned).
    unsafe {
        let _ = MessageBoxW(
            core::ptr::null_mut(),
            text_wide.as_ptr(),
            title_wide.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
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
fn ensure_parent_console_for_error() -> bool {
    true
}

#[cfg(not(all(
    not(debug_assertions),
    target_os = "windows",
    feature = "windows-subsystem"
)))]
fn show_startup_error_dialog(_title: &str, _message: &str) {}

fn report_startup_error(raw_args: &[OsString], stderr_text: &str, dialog_message: &str) {
    let attached_to_parent_console = ensure_parent_console_for_error();
    eprintln!("{stderr_text}");
    if should_show_startup_error_dialog(attached_to_parent_console, raw_args) {
        show_startup_error_dialog(STARTUP_ERROR_DIALOG_TITLE, dialog_message);
    }
}

fn main() -> ExitCode {
    attach_parent_console_if_cli();

    let raw_args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let pre_exit_reason_file = cli::extract_exit_reason_file_from_raw_args(&raw_args);
    lifecycle::init_process(pre_exit_reason_file);
    lifecycle::install_panic_hook();
    lifecycle::set_stage("cli_parse");

    let opts = match cli::parse_args_os(raw_args.iter().cloned()) {
        Ok(opts) => opts,
        Err(err) => {
            lifecycle::record_exit_reason(
                ExitReason::CliError,
                ExitReason::CliError.default_exit_code(),
                &err,
            );
            let stderr_text = format!("wolf-shell: {err}\n\n{}", cli::usage());
            report_startup_error(&raw_args, &stderr_text, &err);
            return ExitCode::FAILURE;
        }
    };

    if opts.exit_reason_file.is_some() {
        lifecycle::set_exit_reason_file(opts.exit_reason_file.clone());
    }

    if opts.help {
        println!("{}", cli::usage());
        lifecycle::record_exit_reason(
            ExitReason::CleanExit,
            ExitReason::CleanExit.default_exit_code(),
            "",
        );
        return ExitCode::SUCCESS;
    }

    if opts.capture.is_some() {
        match ShellSession::run_headless_detailed(&opts) {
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
                lifecycle::record_exit_reason(
                    ExitReason::CleanExit,
                    ExitReason::CleanExit.default_exit_code(),
                    "",
                );
                ExitCode::SUCCESS
            }
            Err((reason, err)) => {
                lifecycle::record_exit_reason(reason, reason.default_exit_code(), &err);
                let stderr_text = format!("wolf-shell: {err}");
                report_startup_error(&raw_args, &stderr_text, &err);
                ExitCode::FAILURE
            }
        }
    } else {
        #[cfg(not(target_env = "ohos"))]
        match app::run_windowed_detailed(opts) {
            Ok(()) => {
                lifecycle::record_exit_reason(
                    ExitReason::CleanExit,
                    ExitReason::CleanExit.default_exit_code(),
                    "",
                );
                ExitCode::SUCCESS
            }
            Err(err) => {
                lifecycle::record_exit_reason(
                    err.reason,
                    err.reason.default_exit_code(),
                    &err.message,
                );
                let stderr_text = format!("wolf-shell: {}", err.message);
                report_startup_error(&raw_args, &stderr_text, &err.message);
                ExitCode::FAILURE
            }
        }
        #[cfg(target_env = "ohos")]
        {
            let _ = opts;
            let err = "OHOS native ArkTS host entry is not implemented yet (Phase 2)";
            lifecycle::record_exit_reason(
                ExitReason::StartupError,
                ExitReason::StartupError.default_exit_code(),
                err,
            );
            report_startup_error(&raw_args, &format!("wolf-shell: {err}"), err);
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn startup_error_dialog_shows_only_for_unattached_gui_launches() {
        // Double-click from Explorer (no parent console, no args) -> show dialog.
        assert!(should_show_startup_error_dialog(false, &[]));
        // Desktop shortcut with GUI launch options -> show dialog.
        assert!(should_show_startup_error_dialog(
            false,
            &os_args(&["--data-root", "Data", "--fullscreen"])
        ));
        // Attached parent console -> never show dialog.
        assert!(!should_show_startup_error_dialog(true, &[]));
        assert!(!should_show_startup_error_dialog(
            true,
            &os_args(&["--data-root", "Data"])
        ));
    }

    #[test]
    fn startup_error_dialog_is_suppressed_for_headless_cli_and_batch_flags() {
        for case in [
            &["--headless"][..],
            &["--bench"][..],
            &["--bench-json", "out.json"][..],
            &["--bench-json=out.json"][..],
            &["--capture", "shot.png"][..],
            &["--capture=shot.png"][..],
            &["--capture-out", "shot.png"][..],
            &["--capture-out=shot.png"][..],
            &["--frames", "120"][..],
            &["--frames=120"][..],
            &["--auto-new-game"][..],
            &["--no-error-dialog"][..],
            &["--exit-reason-file", "exit.json"][..],
            &["--exit-reason-file=exit.json"][..],
            &["--data-root", "Data", "--no-error-dialog"][..],
            &["--data-root", "Data", "--exit-reason-file=exit.json"][..],
            &["--help"][..],
            &["-h"][..],
            &["--version"][..],
            &["-V"][..],
            &["--data-root", "Data", "--capture=shot.png"][..],
        ] {
            assert!(
                !should_show_startup_error_dialog(false, &os_args(case)),
                "args {case:?} must suppress startup error dialog"
            );
        }
    }
}
