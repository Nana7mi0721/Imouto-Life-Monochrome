#!/usr/bin/env python3
"""Download pre-signed URLs via a local loopback RayBurst instance.

Supports both the silent aria2 JSON-RPC interface (default port 29100) and
the Extension API (default port 29110, which shows a desktop confirmation
dialog). Only loopback hosts are accepted and secrets are never logged.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import time
import urllib.error
import urllib.request
import uuid
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
RAYBURST_CONFIG_REL = "work/out/rayburst.json"
RAYBURST_DEFAULT_HOST = "127.0.0.1"
RAYBURST_DEFAULT_PORT = 29110
RAYBURST_DEFAULT_RPC_PORT = 29100
RAYBURST_LOOPBACK_HOSTS = frozenset(("127.0.0.1", "localhost", "::1"))


class RayBurstError(RuntimeError):
    """A user-facing RayBurst configuration or download failure."""


def _default_log(message: str) -> None:
    print(f"==> {message}", flush=True)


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
        raise RayBurstError(f"拒绝通过符号链接写入凭据文件: {path}")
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
                raise RayBurstError("无法确定当前 Windows 用户，拒绝写入未限制权限的凭据文件")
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
                raise RayBurstError(f"通过 icacls.exe 限制凭据文件 ACL 失败: {exc}") from exc
            if proc.returncode != 0:
                raise RayBurstError(f"icacls.exe 返回错误码 {proc.returncode}")
            if tmp_path.is_symlink():
                raise RayBurstError(f"拒绝通过符号链接写入凭据: {tmp_path}")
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
            raise RayBurstError(f"拒绝通过符号链接替换凭据文件: {path}")
        os.replace(tmp_path, path)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise


def _path_within(path: Path, root: Path) -> bool:
    resolved = path.resolve()
    root_resolved = root.resolve()
    return resolved == root_resolved or root_resolved in resolved.parents


def _validate_loopback_host(
    raw_host: str, *, error_cls: type[Exception] = RayBurstError
) -> str:
    stripped = (raw_host or "").strip()
    bare = (
        stripped[1:-1]
        if stripped.startswith("[") and stripped.endswith("]")
        else stripped
    )
    if bare.lower() not in RAYBURST_LOOPBACK_HOSTS:
        raise error_cls(f"拒绝非回环 RayBurst 地址: {raw_host!r}")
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
            raise RayBurstError(f"无效的 RayBurst 端口: {explicit_port!r}")
        cfg.port = port
    if explicit_rpc_secret.strip():
        cfg.rpc_secret = explicit_rpc_secret.strip()
        sources.append("cli")
    if explicit_rpc_port is not None:
        port = _valid_port(explicit_rpc_port)
        if port is None:
            raise RayBurstError(f"无效的 RayBurst RPC 端口: {explicit_rpc_port!r}")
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
        raise RayBurstError(f"无效的 RayBurst 端口: {port!r}")
    validated_rpc_port = _valid_port(rpc_port)
    if validated_rpc_port is None:
        raise RayBurstError(f"无效的 RayBurst RPC 端口: {rpc_port!r}")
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


def _sanitize_error_detail(
    detail: object, secrets: tuple[str, ...] | list[str] = (), *, max_len: int = 240
) -> str:
    """Redact credentials and URL query strings from error details."""
    text = re.sub(r"[\r\n]+", " ", str(detail)).strip()
    for secret in sorted((s for s in secrets if s), key=len, reverse=True):
        text = text.replace(secret, "[REDACTED]")
    text = re.sub(r"(?i)\bBearer\s+[^\s\"',;]+", "Bearer [REDACTED]", text)
    text = re.sub(r"(?i)\btoken:[^\s\"',;]+", "token:[REDACTED]", text)
    text = re.sub(
        r"([A-Za-z][A-Za-z0-9+.-]*://[^\s\"'<>?#]+)\?[^\s\"'<>#]*",
        r"\1?[REDACTED]",
        text,
    )
    text = re.sub(
        r"(?<=[A-Za-z0-9._~/-])\?(?:[A-Za-z0-9._~%-]+=[A-Za-z0-9._~%&=+-]*)",
        "?[REDACTED]",
        text,
    )
    if len(text) > max_len:
        text = text[: max_len - 3] + "..."
    return text


class _NoRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Reject all 3xx redirects so loopback secrets are never replayed."""

    def redirect_request(
        self,
        req: urllib.request.Request,
        fp: object,
        code: int,
        msg: str,
        headers: object,
        newurl: str,
    ) -> urllib.request.Request | None:
        raise urllib.error.HTTPError(
            req.full_url,
            code,
            f"redirect disallowed ({msg})",
            headers,  # type: ignore[arg-type]
            fp,  # type: ignore[arg-type]
        )


