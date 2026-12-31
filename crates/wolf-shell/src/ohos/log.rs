//! Minimal HiLog wrapper for OHOS diagnostics (`hdc hilog -T WolfShell`).

use std::ffi::CString;

use super::ffi;

const DOMAIN: u32 = 0x00D0;
const TAG: &[u8] = b"WolfShell\0";

#[allow(unsafe_code)]
fn log_msg(level: i32, message: &str) {
    let Ok(cmsg) = CString::new(message.replace('\0', " ")) else {
        return;
    };
    // SAFETY: `TAG` and `cmsg` are valid NUL-terminated UTF-8 strings that outlive
    // the synchronous `OH_LOG_PrintMsg` call.
    unsafe {
        let _ = ffi::OH_LOG_PrintMsg(
            ffi::LOG_APP,
            level,
            DOMAIN,
            TAG.as_ptr().cast(),
            cmsg.as_ptr(),
        );
    }
}

pub fn info(message: &str) {
    log_msg(ffi::LOG_INFO, message);
}

pub fn warn(message: &str) {
    log_msg(ffi::LOG_WARN, message);
}

pub fn error(message: &str) {
    log_msg(ffi::LOG_ERROR, message);
}
