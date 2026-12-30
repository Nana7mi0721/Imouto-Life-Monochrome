#!/usr/bin/env python3
"""Offline unit and end-to-end tests for `tools/bench-shell.py`."""

from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock


TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parent
BENCH_SCRIPT = TOOLS_DIR / "bench-shell.py"


def load_bench_module():
    spec = importlib.util.spec_from_file_location("bench_shell", BENCH_SCRIPT)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


bench_shell = load_bench_module()


MOCK_SHELL_SCRIPT = """\
#!/usr/bin/env python3
import json
import os
import sys
from pathlib import Path


def parse_args(argv):
    opts = {}
    i = 0
    while i < len(argv):
        tok = argv[i]
        if tok in ("--auto-new-game", "--idle-throttle", "--touch-mode", "--no-audio"):
            opts[tok] = True
            i += 1
        elif tok.startswith("--") and i + 1 < len(argv):
            opts[tok] = argv[i + 1]
            i += 2
        else:
            i += 1
    return opts


def main():
    opts = parse_args(sys.argv[1:])
    save_dir = Path(opts["--save-dir"])
    config_dir = Path(opts["--config-dir"])
    capture_path = Path(opts["--capture"])
    bench_json_path = Path(opts["--bench-json"])
    frames = int(opts.get("--frames", "120"))
    entry = opts.get("--entry", "menu")

    # Mutate isolated save and config directories to verify source data is untouched.
    save_dir.mkdir(parents=True, exist_ok=True)
    config_dir.mkdir(parents=True, exist_ok=True)
    (save_dir / "SaveData01.sav").write_bytes(b"MUTATED_BY_MOCK")
    (save_dir / "System.sav").write_bytes(b"OVERWRITTEN_SYSTEM_SAV")
    (config_dir / "frontend.cfg").write_text("scale=integer\\n", encoding="utf-8")

    # Emit a minimal PNG header at --capture.
    capture_path.parent.mkdir(parents=True, exist_ok=True)
    capture_path.write_bytes(b"\\x89PNG\\r\\n\\x1a\\nMOCKPNG")

    mode = os.environ.get("MOCK_SHELL_MODE", "pass")
    print("[wolf-render] selected backend=Gl adapter=private-adapter device_type=IntegratedGpu")
    if mode == "child_error":
        sys.stderr.write("Bearer private-credential")
        return 3
    peak_rss_bytes = 64 * 1024 * 1024
    spikes = 0
    low_fps = 59.95
    if mode == "warn":
        peak_rss_bytes = 96 * 1024 * 1024
    elif mode == "fail_rss":
        peak_rss_bytes = 180 * 1024 * 1024
    elif mode == "fail_spike":
        spikes = 3
        low_fps = 41.25
    elif mode == "null_rss":
        peak_rss_bytes = None

    report = {
        "diagnostics": {
            "exit_reason": "frames_limit",
            "timing_samples": frames,
            "percentile_scope": "all_samples",
            "presentation_step_us": {
                "scope": "recent_window", "samples": frames * 2, "retained": min(frames * 2, 3600),
                "p95": 234, "p99": 567, "max": 910, "lifetime_max": 910,
                "adapter": "private-adapter", "path": str(save_dir), "token": "private-credential",
            },
        },
        "entry": entry,
        "frames_run": frames,
        "startup_ms": 18.425,
        "avg_frame_us": 52,
        "p50_frame_us": 48,
        "p95_frame_us": 95,
        "p99_frame_us": 140,
        "max_frame_us": 420,
        "avg_step_us": 190,
        "p95_step_us": 310,
        "p99_step_us": 480,
        "max_step_us": 920,
        "one_percent_low_fps": low_fps,
        "perf_spike_count": spikes,
        "atlas_pages": 4,
        "atlas_uploads": 12,
        "atlas_rebuilds": 1,
        "last_sprites": 7,
        "last_texts": 14,
        "asset_cache_bytes": 4194304,
        "start_rss_bytes": None if peak_rss_bytes is None else 48 * 1024 * 1024,
        "peak_rss_bytes": peak_rss_bytes,
        "end_rss_bytes": peak_rss_bytes,
    }
    bench_json_path.parent.mkdir(parents=True, exist_ok=True)
    bench_json_path.write_text(json.dumps(report, indent=2) + "\\n", encoding="utf-8")


if __name__ == "__main__":
    raise SystemExit(main())
"""


class BenchShellUnitTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch_root = REPO_ROOT / "work" / "out"
        scratch_root.mkdir(parents=True, exist_ok=True)
        self._temporary = tempfile.TemporaryDirectory(
            prefix="test-bench-shell-", dir=scratch_root
        )
        self.root = Path(self._temporary.name)
        # Subprocess defaults must resolve inside the fixture, including retail saves.
        self.bench_script = self.root / "tools" / BENCH_SCRIPT.name
        self.bench_script.parent.mkdir()
        self.bench_script.write_bytes(BENCH_SCRIPT.read_bytes())

    def tearDown(self) -> None:
        self._temporary.cleanup()

    def test_bench_metrics_reject_nonfinite_negative_and_boolean_counts(self) -> None:
        base = dict(frames_run=1, startup_ms=1.0, avg_frame_us=2, p99_frame_us=3,
                    one_percent_low_fps=60.0, perf_spike_count=0, atlas_pages=0, atlas_uploads=0)
        report = self.root / "private-report.json"
        for key, value in [("frames_run", True), ("atlas_pages", -1),
                           ("startup_ms", float("nan")), ("one_percent_low_fps", float("inf")),
                           ("perf_spike_count", "0")]:
            report.write_text(json.dumps({**base, key: value}), encoding="utf-8")
            with self.subTest(key=key), self.assertRaises(ValueError) as raised:
                bench_shell.parse_bench_json(report)
            self.assertNotIn(str(report), str(raised.exception))
        report.write_text(json.dumps({**base, "save_contents": "private marker"}), encoding="utf-8")
        self.assertNotIn("save_contents", bench_shell.parse_bench_json(report))

    def test_diagnostic_context_keeps_missing_measurements_and_rejects_identifiers(self) -> None:
        base = dict(frames_run=1, startup_ms=1.0, avg_frame_us=2, p99_frame_us=3,
                    one_percent_low_fps=60.0, perf_spike_count=0, atlas_pages=0, atlas_uploads=0)
        report = self.root / "report.json"
        context = dict(version="0.2.0-rc2", source_commit="a" * 40, platform="linux",
                       architecture="x86_64", render_backend=None, exit_reason=None,
                       timing_samples=1, percentile_scope="all_samples",
                       timing_metric="logic_and_step_elapsed_us", memory_metric="sampled_rss_bytes",
                       input_wake_latency_us=dict(samples=0, retained=0, scope="recent_window",
                                                  p95=None, p99=None, max=None))
        report.write_text(json.dumps({**base, "diagnostics": context}), encoding="utf-8")
        parsed = bench_shell.parse_bench_json(report)["diagnostics"]
        self.assertIsNone(parsed["render_backend"])
        self.assertIsNone(parsed["input_wake_latency_us"]["p99"])
        self.assertIsNone(parsed["power_watts"])
        for key, value in [("render_backend", "private-device-marker"), ("source_commit", "short"),
                           ("timing_samples", 2)]:
            report.write_text(json.dumps({**base, "diagnostics": {**context, key: value}}), encoding="utf-8")
            with self.subTest(key=key), self.assertRaises(ValueError):
                bench_shell.parse_bench_json(report)

    def _parse_report(self, **fields):
        metrics = dict(frames_run=1, startup_ms=1.0, avg_frame_us=2, p99_frame_us=3,
                       one_percent_low_fps=60.0, perf_spike_count=0, atlas_pages=0, atlas_uploads=0)
        report = self.root / "synthetic.json"
        report.write_text(json.dumps({**metrics, **fields}), encoding="utf-8")
        return bench_shell.parse_bench_json(report)

    def test_identifier_versions_are_rejected_before_scenario_reports_are_persisted(self) -> None:
        identifier = "-".join(("0" * 8, "0" * 4, "0" * 4, "0" * 4, "0" * 12))
        version = "1.2.3-" + identifier
        metrics = dict(frames_run=1, startup_ms=1.0, avg_frame_us=2, p99_frame_us=3,
                       one_percent_low_fps=60.0, perf_spike_count=0, atlas_pages=0, atlas_uploads=0,
                       diagnostics={"version": version, "exit_reason": "frames_limit"})

        def child(command, **_):
            path = Path(command[command.index("--bench-json") + 1])
            path.write_text(json.dumps(metrics), encoding="utf-8")
            return subprocess.CompletedProcess(command, 0, "", "")

        scenario = bench_shell.select_scenarios(quick=True)[0]
        out = self.root / "out"
        with mock.patch.object(bench_shell.subprocess, "run", side_effect=child):
            result = bench_shell.run_scenario(
                scenario, bin_path=self.root / "synthetic.exe", data_root=self.root / "Data",
                out_dir=out, scratch_base=self.root / "scratch", keep_capture=False,
                timeout_sec=1, retail_save=None,
            )
        self.assertEqual(result["status"], "FAIL")
        self.assertIsNone(result["metrics"])
        self.assertFalse((out / "scenarios" / (scenario.name + ".json")).exists())
        summary = {"scenarios": [result]}
        self.assertNotIn(identifier, json.dumps(bench_shell.shareable_summary(summary)))
        self.assertNotIn(identifier, bench_shell.format_markdown_report(summary))
        for valid in ("0.1.5", "0.2.0-rc2"):
            parsed = self._parse_report(diagnostics={"version": valid})
            self.assertEqual(parsed["diagnostics"]["version"], valid)

    def test_zero_frame_percentiles_are_missing_in_current_and_legacy_reports(self) -> None:
        keys = ("p50_frame_us", "p95_frame_us", "p99_frame_us", "p95_step_us", "p99_step_us")
        empty = dict(scope="recent_window", samples=0, retained=0, p95=None, p99=None,
                     max=None, lifetime_max=None)
        for sentinel in (None, 0):
            with self.subTest(sentinel=sentinel):
                metrics = self._parse_report(
                    frames_run=0, avg_frame_us=0, one_percent_low_fps=0,
                    diagnostics=dict(timing_samples=0, presentation_step_us=empty),
                    **dict.fromkeys(keys, sentinel),
                )
                for key in keys:
                    self.assertIsNone(metrics[key])
                self.assertEqual(metrics["diagnostics"]["presentation_step_us"], empty)
                md = bench_shell.format_markdown_report({"scenarios": [{"metrics": metrics}]})
                self.assertIn("logic P95/P99 `N/A / N/A`", md)
                self.assertIn("Presentation step P95/P99 `N/A / N/A`", md)
                self.assertIn("0 retained / 0 lifetime samples", md)
                self.assertNotIn("None", md)
        for key in keys:
            with self.subTest(key=key), self.assertRaises(ValueError):
                self._parse_report(**{key: None})
        for invalid in (False, 1, -1, 0.0):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                self._parse_report(frames_run=0, p99_frame_us=invalid)
        measured = self._parse_report(**dict.fromkeys(keys, 0))
        for key in keys:
            self.assertEqual(measured[key], 0)
        self.assertNotIn("diagnostics", measured)

    def test_presentations_may_outnumber_ticks_and_use_a_separate_window(self) -> None:
        window = dict(scope="recent_window", samples=7200, retained=3600, p95=312,
                      p99=916, max=1000, lifetime_max=23000)
        metrics = self._parse_report(
            frames_run=3600, p95_frame_us=2, p99_frame_us=3, p95_step_us=51, p99_step_us=60,
            diagnostics=dict(timing_samples=3600, percentile_scope="all_samples",
                             presentation_step_us={**window, "adapter": "private-adapter",
                                                   "path": str(self.root), "password": "private-key"}),
        )
        self.assertEqual(metrics["diagnostics"]["presentation_step_us"], window)
        md = bench_shell.format_markdown_report({"scenarios": [{"metrics": metrics}]})
        self.assertIn("logic P95/P99 `2 / 3`", md)
        self.assertIn("step P95/P99 `51 / 60`", md)
        self.assertIn("Presentation step P95/P99 `312 / 916`", md)
        self.assertIn("window max `1000`", md)
        self.assertIn("lifetime max `23000`", md)
        self.assertIn("3600 retained / 7200 lifetime samples", md)
        self.assertNotIn("private-", md)
        self.assertNotIn(str(self.root), md)

        zero = dict(scope="recent_window", samples=1, retained=1, p95=0, p99=0, max=0, lifetime_max=0)
        only = self._parse_report(frames_run=0, p99_frame_us=None,
                                  diagnostics=dict(timing_samples=0, presentation_step_us=zero))
        self.assertEqual(only["diagnostics"]["presentation_step_us"], zero)
        self.assertIsNone(only["p99_frame_us"])
        legacy = self._parse_report(diagnostics={"timing_samples": 1}, p99_step_us=999)
        self.assertIsNone(legacy["diagnostics"]["presentation_step_us"])

    def test_inconsistent_or_private_presentation_fields_are_rejected(self) -> None:
        window = dict(scope="recent_window", samples=2, retained=2, p95=12, p99=34,
                      max=56, lifetime_max=56)
        for invalid in (
            dict(samples=True), dict(samples=-1), dict(samples=2**64), dict(samples=0),
            dict(retained=1), dict(retained=3), dict(retained=3601, samples=5000),
            dict(retained=0, samples=0), dict(retained=False), dict(scope="all_samples"),
            dict(p95=None), dict(p95=12.0), dict(p95=35), dict(p99=57), dict(max=-1),
            dict(lifetime_max=55), dict(lifetime_max=57), dict(lifetime_max=2**64),
            dict(max=False), dict(p99="private-credential"), dict(scope=str(self.root)),
        ):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError) as error:
                self._parse_report(diagnostics={"presentation_step_us": {**window, **invalid}})
            self.assertNotIn("private-", str(error.exception))
            self.assertNotIn(str(self.root), str(error.exception))

    def test_app_exit_reasons_survive_public_json_and_markdown(self) -> None:
        for reason in (
            "frames_limit", "close_requested", "device_lost_exhausted", "quit_requested",
            "clean_exit", "renderer_init_error", "event_loop_error", "window_create_error",
            "session_open_error", "cli_error", "panic",
        ):
            with self.subTest(reason=reason):
                metrics = self._parse_report(diagnostics={"exit_reason": reason})
                self.assertEqual(metrics["diagnostics"]["exit_reason"], reason)
                md = bench_shell.format_markdown_report({"scenarios": [{"metrics": metrics}]})
                self.assertIn(f"Exit `{reason}`", md)
        with self.assertRaises(ValueError):
            self._parse_report(diagnostics={"exit_reason": "close_requested private-marker"})

    def test_shareable_reports_redact_paths_devices_and_sensitive_error_text(self) -> None:
        synthetic_home = "/".join(("", "home", "private"))
        summary = {"data_root": str(self.root), "binary": {"path": str(self.root / "shell")},
                   "scenarios": [{"metrics": {"render_adapter": "private-device-marker"},
                                  "reasons": [f"failed {synthetic_home}/account/file", "token=private-marker"]}]}
        text = json.dumps(bench_shell.shareable_summary(summary))
        for forbidden in (str(self.root), "private-device-marker", synthetic_home, "private-marker"):
            self.assertNotIn(forbidden, text)
        self.assertEqual(bench_shell.sanitize_diagnostic_text("p99 140 us"), "p99 140 us")

    def test_persisted_synthetic_benchmark_summaries_do_not_include_local_paths(self) -> None:
        mock_bin, data_root, _, out_dir = self._make_mock_fixture()
        result = bench_shell.main(["--bin", str(mock_bin), "--data-root", str(data_root),
                                   "--out-dir", str(out_dir), "--quick"],
                                  scratch_root=self.root / "scratch", retail_save=None)
        self.assertEqual(result, 0)
        for name in ("bench_summary.json", "bench_summary.md", "scenarios/title_120f.json"):
            text = (out_dir / name).read_text(encoding="utf-8")
            self.assertNotIn(str(self.root), text)
            self.assertNotIn(self.root.as_posix(), text)
            self.assertNotIn("private-adapter", text)
            self.assertNotIn("private-credential", text)
        summary = json.loads((out_dir / "bench_summary.json").read_text(encoding="utf-8"))
        diagnostics = summary["scenarios"][0]["metrics"]["diagnostics"]
        self.assertEqual(diagnostics["exit_reason"], "frames_limit")
        self.assertEqual(diagnostics["presentation_step_us"]["samples"], 120)
        self.assertEqual(diagnostics["presentation_step_us"]["p99"], 567)
        self.assertNotIn("path", diagnostics["presentation_step_us"])
        md = (out_dir / "bench_summary.md").read_text(encoding="utf-8")
        self.assertIn("Presentation step P95/P99 `234 / 567`", md)

    def test_child_error_text_and_unrecognized_gpu_labels_are_private(self) -> None:
        mock_bin, data_root, _, out_dir = self._make_mock_fixture()
        cmd = [sys.executable, str(self.bench_script), "--bin", str(mock_bin),
               "--data-root", str(data_root), "--out-dir", str(out_dir),
               "--scenarios", "title_120f", "--strict"]
        proc = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8",
                              env={**subprocess.os.environ, "MOCK_SHELL_MODE": "child_error"},
                              check=False)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("process exited with code 3", proc.stdout)
        for text in (proc.stdout, (out_dir / "bench_summary.json").read_text(encoding="utf-8"),
                     (out_dir / "bench_summary.md").read_text(encoding="utf-8")):
            self.assertNotIn("private-", text)
        labels = bench_shell.shareable_summary({
            "render_device_type": "private-device", "render_adapter": "private-adapter",
            "render_backend": "private-backend",
        })
        self.assertNotIn("private-", json.dumps(labels))

    def test_scenario_selection_defaults_quick_and_custom_list(self) -> None:
        all_specs = bench_shell.select_scenarios()
        self.assertEqual(
            [spec.name for spec in all_specs],
            [
                "title_120f",
                "day1_900f",
                "idle_throttle_240f",
                "eyecare_night_120f",
                "touch_dock_120f",
            ],
        )

        quick_specs = bench_shell.select_scenarios(quick=True)
        self.assertEqual(
            [spec.name for spec in quick_specs],
            ["title_120f", "eyecare_night_120f"],
        )
        for spec in quick_specs:
            frames_idx = spec.args.index("--frames")
            self.assertEqual(spec.args[frames_idx + 1], "60")

        subset = bench_shell.select_scenarios(
            scenarios_csv="touch_dock_120f, title_120f, touch_dock_120f"
        )
        self.assertEqual(
            [spec.name for spec in subset],
            ["touch_dock_120f", "title_120f"],
        )

        with self.assertRaises(ValueError):
            bench_shell.select_scenarios(scenarios_csv="does_not_exist")

        with self.assertRaises(ValueError):
            bench_shell.select_scenarios(scenarios_csv=" , ")

    def test_budget_evaluation_boundaries_for_title_and_day1(self) -> None:
        title_budget = bench_shell.SCENARIOS_BY_NAME["title_120f"].budget
        mib = bench_shell.BYTES_PER_MIB

        # Exact ideal boundary -> PASS.
        status, reasons = bench_shell.evaluate_budget(
            {
                "peak_rss_bytes": 80 * mib,
                "perf_spike_count": 0,
                "one_percent_low_fps": 58.0,
            },
            title_budget,
        )
        self.assertEqual(status, "PASS")
        self.assertEqual(reasons, [])

        # Between ideal (80 MiB) and hard cap (120 MiB) -> WARN.
        status, reasons = bench_shell.evaluate_budget(
            {
                "peak_rss_bytes": 120 * mib,
                "perf_spike_count": 0,
                "one_percent_low_fps": 59.5,
            },
            title_budget,
        )
        self.assertEqual(status, "WARN")
        self.assertTrue(any("ideal 80.0" in item for item in reasons))

        # Above hard cap (120 MiB) -> FAIL.
        status, reasons = bench_shell.evaluate_budget(
            {
                "peak_rss_bytes": int(120.5 * mib),
                "perf_spike_count": 0,
                "one_percent_low_fps": 60.0,
            },
            title_budget,
        )
        self.assertEqual(status, "FAIL")
        self.assertTrue(any("> 120.0" in item for item in reasons))

        # Any spike or low 1% FPS below 58.0 -> FAIL.
        status, reasons = bench_shell.evaluate_budget(
            {
                "peak_rss_bytes": 60 * mib,
                "perf_spike_count": 1,
                "one_percent_low_fps": 57.99,
            },
            title_budget,
        )
        self.assertEqual(status, "FAIL")
        self.assertEqual(len(reasons), 2)

        # Day 1 allows <= 160 MiB, <= 1 spike, >= 55.0 FPS.
        day1_budget = bench_shell.SCENARIOS_BY_NAME["day1_900f"].budget
        status, reasons = bench_shell.evaluate_budget(
            {
                "peak_rss_bytes": 160 * mib,
                "perf_spike_count": 1,
                "one_percent_low_fps": 55.0,
            },
            day1_budget,
        )
        self.assertEqual(status, "PASS")
        self.assertEqual(reasons, [])

        status, reasons = bench_shell.evaluate_budget(
            {
                "peak_rss_bytes": 161 * mib,
                "perf_spike_count": 2,
                "one_percent_low_fps": 54.9,
            },
            day1_budget,
        )
        self.assertEqual(status, "FAIL")
        self.assertEqual(len(reasons), 3)

        # Missing RSS fails explicitly when max_rss_mib is budgeted.
        status, reasons = bench_shell.evaluate_budget(
            {
                "peak_rss_bytes": None,
                "perf_spike_count": 0,
                "one_percent_low_fps": 60.0,
            },
            title_budget,
        )
        self.assertEqual(status, "FAIL")
        self.assertTrue(any("peak_rss_mib" in item for item in reasons))

    def test_budget_evaluation_missing_and_non_finite_peak_rss(self) -> None:
        title_budget = bench_shell.SCENARIOS_BY_NAME["title_120f"].budget
        no_rss_budget = bench_shell.SCENARIOS_BY_NAME["eyecare_night_120f"].budget

        bad_rss_cases = (
            ("peak_rss_bytes=None", {"peak_rss_bytes": None}),
            ("missing_rss_key", {}),
            ("peak_rss_bytes=nan", {"peak_rss_bytes": float("nan")}),
            ("peak_rss_bytes=inf", {"peak_rss_bytes": float("inf")}),
            ("peak_rss_mib=None", {"peak_rss_mib": None}),
            ("peak_rss_mib=nan", {"peak_rss_mib": float("nan")}),
            ("peak_rss_mib=-inf", {"peak_rss_mib": float("-inf")}),
        )

        for label, rss_fields in bad_rss_cases:
            metrics = {
                **rss_fields,
                "perf_spike_count": 0,
                "one_percent_low_fps": 60.0,
            }
            with self.subTest(budget="max_rss_mib", case=label):
                status, reasons = bench_shell.evaluate_budget(metrics, title_budget)
                self.assertEqual(status, "FAIL")
                self.assertTrue(
                    any("missing/invalid peak_rss_mib" in item for item in reasons),
                    msg=reasons,
                )

            with self.subTest(budget="no_max_rss_mib", case=label):
                status, reasons = bench_shell.evaluate_budget(metrics, no_rss_budget)
                self.assertEqual(status, "PASS")
                self.assertEqual(reasons, [])

    def test_end_to_end_null_rss_fails_rss_budget_but_passes_unbudgeted_scenario(
        self,
    ) -> None:
        mock_bin, data_root, _source_sav, _out_dir = self._make_mock_fixture()
        env = {
            **{
                k: v
                for k, v in subprocess.os.environ.items()
                if k != "MOCK_SHELL_MODE"
            },
            "MOCK_SHELL_MODE": "null_rss",
        }

        title_out = self.root / "bench_out_null_rss_title"
        proc_title = subprocess.run(
            [
                sys.executable,
                str(self.bench_script),
                "--bin",
                str(mock_bin),
                "--data-root",
                str(data_root),
                "--out-dir",
                str(title_out),
                "--scenarios",
                "title_120f",
                "--strict",
            ],
            capture_output=True,
            text=True,
            encoding="utf-8",
            env=env,
            check=False,
        )
        self.assertEqual(proc_title.returncode, 1)
        title_payload = json.loads(
            (title_out / "bench_summary.json").read_text(encoding="utf-8")
        )
        self.assertEqual(title_payload["overall_status"], "FAIL")
        self.assertTrue(
            any(
                "missing/invalid peak_rss_mib" in reason
                for reason in title_payload["scenarios"][0]["reasons"]
            )
        )

        eyecare_out = self.root / "bench_out_null_rss_eyecare"
        proc_eyecare = subprocess.run(
            [
                sys.executable,
                str(self.bench_script),
                "--bin",
                str(mock_bin),
                "--data-root",
                str(data_root),
                "--out-dir",
                str(eyecare_out),
                "--scenarios",
                "eyecare_night_120f",
                "--strict",
            ],
            capture_output=True,
            text=True,
            encoding="utf-8",
            env=env,
            check=False,
        )
        self.assertEqual(proc_eyecare.returncode, 0, msg=proc_eyecare.stderr)
        eyecare_payload = json.loads(
            (eyecare_out / "bench_summary.json").read_text(encoding="utf-8")
        )
        self.assertEqual(eyecare_payload["overall_status"], "PASS")

    def test_binary_size_delta_and_markdown_table_formatting(self) -> None:
        delta_line = bench_shell.format_binary_size_delta(10_007_040)
        self.assertIn("43.8 MB", delta_line)
        self.assertIn("10.01 MB", delta_line)
        self.assertIn("9.54 MiB", delta_line)
        self.assertIn("-33.79 MB", delta_line)
        self.assertIn("-77.2%", delta_line)

        missing_line = bench_shell.format_binary_size_delta(None)
        self.assertIn("43.8 MB", missing_line)
        self.assertIn("unavailable", missing_line)

        summary = {
            "overall_status": "WARN",
            "binary": bench_shell.binary_size_info(None),
            "scenarios": [
                {
                    "name": "title_120f",
                    "status": "WARN",
                    "reasons": ["peak_rss_mib 92.0 > ideal 80.0"],
                    "metrics": {
                        "frames_run": 120,
                        "startup_ms": 24.5,
                        "avg_frame_us": 42,
                        "p99_frame_us": 128,
                        "one_percent_low_fps": 59.99,
                        "perf_spike_count": 0,
                        "atlas_pages": 4,
                        "atlas_uploads": 8,
                        "peak_rss_bytes": 92 * bench_shell.BYTES_PER_MIB,
                    },
                },
                {
                    "name": "eyecare_night_120f",
                    "status": "PASS",
                    "reasons": [],
                    "metrics": {
                        "frames_run": 120,
                        "startup_ms": 19.2,
                        "avg_frame_us": 45,
                        "p99_frame_us": 135,
                        "one_percent_low_fps": 60.0,
                        "perf_spike_count": 0,
                        "atlas_pages": 4,
                        "atlas_uploads": 8,
                        "peak_rss_bytes": None,
                    },
                },
            ],
        }

        md = bench_shell.format_markdown_report(summary)
        self.assertIn(
            "| Scenario | Frames | Startup (ms) | Avg / P99 (µs) | 1% Low FPS | "
            "Spikes | Atlas Pages/Uploads | Peak RSS (MiB) | Status |",
            md,
        )
        self.assertIn("| title_120f | 120 | 24.5 | 42 / 128 | 59.99 | 0 | 4 / 8 | 92.0 | WARN |", md)
        self.assertIn("| eyecare_night_120f | 120 | 19.2 | 45 / 135 | 60.00 | 0 | 4 / 8 | N/A | PASS |", md)
        self.assertIn("peak_rss_mib 92.0 > ideal 80.0", md)
        self.assertIn("43.8 MB", md)

    def test_render_selection_parse_and_markdown_block(self) -> None:
        stdout = (
            "headless: starting\n"
            "[wolf-render] selected backend=Gl adapter=AMD Radeon Graphics "
            "device_type=IntegratedGpu\n"
            "capture: saved\n"
        )
        selection = bench_shell.parse_render_selection(stdout)
        self.assertEqual(
            selection,
            {
                "render_backend": "Gl",
                "render_adapter": "AMD Radeon Graphics",
                "render_device_type": "IntegratedGpu",
            },
        )
        self.assertEqual(bench_shell.parse_render_selection(None), {})
        self.assertEqual(bench_shell.parse_render_selection("no selection"), {})

        mib = bench_shell.BYTES_PER_MIB
        summary = {
            "overall_status": "PASS",
            "binary": bench_shell.binary_size_info(None),
            "scenarios": [
                {
                    "name": "title_120f",
                    "status": "PASS",
                    "reasons": [],
                    "metrics": {
                        "frames_run": 120,
                        "startup_ms": 40.0,
                        "avg_frame_us": 35,
                        "p99_frame_us": 300,
                        "one_percent_low_fps": 60.0,
                        "perf_spike_count": 0,
                        "atlas_pages": 2,
                        "atlas_uploads": 2,
                        "peak_rss_bytes": 94 * mib,
                        **selection,
                    },
                }
            ],
        }
        md = bench_shell.format_markdown_report(summary)
        self.assertIn("### Render Backend & Adapter", md)
        self.assertIn("`title_120f`: `Gl` / `AMD Radeon Graphics` (IntegratedGpu)", md)

    def test_resolve_seed_system_sav_prefers_retail_over_data_root(self) -> None:
        data_root = self.root / "Data"
        (data_root / "Save").mkdir(parents=True)
        data_sav = data_root / "Save" / "System.sav"
        data_sav.write_bytes(b"DATA_SAV")

        retail_sav = self.root / "retail_System.sav"
        retail_sav.write_bytes(b"RETAIL_SAV")

        self.assertEqual(
            bench_shell.resolve_seed_system_sav(data_root, retail_save=retail_sav),
            retail_sav,
        )
        self.assertEqual(
            bench_shell.resolve_seed_system_sav(
                data_root, retail_save=self.root / "missing.sav"
            ),
            data_sav,
        )

    def test_detect_binary_prefers_release_dist_over_debug(self) -> None:
        fake_repo = self.root / "repo"
        debug_bin = fake_repo / "target" / "debug" / "wolf-shell.exe"
        debug_bin.parent.mkdir(parents=True)
        debug_bin.write_bytes(b"DEBUG")

        self.assertEqual(bench_shell.detect_binary(repo_root=fake_repo), debug_bin)

        release_bin = fake_repo / "target" / "release-dist" / "wolf-shell.exe"
        release_bin.parent.mkdir(parents=True)
        release_bin.write_bytes(b"RELEASE")

        self.assertEqual(bench_shell.detect_binary(repo_root=fake_repo), release_bin)

    def _make_mock_fixture(self) -> tuple[Path, Path, Path, Path]:
        mock_bin = self.root / "mock_wolf_shell.py"
        mock_bin.write_text(MOCK_SHELL_SCRIPT, encoding="utf-8", newline="\n")

        data_root = self.root / "fake_data"
        save_dir = data_root / "Save"
        save_dir.mkdir(parents=True)
        source_sav = save_dir / "System.sav"
        source_sav.write_bytes(b"CLEAN_RETAIL_SOURCE_BYTES")

        out_dir = self.root / "bench_out"
        return mock_bin, data_root, source_sav, out_dir

    def test_end_to_end_isolated_save_dir_outputs_and_strict_exit_codes(self) -> None:
        mock_bin, data_root, source_sav, out_dir = self._make_mock_fixture()
        env = dict(
            **{
                k: v
                for k, v in subprocess.os.environ.items()
                if k != "MOCK_SHELL_MODE"
            }
        )

        # 1. Quick PASS run without --capture (temp PNG deleted, summary files created).
        proc = subprocess.run(
            [
                sys.executable,
                str(self.bench_script),
                "--bin",
                str(mock_bin),
                "--data-root",
                str(data_root),
                "--out-dir",
                str(out_dir),
                "--quick",
                "--strict",
            ],
            capture_output=True,
            text=True,
            encoding="utf-8",
            env={**env, "MOCK_SHELL_MODE": "pass"},
            check=False,
        )
        self.assertEqual(proc.returncode, 0, msg=proc.stderr)
        self.assertIn("| title_120f | 60 |", proc.stdout)
        self.assertIn("| eyecare_night_120f | 60 |", proc.stdout)
        self.assertIn("43.8 MB", proc.stdout)

        # Source data_root/Save must remain completely untouched.
        self.assertEqual(source_sav.read_bytes(), b"CLEAN_RETAIL_SOURCE_BYTES")
        self.assertEqual(
            [p.name for p in (data_root / "Save").iterdir()],
            ["System.sav"],
        )

        # Atomic summary files exist and leave no .tmp files behind.
        summary_json = out_dir / "bench_summary.json"
        summary_md = out_dir / "bench_summary.md"
        self.assertTrue(summary_json.is_file())
        self.assertTrue(summary_md.is_file())
        self.assertFalse((out_dir / "bench_summary.json.tmp").exists())
        self.assertFalse((out_dir / "bench_summary.md.tmp").exists())
        self.assertFalse((out_dir / "captures").exists())

        payload = json.loads(summary_json.read_text(encoding="utf-8"))
        self.assertEqual(payload["overall_status"], "PASS")
        self.assertEqual(len(payload["scenarios"]), 2)
        self.assertEqual(payload["scenarios"][0]["metrics"]["frames_run"], 60)
        self.assertGreater(payload["binary"]["size_bytes"], 0)

        # 2. WARN run under --strict must still exit 0 (soft warning, not hard fail).
        warn_out = self.root / "bench_out_warn"
        proc_warn = subprocess.run(
            [
                sys.executable,
                str(self.bench_script),
                "--bin",
                str(mock_bin),
                "--data-root",
                str(data_root),
                "--out-dir",
                str(warn_out),
                "--scenarios",
                "title_120f",
                "--capture",
                "--strict",
            ],
            capture_output=True,
            text=True,
            encoding="utf-8",
            env={**env, "MOCK_SHELL_MODE": "warn"},
            check=False,
        )
        self.assertEqual(proc_warn.returncode, 0, msg=proc_warn.stderr)
        warn_payload = json.loads(
            (warn_out / "bench_summary.json").read_text(encoding="utf-8")
        )
        self.assertEqual(warn_payload["overall_status"], "WARN")
        self.assertTrue((warn_out / "captures" / "title_120f.png").is_file())

        # 3. Hard FAIL exits 0 without --strict, and exits 1 with --strict.
        fail_out = self.root / "bench_out_fail"
        base_fail_cmd = [
            sys.executable,
            str(self.bench_script),
            "--bin",
            str(mock_bin),
            "--data-root",
            str(data_root),
            "--out-dir",
            str(fail_out),
            "--scenarios",
            "title_120f",
        ]
        proc_non_strict = subprocess.run(
            base_fail_cmd,
            capture_output=True,
            text=True,
            encoding="utf-8",
            env={**env, "MOCK_SHELL_MODE": "fail_spike"},
            check=False,
        )
        self.assertEqual(proc_non_strict.returncode, 0, msg=proc_non_strict.stderr)
        fail_payload = json.loads(
            (fail_out / "bench_summary.json").read_text(encoding="utf-8")
        )
        self.assertEqual(fail_payload["overall_status"], "FAIL")

        proc_strict = subprocess.run(
            [*base_fail_cmd, "--strict"],
            capture_output=True,
            text=True,
            encoding="utf-8",
            env={**env, "MOCK_SHELL_MODE": "fail_spike"},
            check=False,
        )
        self.assertEqual(proc_strict.returncode, 1)

        # Source save directory still untouched after all runs.
        self.assertEqual(source_sav.read_bytes(), b"CLEAN_RETAIL_SOURCE_BYTES")
        self.assertEqual(
            [p.name for p in (data_root / "Save").iterdir()],
            ["System.sav"],
        )

    def test_dry_run_prints_commands_without_running_binary(self) -> None:
        out_dir = self.root / "dry_out"
        proc = subprocess.run(
            [
                sys.executable,
                str(self.bench_script),
                "--quick",
                "--dry-run",
                "--out-dir",
                str(out_dir),
            ],
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=False,
        )
        self.assertEqual(proc.returncode, 0, msg=proc.stderr)
        self.assertIn("[dry-run] scenarios (2):", proc.stdout)
        self.assertIn("title_120f", proc.stdout)
        self.assertIn("eyecare_night_120f", proc.stdout)
        self.assertIn("--bench-json", proc.stdout)
        self.assertIn("--capture", proc.stdout)
        self.assertFalse(out_dir.exists())


if __name__ == "__main__":
    unittest.main()
