//! Local wall-clock reader for `wolf-shell` (`Sys77..82` date/time variables).
//!
//! The retail WOLF engine reads local time via Win32 `GetLocalTime` so the game's
//! day counter (`Sys79`) rolls over at *local* midnight rather than UTC midnight.
//! Because `wolf-game` forbids `unsafe` code, `wolf-shell` owns the platform FFI
//! calls here behind localized `#[allow(unsafe_code)]` blocks and installs
//! [`now_local`] into `wolf-game` during session startup.

use wolf_game::LocalDateTime;

/// Installs [`now_local`] as `wolf-game`'s process-wide local wall-clock reader.
///
/// Idempotent: subsequent calls after the first installation are harmless no-ops.
pub fn install() {
    let _ = wolf_game::install_local_clock(now_local);
}

/// Returns the current local wall-clock date and time using native OS APIs with
/// zero external crate dependencies.
#[must_use]
pub fn now_local() -> LocalDateTime {
    platform::now_local()
}

#[cfg(windows)]
mod platform {
    use wolf_game::LocalDateTime;

    /// Win32 `SYSTEMTIME` layout in the exact field order filled by `GetLocalTime`.
    #[repr(C)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }

    #[allow(unsafe_code)]
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(system_time: *mut SystemTime);
    }

    pub(super) fn now_local() -> LocalDateTime {
        let mut raw = SystemTime {
            year: 0,
            month: 0,
            day_of_week: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            milliseconds: 0,
        };

        #[allow(unsafe_code)]
        // SAFETY: `GetLocalTime` writes into a valid, stack-allocated, properly
        // aligned `#[repr(C)]` `SYSTEMTIME` struct and retains no pointer after return.
        unsafe {
            GetLocalTime(&mut raw);
        }

        LocalDateTime::fixed(
            i32::from(raw.year),
            i32::from(raw.month),
            i32::from(raw.day),
            i32::from(raw.hour),
            i32::from(raw.minute),
            i32::from(raw.second),
        )
    }
}

#[cfg(unix)]
mod platform {
    use std::ffi::{c_char, c_int, c_long};
    use std::ptr;

    use wolf_game::LocalDateTime;

    /// POSIX `time_t` aligned with target libc ABIs (prefer adding `libc::time_t`
    /// if `libc` is ever added as a dependency):
    /// - 64-bit Unix, Linux x32, `riscv32`, musl >= 1.2, OHOS, NetBSD, OpenBSD: `i64`
    /// - Other 32-bit Unix (e.g. 32-bit Android Bionic, 32-bit Linux glibc x86/arm): `c_long`
    #[cfg(any(
        target_pointer_width = "64",
        target_arch = "x86_64",
        target_arch = "riscv32",
        target_env = "musl",
        target_env = "ohos",
        target_os = "netbsd",
        target_os = "openbsd",
    ))]
    type TimeT = i64;
    #[cfg(not(any(
        target_pointer_width = "64",
        target_arch = "x86_64",
        target_arch = "riscv32",
        target_env = "musl",
        target_env = "ohos",
        target_os = "netbsd",
        target_os = "openbsd",
    )))]
    type TimeT = c_long;

    #[cfg(all(target_arch = "x86_64", target_pointer_width = "32"))]
    type TmGmtoff = i64;
    #[cfg(not(all(target_arch = "x86_64", target_pointer_width = "32")))]
    type TmGmtoff = c_long;

    /// POSIX `struct tm` layout including the BSD/glibc/Bionic/musl `tm_gmtoff` and
    /// `tm_zone` trailing fields so `localtime_r` never writes past the buffer.
    #[repr(C)]
    struct Tm {
        tm_sec: c_int,
        tm_min: c_int,
        tm_hour: c_int,
        tm_mday: c_int,
        tm_mon: c_int,
        tm_year: c_int,
        tm_wday: c_int,
        tm_yday: c_int,
        tm_isdst: c_int,
        tm_gmtoff: TmGmtoff,
        tm_zone: *const c_char,
    }

    #[allow(unsafe_code)]
    extern "C" {
        fn time(tloc: *mut TimeT) -> TimeT;
        fn localtime_r(timep: *const TimeT, result: *mut Tm) -> *mut Tm;
    }

    pub(super) fn now_local() -> LocalDateTime {
        let mut out = Tm {
            tm_sec: 0,
            tm_min: 0,
            tm_hour: 0,
            tm_mday: 0,
            tm_mon: 0,
            tm_year: 0,
            tm_wday: 0,
            tm_yday: 0,
            tm_isdst: 0,
            tm_gmtoff: 0,
            tm_zone: ptr::null(),
        };

        #[allow(unsafe_code)]
        // SAFETY: `time(null)` returns the current epoch timestamp without dereferencing
        // the pointer. `localtime_r` is thread-safe, reads `epoch`, writes into the
        // stack-allocated `#[repr(C)]` `Tm` buffer, and returns either `&mut out` or null.
        let ok = unsafe {
            let epoch = time(ptr::null_mut());
            !localtime_r(&epoch, &mut out).is_null()
        };

        if !ok {
            return LocalDateTime::fixed(1970, 1, 1, 0, 0, 0);
        }

        LocalDateTime::fixed(
            out.tm_year + 1900,
            out.tm_mon + 1,
            out.tm_mday,
            out.tm_hour,
            out.tm_min,
            out.tm_sec,
        )
    }
}

#[cfg(not(any(windows, unix)))]
mod platform {
    use wolf_game::LocalDateTime;

    pub(super) fn now_local() -> LocalDateTime {
        LocalDateTime::fixed(1970, 1, 1, 0, 0, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_local_returns_plausible_wall_clock_components() {
        let dt = now_local();
        assert!(
            (2020..=2100).contains(&dt.year()),
            "unexpected local year: {}",
            dt.year()
        );
        assert!(
            (1..=12).contains(&dt.month()),
            "unexpected local month: {}",
            dt.month()
        );
        assert!(
            (1..=31).contains(&dt.day()),
            "unexpected local day: {}",
            dt.day()
        );
        assert!(
            (0..=23).contains(&dt.hour()),
            "unexpected local hour: {}",
            dt.hour()
        );
        assert!(
            (0..=59).contains(&dt.minute()),
            "unexpected local minute: {}",
            dt.minute()
        );
        assert!(
            (0..=60).contains(&dt.second()),
            "unexpected local second: {}",
            dt.second()
        );
    }

    #[test]
    fn install_local_clock_is_idempotent() {
        install();
        install();
    }
}
