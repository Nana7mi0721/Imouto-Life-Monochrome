#![deny(unsafe_code)]

mod m12;

mod android_staging_recovery;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod deck_controls;
mod device_resume;
mod headless_smoke;
mod import_recovery;
mod import_validation;
mod linux_desktop;
mod long_session;
mod m2a_parity;
mod macos_desktop;
mod platform_paths;
mod shell_contracts;
mod stability_observability;
mod upgrade_paths;
mod windows_startup;
