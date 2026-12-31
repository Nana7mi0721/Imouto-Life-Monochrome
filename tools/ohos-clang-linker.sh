#!/usr/bin/env bash
# Linker wrapper for Cargo target `aarch64-unknown-linux-ohos`.
# Resolves clang and sysroot from OHOS_SDK_HOME (or DEVECO_SDK_HOME / DEVECO_HOME).
set -euo pipefail

resolve_ohos_root() {
    local candidate
    for candidate in \
        "${OHOS_SDK_HOME:-}" \
        "${DEVECO_SDK_HOME:+${DEVECO_SDK_HOME}/default/openharmony}" \
        "${DEVECO_SDK_HOME:+${DEVECO_SDK_HOME}/openharmony}" \
        "${DEVECO_SDK_HOME:-}" \
        "${DEVECO_HOME:+${DEVECO_HOME}/sdk/default/openharmony}" \
        "${DEVECO_HOME:+${DEVECO_HOME}/sdk/openharmony}"; do
        if [[ -n "$candidate" ]]; then
            if command -v cygpath >/dev/null 2>&1; then
                candidate="$(cygpath -u "$candidate")"
            fi
            if [[ -d "$candidate/native/sysroot/usr/lib/aarch64-linux-ohos" ]]; then
                printf '%s\n' "$candidate"
                return 0
            fi
        fi
    done
    return 1
}

OHOS_ROOT="$(resolve_ohos_root)" || {
    printf '%s\n' 'error: OHOS_SDK_HOME (or DEVECO_SDK_HOME/DEVECO_HOME) does not point to a valid OHOS SDK with native/sysroot' >&2
    exit 1
}

LLVM_BIN="$OHOS_ROOT/native/llvm/bin"
CLANG="$LLVM_BIN/clang.exe"
if [[ ! -x "$CLANG" ]]; then
    CLANG="$LLVM_BIN/clang"
fi
if [[ ! -x "$CLANG" ]]; then
    printf 'error: clang not found under %s\n' "$LLVM_BIN" >&2
    exit 1
fi

SYSROOT="$OHOS_ROOT/native/sysroot"
if command -v cygpath >/dev/null 2>&1; then
    CLANG_SYSROOT="$(cygpath -w "$SYSROOT")"
else
    CLANG_SYSROOT="$SYSROOT"
fi

# Pass Windows-style sysroot path to clang.exe on MSYS/Git Bash so LLD finds sysroot libs cleanly.
exec "$CLANG" \
    --target=aarch64-linux-ohos \
    --sysroot="$CLANG_SYSROOT" \
    -D__MUSL__ \
    -fuse-ld=lld \
    "$@"
