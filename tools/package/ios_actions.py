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
import uuid
import zipfile
from dataclasses import dataclass
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
WORK_OUT = REPO_ROOT / "work" / "out"
DEFAULT_ENGINE_DIR = WORK_OUT / "ios-actions"
DEFAULT_TEMPLATE_DIR = WORK_OUT / "godot-template" / "out" / "4.7.2-aggressive" / "ios"
WORKFLOW_FILE = "ios-unsigned.yml"
API_ROOT = "https://api.github.com"
USER_AGENT = "ImoutoLife-PackageTUI/1.0"
TEMPLATE_META_FILE = "ios.template.json"
VERSION_RE = re.compile(r"^[0-9A-Za-z][0-9A-Za-z._+-]*$")
REPO_RE = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")
MAX_ARTIFACT_BYTES = 1024 * 1024 * 1024
MAX_EXTRACT_BYTES = 2 * 1024 * 1024 * 1024
MAX_ZIP_ENTRIES = 10_000
RAYBURST_CONFIG_REL = "work/out/rayburst.json"
RAYBURST_DEFAULT_HOST = "127.0.0.1"
RAYBURST_DEFAULT_PORT = 29110
RAYBURST_DEFAULT_RPC_PORT = 29100
RAYBURST_LOOPBACK_HOSTS = frozenset(("127.0.0.1", "localhost", "::1"))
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


def _unique_temp_sibling(path: Path) -> Path:
    return path.with_name(f".{path.name}.{os.getpid()}.{uuid.uuid4().hex}.tmp")


def _current_windows_user() -> str:
    user = os.environ.get("USERNAME", "").strip()
    domain = os.environ.get("USERDOMAIN", "").strip()
    if domain and user:
        return f"{domain}\\{user}"
    if user:
        return user
    try:
        proc = subprocess.run(
            ["whoami"],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=5,
            check=False,
        )
        if proc.returncode == 0 and proc.stdout.strip():
            return proc.stdout.strip()
    except (OSError, subprocess.SubprocessError):
        pass
    return ""


def _write_restricted_text_file(path: Path, content: str) -> None:
    """Write a secret/config file readable only by the current user."""
    if path.is_symlink():
        raise IosActionsError(f"拒绝通过符号链接写入凭据文件: {path}")
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = _unique_temp_sibling(path)
    nofollow = getattr(os, "O_NOFOLLOW", 0)
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | nofollow
    fd = os.open(tmp_path, flags, 0o600)
    try:
        if os.name != "nt":
            try:
                with os.fdopen(fd, "w", encoding="utf-8") as handle:
                    handle.write(content)
            except BaseException:
                try:
                    os.close(fd)
                except OSError:
                    pass
                raise
            os.chmod(tmp_path, 0o600)
        else:
            os.close(fd)
            owner = _current_windows_user()
            if not owner:
                raise IosActionsError("无法确定当前 Windows 用户，拒绝写入未限制权限的凭据文件")
            icacls_env = os.environ.copy()
            icacls_env["MSYS2_ARG_CONV_EXCL"] = "*"
            try:
                proc = subprocess.run(
                    ["icacls.exe", str(tmp_path), "/inheritance:r", "/grant:r", f"{owner}:F"],
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    env=icacls_env,
                    timeout=10,
                    check=False,
                )
            except (OSError, subprocess.SubprocessError) as exc:
                raise IosActionsError(f"通过 icacls.exe 限制凭据文件 ACL 失败: {exc}") from exc
            if proc.returncode != 0:
                raise IosActionsError(f"icacls.exe 返回错误码 {proc.returncode}")
            if tmp_path.is_symlink():
                raise IosActionsError(f"拒绝通过符号链接写入凭据: {tmp_path}")
            reopen_flags = os.O_WRONLY | os.O_TRUNC | nofollow
            fd2 = os.open(tmp_path, reopen_flags, 0o600)
            try:
                with os.fdopen(fd2, "w", encoding="utf-8") as handle:
                    handle.write(content)
            except BaseException:
                try:
                    os.close(fd2)
                except OSError:
                    pass
                raise
        if path.is_symlink():
            raise IosActionsError(f"拒绝通过符号链接替换凭据文件: {path}")
        os.replace(tmp_path, path)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise


