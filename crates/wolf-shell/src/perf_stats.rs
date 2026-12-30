//! Zero-dependency process RSS telemetry, frame timing aggregation, and JSON
//! benchmark reporting for `wolf-shell`.
//!
//! Process resident set size (RSS) is queried natively without extra crates:
//! * Windows: `K32GetProcessMemoryInfo` via `kernel32.dll` (working set).
//! * macOS / iOS: `task_info(TASK_VM_INFO)` physical footprint (`phys_footprint`).
//! * Linux / Android: safe text parsing of `VmRSS:` in `/proc/self/status`,
//!   which is independent of 4 KiB vs 16 KiB Android page sizes.
//! * Other platforms: returns `None`.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Frame/step duration threshold (16 ms) above which a frame counts as a perf spike.
pub const PERF_SPIKE_THRESHOLD_US: u64 = 16_000;

/// Periodic RSS sampling cadence in frames inside [`PerfCollector::record_frame`] when
/// running in benchmark mode (~0.5 s at 60 Hz).
pub const RSS_SAMPLE_INTERVAL_FRAMES: u64 = 30;

/// Periodic RSS sampling cadence in frames inside [`PerfCollector::record_frame`] when
/// running in interactive (non-benchmark) mode (~10 s at 60 Hz).
pub const INTERACTIVE_RSS_SAMPLE_INTERVAL_FRAMES: u64 = 600;

/// Limit per independent timing window. Only benchmark logic/step timings are unbounded.
pub const INTERACTIVE_MAX_SAMPLES: usize = 3_600;

/// 60 Hz logic frame floor in microseconds used when clamping 1% low FPS.
pub const LOGIC_FRAME_FLOOR_US: f64 = 16_667.0;

