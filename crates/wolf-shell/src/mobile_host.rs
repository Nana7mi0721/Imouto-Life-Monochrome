//! Cross-mobile host state and queues shared by Android (JNI / `MainActivity`) and
//! iOS (`extern "C"` ObjC callbacks), plus pure picker-result normalization.
//!
//! Zero `unsafe` on every platform so lifecycle, audio interruption, safe-area,
//! memory-warning, and picker state machines unit-test on desktop hosts. Platform
//! FFI entry points live in `android_entry` and `ios_entry` and only forward into
//! this module under short mutex locks.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// 原始错误可能包含沙箱路径或资源文件名，只允许固定文案进入启动页。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobileStartupError {
    Storage,
    Preparation,
    GameData,
    Session,
}

impl MobileStartupError {
    pub fn session(error: &str) -> Self {
        if error.starts_with("无法加载游戏资源") || error.starts_with("cannot load game data from ")
        {
            Self::GameData
        } else {
            Self::Session
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Storage => "无法访问应用存储。请检查设备存储空间后重试。",
            Self::Preparation => "游戏资源准备失败。请检查可用空间和安装包完整性。",
            Self::GameData => "无法加载游戏资源。请确认已安装包含完整数据的版本。",
            Self::Session => "游戏初始化失败。请检查可用空间后重启应用。",
        }
    }
}

/// iOS `wolf_ios_notify_lifecycle` states (mirrors `UIApplication` notifications).
pub const IOS_LIFECYCLE_WILL_RESIGN_ACTIVE: i32 = 0;
pub const IOS_LIFECYCLE_DID_ENTER_BACKGROUND: i32 = 1;
pub const IOS_LIFECYCLE_WILL_ENTER_FOREGROUND: i32 = 2;
pub const IOS_LIFECYCLE_DID_BECOME_ACTIVE: i32 = 3;
pub const IOS_LIFECYCLE_MEMORY_WARNING: i32 = 4;

/// `OnTrimMemory` compatible level used for iOS `DidReceiveMemoryWarning`.
pub const IOS_MEMORY_WARNING_TRIM_LEVEL: i32 = 10;

/// An armed picker older than this is treated as abandoned so a missed native
/// callback cannot lock save import/export for the rest of the session.
pub const IOS_PICKER_STALE_AFTER: Duration = Duration::from_secs(600);
const IOS_PICKER_CALLBACK_CAP: usize = 16;
const IOS_PICKER_KIND_CAP: usize = 64;

pub const IOS_PICKER_STATUS_OK: i32 = 0;
pub const IOS_PICKER_STATUS_CANCELLED: i32 = 1;
pub const IOS_PICKER_STATUS_ERROR: i32 = 2;

/// Display cutout / safe-area insets in physical pixels reported by the host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SafeAreaInsets {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Path-based import result delivered by Android SAF or iOS `DocumentPicker`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafImportResult {
    pub display_name: String,
    pub staged_path: Option<PathBuf>,
    pub error: Option<String>,
}

/// Result payload for a mobile export completion callback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafExportResult {
    pub success: bool,
    pub error: Option<String>,
}

/// Effective audio playback policy derived from host lifecycle, focus/interruption,
/// and output-route (becoming-noisy) signals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AndroidAudioState {
    #[default]
    Active,
    Ducked,
    PausedByFocus,
    PausedByNoisy,
    PausedByLifecycle,
}

/// Generic alias for cross-mobile callers.
pub type MobileAudioState = AndroidAudioState;

/// Async save-picker action queued by `ShellSession` for the host event loop.
/// Both Android SAF and iOS `UIDocumentPickerViewController` consume this type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MobilePickerAction {
    Import,
    Export {
        suggested_name: String,
        staged_path: PathBuf,
    },
}

/// Single-slot async picker request queue matching the legacy
/// `Option<PendingSafAction>` replace-on-retrigger semantics.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PickerRequestQueue {
    pending: Option<MobilePickerAction>,
}

impl PickerRequestQueue {
    pub fn push(&mut self, action: MobilePickerAction) {
        self.pending = Some(action);
    }

    pub fn pop(&mut self) -> Option<MobilePickerAction> {
        self.pending.take()
    }

    pub fn clear(&mut self) -> Option<MobilePickerAction> {
        self.pending.take()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.pending.is_none()
    }

    #[must_use]
    pub const fn is_some(&self) -> bool {
        self.pending.is_some()
    }