def _path_within(path: Path, root: Path) -> bool:
    resolved = path.resolve()
    root_resolved = root.resolve()
    return resolved == root_resolved or root_resolved in resolved.parents


def _validate_loopback_host(raw_host: str) -> str:
    stripped = (raw_host or "").strip()
    bare = (
        stripped[1:-1]
        if stripped.startswith("[") and stripped.endswith("]")
        else stripped
    )
    if bare.lower() not in RAYBURST_LOOPBACK_HOSTS:
        raise IosActionsError(f"拒绝非回环 RayBurst 地址: {raw_host!r}")
    return "[::1]" if bare == "::1" else bare.lower()


def _valid_port(value: object) -> int | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, int):
        return value if 1 <= value <= 65535 else None
    if isinstance(value, str) and value.strip().isdigit():
        port = int(value.strip())
        return port if 1 <= port <= 65535 else None
    return None


@dataclass
class RayBurstConfig:
    enabled: bool = True
    host: str = RAYBURST_DEFAULT_HOST
    port: int = RAYBURST_DEFAULT_PORT
    secret: str = ""
    rpc_port: int = RAYBURST_DEFAULT_RPC_PORT
    rpc_secret: str = ""
    download_dir: str = ""
    source: str = "none"

    @property
    def has_credentials(self) -> bool:
        return self.enabled and bool(self.secret or self.rpc_secret)


def _detect_rayburst_default_dir() -> str:
    candidates: list[Path] = []
    if os.name == "nt":
        appdata = os.environ.get("APPDATA", "").strip()
        if appdata:
            candidates.append(
                Path(appdata) / "dev.aninsomniacy.rayburst" / "system.json"
            )
    else:
        xdg = os.environ.get("XDG_CONFIG_HOME", "").strip() or str(
            Path.home() / ".config"
        )
        candidates.append(
            Path(xdg) / "dev.aninsomniacy.rayburst" / "system.json"
        )
        candidates.append(
            Path.home()
            / "Library/Application Support/dev.aninsomniacy.rayburst/system.json"
        )
    for sys_json in candidates:
        if not sys_json.is_file():
            continue
        try:
            data = json.loads(sys_json.read_text(encoding="utf-8", errors="replace"))
        except (OSError, ValueError):
            continue
        if isinstance(data, dict):
            raw_dir = str(data.get("dir") or "").strip()
            if raw_dir:
                return raw_dir
    return str(Path.home() / "Downloads")