static BENCH_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "windows")]
pub(crate) mod win32_rss {
    use std::ffi::c_void;
    use std::mem::size_of;

    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[allow(unsafe_code)]
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut c_void,
            ppsmem_counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    pub(crate) fn working_set_bytes() -> Option<u64> {
        let cb = u32::try_from(size_of::<ProcessMemoryCounters>()).ok()?;
        let mut counters = ProcessMemoryCounters {
            cb,
            page_fault_count: 0,
            peak_working_set_size: 0,
            working_set_size: 0,
            quota_peak_paged_pool_usage: 0,
            quota_paged_pool_usage: 0,
            quota_peak_non_paged_pool_usage: 0,
            quota_non_paged_pool_usage: 0,
            pagefile_usage: 0,
            peak_pagefile_usage: 0,
        };

        #[allow(unsafe_code)]
        // SAFETY: `GetCurrentProcess` returns the pseudo-handle for the current process
        // (valid for the lifetime of the process, does not need closing). `counters` is a
        // valid, properly aligned `#[repr(C)]` `PROCESS_MEMORY_COUNTERS` buffer whose
        // byte size matches `cb`.
        let ok = unsafe {
            let process = GetCurrentProcess();
            K32GetProcessMemoryInfo(process, &mut counters, cb)
        };

        if ok != 0 && counters.working_set_size > 0 {
            Some(counters.working_set_size as u64)
        } else {
            None
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) mod apple_rss {
    #![allow(unsafe_code)]

    use core::mem::{offset_of, size_of};

    // XNU osfmk/mach/task_info.h: https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/mach/task_info.h
    const TASK_VM_INFO: i32 = 22;

    // Only `phys_footprint` is read back; all other fields pin the exact C ABI layout
    // of `struct task_vm_info` (`task_vm_info_data_t`) in XNU `osfmk/mach/task_info.h`
    // (LP64: `mach_vm_size_t`/`mach_vm_address_t` = u64, `integer_t` = i32,
    // `natural_t`/`mach_msg_type_number_t` = u32, `int64_t` = i64).
    #[allow(dead_code)]
    #[repr(C)]
    struct TaskVmInfoData {
        virtual_size: u64,
        region_count: i32,
        page_size: i32,
        resident_size: u64,
        resident_size_peak: u64,
        device: u64,
        device_peak: u64,
        internal: u64,
        internal_peak: u64,
        external: u64,
        external_peak: u64,
        reusable: u64,
        reusable_peak: u64,
        purgeable_volatile_pmap: u64,
        purgeable_volatile_resident: u64,
        purgeable_volatile_virtual: u64,
        compressed: u64,
        compressed_peak: u64,
        compressed_lifetime: u64,
        phys_footprint: u64,
        min_address: u64,
        max_address: u64,
        ledger_phys_footprint_peak: i64,
        ledger_purgeable_nonvolatile: i64,
        ledger_purgeable_novolatile_compressed: i64,
        ledger_purgeable_volatile: i64,
        ledger_purgeable_volatile_compressed: i64,
        ledger_tag_network_nonvolatile: i64,
        ledger_tag_network_nonvolatile_compressed: i64,
        ledger_tag_network_volatile: i64,
        ledger_tag_network_volatile_compressed: i64,
        ledger_tag_media_footprint: i64,
        ledger_tag_media_footprint_compressed: i64,
        ledger_tag_media_nofootprint: i64,
        ledger_tag_media_nofootprint_compressed: i64,
        ledger_tag_graphics_footprint: i64,
        ledger_tag_graphics_footprint_compressed: i64,
        ledger_tag_graphics_nofootprint: i64,
        ledger_tag_graphics_nofootprint_compressed: i64,
        ledger_tag_neural_footprint: i64,
        ledger_tag_neural_footprint_compressed: i64,
        ledger_tag_neural_nofootprint: i64,
        ledger_tag_neural_nofootprint_compressed: i64,
        limit_bytes_remaining: u64,
        decompressions: i32,
        ledger_swapins: i64,
        ledger_tag_neural_nofootprint_total: i64,
        ledger_tag_neural_nofootprint_peak: i64,
    }

    const _: () = assert!(size_of::<TaskVmInfoData>().is_multiple_of(size_of::<u32>()));
    const _: () = assert!(size_of::<TaskVmInfoData>() == 376);
    const _: () = assert!(offset_of!(TaskVmInfoData, phys_footprint) == 144);

    const TASK_VM_INFO_COUNT: u32 = (size_of::<TaskVmInfoData>() / size_of::<u32>()) as u32;
    // Minimum `natural_t` words covering all 8 bytes of `phys_footprint`
    // (matches XNU `TASK_VM_INFO_REV1_COUNT` = 38).
    const PHYS_FOOTPRINT_MIN_COUNT: u32 =
        ((offset_of!(TaskVmInfoData, phys_footprint) + size_of::<u64>()) / size_of::<u32>()) as u32;

    const KERN_SUCCESS: i32 = 0;

    #[link(name = "System")]
    extern "C" {
        // `<mach/mach.h>` `mach_task_self()` macro expands to global `mach_task_self_`.
        static mach_task_self_: u32;
        fn task_info(
            target_task: u32,
            flavor: i32,
            task_info_out: *mut i32,
            task_info_out_cnt: *mut u32,
        ) -> i32;
    }

    pub(crate) fn phys_footprint_bytes() -> Option<u64> {
        // SAFETY: `mach_task_self_` is a valid Mach task name port for this process
        // initialized by libSystem. `info` is a valid writable `#[repr(C)]` buffer of
        // `size_of::<TaskVmInfoData>()` bytes and `TASK_VM_INFO_COUNT` `natural_t` words
        // (matching XNU's `task_info_t` capacity of 94), with `count` initialized to its
        // word capacity as `task_info` requires for `CountInOut` parameters.
        let mut info: TaskVmInfoData = unsafe { core::mem::zeroed() };
        let mut count: u32 = TASK_VM_INFO_COUNT;
        let kr = unsafe {
            task_info(
                mach_task_self_,
                TASK_VM_INFO,
                (&mut info as *mut TaskVmInfoData).cast::<i32>(),
                &mut count,
            )
        };
        if kr != KERN_SUCCESS || count < PHYS_FOOTPRINT_MIN_COUNT {
            return None;
        }
        Some(info.phys_footprint)
    }
}

/// Parses `VmRSS:` from Linux/Android `/proc/self/status` contents and returns the
/// resident memory size in bytes.
///
/// Returns `None` when `VmRSS:` is missing, malformed, overflows, or zero.
#[must_use]
pub fn parse_proc_status_vm_rss_bytes(contents: &str) -> Option<u64> {
    for line in contents.lines() {
        let Some(rest) = line.trim_start().strip_prefix("VmRSS:") else {
            continue;
        };
        let mut parts = rest.split_ascii_whitespace();
        let value = parts.next()?.parse::<u64>().ok()?;
        if value == 0 {
            return None;
        }
        let unit = parts.next().unwrap_or("kB");
        let multiplier: u64 = match unit.to_ascii_lowercase().as_str() {
            "kb" | "kib" => 1024,
            "mb" | "mib" => 1024 * 1024,
            "gb" | "gib" => 1024 * 1024 * 1024,
            "b" => 1,
            _ => return None,
        };
        return value.checked_mul(multiplier);
    }
    None
}

/// Reads the current process resident memory size (working set on Windows, `VmRSS` on
/// Linux/Android, `phys_footprint` from `task_info(TASK_VM_INFO)` on macOS/iOS) in bytes.
///
/// Returns `None` on unsupported platforms or if the OS query fails.
#[must_use]
pub fn current_process_rss_bytes() -> Option<u64> {
    use crate::platform::{CurrentPlatform, PlatformServices};

    CurrentPlatform::process_rss_bytes()
}

#[derive(Clone, Debug, Default)]
struct TimingWindow {
    recent_us: VecDeque<u64>,
    samples: u64,
    lifetime_max_us: Option<u64>,
}

impl TimingWindow {
    fn record(&mut self, elapsed: Duration) {
        let us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        if self.recent_us.len() == INTERACTIVE_MAX_SAMPLES {
            self.recent_us.pop_front();
        }
        self.recent_us.push_back(us);
        self.samples = self.samples.saturating_add(1);
        self.lifetime_max_us = Some(self.lifetime_max_us.unwrap_or(0).max(us));
    }

    fn report(&self) -> TimingWindowReport {
        let mut sorted: Vec<_> = self.recent_us.iter().copied().collect();
        sorted.sort_unstable();
        TimingWindowReport {
            samples: self.samples,
            retained: sorted.len(),
            p95_us: (!sorted.is_empty()).then(|| percentile_sorted(&sorted, 95)),
            p99_us: (!sorted.is_empty()).then(|| percentile_sorted(&sorted, 99)),
            max_us: sorted.last().copied(),
            lifetime_max_us: self.lifetime_max_us,
        }
    }
}

/// Accumulates startup latency, per-frame timings, atlas upload counts, and periodic
/// process RSS samples during a benchmark, headless, or interactive run.
///
/// In benchmark mode (`bench_mode = true`), all frame samples are retained for exact
/// full-session percentiles and RSS is sampled every [`RSS_SAMPLE_INTERVAL_FRAMES`]
/// frames. In interactive mode (`bench_mode = false`), per-frame samples are stored in a
/// fixed-capacity circular window ([`INTERACTIVE_MAX_SAMPLES`]) and RSS polling slows to
/// [`INTERACTIVE_RSS_SAMPLE_INTERVAL_FRAMES`] (~10 s at 60 Hz) so multi-hour sessions
/// never grow memory unboundedly.
#[derive(Clone, Debug)]
pub struct PerfCollector {
    bench_mode: bool,
    max_samples: usize,
    rss_sample_interval_frames: u64,
    startup_us: u64,
    start_rss_bytes: Option<u64>,
    peak_rss_bytes: Option<u64>,
    frames_run: u64,
    sum_frame_us: u128,
    max_frame_us: u64,
    sum_step_us: u128,
    max_step_us: u64,
    ring_cursor: usize,
    frame_samples_us: Vec<u64>,
    step_samples_us: Vec<u64>,
    perf_spike_count: u64,
    atlas_uploads: u64,
    atlas_rebuilds: u64,
    render_backend: Option<&'static str>,
    exit_reason: Option<&'static str>,
    pending_input: Option<Instant>,
    input_wake: TimingWindow,
    presentation_step: TimingWindow,
}

impl PerfCollector {
    /// Creates a new benchmark-mode collector recording `startup_us` and sampling the
    /// initial process RSS.
    #[must_use]
    pub fn new(startup_us: u64) -> Self {
        Self::with_capacity(startup_us, 0)
    }

    /// Creates a new interactive-mode collector with bounded sliding-window storage
    /// ([`INTERACTIVE_MAX_SAMPLES`]) and low-frequency RSS polling
    /// ([`INTERACTIVE_RSS_SAMPLE_INTERVAL_FRAMES`]).
    #[must_use]
    pub fn new_interactive(startup_us: u64) -> Self {
        Self::with_mode(startup_us, 0, false)
    }

    /// Creates a new benchmark-mode collector with preallocated frame-sample buffers and
    /// an initial process RSS sample.
    #[must_use]
    pub fn with_capacity(startup_us: u64, expected_frames: usize) -> Self {
        Self::with_mode(startup_us, expected_frames, true)
    }

    /// Creates a new collector configured explicitly for benchmark (`bench_mode = true`)
    /// or bounded interactive (`bench_mode = false`) telemetry.
    #[must_use]
    pub fn with_mode(startup_us: u64, expected_frames: usize, bench_mode: bool) -> Self {
        let start_rss = current_process_rss_bytes();
        let max_samples = if bench_mode {
            usize::MAX
        } else {
            INTERACTIVE_MAX_SAMPLES
        };
        let capacity = expected_frames.min(max_samples);
        Self {
            bench_mode,
            max_samples,
            rss_sample_interval_frames: if bench_mode {
                RSS_SAMPLE_INTERVAL_FRAMES
            } else {
                INTERACTIVE_RSS_SAMPLE_INTERVAL_FRAMES
            },
            startup_us,
            start_rss_bytes: start_rss,
            peak_rss_bytes: start_rss,
            frames_run: 0,
            sum_frame_us: 0,
            max_frame_us: 0,
            sum_step_us: 0,
            max_step_us: 0,
            ring_cursor: 0,
            frame_samples_us: Vec::with_capacity(capacity),
            step_samples_us: Vec::with_capacity(capacity),
            perf_spike_count: 0,
            atlas_uploads: 0,
            atlas_rebuilds: 0,
            render_backend: None,
            exit_reason: None,
            pending_input: None,
            input_wake: TimingWindow::default(),
            presentation_step: TimingWindow::default(),
        }
    }

    /// Creates a deterministic benchmark-mode collector with an explicit initial RSS
    /// sample (does not query the OS).
    #[must_use]
    pub fn with_initial_rss(startup_us: u64, start_rss_bytes: Option<u64>) -> Self {
        Self::with_initial_rss_and_mode(startup_us, start_rss_bytes, true)
    }

    /// Creates a deterministic collector with an explicit initial RSS sample and
    /// benchmark/interactive mode selection (does not query the OS).
    #[must_use]
    pub fn with_initial_rss_and_mode(
        startup_us: u64,
        start_rss_bytes: Option<u64>,
        bench_mode: bool,
    ) -> Self {
        let max_samples = if bench_mode {
            usize::MAX
        } else {
            INTERACTIVE_MAX_SAMPLES
        };
        Self {
            bench_mode,
            max_samples,
            rss_sample_interval_frames: if bench_mode {
                RSS_SAMPLE_INTERVAL_FRAMES
            } else {
                INTERACTIVE_RSS_SAMPLE_INTERVAL_FRAMES
            },
            startup_us,
            start_rss_bytes,
            peak_rss_bytes: start_rss_bytes,
            frames_run: 0,
            sum_frame_us: 0,
            max_frame_us: 0,
            sum_step_us: 0,
            max_step_us: 0,
            ring_cursor: 0,
            frame_samples_us: Vec::new(),
            step_samples_us: Vec::new(),
            perf_spike_count: 0,
            atlas_uploads: 0,
            atlas_rebuilds: 0,
            render_backend: None,
            exit_reason: None,
            pending_input: None,
            input_wake: TimingWindow::default(),
            presentation_step: TimingWindow::default(),
        }
    }

    /// Whether this collector is in unbounded exact benchmark mode.
    #[must_use]
    pub const fn is_bench_mode(&self) -> bool {
        self.bench_mode
    }

    pub fn note_render_backend(&mut self, backend: &str) {
        self.render_backend = match backend {
            "Gl" | "gl" | "OpenGL" => Some("gl"),
            "Metal" | "metal" => Some("metal"),
            "Vulkan" | "vulkan" => Some("vulkan"),
            "Dx12" | "dx12" => Some("dx12"),
            "BrowserWebGpu" | "browserwebgpu" | "webgpu" => Some("webgpu"),
            _ => None,
        };
    }

    pub fn note_exit_reason(&mut self, reason: &str) {
        self.exit_reason = [
            "clean_exit",
            "quit_requested",
            "renderer_init_error",
            "event_loop_error",
            "window_create_error",
            "session_open_error",
            "cli_error",
            "panic",
            "frames_limit",
            "close_requested",
            "device_lost_exhausted",
        ]
        .into_iter()
        .find(|candidate| *candidate == reason);
    }

    pub fn note_input_received(&mut self, now: Instant) {
        self.pending_input = Some(self.pending_input.map_or(now, |previous| previous.min(now)));
    }

    pub fn discard_pending_input(&mut self) {
        self.pending_input = None;
    }

    pub fn note_logic_wake(&mut self, now: Instant) {
        let Some(elapsed) = self
            .pending_input
            .and_then(|start| now.checked_duration_since(start))
        else {
            return;
        };
        self.pending_input = None;
        self.input_wake.record(elapsed);
    }

    /// Record one completed render step, including render-only redraws. Measure from
    /// render preparation through presentation and glyph retries, excluding the logic tick.
    pub fn record_presentation(&mut self, elapsed: Duration) {
        self.presentation_step.record(elapsed);
    }

    /// Number of per-frame timing samples currently stored in memory.
    #[must_use]
    pub fn retained_sample_count(&self) -> usize {
        self.frame_samples_us.len()
    }

    /// Periodic RSS sampling cadence in frames for this collector's mode.
    #[must_use]
    pub const fn rss_sample_interval_frames(&self) -> u64 {
        self.rss_sample_interval_frames
    }

    /// Records one completed frame's logic time (`frame_us`), total step time
    /// (`step_us` = logic + atlas sync + present), and atlas upload/rebuild counts.
    ///
    /// Samples process RSS once every [`Self::rss_sample_interval_frames`] frames so
    /// tracking `peak_rss_bytes` adds negligible overhead.
    pub fn record_frame(
        &mut self,
        frame_us: u64,
        step_us: u64,
        atlas_uploads: u64,
        atlas_rebuilds: u64,
    ) {
        self.push_frame_metrics(frame_us, step_us, atlas_uploads, atlas_rebuilds);
        if self.rss_sample_interval_frames > 0
            && self
                .frames_run
                .is_multiple_of(self.rss_sample_interval_frames)
        {
            self.sample_rss();
        }
    }

    /// Deterministic variant of [`Self::record_frame`] that accepts an explicit optional
    /// RSS sample instead of querying the OS.
    pub fn record_frame_with_rss(
        &mut self,
        frame_us: u64,
        step_us: u64,
        atlas_uploads: u64,
        atlas_rebuilds: u64,
        rss_bytes: Option<u64>,
    ) {
        self.push_frame_metrics(frame_us, step_us, atlas_uploads, atlas_rebuilds);
        self.observe_rss(rss_bytes);
    }

    fn push_frame_metrics(
        &mut self,
        frame_us: u64,
        step_us: u64,
        atlas_uploads: u64,
        atlas_rebuilds: u64,
    ) {
        self.frames_run = self.frames_run.saturating_add(1);
        self.sum_frame_us = self.sum_frame_us.saturating_add(u128::from(frame_us));
        self.max_frame_us = self.max_frame_us.max(frame_us);
        self.sum_step_us = self.sum_step_us.saturating_add(u128::from(step_us));
        self.max_step_us = self.max_step_us.max(step_us);

        if self.bench_mode || self.frame_samples_us.len() < self.max_samples {
            self.frame_samples_us.push(frame_us);
            self.step_samples_us.push(step_us);
        } else if self.max_samples > 0 {
            let idx = self.ring_cursor;
            self.frame_samples_us[idx] = frame_us;
            self.step_samples_us[idx] = step_us;
            self.ring_cursor = (idx + 1) % self.max_samples;
        }

        if step_us > PERF_SPIKE_THRESHOLD_US || frame_us > PERF_SPIKE_THRESHOLD_US {
            self.perf_spike_count = self.perf_spike_count.saturating_add(1);
        }
        self.atlas_uploads = self.atlas_uploads.saturating_add(atlas_uploads);
        self.atlas_rebuilds = self.atlas_rebuilds.saturating_add(atlas_rebuilds);
    }

    /// Queries the current process RSS and folds it into `peak_rss_bytes`.
    pub fn sample_rss(&mut self) {
        self.observe_rss(current_process_rss_bytes());
    }

    /// Folds an explicit RSS observation into `peak_rss_bytes`.
    pub fn observe_rss(&mut self, rss_bytes: Option<u64>) {
        if let Some(rss) = rss_bytes {
            self.peak_rss_bytes = Some(self.peak_rss_bytes.map_or(rss, |peak| peak.max(rss)));
        }
    }

    /// Number of recorded frames so far.
    #[must_use]
    pub const fn frames_run(&self) -> u64 {
        self.frames_run
    }

    /// Recorded startup duration in microseconds.
    #[must_use]
    pub const fn startup_us(&self) -> u64 {
        self.startup_us
    }

    /// Number of frames exceeding [`PERF_SPIKE_THRESHOLD_US`].
    #[must_use]
    pub const fn perf_spike_count(&self) -> u64 {
        self.perf_spike_count
    }

    /// Cumulative atlas page uploads recorded so far.
    #[must_use]
    pub const fn atlas_uploads(&self) -> u64 {
        self.atlas_uploads
    }

    /// Cumulative atlas texture allocations/rebuilds recorded so far.
    #[must_use]
    pub const fn atlas_rebuilds(&self) -> u64 {
        self.atlas_rebuilds
    }

    /// Process RSS captured when the collector was created, if available.
    #[must_use]
    pub const fn start_rss_bytes(&self) -> Option<u64> {
        self.start_rss_bytes
    }

    /// Maximum process RSS observed so far, if available.
    #[must_use]
    pub const fn peak_rss_bytes(&self) -> Option<u64> {
        self.peak_rss_bytes
    }

    /// Samples final process RSS and produces a finalized [`BenchReport`].
    #[must_use]
    pub fn finish(
        &mut self,
        entry: impl Into<String>,
        atlas_pages: usize,
        last_sprites: usize,
        last_texts: usize,
        asset_cache_bytes: usize,
    ) -> BenchReport {
        let end_rss = current_process_rss_bytes();
        self.finish_with_end_rss(
            entry,
            atlas_pages,
            last_sprites,
            last_texts,
            asset_cache_bytes,
            end_rss,
        )
    }

    /// Deterministic variant of [`Self::finish`] accepting an explicit ending RSS sample.
    #[must_use]
    pub fn finish_with_end_rss(
        &mut self,
        entry: impl Into<String>,
        atlas_pages: usize,
        last_sprites: usize,
        last_texts: usize,
        asset_cache_bytes: usize,
        end_rss_bytes: Option<u64>,
    ) -> BenchReport {
        self.observe_rss(end_rss_bytes);

        let frames_run = self.frames_run;

        let mut sorted_frames = self.frame_samples_us.clone();
        sorted_frames.sort_unstable();
        let avg_frame_us = if frames_run == 0 {
            0
        } else {
            (self.sum_frame_us / u128::from(frames_run)) as u64
        };
        let p50_frame_us = percentile_sorted(&sorted_frames, 50);
        let p95_frame_us = percentile_sorted(&sorted_frames, 95);
        let p99_frame_us = percentile_sorted(&sorted_frames, 99);
        let max_frame_us = self.max_frame_us;

        let mut sorted_steps = self.step_samples_us.clone();
        sorted_steps.sort_unstable();
        let avg_step_us = if frames_run == 0 {
            0
        } else {
            (self.sum_step_us / u128::from(frames_run)) as u64
        };
        let p95_step_us = percentile_sorted(&sorted_steps, 95);
        let p99_step_us = percentile_sorted(&sorted_steps, 99);
        let max_step_us = self.max_step_us;

        let mut effective_times: Vec<u64> = self
            .frame_samples_us
            .iter()
            .zip(self.step_samples_us.iter())
            .map(|(&f, &s)| f.max(s))
            .collect();
        effective_times.sort_unstable();
        let one_percent_low_fps = compute_one_percent_low_fps(&effective_times);

        BenchReport {
            entry: entry.into(),
            timing_samples: self.retained_sample_count(),
            percentile_scope: if self.bench_mode {
                "all_samples"
            } else {
                "recent_window"
            },
            render_backend: self.render_backend,
            exit_reason: self.exit_reason,
            input_wake: self.input_wake.report(),
            presentation_step: self.presentation_step.report(),
            frames_run,
            startup_ms: self.startup_us as f64 / 1_000.0,
            avg_frame_us,
            p50_frame_us,
            p95_frame_us,
            p99_frame_us,
            max_frame_us,
            avg_step_us,
            p95_step_us,
            p99_step_us,
            max_step_us,
            one_percent_low_fps,
            perf_spike_count: self.perf_spike_count,
            atlas_pages,
            atlas_uploads: self.atlas_uploads,
            atlas_rebuilds: self.atlas_rebuilds,
            last_sprites,
            last_texts,
            asset_cache_bytes,
            start_rss_bytes: self.start_rss_bytes,
            peak_rss_bytes: self.peak_rss_bytes,
            end_rss_bytes,
        }
    }
}

/// Percentiles and max_us use the retained window in both collector modes.
/// samples and lifetime_max_us cover the entire session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimingWindowReport {
    pub samples: u64,
    pub retained: usize,
    pub p95_us: Option<u64>,
    pub p99_us: Option<u64>,
    pub max_us: Option<u64>,
    pub lifetime_max_us: Option<u64>,
}

impl TimingWindowReport {
    fn write_json_field(&self, out: &mut String, key: &str) {
        let _ = writeln!(
            out,
            concat!(
                "    \"{}\": {{\"samples\": {}, \"retained\": {}, \"scope\": \"recent_window\", ",
                "\"p95\": {}, \"p99\": {}, \"max\": {}, \"lifetime_max\": {}}},"
            ),
            key,
            self.samples,
            self.retained,
            format_opt_u64(self.p95_us),
            format_opt_u64(self.p99_us),
            format_opt_u64(self.max_us),
            format_opt_u64(self.lifetime_max_us),
        );
    }
}

/// Event receipt to the next logic wake.
pub type InputWakeReport = TimingWindowReport;

#[derive(Clone, Debug, PartialEq)]
pub struct BenchReport {
    pub input_wake: InputWakeReport,
    pub presentation_step: TimingWindowReport,
    pub timing_samples: usize,
    pub percentile_scope: &'static str,
    pub render_backend: Option<&'static str>,
    pub exit_reason: Option<&'static str>,
    /// Entry mode label (e.g. `"menu"`, `"boot"`, `"slot:1"`).
    pub entry: String,
    /// Total logic frames executed.
    pub frames_run: u64,
    /// Session startup latency in milliseconds.
    pub startup_ms: f64,
    /// Mean `Game::frame()` logic duration in microseconds.
    pub avg_frame_us: u64,
    /// Median (50th percentile) `Game::frame()` duration in microseconds.
    pub p50_frame_us: u64,
    /// 95th percentile `Game::frame()` duration in microseconds.
    pub p95_frame_us: u64,
    /// 99th percentile `Game::frame()` duration in microseconds.
    pub p99_frame_us: u64,
    /// Maximum `Game::frame()` duration in microseconds.
    pub max_frame_us: u64,
    /// Mean total step (`frame + atlas_sync + present`) duration in microseconds.
    pub avg_step_us: u64,
    /// 95th percentile total step duration in microseconds.
    pub p95_step_us: u64,
    /// 99th percentile total step duration in microseconds.
    pub p99_step_us: u64,
    /// Maximum total step duration in microseconds.
    pub max_step_us: u64,
    /// 1% low FPS computed from the slowest 1% of frame times clamped to the 60 Hz floor.
    pub one_percent_low_fps: f64,
    /// Count of frames where `step_us > 16_000` or `frame_us > 16_000`.
    pub perf_spike_count: u64,
    /// Resident GPU atlas page count at the end of the run.
    pub atlas_pages: usize,
    /// Cumulative atlas page uploads across the run.
    pub atlas_uploads: u64,
    /// Cumulative atlas texture allocations/rebuilds across the run.
    pub atlas_rebuilds: u64,
    /// Sprite count submitted on the final frame.
    pub last_sprites: usize,
    /// Logical text count submitted on the final frame.
    pub last_texts: usize,
    /// Resident byte footprint of the asset cache at the end of the run.
    pub asset_cache_bytes: usize,
    /// Process RSS in bytes at session start, when available on the host OS.
    pub start_rss_bytes: Option<u64>,
    /// Peak process RSS in bytes observed across the run, when available on the host OS.
    pub peak_rss_bytes: Option<u64>,
    /// Process RSS in bytes at session end, when available on the host OS.
    pub end_rss_bytes: Option<u64>,
}

impl BenchReport {
    /// Serializes the report to deterministic, RFC 8259 compliant pretty JSON.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(640);
        out.push_str("{\n");
        let identity = diagnostic_build_identity(option_env!("IMOUTO_BUILD_ID"));
        let version = identity
            .map(|(_, version)| version)
            .or_else(|| diagnostic_version(env!("CARGO_PKG_VERSION")));
        let _ = writeln!(out, "  \"diagnostics\": {{");
        let _ = writeln!(out, "    \"version\": {},", json_option(version));
        let _ = writeln!(
            out,
            "    \"source_commit\": {},",
            json_option(identity.map(|(sha, _)| sha))
        );
        let _ = writeln!(out, "    \"platform\": \"{}\",", std::env::consts::OS);
        let _ = writeln!(out, "    \"architecture\": \"{}\",", std::env::consts::ARCH);
        let _ = writeln!(
            out,
            "    \"render_backend\": {},",
            json_option(self.render_backend)
        );
        let _ = writeln!(
            out,
            "    \"exit_reason\": {},",
            json_option(self.exit_reason)
        );
        let _ = writeln!(out, "    \"timing_samples\": {},", self.timing_samples);
        let _ = writeln!(
            out,
            "    \"percentile_scope\": {},",
            json_option(Some(self.percentile_scope))
        );
        let _ = writeln!(out, "    \"timing_metric\": \"logic_and_step_elapsed_us\",");
        let _ = writeln!(out, "    \"memory_metric\": \"{}\",", memory_metric());
        self.input_wake
            .write_json_field(&mut out, "input_wake_latency_us");
        self.presentation_step
            .write_json_field(&mut out, "presentation_step_us");
        let _ = writeln!(out, "    \"power_watts\": null");
        let _ = writeln!(out, "  }},");
        let _ = writeln!(out, "  \"entry\": \"{}\",", escape_json_string(&self.entry));
        let _ = writeln!(out, "  \"frames_run\": {},", self.frames_run);
        let _ = writeln!(
            out,
            "  \"startup_ms\": {:.3},",
            sanitize_json_f64(self.startup_ms)
        );
        // HeadlessReport keeps numeric fields. JSON distinguishes an empty window from 0 µs.
        let percentile = |us| format_opt_u64((self.timing_samples != 0).then_some(us));
        let _ = writeln!(out, "  \"avg_frame_us\": {},", self.avg_frame_us);
        let _ = writeln!(
            out,
            "  \"p50_frame_us\": {},",
            percentile(self.p50_frame_us)
        );
        let _ = writeln!(
            out,
            "  \"p95_frame_us\": {},",
            percentile(self.p95_frame_us)
        );
        let _ = writeln!(
            out,
            "  \"p99_frame_us\": {},",
            percentile(self.p99_frame_us)
        );
        let _ = writeln!(out, "  \"max_frame_us\": {},", self.max_frame_us);
        let _ = writeln!(out, "  \"avg_step_us\": {},", self.avg_step_us);
        let _ = writeln!(out, "  \"p95_step_us\": {},", percentile(self.p95_step_us));
        let _ = writeln!(out, "  \"p99_step_us\": {},", percentile(self.p99_step_us));
        let _ = writeln!(out, "  \"max_step_us\": {},", self.max_step_us);
        let _ = writeln!(
            out,
            "  \"one_percent_low_fps\": {:.2},",
            sanitize_json_f64(self.one_percent_low_fps)
        );
        let _ = writeln!(out, "  \"perf_spike_count\": {},", self.perf_spike_count);
        let _ = writeln!(out, "  \"atlas_pages\": {},", self.atlas_pages);
        let _ = writeln!(out, "  \"atlas_uploads\": {},", self.atlas_uploads);
        let _ = writeln!(out, "  \"atlas_rebuilds\": {},", self.atlas_rebuilds);
        let _ = writeln!(out, "  \"last_sprites\": {},", self.last_sprites);
        let _ = writeln!(out, "  \"last_texts\": {},", self.last_texts);
        let _ = writeln!(out, "  \"asset_cache_bytes\": {},", self.asset_cache_bytes);
        let _ = writeln!(
            out,
            "  \"start_rss_bytes\": {},",
            format_opt_u64(self.start_rss_bytes)
        );
        let _ = writeln!(
            out,
            "  \"peak_rss_bytes\": {},",
            format_opt_u64(self.peak_rss_bytes)
        );
        let _ = writeln!(
            out,
            "  \"end_rss_bytes\": {}",
            format_opt_u64(self.end_rss_bytes)
        );
        out.push_str("}\n");
        out
    }