    #[must_use]
    pub const fn as_ref(&self) -> Option<&MobilePickerAction> {
        self.pending.as_ref()
    }
}

/// Kind of an armed iOS document-picker request so a late callback maps to import
/// or export without trusting untrusted path text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MobilePickerKind {
    Import,
    Export,
}

/// Raw `(request_id, path, status)` callback delivered by `wolf_ios_picker_result`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawPickerCallback {
    pub request_id: u64,
    pub path: String,
    pub status: i32,
}

/// Normalized picker outcome consumed by `ShellSession`'s shared import/export
/// validation, atomic unpack, backup, modal, and toast handlers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MobilePickerOutcome {
    Import(SafImportResult),
    Export(SafExportResult),
}

/// Result of enqueueing a raw picker callback, listing callbacks discarded as
/// duplicates or overflow so the caller can clean their temp files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PushPickerCallbackResult {
    pub queued: bool,
    pub discarded: Vec<RawPickerCallback>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActivePickerArm {
    request_id: u64,
    kind: MobilePickerKind,
    armed_at: Instant,
}

static NEXT_MOBILE_PICKER_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

/// Synchronized cross-mobile state bridged between host callbacks and the Rust
/// `wolf-shell` event loop.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MobileHostBridge {
    safe_area_insets: SafeAreaInsets,
    activity_paused: bool,
    audio_focus_paused: bool,
    audio_focus_ducked: bool,
    audio_noisy_paused: bool,
    pending_noisy_notice: bool,
    pending_import_uri: Option<String>,
    pending_export_uri: Option<String>,
    pending_saf_import: Option<SafImportResult>,
    pending_saf_export: Option<SafExportResult>,
    pending_back_presses: u32,
    pending_trim_memory_level: Option<i32>,
    app_suspended: bool,
    audio_interruption_paused: bool,
    audio_route_needs_restart: bool,
    memory_warning_pending: bool,
    picker_requests: PickerRequestQueue,
    active_picker: Option<ActivePickerArm>,
    picker_kinds: BTreeMap<u64, MobilePickerKind>,
    picker_callbacks: VecDeque<RawPickerCallback>,
}

/// Compatibility alias so Android callers and tests use the original name.
pub type AndroidHostBridge = MobileHostBridge;

impl MobileHostBridge {
    pub fn set_safe_area_insets(&mut self, insets: SafeAreaInsets) {
        self.safe_area_insets = insets;
    }

    #[must_use]
    pub const fn safe_area_insets(&self) -> SafeAreaInsets {
        self.safe_area_insets
    }

    pub fn set_activity_paused(&mut self, paused: bool) {
        if self.activity_paused && !paused {
            self.audio_noisy_paused = false;
            self.pending_noisy_notice = false;
        }
        self.activity_paused = paused;
        if paused {
            self.audio_focus_ducked = false;
        }
    }

    #[must_use]
    pub const fn is_activity_paused(&self) -> bool {
        self.activity_paused
    }

    pub fn set_audio_focus_paused(&mut self, paused: bool) {
        self.audio_focus_paused = paused;
        if paused {
            self.audio_focus_ducked = false;
        }
    }

    #[must_use]
    pub const fn is_audio_focus_paused(&self) -> bool {
        self.audio_focus_paused
    }

    pub fn set_audio_focus(&mut self, paused: bool, ducked: bool) {
        self.audio_focus_paused = paused;
        self.audio_focus_ducked = !paused && ducked;
    }

    pub fn on_audio_becoming_noisy(&mut self) {
        self.audio_noisy_paused = true;
        self.audio_focus_ducked = false;
        self.pending_noisy_notice = true;
    }

    pub fn set_audio_noisy_paused(&mut self, paused: bool) {
        if paused {
            self.on_audio_becoming_noisy();
        } else {
            self.audio_noisy_paused = false;
            self.pending_noisy_notice = false;
        }
    }

    #[must_use]
    pub const fn is_audio_noisy_paused(&self) -> bool {
        self.audio_noisy_paused
    }

    pub fn clear_noisy_pause(&mut self) -> bool {
        let was_noisy = self.audio_noisy_paused;
        self.audio_noisy_paused = false;
        self.pending_noisy_notice = false;
        was_noisy
    }

    pub fn request_resume_after_noisy(&mut self) -> bool {
        if !self.audio_noisy_paused {
            return false;
        }
        self.audio_noisy_paused = false;
        self.pending_noisy_notice = false;
        !self.should_pause_audio()
    }

