#!/usr/bin/env python3
"""End-to-end Linux AppImage + tar.gz builder: Actions -> download -> Docker.

Orchestrates the full local Linux release-candidate flow with one command:
  1. Verify local prerequisites (clean HEAD on build inputs, retail Data, Docker,
     and GitHub Actions credentials).
  2. Reuse an existing successful ``linux-shell-build`` run for HEAD (when
     requested) or dispatch a fresh run and wait for completion.
  3. Download and verify ``ImoutoLife-<ver>-shell-linux-x86_64-bin`` (preferring
     local RayBurst when configured, falling back to built-in HTTP).
  4. Verify ``wolf-shell`` + ``build.json`` against ``SHA256SUMS.txt`` and HEAD.
  5. Build the minimal ``imouto-linux-packager`` Docker image if absent.
  6. Run the container with read-only mounts for the repo, ``work/Data`` and
     the binary directory to package and audit ``.AppImage`` + ``.tar.gz``.
  7. Verify all four final artifacts against ``SHA256SUMS.txt``.

No game data is uploaded to GitHub Actions or baked into the Docker image.
Only the Python standard library is used.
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
import subprocess
import sys
import time

if __package__:
    from . import ios_actions, linux_bundle
else:
    import ios_actions
    import linux_bundle


REPO_ROOT = Path(__file__).resolve().parents[2]
WORK_OUT = REPO_ROOT / "work" / "out"
DEFAULT_BIN_ROOT = WORK_OUT / "linux-bin"
DEFAULT_DIST_ROOT = WORK_OUT / "dist" / "linux-shell"
DEFAULT_DATA_ROOT = REPO_ROOT / "work" / "Data"
PACKAGER_DIR = Path(__file__).resolve().parent / "linux-packager"
DEFAULT_IMAGE = "imouto-linux-packager"
WORKFLOW_FILE = "linux-shell-build.yml"
SHA_RE = re.compile(r"^[0-9a-f]{40}$")
REQUEST_ID_RE = re.compile(r"^[0-9A-Za-z_-]{1,64}$")
IMAGE_RE = re.compile(r"^[a-z0-9][a-z0-9._:/-]{0,127}$")
HEX64_RE = re.compile(r"^[0-9a-fA-F]{64}$")


class LinuxActionsError(RuntimeError):
    """A user-facing end-to-end Linux packaging failure."""


def log(message: str) -> None:
    print(f"==> {message}", flush=True)


def binary_artifact_name(version: str) -> str:
    version = ios_actions.validate_version(version)
    return f"ImoutoLife-{version}-shell-linux-x86_64-bin"


def validate_version(value: str) -> str:
    version = value.strip()
    if not re.fullmatch(linux_bundle.VERSION, version):
        raise LinuxActionsError(f"无效版本号: {value!r}")
    return version


def validate_image_name(value: str) -> str:
    image = value.strip()
    if not IMAGE_RE.fullmatch(image):
        raise LinuxActionsError(f"无效 Docker 镜像名: {value!r}")
    return image


def head_sha() -> str:
    proc = ios_actions._run_git(["rev-parse", "--verify", "HEAD"])
    sha = proc.stdout.strip()
    if proc.returncode != 0 or not SHA_RE.fullmatch(sha):
        raise LinuxActionsError("无法读取完整 Git HEAD SHA")
    return sha


def check_clean_inputs() -> None:
    proc = ios_actions._run_git(
        ["status", "--porcelain", "--untracked-files=all", "--", *linux_bundle.INPUTS]
    )
    if proc.returncode != 0:
        raise LinuxActionsError(f"git status 检查失败: {proc.stderr.strip()}")
    if proc.stdout.strip():
        raise LinuxActionsError(
            "Linux 构建输入存在未提交改动，请先提交后再触发 Actions/打包：\n"
            + proc.stdout.strip()
        )


def check_data_root(data_root: Path) -> None:
    if not data_root.is_dir():
        raise LinuxActionsError(f"Data 目录不存在: {data_root}")
    if not (data_root / "BasicData" / "CommonEvent.dat").is_file():
        raise LinuxActionsError(f"Data 目录缺少 BasicData/CommonEvent.dat: {data_root}")
    save = data_root / linux_bundle.SAVE
    if save.is_file():
        actual = ios_actions._sha256_file(save)
        if actual != linux_bundle.RETAIL_SYSTEM:
            raise LinuxActionsError(
                f"Data 中 System.sav 不是零售基线 (sha256={actual[:16]}…)，请先恢复干净基线"
            )
    else:
        retail = WORK_OUT / "retail_saves" / "System.sav"
        if not retail.is_file() or ios_actions._sha256_file(retail) != linux_bundle.RETAIL_SYSTEM:
            raise LinuxActionsError(
                f"未找到零售 System.sav ({save} 或 {retail})"
            )


def _docker_env() -> dict[str, str]:
    env = os.environ.copy()
    # Prevent Git Bash on Windows from rewriting container paths like /src:ro.
    env["MSYS_NO_PATHCONV"] = "1"
    return env


def ensure_docker_daemon() -> str:
    docker = shutil.which("docker")
    if not docker:
        raise LinuxActionsError("未找到 docker 命令，请安装并启动 Docker Desktop")
    try:
        proc = subprocess.run(
            [docker, "info", "--format", "{{.ServerVersion}}"],
            capture_output=True,
            text=True,
            timeout=15,
            env=_docker_env(),
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise LinuxActionsError(f"无法连接 Docker: {exc}") from None
    version = proc.stdout.strip()
    if proc.returncode != 0 or not version:
        raise LinuxActionsError(
            "Docker 守护进程未启动；请先启动 Docker Desktop 后重试"
        )
    return version


def ensure_packager_image(
    image: str,
    *,
    rebuild: bool = False,
    appimagetool_sha256: str = "",
    runtime_sha256: str = "",
) -> None:
    for label, value in (
        ("--appimagetool-sha256", appimagetool_sha256),
        ("--runtime-sha256", runtime_sha256),
    ):
        if value and not HEX64_RE.fullmatch(value):
            raise LinuxActionsError(f"{label} 必须是 64 位十六进制 SHA-256")
    if not rebuild:
        probe = subprocess.run(
            ["docker", "image", "inspect", image],
            capture_output=True,
            text=True,
            timeout=15,
            env=_docker_env(),
            check=False,
        )
        if probe.returncode == 0:
            log(f"复用已有 Docker 镜像: {image}")
            return
    cmd = ["docker", "build", "-t", image]
    if appimagetool_sha256:
        cmd.extend(["--build-arg", f"APPIMAGETOOL_SHA256={appimagetool_sha256.lower()}"])
    if runtime_sha256:
        cmd.extend(["--build-arg", f"RUNTIME_SHA256={runtime_sha256.lower()}"])
    cmd.append(str(PACKAGER_DIR))
    log(f"构建极简打包镜像: {image}")
    proc = subprocess.run(cmd, env=_docker_env(), check=False)
    if proc.returncode != 0:
        raise LinuxActionsError(f"docker build 失败 (exit {proc.returncode})")


def run_packager_container(
    image: str,
    *,
    data_root: Path,
    bin_dir: Path,
    out_root: Path,
) -> None:
    out_root.mkdir(parents=True, exist_ok=True)
    cmd = [
        "docker", "run", "--rm",
        "-v", f"{REPO_ROOT.resolve()}:/src:ro",
        "-v", f"{data_root.resolve()}:/data:ro",
        "-v", f"{bin_dir.resolve()}:/bin-in:ro",
        "-v", f"{out_root.resolve()}:/out",
        image,
    ]
    log("在容器内执行 AppImage + tar.gz 封装与审计…")
    proc = subprocess.run(cmd, env=_docker_env(), check=False)
    if proc.returncode != 0:
        raise LinuxActionsError(f"容器打包失败 (exit {proc.returncode})")


@dataclass(frozen=True)
class LinuxBuildRequest:
    ref: str
    request_id: str
    version: str
    git_sha: str

    def __post_init__(self) -> None:
        if not REQUEST_ID_RE.fullmatch(self.request_id):
            raise LinuxActionsError(f"无效 request_id: {self.request_id!r}")
        if not SHA_RE.fullmatch(self.git_sha):
            raise LinuxActionsError(f"无效 git_sha: {self.git_sha!r}")
        validate_version(self.version)

    @property
    def title(self) -> str:
        return f"linux-shell-build {self.request_id} {self.version}"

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
            raise LinuxActionsError(
                f"run {run_id} 与本次 Linux 构建请求不符：{', '.join(different)}"
            )


def resolve_client(
    repo: str,
    rayburst: ios_actions.RayBurstDownloader | None = None,
) -> ios_actions.GitHubClient:
    candidates = ios_actions.candidate_auths()
    if not candidates:
        raise LinuxActionsError(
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
    raise LinuxActionsError(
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
    request: LinuxBuildRequest,
    *,
    wait_seconds: float = 90.0,
    poll_seconds: float = 3.0,
) -> dict[str, object]:
    previous = ios_actions._workflow_runs(client, repo, workflow_file=WORKFLOW_FILE)
    if any(run.get("display_title") == request.title for run in previous):
        raise LinuxActionsError("该请求已触发过，请使用 --run-id 续跑")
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
            raise LinuxActionsError(f"多个运行匹配请求 {request.request_id}，停止下载")
        if matches:
            run_id = matches[0].get("id")
            if type(run_id) is not int or run_id <= 0:
                raise LinuxActionsError("GitHub API 返回的 run id 无效")
            request.validate_run(matches[0], run_id)
            return matches[0]
        if time.monotonic() >= deadline:
            raise LinuxActionsError(
                f"已触发 workflow，但在 {wait_seconds:.0f}s 内未找到匹配运行: {request.title}"
            )
        time.sleep(poll_seconds)


def request_from_existing_run(run: dict[str, object], version: str, git_sha: str) -> LinuxBuildRequest:
    title = str(run.get("display_title") or "")
    parts = title.split()
    req_id = parts[1] if len(parts) == 3 and parts[0] == "linux-shell-build" else "existing"
    if not REQUEST_ID_RE.fullmatch(req_id):
        req_id = "existing"
    return LinuxBuildRequest(
        ref=str(run.get("head_branch") or ""),
        request_id=req_id,
        version=version,
        git_sha=git_sha,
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
            raise LinuxActionsError(f"SHA256SUMS.txt 格式无效: {line!r}")
        entry_name = match.group(2)
        if entry_name == filename:
            found.append(match.group(1).lower())
    if len(found) != 1:
        return None
    return found[0]


def verify_extracted_binary(bin_dir: Path, expected_sha: str, expected_version: str) -> dict[str, object]:
    exe = bin_dir / "wolf-shell"
    meta = bin_dir / "build.json"
    sums = bin_dir / "SHA256SUMS.txt"
    for path in (exe, meta):
        if not path.is_file():
            raise LinuxActionsError(f"缺少 Linux 二进制产物文件: {path}")
    actual_exe = ios_actions._sha256_file(exe)
    actual_meta = ios_actions._sha256_file(meta)
    if sums.is_file():
        for filename, actual in (("wolf-shell", actual_exe), ("build.json", actual_meta)):
            expected = _sha256sums_lookup(sums, filename)
            if not expected or expected != actual:
                raise LinuxActionsError(
                    f"SHA256SUMS.txt 校验失败: {filename} (expected={expected}, actual={actual})"
                )
    try:
        record = json.loads(meta.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise LinuxActionsError(f"无法解析 build.json: {exc}") from None
    if not isinstance(record, dict):
        raise LinuxActionsError("build.json 格式无效")
    expected_id = f"imouto/{expected_sha}/{expected_version}/"
    checks = {
        "schema": "imouto-linux-build-v1",
        "target": linux_bundle.TARGET,
        "git_sha": expected_sha,
        "version": expected_version,
        "build_id": expected_id,
        "executable_sha256": actual_exe,
    }
    mismatches = [k for k, v in checks.items() if record.get(k) != v]
    if mismatches:
        raise LinuxActionsError(
            f"build.json 字段与本地预期不符: {', '.join(mismatches)}"
        )
    log(
        f"wolf-shell 校验通过: version={expected_version} sha={expected_sha[:12]} "
        f"host_glibc={record.get('build_host_glibc')} req_glibc={record.get('glibc_required')} "
        f"({exe.stat().st_size:,} B)"
    )
    return record


def verify_final_dist(dist_dir: Path, version: str) -> None:
    stem = f"ImoutoLife-{version}-shell-linux-x86_64"
    expected_files = [f"{stem}.AppImage", f"{stem}.tar.gz", "package.json", "SHA256SUMS.txt"]
    sums = dist_dir / "SHA256SUMS.txt"
    for name in expected_files:
        path = dist_dir / name
        if not path.is_file():
            raise LinuxActionsError(f"缺少最终输出文件: {path}")
    for name in expected_files[:3]:
        expected = _sha256sums_lookup(sums, name)
        actual = ios_actions._sha256_file(dist_dir / name)
        if not expected or expected != actual:
            raise LinuxActionsError(
                f"最终输出 SHA-256 不匹配: {name} (expected={expected}, actual={actual})"
            )
        log(f"  OK {name} ({(dist_dir / name).stat().st_size:,} B, sha256={actual[:16]}…)")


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
    request: LinuxBuildRequest | None = None

    if run_id is not None:
        run = ios_actions.get_run(client, repo, run_id, workflow_file=WORKFLOW_FILE)
        if run.get("head_sha") != git_sha:
            raise LinuxActionsError(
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
        req_id = f"linux-{time.strftime('%Y%m%d%H%M%S', time.gmtime())}-{secrets.token_hex(4)}"
        request = LinuxBuildRequest(ref=ref, request_id=req_id, version=version, git_sha=git_sha)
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
        raise LinuxActionsError(f"run {run_id} 未找到未过期的 artifact: {artifact_name}")

    zip_path = WORK_OUT / f".{artifact_name}-{run_id}.zip"
    try:
        log(f"下载 Linux 二进制 artifact: {artifact_name}")
        ios_actions._download_artifact(client, repo, artifact, zip_path)
        ios_actions.extract_zip_safely(zip_path, bin_dir)
    finally:
        if zip_path.exists():
            zip_path.unlink(missing_ok=True)
    return bin_dir


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="tools/package-shell-linux-ci.sh",
        description="One-command Linux AppImage + tar.gz build: GitHub Actions -> download -> Docker.",
    )
    parser.add_argument("--version", help="version matching Cargo.toml (default: workspace version)")
    parser.add_argument("--repo", help="GitHub OWNER/REPO (default: origin remote)")
    parser.add_argument("--ref", help="Git branch/ref to dispatch (default: current branch)")
    parser.add_argument("--data-root", default=str(DEFAULT_DATA_ROOT), help="local retail Data directory")
    parser.add_argument("--out-root", default=str(DEFAULT_DIST_ROOT), help="output root directory")
    parser.add_argument("--bin-dir", help="skip Actions and package an existing wolf-shell + build.json directory")
    parser.add_argument("--run-id", type=int, help="wait/download from an existing linux-shell-build run id")
    parser.add_argument("--reuse-latest", action="store_true", help="reuse latest successful Actions run for HEAD")
    parser.add_argument("--timeout", type=float, default=2700.0, help="Actions wait timeout in seconds")
    parser.add_argument("--no-rayburst", action="store_true", help="disable local RayBurst acceleration")
    parser.add_argument("--image", default=DEFAULT_IMAGE, help="Docker packager image name")
    parser.add_argument("--rebuild-image", action="store_true", help="force docker build even if image exists")
    parser.add_argument("--appimagetool-sha256", default="", help="optional SHA-256 pin for appimagetool")
    parser.add_argument("--runtime-sha256", default="", help="optional SHA-256 pin for runtime-x86_64")
    parser.add_argument("--skip-docker", action="store_true", help="only fetch & verify wolf-shell from Actions")
    parser.add_argument("--dry-run", action="store_true", help="validate local inputs and print the plan")
    return parser


def main(argv: list[str] | None = None) -> int:
    try:
        args = build_parser().parse_args(argv)
        if args.bin_dir and args.run_id is not None:
            raise LinuxActionsError("--bin-dir 与 --run-id 不能同时指定")
        version = validate_version(args.version or ios_actions.workspace_version())
        git_sha = head_sha()
        ref = ios_actions.resolve_ref(args.ref)
        repo = ios_actions.parse_repo_slug(args.repo)
        image = validate_image_name(args.image)
        data_root = Path(args.data_root).expanduser().resolve()
        out_root = Path(args.out_root).expanduser().resolve()
        bin_dir = (
            Path(args.bin_dir).expanduser().resolve()
            if args.bin_dir
            else (DEFAULT_BIN_ROOT / git_sha / version).resolve()
        )
        dist_dir = out_root / git_sha / version

        if args.dry_run:
            check_data_root(data_root)
            print(f"PLAN repo={repo} ref={ref} sha={git_sha} version={version}")
            if args.bin_dir:
                print(f"  1. binary: local {bin_dir}")
            elif args.run_id is not None:
                print(f"  1. actions: reuse run_id={args.run_id} ({binary_artifact_name(version)})")
            elif args.reuse_latest:
                print(f"  1. actions: reuse latest success for {git_sha[:12]} or dispatch {WORKFLOW_FILE}")
            else:
                print(f"  1. actions: dispatch {WORKFLOW_FILE} -> download {binary_artifact_name(version)}")
            print(f"  2. verify: wolf-shell + build.json + SHA256SUMS.txt in {bin_dir}")
            if args.skip_docker:
                print("  3. docker: skipped (--skip-docker)")
            else:
                print(f"  3. docker: ensure image '{image}' -> package {data_root} -> {dist_dir}")
            return 0

        check_clean_inputs()
        if not args.skip_docker:
            check_data_root(data_root)
            docker_ver = ensure_docker_daemon()
            log(f"Docker daemon 就绪: {docker_ver}")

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

        verify_extracted_binary(bin_dir, git_sha, version)
        if args.skip_docker:
            log(f"LINUX_ACTIONS_BIN_OK {bin_dir}")
            return 0

        ensure_packager_image(
            image,
            rebuild=args.rebuild_image,
            appimagetool_sha256=args.appimagetool_sha256,
            runtime_sha256=args.runtime_sha256,
        )
        run_packager_container(
            image,
            data_root=data_root,
            bin_dir=bin_dir,
            out_root=out_root,
        )
        verify_final_dist(dist_dir, version)
        log(f"LINUX_CI_PACKAGE_OK {dist_dir}")
        return 0
    except (LinuxActionsError, ios_actions.IosActionsError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        print("error: interrupted", file=sys.stderr)
        return 130


if __name__ == "__main__":
    sys.exit(main())
