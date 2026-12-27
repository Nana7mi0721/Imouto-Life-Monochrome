#!/usr/bin/env python3
"""Fetch the iOS engine-only IPA and custom template from GitHub Actions.

The TUI never compiles iOS locally. This helper dispatches
``.github/workflows/ios-unsigned.yml`` (which builds the aggressive iOS
export template and the engine-only IPA on a macOS runner), waits for the
run to succeed, verifies and downloads both artifacts, and stores them under
``work/out/``. The caller then injects private Data with
``tools/inject-ios-data.sh``.

Artifact downloads prefer a local RayBurst instance when one is configured
(``work/out/rayburst.json`` or ``RAYBURST_*`` environment variables) and fall
back to the built-in HTTP downloader automatically.

Only the Python standard library is used, so ``gh``, ``jq`` and ``unzip``
are not required on Windows.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import http.client
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile
from dataclasses import dataclass
from pathlib import Path

import rayburst_downloader as _rayburst
from rayburst_downloader import (
    RAYBURST_CONFIG_REL,
    RAYBURST_DEFAULT_HOST,
    RAYBURST_DEFAULT_PORT,
    RAYBURST_DEFAULT_RPC_PORT,
    RAYBURST_LOOPBACK_HOSTS,
    RayBurstConfig,
    RayBurstError,
)

REPO_ROOT = Path(__file__).resolve().parents[2]
WORK_OUT = REPO_ROOT / "work" / "out"
DEFAULT_ENGINE_DIR = WORK_OUT / "ios-actions"
DEFAULT_TEMPLATE_DIR = WORK_OUT / "godot-template" / "out" / "4.7.2-aggressive" / "ios"
WORKFLOW_FILE = "ios-unsigned.yml"
IOS_SHELL_WORKFLOW_FILE = "ios-shell-unsigned.yml"
FLAVOR_GODOT = "godot"
FLAVOR_IOS_SHELL = "ios-shell"
API_ROOT = "https://api.github.com"
USER_AGENT = "ImoutoLife-PackageTUI/1.0"
TEMPLATE_META_FILE = "ios.template.json"
VERSION_RE = re.compile(r"^[0-9A-Za-z][0-9A-Za-z._+-]*$")
REPO_RE = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")
MAX_ARTIFACT_BYTES = 1024 * 1024 * 1024
MAX_EXTRACT_BYTES = 2 * 1024 * 1024 * 1024
MAX_ZIP_ENTRIES = 10_000
_DRIVE_RE = re.compile(r"^[A-Za-z]:")


for _stream in (sys.stdout, sys.stderr):
    try:
        _stream.reconfigure(encoding="utf-8", errors="replace", line_buffering=True)
    except (AttributeError, ValueError):
        pass


class IosActionsError(RuntimeError):
    """A user-facing iOS Actions failure."""


class ApiError(IosActionsError):
    def __init__(self, status: int, message: str) -> None:
        super().__init__(message)
        self.status = status


@dataclass(frozen=True)
class Auth:
    source: str
    header: str


def log(message: str) -> None:
    print(f"==> {message}", flush=True)


def _run_git(
    args: list[str],
    *,
    input_text: str | None = None,
    timeout: float = 15.0,
) -> subprocess.CompletedProcess[str]:
    env = os.environ.copy()
    env["GIT_TERMINAL_PROMPT"] = "0"
    env["GCM_INTERACTIVE"] = "never"
    try:
        return subprocess.run(
            ["git", "-C", str(REPO_ROOT), *args],
            input=input_text,
            text=True,
            capture_output=True,
            timeout=timeout,
            env=env,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise IosActionsError(f"git 执行失败: {exc}") from None


def workspace_version() -> str:
    cargo = REPO_ROOT / "Cargo.toml"
    try:
        lines = cargo.read_text(encoding="utf-8").splitlines()
    except OSError as exc:
        raise IosActionsError(f"无法读取 {cargo}: {exc}") from None
    in_package = False
    for raw in lines:
        line = raw.strip()
        if line.startswith("["):
            in_package = line == "[workspace.package]"
            continue
        if in_package:
            match = re.fullmatch(r'version\s*=\s*"([^"]+)"', line)
            if match:
                return match.group(1)
    raise IosActionsError(f"[workspace.package].version 缺失: {cargo}")


def validate_version(value: str) -> str:
    version = value.strip()
    if not version or ".." in version or not VERSION_RE.fullmatch(version):
        raise IosActionsError(
            f"无效版本号: {value!r}（期望 ^[0-9A-Za-z][0-9A-Za-z._+-]*$ 且不含 '..'）"
        )
    return version


def normalize_flavor(value: str | None = FLAVOR_GODOT) -> str:
    flavor = (value or FLAVOR_GODOT).strip()
    if flavor not in (FLAVOR_GODOT, FLAVOR_IOS_SHELL):
        raise IosActionsError(
            f"无效 iOS flavor: {value!r}（期望 {FLAVOR_GODOT} 或 {FLAVOR_IOS_SHELL}）"
        )
    return flavor


def workflow_file_for_flavor(flavor: str = FLAVOR_GODOT) -> str:
    normalized = normalize_flavor(flavor)
    return IOS_SHELL_WORKFLOW_FILE if normalized == FLAVOR_IOS_SHELL else WORKFLOW_FILE


def engine_artifact_name(version: str, flavor: str = FLAVOR_GODOT) -> str:
    normalized = normalize_flavor(flavor)
    version = validate_version(version)
    if normalized == FLAVOR_IOS_SHELL:
        return f"ImoutoLife-{version}-shell-ios-arm64-unsigned"
    return f"ImoutoLife-{version}-ios-arm64-unsigned"


def parse_repo_slug(value: str | None = None) -> str:
    raw = (value or os.environ.get("GITHUB_REPOSITORY") or "").strip()
    if not raw:
        proc = _run_git(["remote", "get-url", "origin"])
        if proc.returncode != 0 or not proc.stdout.strip():
            raise IosActionsError(
                "无法解析 GitHub 仓库；请传入 --repo OWNER/REPO 或配置 origin remote"
            )
        raw = proc.stdout.strip()
    if REPO_RE.fullmatch(raw):
        return raw
    match = re.match(
        r"^(?:https?://(?:[^@/\s]+@)?|ssh://git@|git@)github\.com[:/]"
        r"([^/\s]+)/([^/\s]+?)(?:\.git)?/?$",
        raw,
        re.IGNORECASE,
    )
    if match:
        slug = f"{match.group(1)}/{match.group(2)}"
        if REPO_RE.fullmatch(slug):
            return slug
    raise IosActionsError(
        f"origin 不是可识别的 GitHub 仓库 URL：{raw!r}；请传入 --repo OWNER/REPO"
    )


def current_branch() -> str:
    proc = _run_git(["rev-parse", "--abbrev-ref", "HEAD"])
    branch = proc.stdout.strip()
    if proc.returncode == 0 and branch and branch != "HEAD":
        return branch
    return "master"


def resolve_ref(value: str | None) -> str:
    ref = (value or "").strip() or current_branch()
    if (
        ref.startswith("-")
        or ref.startswith("/")
        or ref.endswith("/")
        or ".." in ref
        or any(ch.isspace() for ch in ref)
    ):
        raise IosActionsError(f"无效 Git ref: {ref!r}")
    return ref


def _gh_token() -> str | None:
    gh = shutil.which("gh")
    if not gh:
        return None
    try:
        proc = subprocess.run(
            [gh, "auth", "token"],
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    token = proc.stdout.strip()
    return token if proc.returncode == 0 and token else None


def _git_credential_auth() -> Auth | None:
    proc = _run_git(
        ["credential", "fill"],
        input_text="protocol=https\nhost=github.com\n\n",
        timeout=15,
    )
    if proc.returncode != 0:
        return None
    fields: dict[str, str] = {}
    for line in proc.stdout.splitlines():
        if "=" in line:
            key, value = line.split("=", 1)
            fields[key] = value
    password = fields.get("password", "")
    if not password:
        return None
    username = fields.get("username", "")
    if username:
        token = base64.b64encode(f"{username}:{password}".encode("utf-8")).decode("ascii")
        return Auth("git-credential", f"Basic {token}")
    return Auth("git-credential", f"Bearer {password}")


def candidate_auths() -> list[Auth]:
    candidates: list[Auth] = []
    for name in ("GH_TOKEN", "GITHUB_TOKEN"):
        token = os.environ.get(name, "").strip()
        if token:
            candidates.append(Auth(name, f"Bearer {token}"))
    token_file = WORK_OUT / "github_token.txt"
    if token_file.is_file():
        try:
            token = token_file.read_text(encoding="utf-8", errors="replace").strip()
        except OSError:
            token = ""
        if token:
            candidates.append(Auth("work/out/github_token.txt", f"Bearer {token}"))
    gh_token = _gh_token()
    if gh_token:
        candidates.append(Auth("gh auth token", f"Bearer {gh_token}"))
    git_auth = _git_credential_auth()
    if git_auth is not None:
        candidates.append(git_auth)
    unique: list[Auth] = []
    seen: set[str] = set()
    for auth in candidates:
        key = hashlib.sha256(auth.header.encode("utf-8")).hexdigest()
        if key not in seen:
            seen.add(key)
            unique.append(auth)
    return unique


def available_auth_sources() -> list[str]:
    return [auth.source for auth in candidate_auths()]


def _ensure_under_work_out(path: Path) -> Path:
    resolved = path.expanduser().resolve()
    root = WORK_OUT.resolve()
    if resolved == root or root not in resolved.parents:
        raise IosActionsError(f"拒绝写入 work/out 之外的路径: {resolved}")
    return resolved


def _atomic_move(source: Path, destination: Path) -> None:
    destination.parent.mkdir(parents=True, exist_ok=True)
    temp = destination.with_name(
        f".{destination.name}.tmp-{os.getpid()}-{time.time_ns()}"
    )
    try:
        shutil.copyfile(source, temp)
        os.replace(temp, destination)
    finally:
        if temp.exists():
            temp.unlink(missing_ok=True)


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


class RayBurstDownloader(_rayburst.RayBurstDownloader):
    """Thin compatibility subclass raising ``IosActionsError`` on failure."""

    def __init__(self, cfg: RayBurstConfig) -> None:
        super().__init__(cfg, error_cls=IosActionsError, log_fn=log)


def resolve_rayburst_config(
    repo_root: Path | None = None,
    *,
    explicit_secret: str = "",
    explicit_port: int | None = None,
    explicit_rpc_secret: str = "",
    explicit_rpc_port: int | None = None,
    explicit_dir: str = "",
    disable: bool = False,
) -> RayBurstConfig:
    try:
        return _rayburst.resolve_rayburst_config(
            REPO_ROOT if repo_root is None else repo_root,
            explicit_secret=explicit_secret,
            explicit_port=explicit_port,
            explicit_rpc_secret=explicit_rpc_secret,
            explicit_rpc_port=explicit_rpc_port,
            explicit_dir=explicit_dir,
            disable=disable,
        )
    except RayBurstError as exc:
        raise IosActionsError(str(exc)) from None


def save_local_rayburst_config(
    repo_root: Path,
    *,
    secret: str = "",
    rpc_secret: str = "",
    port: int = RAYBURST_DEFAULT_PORT,
    rpc_port: int = RAYBURST_DEFAULT_RPC_PORT,
    download_dir: str = "",
    enabled: bool = True,
) -> Path:
    try:
        return _rayburst.save_local_rayburst_config(
            repo_root,
            secret=secret,
            rpc_secret=rpc_secret,
            port=port,
            rpc_port=rpc_port,
            download_dir=download_dir,
            enabled=enabled,
        )
    except RayBurstError as exc:
        raise IosActionsError(str(exc)) from None


def inspect_rayburst(
    repo_root: Path | None = None, *, probe: bool = True
) -> dict[str, object]:
    return _rayburst.inspect_rayburst(
        REPO_ROOT if repo_root is None else repo_root,
        probe=probe,
        downloader_cls=RayBurstDownloader,
    )


class _AuthStrippingRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Never forward the GitHub Authorization header to the artifact CDN."""

    def redirect_request(
        self,
        req: urllib.request.Request,
        fp: object,
        code: int,
        msg: str,
        headers: object,
        newurl: str,
    ) -> urllib.request.Request | None:
        new_request = super().redirect_request(req, fp, code, msg, headers, newurl)
        if new_request is None:
            return None
        old_host = urllib.parse.urlsplit(req.full_url).netloc.lower()
        new_host = urllib.parse.urlsplit(newurl).netloc.lower()
        if old_host != new_host:
            new_request.remove_header("Authorization")
            new_request.remove_header("authorization")
        return new_request