def _detect_rayburst_app_config() -> dict[str, object]:
    """Read local RayBurst preferences (never printed) as lowest-priority defaults."""
    candidates: list[Path] = []
    rel = Path("dev.aninsomniacy.rayburst") / "config.json"
    if os.name == "nt":
        appdata = os.environ.get("APPDATA", "").strip()
        if appdata:
            candidates.append(Path(appdata) / rel)
    else:
        xdg = os.environ.get("XDG_CONFIG_HOME", "").strip() or str(
            Path.home() / ".config"
        )
        candidates.append(Path(xdg) / rel)
        candidates.append(Path.home() / "Library/Application Support" / rel)
    for cfg_path in candidates:
        if not cfg_path.is_file():
            continue
        try:
            data = json.loads(cfg_path.read_text(encoding="utf-8", errors="replace"))
        except (OSError, ValueError):
            continue
        prefs = data.get("preferences") if isinstance(data, dict) else None
        if isinstance(prefs, dict):
            return prefs
    return {}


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
    cfg = RayBurstConfig(enabled=not disable)
    if disable:
        cfg.source = "disabled"
        return cfg

    sources: list[str] = []
    app_prefs = _detect_rayburst_app_config()
    if app_prefs:
        port = _valid_port(app_prefs.get("extensionApiPort"))
        if port is not None:
            cfg.port = port
        app_secret = str(app_prefs.get("extensionApiSecret") or "").strip()
        if app_secret:
            cfg.secret = app_secret
        rpc_port = _valid_port(app_prefs.get("rpcListenPort"))
        if rpc_port is not None:
            cfg.rpc_port = rpc_port
        app_rpc_secret = str(app_prefs.get("rpcSecret") or "").strip()
        if app_rpc_secret:
            cfg.rpc_secret = app_rpc_secret
        app_dir = str(app_prefs.get("dir") or "").strip()
        if app_dir:
            cfg.download_dir = app_dir
        if cfg.secret or cfg.rpc_secret:
            sources.append("rayburst-app-config")

    root = REPO_ROOT if repo_root is None else repo_root
    file_path = root / RAYBURST_CONFIG_REL
    if file_path.is_file():
        try:
            raw = json.loads(file_path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            raw = {}
        if isinstance(raw, dict):
            if raw.get("enabled") is False:
                cfg.enabled = False
            if raw.get("host"):
                cfg.host = _validate_loopback_host(str(raw["host"]))
            port = _valid_port(raw.get("port"))
            if port is not None:
                cfg.port = port
            if raw.get("secret"):
                cfg.secret = str(raw["secret"]).strip()
            rpc_port = _valid_port(raw.get("rpc_port"))
            if rpc_port is not None:
                cfg.rpc_port = rpc_port
            if raw.get("rpc_secret"):
                cfg.rpc_secret = str(raw["rpc_secret"]).strip()
            if raw.get("download_dir"):
                cfg.download_dir = str(raw["download_dir"]).strip()
            sources.append(RAYBURST_CONFIG_REL)

    env_disable = os.environ.get("LWSMF_NO_RAYBURST", "").strip().lower()
    if env_disable in ("1", "true", "yes", "on"):
        cfg.enabled = False
        cfg.source = "env:LWSMF_NO_RAYBURST"
        return cfg

    for env_key in ("LWSMF_RAYBURST_SECRET", "RAYBURST_SECRET"):
        val = os.environ.get(env_key, "").strip()
        if val:
            cfg.secret = val
            sources.append(f"env:{env_key}")
            break
    for env_key in ("LWSMF_RAYBURST_RPC_SECRET", "RAYBURST_RPC_SECRET"):
        val = os.environ.get(env_key, "").strip()
        if val:
            cfg.rpc_secret = val
            sources.append(f"env:{env_key}")
            break
    for env_key in ("LWSMF_RAYBURST_PORT", "RAYBURST_PORT"):
        port = _valid_port(os.environ.get(env_key, ""))
        if port is not None:
            cfg.port = port
            break
    for env_key in ("LWSMF_RAYBURST_RPC_PORT", "RAYBURST_RPC_PORT"):
        port = _valid_port(os.environ.get(env_key, ""))
        if port is not None:
            cfg.rpc_port = port
            break
    for env_key in ("LWSMF_RAYBURST_DIR", "RAYBURST_DOWNLOAD_DIR"):
        val = os.environ.get(env_key, "").strip()
        if val:
            cfg.download_dir = val
            break

    if explicit_secret.strip():
        cfg.secret = explicit_secret.strip()
        sources.append("cli")
    if explicit_port is not None:
        port = _valid_port(explicit_port)
        if port is None:
            raise IosActionsError(f"无效的 RayBurst 端口: {explicit_port!r}")
        cfg.port = port
    if explicit_rpc_secret.strip():
        cfg.rpc_secret = explicit_rpc_secret.strip()
        sources.append("cli")
    if explicit_rpc_port is not None:
        port = _valid_port(explicit_rpc_port)
        if port is None:
            raise IosActionsError(f"无效的 RayBurst RPC 端口: {explicit_rpc_port!r}")
        cfg.rpc_port = port
    if explicit_dir.strip():
        cfg.download_dir = explicit_dir.strip()

    if not cfg.download_dir:
        cfg.download_dir = _detect_rayburst_default_dir()
    cfg.source = ", ".join(dict.fromkeys(sources)) if sources else "none"
    return cfg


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
    """Persist local RayBurst settings with restricted permissions."""
    validated_port = _valid_port(port)
    if validated_port is None:
        raise IosActionsError(f"无效的 RayBurst 端口: {port!r}")
    validated_rpc_port = _valid_port(rpc_port)
    if validated_rpc_port is None:
        raise IosActionsError(f"无效的 RayBurst RPC 端口: {rpc_port!r}")
    path = repo_root / RAYBURST_CONFIG_REL
    path.parent.mkdir(parents=True, exist_ok=True)
    existing: dict[str, object] = {}
    if path.is_file():
        try:
            loaded = json.loads(path.read_text(encoding="utf-8"))
            if isinstance(loaded, dict):
                existing = loaded
        except (OSError, ValueError):
            existing = {}
    existing["enabled"] = bool(enabled)
    existing["port"] = validated_port
    existing["rpc_port"] = validated_rpc_port
    if secret.strip():
        existing["secret"] = secret.strip()
    if rpc_secret.strip():
        existing["rpc_secret"] = rpc_secret.strip()
    if download_dir.strip():
        existing["download_dir"] = download_dir.strip()
    content = json.dumps(existing, ensure_ascii=False, indent=2) + "\n"
    _write_restricted_text_file(path, content)
    return path


class RayBurstDownloader:
    """Download pre-signed artifact URLs via local RayBurst RPC or Extension API."""

    def __init__(self, cfg: RayBurstConfig) -> None:
        cfg.host = _validate_loopback_host(cfg.host)
        self.cfg = cfg

    @property
    def base_url(self) -> str:
        return f"http://{self.cfg.host}:{self.cfg.port}"

    @property
    def rpc_url(self) -> str:
        return f"http://{self.cfg.host}:{self.cfg.rpc_port}/jsonrpc"

    def _ext_request(
        self,
        method: str,
        path: str,
        payload: dict[str, object] | None = None,
        *,
        timeout: float = 10.0,
    ) -> object:
        headers = {
            "Authorization": f"Bearer {self.cfg.secret}",
            "Accept": "application/json",
        }
        data: bytes | None = None
        if payload is not None:
            data = json.dumps(payload).encode("utf-8")
            headers["Content-Type"] = "application/json"
        request = urllib.request.Request(
            f"{self.base_url}{path}", data=data, headers=headers, method=method
        )
        try:
            with urllib.request.urlopen(request, timeout=timeout) as response:
                raw = response.read().decode("utf-8", errors="replace")
                return json.loads(raw) if raw.strip() else {}
        except urllib.error.HTTPError as exc:
            detail = exc.read().decode("utf-8", errors="replace").strip()
            raise IosActionsError(
                f"RayBurst Extension API {method} {path} 失败 (HTTP {exc.code}): {detail}"
            ) from None
        except (urllib.error.URLError, TimeoutError, ValueError) as exc:
            raise IosActionsError(
                f"RayBurst Extension API {method} {path} 错误: {exc}"
            ) from None

    def _rpc_call(
        self, method: str, params: list[object], *, timeout: float = 10.0
    ) -> object:
        full_params: list[object] = (
            [f"token:{self.cfg.rpc_secret}", *params]
            if self.cfg.rpc_secret
            else list(params)
        )
        body = json.dumps(
            {
                "jsonrpc": "2.0",
                "id": "imoutolife",
                "method": method,
                "params": full_params,
            }
        ).encode("utf-8")
        request = urllib.request.Request(
            self.rpc_url,
            data=body,
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        try:
            with urllib.request.urlopen(request, timeout=timeout) as response:
                parsed = json.loads(response.read().decode("utf-8", errors="replace"))
        except (urllib.error.URLError, TimeoutError, ValueError) as exc:
            raise IosActionsError(f"RayBurst RPC {method} 错误: {exc}") from None
        if isinstance(parsed, dict) and parsed.get("error"):
            raise IosActionsError(f"RayBurst RPC {method} 错误: {parsed['error']}")
        return parsed.get("result") if isinstance(parsed, dict) else parsed

    def check_capabilities(self) -> dict[str, object]:
        data = self._ext_request("GET", "/downloads/capabilities", timeout=3.0)
        if not isinstance(data, dict) or data.get("product") != "rayburst":
            raise IosActionsError(f"RayBurst capabilities 响应异常: {data!r}")
        return data

    def probe_available(self) -> tuple[bool, str]:
        if not self.cfg.has_credentials:
            return False, "not configured"
        if self.cfg.rpc_secret:
            try:
                version = self._rpc_call("aria2.getVersion", [], timeout=2.0)
                if isinstance(version, dict):
                    return True, f"rpc:{self.cfg.rpc_port}"
            except IosActionsError:
                pass
        if self.cfg.secret:
            try:
                caps = self.check_capabilities()
                return True, f"ext:{self.cfg.port} (v{caps.get('protocolVersion', '?')})"
            except IosActionsError as exc:
                return False, str(exc)
        return False, "unreachable"

    def _download_via_rpc(
        self, url: str, dest: Path, *, timeout_seconds: int = 1800
    ) -> bool:
        dest.parent.mkdir(parents=True, exist_ok=True)
        temp_dest = _unique_temp_sibling(dest)
        options = {"dir": str(dest.parent.resolve()), "out": temp_dest.name}
        try:
            gid = self._rpc_call("aria2.addUri", [[url], options], timeout=15.0)
            if not isinstance(gid, str) or not gid:
                raise IosActionsError(
                    f"RayBurst RPC aria2.addUri 未返回 gid: {gid!r}"
                )
            log(f"RayBurst RPC 任务已排队 (gid={gid}) -> {dest}")
            started = time.monotonic()
            while time.monotonic() - started < timeout_seconds:
                info = self._rpc_call("aria2.tellStatus", [gid], timeout=10.0)
                if isinstance(info, dict):
                    status = str(info.get("status") or "")
                    if status == "complete":
                        if temp_dest.is_file() and temp_dest.stat().st_size > 0:
                            os.replace(temp_dest, dest)
                            return True
                        files = info.get("files") or []
                        if (
                            isinstance(files, list)
                            and files
                            and isinstance(files[0], dict)
                            and files[0].get("path")
                        ):
                            source = Path(str(files[0]["path"]))
                            if source.is_symlink():
                                raise IosActionsError(
                                    f"拒绝 RayBurst RPC 符号链接输出: {source}"
                                )
                            allowed_roots = [dest.parent]
                            if self.cfg.download_dir:
                                allowed_roots.append(Path(self.cfg.download_dir))
                            if not any(
                                _path_within(source, root) for root in allowed_roots
                            ):
                                raise IosActionsError(
                                    f"拒绝下载目录之外的 RayBurst RPC 文件: {source}"
                                )
                            if source.is_file() and source.stat().st_size > 0:
                                if source.resolve() == temp_dest.resolve():
                                    os.replace(temp_dest, dest)
                                else:
                                    shutil.move(str(source), str(temp_dest))
                                    os.replace(temp_dest, dest)
                                return True
                        raise IosActionsError(
                            f"RayBurst RPC 任务 {gid} 已完成但文件不存在: {dest}"
                        )
                    if status in ("error", "removed"):
                        raise IosActionsError(
                            f"RayBurst RPC 任务 {gid} 失败 (status={status}): "
                            f"{info.get('errorMessage') or 'unknown'}"
                        )
                time.sleep(1.0)
            raise IosActionsError(
                f"RayBurst RPC 任务 {gid} 超时 ({timeout_seconds}s)"
            )
        finally:
            temp_dest.unlink(missing_ok=True)
            Path(f"{temp_dest}.aria2").unlink(missing_ok=True)

    def _resolve_completed_ext_file(
        self, task: dict[str, object], unique_name: str
    ) -> Path | None:
        raw_task_name = str(task.get("name") or "").strip()
        task_name = Path(raw_task_name.replace("\\", "/")).name if raw_task_name else ""
        safe_unique = Path(str(unique_name).replace("\\", "/")).name
        search_dirs: list[Path] = []
        if self.cfg.download_dir:
            search_dirs.append(Path(self.cfg.download_dir))
        detected = Path(_detect_rayburst_default_dir())
        if detected not in search_dirs:
            search_dirs.append(detected)
        home_dl = Path.home() / "Downloads"
        if home_dl not in search_dirs:
            search_dirs.append(home_dl)

        for directory in search_dirs:
            for candidate_name in dict.fromkeys((task_name, safe_unique)):
                safe_name = Path(candidate_name).name
                if not safe_name or safe_name in (".", ".."):
                    continue
                candidate = directory / safe_name
                if candidate.is_symlink():
                    continue
                if (
                    _path_within(candidate, directory)
                    and candidate.is_file()
                    and candidate.stat().st_size > 0
                ):
                    return candidate
        return None

    def _download_via_extension_api(
        self,
        url: str,
        dest: Path,
        filename_hint: str,
        *,
        timeout_seconds: int = 1800,
    ) -> bool:
        self.check_capabilities()
        safe_hint = (
            re.sub(r"[^A-Za-z0-9._-]+", "-", Path(filename_hint).name).strip("-")
            or "artifact.zip"
        )
        unique_name = f"imoutolife-ci-{uuid.uuid4().hex[:8]}-{safe_hint}"
        payload = {
            "url": url,
            "filename": unique_name,
            "filenameSource": "browser",
            "verify": False,
            "ack": "final",
        }
        log(f"提交下载任务到 RayBurst Extension API ({self.base_url})…")
        response = self._ext_request("POST", "/add", payload, timeout=130.0)
        if not isinstance(response, dict):
            raise IosActionsError(f"RayBurst /add 响应异常: {response!r}")
        action = str(response.get("action") or "")
        gid = str(response.get("gid") or "")
        if action == "cancelled":
            raise IosActionsError("RayBurst 下载在桌面弹窗中被取消")
        if action == "fallback":
            raise IosActionsError(
                f"RayBurst 要求回退浏览器下载: {response.get('reason') or 'unknown'}"
            )
        if action not in ("added", "accepted"):
            raise IosActionsError(f"RayBurst /add 返回未知动作: {response!r}")

        log(
            f"RayBurst 已接受任务 ({action}, gid={gid or '-'})，"
            f"等待完成并定位 {unique_name}…"
        )
        started = time.monotonic()
        while time.monotonic() - started < timeout_seconds:
            tasks_data = self._ext_request("GET", "/tasks", timeout=10.0)
            tasks = tasks_data.get("tasks") if isinstance(tasks_data, dict) else []
            matched: dict[str, object] | None = None
            for item in tasks or []:
                if not isinstance(item, dict):
                    continue
                if gid and str(item.get("gid") or "") == gid:
                    matched = item
                    break
                if not gid and str(item.get("name") or "") == unique_name:
                    matched = item
                    break
            if matched is not None:
                status = str(matched.get("status") or "")
                if status == "complete":
                    source = self._resolve_completed_ext_file(matched, unique_name)
                    if source is None:
                        raise IosActionsError(
                            f"RayBurst 已完成 '{matched.get('name')}'，但未在 "
                            f"{self.cfg.download_dir or 'RayBurst 下载目录'} 找到文件"
                        )
                    dest.parent.mkdir(parents=True, exist_ok=True)
                    temp_dest = _unique_temp_sibling(dest)
                    try:
                        shutil.move(str(source), str(temp_dest))
                        os.replace(temp_dest, dest)
                    finally:
                        if temp_dest.exists():
                            temp_dest.unlink(missing_ok=True)
                    return True
                if status in ("error", "removed"):
                    raise IosActionsError(
                        f"RayBurst 下载失败 (gid={matched.get('gid')}, status={status})"
                    )
            time.sleep(1.0)
        raise IosActionsError(
            f"等待 RayBurst 下载完成超时 ({timeout_seconds}s)"
        )

    def download_to(self, url: str, dest: Path, filename_hint: str) -> bool:
        if not self.cfg.has_credentials:
            return False
        if self.cfg.rpc_secret:
            try:
                if self._download_via_rpc(url, dest):
                    return True
            except IosActionsError:
                if not self.cfg.secret:
                    raise
        if self.cfg.secret:
            return self._download_via_extension_api(url, dest, filename_hint)
        return False


def inspect_rayburst(
    repo_root: Path | None = None, *, probe: bool = True
) -> dict[str, object]:
    """Non-blocking status check for dashboards and diagnostics."""
    try:
        cfg = resolve_rayburst_config(repo_root)
    except IosActionsError as exc:
        return {
            "enabled": True,
            "configured": False,
            "reachable": False,
            "source": "invalid",
            "detail": str(exc),
            "download_dir": "",
        }
    info: dict[str, object] = {
        "enabled": cfg.enabled,
        "configured": cfg.has_credentials,
        "reachable": False,
        "source": cfg.source,
        "port": cfg.port,
        "rpc_port": cfg.rpc_port,
        "download_dir": cfg.download_dir,
        "detail": "",
    }
    if not cfg.enabled:
        info["detail"] = "disabled"
        return info
    if not cfg.has_credentials:
        info["detail"] = "not configured"
        return info
    if not probe:
        info["detail"] = "not probed (dry-run)"
        return info
    reachable, detail = RayBurstDownloader(cfg).probe_available()
    info["reachable"] = reachable
    info["detail"] = detail
    return info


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
        try:
            with opener.open(request, timeout=timeout) as response:
                return handler.redirect_url or response.geturl() or url
        except urllib.error.HTTPError as exc:
            location = handler.redirect_url or (
                exc.headers.get("Location") if exc.headers else None
            )
            if exc.code in (301, 302, 303, 307, 308) and location:
                exc.close()
                return urllib.parse.urljoin(url, location)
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
                except IosActionsError as exc:
                    print(
                        f"WARNING: RayBurst 下载失败（{exc}），回退内置 HTTP 下载。",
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
    repo: str, rayburst: RayBurstDownloader | None = None
) -> GitHubClient:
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
                f"/repos/{repo}/actions/workflows/{WORKFLOW_FILE}",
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


def _workflow_runs(client: GitHubClient, repo: str) -> list[dict[str, object]]:
    result = client.request_json(
        "GET",
        f"/repos/{repo}/actions/workflows/{WORKFLOW_FILE}/runs"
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
) -> dict[str, object]:
    known = {run.get("id") for run in _workflow_runs(client, repo)}
    client.request_json(
        "POST",
        f"/repos/{repo}/actions/workflows/{WORKFLOW_FILE}/dispatches",
        {"ref": ref, "inputs": {"version": version, "request_id": request_id}},
    )
    log(f"已触发 {WORKFLOW_FILE} (ref={ref}, version={version}, request={request_id})")
    started = time.monotonic()
    deadline = time.monotonic() + wait_seconds
    while True:
        runs = _workflow_runs(client, repo)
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


def get_run(client: GitHubClient, repo: str, run_id: int) -> dict[str, object]:
    run = client.request_json("GET", f"/repos/{repo}/actions/runs/{run_id}")
    if not isinstance(run, dict):
        raise IosActionsError(f"无法读取 Actions run {run_id}")
    path = str(run.get("path") or "")
    if path and not path.endswith("/" + WORKFLOW_FILE) and path != WORKFLOW_FILE:
        raise IosActionsError(
            f"run {run_id} 不是 {WORKFLOW_FILE}（path={path}），拒绝处理"
        )
    return run


def wait_for_run(
    client: GitHubClient,
    repo: str,
    run_id: int,
    *,
    timeout: float = 7200.0,
    poll_seconds: float = 15.0,
) -> dict[str, object]:
    started = time.monotonic()
    last_status = ""
    last_heartbeat = started
    while True:
        run = get_run(client, repo, run_id)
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


def verify_file_digest(path: Path, digest: str | None) -> None:
    if not digest:
        return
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


def fetch_artifacts(
    client: GitHubClient,
    repo: str,
    run_id: int,
    version: str,
    engine_out: Path,
    template_dir: Path,
) -> dict[str, object]:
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
    template_dir: Path,
    run_id: int | None,
    timeout: float,
    poll_seconds: float,
    request_id: str,
    dry_run: bool,
    dispatch_only: bool = False,
    run_id_out: Path | None = None,
    client: GitHubClient | None = None,
    rayburst: RayBurstDownloader | None = None,
) -> dict[str, object]:
    version = validate_version(version)
    repo = parse_repo_slug(repo)
    ref = resolve_ref(ref)
    if run_id is not None and run_id <= 0:
        raise IosActionsError(f"无效的 Actions run id: {run_id}")
    engine_out = _ensure_under_work_out(engine_out)
    template_dir = _ensure_under_work_out(template_dir)
    if run_id_out is not None:
        run_id_out = _ensure_under_work_out(run_id_out)
    request_id = request_id or f"{time.strftime('%Y%m%d-%H%M%S')}-{os.getpid()}"
    engine_name = f"ImoutoLife-{version}-ios-arm64-unsigned"
    template_prefix = f"ImoutoLife-{version}-ios-template-"
    if dry_run:
        log("dry-run: 不会访问网络或修改文件")
        log(f"repo={repo} ref={ref} version={version} request_id={request_id}")
        if run_id is not None:
            log(f"复用已有 Actions run id={run_id}")
        else:
            log(
                f"将触发 workflow={WORKFLOW_FILE} inputs={{version: {version}, request_id: {request_id}}}"
            )
        if dispatch_only:
            log("dispatch-only: 触发后立即返回 run id，不等待或下载产物")
            if run_id_out is not None:
                log(f"run-id-out={run_id_out}")
            return {"dry_run": True, "dispatch_only": True}
        log(f"将下载 artifacts: {engine_name} (+ {template_prefix}*)")
        log(f"engine-out={engine_out}")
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
        client = resolve_client(repo, rayburst=None if dispatch_only else rayburst)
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
    )
    log(
        f"run #{run.get('run_number', run_id)} 完成: {run.get('html_url', '')}"
    )
    result = fetch_artifacts(
        client, repo, run_id, version, engine_out, template_dir
    )
    result["run_id"] = run_id
    result["run_url"] = run.get("html_url", "")
    return result


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="通过 GitHub Actions 构建 iOS 定制模板与 engine-only IPA，并下载到 work/out/"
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
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    try:
        version = validate_version(args.version or workspace_version())
        engine_out = (
            Path(args.engine_out)
            if args.engine_out
            else DEFAULT_ENGINE_DIR
            / f"ImoutoLife-{version}-ios-arm64-unsigned-engine.ipa"
        )
        template_dir = Path(args.template_dir) if args.template_dir else DEFAULT_TEMPLATE_DIR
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
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
