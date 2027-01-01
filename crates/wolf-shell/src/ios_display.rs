//! iOS ProMotion refresh-rate bridge: pure-Rust tier clamping on every host, plus a
//! zero-dependency libobjc `CADisplayLink.preferredFrameRateRange` boundary on iOS.
//!
//! Requires iOS 15.0+ (`CAFrameRateRange` / `preferredFrameRateRange` availability)
//! and `<key>CADisableMinimumFrameDurationOnPhone</key><true/>` in host `Info.plist`.
//! 90 Hz is intentionally never offered or applied on ProMotion panels (iOS native
//! integer divisor tiers are 60 / 80 / 120 Hz).

use std::sync::atomic::{AtomicU32, Ordering};
#[cfg(any(target_os = "ios", test))]
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Cache slot that stores only values passing `is_valid` (e.g. non-zero pointer bits).
/// Early transient failures (`0` / invalid) are never pinned, so later calls retry.
#[cfg(any(target_os = "ios", test))]
struct NonZeroCache<T> {
    slot: Mutex<Option<T>>,
}

#[cfg(any(target_os = "ios", test))]
impl<T: Copy> NonZeroCache<T> {
    const fn new() -> Self {
        Self {
            slot: Mutex::new(None),
        }
    }

    fn get(&self) -> Option<T> {
        *self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get_or_try_init(&self, is_valid: fn(&T) -> bool, init: impl FnOnce() -> T) -> Option<T> {
        let mut guard: MutexGuard<'_, Option<T>> =
            self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cached) = *guard {
            if is_valid(&cached) {
                return Some(cached);
            }
        }
        let value = init();
        if is_valid(&value) {
            *guard = Some(value);
            Some(value)
        } else {
            *guard = None;
            None
        }
    }
}

/// ProMotion presentation tiers in Hz (never includes 90).
pub const IOS_SUPPORTED_FPS: [u32; 3] = [60, 80, 120];

const DEFAULT_IOS_TARGET_FPS: u32 = 60;

static IOS_LAST_TARGET_FPS: AtomicU32 = AtomicU32::new(DEFAULT_IOS_TARGET_FPS);

/// Cached main-thread `UIScreen.mainScreen.maximumFramesPerSecond` reading (`f32::to_bits`).
#[cfg(target_os = "ios")]
static IOS_MAX_REFRESH_HZ_BITS: AtomicU32 = AtomicU32::new(0.0_f32.to_bits());

/// Resolves the maximum display refresh rate using `cache` so off-main-thread callers
/// reuse the last valid finite positive reading observed on the main thread.
#[cfg(any(target_os = "ios", test))]
fn resolve_cached_max_refresh_hz(
    cache: &AtomicU32,
    is_main_thread: bool,
    read_on_main: impl FnOnce() -> f32,
) -> f32 {
    if !is_main_thread {
        return f32::from_bits(cache.load(Ordering::Acquire));
    }
    let hz = read_on_main();
    if hz.is_finite() && hz > 0.0 {
        cache.store(hz.to_bits(), Ordering::Release);
    }
    hz
}

/// Clamps `target_fps` to `{60, 80, 120}`: exact tiers pass through, other values snap
/// to the nearest tier (ties pick the smaller tier, e.g. `70 -> 60`, `100 -> 80`; `90 -> 80`).
#[must_use]
pub fn clamp_ios_target_fps(target_fps: u32) -> u32 {
    let mut best = IOS_SUPPORTED_FPS[0];
    let mut best_distance = target_fps.abs_diff(best);
    for &candidate in &IOS_SUPPORTED_FPS[1..] {
        let distance = target_fps.abs_diff(candidate);
        if distance < best_distance {
            best = candidate;
            best_distance = distance;
        }
    }
    best
}

/// Clamps `target_fps` to an iOS-supported tier and applies
/// `min == max == preferred == fps` on the `CADisplayLink` on iOS.
///
/// On iOS, [`last_ios_target_fps`] is updated only after `setPreferredFrameRateRange:`
/// executes on the main thread; off-main-thread calls are dispatched asynchronously to
/// the main queue via `dispatch_async_f`.
///
/// Returns [`last_ios_target_fps`] on iOS (so callers never observe an unapplied tier)
/// and the clamped fps on non-iOS hosts.
pub fn apply_ios_target_fps(target_fps: u32) -> u32 {
    let fps = clamp_ios_target_fps(target_fps);
    #[cfg(target_os = "ios")]
    {
        imp::apply_preferred_frame_rate(fps);
        last_ios_target_fps()
    }
    #[cfg(not(target_os = "ios"))]
    {
        IOS_LAST_TARGET_FPS.store(fps, Ordering::Relaxed);
        fps
    }
}