class _CaptureRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Capture the first redirect Location without following or downloading the body."""

    def __init__(self) -> None:
        self.redirect_url: str | None = None

    def redirect_request(
        self,
        req: urllib.request.Request,
        fp: object,
        code: int,
        msg: str,
        headers: object,
        newurl: str,
    ) -> urllib.request.Request | None:
        self.redirect_url = newurl
        return None


class GitHubClient:
    def __init__(
        self,
        repo: str,
        auth: Auth,
        rayburst: RayBurstDownloader | None = None,
    ) -> None:
        self.repo = repo
        self.auth = auth
        self.rayburst = rayburst
        self._rayburst_probe: tuple[bool, str] | None = None

    def _headers(self) -> dict[str, str]:
        return {
            "Authorization": self.auth.header,
            "Accept": "application/vnd.github+json",
            "X-GitHub-Api-Version": "2022-11-28",
            "User-Agent": USER_AGENT,
        }

    def request_json(
        self,
        method: str,
        path: str,
        payload: object | None = None,
        *,
        timeout: float = 30.0,
    ) -> object:
        url = path if path.startswith("http") else API_ROOT + path
        data = None
        headers = self._headers()
        if payload is not None:
            data = json.dumps(payload, ensure_ascii=False).encode("utf-8")
            headers["Content-Type"] = "application/json"
        request = urllib.request.Request(url, data=data, headers=headers, method=method)
        last_error: IosActionsError | None = None
        for attempt in range(3):
            try:
                with urllib.request.urlopen(request, timeout=timeout) as response:
                    raw = response.read()
                if not raw:
                    return None
                return json.loads(raw.decode("utf-8"))
            except urllib.error.HTTPError as exc:
                raw = exc.read().decode("utf-8", "replace")
                message = raw[:300]
                try:
                    parsed = json.loads(raw)
                    if isinstance(parsed, dict) and parsed.get("message"):
                        message = str(parsed["message"])
                except ValueError:
                    pass
                error = ApiError(
                    exc.code,
                    f"GitHub API {method} {path} 失败: HTTP {exc.code} {message}",
                )
                if exc.code in (401, 403, 404, 422):
                    raise error from None
                last_error = error
            except urllib.error.URLError as exc:
                last_error = IosActionsError(f"GitHub API 网络错误: {exc.reason}")
            if attempt < 2:
                time.sleep(1.5 * (attempt + 1))
        raise last_error or IosActionsError("GitHub API 请求失败")

    def resolve_redirect_url(self, url: str, timeout: float = 30.0) -> str:
        """Resolve the authenticated artifact URL to its pre-signed CDN URL."""
        handler = _CaptureRedirectHandler()
        opener = urllib.request.build_opener(handler)
        request = urllib.request.Request(url, headers=self._headers(), method="GET")

        def require_https(resolved: str) -> str:
            scheme = urllib.parse.urlsplit(resolved).scheme.lower()
            if scheme != "https":
                raise IosActionsError(
                    f"artifact 重定向必须使用 https://，实际为 {resolved!r}"
                )
            return resolved

        try:
            with opener.open(request, timeout=timeout) as response:
                resolved = handler.redirect_url or response.geturl() or url
                return require_https(resolved)
        except urllib.error.HTTPError as exc:
            location = handler.redirect_url or (
                exc.headers.get("Location") if exc.headers else None
            )
            if exc.code in (301, 302, 303, 307, 308) and location:
                exc.close()
                return require_https(urllib.parse.urljoin(url, location))
            message = exc.read().decode("utf-8", "replace")[:300]
            exc.close()
            raise ApiError(
                exc.code, f"解析 artifact 下载重定向失败: HTTP {exc.code} {message}"
            ) from None
        except (urllib.error.URLError, TimeoutError) as exc:
            reason = getattr(exc, "reason", exc)
            raise IosActionsError(
                f"解析 artifact 重定向网络错误: {reason}"
            ) from None

    def download(
        self,
        url: str,
        destination: Path,
        *,
        max_bytes: int = MAX_ARTIFACT_BYTES,
        timeout: float = 180.0,
    ) -> None:
        if not url.startswith("http"):
            url = API_ROOT + url
        destination = Path(destination)
        destination.parent.mkdir(parents=True, exist_ok=True)
        if self.rayburst is not None and self.rayburst.cfg.has_credentials:
            if self._rayburst_probe is None:
                self._rayburst_probe = self.rayburst.probe_available()
            reachable, detail = self._rayburst_probe
            if reachable:
                try:
                    direct_url = self.resolve_redirect_url(url)
                    log(f"RayBurst 可用（{detail}），优先下载: {destination.name}")
                    if self.rayburst.download_to(
                        direct_url, destination, destination.name
                    ):
                        size = destination.stat().st_size
                        if size > max_bytes:
                            destination.unlink(missing_ok=True)
                            raise IosActionsError(
                                f"artifact 超过大小上限: {size} > {max_bytes}"
                            )
                        return
                except (IosActionsError, RayBurstError) as exc:
                    safe_exc = _rayburst._sanitize_error_detail(
                        exc,
                        (self.rayburst.cfg.secret, self.rayburst.cfg.rpc_secret),
                    )
                    print(
                        f"WARNING: RayBurst 下载失败（{safe_exc}），回退内置 HTTP 下载。",
                        file=sys.stderr,
                        flush=True,
                    )
            else:
                log(f"RayBurst 当前不可用（{detail}），使用内置 HTTP 下载")
        opener = urllib.request.build_opener(_AuthStrippingRedirectHandler)
        last_error: IosActionsError | None = None
        for attempt in range(3):
            part = destination.with_name(
                f".{destination.name}.part-{os.getpid()}-{attempt}"
            )
            request = urllib.request.Request(url, headers=self._headers())
            total = 0
            try:
                with opener.open(request, timeout=timeout) as response, part.open(
                    "wb"
                ) as handle:
                    while True:
                        chunk = response.read(1024 * 1024)
                        if not chunk:
                            break
                        total += len(chunk)
                        if total > max_bytes:
                            raise IosActionsError(
                                f"artifact 下载超过上限 {max_bytes} 字节: {destination.name}"
                            )
                        handle.write(chunk)
                os.replace(part, destination)
                return
            except urllib.error.HTTPError as exc:
                message = exc.read().decode("utf-8", "replace")[:300]
                error = ApiError(
                    exc.code, f"下载 artifact 失败: HTTP {exc.code} {message}"
                )
                if exc.code in (401, 403, 404, 422):
                    raise error from None
                last_error = error
            except urllib.error.URLError as exc:
                last_error = IosActionsError(f"下载 artifact 网络错误: {exc.reason}")
            except (
                http.client.IncompleteRead,
                http.client.RemoteDisconnected,
                ConnectionResetError,
                TimeoutError,
            ) as exc:
                last_error = IosActionsError(f"下载 artifact 传输中断: {exc}")
            finally:
                if part.exists():
                    part.unlink(missing_ok=True)
            if attempt < 2:
                time.sleep(1.5 * (attempt + 1))
        raise last_error or IosActionsError("下载 artifact 失败")


def resolve_client(
    repo: str,
    rayburst: RayBurstDownloader | None = None,
    *,
    flavor: str = FLAVOR_GODOT,
) -> GitHubClient:
    workflow_file = workflow_file_for_flavor(flavor)
    candidates = candidate_auths()
    if not candidates:
        raise IosActionsError(
            "未找到 GitHub 凭据；请设置 GH_TOKEN（需 Actions 写权限）或配置 Git Credential Manager"
        )
    failures: list[str] = []
    for auth in candidates:
        client = GitHubClient(repo, auth, rayburst=rayburst)
        try:
            client.request_json(
                "GET",
                f"/repos/{repo}/actions/workflows/{workflow_file}",
                timeout=20.0,
            )
            return client
        except ApiError as exc:
            failures.append(f"{auth.source}: HTTP {exc.status}")
        except IosActionsError as exc:
            failures.append(f"{auth.source}: {exc}")
    raise IosActionsError(
        "GitHub Actions 认证/权限检查失败（需要 Actions: read/write 或 repo+workflow scope）："
        + "; ".join(failures)
    )


def _workflow_runs(
    client: GitHubClient, repo: str, workflow_file: str = WORKFLOW_FILE
) -> list[dict[str, object]]:
    result = client.request_json(
        "GET",
        f"/repos/{repo}/actions/workflows/{workflow_file}/runs"
        "?event=workflow_dispatch&per_page=50",
    )
    if not isinstance(result, dict):
        return []
    runs = result.get("workflow_runs")
    return [run for run in runs if isinstance(run, dict)] if isinstance(runs, list) else []


def dispatch_and_find_run(
    client: GitHubClient,
    repo: str,
    ref: str,
    version: str,
    request_id: str,
    *,
    wait_seconds: float = 90.0,
    poll_seconds: float = 3.0,
    workflow_file: str = WORKFLOW_FILE,
) -> dict[str, object]:
    known = {run.get("id") for run in _workflow_runs(client, repo, workflow_file)}
    client.request_json(
        "POST",
        f"/repos/{repo}/actions/workflows/{workflow_file}/dispatches",
        {"ref": ref, "inputs": {"version": version, "request_id": request_id}},
    )
    log(f"已触发 {workflow_file} (ref={ref}, version={version}, request={request_id})")
    started = time.monotonic()
    deadline = time.monotonic() + wait_seconds
    while True:
        runs = _workflow_runs(client, repo, workflow_file)
        fresh = [run for run in runs if run.get("id") not in known]
        by_request = [
            run
            for run in fresh
            if request_id in str(run.get("display_title") or "")
        ]
        if by_request:
            return max(by_request, key=lambda run: int(run.get("id") or 0))
        by_branch = [
            run
            for run in fresh
            if run.get("head_branch") in (None, ref)
            and run.get("event") in (None, "workflow_dispatch")
        ]
        # run-name carries request_id; only fall back to branch matching after a
        # grace period so a concurrent dispatch cannot be mistaken for ours.
        if by_branch and time.monotonic() - started >= 20.0:
            return max(by_branch, key=lambda run: int(run.get("id") or 0))
        if time.monotonic() >= deadline:
            raise IosActionsError(
                f"已触发 workflow，但在 {wait_seconds:.0f}s 内未发现新 run；请检查 GitHub Actions 页面"
            )
        time.sleep(poll_seconds)


def get_run(
    client: GitHubClient,
    repo: str,
    run_id: int,
    workflow_file: str = WORKFLOW_FILE,
) -> dict[str, object]:
    run = client.request_json("GET", f"/repos/{repo}/actions/runs/{run_id}")
    if not isinstance(run, dict):
        raise IosActionsError(f"无法读取 Actions run {run_id}")
    path = str(run.get("path") or "")
    if path and not path.endswith("/" + workflow_file) and path != workflow_file:
        raise IosActionsError(
            f"run {run_id} 不是 {workflow_file}（path={path}），拒绝处理"
        )
    return run


def wait_for_run(
    client: GitHubClient,
    repo: str,
    run_id: int,
    *,
    timeout: float = 7200.0,
    poll_seconds: float = 15.0,
    workflow_file: str = WORKFLOW_FILE,
) -> dict[str, object]:
    started = time.monotonic()
    last_status = ""
    last_heartbeat = started
    while True:
        run = get_run(client, repo, run_id, workflow_file)
        status = str(run.get("status") or "unknown")
        conclusion = run.get("conclusion")
        url = str(run.get("html_url") or "")
        number = run.get("run_number", run_id)
        if status != last_status:
            log(f"Actions run #{number} status={status} {url}")
            last_status = status
            last_heartbeat = time.monotonic()
        if status == "completed":
            if conclusion != "success":
                details = _failed_steps(client, repo, run_id)
                suffix = f"；失败步骤: {'; '.join(details)}" if details else ""
                raise IosActionsError(
                    f"Actions run #{number} 失败 (conclusion={conclusion}){suffix} {url}"
                )
            log(f"Actions run #{number} 成功 {url}")
            return run
        now = time.monotonic()
        if now - started > timeout:
            raise IosActionsError(
                f"等待 Actions run #{number} 超时 ({timeout:.0f}s) {url}"
            )
        if now - last_heartbeat >= 60.0:
            log(f"仍在等待 Actions run #{number} (status={status}) {url}")
            last_heartbeat = now
        time.sleep(poll_seconds)


def _failed_steps(client: GitHubClient, repo: str, run_id: int) -> list[str]:
    try:
        result = client.request_json(
            "GET", f"/repos/{repo}/actions/runs/{run_id}/jobs?per_page=20"
        )
    except IosActionsError:
        return []
    details: list[str] = []
    if not isinstance(result, dict):
        return details
    jobs = result.get("jobs")
    if not isinstance(jobs, list):
        return details
    for job in jobs:
        if not isinstance(job, dict):
            continue
        steps = job.get("steps")
        if not isinstance(steps, list):
            continue
        for step in steps:
            if not isinstance(step, dict):
                continue
            conclusion = step.get("conclusion")
            if conclusion not in (None, "success", "skipped"):
                details.append(
                    f"{job.get('name')} / {step.get('name')}: {conclusion}"
                )
    return details


def _safe_zip_parts(name: str) -> tuple[str, ...]:
    if not name or "\\" in name or name.startswith("/") or _DRIVE_RE.match(name):
        raise IosActionsError(f"拒绝不安全的 ZIP 路径: {name!r}")
    parts = tuple(part for part in name.split("/") if part not in ("", "."))
    if not parts or any(part == ".." for part in parts):
        raise IosActionsError(f"拒绝不安全的 ZIP 路径: {name!r}")
    return parts


def extract_zip_safely(zip_path: Path, destination: Path) -> None:
    destination = _ensure_under_work_out(destination)
    temp = destination.with_name(
        f".{destination.name}.tmp-{os.getpid()}-{time.time_ns()}"
    )
    if temp.exists():
        shutil.rmtree(temp)
    try:
        with zipfile.ZipFile(zip_path) as archive:
            infos = archive.infolist()
            if len(infos) > MAX_ZIP_ENTRIES:
                raise IosActionsError(
                    f"ZIP 条目过多 ({len(infos)} > {MAX_ZIP_ENTRIES}): {zip_path.name}"
                )
            declared_total = sum(max(0, info.file_size) for info in infos)
            if declared_total > MAX_EXTRACT_BYTES:
                raise IosActionsError(
                    f"ZIP 解压后超过上限 {MAX_EXTRACT_BYTES} 字节: {zip_path.name}"
                )
            temp.mkdir(parents=True, exist_ok=False)
            written = 0
            seen_files: set[tuple[str, ...]] = set()
            for info in infos:
                parts = _safe_zip_parts(info.filename)
                mode = (info.external_attr >> 16) & 0xFFFF
                if (mode & 0o170000) == 0o120000:
                    raise IosActionsError(f"拒绝 ZIP 符号链接条目: {info.filename!r}")
                target = temp.joinpath(*parts)
                if info.is_dir():
                    target.mkdir(parents=True, exist_ok=True)
                    continue
                if parts in seen_files:
                    raise IosActionsError(f"ZIP 包含重复条目: {info.filename!r}")
                seen_files.add(parts)
                target.parent.mkdir(parents=True, exist_ok=True)
                with archive.open(info) as source, target.open("wb") as sink:
                    while True:
                        chunk = source.read(1024 * 1024)
                        if not chunk:
                            break
                        written += len(chunk)
                        if written > MAX_EXTRACT_BYTES:
                            raise IosActionsError(
                                f"ZIP 实际解压超过上限 {MAX_EXTRACT_BYTES} 字节: {zip_path.name}"
                            )
                        sink.write(chunk)
        if destination.exists():
            shutil.rmtree(destination)
        os.replace(temp, destination)
    finally:
        if temp.exists():
            shutil.rmtree(temp, ignore_errors=True)


def verify_file_digest(
    path: Path, digest: str | None, *, allow_missing: bool = False
) -> None:
    if not digest or not digest.strip():
        if allow_missing:
            return
        raise IosActionsError(f"artifact 缺少 SHA-256 digest: {path.name}")
    if not digest.startswith("sha256:"):
        raise IosActionsError(f"不支持的 artifact digest: {digest!r}")
    expected = digest.split(":", 1)[1].lower()
    actual = _sha256_file(path)
    if actual != expected:
        raise IosActionsError(
            f"artifact SHA-256 不匹配: {path.name} expected={expected} actual={actual}"
        )
    log(f"artifact digest 校验通过: {path.name} ({actual[:16]}…)")


def _sha256sums_expected(sums_path: Path, filename: str) -> str | None:
    if not sums_path.is_file():
        return None
    for raw in sums_path.read_text(encoding="utf-8-sig", errors="replace").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        match = re.match(r"^([0-9a-fA-F]{64}) [ *](.+)$", line)
        if not match:
            continue
        expected, name = match.groups()
        if Path(name.strip()).name == filename:
            return expected.lower()
    return None


def _checksum_file_expected(checksum_path: Path, filename: str) -> str | None:
    expected = _sha256sums_expected(checksum_path, filename)
    if expected is not None:
        return expected
    if not checksum_path.is_file():
        return None
    text = checksum_path.read_text(encoding="utf-8-sig", errors="replace").strip()
    if re.fullmatch(r"[0-9a-fA-F]{64}", text):
        return text.lower()
    return None


def is_full_ipa(path: Path) -> bool:
    try:
        with zipfile.ZipFile(path) as archive:
            for name in archive.namelist():
                if re.match(r"^Payload/[^/]+\.app/Data(?:/|$)", name):
                    return True
    except (OSError, zipfile.BadZipFile):
        return False
    return False


def validate_engine_ipa(path: Path, version: str) -> None:
    if not path.is_file():
        raise IosActionsError(f"engine-only IPA 不存在: {path}")
    try:
        with zipfile.ZipFile(path) as archive:
            names = archive.namelist()
            bad = archive.testzip()
    except (OSError, zipfile.BadZipFile) as exc:
        raise IosActionsError(f"engine-only IPA 不是有效 ZIP: {path} ({exc})") from None
    if bad is not None:
        raise IosActionsError(f"engine-only IPA CRC 校验失败: {bad}")
    if not any(re.match(r"^Payload/[^/]+\.app/", name) for name in names):
        raise IosActionsError(f"engine-only IPA 缺少 Payload/*.app: {path}")
    if any(re.match(r"^Payload/[^/]+\.app/Data(?:/|$)", name) for name in names):
        raise IosActionsError(
            f"artifact 已包含 Data，不是 engine-only IPA: {path.name} (version={version})"
        )


def validate_template_zip(path: Path) -> None:
    if not path.is_file():
        raise IosActionsError(f"iOS 定制模板不存在: {path}")
    required = (
        "godot_apple_embedded.xcodeproj/project.pbxproj",
        "godot_apple_embedded/export_options.plist",
        "libgodot.ios.release.xcframework/Info.plist",
        "libgodot.ios.release.xcframework/ios-arm64/libgodot.a",
    )
    try:
        with zipfile.ZipFile(path) as archive:
            names = set(archive.namelist())
    except (OSError, zipfile.BadZipFile) as exc:
        raise IosActionsError(f"iOS 定制模板不是有效 ZIP: {path} ({exc})") from None
    missing = [name for name in required if name not in names]
    if missing:
        raise IosActionsError(
            f"iOS 定制模板缺少必需文件: {path.name}: {', '.join(missing)}"
        )


def _template_artifact_hash(artifact_name: str, version: str) -> str | None:
    prefix = f"ImoutoLife-{version}-ios-template-"
    if not artifact_name.startswith(prefix):
        return None
    suffix = artifact_name[len(prefix) :].strip()
    if re.fullmatch(r"[0-9a-fA-F]{8,64}", suffix):
        return suffix.lower()
    return None


def local_template_cache_matches(
    template_dir: Path, template_hash: str | None
) -> Path | None:
    if not template_hash:
        return None
    meta_path = template_dir / TEMPLATE_META_FILE
    if not meta_path.is_file():
        return None
    try:
        meta = json.loads(meta_path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if not isinstance(meta, dict) or meta.get("template_hash") != template_hash:
        return None
    zip_path = template_dir / "ios.zip"
    sums_path = template_dir / "ios.zip.sha256"
    if not zip_path.is_file() or not sums_path.is_file():
        return None
    expected = _checksum_file_expected(sums_path, "ios.zip")
    if not expected or expected != _sha256_file(zip_path):
        return None
    try:
        validate_template_zip(zip_path)
    except IosActionsError:
        return None
    return zip_path


def _write_template_meta(template_dir: Path, payload: dict[str, object]) -> None:
    meta_path = template_dir / TEMPLATE_META_FILE
    temp = meta_path.with_name(
        f".{meta_path.name}.tmp-{os.getpid()}-{time.time_ns()}"
    )
    try:
        temp.write_text(
            json.dumps(payload, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
        os.replace(temp, meta_path)
    finally:
        if temp.exists():
            temp.unlink(missing_ok=True)


def _download_artifact(
    client: GitHubClient,
    repo: str,
    artifact: dict[str, object],
    destination: Path,
) -> Path:
    url = str(
        artifact.get("archive_download_url")
        or f"{API_ROOT}/repos/{repo}/actions/artifacts/{artifact.get('id')}/zip"
    )
    destination = _ensure_under_work_out(destination)
    client.download(url, destination)
    verify_file_digest(destination, artifact.get("digest") if isinstance(artifact.get("digest"), str) else None)
    return destination


def _fetch_shell_artifacts(
    client: GitHubClient,
    repo: str,
    run_id: int,
    version: str,
    engine_out: Path,
) -> dict[str, object]:
    version = validate_version(version)
    engine_out = _ensure_under_work_out(engine_out)
    result = client.request_json(
        "GET", f"/repos/{repo}/actions/runs/{run_id}/artifacts?per_page=100"
    )
    raw_artifacts = result.get("artifacts") if isinstance(result, dict) else None
    artifacts = [
        item
        for item in (raw_artifacts if isinstance(raw_artifacts, list) else [])
        if isinstance(item, dict) and not item.get("expired")
    ]
    engine_name = engine_artifact_name(version, FLAVOR_IOS_SHELL)
    engine_artifact = next(
        (item for item in artifacts if item.get("name") == engine_name), None
    )
    if engine_artifact is None:
        pattern_matches = [
            item
            for item in artifacts
            if re.fullmatch(
                r"ImoutoLife-[0-9A-Za-z][0-9A-Za-z._+-]*-shell-ios-arm64-unsigned",
                str(item.get("name") or ""),
            )
        ]
        if len(pattern_matches) == 1:
            engine_artifact = pattern_matches[0]
    if engine_artifact is None:
        available = ", ".join(str(item.get("name")) for item in artifacts) or "(无)"
        raise IosActionsError(
            f"未找到 artifact {engine_name}；本次 run 的可用 artifact: {available}"
        )

    engine_out.parent.mkdir(parents=True, exist_ok=True)
    work_dir = Path(
        tempfile.mkdtemp(
            prefix=f".run-{run_id}-shell-", dir=str(engine_out.parent)
        )
    )
    try:
        artifact_label = str(engine_artifact.get("name") or engine_name)
        engine_zip = work_dir / f"{artifact_label}.zip"
        log(f"下载 iOS shell engine-only IPA artifact: {artifact_label}")
        _download_artifact(client, repo, engine_artifact, engine_zip)
        engine_extract = work_dir / "engine"
        extract_zip_safely(engine_zip, engine_extract)

        ipa_candidates = [
            path
            for path in sorted(engine_extract.rglob("*.ipa"))
            if path.name.startswith("ImoutoLife-")
            and "-shell-ios-arm64-unsigned" in path.name
            and "-full" not in path.stem
            and not is_full_ipa(path)
        ]
        expected_name = f"ImoutoLife-{version}-shell-ios-arm64-unsigned.ipa"
        exact = [path for path in ipa_candidates if path.name == expected_name]
        if exact:
            engine_ipa = exact[0]
        elif len(ipa_candidates) == 1:
            engine_ipa = ipa_candidates[0]
        elif not ipa_candidates:
            raise IosActionsError(
                f"iOS shell artifact 内未找到 engine-only IPA: {engine_extract}"
            )
        else:
            raise IosActionsError(
                "iOS shell artifact 内存在多个 engine-only IPA，无法确定使用哪一个: "
                + ", ".join(
                    str(path.relative_to(engine_extract)) for path in ipa_candidates
                )
            )

        sums_candidates = []
        local_sums = engine_ipa.parent / "SHA256SUMS.txt"
        if local_sums.is_file():
            sums_candidates.append(local_sums)
        for candidate in sorted(engine_extract.rglob("SHA256SUMS.txt")):
            if candidate not in sums_candidates:
                sums_candidates.append(candidate)
        expected_sum = None
        for sums in sums_candidates:
            expected_sum = _checksum_file_expected(sums, engine_ipa.name)
            if expected_sum:
                break
        if not expected_sum:
            raise IosActionsError(
                f"iOS shell artifact 内缺少 {engine_ipa.name} 的 SHA256SUMS.txt 校验条目"
            )
        actual_sum = _sha256_file(engine_ipa)
        if expected_sum != actual_sum:
            raise IosActionsError(
                "iOS shell engine-only IPA SHA-256 与 SHA256SUMS.txt 不一致: "
                f"expected={expected_sum} actual={actual_sum}"
            )
        validate_engine_ipa(engine_ipa, version)
        _atomic_move(engine_ipa, engine_out)
        log(f"iOS shell engine-only IPA 已保存: {engine_out} ({actual_sum[:16]}…)")
    finally:
        shutil.rmtree(work_dir, ignore_errors=True)

    return {
        "engine_ipa": str(engine_out),
        "engine_sha256": actual_sum,
        "artifact": artifact_label,
        "flavor": FLAVOR_IOS_SHELL,
        "template": None,
    }


def fetch_artifacts(
    client: GitHubClient,
    repo: str,
    run_id: int,
    version: str,
    engine_out: Path,
    template_dir: Path | None = None,
    *,
    flavor: str = FLAVOR_GODOT,
) -> dict[str, object]:
    flavor = normalize_flavor(flavor)
    if flavor == FLAVOR_IOS_SHELL:
        return _fetch_shell_artifacts(client, repo, run_id, version, engine_out)
    if template_dir is None:
        raise IosActionsError("godot flavor 需要 template_dir")
    engine_out = _ensure_under_work_out(engine_out)
    template_dir = _ensure_under_work_out(template_dir)
    result = client.request_json(
        "GET", f"/repos/{repo}/actions/runs/{run_id}/artifacts?per_page=100"
    )
    raw_artifacts = result.get("artifacts") if isinstance(result, dict) else None
    artifacts = [
        item
        for item in (raw_artifacts if isinstance(raw_artifacts, list) else [])
        if isinstance(item, dict) and not item.get("expired")
    ]
    engine_name = f"ImoutoLife-{version}-ios-arm64-unsigned"
    engine_artifact = next(
        (item for item in artifacts if item.get("name") == engine_name), None
    )
    if engine_artifact is None:
        available = ", ".join(str(item.get("name")) for item in artifacts) or "(无)"
        raise IosActionsError(
            f"未找到 artifact {engine_name}；本次 run 的可用 artifact: {available}"
        )
    template_prefix = f"ImoutoLife-{version}-ios-template-"
    template_candidates = [
        item
        for item in artifacts
        if str(item.get("name") or "").startswith(template_prefix)
    ]
    if not template_candidates:
        available = ", ".join(str(item.get("name")) for item in artifacts) or "(无)"
        raise IosActionsError(
            f"未找到 {template_prefix}* 定制模板 artifact；本次 run 的可用 artifact: {available}"
        )
    template_artifact = max(
        template_candidates, key=lambda item: str(item.get("created_at") or "")
    )
    template_name = str(template_artifact.get("name"))
    template_hash = _template_artifact_hash(template_name, version)

    engine_out.parent.mkdir(parents=True, exist_ok=True)
    work_dir = Path(
        tempfile.mkdtemp(prefix=f".run-{run_id}-", dir=str(engine_out.parent))
    )
    try:
        engine_zip = work_dir / f"{engine_name}.zip"
        log(f"下载 engine-only IPA artifact: {engine_name}")
        _download_artifact(client, repo, engine_artifact, engine_zip)
        engine_extract = work_dir / "engine"
        extract_zip_safely(engine_zip, engine_extract)

        ipa_candidates = [
            path
            for path in sorted(engine_extract.rglob("*.ipa"))
            if not path.name.lower().endswith("-full.ipa") and not is_full_ipa(path)
        ]
        expected_name = f"ImoutoLife-{version}-ios-arm64-unsigned.ipa"
        exact = [path for path in ipa_candidates if path.name == expected_name]
        if exact:
            engine_ipa = exact[0]
        elif len(ipa_candidates) == 1:
            engine_ipa = ipa_candidates[0]
        elif not ipa_candidates:
            raise IosActionsError(f"artifact 内未找到 engine-only IPA: {engine_extract}")
        else:
            raise IosActionsError(
                "artifact 内存在多个 engine-only IPA，无法确定使用哪一个: "
                + ", ".join(
                    str(path.relative_to(engine_extract)) for path in ipa_candidates
                )
            )

        sums_candidates = list(engine_extract.rglob("SHA256SUMS.txt"))
        expected_sum = None
        for sums in sums_candidates:
            expected_sum = _checksum_file_expected(sums, engine_ipa.name)
            if expected_sum:
                break
        actual_sum = _sha256_file(engine_ipa)
        if expected_sum and expected_sum != actual_sum:
            raise IosActionsError(
                "engine-only IPA SHA-256 与 SHA256SUMS.txt 不一致: "
                f"expected={expected_sum} actual={actual_sum}"
            )
        validate_engine_ipa(engine_ipa, version)
        _atomic_move(engine_ipa, engine_out)
        log(f"engine-only IPA 已保存: {engine_out} ({actual_sum[:16]}…)")

        cached_template = local_template_cache_matches(template_dir, template_hash)
        if cached_template is not None:
            template_sum = _sha256_file(cached_template)
            log(
                f"本地 iOS 定制模板缓存已匹配 hash={template_hash}，"
                f"跳过 artifact 下载: {cached_template}"
            )
            template_info = {
                "artifact": template_name,
                "path": str(cached_template),
                "sha256": template_sum,
                "reused_local": True,
            }
        else:
            template_zip_path = work_dir / f"{template_name}.zip"
            log(f"下载 iOS 定制模板 artifact: {template_name}")
            _download_artifact(client, repo, template_artifact, template_zip_path)
            template_extract = work_dir / "template"
            extract_zip_safely(template_zip_path, template_extract)
            bundles = list(template_extract.rglob("ios.zip"))
            if not bundles:
                raise IosActionsError(
                    f"模板 artifact 内未找到 ios.zip: {template_extract}"
                )
            bundle = bundles[0]
            checksum_files = list(template_extract.rglob("ios.zip.sha256"))
            if not checksum_files:
                raise IosActionsError(
                    f"模板 artifact 内未找到 ios.zip.sha256: {template_extract}"
                )
            expected_template_sum = _checksum_file_expected(
                checksum_files[0], "ios.zip"
            )
            if not expected_template_sum:
                raise IosActionsError(
                    f"ios.zip.sha256 格式无效: {checksum_files[0]}"
                )
            template_sum = _sha256_file(bundle)
            if expected_template_sum != template_sum:
                raise IosActionsError(
                    f"ios.zip SHA-256 与 ios.zip.sha256 不一致: expected={expected_template_sum} actual={template_sum}"
                )
            validate_template_zip(bundle)
            template_dir.mkdir(parents=True, exist_ok=True)
            template_out = template_dir / "ios.zip"
            _atomic_move(bundle, template_out)
            sums_out = template_dir / "ios.zip.sha256"
            temp_sums = sums_out.with_name(
                f".{sums_out.name}.tmp-{os.getpid()}-{time.time_ns()}"
            )
            try:
                temp_sums.write_text(f"{template_sum}  ios.zip\n", encoding="utf-8")
                os.replace(temp_sums, sums_out)
            finally:
                if temp_sums.exists():
                    temp_sums.unlink(missing_ok=True)
            _write_template_meta(
                template_dir,
                {
                    "template_hash": template_hash or "",
                    "artifact": template_name,
                    "sha256": template_sum,
                },
            )
            template_info = {
                "artifact": template_name,
                "path": str(template_out),
                "sha256": template_sum,
                "reused_local": False,
            }
            log(f"iOS 定制模板已保存: {template_out} ({template_sum[:16]}…)")
    finally:
        shutil.rmtree(work_dir, ignore_errors=True)

    return {
        "engine_ipa": str(engine_out),
        "engine_sha256": actual_sum,
        "template": template_info,
    }


def fetch(
    *,
    version: str,
    ref: str,
    repo: str,
    engine_out: Path,
    template_dir: Path | None = None,
    run_id: int | None = None,
    timeout: float = 7800.0,
    poll_seconds: float = 15.0,
    request_id: str = "",
    dry_run: bool = False,
    dispatch_only: bool = False,
    run_id_out: Path | None = None,
    client: GitHubClient | None = None,
    rayburst: RayBurstDownloader | None = None,
    flavor: str = FLAVOR_GODOT,
) -> dict[str, object]:
    flavor = normalize_flavor(flavor)
    workflow_file = workflow_file_for_flavor(flavor)
    extra_wf = (
        {"workflow_file": workflow_file}
        if workflow_file != WORKFLOW_FILE
        else {}
    )
    extra_flavor = {"flavor": flavor} if flavor != FLAVOR_GODOT else {}
    version = validate_version(version)
    repo = parse_repo_slug(repo)
    ref = resolve_ref(ref)
    if run_id is not None and run_id <= 0:
        raise IosActionsError(f"无效的 Actions run id: {run_id}")
    engine_out = _ensure_under_work_out(engine_out)
    if flavor == FLAVOR_GODOT:
        if template_dir is None:
            raise IosActionsError("godot flavor 需要 template_dir")
        template_dir = _ensure_under_work_out(template_dir)
    elif template_dir is not None:
        template_dir = _ensure_under_work_out(template_dir)
    if run_id_out is not None:
        run_id_out = _ensure_under_work_out(run_id_out)
    request_id = request_id or f"{time.strftime('%Y%m%d-%H%M%S')}-{os.getpid()}"
    engine_name = engine_artifact_name(version, flavor)
    template_prefix = f"ImoutoLife-{version}-ios-template-"
    if dry_run:
        log("dry-run: 不会访问网络或修改文件")
        log(f"flavor={flavor} repo={repo} ref={ref} version={version} request_id={request_id}")
        if run_id is not None:
            log(f"复用已有 Actions run id={run_id}")
        else:
            log(
                f"将触发 workflow={workflow_file} inputs={{version: {version}, request_id: {request_id}}}"
            )
        if dispatch_only:
            log("dispatch-only: 触发后立即返回 run id，不等待或下载产物")
            if run_id_out is not None:
                log(f"run-id-out={run_id_out}")
            return {"dry_run": True, "dispatch_only": True}
        if flavor == FLAVOR_IOS_SHELL:
            log(f"将下载 artifacts: {engine_name}")
        else:
            log(f"将下载 artifacts: {engine_name} (+ {template_prefix}*)")
        log(f"engine-out={engine_out}")
        if template_dir is not None:
            log(f"template-dir={template_dir}")
        if rayburst is None:
            log("RayBurst: 未配置")
        elif not rayburst.cfg.enabled:
            log("RayBurst: disabled")
        elif not rayburst.cfg.has_credentials:
            log(
                f"RayBurst: 未配置密钥 (source={rayburst.cfg.source})，"
                "实际运行将使用内置 HTTP 下载"
            )
        else:
            log(
                f"RayBurst: configured (source={rayburst.cfg.source}, "
                f"ext={rayburst.cfg.host}:{rayburst.cfg.port})，实际运行将优先使用"
            )
        return {"dry_run": True}
    if not dispatch_only and rayburst is not None:
        if not rayburst.cfg.enabled:
            log("RayBurst: 已禁用，使用内置 HTTP 下载")
        elif not rayburst.cfg.has_credentials:
            log("RayBurst: 未配置密钥，使用内置 HTTP 下载")
        else:
            log(
                f"RayBurst: 已配置 ({rayburst.cfg.source})，"
                f"将优先通过 {rayburst.cfg.host}:{rayburst.cfg.port} 下载"
            )
    if client is None:
        client = resolve_client(
            repo,
            rayburst=None if dispatch_only else rayburst,
            **extra_flavor,
        )
        log(f"GitHub Actions 认证通过: {client.auth.source} ({repo})")
    elif not dispatch_only and rayburst is not None and hasattr(client, "rayburst"):
        client.rayburst = rayburst
    run_url = ""
    if run_id is None:
        run = dispatch_and_find_run(
            client,
            repo,
            ref,
            version,
            request_id,
            poll_seconds=min(poll_seconds, 5.0) if poll_seconds > 0 else 1.0,
            **extra_wf,
        )
        run_id = int(run.get("id") or 0)
        if not run_id:
            raise IosActionsError("GitHub API 返回的 run 缺少 id")
        run_url = str(run.get("html_url") or "")
        log(f"已触发 iOS Actions run #{run.get('run_number', run_id)} (id={run_id}): {run_url}")
    if dispatch_only:
        payload = {
            "run_id": run_id,
            "run_url": run_url,
            "version": version,
            "request_id": request_id,
            "dispatch_only": True,
        }
        if run_id_out is not None:
            run_id_out.parent.mkdir(parents=True, exist_ok=True)
            tmp = run_id_out.with_name(f".{run_id_out.name}.tmp")
            tmp.write_text(json.dumps(payload, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
            os.replace(tmp, run_id_out)
        return payload
    run = wait_for_run(
        client,
        repo,
        run_id,
        timeout=timeout,
        poll_seconds=poll_seconds,
        **extra_wf,
    )
    log(
        f"run #{run.get('run_number', run_id)} 完成: {run.get('html_url', '')}"
    )
    result = fetch_artifacts(
        client,
        repo,
        run_id,
        version,
        engine_out,
        template_dir,
        **extra_flavor,
    )
    result["run_id"] = run_id
    result["run_url"] = run.get("html_url", "")
    return result


def inject_into_ipa(
    ipa: Path,
    data_dir: Path,
    output: Path,
    *,
    font: Path | None = None,
    force: bool = True,
    python_bin: str | None = None,
) -> Path:
    """Inject staged Data (BasicData + media.pak + clean System.sav) via ios_inject_data.py."""
    ipa = Path(ipa)
    data_dir = Path(data_dir)
    output = Path(output)
    if not ipa.is_file():
        raise IosActionsError(f"engine-only IPA 不存在: {ipa}")
    if not (data_dir / "BasicData").is_dir():
        raise IosActionsError(f"注入数据目录缺少 BasicData: {data_dir}")
    if not (data_dir / "media.pak").is_file():
        raise IosActionsError(f"注入数据目录缺少 media.pak: {data_dir}")

    script = REPO_ROOT / "tools" / "package" / "ios_inject_data.py"
    cmd = [
        python_bin or sys.executable,
        str(script),
        str(ipa),
        str(data_dir),
        "--out",
        str(output),
    ]
    if font is not None:
        cmd.extend(["--font", str(font)])
    if force:
        cmd.append("--force")
    try:
        proc = subprocess.run(
            cmd,
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )
    except OSError as exc:
        raise IosActionsError(f"无法启动 ios_inject_data.py: {exc}") from None
    if proc.returncode != 0:
        detail = ((proc.stderr or "") + "\n" + (proc.stdout or "")).strip()
        raise IosActionsError(
            f"ios_inject_data.py 注入失败 (exit={proc.returncode}): {detail[-800:]}"
        )
    if not output.is_file():
        raise IosActionsError(f"ios_inject_data.py 成功退出但未生成输出: {output}")
    log(f"已注入 Data 生成完整 iOS IPA: {output}")
    return output


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="通过 GitHub Actions 构建 iOS 定制模板或 Rust shell engine-only IPA，并下载到 work/out/"
    )
    parser.add_argument(
        "--flavor",
        choices=(FLAVOR_GODOT, FLAVOR_IOS_SHELL),
        default=FLAVOR_GODOT,
        help="iOS 包形态：godot（默认，含定制模板）或 ios-shell（纯 Rust shell IPA）",
    )
    parser.add_argument("--version", default="", help="包版本（默认 Cargo.toml workspace 版本）")
    parser.add_argument("--ref", default="", help="触发 workflow 的 Git ref（默认当前分支）")
    parser.add_argument("--repo", default="", help="GitHub 仓库 OWNER/REPO（默认 origin remote）")
    parser.add_argument("--run-id", type=int, default=None, help="复用已有 Actions run id，不触发新运行")
    parser.add_argument("--engine-out", default="", help="engine-only IPA 输出路径")
    parser.add_argument("--template-dir", default="", help="iOS 定制模板缓存目录")
    parser.add_argument("--timeout", type=float, default=7800.0, help="等待 Actions 完成的秒数")
    parser.add_argument("--poll", type=float, default=15.0, help="轮询间隔秒数")
    parser.add_argument("--request-id", default="", help="用于识别本次 run 的唯一请求 id")
    parser.add_argument("--dry-run", action="store_true", help="只打印计划，不访问网络或写文件")
    parser.add_argument(
        "--dispatch-only",
        action="store_true",
        help="触发 Actions 并立即返回 run id，不等待完成或下载产物",
    )
    parser.add_argument(
        "--run-id-out",
        default="",
        help="将触发后的 run id JSON 写入 work/out/ 下的指定路径",
    )
    parser.add_argument(
        "--no-rayburst",
        action="store_true",
        help="禁用 RayBurst，强制使用内置 HTTP 下载",
    )
    parser.add_argument(
        "--rayburst-port", type=int, default=None, help="RayBurst 扩展 API 端口（默认 29110）"
    )
    parser.add_argument(
        "--rayburst-rpc-port",
        type=int,
        default=None,
        help="RayBurst/Aria2 JSON-RPC 端口（默认 29100）",
    )
    parser.add_argument(
        "--rayburst-dir", default="", help="RayBurst 默认下载目录（用于定位产物）"
    )
    parser.add_argument(
        "--inject-data-dir",
        default="",
        help="可选：下载后直接用 ios_inject_data.py 注入该已暂存 Data（含 BasicData/media.pak）",
    )
    parser.add_argument(
        "--inject-out", default="", help="可选：--inject-data-dir 注入的输出 IPA 路径"
    )
    parser.add_argument(
        "--inject-font", default="", help="可选：注入时附带 CJK 字体文件路径"
    )
    parser.add_argument(
        "--force",
        action="store_true",
        help="允许 --inject-data-dir 覆盖已存在的输出 IPA",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    injected_path: Path | None = None
    try:
        flavor = normalize_flavor(args.flavor)
        version = validate_version(args.version or workspace_version())
        if args.engine_out:
            engine_out = Path(args.engine_out)
        elif flavor == FLAVOR_IOS_SHELL:
            engine_out = (
                DEFAULT_ENGINE_DIR
                / f"ImoutoLife-{version}-shell-ios-arm64-unsigned.ipa"
            )
        else:
            engine_out = (
                DEFAULT_ENGINE_DIR
                / f"ImoutoLife-{version}-ios-arm64-unsigned-engine.ipa"
            )
        if args.template_dir:
            template_dir: Path | None = Path(args.template_dir)
        elif flavor == FLAVOR_IOS_SHELL:
            template_dir = None
        else:
            template_dir = DEFAULT_TEMPLATE_DIR
        rayburst = RayBurstDownloader(
            resolve_rayburst_config(
                REPO_ROOT,
                explicit_port=args.rayburst_port,
                explicit_rpc_port=args.rayburst_rpc_port,
                explicit_dir=args.rayburst_dir,
                disable=args.no_rayburst,
            )
        )
        result = fetch(
            version=version,
            ref=args.ref,
            repo=args.repo,
            engine_out=engine_out,
            template_dir=template_dir,
            run_id=args.run_id,
            timeout=args.timeout,
            poll_seconds=args.poll,
            request_id=args.request_id,
            dry_run=args.dry_run,
            dispatch_only=args.dispatch_only,
            run_id_out=Path(args.run_id_out) if args.run_id_out else None,
            rayburst=rayburst,
            flavor=flavor,
        )
        if args.inject_data_dir and not args.dry_run and not args.dispatch_only:
            engine_ipa_path = Path(str(result["engine_ipa"]))
            injected_path = (
                Path(args.inject_out)
                if args.inject_out
                else engine_ipa_path.with_name(engine_ipa_path.stem + "-full.ipa")
            )
            inject_into_ipa(
                engine_ipa_path,
                Path(args.inject_data_dir),
                injected_path,
                font=Path(args.inject_font) if args.inject_font else None,
                force=bool(args.force),
            )
    except KeyboardInterrupt:
        print(
            "\n已中断等待；GitHub Actions 运行仍在继续，可用 --run-id 复用。",
            file=sys.stderr,
        )
        return 130
    except IosActionsError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    if args.dry_run:
        return 0
    if args.dispatch_only:
        print(
            "IOS_ACTIONS_DISPATCHED "
            f"run_id={result.get('run_id')} "
            f"url={result.get('run_url') or ''}"
        )
        return 0
    template = result.get("template")
    template_note = template.get("path") if isinstance(template, dict) else "(未下载)"
    print(
        "IOS_ACTIONS_OK "
        f"run_id={result.get('run_id')} "
        f"engine={result.get('engine_ipa')} "
        f"template={template_note}"
    )
    if injected_path is not None:
        print(f"IOS_INJECT_OK ipa={injected_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
