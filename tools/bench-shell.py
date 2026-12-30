#!/usr/bin/env python3
"""Headless benchmark runner for `wolf-shell`.

Drives `wolf-shell` across standardized offscreen scenarios using an isolated
temporary `--save-dir` and `--config-dir` under `work/out/` so `work/Data/Save/`
is never modified. Parses each scenario's `--bench-json` output, evaluates RFC
memory and frame-stability budgets, and writes atomic JSON + Markdown summaries.
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime
import json
import math
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any, Mapping, Optional, Sequence


REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_DATA_ROOT = REPO_ROOT / "work" / "Data"
DEFAULT_OUT_DIR = REPO_ROOT / "work" / "out" / "bench-shell"
SCRATCH_ROOT = REPO_ROOT / "work" / "out"
RETAIL_SYSTEM_SAV = REPO_ROOT / "work" / "out" / "retail_saves" / "System.sav"

BYTES_PER_MIB = 1024 * 1024
BYTES_PER_MB = 1_000_000
GODOT_BASELINE_WIN_MB = 43.8

QUICK_SCENARIO_NAMES = ("title_120f", "eyecare_night_120f")
QUICK_FRAMES = 60
DEFAULT_TIMEOUT_SEC = 300.0
TIMING_WINDOW_LIMIT = 3_600


@dataclasses.dataclass(frozen=True)
class ScenarioBudget:
    """RFC §2.1 budget thresholds for a single benchmark scenario."""

    max_rss_mib: Optional[float] = None
    ideal_rss_mib: Optional[float] = None
    max_spikes: Optional[int] = None
    min_one_percent_low_fps: Optional[float] = None

    def to_dict(self) -> dict[str, Any]:
        return {
            "ideal_rss_mib": self.ideal_rss_mib,
            "max_rss_mib": self.max_rss_mib,
            "max_spikes": self.max_spikes,
            "min_one_percent_low_fps": self.min_one_percent_low_fps,
        }


@dataclasses.dataclass(frozen=True)
class ScenarioSpec:
    """Standardized headless benchmark scenario definition."""

    name: str
    args: tuple[str, ...]
    budget: ScenarioBudget
    description: str


STANDARD_SCENARIOS: tuple[ScenarioSpec, ...] = (
    ScenarioSpec(
        name="title_120f",
        args=("--entry", "menu", "--frames", "120"),
        budget=ScenarioBudget(
            ideal_rss_mib=80.0,
            max_rss_mib=120.0,
            max_spikes=0,
            min_one_percent_low_fps=58.0,
        ),
        description="Cold title menu steady-state (120 frames)",
    ),
    ScenarioSpec(
        name="day1_900f",
        args=("--entry", "menu", "--auto-new-game", "--frames", "900"),
        budget=ScenarioBudget(
            max_rss_mib=160.0,
            max_spikes=1,
            min_one_percent_low_fps=55.0,
        ),
        description="Auto new game into Day 1 gameplay room (900 frames)",
    ),
    ScenarioSpec(
        name="idle_throttle_240f",
        args=("--entry", "menu", "--idle-throttle", "--frames", "240"),
        budget=ScenarioBudget(max_spikes=0),
        description="Title menu with idle-throttle enabled (240 frames)",
    ),
    ScenarioSpec(
        name="eyecare_night_120f",
        args=("--entry", "menu", "--eye-care", "night", "--frames", "120"),
        budget=ScenarioBudget(max_spikes=0),
        description="Title menu with night eye-care filter pass (120 frames)",
    ),
    ScenarioSpec(
        name="touch_dock_120f",
        args=("--entry", "menu", "--touch-mode", "--frames", "120"),
        budget=ScenarioBudget(max_spikes=0),
        description="Title menu with touch-mode dock overlay (120 frames)",
    ),
)

SCENARIOS_BY_NAME: dict[str, ScenarioSpec] = {
    spec.name: spec for spec in STANDARD_SCENARIOS
}


def override_frames_arg(args: Sequence[str], frames: int) -> tuple[str, ...]:
    """Return scenario CLI args with `--frames` replaced by `frames`."""
    result: list[str] = []
    replaced = False
    index = 0
    items = list(args)
    while index < len(items):
        token = items[index]
        if token == "--frames":
            result.extend(["--frames", str(frames)])
            replaced = True
            index += 2
            continue
        if token.startswith("--frames="):
            result.append(f"--frames={frames}")
            replaced = True
            index += 1
            continue
        result.append(token)
        index += 1
    if not replaced:
        result.extend(["--frames", str(frames)])
    return tuple(result)


def select_scenarios(
    *,
    quick: bool = False,
    scenarios_csv: Optional[str] = None,
) -> list[ScenarioSpec]:
    """Resolve the ordered list of scenarios to run from CLI flags."""
    selected: list[ScenarioSpec] = []
    if scenarios_csv is not None:
        raw_names = [part.strip() for part in scenarios_csv.split(",") if part.strip()]
        if not raw_names:
            raise ValueError("--scenarios must name at least one scenario")
        seen: set[str] = set()
        unknown: list[str] = []
        for name in raw_names:
            if name not in SCENARIOS_BY_NAME:
                unknown.append(name)
            elif name not in seen:
                seen.add(name)
                selected.append(SCENARIOS_BY_NAME[name])
        if unknown:
            valid = ", ".join(spec.name for spec in STANDARD_SCENARIOS)
            raise ValueError(
                f"unknown scenario(s): {', '.join(unknown)} (valid: {valid})"
            )
    elif quick:
        selected = [SCENARIOS_BY_NAME[name] for name in QUICK_SCENARIO_NAMES]
    else:
        selected = list(STANDARD_SCENARIOS)

    if quick:
        return [
            dataclasses.replace(
                spec,
                args=override_frames_arg(spec.args, QUICK_FRAMES),
                description=f"{spec.description} [quick {QUICK_FRAMES}f]",
            )
            for spec in selected
        ]
    return selected


def detect_binary(
    explicit_bin: Optional[str | Path] = None,
    *,
    repo_root: Path = REPO_ROOT,
) -> Optional[Path]:
    """Locate the `wolf-shell` executable via explicit path or standard target paths."""
    if explicit_bin is not None:
        return Path(explicit_bin)

    candidates = (
        repo_root / "target" / "release-dist" / "wolf-shell.exe",
        repo_root / "target" / "release-dist" / "wolf-shell",
        repo_root / "target" / "debug" / "wolf-shell.exe",
        repo_root / "target" / "debug" / "wolf-shell",
    )
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    return None


def resolve_seed_system_sav(
    data_root: Path,
    *,
    retail_save: Optional[Path] = RETAIL_SYSTEM_SAV,
) -> Optional[Path]:
    """Return clean retail `System.sav` if available, falling back to `<data-root>/Save/System.sav`."""
    if retail_save is not None and retail_save.is_file():
        return retail_save
    data_save = data_root / "Save" / "System.sav"
    if data_save.is_file():
        return data_save
    return None


def prepare_isolated_dirs(
    base_tmp: Path,
    scenario_name: str,
    data_root: Path,
    *,
    retail_save: Optional[Path] = RETAIL_SYSTEM_SAV,
) -> tuple[Path, Path, Path]:
    """Create isolated temp save/config dirs and copy clean `System.sav` if present."""
    scenario_tmp = base_tmp / scenario_name
    save_dir = scenario_tmp / "Save"
    config_dir = scenario_tmp / "Config"
    save_dir.mkdir(parents=True, exist_ok=True)
    config_dir.mkdir(parents=True, exist_ok=True)

    seed_sav = resolve_seed_system_sav(data_root, retail_save=retail_save)
    if seed_sav is not None:
        shutil.copy2(seed_sav, save_dir / "System.sav")

    return scenario_tmp, save_dir, config_dir


def build_command(
    bin_path: Path,
    *,
    data_root: Path,
    save_dir: Path,
    config_dir: Path,
    capture_path: Path,
    bench_json_path: Path,
    scenario_args: Sequence[str],
) -> list[str]:
    """Construct the headless `wolf-shell` command line for one scenario."""
    if bin_path.suffix.lower() == ".py":
        prefix = [sys.executable, str(bin_path)]
    else:
        prefix = [str(bin_path)]

    return [
        *prefix,
        "--data-root",
        str(data_root.resolve()),
        "--save-dir",
        str(save_dir.resolve()),
        "--config-dir",
        str(config_dir.resolve()),
        "--no-audio",
        "--capture",
        str(capture_path.resolve()),
        "--bench-json",
        str(bench_json_path.resolve()),
        *scenario_args,
    ]


RENDER_SELECTION_RE = re.compile(
    r"\[wolf-render\] selected backend=(\S+)\s+adapter=(.*?)\s+device_type=(\S+)"
)


def parse_render_selection(stdout: Optional[str]) -> dict[str, str]:
    """Extract the selected backend/adapter/device_type line printed by wolf-render."""
    matches = RENDER_SELECTION_RE.findall(stdout or "")
    if not matches:
        return {}
    backend, adapter, device_type = matches[-1]
    return {
        "render_backend": backend,
        "render_adapter": adapter.strip(),
        "render_device_type": device_type,
    }


def bytes_to_mib(value: Optional[int | float]) -> Optional[float]:
    if value is None or isinstance(value, bool):
        return None
    try:
        numeric = float(value)
    except (TypeError, ValueError):
        return None
    if not math.isfinite(numeric) or numeric < 0:
        return None
    return numeric / float(BYTES_PER_MIB)


def _resolve_peak_rss_mib(metrics: Mapping[str, Any]) -> Optional[float]:
    if "peak_rss_bytes" in metrics and metrics["peak_rss_bytes"] is not None:
        return bytes_to_mib(metrics["peak_rss_bytes"])
    if "peak_rss_mib" in metrics:
        raw_mib = metrics["peak_rss_mib"]
        if raw_mib is None or isinstance(raw_mib, bool):
            return None
        try:
            numeric = float(raw_mib)
        except (TypeError, ValueError):
            return None
        return numeric if math.isfinite(numeric) else None
    return None


def evaluate_budget(
    metrics: Mapping[str, Any],
    budget: ScenarioBudget,
) -> tuple[str, list[str]]:
    """Evaluate a parsed `BenchReport` dict against its `ScenarioBudget`.

    Returns `(status, reasons)` where `status` is `"PASS"`, `"WARN"`, or `"FAIL"`.
    """
    failures: list[str] = []
    warnings: list[str] = []

    peak_rss_mib = _resolve_peak_rss_mib(metrics)
    if peak_rss_mib is None or not math.isfinite(peak_rss_mib):
        if budget.max_rss_mib is not None:
            failures.append("missing/invalid peak_rss_mib")
    else:
        if budget.max_rss_mib is not None and peak_rss_mib > budget.max_rss_mib:
            failures.append(
                f"peak_rss_mib {peak_rss_mib:.1f} > {budget.max_rss_mib:.1f}"
            )
        elif budget.ideal_rss_mib is not None and peak_rss_mib > budget.ideal_rss_mib:
            warnings.append(
                f"peak_rss_mib {peak_rss_mib:.1f} > ideal {budget.ideal_rss_mib:.1f}"
            )

    if budget.max_spikes is not None:
        spikes_raw = metrics.get("perf_spike_count")
        if (not isinstance(spikes_raw, int) or isinstance(spikes_raw, bool) or spikes_raw < 0):
            failures.append("missing/invalid perf_spike_count")
        elif int(spikes_raw) > budget.max_spikes:
            failures.append(
                f"perf_spike_count {int(spikes_raw)} > {budget.max_spikes}"
            )

    if budget.min_one_percent_low_fps is not None:
        low_fps_raw = metrics.get("one_percent_low_fps")
        if low_fps_raw is None or isinstance(low_fps_raw, bool):
            failures.append("missing one_percent_low_fps")
        else:
            try:
                low_fps = float(low_fps_raw)
            except (TypeError, ValueError):
                low_fps = float("nan")
            if not math.isfinite(low_fps):
                failures.append("invalid one_percent_low_fps")
            elif low_fps < budget.min_one_percent_low_fps:
                failures.append(
                    f"one_percent_low_fps {low_fps:.2f} < "
                    f"{budget.min_one_percent_low_fps:.2f}"
                )

    if failures:
        return "FAIL", failures + warnings
    if warnings:
        return "WARN", warnings
    return "PASS", []


def _unique_json_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate bench JSON key")
        result[key] = value
    return result


def _reject_json_constant(value):
    raise ValueError("non-finite bench JSON constant")


def _is_u64(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and 0 <= value < 2**64


def _parse_timing_window(raw: Any, *, legacy_wake: bool = False) -> Optional[dict[str, Any]]:
    if raw is None:
        return None
    if not isinstance(raw, dict) or raw.get("scope") != "recent_window":
        raise ValueError("invalid timing window")
    samples, retained = raw.get("samples"), raw.get("retained")
    if not _is_u64(samples) or not _is_u64(retained):
        raise ValueError("invalid timing window counts")
    if retained != min(samples, TIMING_WINDOW_LIMIT):
        raise ValueError("inconsistent timing window counts")
    clean = {"scope": "recent_window", "samples": samples, "retained": retained}
    fields = ["p95", "p99", "max"]
    if not legacy_wake or "lifetime_max" in raw:
        fields.append("lifetime_max")
    previous = 0
    for key in fields:
        value = raw.get(key)
        if retained:
            if not _is_u64(value) or value < previous:
                raise ValueError("invalid or unordered timing window measurements")
            if key == "lifetime_max" and samples == retained and value != previous:
                raise ValueError("inconsistent lifetime maximum")
            previous = value
        elif value is not None:
            raise ValueError("measurement without timing samples")
        clean[key] = value
    return clean


def parse_bench_json(path: Path) -> dict[str, Any]:
    """Validate measured fields and retain only the public report schema."""
    if path.stat().st_size > 1024 * 1024:
        raise ValueError("bench JSON exceeds size limit")
    raw = json.loads(path.read_text(encoding="utf-8"), parse_constant=_reject_json_constant,
                     object_pairs_hook=_unique_json_object)
    if not isinstance(raw, dict):
        raise ValueError("bench JSON root is not an object")

    required_keys = (
        "frames_run",
        "startup_ms",
        "avg_frame_us",
        "p99_frame_us",
        "one_percent_low_fps",
        "perf_spike_count",
        "atlas_pages",
        "atlas_uploads",
    )
    missing = [key for key in required_keys if key not in raw]
    if missing:
        raise ValueError(
            f"bench JSON missing required key(s) {', '.join(missing)}"
        )
    percentiles = {"p50_frame_us", "p95_frame_us", "p99_frame_us", "p95_step_us", "p99_step_us"}
    integers = percentiles | {
        "frames_run", "avg_frame_us", "max_frame_us", "avg_step_us", "max_step_us",
        "perf_spike_count", "atlas_pages", "atlas_uploads", "atlas_rebuilds",
        "last_sprites", "last_texts", "asset_cache_bytes",
        "start_rss_bytes", "peak_rss_bytes", "end_rss_bytes",
    }
    nullable = {"start_rss_bytes", "peak_rss_bytes", "end_rss_bytes"}
    public: dict[str, Any] = {}
    for key in integers | {"startup_ms", "one_percent_low_fps", "peak_rss_mib"}:
        if key not in raw:
            continue
        value = raw[key]
        if key in percentiles and raw["frames_run"] == 0:
            # Older reports used 0 for empty windows.
            if value is not None and not (_is_u64(value) and value == 0):
                raise ValueError(f"invalid empty bench percentile {key}")
            public[key] = None
            continue
        if value is None and key in nullable:
            public[key] = None
            continue
        if key in integers:
            valid = _is_u64(value)
        else:
            valid = isinstance(value, (int, float)) and not isinstance(value, bool)
            try:
                valid = valid and math.isfinite(value) and value >= 0
            except OverflowError:
                valid = False
        if not valid:
            raise ValueError(f"invalid bench metric {key}")
        public[key] = value
    entry = raw.get("entry")
    if isinstance(entry, str) and re.fullmatch(r"(?:menu|boot|slot(?::[0-9]+)?)", entry):
        public["entry"] = entry
    context = raw.get("diagnostics")
    if context is not None:
        if not isinstance(context, dict):
            raise ValueError("invalid diagnostic context")
        clean: dict[str, Any] = {}
        patterns = {
            "version": (r"(?:0|[1-9][0-9]{0,4})(?:\.(?:0|[1-9][0-9]{0,4})){2}"
                        r"(?:-rc[1-9][0-9]{0,4})?"),
            "source_commit": r"[0-9a-f]{40}",
            "platform": r"windows|macos|linux|android|ios|unknown",
            "architecture": r"x86_64|aarch64|x86|arm|wasm32",
            "render_backend": r"gl|metal|vulkan|dx12|webgpu",
            "exit_reason": (
                r"clean_exit|quit_requested|renderer_init_error|event_loop_error|window_create_error|"
                r"session_open_error|cli_error|panic|frames_limit|close_requested|device_lost_exhausted"
            ),
            "percentile_scope": r"all_samples|recent_window",
            "timing_metric": r"logic_and_step_elapsed_us",
            "memory_metric": r"sampled_(?:working_set|phys_footprint|rss)_bytes",
        }
        for key, pattern in patterns.items():
            value = context.get(key)
            if value is not None and (not isinstance(value, str) or not re.fullmatch(pattern, value)):
                raise ValueError(f"invalid diagnostic field {key}")
            clean[key] = value
        sample_count = context.get("timing_samples")
        if sample_count is not None and (
            not _is_u64(sample_count)
            or sample_count > public["frames_run"]
            or (sample_count == 0 and public["frames_run"] != 0)
        ):
            raise ValueError("invalid timing sample count")
        clean["timing_samples"] = sample_count
        clean["input_wake_latency_us"] = _parse_timing_window(
            context.get("input_wake_latency_us"), legacy_wake=True
        )
        clean["presentation_step_us"] = _parse_timing_window(context.get("presentation_step_us"))
        clean["power_watts"] = None
        public["diagnostics"] = clean
    return public


def sanitize_diagnostic_text(value: str) -> str:
    sensitive = (r"(?<![A-Za-z0-9_])(?:[A-Za-z]:[\\/]|/(?:[^ /]+/)|\\\\)"
                 r"|(?i:token|password|secret|api[_-]?key|authorization)\s*[:=]"
                 r"|[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}")
    return "<redacted>" if re.search(sensitive, value) else value


def shareable_summary(summary: Mapping[str, Any]) -> dict[str, Any]:
    def clean(value, key=""):
        if value is None:
            return None
        if key in {"path", "data_root", "render_adapter", "adapter"}:
            return "<redacted>"
        if key == "render_backend" and value not in (
            "Gl", "Metal", "Vulkan", "Dx12", "BrowserWebGpu", "gl", "metal", "vulkan", "dx12", "webgpu"
        ):
            return "<redacted>"
        if key == "render_device_type" and value not in (
            "Other", "IntegratedGpu", "DiscreteGpu", "VirtualGpu", "Cpu"
        ):
            return "<redacted>"
        if isinstance(value, dict):
            return {k: clean(v, k) for k, v in value.items()}
        if isinstance(value, list):
            return [clean(v, key) for v in value]
        if isinstance(value, str):
            return sanitize_diagnostic_text(value)
        return value
    return clean(dict(summary))


def binary_size_info(
    bin_path: Optional[Path],
    *,
    baseline_mb: float = GODOT_BASELINE_WIN_MB,
) -> dict[str, Any]:
    """Collect measured binary size and delta against the `v0.1.5` Godot baseline."""
    size_bytes: Optional[int] = None
    if bin_path is not None and bin_path.is_file():
        size_bytes = bin_path.stat().st_size

    size_mb: Optional[float] = None
    size_mib: Optional[float] = None
    delta_mb: Optional[float] = None
    delta_pct: Optional[float] = None
    if size_bytes is not None and size_bytes > 0:
        size_mb = round(size_bytes / float(BYTES_PER_MB), 3)
        size_mib = round(size_bytes / float(BYTES_PER_MIB), 3)
        delta_mb = round(size_mb - baseline_mb, 3)
        delta_pct = round(((size_mb - baseline_mb) / baseline_mb) * 100.0, 2)

    return {
        "path": str(bin_path) if bin_path is not None else None,
        "size_bytes": size_bytes,
        "size_mb": size_mb,
        "size_mib": size_mib,
        "godot_baseline_mb": baseline_mb,
        "delta_mb": delta_mb,
        "delta_pct": delta_pct,
    }


def format_binary_size_delta(
    size_bytes: Optional[int],
    *,
    baseline_mb: float = GODOT_BASELINE_WIN_MB,
) -> str:
    """Format the reference binary-size comparison footer line."""
    prefix = (
        f"v0.1.5 Godot baseline (`Imouto Life.exe` + `wolf_gdext.dll` = "
        f"{baseline_mb:.1f} MB)"
    )
    if size_bytes is None or size_bytes <= 0:
        return f"{prefix} vs `wolf-shell`: binary size unavailable"

    size_mb = size_bytes / float(BYTES_PER_MB)
    size_mib = size_bytes / float(BYTES_PER_MIB)
    delta_mb = size_mb - baseline_mb
    delta_pct = (delta_mb / baseline_mb) * 100.0
    return (
        f"{prefix} vs `wolf-shell`: {size_mb:.2f} MB ({size_mib:.2f} MiB, "
        f"{delta_mb:+.2f} MB / {delta_pct:+.1f}%)"
    )


def _measured(value: Any) -> str:
    return "N/A" if value is None else str(value)


def format_markdown_report(summary: Mapping[str, Any]) -> str:
    """Render the consolidated benchmark summary as a Markdown table with footer."""
    lines: list[str] = [
        "# wolf-shell Benchmark Summary",
        "",
        "| Scenario | Frames | Startup (ms) | Avg / P99 (µs) | 1% Low FPS | Spikes | Atlas Pages/Uploads | Peak RSS (MiB) | Status |",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :---: |",
    ]

    notes: list[str] = []
    for entry in summary.get("scenarios", []):
        name = str(entry.get("name", ""))
        status = str(entry.get("status", "FAIL"))
        metrics = entry.get("metrics")

        if isinstance(metrics, Mapping):
            frames = str(int(metrics["frames_run"]))
            startup = f"{float(metrics['startup_ms']):.1f}"
            avg_p99 = f"{int(metrics['avg_frame_us'])} / {_measured(metrics['p99_frame_us'])}"
            low_fps = f"{float(metrics['one_percent_low_fps']):.2f}"
            if not metrics["frames_run"]:
                avg_p99 = "N/A / N/A"
                low_fps = "N/A"
            spikes = str(int(metrics["perf_spike_count"]))
            atlas = f"{int(metrics['atlas_pages'])} / {int(metrics['atlas_uploads'])}"
            peak_rss_mib = bytes_to_mib(metrics.get("peak_rss_bytes"))
            peak_rss = f"{peak_rss_mib:.1f}" if peak_rss_mib is not None else "N/A"
        else:
            frames = "N/A"
            startup = "N/A"
            avg_p99 = "N/A"
            low_fps = "N/A"
            spikes = "N/A"
            atlas = "N/A"
            peak_rss = "N/A"

        lines.append(
            f"| {name} | {frames} | {startup} | {avg_p99} | {low_fps} | "
            f"{spikes} | {atlas} | {peak_rss} | {status} |"
        )

        reasons = entry.get("reasons") or []
        if reasons:
            joined = "; ".join(str(item) for item in reasons)
            notes.append(f"- `{name}` ({status}): {joined}")

    if notes:
        lines.extend(["", "### Budget & Run Notes", *notes])

    backend_lines: list[str] = []
    for entry in summary.get("scenarios", []):
        metrics = entry.get("metrics")
        if not isinstance(metrics, Mapping):
            continue
        backend = metrics.get("render_backend")
        adapter = metrics.get("render_adapter")
        if not backend and not adapter:
            continue
        device_type = metrics.get("render_device_type")
        suffix = f" ({device_type})" if device_type else ""
        backend_lines.append(
            f"- `{entry.get('name', '')}`: `{backend or 'N/A'}` / "
            f"`{adapter or 'N/A'}`{suffix}"
        )
    if backend_lines:
        lines.extend(["", "### Render Backend & Adapter", *backend_lines])

    context_lines = []
    for entry in summary.get("scenarios", []):
        metrics = entry.get("metrics") or {}
        context = metrics.get("diagnostics")
        if not isinstance(context, Mapping):
            continue
        wake = context.get("input_wake_latency_us") or {}
        presentation = context.get("presentation_step_us") or {}
        context_lines.append(
            f"- `{entry.get('name', '')}` logic P95/P99 "
            f"`{_measured(metrics.get('p95_frame_us'))} / {_measured(metrics.get('p99_frame_us'))}` µs, "
            f"step P95/P99 `{_measured(metrics.get('p95_step_us'))} / "
            f"{_measured(metrics.get('p99_step_us'))}` µs "
            f"(`{_measured(context.get('percentile_scope'))}`, "
            f"{_measured(context.get('timing_samples'))} samples). "
            f"Memory `{_measured(context.get('memory_metric'))}`. "
            f"Exit `{_measured(context.get('exit_reason'))}`."
        )
        context_lines.append(
            f"  - Presentation step P95/P99 `{_measured(presentation.get('p95'))} / "
            f"{_measured(presentation.get('p99'))}` µs, "
            f"window max `{_measured(presentation.get('max'))}` µs, "
            f"lifetime max `{_measured(presentation.get('lifetime_max'))}` µs "
            f"({_measured(presentation.get('retained'))} retained / "
            f"{_measured(presentation.get('samples'))} lifetime samples)."
        )
        context_lines.append(
            f"  - Input receipt to logic wake P95/P99 `{_measured(wake.get('p95'))} / "
            f"{_measured(wake.get('p99'))}` µs."
        )
    if context_lines:
        lines.extend([
            "", "### Measurement Scope",
            "Logic and step averages, maxima and counters cover the session. "
            "Presentation steps include render-only redraws and exclude logic. "
            f"Presentation and input percentiles each use the latest {TIMING_WINDOW_LIMIT:,} samples. "
            "Elapsed times do not measure display cadence. Power is unmeasured.",
            *context_lines,
        ])

    binary_info = summary.get("binary") or {}
    size_bytes = binary_info.get("size_bytes")
    baseline_mb = float(binary_info.get("godot_baseline_mb", GODOT_BASELINE_WIN_MB))
    overall = str(summary.get("overall_status", "PASS"))

    lines.extend(
        [
            "",
            f"**Overall Status**: `{overall}`",
            "",
            f"- **Binary Reference**: {format_binary_size_delta(size_bytes, baseline_mb=baseline_mb)}",
            "- **RFC §2.1 RSS Targets**: cold/title steady-state `50–80 MiB` "
            "(warn up to `120 MiB`), Day 1 gameplay steady-state `120–160 MiB`.",
        ]
    )
    return "\n".join(lines) + "\n"


def atomic_write_text(path: Path, text: str) -> None:
    """Write UTF-8 LF text atomically via a sibling `.tmp` file and `os.replace`."""
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = path.with_name(f"{path.name}.tmp")
    try:
        with tmp_path.open("w", encoding="utf-8", newline="\n") as handle:
            handle.write(text)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(tmp_path, path)
    except Exception:
        try:
            tmp_path.unlink()
        except OSError:
            pass
        raise


def safe_print(text: str) -> None:
    """Print text to stdout without crashing on narrow Windows console encodings."""
    try:
        sys.stdout.write(text)
        sys.stdout.flush()
    except UnicodeEncodeError:
        encoding = getattr(sys.stdout, "encoding", None) or "utf-8"
        sanitized = text.encode(encoding, errors="replace").decode(encoding)
        sys.stdout.write(sanitized)
        sys.stdout.flush()


def run_scenario(
    spec: ScenarioSpec,
    *,
    bin_path: Path,
    data_root: Path,
    out_dir: Path,
    scratch_base: Path,
    keep_capture: bool,
    timeout_sec: float,
    retail_save: Optional[Path] = RETAIL_SYSTEM_SAV,
) -> dict[str, Any]:
    """Execute one headless benchmark scenario and return its structured result."""
    scenario_tmp, save_dir, config_dir = prepare_isolated_dirs(
        scratch_base,
        spec.name,
        data_root,
        retail_save=retail_save,
    )

    bench_json_path = out_dir / "scenarios" / f"{spec.name}.json"
    bench_json_path.parent.mkdir(parents=True, exist_ok=True)
    if bench_json_path.exists():
        bench_json_path.unlink()

    if keep_capture:
        capture_path = out_dir / "captures" / f"{spec.name}.png"
        capture_path.parent.mkdir(parents=True, exist_ok=True)
    else:
        capture_path = scenario_tmp / f"{spec.name}.png"

    cmd = build_command(
        bin_path,
        data_root=data_root,
        save_dir=save_dir,
        config_dir=config_dir,
        capture_path=capture_path,
        bench_json_path=bench_json_path,
        scenario_args=spec.args,
    )

    started = time.monotonic()
    exit_code: Optional[int] = None
    metrics: Optional[dict[str, Any]] = None
    render_selection: dict[str, str] = {}
    status = "FAIL"
    reasons: list[str] = []

    try:
        completed = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout_sec,
            check=False,
        )
        exit_code = completed.returncode
        render_selection = parse_render_selection(completed.stdout)
        if completed.returncode != 0:
            # Arbitrary child stderr can contain credentials or private paths.
            reasons.append(f"process exited with code {completed.returncode}")
        elif not bench_json_path.is_file():
            reasons.append(f"missing bench report JSON: {bench_json_path.name}")
        else:
            try:
                parsed = parse_bench_json(bench_json_path)
                atomic_write_text(bench_json_path, json.dumps(parsed, indent=2, allow_nan=False) + "\n")
                metrics = parsed
            except (OSError, ValueError, json.JSONDecodeError) as exc:
                reasons.append(f"invalid bench JSON: {type(exc).__name__}")
            else:
                status, reasons = evaluate_budget(metrics, spec.budget)
    except subprocess.TimeoutExpired:
        reasons.append(f"timed out after {timeout_sec:.1f}s")
    except OSError as exc:
        reasons.append(f"failed to launch binary: {type(exc).__name__}")
    finally:
        if metrics is None:
            try:
                bench_json_path.unlink(missing_ok=True)
            except OSError:
                pass
        if not keep_capture:
            try:
                capture_path.unlink()
            except OSError:
                pass

    wall_ms = round((time.monotonic() - started) * 1000.0, 2)

    enriched_metrics: Optional[dict[str, Any]] = None
    if metrics is not None:
        enriched_metrics = dict(metrics)
        enriched_metrics.update(render_selection)
        start_rss_mib = bytes_to_mib(metrics.get("start_rss_bytes"))
        peak_rss_mib = bytes_to_mib(metrics.get("peak_rss_bytes"))
        end_rss_mib = bytes_to_mib(metrics.get("end_rss_bytes"))
        enriched_metrics["start_rss_mib"] = (
            round(start_rss_mib, 3) if start_rss_mib is not None else None
        )
        enriched_metrics["peak_rss_mib"] = (
            round(peak_rss_mib, 3) if peak_rss_mib is not None else None
        )
        enriched_metrics["end_rss_mib"] = (
            round(end_rss_mib, 3) if end_rss_mib is not None else None
        )

    return {
        "name": spec.name,
        "description": spec.description,
        "args": list(spec.args),
        "budget": spec.budget.to_dict(),
        "status": status,
        "reasons": reasons,
        "wall_ms": wall_ms,
        "exit_code": exit_code,
        "bench_json_path": f"scenarios/{spec.name}.json",
        "capture_path": f"captures/{spec.name}.png" if keep_capture else None,
        "metrics": enriched_metrics,
    }


def compute_overall_status(results: Sequence[Mapping[str, Any]]) -> tuple[str, dict[str, int]]:
    counts = {"pass": 0, "warn": 0, "fail": 0}
    for entry in results:
        key = str(entry.get("status", "FAIL")).lower()
        if key in counts:
            counts[key] += 1
        else:
            counts["fail"] += 1

    if counts["fail"] > 0:
        return "FAIL", counts
    if counts["warn"] > 0:
        return "WARN", counts
    return "PASS", counts


def build_arg_parser() -> argparse.ArgumentParser:
    scenario_list = ", ".join(spec.name for spec in STANDARD_SCENARIOS)
    parser = argparse.ArgumentParser(
        description=(
            "Run standardized headless wolf-shell benchmarks with isolated "
            "save/config directories under work/out/."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=f"Standard scenarios: {scenario_list}",
    )
    parser.add_argument(
        "--bin",
        dest="bin_path",
        default=None,
        help=(
            "Path to wolf-shell executable "
            "(auto-detects target/release-dist/wolf-shell.exe then target/debug/wolf-shell.exe)"
        ),
    )
    parser.add_argument(
        "--data-root",
        default=str(DEFAULT_DATA_ROOT),
        help="Game data root directory (default: work/Data)",
    )
    parser.add_argument(
        "--out-dir",
        default=str(DEFAULT_OUT_DIR),
        help="Output directory for summaries and optional captures (default: work/out/bench-shell)",
    )
    parser.add_argument(
        "--scenarios",
        default=None,
        help=f"Comma-separated subset of scenarios to run ({scenario_list})",
    )
    parser.add_argument(
        "--quick",
        action="store_true",
        help=(
            f"Run quick smoke subset ({', '.join(QUICK_SCENARIO_NAMES)}) "
            f"with --frames {QUICK_FRAMES}"
        ),
    )
    parser.add_argument(
        "--capture",
        action="store_true",
        help="Keep per-scenario PNG captures under <out-dir>/captures/<scenario>.png",
    )
    parser.add_argument(
        "--strict",
        action="store_true",
        help="Exit non-zero if any hard budget check fails",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print planned headless commands without executing wolf-shell",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=DEFAULT_TIMEOUT_SEC,
        help=f"Per-scenario timeout in seconds (default: {int(DEFAULT_TIMEOUT_SEC)})",
    )
    return parser


def main(
    argv: Optional[Sequence[str]] = None,
    *,
    repo_root: Path = REPO_ROOT,
    scratch_root: Path = SCRATCH_ROOT,
    retail_save: Optional[Path] = RETAIL_SYSTEM_SAV,
) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    try:
        scenarios = select_scenarios(quick=args.quick, scenarios_csv=args.scenarios)
    except ValueError as exc:
        sys.stderr.write(f"bench-shell: {exc}\n")
        return 2

    bin_path = detect_binary(args.bin_path, repo_root=repo_root)
    data_root = Path(args.data_root)
    out_dir = Path(args.out_dir)

    if args.dry_run:
        display_bin = bin_path or (repo_root / "target" / "release-dist" / "wolf-shell.exe")
        fake_scratch = scratch_root / "bench-shell-tmp-<ephemeral>"
        lines = [
            "[dry-run] binary: <selected-binary>"
            + ("" if display_bin.is_file() else " (not found yet)"),
            "[dry-run] data_root: <data-root>"
            + ("" if data_root.is_dir() else " (missing)"),
            "[dry-run] out_dir: <output-directory>",
            f"[dry-run] scenarios ({len(scenarios)}):",
        ]
        for spec in scenarios:
            scenario_tmp = fake_scratch / spec.name
            capture_path = (
                out_dir / "captures" / f"{spec.name}.png"
                if args.capture
                else scenario_tmp / f"{spec.name}.png"
            )
            cmd = build_command(
                display_bin,
                data_root=data_root,
                save_dir=scenario_tmp / "Save",
                config_dir=scenario_tmp / "Config",
                capture_path=capture_path,
                bench_json_path=out_dir / "scenarios" / f"{spec.name}.json",
                scenario_args=spec.args,
            )
            quoted = " ".join(shlex.quote(sanitize_diagnostic_text(part)) for part in cmd)
            lines.append(f"  - {spec.name}: {quoted}")
        safe_print("\n".join(lines) + "\n")
        return 0

    if bin_path is None or not bin_path.is_file():
        sys.stderr.write(
            "bench-shell: could not find wolf-shell binary "
            "(pass --bin or build target/release-dist/wolf-shell.exe / "
            "target/debug/wolf-shell.exe)\n"
        )
        return 2

    if not data_root.is_dir():
        sys.stderr.write("bench-shell: data root directory not found\n")
        return 2

    scratch_root.mkdir(parents=True, exist_ok=True)
    out_dir.mkdir(parents=True, exist_ok=True)

    results: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory(prefix="bench-shell-", dir=scratch_root) as tmp_dir:
        tmp_path = Path(tmp_dir)
        for spec in scenarios:
            result = run_scenario(
                spec,
                bin_path=bin_path,
                data_root=data_root,
                out_dir=out_dir,
                scratch_base=tmp_path,
                keep_capture=args.capture,
                timeout_sec=args.timeout,
                retail_save=retail_save,
            )
            results.append(result)

    overall_status, counts = compute_overall_status(results)
    summary: dict[str, Any] = {
        "schema_version": 1,
        "generated_at_utc": datetime.datetime.now(datetime.timezone.utc).strftime(
            "%Y-%m-%dT%H:%M:%SZ"
        ),
        "binary": binary_size_info(bin_path),
        "data_root": str(data_root.resolve()),
        "quick": bool(args.quick),
        "strict": bool(args.strict),
        "capture": bool(args.capture),
        "overall_status": overall_status,
        "counts": counts,
        "scenarios": results,
    }

    summary_json_path = out_dir / "bench_summary.json"
    summary_md_path = out_dir / "bench_summary.md"

    summary = shareable_summary(summary)
    atomic_write_text(summary_json_path, json.dumps(summary, indent=2, allow_nan=False) + "\n")
    markdown = format_markdown_report(summary)
    atomic_write_text(summary_md_path, markdown)
    safe_print(markdown)

    if args.strict and overall_status == "FAIL":
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
