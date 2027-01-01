"""Modular front-end package for ``tools/package_tui.py``.

All patchable globals (``REPO_ROOT``, ``WORK_OUT``, ``find_bash``, ``run_command``,
etc.) are looked up through ``host()`` so tests that call
``mock.patch.object(package_tui, ...)`` continue to work identically.
"""

from __future__ import annotations

from types import ModuleType
from typing import Any

_HOST: ModuleType | None = None


def set_host(module: ModuleType) -> None:
    """Register the top-level ``package_tui`` facade module."""
    global _HOST
    _HOST = module


def host() -> Any:
    """Return the registered facade module (raises only if uninitialized)."""
    if _HOST is None:
        raise RuntimeError("package_tui host module has not been registered")
    return _HOST
