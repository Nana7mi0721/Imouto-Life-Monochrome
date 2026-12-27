//! Shared mobile host constants and `mobile_host` re-exports.

pub use crate::mobile_host::{
    host_bridge, lock_host_bridge, AndroidAudioState, MobileAudioState, MobileHostBridge,
    MobilePickerAction, MobilePickerKind, MobilePickerOutcome, PickerRequestQueue,
    RawPickerCallback, SafExportResult, SafImportResult, SafeAreaInsets,
};

/// Mobile platforms (`Android` and `iOS`) report `IS_MOBILE = true`.
pub const IS_MOBILE: bool = true;

/// Mobile platforms do not support desktop runtime window icons.
pub const SUPPORTS_WINDOW_ICON: bool = false;

/// Mobile platforms do not persist desktop window geometry.
pub const PERSISTS_WINDOW_RECT: bool = false;

/// Mobile platforms use async native document pickers rather than desktop dialogs.
pub const USES_NATIVE_DESKTOP_DIALOG: bool = false;