    pub fn take_noisy_pause_notice(&mut self) -> bool {
        std::mem::replace(&mut self.pending_noisy_notice, false)
    }

    #[must_use]
    pub const fn should_pause_audio(&self) -> bool {
        self.activity_paused
            || self.audio_focus_paused
            || self.audio_noisy_paused
            || self.app_suspended
            || self.audio_interruption_paused
    }

    #[must_use]
    pub const fn is_audio_focus_ducked(&self) -> bool {
        self.audio_focus_ducked && !self.should_pause_audio()
    }

    #[must_use]
    pub const fn audio_state(&self) -> AndroidAudioState {
        if self.activity_paused || self.app_suspended {
            AndroidAudioState::PausedByLifecycle
        } else if self.audio_focus_paused || self.audio_interruption_paused {
            AndroidAudioState::PausedByFocus
        } else if self.audio_noisy_paused {
            AndroidAudioState::PausedByNoisy
        } else if self.audio_focus_ducked {
            AndroidAudioState::Ducked
        } else {
            AndroidAudioState::Active
        }
    }

    // Cross-mobile audio / lifecycle contract used by iOS and host tests.

    /// Unified `audio_paused` accessor (`true` when any host reason pauses audio).
    #[must_use]
    pub const fn audio_paused(&self) -> bool {
        self.should_pause_audio()
    }

    /// Unified `audio_ducked` accessor.
    #[must_use]
    pub const fn audio_ducked(&self) -> bool {
        self.is_audio_focus_ducked()
    }

    /// Unified `becoming_noisy` flag (output route lost / unplugged).
    #[must_use]
    pub const fn becoming_noisy(&self) -> bool {
        self.audio_noisy_paused
    }

    pub fn set_app_suspended(&mut self, suspended: bool) {
        self.app_suspended = suspended;
        if suspended {
            self.audio_focus_ducked = false;
        }
    }

    #[must_use]
    pub const fn is_app_suspended(&self) -> bool {
        self.app_suspended
    }

    /// Applies `wolf_ios_notify_lifecycle(state)` semantics without blocking.
    pub fn apply_ios_lifecycle(&mut self, state: i32) {
        match state {
            IOS_LIFECYCLE_WILL_RESIGN_ACTIVE | IOS_LIFECYCLE_DID_ENTER_BACKGROUND => {
                self.app_suspended = true;
                self.set_activity_paused(true);
            }
            IOS_LIFECYCLE_WILL_ENTER_FOREGROUND => {
                self.app_suspended = true;
            }
            IOS_LIFECYCLE_DID_BECOME_ACTIVE => {
                self.app_suspended = false;
                self.set_activity_paused(false);
                // Preserve ShouldResume == NO until interruption ends or foreground tap resumes.
            }
            IOS_LIFECYCLE_MEMORY_WARNING => {
                self.notify_memory_warning();
            }
            _ => {}
        }
    }

    /// Applies `AVAudioSession` interruption notification.
    pub fn notify_audio_interruption(&mut self, began: bool, should_resume: bool) {
        if began {
            self.audio_interruption_paused = true;
            self.audio_focus_ducked = false;
        } else if should_resume {
            self.audio_interruption_paused = false;
            self.audio_route_needs_restart = true;
        }
    }

    /// Foreground user interaction clears a non-`ShouldResume` interruption pause.
    pub fn request_resume_after_interruption(&mut self) -> bool {
        if !self.audio_interruption_paused {
            return false;
        }
        self.audio_interruption_paused = false;
        self.audio_route_needs_restart = true;
        !self.should_pause_audio()
    }

    #[must_use]
    pub const fn is_audio_interruption_paused(&self) -> bool {
        self.audio_interruption_paused
    }

    /// `AVAudioSessionRouteChangeReasonOldDeviceUnavailable`: pause immediately,
    /// surface a tap-to-resume notice, and flag output stream rebuild.
    pub fn notify_audio_route_lost(&mut self) {
        self.audio_route_needs_restart = true;
        self.on_audio_becoming_noisy();
    }

    #[must_use]
    pub const fn audio_route_needs_restart(&self) -> bool {
        self.audio_route_needs_restart
    }

    pub fn take_audio_route_needs_restart(&mut self) -> bool {
        std::mem::replace(&mut self.audio_route_needs_restart, false)
    }

    pub fn notify_memory_warning(&mut self) {
        self.memory_warning_pending = true;
        self.push_trim_memory(IOS_MEMORY_WARNING_TRIM_LEVEL);
    }

