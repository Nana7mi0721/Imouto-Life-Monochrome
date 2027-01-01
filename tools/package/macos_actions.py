#!/usr/bin/env python3
"""End-to-end macOS unsigned .app.zip builder: Actions -> download -> local assemble.

Orchestrates the full local macOS Apple Silicon test-package flow without a Mac:
  1. Verify local prerequisites (clean HEAD on build inputs, retail Data, and
     GitHub Actions credentials).
  2. Reuse an existing successful ``macos-shell-build`` run for HEAD (when
     requested) or dispatch a fresh run and wait for completion.
  3. Download and verify ``ImoutoLife-<ver>-shell-macos-arm64-bin`` (preferring
     local RayBurst when configured, falling back to built-in HTTP).
  4. Verify ``wolf-shell`` + ``build.json`` against ``SHA256SUMS.txt``, HEAD,
     and ``macos_bundle.check_binary`` (thin arm64 Mach-O, macOS 11.0, build ID).
  5. Assemble ``ImoutoLife.app`` offline via ``macos_bundle.assemble`` (using
     ``release-data.manifest``, retail ``System.sav``, ``Info.plist``, and icns).
  6. Audit the assembled bundle via ``macos_bundle.verify_bundle`` and
     ``release_audit.py --platform macos-shell``.
  7. Zip ``ImoutoLife.app`` with preserved Unix modes (0755 executable & dirs,
     0644 files), verify CRC and metadata, and write ``build-info.json`` +
     ``SHA256SUMS.txt``.

Note: This produces an unsigned ``.app.zip`` test candidate, NOT a notarized
``.dmg``. No game data is uploaded to GitHub Actions.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import zipfile

if __package__:
    from . import ios_actions, macos_bundle
else:
    import ios_actions
    import macos_bundle


REPO_ROOT = Path(__file__).resolve().parents[2]
WORK_OUT = REPO_ROOT / "work" / "out"
DEFAULT_BIN_ROOT = WORK_OUT / "macos-bin"
DEFAULT_DIST_ROOT = WORK_OUT / "dist" / "macos-shell"
DEFAULT_DATA_ROOT = REPO_ROOT / "work" / "Data"
WORKFLOW_FILE = "macos-shell-build.yml"
SHA_RE = re.compile(r"^[0-9a-f]{40}$")
REQUEST_ID_RE = re.compile(r"^[0-9A-Za-z_-]{1,64}$")
BUILD_INPUTS = ("Cargo.*", ".cargo", "crates", "tools", "macos-shell", "ios-shell/Assets.xcassets")
STORED_EXTENSIONS = frozenset({
    ".pak",
    ".ogg",
    ".mp3",
    ".wav",
    ".webp",
    ".png",
    ".jpg",
    ".jpeg",
    ".zip",
    ".icns",
})
FIXED_ZIP_TIME = (2026, 1, 1, 0, 0, 0)


class MacosActionsError(RuntimeError):
    """A user-facing end-to-end macOS packaging failure."""


def log(message: str) -> None:
    print(f"==> {message}", flush=True)


def binary_artifact_name(version: str) -> str:
    version = validate_version(version)
    return f"ImoutoLife-{version}-shell-macos-arm64-bin"


def app_zip_name(version: str) -> str:
    version = validate_version(version)
    return f"ImoutoLife-{version}-shell-macos-arm64-unsigned.app.zip"


def validate_version(value: str) -> str:
    version = value.strip()
    if not version or len(version) > 64 or not re.fullmatch(macos_bundle.VERSION, version):
        raise MacosActionsError(f"无效版本号: {value!r}")
    return version


def default_build_number(version: str) -> str:
    major, minor, patch = map(int, version.partition("-")[0].split("."))
    requested = os.environ.get("IMOUTO_MACOS_BUILD_NUMBER")
    value = requested or str(max(1, major * 10000 + minor * 100 + patch))
    if not macos_bundle.valid_number(value):
        raise MacosActionsError(f"无效 macOS build number: {value!r}")
    return value


def head_sha() -> str:
    proc = ios_actions._run_git(["rev-parse", "--verify", "HEAD"])
    sha = proc.stdout.strip()
    if proc.returncode != 0 or not SHA_RE.fullmatch(sha):
        raise MacosActionsError("无法读取完整 Git HEAD SHA")
    return sha


def check_clean_inputs() -> None:
    proc = ios_actions._run_git(
        ["status", "--porcelain", "--untracked-files=all", "--", *BUILD_INPUTS]
    )
    if proc.returncode != 0:
        raise MacosActionsError(f"git status 检查失败: {proc.stderr.strip()}")
    if proc.stdout.strip():
        raise MacosActionsError(
            "macOS 构建输入存在未提交改动，请先提交后再触发 Actions/打包：\n"
            + proc.stdout.strip()
        )


def _sha256sums_lookup(sums_path: Path, filename: str) -> str | None:
    if not sums_path.is_file():
        return None
    found: list[str] = []
    for raw in sums_path.read_text(encoding="utf-8-sig", errors="replace").splitlines():
        line = raw.strip()
        if not line:
            continue
        match = re.fullmatch(r"([0-9a-fA-F]{64})\s+[ *]?(.+)", line)
        if not match:
            raise MacosActionsError(f"SHA256SUMS.txt 格式无效: {line!r}")
        if match.group(2) == filename:
            found.append(match.group(1).lower())
    if len(found) != 1:
        return None
    return found[0]


@dataclass(frozen=True)
class MacosBuildRequest:
    ref: str
    request_id: str
    version: str
    git_sha: str

    def __post_init__(self) -> None:
        if not REQUEST_ID_RE.fullmatch(self.request_id):
            raise MacosActionsError(f"无效 request_id: {self.request_id!r}")
        if not SHA_RE.fullmatch(self.git_sha):
            raise MacosActionsError(f"无效 git_sha: {self.git_sha!r}")
        validate_version(self.version)

    @property
    def title(self) -> str:
        return f"macos-shell-build {self.request_id} {self.version}"

    def validate_run(self, run: dict[str, object], run_id: int) -> None:
        expected = {
            "id": run_id,
            "path": f".github/workflows/{WORKFLOW_FILE}",
            "event": "workflow_dispatch",
            "head_sha": self.git_sha,
        }
        if self.request_id:
            expected["display_title"] = self.title
        if self.ref:
            expected["head_branch"] = self.ref
        different = [key for key, value in expected.items() if run.get(key) != value]
        if different:
            raise MacosActionsError(
                f"run {run_id} 与本次 macOS 构建请求不符：{', '.join(different)}"
            )


def resolve_client(
    repo: str,
    rayburst: ios_actions.RayBurstDownloader | None = None,
) -> ios_actions.GitHubClient:
    candidates = ios_actions.candidate_auths()
    if not candidates:
        raise MacosActionsError(
            "未找到 GitHub 凭据；请设置 GH_TOKEN（需 Actions 读写权限）或配置 Git Credential Manager"
        )
    failures: list[str] = []
    for auth in candidates:
        client = ios_actions.GitHubClient(repo, auth, rayburst=rayburst)
        try:
            client.request_json(
                "GET",
                f"/repos/{repo}/actions/workflows/{WORKFLOW_FILE}",
                timeout=20.0,
            )
            return client
        except ios_actions.ApiError as exc:
            failures.append(f"{auth.source}: HTTP {exc.status}")
        except ios_actions.IosActionsError as exc:
            failures.append(f"{auth.source}: {exc}")
    raise MacosActionsError(
        "GitHub Actions 认证/权限检查失败（需要 Actions 权限）："
        + "; ".join(failures)
    )


def find_artifact(
    client: ios_actions.GitHubClient,
    repo: str,
    run_id: int,
    name: str,
) -> dict[str, object] | None:
    result = client.request_json(
        "GET", f"/repos/{repo}/actions/runs/{run_id}/artifacts?per_page=100"
    )
    if not isinstance(result, dict):
        return None
    artifacts = result.get("artifacts")
    if not isinstance(artifacts, list):
        return None
    matches = [
        item for item in artifacts
        if isinstance(item, dict) and item.get("name") == name and not item.get("expired")
    ]
    return matches[0] if len(matches) == 1 else None


def find_reusable_run(
    client: ios_actions.GitHubClient,
    repo: str,
    git_sha: str,
    version: str,
) -> dict[str, object] | None:
    name = binary_artifact_name(version)
    for run in ios_actions._workflow_runs(client, repo, workflow_file=WORKFLOW_FILE):
        if (
            run.get("head_sha") == git_sha
            and run.get("status") == "completed"
            and run.get("conclusion") == "success"
            and isinstance(run.get("id"), int)
        ):
            if find_artifact(client, repo, run["id"], name) is not None:
                return run
    return None


def dispatch_and_find_run(
    client: ios_actions.GitHubClient,
    repo: str,
    request: MacosBuildRequest,
    *,
    wait_seconds: float = 90.0,
    poll_seconds: float = 3.0,
) -> dict[str, object]:
    previous = ios_actions._workflow_runs(client, repo, workflow_file=WORKFLOW_FILE)
    if any(run.get("display_title") == request.title for run in previous):
        raise MacosActionsError("该请求已触发过，请使用 --run-id 续跑")
    known = {run.get("id") for run in previous}
    inputs = {
        "version": request.version,
        "request_id": request.request_id,
        "expected_sha": request.git_sha,
    }
    client.request_json(
        "POST",
        f"/repos/{repo}/actions/workflows/{WORKFLOW_FILE}/dispatches",
        {"ref": request.ref, "inputs": inputs},
    )
    log(f"已触发 {request.title} (ref={request.ref}, sha={request.git_sha[:12]})")
    deadline = time.monotonic() + wait_seconds
    while True:
        matches = [
            run for run in ios_actions._workflow_runs(client, repo, workflow_file=WORKFLOW_FILE)
            if run.get("id") not in known and run.get("display_title") == request.title
        ]
        if len(matches) > 1:
            raise MacosActionsError(f"多个运行匹配请求 {request.request_id}，停止下载")
        if matches:
            run_id = matches[0].get("id")
            if type(run_id) is not int or run_id <= 0:
                raise MacosActionsError("GitHub API 返回的 run id 无效")
            request.validate_run(matches[0], run_id)
            return matches[0]
        if time.monotonic() >= deadline:
            raise MacosActionsError(
                f"已触发 workflow，但在 {wait_seconds:.0f}s 内未找到匹配运行: {request.title}"
            )
        time.sleep(poll_seconds)


def request_from_existing_run(run: dict[str, object], version: str, git_sha: str) -> MacosBuildRequest:
    title = str(run.get("display_title") or "")
    parts = title.split()
    req_id = parts[1] if len(parts) == 3 and parts[0] == "macos-shell-build" else "existing"
    if not REQUEST_ID_RE.fullmatch(req_id):
        req_id = "existing"
    return MacosBuildRequest(
        ref=str(run.get("head_branch") or ""),
        request_id=req_id,
        version=version,
        git_sha=git_sha,
    )


def verify_extracted_binary(
    bin_dir: Path,
    expected_sha: str,
    expected_version: str,
) -> dict[str, object]:
    exe = bin_dir / "wolf-shell"
    meta = bin_dir / "build.json"
    sums = bin_dir / "SHA256SUMS.txt"
    for path in (exe, meta):
        if not path.is_file():
            raise MacosActionsError(f"缺少 macOS 二进制产物文件: {path}")
    actual_exe = ios_actions._sha256_file(exe)
    actual_meta = ios_actions._sha256_file(meta)
    if sums.is_file():
        for filename, actual in (("wolf-shell", actual_exe), ("build.json", actual_meta)):
            expected = _sha256sums_lookup(sums, filename)
            if not expected or expected != actual:
                raise MacosActionsError(
                    f"SHA256SUMS.txt 校验失败: {filename} (expected={expected}, actual={actual})"
                )
    try:
        record = json.loads(meta.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise MacosActionsError(f"无法解析 build.json: {exc}") from None
    if not isinstance(record, dict):
        raise MacosActionsError("build.json 格式无效")
    expected_id = f"imouto/{expected_sha}/{expected_version}/"
    checks = {
        "schema": "imouto-macos-build-v1",
        "target": macos_bundle.TARGET,
        "minimum_macos": macos_bundle.MINIMUM,
        "git_sha": expected_sha,
        "version": expected_version,
        "build_id": expected_id,
        "executable_sha256": actual_exe,
    }
    mismatches = [k for k, v in checks.items() if record.get(k) != v]
    if mismatches:
        raise MacosActionsError(f"build.json 字段与本地预期不符: {', '.join(mismatches)}")
    try:
        macos_bundle.check_binary(exe, expected_id)
    except macos_bundle.Invalid as exc:
        raise MacosActionsError(f"Mach-O 校验失败: {exc}") from None
    log(
        f"wolf-shell Mach-O 校验通过: version={expected_version} sha={expected_sha[:12]} "
        f"host_macos={record.get('build_host_macos')} sdk={record.get('sdk_version')} "
        f"linker_signed={record.get('linker_signed')} ({exe.stat().st_size:,} B)"
    )
    return record


def pack_app_to_zip(app: Path, dest_zip: Path) -> None:
    """Stream an ``ImoutoLife.app`` tree into a zip preserving Unix modes."""
    if app.name != macos_bundle.APP:
        raise MacosActionsError(f"预期目录名为 {macos_bundle.APP}: {app.name}")
    errors: list[str] = []
    files, dirs = macos_bundle.inventory(app, errors)
    if errors:
        raise MacosActionsError("待打包 .app 存在不安全条目: " + "; ".join(errors))
    dest_zip.parent.mkdir(parents=True, exist_ok=True)
    tmp_zip = dest_zip.with_name(f".{dest_zip.name}.{os.getpid()}.tmp")
    all_dirs = sorted({""} | dirs)
    try:
        with zipfile.ZipFile(tmp_zip, "w", allowZip64=True) as archive:
            for rel_dir in all_dirs:
                arcname = f"{macos_bundle.APP}/{rel_dir.rstrip('/')}/" if rel_dir else f"{macos_bundle.APP}/"
                info = zipfile.ZipInfo(arcname, date_time=FIXED_ZIP_TIME)
                info.create_system = 3
                info.compress_type = zipfile.ZIP_STORED
                info.external_attr = ((stat.S_IFDIR | 0o755) << 16) | 0x10
                archive.writestr(info, b"")
            for rel_file in sorted(files):
                src = app / rel_file
                arcname = f"{macos_bundle.APP}/{rel_file}"
                mode = 0o755 if rel_file == macos_bundle.EXE else 0o644
                ext = Path(rel_file).suffix.lower()
                compress = zipfile.ZIP_STORED if ext in STORED_EXTENSIONS else zipfile.ZIP_DEFLATED
                info = zipfile.ZipInfo(arcname, date_time=FIXED_ZIP_TIME)
                info.create_system = 3
                info.compress_type = compress
                info.external_attr = (stat.S_IFREG | mode) << 16
                with src.open("rb") as handle, archive.open(info, "w") as out:
                    shutil.copyfileobj(handle, out, length=1024 * 1024)
        os.replace(tmp_zip, dest_zip)
    finally:
        if tmp_zip.exists():
            tmp_zip.unlink(missing_ok=True)


def verify_app_zip(dest_zip: Path) -> None:
    if not dest_zip.is_file():
        raise MacosActionsError(f"缺少输出 zip: {dest_zip}")
    exe_arc = f"{macos_bundle.APP}/{macos_bundle.EXE}"
    plist_arc = f"{macos_bundle.APP}/{macos_bundle.PLIST}"
    found_exe = False
    found_plist = False
    with zipfile.ZipFile(dest_zip, "r") as archive:
        bad = archive.testzip()
        if bad is not None:
            raise MacosActionsError(f"ZIP CRC 校验失败: {bad}")
        for info in archive.infolist():
            if info.create_system != 3:
                raise MacosActionsError(f"ZIP 条目缺少 Unix 属性: {info.filename}")
            if stat.S_ISLNK(info.external_attr >> 16):
                raise MacosActionsError(f"ZIP 中禁止符号链接: {info.filename}")
            if info.filename == exe_arc:
                mode = stat.S_IMODE(info.external_attr >> 16)
                if mode != 0o755:
                    raise MacosActionsError(f"可执行文件权限异常: {oct(mode)}")
                found_exe = True
            elif info.filename == plist_arc:
                found_plist = True
    if not (found_exe and found_plist):
        raise MacosActionsError("ZIP 缺少 Contents/MacOS/ImoutoLife 或 Contents/Info.plist")


def verify_final_dist(dist_dir: Path, version: str) -> None:
    zname = app_zip_name(version)
    expected_files = [zname, "build-info.json", "SHA256SUMS.txt"]
    sums = dist_dir / "SHA256SUMS.txt"
    for name in expected_files:
        if not (dist_dir / name).is_file():
            raise MacosActionsError(f"缺少最终输出文件: {dist_dir / name}")
    for name in expected_files[:2]:
        expected = _sha256sums_lookup(sums, name)
        actual = ios_actions._sha256_file(dist_dir / name)
        if not expected or expected != actual:
            raise MacosActionsError(
                f"最终输出 SHA-256 不匹配: {name} (expected={expected}, actual={actual})"
            )
        log(f"  OK {name} ({(dist_dir / name).stat().st_size:,} B, sha256={actual[:16]}…)")
    verify_app_zip(dist_dir / zname)


def fetch_binary_from_actions(
    *,
    repo: str,
    ref: str,
    version: str,
    git_sha: str,
    bin_dir: Path,
    run_id: int | None = None,
    reuse_latest: bool = False,
    timeout: float = 2700.0,
    no_rayburst: bool = False,
) -> Path:
    rayburst: ios_actions.RayBurstDownloader | None = None
    if not no_rayburst:
        try:
            cfg = ios_actions.resolve_rayburst_config(REPO_ROOT)
            if cfg.enabled:
                rayburst = ios_actions.RayBurstDownloader(cfg)
        except ios_actions.IosActionsError:
            rayburst = None

    client = resolve_client(repo, rayburst=rayburst)
    artifact_name = binary_artifact_name(version)
    request: MacosBuildRequest | None = None

    if run_id is not None:
        run = ios_actions.get_run(client, repo, run_id, workflow_file=WORKFLOW_FILE)
        if run.get("head_sha") != git_sha:
            raise MacosActionsError(
                f"run {run_id} 的 head_sha ({run.get('head_sha')}) 与当前 HEAD ({git_sha}) 不一致"
            )
        request = request_from_existing_run(run, version, git_sha)
        log(f"复用指定 Actions run #{run.get('run_number', run_id)} (id={run_id})")
    elif reuse_latest:
        existing = find_reusable_run(client, repo, git_sha, version)
        if existing is not None:
            run_id = int(existing["id"])
            request = request_from_existing_run(existing, version, git_sha)
            log(f"复用已有成功 run #{existing.get('run_number', run_id)} (id={run_id}, sha={git_sha[:12]})")

    if run_id is None:
        req_id = f"macos-{time.strftime('%Y%m%d%H%M%S', time.gmtime())}-{secrets.token_hex(4)}"
        request = MacosBuildRequest(ref=ref, request_id=req_id, version=version, git_sha=git_sha)
        run = dispatch_and_find_run(client, repo, request)
        run_id = int(run["id"])

    assert request is not None
    ios_actions.wait_for_run(
        client,
        repo,
        run_id,
        request=request,
        timeout=timeout,
        workflow_file=WORKFLOW_FILE,
    )
    artifact = find_artifact(client, repo, run_id, artifact_name)
    if artifact is None:
        raise MacosActionsError(f"run {run_id} 未找到未过期的 artifact: {artifact_name}")

    zip_path = WORK_OUT / f".{artifact_name}-{run_id}.zip"
    try:
        log(f"下载 macOS 二进制 artifact: {artifact_name}")
        ios_actions._download_artifact(client, repo, artifact, zip_path)
        ios_actions.extract_zip_safely(zip_path, bin_dir)
        exe_path = bin_dir / "wolf-shell"
        if os.name != "nt" and exe_path.is_file():
            exe_path.chmod(0o755)
    finally:
        if zip_path.exists():
            zip_path.unlink(missing_ok=True)
    return bin_dir


def run_release_audit(app_dir: Path) -> None:
    audit_script = REPO_ROOT / "tools" / "release_audit.py"
    proc = subprocess.run(
        [sys.executable, "-B", "-X", "utf8", str(audit_script), "--platform", "macos-shell", "--dist", str(app_dir)],
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout).strip()
        raise MacosActionsError(f"release_audit.py 失败:\n{detail}")
    log(proc.stdout.strip() or "RELEASE_AUDIT_OK")


def assemble_and_package(
    *,
    bin_dir: Path,
    build_meta: dict[str, object],
    data_root: Path,
    system_save: Path | None,
    out_dir: Path,
    version: str,
    build_number: str,
    git_sha: str,
) -> Path:
    identity = f"imouto/{git_sha}/{version}/"
    try:
        save, entries = macos_bundle.source_files(data_root, system_save)
    except macos_bundle.Invalid as exc:
        raise MacosActionsError(f"Data 校验失败: {exc}") from None

    WORK_OUT.mkdir(parents=True, exist_ok=True)
    stage_root = Path(tempfile.mkdtemp(prefix="macos-app-stage-", dir=WORK_OUT))
    try:
        app = stage_root / macos_bundle.APP
        log(f"离线组装 {macos_bundle.APP} ({len(entries)} 个 manifest 文件 + System.sav)…")
        try:
            macos_bundle.assemble(
                app,
                bin_dir / "wolf-shell",
                data_root,
                save,
                entries,
                version,
                build_number,
                identity,
            )
        except macos_bundle.Invalid as exc:
            raise MacosActionsError(f".app 组装或校验失败: {exc}") from None

        log("执行 release_audit.py --platform macos-shell…")
        run_release_audit(app)

        zname = app_zip_name(version)
        staged_zip = stage_root / zname
        log(f"打包 {zname}（保留 Unix 0755 执行权限）…")
        pack_app_to_zip(app, staged_zip)
        verify_app_zip(staged_zip)

        out_dir.mkdir(parents=True, exist_ok=True)
        final_zip = out_dir / zname
        shutil.copyfile(staged_zip, final_zip)

        info = {
            "schema": "imouto-macos-app-zip-v1",
            "format": "unsigned-app-zip",
            "dmg_created": False,
            "signing": "unsigned",
            "notarized": False,
            "version": version,
            "build_number": int(build_number),
            "git_sha": git_sha,
            "build_id": identity,
            "target": macos_bundle.TARGET,
            "minimum_macos": macos_bundle.MINIMUM,
            "archive": zname,
            "archive_sha256": ios_actions._sha256_file(final_zip),
            "archive_size": final_zip.stat().st_size,
            "executable_sha256": build_meta.get("executable_sha256"),
            "linker_signed": build_meta.get("linker_signed"),
            "build_host_macos": build_meta.get("build_host_macos"),
            "sdk_version": build_meta.get("sdk_version"),
            "data_file_count": len(entries) + 1,
            "system_save_sha256": macos_bundle.RETAIL_SYSTEM,
        }
        info_bytes = (json.dumps(info, indent=2, sort_keys=True) + "\n").encode("utf-8")
        info_path = out_dir / "build-info.json"
        info_path.write_bytes(info_bytes)

        sums_text = (
            f"{info['archive_sha256']}  {zname}\n"
            f"{ios_actions._sha256_file(info_path)}  build-info.json\n"
        )
        (out_dir / "SHA256SUMS.txt").write_text(sums_text, encoding="utf-8")
    finally:
        shutil.rmtree(stage_root, ignore_errors=True)

    verify_final_dist(out_dir, version)
    return out_dir / app_zip_name(version)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="tools/package-shell-macos-ci.sh",
        description="One-command macOS unsigned .app.zip build: GitHub Actions -> download -> local assemble.",
    )
    parser.add_argument("--version", help="version matching Cargo.toml (default: workspace version)")
    parser.add_argument("--build-number", help="CFBundleVersion (default: derived from version)")
    parser.add_argument("--repo", help="GitHub OWNER/REPO (default: origin remote)")
    parser.add_argument("--ref", help="Git branch/ref to dispatch (default: current branch)")
    parser.add_argument("--data-root", default=str(DEFAULT_DATA_ROOT), help="local retail Data directory")
    parser.add_argument("--system-save", help="optional pinned retail System.sav path")
    parser.add_argument("--out-root", default=str(DEFAULT_DIST_ROOT), help="output root directory")
    parser.add_argument("--bin-dir", help="skip Actions and package an existing wolf-shell + build.json directory")
    parser.add_argument("--run-id", type=int, help="wait/download from an existing macos-shell-build run id")
    parser.add_argument("--reuse-latest", action="store_true", help="reuse latest successful Actions run for HEAD")
    parser.add_argument("--timeout", type=float, default=2700.0, help="Actions wait timeout in seconds")
    parser.add_argument("--no-rayburst", action="store_true", help="disable local RayBurst acceleration")
    parser.add_argument("--skip-pack", action="store_true", help="only fetch & verify wolf-shell from Actions")
    parser.add_argument("--dry-run", action="store_true", help="validate local inputs and print the plan")
    return parser


def main(argv: list[str] | None = None) -> int:
    try:
        args = build_parser().parse_args(argv)
        if args.bin_dir and args.run_id is not None:
            raise MacosActionsError("--bin-dir 与 --run-id 不能同时指定")
        version = validate_version(args.version or ios_actions.workspace_version())
        build_number = args.build_number or default_build_number(version)
        if not macos_bundle.valid_number(build_number):
            raise MacosActionsError(f"无效 --build-number: {build_number!r}")
        git_sha = head_sha()
        ref = ios_actions.resolve_ref(args.ref)
        repo = ios_actions.parse_repo_slug(args.repo)
        data_root = Path(args.data_root).resolve()
        system_save = Path(args.system_save).resolve() if args.system_save else None
        out_dir = Path(args.out_root).resolve() / git_sha / version
        bin_dir = Path(args.bin_dir).resolve() if args.bin_dir else DEFAULT_BIN_ROOT / git_sha / version

        log(f"目标版本: {version} (build {build_number}), SHA: {git_sha[:12]}, 仓库: {repo}, 分支: {ref}")
        if not args.dry_run:
            check_clean_inputs()
        if not args.skip_pack:
            macos_bundle.source_files(data_root, system_save)
            log(f"Data 基线检查通过: {data_root}")

        if args.dry_run:
            log("[dry-run] 计划:")
            if args.bin_dir:
                log(f"  1. 复用本地二进制: {bin_dir}")
            else:
                mode = f"run-id={args.run_id}" if args.run_id else ("reuse-latest" if args.reuse_latest else "dispatch")
                log(f"  1. GitHub Actions ({WORKFLOW_FILE}, {mode}) -> {bin_dir}")
            if not args.skip_pack:
                log(f"  2. 离线组装 {macos_bundle.APP} + audit + 打包 {app_zip_name(version)} -> {out_dir}")
            return 0

        if not args.bin_dir:
            fetch_binary_from_actions(
                repo=repo,
                ref=ref,
                version=version,
                git_sha=git_sha,
                bin_dir=bin_dir,
                run_id=args.run_id,
                reuse_latest=args.reuse_latest,
                timeout=args.timeout,
                no_rayburst=args.no_rayburst,
            )

        build_meta = verify_extracted_binary(bin_dir, git_sha, version)
        if args.skip_pack:
            log(f"MACOS_BIN_OK {bin_dir / 'wolf-shell'}")
            return 0

        final_zip = assemble_and_package(
            bin_dir=bin_dir,
            build_meta=build_meta,
            data_root=data_root,
            system_save=system_save,
            out_dir=out_dir,
            version=version,
            build_number=build_number,
            git_sha=git_sha,
        )
        log(f"MACOS_APP_ZIP_OK {final_zip}")
        return 0
    except (MacosActionsError, ios_actions.IosActionsError, macos_bundle.Invalid) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
