use std::time::{Duration, Instant};
use wolf_shell::frame_pacing::{
    advance_deadline_no_burst_ns, logic_ticks_due_ns, simulate_decoupled_pacing,
    LOGIC_FRAME_DURATION, MAX_LOGIC_CATCHUP_TICKS,
};
use wolf_shell::lifecycle::ExitReason;
use wolf_shell::perf_stats::{
    diagnostic_build_identity, diagnostic_version, PerfCollector, INTERACTIVE_MAX_SAMPLES,
};

#[test]
fn two_hour_render_schedules_preserve_the_same_logic_clock() {
    let duration = Duration::from_secs(2 * 60 * 60);
    let expected = (duration.as_nanos() / LOGIC_FRAME_DURATION.as_nanos()) as u32 + 1;
    for fps in [15, 60, 90, 120] {
        let (logic, renders) = simulate_decoupled_pacing(fps, duration);
        assert_eq!(logic, expected, "render tier {fps}");
        assert!(renders.abs_diff(fps * 7200) <= 1);
    }
}

#[test]
fn resume_deadlines_do_not_replay_the_suspended_time() {
    let frame = LOGIC_FRAME_DURATION.as_nanos() as u64;
    for pause in [3_000_000_000, 1_800_000_000_000] {
        for idle in [false, true] {
            let (ticks, next) = logic_ticks_due_ns(pause, 0, idle);
            assert_eq!(ticks, if idle { MAX_LOGIC_CATCHUP_TICKS } else { 1 });
            assert_eq!(next, pause + frame);
            assert_eq!(logic_ticks_due_ns(pause, next, idle), (0, next));
            assert_eq!(advance_deadline_no_burst_ns(0, pause, frame), pause + frame);
        }
    }
}

#[test]
fn interactive_percentiles_are_bounded_and_lifetime_totals_remain_distinct() {
    let mut perf = PerfCollector::with_initial_rss_and_mode(500, Some(10), false);
    let now = Instant::now();
    for index in 0..216_000u64 {
        let at = now + Duration::from_millis(index * 17);
        perf.note_input_received(at);
        perf.note_input_received(at + Duration::from_millis(1));
        perf.note_logic_wake(at + Duration::from_millis(5));
        perf.record_frame_with_rss(if index == 0 { 50_000 } else { 100 }, 200, 0, 0, Some(30));
    }
    let report = perf.finish_with_end_rss("menu", 0, 0, 0, 0, Some(20));
    assert_eq!(report.frames_run, 216_000);
    assert_eq!(report.timing_samples, INTERACTIVE_MAX_SAMPLES);
    assert_eq!(report.percentile_scope, "recent_window");
    assert_eq!(report.p95_frame_us, 100);
    assert_eq!(report.p99_frame_us, 100);
    assert_eq!(report.max_frame_us, 50_000);
    assert_eq!(report.peak_rss_bytes, Some(30));
    assert_eq!(report.input_wake.samples, 216_000);
    assert_eq!(report.input_wake.retained, INTERACTIVE_MAX_SAMPLES);
    assert_eq!(report.input_wake.p95_us, Some(5000));
    assert_eq!(report.input_wake.p99_us, Some(5000));
}

#[test]
fn missing_or_discarded_input_is_not_reported_as_zero_latency() {
    let mut perf = PerfCollector::with_initial_rss(0, None);
    let now = Instant::now();
    perf.note_logic_wake(now);
    perf.note_input_received(now + Duration::from_millis(10));
    perf.note_logic_wake(now);
    perf.discard_pending_input();
    perf.note_logic_wake(now + Duration::from_secs(2));
    let report = perf.finish_with_end_rss("menu", 0, 0, 0, 0, None);
    assert_eq!(report.input_wake.samples, 0);
    assert_eq!(report.input_wake.p99_us, None);
    assert!(report.to_json().contains("\"p99\": null"));
    assert!(report.to_json().contains("\"power_watts\": null"));
}