    pub fn take_memory_warning(&mut self) -> bool {
        std::mem::replace(&mut self.memory_warning_pending, false)
    }

    // Shared async picker request queue.

    pub fn push_picker_request(&mut self, action: MobilePickerAction) {
        self.picker_requests.push(action);
    }

    pub fn pop_picker_request(&mut self) -> Option<MobilePickerAction> {
        self.picker_requests.pop()
    }

    #[must_use]
    pub fn has_picker_request(&self) -> bool {
        self.picker_requests.is_some()
    }

    // Monotonic request-id arming and raw callback queue (thread-safe under mutex).

    pub fn arm_ios_picker(&mut self, kind: MobilePickerKind) -> Option<(u64, bool)> {
        self.arm_ios_picker_at(kind, Instant::now())
    }

    pub fn arm_ios_picker_at(
        &mut self,
        kind: MobilePickerKind,
        now: Instant,
    ) -> Option<(u64, bool)> {
        let mut evicted_stale = false;
        if let Some(active) = self.active_picker {
            if now.saturating_duration_since(active.armed_at) < IOS_PICKER_STALE_AFTER {
                return None;
            }
            evicted_stale = true;
            self.picker_kinds.remove(&active.request_id);
            let mut stale_callbacks = Vec::new();
            self.picker_callbacks.retain(|cb| {
                if cb.request_id == active.request_id {
                    stale_callbacks.push(cb.clone());
                    false
                } else {
                    true
                }
            });
            for cb in stale_callbacks {
                cleanup_discarded_ios_import_temp(&cb.path);
            }
        }
        let request_id = NEXT_MOBILE_PICKER_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
        self.picker_kinds.insert(request_id, kind);
        while self.picker_kinds.len() > IOS_PICKER_KIND_CAP {
            let Some(&oldest) = self.picker_kinds.keys().next() else {
                break;
            };
            self.picker_kinds.remove(&oldest);
        }
        self.active_picker = Some(ActivePickerArm {
            request_id,
            kind,
            armed_at: now,
        });
        Some((request_id, evicted_stale))
    }

    /// Forgets an armed request that failed before reaching native presentation.
    pub fn disarm_picker_request(&mut self, request_id: u64) {
        self.picker_kinds.remove(&request_id);
        if self
            .active_picker
            .is_some_and(|a| a.request_id == request_id)
        {
            self.active_picker = None;
        }
    }

    pub fn push_picker_callback(&mut self, cb: RawPickerCallback) -> PushPickerCallbackResult {
        let mut out = PushPickerCallbackResult::default();
        if self
            .picker_callbacks
            .iter()
            .any(|c| c.request_id == cb.request_id)
        {
            out.discarded.push(cb);
            return out;
        }
        while self.picker_callbacks.len() >= IOS_PICKER_CALLBACK_CAP {
            if let Some(evicted) = self.picker_callbacks.pop_front() {
                out.discarded.push(evicted);
            }
        }
        self.picker_callbacks.push_back(cb);
        out.queued = true;
        out
    }

    /// Drains queued iOS callbacks into normalized import/export outcomes.
    /// Stale callbacks with unknown `request_id` never touch UI state; their temp
    /// import files are cleaned safely and nothing else is emitted.
    pub fn take_mobile_picker_outcomes(&mut self) -> Vec<MobilePickerOutcome> {
        let mut outcomes = Vec::new();
        let mut seen = HashSet::new();
        while let Some(cb) = self.picker_callbacks.pop_front() {
            if !seen.insert(cb.request_id) {
                cleanup_discarded_ios_import_temp(&cb.path);
                continue;
            }
            let kind = self.picker_kinds.remove(&cb.request_id);
            if self
                .active_picker
                .is_some_and(|active| active.request_id == cb.request_id)
            {
                self.active_picker = None;
            }
            let Some(kind) = kind else {
                cleanup_discarded_ios_import_temp(&cb.path);
                continue;
            };
            match kind {
                MobilePickerKind::Import => {
                    outcomes.push(MobilePickerOutcome::Import(normalize_ios_import_result(
                        &cb.path, cb.status,
                    )));
                }
                MobilePickerKind::Export => {
                    outcomes.push(MobilePickerOutcome::Export(normalize_ios_export_result(
                        &cb.path, cb.status,
                    )));
                }
            }
        }
        outcomes
    }

    // Android-compatible queues retained for JNI bridge compatibility.

