#!/usr/bin/env python3
"""Interactive TUI and command-line front-end for the pure Rust shell packagers.

This thin facade delegates all implementation to ``tools/package/tui/`` while
preserving backwards-compatible imports, CLI flags, and ``mock.patch.object``
hooks used by existing tests and scripts.
"""

from __future__ import annotations

import platform
import shutil
import subprocess
import sys
import time
from pathlib import Path

_PACKAGE_DIR = Path(__file__).resolve().parent / "package"
if str(_PACKAGE_DIR) not in sys.path:
    sys.path.insert(0, str(_PACKAGE_DIR))

if sys.version_info < (3, 9):
    print("error: Python 3.9 or newer is required for tools/package_tui.py")
    raise SystemExit(2)

import artifact_verify  # noqa: E402
import build_manifest  # noqa: E402
import env_probe  # noqa: E402
import ios_actions  # noqa: E402
import linux_actions  # noqa: E402
import linux_bundle  # noqa: E402
import macos_actions  # noqa: E402
import macos_bundle  # noqa: E402

from tui import set_host as _set_tui_host  # noqa: E402
from tui.cli import main, parse_args  # noqa: E402
from tui.env import (  # noqa: E402
    _is_wsl_bash_shim,
    check_nsis_health,
    collect_environment,
    data_root_ok,
    discover_ios_engine_ipas,
    find_android_ndk,
    find_android_release_keystore,
    find_bash,
    find_delta_source,
    find_ios_font,
    find_jdk,
    find_makensis,
    find_media_pack,
    find_media_raw,
    find_reusable_media_pak,
    injection_data_root,
    inspect_actions_workflows,
    inspect_delta_status,
    inspect_docker_env,
    inspect_git_info,
    inspect_github_env,
    inspect_media_pak_status,
    inspect_ohos_env,
    load_android_release_signing,
    packaged_data_root,
    pillow_version,
    shell_path,
    to_posix_path,
)
from tui.matrix import PlatformStatus, detect_sha_mismatch, inspect_six_matrix  # noqa: E402
from tui.menu import (  # noqa: E402
    _advanced_menu_loop,
    _pause_return,
    _print_advanced_menu,
    _print_single_platform_menu,
    _single_platform_loop,
    interactive_loop,
    print_menu,
)
from tui.model import (  # noqa: E402
    ALL_PROFILE_CHOICES,
    CANCELLED,
    CONFIG_PATH,
    DEFAULT_DATA_ROOT,
    DELTA_REPORT_SCHEMA,
    LOG_DIR,
    MACROS,
    MB,
    MEDIA_PREFIXES,
    PROFILES,
    RELEASE,
    REPO_ROOT,
    SIX_PLATFORMS,
    VERSION_RE,
    WORK_OUT,
    Artifact,
    CheckSummary,
    Command,
    Options,
    Profile,
    _WSL_BASH_RE,
    _config_lock,
    _safe_message,
    fmt_mib,
    format_command,
    is_valid_version,
    load_config,
    rel,
    resolve_data_root,
    save_config,
    user_path,
    workspace_version,
)
from tui.planner import (  # noqa: E402
    _candidate_path,
    _desktop_binary,
    _desktop_commands,
    _desktop_preflight,
    _ios_identity_args,
    _print_candidate_plan,
    _reuse_binary,
    _scan_player_saves,
    append_option,
    build_commands,
    expand_profile,
    expected_ios_engine_ipa,
    expected_ios_output,
    preflight,
    print_plan,
    reused_desktops,
    write_ios_checksums,
)
from tui.runner import (  # noqa: E402
    _build_ios_dispatch_command,
    _check_desktop_options,
    _kill_process_tree,
    _pending_ios_run_path,
    _run_profile,
    extract_failure_diagnostics,
    run_command,
    run_deep_diagnostics,
    run_integrity_repair,
    run_profile,
)
from tui.ui import (  # noqa: E402
    HAS_RICH,
    UI,
    Console,
    _choose_ios_ipa_interactive,
    _delta_summary_text,
    _print_menu_items,
    _rayburst_summary_text,
    _read_masked_secret_win32,
    configure_rayburst_interactive,
    edit_config_interactive,
    interactive_options,
    print_environment,
    print_profile_table,
    prompt,
    prompt_secret,
    prompt_yes,
    render_dashboard,
    render_six_matrix,
    rich_escape,
)
from tui.verify import (  # noqa: E402
    _verify_manifest,
    archive_specs,
    run_release_audit_for_profiles,
    run_six_matrix_audit,
    run_verify_all,
    specs_for_profiles,
    verify_checksums,
    verify_many,
    verify_specs,
)

# Re-exported helper aliases for existing tests and diagnostics.
_msys_to_native = env_probe._msys_to_native
_version_sort_key = env_probe._version_sort_key
_windows_drive_roots = env_probe._windows_drive_roots
_is_valid_ndk_dir = env_probe._is_valid_ndk_dir
_ndk_revision = env_probe._ndk_revision
_android_sdk_roots = env_probe._android_sdk_roots
_is_valid_android_sdk_dir = env_probe._is_valid_android_sdk_dir
find_android_sdk = env_probe.find_android_sdk
rust_target_installed = env_probe.rust_target_installed
check_magic = artifact_verify.check_magic
hash_file = artifact_verify.hash_file
check_low_integrity = artifact_verify.check_low_integrity


def _reconfigure_stdout() -> None:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8", errors="replace")  # type: ignore[attr-defined]
        except (AttributeError, ValueError):
            pass


_reconfigure_stdout()
_set_tui_host(sys.modules[__name__])


if __name__ == "__main__":
    raise SystemExit(main())