class RayBurstDownloader:
    """Download pre-signed artifact URLs via local RayBurst RPC or Extension API."""

    def __init__(
        self,
        cfg: RayBurstConfig,
        *,
        error_cls: type[Exception] = RayBurstError,
        log_fn: Callable[[str], None] = _default_log,
    ) -> None:
        self._error_cls = error_cls
        self._log = log_fn
        cfg.host = _validate_loopback_host(cfg.host, error_cls=error_cls)
        self.cfg = cfg
        # Loopback-only client: bypass system proxies and never follow redirects.
        self._opener = urllib.request.build_opener(
            urllib.request.ProxyHandler({}),
            _NoRedirectHandler(),
        )

    def _secrets(self) -> tuple[str, str]:
        return (self.cfg.secret, self.cfg.rpc_secret)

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
            with self._opener.open(request, timeout=timeout) as response:
                raw = response.read().decode("utf-8", errors="replace")
                return json.loads(raw) if raw.strip() else {}
        except urllib.error.HTTPError as exc:
            detail = _sanitize_error_detail(
                exc.read().decode("utf-8", errors="replace").strip(),
                self._secrets(),
            )
            exc.close()
            raise self._error_cls(
                f"RayBurst Extension API {method} {path} 失败 (HTTP {exc.code}): {detail}"
            ) from None
        except (urllib.error.URLError, TimeoutError, ValueError) as exc:
            detail = _sanitize_error_detail(exc, self._secrets())
            raise self._error_cls(
                f"RayBurst Extension API {method} {path} 错误: {detail}"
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
            with self._opener.open(request, timeout=timeout) as response:
                parsed = json.loads(response.read().decode("utf-8", errors="replace"))
        except urllib.error.HTTPError as exc:
            detail = _sanitize_error_detail(
                exc.read().decode("utf-8", errors="replace").strip(),
                self._secrets(),
            )
            exc.close()
            raise self._error_cls(
                f"RayBurst RPC {method} 失败 (HTTP {exc.code}): {detail}"
            ) from None
        except (urllib.error.URLError, TimeoutError, ValueError) as exc:
            detail = _sanitize_error_detail(exc, self._secrets())
            raise self._error_cls(f"RayBurst RPC {method} 错误: {detail}") from None
        if isinstance(parsed, dict) and parsed.get("error"):
            detail = _sanitize_error_detail(parsed["error"], self._secrets())
            raise self._error_cls(f"RayBurst RPC {method} 错误: {detail}")
        return parsed.get("result") if isinstance(parsed, dict) else parsed

    def check_capabilities(self) -> dict[str, object]:
        data = self._ext_request("GET", "/downloads/capabilities", timeout=3.0)
        if not isinstance(data, dict) or data.get("product") != "rayburst":
            raise self._error_cls(f"RayBurst capabilities 响应异常: {data!r}")
        return data

    def probe_available(self) -> tuple[bool, str]:
        if not self.cfg.has_credentials:
            return False, "not configured"
        if self.cfg.rpc_secret:
            try:
                version = self._rpc_call("aria2.getVersion", [], timeout=2.0)
                if isinstance(version, dict):
                    return True, f"rpc:{self.cfg.rpc_port}"
            except (RayBurstError, self._error_cls):
                pass
        if self.cfg.secret:
            try:
                caps = self.check_capabilities()
                return True, f"ext:{self.cfg.port} (v{caps.get('protocolVersion', '?')})"
            except (RayBurstError, self._error_cls) as exc:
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
                raise self._error_cls(
                    f"RayBurst RPC aria2.addUri 未返回 gid: {gid!r}"
                )
            self._log(f"RayBurst RPC 任务已排队 (gid={gid}) -> {dest}")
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
                                raise self._error_cls(
                                    f"拒绝 RayBurst RPC 符号链接输出: {source}"
                                )
                            allowed_roots = [dest.parent]
                            if self.cfg.download_dir:
                                allowed_roots.append(Path(self.cfg.download_dir))
                            if not any(
                                _path_within(source, root) for root in allowed_roots
                            ):
                                raise self._error_cls(
                                    f"拒绝下载目录之外的 RayBurst RPC 文件: {source}"
                                )
                            if source.is_file() and source.stat().st_size > 0:
                                if source.resolve() == temp_dest.resolve():
                                    os.replace(temp_dest, dest)
                                else:
                                    shutil.move(str(source), str(temp_dest))
                                    os.replace(temp_dest, dest)
                                return True
                        raise self._error_cls(
                            f"RayBurst RPC 任务 {gid} 已完成但文件不存在: {dest}"
                        )
                    if status in ("error", "removed"):
                        raise self._error_cls(
                            f"RayBurst RPC 任务 {gid} 失败 (status={status}): "
                            f"{info.get('errorMessage') or 'unknown'}"
                        )
                time.sleep(1.0)
            raise self._error_cls(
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
        self._log(f"提交下载任务到 RayBurst Extension API ({self.base_url})…")
        response = self._ext_request("POST", "/add", payload, timeout=130.0)
        if not isinstance(response, dict):
            raise self._error_cls(f"RayBurst /add 响应异常: {response!r}")
        action = str(response.get("action") or "")
        gid = str(response.get("gid") or "")
        if action == "cancelled":
            raise self._error_cls("RayBurst 下载在桌面弹窗中被取消")
        if action == "fallback":
            raise self._error_cls(
                f"RayBurst 要求回退浏览器下载: {response.get('reason') or 'unknown'}"
            )
        if action not in ("added", "accepted"):
            raise self._error_cls(f"RayBurst /add 返回未知动作: {response!r}")

        self._log(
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
                        raise self._error_cls(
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
                    raise self._error_cls(
                        f"RayBurst 下载失败 (gid={matched.get('gid')}, status={status})"
                    )
            time.sleep(1.0)
        raise self._error_cls(
            f"等待 RayBurst 下载完成超时 ({timeout_seconds}s)"
        )

    def download_to(self, url: str, dest: Path, filename_hint: str) -> bool:
        if not self.cfg.has_credentials:
            return False
        if self.cfg.rpc_secret:
            try:
                if self._download_via_rpc(url, dest):
                    return True
            except (RayBurstError, self._error_cls):
                if not self.cfg.secret:
                    raise
        if self.cfg.secret:
            return self._download_via_extension_api(url, dest, filename_hint)
        return False


def inspect_rayburst(
    repo_root: Path | None = None,
    *,
    probe: bool = True,
    downloader_cls: type[RayBurstDownloader] | None = None,
) -> dict[str, object]:
    """Non-blocking status check for dashboards and diagnostics."""
    try:
        cfg = resolve_rayburst_config(repo_root)
    except RayBurstError as exc:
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
    cls = RayBurstDownloader if downloader_cls is None else downloader_cls
    reachable, detail = cls(cfg).probe_available()
    info["reachable"] = reachable
    info["detail"] = detail
    return info