    pub fn push_import_uri(&mut self, uri: impl Into<String>) {
        self.pending_import_uri = Some(uri.into());
    }

    #[must_use]
    pub fn take_import_uri(&mut self) -> Option<String> {
        self.pending_import_uri.take()
    }

    pub fn push_export_uri(&mut self, uri: impl Into<String>) {
        self.pending_export_uri = Some(uri.into());
    }

    #[must_use]
    pub fn take_export_uri(&mut self) -> Option<String> {
        self.pending_export_uri.take()
    }

    pub fn push_saf_import(&mut self, result: SafImportResult) {
        self.pending_saf_import = Some(result);
    }

    #[must_use]
    pub fn take_saf_import(&mut self) -> Option<SafImportResult> {
        self.pending_saf_import.take()
    }

    pub fn push_saf_export(&mut self, result: SafExportResult) {
        self.pending_saf_export = Some(result);
    }

    #[must_use]
    pub fn take_saf_export(&mut self) -> Option<SafExportResult> {
        self.pending_saf_export.take()
    }

    pub fn push_back_press(&mut self) {
        self.pending_back_presses = self.pending_back_presses.saturating_add(1);
    }

    #[must_use]
    pub fn take_back_presses(&mut self) -> u32 {
        std::mem::replace(&mut self.pending_back_presses, 0)
    }

    pub fn push_trim_memory(&mut self, level: i32) {
        self.pending_trim_memory_level = Some(
            self.pending_trim_memory_level
                .map_or(level, |prev| prev.max(level)),
        );
    }

    #[must_use]
    pub fn take_trim_memory_level(&mut self) -> Option<i32> {
        self.pending_trim_memory_level.take()
    }
}

fn normalize_ios_import_result(path: &str, status: i32) -> SafImportResult {
    match status {
        IOS_PICKER_STATUS_OK => {
            if path.is_empty() {
                return SafImportResult {
                    display_name: String::new(),
                    staged_path: None,
                    error: Some("未收到导入文件路径".to_owned()),
                };
            }
            let display_name = Path::new(path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("import")
                .to_owned();
            SafImportResult {
                display_name,
                staged_path: Some(PathBuf::from(path)),
                error: None,
            }
        }
        IOS_PICKER_STATUS_CANCELLED => {
            cleanup_discarded_ios_import_temp(path);
            SafImportResult {
                display_name: String::new(),
                staged_path: None,
                error: Some("cancelled".to_owned()),
            }
        }
        _ => {
            cleanup_discarded_ios_import_temp(path);
            SafImportResult {
                display_name: String::new(),
                staged_path: None,
                error: Some(if path.is_empty() {
                    "未知错误".to_owned()
                } else {
                    path.to_owned()
                }),
            }
        }
    }
}

fn normalize_ios_export_result(path: &str, status: i32) -> SafExportResult {
    match status {
        IOS_PICKER_STATUS_OK => SafExportResult {
            success: true,
            error: None,
        },
        IOS_PICKER_STATUS_CANCELLED => SafExportResult {
            success: false,
            error: Some("cancelled".to_owned()),
        },
        _ => SafExportResult {
            success: false,
            error: Some(if path.is_empty() {
                "未知错误".to_owned()
            } else {
                path.to_owned()
            }),
        },
    }
}

/// Deletes a discarded iOS import temp file ONLY when it is a direct regular-file
/// child of the process temp directory named `ImoutoLife-import-*` (never follows
/// symlinks, never touches nested paths or player save directories).
pub fn cleanup_discarded_ios_import_temp(path: &str) {
    if path.is_empty() {
        return;
    }
    let candidate = Path::new(path);
    let Some(file_name) = candidate.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    if !file_name.starts_with("ImoutoLife-import-") {
        return;
    }
    let Ok(temp_dir) = std::env::temp_dir().canonicalize() else {
        return;
    };
    let Some(parent) = candidate.parent() else {
        return;
    };
    let Ok(parent) = parent.canonicalize() else {
        return;
    };
    if parent != temp_dir {
        return;
    }
    let target = parent.join(file_name);
    let Ok(meta) = std::fs::symlink_metadata(&target) else {
        return;
    };
    if !meta.file_type().is_file() {
        return;
    }
    let _ = std::fs::remove_file(&target);
}

static HOST_BRIDGE: OnceLock<Mutex<MobileHostBridge>> = OnceLock::new();

/// Process-wide host bridge singleton shared by Android JNI callbacks, iOS FFI
/// callbacks, and the native main loop.
#[must_use]
pub fn host_bridge() -> &'static Mutex<MobileHostBridge> {
    HOST_BRIDGE.get_or_init(|| Mutex::new(MobileHostBridge::default()))
}

