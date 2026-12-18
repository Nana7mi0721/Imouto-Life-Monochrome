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