    /// Writes the JSON report atomically to `path` via a sibling `.tmp` file and rename,
    /// creating parent directories if needed.
    pub fn write_json(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|err| format!("create bench report parent dir: {:?}", err.kind()))?;
            }
        }

        let seq = BENCH_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut tmp_os = path.as_os_str().to_os_string();
        tmp_os.push(format!(".{}.{}.tmp", std::process::id(), seq));
        let tmp_path = PathBuf::from(tmp_os);

        let payload = self.to_json();
        let write_result = (|| -> std::io::Result<()> {
            let mut file = File::create(&tmp_path)?;
            file.write_all(payload.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("write temp bench report: {:?}", err.kind()));
        }

        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("rename temp bench report: {:?}", err.kind()));
        }

        Ok(())
    }
}

fn percentile_sorted(sorted: &[u64], percentile: u32) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (sorted.len().saturating_mul(percentile as usize)).div_ceil(100);
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

/// Public versions use the release numeric/rc grammar; arbitrary labels are private.
pub fn diagnostic_version(value: &str) -> Option<&str> {
    let number = |part: &str| {
        !part.is_empty()
            && part.len() <= 5
            && part.bytes().all(|b| b.is_ascii_digit())
            && (part.len() == 1 || !part.starts_with('0'))
    };
    let core = if let Some((core, prerelease)) = value.split_once('-') {
        let candidate = prerelease.strip_prefix("rc")?;
        if !number(candidate) || candidate == "0" {
            return None;
        }
        core
    } else {
        value
    };
    let mut components = core.split('.');
    for _ in 0..3 {
        if !number(components.next()?) {
            return None;
        }
    }
    components.next().is_none().then_some(value)
}

