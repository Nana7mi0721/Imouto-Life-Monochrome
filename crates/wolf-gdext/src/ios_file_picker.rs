use std::cell::RefCell;
use std::ffi::CStr;
#[cfg(any(target_os = "ios", test))]
use std::ffi::CString;
use std::os::raw::{c_char, c_int};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
#[cfg(any(target_os = "ios", test))]
use std::time::{Duration, Instant};

use godot::prelude::*;

#[cfg(target_os = "ios")]
extern "C" {
    fn wolf_ios_present_import_picker(request_id: u64);
    fn wolf_ios_present_export_picker(
        source_path: *const c_char,
        suggested_name: *const c_char,
        request_id: u64,
    );
    fn wolf_ios_cancel_picker();
}

/// A picker that stays armed longer than this is treated as abandoned, so a
/// missed callback cannot lock the feature for the rest of the session.
#[cfg(any(target_os = "ios", test))]
const PICKER_STALE_AFTER: Duration = Duration::from_secs(600);

static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

/// Number of native cancel calls made from tests, so the timeout-eviction path
/// can be verified without UIKit.
#[cfg(test)]
static TEST_NATIVE_CANCEL_COUNT: AtomicU64 = AtomicU64::new(0);

enum CallbackHandle {
    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    Godot(Callable),
    #[cfg(test)]
    Test(std::sync::Arc<std::sync::atomic::AtomicBool>),
}

impl CallbackHandle {
    fn is_valid(&self) -> bool {
        match self {
            Self::Godot(callback) => callback.is_valid(),
            #[cfg(test)]
            Self::Test(_) => true,
        }
    }

    fn call_deferred(&self, path: &str, status: i32) {
        match self {
            Self::Godot(callback) => {
                callback.call_deferred(&[
                    GString::from(path).to_variant(),
                    (status as i64).to_variant(),
                ]);
            }
            #[cfg(test)]
            Self::Test(called) => {
                let _ = (path, status);
                called.store(true, Ordering::SeqCst);
            }
        }
    }
}

struct Pending {
    request_id: u64,
    callback: CallbackHandle,
    #[cfg(any(target_os = "ios", test))]
    armed_at: Instant,
}

// The Callable belongs to the Godot thread that called pick_import/export_file.
// UIKit runs on its own thread, so the Objective-C++ side must never touch it;
// it only publishes (request_id, path, status) into PICKER_RESULT.
thread_local! {
    static PENDING_CALLBACK: RefCell<Option<Pending>> = const { RefCell::new(None) };
}

static PICKER_RESULT: OnceLock<Mutex<Option<(u64, String, i32)>>> = OnceLock::new();

fn result_slot() -> &'static Mutex<Option<(u64, String, i32)>> {
    PICKER_RESULT.get_or_init(|| Mutex::new(None))
}

fn take_result() -> Option<(u64, String, i32)> {
    result_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

fn cleanup_discarded_import_temp(path: &str) {
    if path.is_empty() {
        return;
    }
    let candidate = Path::new(path);
    let is_import_temp = candidate
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("ImoutoLife-import-"));
    if !is_import_temp {
        return;
    }
    // The picker result travels through UIKit and is therefore untrusted input
    // on the Rust side. Only delete a direct regular-file child of the process
    // temp dir without following symlinks on the target path.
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
    let Some(file_name) = candidate.file_name() else {
        return;
    };
    let target = parent.join(file_name);
    let Ok(meta) = std::fs::symlink_metadata(&target) else {
        return;
    };
    if !meta.file_type().is_file() {
        return;
    }
    let _ = std::fs::remove_file(&target);
}

/// Clears the native picker state on iOS. The Rust pending slot is the source
/// of truth for callback delivery; UIKit's `g_activePicker` and request floor
/// must be cleared too, otherwise an abandoned sheet blocks the next request.
#[cfg(all(target_os = "ios", not(test)))]
fn cancel_native_picker() {
    unsafe {
        wolf_ios_cancel_picker();
    }
}

#[cfg(test)]
fn cancel_native_picker() {
    TEST_NATIVE_CANCEL_COUNT.fetch_add(1, Ordering::SeqCst);
}

#[cfg(any(target_os = "ios", test))]
fn arm_handle(callback: CallbackHandle) -> Option<u64> {
    let request_id = NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
    // Runs on the Godot scene thread. Inspect staleness first, release the
    // native picker if the previous request timed out, then claim the slot.
    let evicting_stale = PENDING_CALLBACK.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|pending| pending.armed_at.elapsed() >= PICKER_STALE_AFTER)
    });
    if evicting_stale {
        cancel_native_picker();
    }
    let armed = PENDING_CALLBACK.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(pending) = slot.as_ref() {
            if pending.armed_at.elapsed() < PICKER_STALE_AFTER {
                return false;
            }
        }
        *slot = Some(Pending {
            request_id,
            callback,
            armed_at: Instant::now(),
        });
        true
    });
    if armed {
        // Drop a result left over from an earlier, already-abandoned request.
        if let Some((_, path, _)) = take_result() {
            cleanup_discarded_import_temp(&path);
        }
        Some(request_id)
    } else {
        None
    }
}

