#!/usr/bin/env python3
"""Run Godot headless import/export with isolated settings and hang recovery.

Godot 4.7 occasionally finishes an import or export and then stalls during
editor teardown. This wrapper isolates Godot's editor settings, waits for the
expected output to stop changing, and terminates only that stalled teardown.
It never opens a visible window.
"""

from __future__ import annotations

import argparse
import os
import queue
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path


IMPORT_DONE_RE = re.compile(r"\[ DONE \]\s+loading_editor_layout")
TEARDOWN_HINT_RE = re.compile(r"export/android/shutdown_adb_on_exit")
FATAL_PATTERNS = (
    re.compile(r"\bSCRIPT ERROR:"),
    re.compile(r"\bParse Error:"),
    re.compile(r"\bCannot export\b"),
    re.compile(r"\bERROR:\s+Failed to export\b"),
    re.compile(r"\bERROR:\s+Project export for preset\b"),
    re.compile(r"\bBUILD FAILED\b"),
    re.compile(r"Sdk not found", re.IGNORECASE),
)
EDITOR_SETTINGS_OVERRIDES = (
    "network/connection/network_mode = 0",
    "network/connection/check_for_updates = 0",
    "export/android/shutdown_adb_on_exit = false",
)
EDITOR_SETTINGS_KEYS = tuple(line.split("=", 1)[0].strip() for line in EDITOR_SETTINGS_OVERRIDES)


def _fail(message: str) -> "NoReturn":
    raise SystemExit(f"error: {message}")


def _find_godot(repo: Path, raw: str | None) -> Path:
    candidates = [raw or "", os.environ.get("GODOT_BIN", ""), os.environ.get("GODOT", "")]
    for value in candidates:
        if not value:
            continue
        path = Path(value)
        if path.is_file():
            return path.resolve()
    for name in ("godot", "Godot"):
        found = shutil.which(name)
        if found:
            return Path(found).resolve()
    guesses = (
        repo.parent / "Godot_v4.7.2-stable" / "Godot_v4.7.2-stable_win64.exe",
        repo.parent.parent
        / "tools"
        / "Godot_v4.7.2-stable"
        / "Godot_v4.7.2-stable_win64.exe",
        Path("/Applications/Godot.app/Contents/MacOS/Godot"),
    )
    for guess in guesses:
        if guess.is_file():
            return guess.resolve()
    _fail("Godot executable not found; pass --godot or set GODOT_BIN")


def _sanitize_editor_settings(text: str) -> str:
    lines = [
        line
        for line in text.splitlines()
        if line.split("=", 1)[0].strip() not in EDITOR_SETTINGS_KEYS
    ]
    if "[resource]" not in lines:
        if lines and lines[0].strip():
            lines.insert(0, "")
        lines[1:1] = ['[gd_resource type="EditorSettings" format=3]', "", "[resource]"]
    insert_at = lines.index("[resource]") + 1
    lines[insert_at:insert_at] = list(EDITOR_SETTINGS_OVERRIDES)
    return "\n".join(lines).rstrip() + "\n"