pub fn diagnostic_build_identity(value: Option<&str>) -> Option<(&str, &str)> {
    let mut parts = value?.split('/');
    if parts.next()? != "imouto" {
        return None;
    }
    let sha = parts.next()?;
    let version = parts.next()?;
    if sha.len() != 40
        || !sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || diagnostic_version(version).is_none()
        || !parts.next()?.is_empty()
        || parts.next().is_some()
    {
        return None;
    }
    Some((sha, version))
}

fn json_option(value: Option<&str>) -> String {
    value.map_or_else(
        || "null".into(),
        |v| format!("\"{}\"", escape_json_string(v)),
    )
}

fn memory_metric() -> &'static str {
    if cfg!(target_os = "windows") {
        "sampled_working_set_bytes"
    } else if cfg!(any(target_os = "macos", target_os = "ios")) {
        "sampled_phys_footprint_bytes"
    } else {
        "sampled_rss_bytes"
    }
}

fn compute_one_percent_low_fps(sorted_effective_us: &[u64]) -> f64 {
    if sorted_effective_us.is_empty() {
        return 0.0;
    }
    let slowest_count = sorted_effective_us.len().div_ceil(100).max(1);
    let start = sorted_effective_us.len() - slowest_count;
    let sum: u128 = sorted_effective_us[start..]
        .iter()
        .map(|&v| u128::from(v))
        .sum();
    let avg_slowest_1pct_us = sum as f64 / slowest_count as f64;
    1_000_000.0 / avg_slowest_1pct_us.max(LOGIC_FRAME_FLOOR_US)
}