#[cfg(target_os = "ios")]
fn arm(callback: Callable) -> Option<u64> {
    arm_handle(CallbackHandle::Godot(callback))
}

#[cfg(target_os = "ios")]
pub fn pick_import(callback: Callable) -> bool {
    let Some(request_id) = arm(callback) else {
        return false;
    };
    unsafe {
        wolf_ios_present_import_picker(request_id);
    }
    true
}

#[cfg(target_os = "ios")]
pub fn export_file(source_path: &str, suggested_name: &str, callback: Callable) -> bool {
    let Ok(source) = CString::new(source_path) else {
        return false;
    };
    let Ok(name) = CString::new(suggested_name) else {
        return false;
    };
    let Some(request_id) = arm(callback) else {
        return false;
    };
    unsafe {
        wolf_ios_present_export_picker(source.as_ptr(), name.as_ptr(), request_id);
    }
    true
}

#[no_mangle]
pub extern "C" fn wolf_gdext_ios_picker_result(
    request_id: u64,
    path: *const c_char,
    status: c_int,
) {
    let path = if path.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(path) }
            .to_string_lossy()
            .into_owned()
    };
    let discarded = {
        let mut slot = result_slot()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Keep the first answer for a given request_id, while letting a newer
        // session overwrite a stale leftover answer.
        match slot.as_ref() {
            None => {
                *slot = Some((request_id, path, status));
                None
            }
            Some((existing_id, _, _)) if request_id > *existing_id => slot
                .replace((request_id, path, status))
                .map(|(_, old_path, _)| old_path),
            Some(_) => Some(path),
        }
    };
    if let Some(old_path) = discarded {
        cleanup_discarded_import_temp(&old_path);
    }
}

/// Clears any pending picker callback, discards any buffered picker result,
/// and dismisses any active UIKit picker on iOS.
///
/// Called when the scene or extension shuts down so a late UIKit callback
/// cannot invoke a destroyed GDScript receiver or leak temp import files.
pub fn cancel_pending() {
    PENDING_CALLBACK.with(|slot| {
        let _ = slot.borrow_mut().take();
    });
    if let Some((_, path, _)) = take_result() {
        cleanup_discarded_import_temp(&path);
    }
    cancel_native_picker();
}