def _link_or_copy_dir(source: Path, target: Path) -> None:
    if not source.is_dir() or target.exists():
        return
    target.parent.mkdir(parents=True, exist_ok=True)
    if os.name == "nt":
        result = subprocess.run(
            ["cmd", "/c", "mklink", "/J", str(target), str(source)],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
        if result.returncode == 0 and target.exists():
            return
    try:
        os.symlink(source, target, target_is_directory=True)
        return
    except OSError:
        pass
    shutil.copytree(source, target, dirs_exist_ok=True)


def _host_godot_dir(base_env: dict[str, str]) -> tuple[Path, Path, Path, dict[str, str]]:
    env = dict(base_env)
    if sys.platform == "darwin":
        home = Path(env.get("HOME", "").strip() or str(Path.home()))
        isolated_home = Path()
        host = home / "Library/Application Support/Godot"
        return host, isolated_home, isolated_home, env
    if os.name == "nt":
        appdata = Path(
            env.get("APPDATA", "").strip()
            or str(Path.home() / "AppData/Roaming")
        )
        return appdata / "Godot", Path(), Path(), env
    config = Path(env.get("XDG_CONFIG_HOME", "").strip() or str(Path.home() / ".config"))
    data = Path(env.get("XDG_DATA_HOME", "").strip() or str(Path.home() / ".local/share"))
    return data / "godot", config / "godot", data / "godot", env


def _prepare_isolated_env(
    base_env: dict[str, str],
    temp_root: Path,
) -> dict[str, str]:
    env = dict(base_env)
    host_godot, settings_dir, data_dir, _ = _host_godot_dir(base_env)

    if sys.platform == "darwin":
        isolated_home = temp_root / "mac_home"
        settings_dir = isolated_home / "Library/Application Support/Godot"
        data_dir = settings_dir
        env["HOME"] = str(isolated_home)
    elif os.name == "nt":
        appdata = temp_root / "appdata"
        localappdata = temp_root / "localappdata"
        settings_dir = appdata / "Godot"
        data_dir = settings_dir
        appdata.mkdir(parents=True, exist_ok=True)
        localappdata.mkdir(parents=True, exist_ok=True)
        env["APPDATA"] = str(appdata)
        env["LOCALAPPDATA"] = str(localappdata)
    else:
        xdg_config = temp_root / "xdg_config"
        xdg_data = temp_root / "xdg_data"
        settings_dir = xdg_config / "godot"
        data_dir = xdg_data / "godot"
        xdg_config.mkdir(parents=True, exist_ok=True)
        xdg_data.mkdir(parents=True, exist_ok=True)
        env["XDG_CONFIG_HOME"] = str(xdg_config)
        env["XDG_DATA_HOME"] = str(xdg_data)

    settings_dir.mkdir(parents=True, exist_ok=True)
    host_settings = host_godot / "editor_settings-4.7.tres"
    if not host_settings.is_file():
        matches = sorted(host_godot.glob("editor_settings-*.tres"))
        host_settings = matches[-1] if matches else host_settings
    if host_settings.is_file():
        text = host_settings.read_text(encoding="utf-8", errors="replace")
    else:
        text = '[gd_resource type="EditorSettings" format=3]\n\n[resource]\n'
    (settings_dir / "editor_settings-4.7.tres").write_text(
        _sanitize_editor_settings(text), encoding="utf-8"
    )

    for name in ("export_templates", "keystores"):
        _link_or_copy_dir(host_godot / name, data_dir / name)
    return env


def _expected_outputs_ready(paths: list[Path]) -> bool:
    if not paths:
        return False
    for path in paths:
        if path.is_file() and path.stat().st_size > 0:
            continue
        if path.is_dir() and any(path.iterdir()):
            continue
        return False
    return True


def _output_signature(paths: list[Path]) -> tuple[tuple[int, int], ...]:
    signature: list[tuple[int, int]] = []
    for path in paths:
        try:
            stat = path.stat()
        except OSError:
            signature.append((-1, -1))
            continue
        signature.append((stat.st_size, stat.st_mtime_ns))
    return tuple(signature)


def _fatal_line(lines: list[str]) -> str | None:
    for line in lines:
        for pattern in FATAL_PATTERNS:
            if pattern.search(line):
                return line
    return None


def _kill_process_tree(process: subprocess.Popen[str]) -> None:
    if os.name == "nt":
        if process.poll() is not None:
            return
        subprocess.run(
            ["taskkill", "/F", "/T", "/PID", str(process.pid)],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
        return
    kill_signal = getattr(signal, "SIGKILL", signal.SIGTERM)
    try:
        os.killpg(process.pid, kill_signal)
    except (ProcessLookupError, PermissionError):
        if process.poll() is None:
            try:
                process.kill()
            except OSError:
                pass


def _run(
    command: list[str],
    *,
    env: dict[str, str],
    mode: str,
    timeout_sec: float,
    shutdown_grace_sec: float,
    expect_files: list[Path],
    quiet: bool,
) -> tuple[int, list[str], str]:
    popen_kwargs: dict[str, object] = {}
    if os.name == "nt":
        popen_kwargs["creationflags"] = getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)
    else:
        popen_kwargs["start_new_session"] = True
    process = subprocess.Popen(
        command,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        errors="replace",
        bufsize=1,
        env=env,
        **popen_kwargs,
    )
    output_queue: queue.Queue[str | None] = queue.Queue()

    def read_output() -> None:
        assert process.stdout is not None
        try:
            for raw_line in process.stdout:
                output_queue.put(raw_line.rstrip("\r\n"))
        finally:
            output_queue.put(None)

    reader = threading.Thread(target=read_output, daemon=True)
    reader.start()

    lines: list[str] = []
    started = time.monotonic()
    ready_at: float | None = None
    last_signature: tuple[tuple[int, int], ...] | None = None
    teardown_at: float | None = None
    killed_for_teardown = False
    killed_for_timeout = False
    ended = False

    while not ended:
        now = time.monotonic()
        if timeout_sec > 0 and now - started >= timeout_sec:
            killed_for_timeout = True
            _kill_process_tree(process)
            break

        if expect_files and _expected_outputs_ready(expect_files):
            signature = _output_signature(expect_files)
            if signature != last_signature:
                last_signature = signature
                ready_at = now
            elif ready_at is not None and now - ready_at >= shutdown_grace_sec:
                killed_for_teardown = True
                _kill_process_tree(process)
                break
        else:
            ready_at = None
            last_signature = None

        if teardown_at is not None and now - teardown_at >= shutdown_grace_sec:
            killed_for_teardown = True
            _kill_process_tree(process)
            break

        try:
            item = output_queue.get(timeout=0.1)
        except queue.Empty:
            if process.poll() is not None and not reader.is_alive():
                ended = True
            continue
        if item is None:
            ended = True
            break
        lines.append(item)
        if not quiet:
            print(item, flush=True)
        if IMPORT_DONE_RE.search(item) or TEARDOWN_HINT_RE.search(item):
            teardown_at = time.monotonic()

    reader.join(timeout=1.5)
    if process.stdout is not None:
        process.stdout.close()
    while True:
        try:
            item = output_queue.get_nowait()
        except queue.Empty:
            break
        if item is not None:
            lines.append(item)
            if not quiet:
                print(item, flush=True)

    return_code = process.wait()
    fatal = _fatal_line(lines)
    if fatal is not None:
        return 1, lines, f"fatal Godot line: {fatal}"
    if killed_for_teardown:
        outputs_ready = not expect_files or _expected_outputs_ready(expect_files)
        if outputs_ready:
            print(
                f"WARN: Godot stalled during {mode} teardown after producing its output; terminated cleanly.",
                file=sys.stderr,
            )
            return 0, lines, ""
        return 124, lines, "teardown hang before the expected output was ready"
    if killed_for_timeout:
        if mode == "export" and expect_files and _expected_outputs_ready(expect_files):
            print(
                "WARN: Godot timed out during exit teardown after the export completed.",
                file=sys.stderr,
            )
            return 0, lines, ""
        return 124, lines, f"timeout after {timeout_sec:.1f}s"
    if return_code != 0:
        return return_code, lines, f"exit={return_code}"
    if mode == "export" and expect_files and not _expected_outputs_ready(expect_files):
        return 1, lines, "expected export output missing after Godot exited"
    return 0, lines, ""


def parse_args(argv: list[str] | None = None) -> tuple[argparse.Namespace, list[str]]:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--godot", default=None, help="Godot executable")
    parser.add_argument("--project", default=None, help="Godot project directory")
    parser.add_argument("--mode", choices=("import", "export"), default="export")
    parser.add_argument("--timeout", type=float, default=300.0)
    parser.add_argument("--shutdown-grace", type=float, default=10.0)
    parser.add_argument("--expect-file", action="append", default=[])
    parser.add_argument("--log", default=None)
    parser.add_argument("--quiet", action="store_true")
    return parser.parse_known_args(argv)


def main(argv: list[str] | None = None) -> int:
    raw_argv = list(sys.argv[1:] if argv is None else argv)
    extra_after_separator: list[str] = []
    if "--" in raw_argv:
        separator = raw_argv.index("--")
        extra_after_separator = raw_argv[separator + 1 :]
        raw_argv = raw_argv[:separator]

    args, unknown = parse_args(raw_argv)
    extra_args = unknown + extra_after_separator
    repo = Path(__file__).resolve().parents[1]
    project = Path(args.project).resolve() if args.project else repo / "godot"
    if not project.is_dir():
        _fail(f"Godot project directory not found: {project}")
    godot = _find_godot(repo, args.godot)

    command = [str(godot), "--headless", "--path", str(project)]
    if args.mode == "import":
        command.append("--import")
        if "--quit" not in extra_args:
            command.append("--quit")
    command.extend(extra_args)

    expect_files = [Path(value).resolve() for value in args.expect_file]
    log_path = Path(args.log).resolve() if args.log else None
    work_out = repo / "work" / "out"
    work_out.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(
        prefix="godot-headless-", dir=work_out
    ) as temporary:
        env = _prepare_isolated_env(os.environ.copy(), Path(temporary))
        return_code, lines, reason = _run(
            command,
            env=env,
            mode=args.mode,
            timeout_sec=args.timeout,
            shutdown_grace_sec=args.shutdown_grace,
            expect_files=expect_files,
            quiet=args.quiet,
        )

    if log_path is not None:
        log_path.parent.mkdir(parents=True, exist_ok=True)
        log_path.write_text(
            "\n".join(lines) + ("\n" if lines else ""), encoding="utf-8"
        )
    if return_code != 0:
        print(
            f"RUN_GODOT_HEADLESS_FAIL cmd={shlex.join(command)} "
            f"rc={return_code} reason={reason}",
            file=sys.stderr,
        )
    return return_code


if __name__ == "__main__":
    raise SystemExit(main())