#[test]
fn diagnostic_context_only_accepts_known_identity_backend_and_exit_values() {
    let sha = "a".repeat(40);
    let build = format!("imouto/{sha}/0.2.0-rc2/");
    assert_eq!(
        diagnostic_build_identity(Some(&build)),
        Some((sha.as_str(), "0.2.0-rc2"))
    );
    for invalid in [
        "imouto/private/path/",
        "secret-value",
        "imouto/short/1.0.0/",
    ] {
        assert_eq!(diagnostic_build_identity(Some(invalid)), None);
    }
    let mut perf = PerfCollector::with_initial_rss(0, None);
    perf.note_render_backend("Metal");
    perf.note_exit_reason("clean_exit");
    let report = perf.finish_with_end_rss("menu", 0, 0, 0, 0, None);
    assert_eq!(report.render_backend, Some("metal"));
    assert_eq!(report.exit_reason, Some("clean_exit"));
    perf.note_render_backend("private-device-marker");
    perf.note_exit_reason("private-path-marker");
    let json = perf.finish_with_end_rss("menu", 0, 0, 0, 0, None).to_json();
    assert!(!json.contains("private-"));
    assert!(json.contains("\"render_backend\": null"));
    assert!(json.contains("\"exit_reason\": null"));
}

#[test]
fn diagnostic_versions_reject_identifiers_and_keep_release_candidates() {
    for valid in ["0.1.5", "0.2.0-rc2", "12.34.56-rc789"] {
        assert_eq!(diagnostic_version(valid), Some(valid));
    }
    let identifier = ["00000000", "0000", "0000", "0000", "000000000000"].join("-");
    let version = format!("1.2.3-{identifier}");
    for invalid in [
        version.as_str(),
        "1.2.3-device-label",
        "1.2",
        "1.2.3-rc0",
        "01.2.3",
    ] {
        assert_eq!(diagnostic_version(invalid), None);
        let identity = format!("imouto/{}/{invalid}/", "a".repeat(40));
        assert_eq!(diagnostic_build_identity(Some(&identity)), None);
    }
}

#[test]
fn render_only_spikes_are_independent_of_logic_steps_and_input_wakes() {
    let mut perf = PerfCollector::with_initial_rss_and_mode(0, None, false);
    for i in 0..50 {
        perf.record_frame_with_rss(100, 250, 1, 0, None);
        perf.record_presentation(Duration::from_micros(120));
        perf.record_presentation(Duration::from_micros(if i < 48 { 280 } else { 24_000 }));
    }
    let report = perf.finish_with_end_rss("menu", 0, 0, 0, 0, None);
    assert_eq!(report.frames_run, 50);
    assert_eq!(report.timing_samples, 50);
    assert_eq!(report.p99_frame_us, 100);
    assert_eq!(report.p99_step_us, 250);
    assert_eq!(report.avg_step_us, 250);
    assert_eq!(report.perf_spike_count, 0);
    assert_eq!(report.atlas_uploads, 50);
    assert_eq!(report.input_wake.samples, 0);
    let presentation = &report.presentation_step;
    assert_eq!(presentation.samples, 100);
    assert_eq!(presentation.retained, 100);
    assert_eq!(presentation.p95_us, Some(280));
    assert_eq!(presentation.p99_us, Some(24_000));
    assert_eq!(presentation.max_us, Some(24_000));
    assert_eq!(presentation.lifetime_max_us, Some(24_000));
    assert!(report.to_json().contains(
        r#""presentation_step_us": {"samples": 100, "retained": 100, "scope": "recent_window", "p95": 280, "p99": 24000, "max": 24000, "lifetime_max": 24000}"#
    ));
}