/// Locks [`host_bridge`] recovering from poisoning without panicking.
pub fn lock_host_bridge() -> std::sync::MutexGuard<'static, MobileHostBridge> {
    host_bridge().lock().unwrap_or_else(PoisonError::into_inner)
}

/// Enqueues a raw iOS picker callback under a short lock and cleans any temp
/// import files belonging to discarded callbacks before returning. Never blocks
/// on I/O or UI work (only bounded temp-file unlink of discarded items).
pub fn deliver_ios_picker_callback(request_id: u64, path: String, status: i32) {
    let discarded = {
        let mut bridge = lock_host_bridge();
        bridge
            .push_picker_callback(RawPickerCallback {
                request_id,
                path,
                status,
            })
            .discarded
    };
    for item in discarded {
        cleanup_discarded_ios_import_temp(&item.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    #[test]
    fn picker_request_queue_preserves_single_slot_replace_semantics() {
        let mut q = PickerRequestQueue::default();
        assert!(q.is_empty());
        assert_eq!(q.pop(), None);
        q.push(MobilePickerAction::Import);
        q.push(MobilePickerAction::Export {
            suggested_name: "ImoutoLife-saves.zip".to_owned(),
            staged_path: PathBuf::from("/tmp/staged.tmp"),
        });
        assert!(!q.is_empty());
        assert_eq!(
            q.pop()
                .map(|a| matches!(a, MobilePickerAction::Export { .. })),
            Some(true)
        );
        assert!(q.is_empty());
    }

    #[test]
    fn ios_lifecycle_maps_background_active_and_memory_warning() {
        let mut bridge = MobileHostBridge::default();
        assert!(!bridge.is_app_suspended());
        assert!(!bridge.audio_paused());

        bridge.apply_ios_lifecycle(IOS_LIFECYCLE_WILL_RESIGN_ACTIVE);
        assert!(bridge.is_app_suspended());
        assert!(bridge.audio_paused());
        assert_eq!(bridge.audio_state(), AndroidAudioState::PausedByLifecycle);

        bridge.apply_ios_lifecycle(IOS_LIFECYCLE_WILL_ENTER_FOREGROUND);
        assert!(
            bridge.is_app_suspended(),
            "stays suspended until DidBecomeActive"
        );

        bridge.apply_ios_lifecycle(IOS_LIFECYCLE_DID_BECOME_ACTIVE);
        assert!(!bridge.is_app_suspended());
        assert!(!bridge.audio_paused());

        bridge.apply_ios_lifecycle(IOS_LIFECYCLE_DID_ENTER_BACKGROUND);
        assert!(bridge.is_app_suspended());
        bridge.apply_ios_lifecycle(IOS_LIFECYCLE_DID_BECOME_ACTIVE);
        assert!(!bridge.is_app_suspended());

        bridge.apply_ios_lifecycle(IOS_LIFECYCLE_MEMORY_WARNING);
        assert!(bridge.take_memory_warning());
        assert!(!bridge.take_memory_warning());
        assert_eq!(
            bridge.take_trim_memory_level(),
            Some(IOS_MEMORY_WARNING_TRIM_LEVEL)
        );
        assert_eq!(bridge.take_trim_memory_level(), None);
    }

    #[test]
    fn ios_audio_interruption_and_route_lost_state_machine() {
        let mut bridge = MobileHostBridge::default();

        bridge.notify_audio_interruption(true, false);
        assert!(bridge.audio_paused());
        assert!(bridge.is_audio_interruption_paused());
        assert!(!bridge.audio_route_needs_restart());

        // should_resume=false keeps pause across DidBecomeActive until foreground tap or resume.
        bridge.notify_audio_interruption(false, false);
        assert!(bridge.audio_paused());
        assert!(!bridge.audio_route_needs_restart());
        bridge.apply_ios_lifecycle(IOS_LIFECYCLE_DID_BECOME_ACTIVE);
        assert!(!bridge.is_app_suspended());
        assert!(bridge.is_audio_interruption_paused());
        assert!(bridge.audio_paused());
        assert!(!bridge.request_resume_after_noisy());
        assert!(bridge.request_resume_after_interruption());
        assert!(!bridge.is_audio_interruption_paused());
        assert!(!bridge.audio_paused());
        assert!(bridge.audio_route_needs_restart());
        assert!(bridge.take_audio_route_needs_restart());
        assert!(!bridge.take_audio_route_needs_restart());
        assert!(!bridge.request_resume_after_interruption());

        // should_resume=true clears pause and flags route restart so CoreAudio stream rebuilds.
        bridge.notify_audio_interruption(true, false);
        bridge.notify_audio_interruption(false, true);
        assert!(!bridge.is_audio_interruption_paused());
        assert!(!bridge.audio_paused());
        assert!(bridge.audio_route_needs_restart());
        assert!(bridge.take_audio_route_needs_restart());
        assert!(!bridge.take_audio_route_needs_restart());

        // DidBecomeActive also preserves active interruption pause prior to end notification.
        bridge.notify_audio_interruption(true, false);
        bridge.apply_ios_lifecycle(IOS_LIFECYCLE_WILL_RESIGN_ACTIVE);
        assert!(bridge.is_app_suspended());
        bridge.apply_ios_lifecycle(IOS_LIFECYCLE_DID_BECOME_ACTIVE);
        assert!(!bridge.is_app_suspended());
        assert!(bridge.is_audio_interruption_paused());
        assert!(bridge.audio_paused());
        bridge.notify_audio_interruption(false, true);
        assert!(!bridge.is_audio_interruption_paused());
        assert!(bridge.take_audio_route_needs_restart());

        // Audio route loss pauses immediately, flags restart, and emits noisy notice.
        bridge.notify_audio_route_lost();
        assert!(bridge.becoming_noisy());
        assert!(bridge.audio_paused());
        assert!(bridge.audio_route_needs_restart());
        assert!(bridge.take_audio_route_needs_restart());
        assert!(!bridge.take_audio_route_needs_restart());
        assert!(bridge.take_noisy_pause_notice());
        assert!(!bridge.take_noisy_pause_notice());
        assert!(bridge.request_resume_after_noisy());
        assert!(!bridge.audio_paused());

        // Uniform naming helpers mirror canonical flags.
        assert!(!bridge.audio_paused());
        assert!(!bridge.audio_ducked());
        assert!(!bridge.becoming_noisy());
    }

    #[test]
    fn ios_picker_arming_dedup_stale_eviction_and_outcome_mapping() {
        let _guard = test_lock();
        let mut bridge = MobileHostBridge::default();
        let t0 = Instant::now();

        let (first_id, evicted) = bridge
            .arm_ios_picker_at(MobilePickerKind::Import, t0)
            .expect("first arm");
        assert!(!evicted);
        assert!(bridge
            .arm_ios_picker_at(MobilePickerKind::Export, t0)
            .is_none());

        // Stale arm is evicted and replaced with a strictly newer id.
        let later = t0 + IOS_PICKER_STALE_AFTER + Duration::from_secs(1);
        let (second_id, evicted) = bridge
            .arm_ios_picker_at(MobilePickerKind::Export, later)
            .expect("evict stale");
        assert!(evicted);
        assert!(second_id > first_id);

        // Stale callback from first_id is ignored and does not emit an export outcome.
        let discarded = bridge.push_picker_callback(RawPickerCallback {
            request_id: first_id,
            path: String::new(),
            status: IOS_PICKER_STATUS_OK,
        });
        assert!(discarded.queued);
        assert!(bridge.take_mobile_picker_outcomes().is_empty());

        // Real export callback maps to Export outcome once; duplicate dropped.
        let r1 = bridge.push_picker_callback(RawPickerCallback {
            request_id: second_id,
            path: "/tmp/dest/ImoutoLife-saves.zip".to_owned(),
            status: IOS_PICKER_STATUS_OK,
        });
        assert!(r1.queued);
        assert!(r1.discarded.is_empty());
        let r2 = bridge.push_picker_callback(RawPickerCallback {
            request_id: second_id,
            path: "/tmp/other.zip".to_owned(),
            status: IOS_PICKER_STATUS_ERROR,
        });
        assert!(!r2.queued);
        assert_eq!(r2.discarded.len(), 1);

        assert_eq!(
            bridge.take_mobile_picker_outcomes(),
            vec![MobilePickerOutcome::Export(SafExportResult {
                success: true,
                error: None,
            })]
        );
        assert!(bridge.take_mobile_picker_outcomes().is_empty());

        // Import cancel maps to silent "cancelled" marker consumed by session.
        let (imp_id, _) = bridge
            .arm_ios_picker(MobilePickerKind::Import)
            .expect("arm import");
        bridge.push_picker_callback(RawPickerCallback {
            request_id: imp_id,
            path: String::new(),
            status: IOS_PICKER_STATUS_CANCELLED,
        });
        assert_eq!(
            bridge.take_mobile_picker_outcomes(),
            vec![MobilePickerOutcome::Import(SafImportResult {
                display_name: String::new(),
                staged_path: None,
                error: Some("cancelled".to_owned()),
            })]
        );

        // Import ok maps staged path and filename for shared SAF resolver.
        let (ok_id, _) = bridge
            .arm_ios_picker(MobilePickerKind::Import)
            .expect("arm ok");
        let fake = std::env::temp_dir().join(format!("ImoutoLife-import-{}-SaveData01.sav", ok_id));
        bridge.push_picker_callback(RawPickerCallback {
            request_id: ok_id,
            path: fake.to_string_lossy().into_owned(),
            status: IOS_PICKER_STATUS_OK,
        });
        match bridge.take_mobile_picker_outcomes().pop().expect("outcome") {
            MobilePickerOutcome::Import(res) => {
                assert_eq!(
                    res.display_name,
                    format!("ImoutoLife-import-{ok_id}-SaveData01.sav")
                );
                assert_eq!(res.staged_path.as_deref(), Some(fake.as_path()));
                assert_eq!(res.error, None);
            }
            other => panic!("expected import outcome, got {other:?}"),
        }

        // Export error surfaces localized message; export cancel silent.
        let (exp_err_id, _) = bridge
            .arm_ios_picker(MobilePickerKind::Export)
            .expect("arm exp err");
        bridge.push_picker_callback(RawPickerCallback {
            request_id: exp_err_id,
            path: "导出失败原因".to_owned(),
            status: IOS_PICKER_STATUS_ERROR,
        });
        assert_eq!(
            bridge.take_mobile_picker_outcomes(),
            vec![MobilePickerOutcome::Export(SafExportResult {
                success: false,
                error: Some("导出失败原因".to_owned()),
            })]
        );
    }

    #[test]
    fn cleanup_discarded_ios_import_temp_only_removes_direct_matching_regular_files() {
        let temp_root = std::env::temp_dir()
            .canonicalize()
            .expect("canonical temp dir");
        let direct = temp_root.join(format!(
            "ImoutoLife-import-safety-{}.sav",
            std::process::id()
        ));
        std::fs::write(&direct, b"direct").expect("write direct temp");
        cleanup_discarded_ios_import_temp(direct.to_string_lossy().as_ref());
        assert!(
            !direct.exists(),
            "direct ImoutoLife-import temp file must be removed"
        );

        // Non-matching prefix survives even in temp dir.
        let other_prefix =
            temp_root.join(format!("wolf-keep-non-import-{}.sav", std::process::id()));
        std::fs::write(&other_prefix, b"keep").expect("write other temp");
        cleanup_discarded_ios_import_temp(other_prefix.to_string_lossy().as_ref());
        assert!(other_prefix.is_file());
        let _ = std::fs::remove_file(&other_prefix);

        // Nested subdirectory file survives.
        let subdir = temp_root.join(format!("ImoutoLife-import-sub-{}", std::process::id()));
        std::fs::create_dir_all(&subdir).expect("create subdir");
        let nested = subdir.join("ImoutoLife-import-nested.sav");
        std::fs::write(&nested, b"nested").expect("write nested");
        cleanup_discarded_ios_import_temp(nested.to_string_lossy().as_ref());
        assert!(nested.is_file());
        let _ = std::fs::remove_dir_all(&subdir);

        // Symlink at matching name is not followed or deleted.
        #[cfg(unix)]
        {
            let real_target = temp_root.join(format!("ImoutoLife-real-{}.sav", std::process::id()));
            std::fs::write(&real_target, b"real").expect("write real target");
            let link = temp_root.join(format!("ImoutoLife-import-link-{}.sav", std::process::id()));
            let _ = std::fs::remove_file(&link);
            if std::os::unix::fs::symlink(&real_target, &link).is_ok() {
                cleanup_discarded_ios_import_temp(link.to_string_lossy().as_ref());
                assert!(real_target.is_file());
                let _ = std::fs::remove_file(&link);
            }
            let _ = std::fs::remove_file(&real_target);
        }
    }
}