fn sanitize_json_f64(value: f64) -> f64 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

fn format_opt_u64(value: Option<u64>) -> String {
    match value {
        Some(v) => v.to_string(),
        None => "null".to_owned(),
    }
}

fn escape_json_string(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\x08' => escaped.push_str("\\b"),
            '\x0c' => escaped.push_str("\\f"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(escaped, "\\u{:04x}", c as u32);
            }
            c => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{
        current_process_rss_bytes, escape_json_string, parse_proc_status_vm_rss_bytes, BenchReport,
        PerfCollector, LOGIC_FRAME_FLOOR_US,
    };

    fn unique_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wolf_shell_perf_{label}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn current_process_rss_reports_nonzero_on_supported_platforms() {
        let rss = current_process_rss_bytes();
        #[cfg(any(
            target_os = "windows",
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios"
        ))]
        {
            let bytes = rss.expect("RSS/phys_footprint should be readable on supported platforms");
            assert!(bytes > 0, "expected positive RSS, got {bytes}");
        }
        #[cfg(not(any(
            target_os = "windows",
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios"
        )))]
        {
            assert!(rss.is_none());
        }
    }

    #[test]
    fn parse_proc_status_vm_rss_parses_kib_and_handles_edge_cases() {
        let sample = "\
Name:\twolf-shell
State:\tR (running)
VmPeak:\t  120400 kB
VmSize:\t  118200 kB
VmRSS:\t   48120 kB
RssAnon:\t   32000 kB
";
        assert_eq!(parse_proc_status_vm_rss_bytes(sample), Some(48_120 * 1024));
        assert_eq!(
            parse_proc_status_vm_rss_bytes("VmRSS: 16 MB\n"),
            Some(16 * 1024 * 1024)
        );
        assert_eq!(
            parse_proc_status_vm_rss_bytes("VmRSS: 4096 B\n"),
            Some(4096)
        );
        assert_eq!(parse_proc_status_vm_rss_bytes("VmRSS: 0 kB\n"), None);
        assert_eq!(parse_proc_status_vm_rss_bytes("VmSize: 100 kB\n"), None);
        assert_eq!(parse_proc_status_vm_rss_bytes("VmRSS: abc kB\n"), None);
        assert_eq!(parse_proc_status_vm_rss_bytes("VmRSS: 12 widgets\n"), None);
    }

    #[test]
    fn perf_collector_percentiles_spikes_and_one_percent_low_fps() {
        let mut collector = PerfCollector::with_initial_rss(12_345, Some(50_000_000));
        // 100 frames: 1..=100 where frame i has frame_us = i*100, step_us = i*200.
        // Spike threshold is 16_000: step_us > 16_000 for i = 81..=100 (20 spikes).
        for i in 1..=100u64 {
            let rss = if i == 50 { Some(65_000_000) } else { None };
            collector.record_frame_with_rss(i * 100, i * 200, 1, u64::from(i == 1), rss);
        }

        assert_eq!(collector.frames_run(), 100);
        assert_eq!(collector.perf_spike_count(), 20);
        assert_eq!(collector.atlas_uploads(), 100);
        assert_eq!(collector.atlas_rebuilds(), 1);

        let report = collector.finish_with_end_rss("menu", 2, 120, 14, 8_388_608, Some(60_000_000));

        assert_eq!(report.entry, "menu");
        assert_eq!(report.frames_run, 100);
        assert!((report.startup_ms - 12.345).abs() < 1e-6);
        assert_eq!(report.avg_frame_us, 5_050);
        assert_eq!(report.p50_frame_us, 5_000);
        assert_eq!(report.p95_frame_us, 9_500);
        assert_eq!(report.p99_frame_us, 9_900);
        assert_eq!(report.max_frame_us, 10_000);
        assert_eq!(report.avg_step_us, 10_100);
        assert_eq!(report.p95_step_us, 19_000);
        assert_eq!(report.p99_step_us, 19_800);
        assert_eq!(report.max_step_us, 20_000);
        // Slowest 1% of 100 frames is the single slowest frame (20_000 us -> 50.0 FPS).
        assert!((report.one_percent_low_fps - 50.0).abs() < 1e-6);
        assert_eq!(report.perf_spike_count, 20);
        assert_eq!(report.atlas_pages, 2);
        assert_eq!(report.atlas_uploads, 100);
        assert_eq!(report.atlas_rebuilds, 1);
        assert_eq!(report.last_sprites, 120);
        assert_eq!(report.last_texts, 14);
        assert_eq!(report.asset_cache_bytes, 8_388_608);
        assert_eq!(report.start_rss_bytes, Some(50_000_000));
        assert_eq!(report.peak_rss_bytes, Some(65_000_000));
        assert_eq!(report.end_rss_bytes, Some(60_000_000));
    }

    #[test]
    fn fast_60hz_capped_run_clamps_one_percent_low_to_floor() {
        let mut collector = PerfCollector::with_initial_rss(5_000, None);
        for _ in 0..200 {
            collector.record_frame_with_rss(400, 900, 0, 0, None);
        }
        let report = collector.finish_with_end_rss("boot", 1, 4, 0, 0, None);
        assert_eq!(report.perf_spike_count, 0);
        let expected_fps = 1_000_000.0 / LOGIC_FRAME_FLOOR_US;
        assert!((report.one_percent_low_fps - expected_fps).abs() < 1e-6);
        assert!(report.one_percent_low_fps <= 60.0);
    }

    #[test]
    fn empty_collector_produces_zeroed_report() {
        let mut collector = PerfCollector::with_initial_rss(0, None);
        let report = collector.finish_with_end_rss("empty", 0, 0, 0, 0, None);
        assert_eq!(report.frames_run, 0);
        assert_eq!(report.avg_frame_us, 0);
        assert_eq!(report.p50_frame_us, 0);
        assert_eq!(report.p99_step_us, 0);
        let json = report.to_json();
        for key in [
            "p50_frame_us",
            "p95_frame_us",
            "p99_frame_us",
            "p95_step_us",
            "p99_step_us",
        ] {
            assert!(json.contains(&format!("\"{key}\": null,")), "{key}");
        }
        assert_eq!(report.one_percent_low_fps, 0.0);
        assert!(report.start_rss_bytes.is_none());
        assert!(report.peak_rss_bytes.is_none());
        assert!(report.end_rss_bytes.is_none());
    }

    #[test]
    fn json_escaping_and_atomic_write_json_work_end_to_end() {
        assert_eq!(
            escape_json_string("a\"b\\c\nd\te\x01"),
            "a\\\"b\\\\c\\nd\\te\\u0001"
        );

        let report = BenchReport {
            input_wake: super::InputWakeReport::default(),
            presentation_step: super::TimingWindowReport::default(),
            timing_samples: 240,
            percentile_scope: "all_samples",
            render_backend: None,
            exit_reason: None,
            entry: "slot:\"1\"\\demo".to_owned(),
            frames_run: 240,
            startup_ms: 42.125,
            avg_frame_us: 320,
            p50_frame_us: 300,
            p95_frame_us: 510,
            p99_frame_us: 780,
            max_frame_us: 950,
            avg_step_us: 640,
            p95_step_us: 1_100,
            p99_step_us: 1_500,
            max_step_us: 2_000,
            one_percent_low_fps: 60.0,
            perf_spike_count: 0,
            atlas_pages: 3,
            atlas_uploads: 5,
            atlas_rebuilds: 3,
            last_sprites: 48,
            last_texts: 6,
            asset_cache_bytes: 1_048_576,
            start_rss_bytes: Some(40_000_000),
            peak_rss_bytes: Some(45_000_000),
            end_rss_bytes: None,
        };

        let json = report.to_json();
        assert!(json.starts_with("{\n"));
        assert!(json.ends_with("}\n"));
        assert!(json.contains("\"entry\": \"slot:\\\"1\\\"\\\\demo\","));
        assert!(json.contains("\"startup_ms\": 42.125,"));
        assert!(json.contains("\"one_percent_low_fps\": 60.00,"));
        assert!(json.contains("\"start_rss_bytes\": 40000000,"));
        assert!(json.contains("\"end_rss_bytes\": null\n"));

        let dir = unique_temp_dir("write_json");
        let nested_path = dir.join("nested").join("bench.json");
        report.write_json(&nested_path).expect("write bench json");

        let on_disk = fs::read_to_string(&nested_path).expect("read written json");
        assert_eq!(on_disk, json);

        // Second write atomically replaces the existing file and leaves no `.tmp` sibling.
        let mut updated = report.clone();
        updated.frames_run = 480;
        updated
            .write_json(&nested_path)
            .expect("overwrite bench json");
        let on_disk_updated = fs::read_to_string(&nested_path).expect("read updated json");
        assert!(on_disk_updated.contains("\"frames_run\": 480,"));
        assert!(!dir.join("nested").join("bench.json.tmp").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn interactive_mode_bounds_sample_storage_and_slows_rss_cadence() {
        let mut collector =
            PerfCollector::with_initial_rss_and_mode(1_000, Some(30_000_000), false);
        assert!(!collector.is_bench_mode());
        assert_eq!(
            collector.rss_sample_interval_frames(),
            super::INTERACTIVE_RSS_SAMPLE_INTERVAL_FRAMES
        );

        let total_frames = (super::INTERACTIVE_MAX_SAMPLES as u64) * 4 + 123;
        // Inject an early outlier spike before the sliding window wraps around.
        collector.record_frame_with_rss(25_000, 30_000, 2, 1, Some(35_000_000));
        for _ in 1..total_frames {
            collector.record_frame_with_rss(500, 1_000, 0, 0, None);
        }

        assert_eq!(collector.frames_run(), total_frames);
        assert_eq!(
            collector.retained_sample_count(),
            super::INTERACTIVE_MAX_SAMPLES,
            "interactive mode must cap retained samples at INTERACTIVE_MAX_SAMPLES"
        );
        assert_eq!(collector.perf_spike_count(), 1);

        let report = collector.finish_with_end_rss("boot", 1, 10, 2, 4096, Some(32_000_000));
        assert_eq!(report.frames_run, total_frames);
        assert_eq!(report.max_frame_us, 25_000);
        assert_eq!(report.max_step_us, 30_000);
        assert_eq!(report.p99_frame_us, 500);
        assert_eq!(report.p99_step_us, 1_000);
        assert_eq!(report.peak_rss_bytes, Some(35_000_000));
    }

    #[test]
    fn bench_mode_retains_all_samples_and_uses_fast_rss_cadence() {
        let mut collector = PerfCollector::with_initial_rss_and_mode(1_000, None, true);
        assert!(collector.is_bench_mode());
        assert_eq!(
            collector.rss_sample_interval_frames(),
            super::RSS_SAMPLE_INTERVAL_FRAMES
        );
        let n = (super::INTERACTIVE_MAX_SAMPLES as u64) + 50;
        for i in 0..n {
            collector.record_frame_with_rss(i, i + 10, 0, 0, None);
        }
        assert_eq!(collector.frames_run(), n);
        assert_eq!(collector.retained_sample_count(), n as usize);
    }
}