#[test]
fn presentation_window_is_bounded_even_for_exact_logic_benchmarks() {
    for bench_mode in [true, false] {
        let mut perf = PerfCollector::with_initial_rss_and_mode(0, None, bench_mode);
        perf.record_presentation(Duration::MAX);
        let limit = INTERACTIVE_MAX_SAMPLES as u64;
        for us in 1..=limit {
            perf.record_presentation(Duration::from_micros(us));
        }
        let report = perf.finish_with_end_rss("menu", 0, 0, 0, 0, None);
        assert_eq!(report.frames_run, 0);
        assert_eq!(report.timing_samples, 0);
        assert_eq!(report.presentation_step.samples, limit + 1);
        assert_eq!(report.presentation_step.retained, INTERACTIVE_MAX_SAMPLES);
        assert_eq!(
            report.presentation_step.p95_us,
            Some((95 * limit).div_ceil(100))
        );
        assert_eq!(
            report.presentation_step.p99_us,
            Some((99 * limit).div_ceil(100))
        );
        assert_eq!(report.presentation_step.max_us, Some(limit));
        assert_eq!(report.presentation_step.lifetime_max_us, Some(u64::MAX));
        let json = report.to_json();
        assert!(json.contains("\"p95_frame_us\": null"));
        assert!(json.contains("\"p99_frame_us\": null"));
        assert!(json.contains("\"p95_step_us\": null"));
        assert!(json.contains("\"p99_step_us\": null"));
        assert!(json.contains("\"lifetime_max\": 18446744073709551615"));
    }
}

#[test]
fn logic_only_ticks_do_not_invent_presentations_and_measured_zero_is_valid() {
    let mut perf = PerfCollector::with_initial_rss(0, None);
    perf.record_frame_with_rss(0, 0, 0, 0, None);
    let logic = perf.finish_with_end_rss("boot", 0, 0, 0, 0, None);
    assert_eq!(logic.presentation_step.samples, 0);
    assert_eq!(logic.presentation_step.retained, 0);
    assert_eq!(logic.presentation_step.p95_us, None);
    assert_eq!(logic.presentation_step.p99_us, None);
    assert_eq!(logic.presentation_step.max_us, None);
    assert_eq!(logic.presentation_step.lifetime_max_us, None);
    let json = logic.to_json();
    assert!(json.contains("\"p95_frame_us\": 0"));
    assert!(json.contains("\"p99_step_us\": 0"));
    assert!(json.contains(
        r#""presentation_step_us": {"samples": 0, "retained": 0, "scope": "recent_window", "p95": null, "p99": null, "max": null, "lifetime_max": null}"#
    ));
    perf.record_presentation(Duration::ZERO);
    let measured = perf.finish_with_end_rss("boot", 0, 0, 0, 0, None);
    assert_eq!(measured.presentation_step.samples, 1);
    assert_eq!(measured.presentation_step.p95_us, Some(0));
    assert_eq!(measured.presentation_step.p99_us, Some(0));
    assert_eq!(measured.presentation_step.lifetime_max_us, Some(0));
}

#[test]
fn diagnostic_exit_reasons_cover_app_shutdown_and_lifecycle_errors() {
    let mut perf = PerfCollector::with_initial_rss(0, None);
    for reason in [
        "frames_limit",
        "close_requested",
        "quit_requested",
        ExitReason::CleanExit.as_str(),
        ExitReason::DeviceLostExhausted.as_str(),
        ExitReason::CliError.as_str(),
        ExitReason::SessionOpenError.as_str(),
        ExitReason::WindowCreateError.as_str(),
        ExitReason::RendererInitError.as_str(),
        ExitReason::EventLoopError.as_str(),
        ExitReason::Panic.as_str(),
    ] {
        perf.note_exit_reason(reason);
        let report = perf.finish_with_end_rss("boot", 0, 0, 0, 0, None);
        assert_eq!(report.exit_reason, Some(reason));
        assert!(report
            .to_json()
            .contains(&format!("\"exit_reason\": \"{reason}\"")));
    }
}