/// Consumes a picker result on the Godot thread.
///
/// Must be called from the scene thread (the front-end polls it from
/// `_process`); it turns the queued answer into the deferred GDScript callback.
pub fn poll_result() -> bool {
    let Some((request_id, path, status)) = take_result() else {
        return false;
    };
    let matching_callback = PENDING_CALLBACK.with(|slot| {
        let mut slot = slot.borrow_mut();
        let pending = slot.as_ref()?;
        if pending.request_id != request_id {
            return None;
        }
        slot.take().map(|pending| pending.callback)
    });
    let Some(callback) = matching_callback else {
        cleanup_discarded_import_temp(&path);
        return false;
    };
    if !callback.is_valid() {
        cleanup_discarded_import_temp(&path);
        return false;
    }
    callback.call_deferred(path.as_str(), status);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn result_slot_keeps_only_the_first_answer() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        cancel_pending();
        let req = NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
        let first = CString::new("first.sav").expect("CString");
        let second = CString::new("second.sav").expect("CString");
        wolf_gdext_ios_picker_result(req, first.as_ptr(), 0);
        wolf_gdext_ios_picker_result(req, second.as_ptr(), 2);
        assert_eq!(take_result(), Some((req, "first.sav".to_owned(), 0)));
        assert_eq!(take_result(), None);
    }

    #[test]
    fn cancel_pending_clears_buffered_result_and_deletes_import_temp_file() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        cancel_pending();
        let temp_file =
            std::env::temp_dir().join(format!("ImoutoLife-import-test-{}.sav", std::process::id()));
        std::fs::write(&temp_file, b"temp-save-payload").expect("write temp import file");
        assert!(temp_file.is_file());

        let c_path = CString::new(temp_file.to_string_lossy().as_ref()).expect("CString");
        let req = NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
        wolf_gdext_ios_picker_result(req, c_path.as_ptr(), 0);
        cancel_pending();

        assert_eq!(take_result(), None);
        assert!(!poll_result());
        assert!(!temp_file.exists());
        PENDING_CALLBACK.with(|slot| assert!(slot.borrow().is_none()));
    }

    #[test]
    fn cleanup_refuses_files_outside_the_process_temp_dir() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        dir.pop();
        dir.pop();
        dir.push("target");
        dir.push("test-scratch");
        dir.push(format!("ios-picker-outside-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let outside = dir.join("ImoutoLife-import-outside.sav");
        std::fs::write(&outside, b"must survive").expect("write outside file");

        cleanup_discarded_import_temp(outside.to_string_lossy().as_ref());

        assert!(outside.is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_refuses_import_temp_nested_below_the_temp_dir() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir =
            std::env::temp_dir().join(format!("ImoutoLife-import-subdir-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let nested = dir.join("ImoutoLife-import-nested.sav");
        std::fs::write(&nested, b"must survive").expect("write nested file");

        cleanup_discarded_import_temp(nested.to_string_lossy().as_ref());

        assert!(nested.is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_refuses_symlinks_without_deleting_the_target() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let target = std::env::temp_dir().join(format!(
            "ImoutoLife-import-target-{}.sav",
            std::process::id()
        ));
        let link = std::env::temp_dir().join(format!(
            "ImoutoLife-import-symlink-{}.sav",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&link);
        std::fs::write(&target, b"must survive").expect("write target file");

        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&target, &link);
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&target, &link);

        if linked.is_ok() {
            cleanup_discarded_import_temp(link.to_string_lossy().as_ref());
            assert!(target.is_file(), "symlink target must not be deleted");
            assert!(
                std::fs::symlink_metadata(&link)
                    .map(|meta| meta.file_type().is_symlink())
                    .unwrap_or(false),
                "symlink must not be removed"
            );
            let _ = std::fs::remove_file(&link);
        }
        let _ = std::fs::remove_file(&target);
    }

    #[test]
    fn stale_request_id_callback_does_not_consume_newly_armed_callback() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        cancel_pending();
        let stale_req = NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
        let called = Arc::new(AtomicBool::new(false));
        let new_req = arm_handle(CallbackHandle::Test(Arc::clone(&called))).expect("arm new");

        let stale_path = CString::new("stale.sav").expect("CString");
        wolf_gdext_ios_picker_result(stale_req, stale_path.as_ptr(), 0);
        assert!(!poll_result());
        assert!(!called.load(Ordering::SeqCst));
        PENDING_CALLBACK.with(|slot| {
            assert_eq!(slot.borrow().as_ref().map(|p| p.request_id), Some(new_req));
        });

        let fresh_path = CString::new("fresh.sav").expect("CString");
        wolf_gdext_ios_picker_result(new_req, fresh_path.as_ptr(), 0);
        assert!(poll_result());
        assert!(called.load(Ordering::SeqCst));
        PENDING_CALLBACK.with(|slot| assert!(slot.borrow().is_none()));
    }

    fn native_cancel_count() -> u64 {
        TEST_NATIVE_CANCEL_COUNT.load(Ordering::SeqCst)
    }

    #[test]
    fn stale_pending_is_cancelled_natively_before_being_replaced() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        cancel_pending();
        TEST_NATIVE_CANCEL_COUNT.store(0, Ordering::SeqCst);

        let called = Arc::new(AtomicBool::new(false));
        let stale_id = arm_handle(CallbackHandle::Test(Arc::clone(&called))).expect("arm stale");
        PENDING_CALLBACK.with(|slot| {
            let mut slot = slot.borrow_mut();
            let pending = slot.as_mut().expect("stale pending");
            pending.armed_at = Instant::now()
                .checked_sub(PICKER_STALE_AFTER + Duration::from_secs(1))
                .expect("instant before now");
        });

        let new_id = arm_handle(CallbackHandle::Test(Arc::clone(&called))).expect("evict stale");
        assert!(new_id > stale_id);
        assert_eq!(native_cancel_count(), 1);
        PENDING_CALLBACK.with(|slot| {
            let slot = slot.borrow();
            let pending = slot.as_ref().expect("pending replaced");
            assert_eq!(pending.request_id, new_id);
        });

        // A fresh pending still refuses a second request and must not touch the
        // native picker.
        assert!(arm_handle(CallbackHandle::Test(Arc::clone(&called))).is_none());
        assert_eq!(native_cancel_count(), 1);
        PENDING_CALLBACK.with(|slot| {
            let slot = slot.borrow();
            let pending = slot.as_ref().expect("pending kept");
            assert_eq!(pending.request_id, new_id);
        });

        cancel_pending();
        PENDING_CALLBACK.with(|slot| assert!(slot.borrow().is_none()));
    }
}