/// Returns the last clamped fps applied by [`apply_ios_target_fps`] (initially `60`).
#[must_use]
pub fn last_ios_target_fps() -> u32 {
    IOS_LAST_TARGET_FPS.load(Ordering::Acquire)
}

/// Pauses or resumes the shared `CADisplayLink` on iOS (no-op on other targets).
pub fn set_ios_display_link_paused(paused: bool) {
    #[cfg(target_os = "ios")]
    imp::set_display_link_paused(paused);
    #[cfg(not(target_os = "ios"))]
    let _ = paused;
}

/// Reads `UIScreen.mainScreen.maximumFramesPerSecond` on iOS (falling back to `60.0`
/// when non-positive or non-finite); returns `60.0` on non-iOS hosts.
#[must_use]
pub fn query_ios_max_refresh_hz() -> f32 {
    #[cfg(target_os = "ios")]
    {
        let hz = imp::query_max_refresh_hz();
        if hz.is_finite() && hz > 0.0 {
            hz
        } else {
            60.0
        }
    }
    #[cfg(not(target_os = "ios"))]
    {
        60.0
    }
}

#[cfg(target_os = "ios")]
mod imp {
    #![allow(unsafe_code)]

    use std::ffi::{c_char, c_void, CString};

    type Id = *mut c_void;
    type Sel = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CAFrameRateRange {
        minimum: f32,
        maximum: f32,
        preferred: f32,
    }

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
        fn objc_registerClassPair(cls: Id);
        fn class_addMethod(cls: Id, name: Sel, imp: *const c_void, types: *const c_char) -> bool;
        fn objc_msgSend();
    }

    #[repr(C)]
    struct DispatchQueueS {
        _private: [u8; 0],
    }

    #[link(name = "Foundation", kind = "framework")]
    extern "C" {
        static NSRunLoopCommonModes: Id;
    }

    // Standard libdispatch symbols provided by libSystem on every Apple target.
    extern "C" {
        static _dispatch_main_q: DispatchQueueS;
        fn dispatch_async_f(
            queue: *const DispatchQueueS,
            context: *mut c_void,
            work: extern "C" fn(*mut c_void),
        );
    }

    static DISPLAY_LINK: super::NonZeroCache<usize> = super::NonZeroCache::new();

    fn sel(name: &[u8]) -> Sel {
        // SAFETY: all callers pass static NUL-terminated ASCII selector names.
        unsafe { sel_registerName(name.as_ptr().cast()) }
    }

    // `objc_msgSend` is cast to concrete non-variadic `extern "C"` signatures per selector
    // to avoid C-variadic ABI differences on arm64 (including HFA struct arguments).

    fn send_id(recv: Id, op: Sel) -> Id {
        let f: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: `recv` is a live ObjC object/class implementing `op` with `id` return.
        unsafe { f(recv, op) }
    }

    fn send_bool(recv: Id, op: Sel) -> bool {
        let f: unsafe extern "C" fn(Id, Sel) -> bool =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: `recv` implements `op` returning Objective-C `BOOL` (`bool` on arm64 iOS).
        unsafe { f(recv, op) }
    }

    fn send_void(recv: Id, op: Sel) {
        let f: unsafe extern "C" fn(Id, Sel) =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: `recv` is a live ObjC object implementing void selector `op`.
        unsafe { f(recv, op) }
    }

    fn send_void_bool(recv: Id, op: Sel, flag: bool) {
        let f: unsafe extern "C" fn(Id, Sel, bool) =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: `setPaused:` takes `BOOL` (`bool` on arm64 iOS) and returns void.
        unsafe { f(recv, op, flag) }
    }

    fn send_isize(recv: Id, op: Sel) -> isize {
        let f: unsafe extern "C" fn(Id, Sel) -> isize =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: `recv` implements `maximumFramesPerSecond` returning `NSInteger` (`isize`).
        unsafe { f(recv, op) }
    }

    fn send_id_target_sel(recv: Id, op: Sel, target: Id, action: Sel) -> Id {
        let f: unsafe extern "C" fn(Id, Sel, Id, Sel) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: `displayLinkWithTarget:selector:` takes `(id, SEL)` and returns an object.
        unsafe { f(recv, op, target, action) }
    }

    fn send_void_id_id(recv: Id, op: Sel, a: Id, b: Id) {
        let f: unsafe extern "C" fn(Id, Sel, Id, Id) =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: `addToRunLoop:forMode:` takes `(NSRunLoop *, NSRunLoopMode)` and returns void.
        unsafe { f(recv, op, a, b) }
    }

    fn send_void_range(recv: Id, op: Sel, range: CAFrameRateRange) {
        let f: unsafe extern "C" fn(Id, Sel, CAFrameRateRange) =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: `setPreferredFrameRateRange:` takes one by-value `CAFrameRateRange` (3 x f32 HFA).
        unsafe { f(recv, op, range) }
    }

    fn is_main_thread() -> bool {
        let cls = unsafe { objc_getClass(c"NSThread".as_ptr()) };
        if cls.is_null() {
            return false;
        }
        send_bool(cls, sel(b"isMainThread\0"))
    }

    extern "C" fn tick(_: Id, _: Sel, _: Id) {}

    // Constraint: UIKit and CADisplayLink calls must run on the main thread.
    fn create_display_link() -> Id {
        // SAFETY: `NSObject` is a process-lifetime Foundation class.
        let superclass = unsafe { objc_getClass(c"NSObject".as_ptr()) };
        if superclass.is_null() {
            return std::ptr::null_mut();
        }
        let Ok(class_name) =
            CString::new(format!("WolfShellDisplayLinkTarget{}", std::process::id()))
        else {
            return std::ptr::null_mut();
        };
        let allocated = unsafe { objc_allocateClassPair(superclass, class_name.as_ptr(), 0) };
        let cls = if allocated.is_null() {
            unsafe { objc_getClass(class_name.as_ptr()) }
        } else {
            // SAFETY: `tick` is an `extern "C"` function with matching `v@:@` signature
            // (`void`, `self`, `_cmd`, one object arg); types literal is NUL-terminated.
            unsafe {
                class_addMethod(
                    allocated,
                    sel(b"tick:\0"),
                    tick as extern "C" fn(Id, Sel, Id) as *const c_void,
                    c"v@:@".as_ptr(),
                );
                objc_registerClassPair(allocated);
            }
            allocated
        };
        if cls.is_null() {
            return std::ptr::null_mut();
        }

        let instance = send_id(send_id(cls, sel(b"alloc\0")), sel(b"init\0"));
        if instance.is_null() {
            return std::ptr::null_mut();
        }

        let display_link_cls = unsafe { objc_getClass(c"CADisplayLink".as_ptr()) };
        let run_loop_cls = unsafe { objc_getClass(c"NSRunLoop".as_ptr()) };
        if display_link_cls.is_null() || run_loop_cls.is_null() {
            send_void(instance, sel(b"release\0"));
            return std::ptr::null_mut();
        }
        let link = send_id_target_sel(
            display_link_cls,
            sel(b"displayLinkWithTarget:selector:\0"),
            instance,
            sel(b"tick:\0"),
        );
        // `displayLinkWithTarget:selector:` retains `instance`; drop the +1 alloc reference.
        send_void(instance, sel(b"release\0"));
        if link.is_null() {
            return std::ptr::null_mut();
        }

        let main_loop = send_id(run_loop_cls, sel(b"mainRunLoop\0"));
        // SAFETY: `NSRunLoopCommonModes` is a process-lifetime Foundation string constant;
        // common modes keep the display link active during touch-tracking run-loop modes.
        let common_mode = unsafe { NSRunLoopCommonModes };
        if main_loop.is_null() || common_mode.is_null() {
            return std::ptr::null_mut();
        }
        send_void_id_id(
            link,
            sel(b"addToRunLoop:forMode:\0"),
            main_loop,
            common_mode,
        );

        // The run loop retains the display link; never invalidated, lives with the process.
        link
    }

    fn shared_display_link() -> Id {
        DISPLAY_LINK
            .get_or_try_init(|raw| *raw != 0, || create_display_link() as usize)
            .unwrap_or(0) as Id
    }

    fn apply_preferred_frame_rate_on_main(fps: u32) {
        let link = shared_display_link();
        if link.is_null() {
            return;
        }
        let value = fps as f32;
        let range = CAFrameRateRange {
            minimum: value,
            maximum: value,
            preferred: value,
        };
        send_void_range(link, sel(b"setPreferredFrameRateRange:\0"), range);
        super::IOS_LAST_TARGET_FPS.store(fps, std::sync::atomic::Ordering::Release);
    }

    extern "C" fn apply_fps_on_main_trampoline(ctx: *mut c_void) {
        let fps = (ctx as usize) as u32;
        apply_preferred_frame_rate_on_main(fps);
    }

    pub(super) fn apply_preferred_frame_rate(fps: u32) {
        if !is_main_thread() {
            // SAFETY: `_dispatch_main_q` is the process-lifetime serial main queue in
            // libSystem, and `fps` is packed directly into the context pointer with no
            // heap allocation or borrowing.
            unsafe {
                dispatch_async_f(
                    std::ptr::addr_of!(_dispatch_main_q),
                    (fps as usize) as *mut c_void,
                    apply_fps_on_main_trampoline,
                );
            }
            return;
        }
        apply_preferred_frame_rate_on_main(fps);
    }

    fn set_display_link_paused_on_main(paused: bool) {
        let link = if paused {
            match DISPLAY_LINK.get().filter(|raw| *raw != 0) {
                Some(raw) => raw as Id,
                None => return,
            }
        } else {
            shared_display_link()
        };
        if link.is_null() {
            return;
        }
        send_void_bool(link, sel(b"setPaused:\0"), paused);
    }

    extern "C" fn set_paused_on_main_trampoline(ctx: *mut c_void) {
        set_display_link_paused_on_main((ctx as usize) != 0);
    }

    pub(super) fn set_display_link_paused(paused: bool) {
        if !is_main_thread() {
            // SAFETY: `_dispatch_main_q` is the process-lifetime serial main queue in
            // libSystem, and `paused` is encoded as 0/1 in the context pointer.
            unsafe {
                dispatch_async_f(
                    std::ptr::addr_of!(_dispatch_main_q),
                    usize::from(paused) as *mut c_void,
                    set_paused_on_main_trampoline,
                );
            }
            return;
        }
        set_display_link_paused_on_main(paused);
    }

    pub(super) fn query_max_refresh_hz() -> f32 {
        super::resolve_cached_max_refresh_hz(
            &super::IOS_MAX_REFRESH_HZ_BITS,
            is_main_thread(),
            || {
                let screen_cls = unsafe { objc_getClass(c"UIScreen".as_ptr()) };
                if screen_cls.is_null() {
                    return 0.0;
                }
                let screen = send_id(screen_cls, sel(b"mainScreen\0"));
                if screen.is_null() {
                    return 0.0;
                }
                send_isize(screen, sel(b"maximumFramesPerSecond\0")) as f32
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_ios_target_fps_maps_to_pro_motion_tiers_only() {
        assert_eq!(clamp_ios_target_fps(60), 60);
        assert_eq!(clamp_ios_target_fps(80), 80);
        assert_eq!(clamp_ios_target_fps(120), 120);
        assert_eq!(clamp_ios_target_fps(90), 80);
        assert_ne!(clamp_ios_target_fps(90), 90);
        assert_eq!(clamp_ios_target_fps(70), 60);
        assert_eq!(clamp_ios_target_fps(100), 80);
        assert_eq!(clamp_ios_target_fps(0), 60);
        assert_eq!(clamp_ios_target_fps(200), 120);

        for raw in (0..=1000).chain(std::iter::once(u32::MAX)) {
            let clamped = clamp_ios_target_fps(raw);
            assert!(
                IOS_SUPPORTED_FPS.contains(&clamped),
                "clamp_ios_target_fps({raw}) produced non-tier {clamped}"
            );
        }
    }

    #[test]
    fn apply_ios_target_fps_records_clamped_value_atomically() {
        assert_eq!(last_ios_target_fps(), 60);
        for (input, expected) in [
            (60, 60),
            (80, 80),
            (120, 120),
            (90, 80),
            (70, 60),
            (100, 80),
            (0, 60),
            (200, 120),
        ] {
            let applied = apply_ios_target_fps(input);
            assert_eq!(applied, expected);
            assert_eq!(last_ios_target_fps(), applied);
            assert_ne!(applied, 90);
            assert!(IOS_SUPPORTED_FPS.contains(&last_ios_target_fps()));
        }
        apply_ios_target_fps(60);
    }

    #[cfg(not(target_os = "ios"))]
    #[test]
    fn query_ios_max_refresh_hz_non_ios_stub_returns_60() {
        let hz = query_ios_max_refresh_hz();
        assert!(hz.is_finite() && hz > 0.0);
        assert_eq!(hz, 60.0);
    }

    #[cfg(not(target_os = "ios"))]
    #[test]
    fn set_ios_display_link_paused_non_ios_stub_is_noop() {
        set_ios_display_link_paused(true);
        set_ios_display_link_paused(false);
    }

    #[test]
    fn non_zero_cache_does_not_pin_zero_and_retries_until_valid() {
        let cache: NonZeroCache<usize> = NonZeroCache::new();
        assert_eq!(cache.get(), None);
        let mut attempts = 0u32;

        let first = cache.get_or_try_init(
            |raw| *raw != 0,
            || {
                attempts += 1;
                0
            },
        );
        assert_eq!(first, None);
        assert_eq!(cache.get(), None);

        let second = cache.get_or_try_init(
            |raw| *raw != 0,
            || {
                attempts += 1;
                0
            },
        );
        assert_eq!(second, None);
        assert_eq!(cache.get(), None);

        let third = cache.get_or_try_init(
            |raw| *raw != 0,
            || {
                attempts += 1;
                0x1234usize
            },
        );
        assert_eq!(third, Some(0x1234));
        assert_eq!(cache.get(), Some(0x1234));
        assert_eq!(attempts, 3);

        let after_success = cache.get_or_try_init(
            |raw| *raw != 0,
            || panic!("init must not re-run once a valid non-zero value is cached"),
        );
        assert_eq!(after_success, Some(0x1234));
    }

    #[test]
    fn non_zero_cache_caches_positive_value_for_get() {
        let cache = NonZeroCache::<u32>::new();
        assert_eq!(cache.get_or_try_init(|v| *v > 0, || 120), Some(120));
        assert_eq!(cache.get(), Some(120));
    }

    #[test]
    fn resolve_cached_max_refresh_hz_caches_valid_main_thread_reading_only() {
        let cache = AtomicU32::new(0.0_f32.to_bits());

        // Initially 0.0 off main thread without invoking the reader.
        let initial = resolve_cached_max_refresh_hz(&cache, false, || {
            panic!("reader must not run off main thread");
        });
        assert_eq!(initial, 0.0);

        // Non-positive, NaN, and infinite readings on main thread must not overwrite cache.
        for invalid in [0.0_f32, -60.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let _ = resolve_cached_max_refresh_hz(&cache, true, || invalid);
            let off_main = resolve_cached_max_refresh_hz(&cache, false, || {
                panic!("reader must not run off main thread");
            });
            assert_eq!(off_main, 0.0, "invalid value {invalid} must not be cached");
        }

        // Valid positive main-thread reading is cached and returned off main thread.
        assert_eq!(resolve_cached_max_refresh_hz(&cache, true, || 120.0), 120.0);
        assert_eq!(
            resolve_cached_max_refresh_hz(&cache, false, || {
                panic!("reader must not run off main thread");
            }),
            120.0
        );

        // Invalid readings must preserve the previously cached positive value.
        for invalid in [0.0_f32, -120.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let _ = resolve_cached_max_refresh_hz(&cache, true, || invalid);
            assert_eq!(
                resolve_cached_max_refresh_hz(&cache, false, || {
                    panic!("reader must not run off main thread");
                }),
                120.0,
                "invalid value {invalid} must not clobber cached 120.0 Hz"
            );
        }

        // A later valid main-thread reading updates the cache.
        assert_eq!(resolve_cached_max_refresh_hz(&cache, true, || 60.0), 60.0);
        assert_eq!(
            resolve_cached_max_refresh_hz(&cache, false, || {
                panic!("reader must not run off main thread");
            }),
            60.0
        );
    }
}
