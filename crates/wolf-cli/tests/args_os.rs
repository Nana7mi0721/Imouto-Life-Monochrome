//! The CLI entry points must accept non-Unicode Windows paths.
//!
//! `std::env::args()` panics on a non-UTF-8 argument. These black-box checks pass a
//! non-Unicode `OsString` through the real binary; `--help` proves the parser reached
//! the help branch without panicking.

use std::ffi::OsString;
use std::process::Command;

fn non_utf8_arg() -> OsString {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        // An unpaired surrogate is not valid UTF-16 and therefore has no UTF-8 form.
        OsString::from_wide(&[0xD800, 0x4E2D, 0x6587])
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(vec![b'x', 0xFF, b'y'])
    }
}

fn run(args: impl IntoIterator<Item = OsString>) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_wolf-cli"))
        .args(args)
        .output()
        .expect("failed to run wolf-cli")
}

#[test]
fn help_accepts_a_non_utf8_root_path() {
    let output = run([
        OsString::from("--root"),
        non_utf8_arg(),
        OsString::from("--help"),
    ]);
    assert!(output.status.success(), "status: {:?}", output.status);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("USAGE"));
}

#[test]
fn clean_data_help_accepts_a_non_utf8_input_path() {
    let output = run([
        OsString::from("clean-data"),
        OsString::from("--in"),
        non_utf8_arg(),
        OsString::from("--help"),
    ]);
    assert!(output.status.success(), "status: {:?}", output.status);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("clean-data"));
}

#[test]
fn unknown_non_utf8_option_is_reported_not_a_panic() {
    let output = run([non_utf8_arg()]);
    assert_eq!(output.status.code(), Some(2), "status: {:?}", output.status);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unknown flag"), "stderr: {stderr}");
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
}

#[test]
fn missing_or_invalid_flag_values_exit_with_code_2() {
    let cases: &[&[&str]] = &[
        &["--root"],
        &["--event"],
        &["--event", "notanumber"],
        &["--frames"],
        &["--frames", "abc"],
        &["--until"],
        &["--out"],
        &["--answer"],
        &["--answer-delay", "bad"],
        &["--pointer", "10,bad"],
        &["--press-frame"],
        &["--key-frame", "10"],
        &["--press-every", "0:10"],
        &["--watch"],
        &["--watch-var", "bad"],
        &["--watch-start"],
        &["--format", "yaml"],
        &["--map"],
        &["--map-run"],
        &["--auto-events", "maybe"],
        &["--page", "-1"],
        &["--engine-events", "48,bad"],
        &["--load-save"],
        &["--scale"],
        &["--clock", "2026-06-15-99"],
        &["--hotkeys"],
        &["--translation"],
        &["--template"],
        &["--check"],
        &["--mod"],
        &["--debug-var"],
        &["--filter"],
        &["--wolf"],
        &["--var", "bad"],
        &["--self", "bad"],
        &["--db", "bad"],
        &["--print-var"],
        &["--print-self", "bad"],
        &["verify", "extra"],
    ];

    for case in cases {
        let output = run(case.iter().map(OsString::from));
        assert_eq!(
            output.status.code(),
            Some(2),
            "expected exit 2 for {case:?}, got {:?}, stderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.trim().is_empty(),
            "expected non-empty stderr for {case:?}"
        );
    }
}

#[test]
fn help_documents_allow_bad_checksum_flag() {
    let output = run([OsString::from("--help")]);
    assert!(output.status.success(), "status: {:?}", output.status);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("--allow-bad-checksum"),
        "help must document --allow-bad-checksum:\n{stdout}"
    );
}
