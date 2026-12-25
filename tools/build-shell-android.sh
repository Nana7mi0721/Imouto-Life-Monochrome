#!/usr/bin/env bash
# tools/build-shell-android.sh - build or clippy-check the Android arm64-v8a wolf-shell cdylib.
#
# Usage:
#   tools/build-shell-android.sh                              # dev build -> jniLibs/arm64-v8a
#   tools/build-shell-android.sh --profile release-dist       # shipped release-dist build
#   tools/build-shell-android.sh --out-dir <DIR>              # custom jniLibs output directory
#   tools/build-shell-android.sh --check-only                 # cargo clippy for aarch64-linux-android
#   tools/build-shell-android.sh --dry-run                    # print resolved toolchain and command
#   tools/build-shell-android.sh -h | --help                  # show usage
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO"
if [ -f tools/env.sh ]; then
    # shellcheck disable=SC1091
    source tools/env.sh >/dev/null 2>&1
fi

TARGET="aarch64-linux-android"
API_LEVEL="26"
PROFILE="dev"
OUT_DIR="android-shell/app/src/main/jniLibs/arm64-v8a"
CHECK_ONLY=0
DRY_RUN=0

usage() {
    cat <<'USAGE'
Usage: tools/build-shell-android.sh [options]

  --profile <dev|release-dist>  Cargo build profile (default: dev)
  --out-dir <dir>               Destination directory for libwolf_shell.so
                                (default: android-shell/app/src/main/jniLibs/arm64-v8a)
  --check-only                  Run cargo clippy -p wolf-shell --lib --target aarch64-linux-android -- -D warnings
  --dry-run                     Print resolved NDK toolchain, cargo command, and paths without building
  -h, --help                    Show this help message
USAGE
}

die() {
    echo "error: $*" >&2
    exit 1
}

need_arg() {
    if [ "$#" -lt 2 ]; then
        echo "error: option requires a value: $1" >&2
        exit 2
    fi
}

to_posix_path() {
    local raw="$1"
    [ -n "$raw" ] || return 0
    if command -v cygpath >/dev/null 2>&1; then
        cygpath -u "$raw"
    else
        printf '%s\n' "$raw"
    fi
}

to_native_path() {
    local raw="$1"
    [ -n "$raw" ] || return 0
    if command -v cygpath >/dev/null 2>&1; then
        cygpath -w "$raw"
    else
        printf '%s\n' "$raw"
    fi
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --profile)
            need_arg "$@"
            PROFILE="$2"
            shift 2
            ;;
        --profile=*)
            PROFILE="${1#*=}"
            shift
            ;;
        --out-dir)
            need_arg "$@"
            OUT_DIR="$2"
            shift 2
            ;;
        --out-dir=*)
            OUT_DIR="${1#*=}"
            shift
            ;;
        --check-only)
            CHECK_ONLY=1
            shift
            ;;
        --dry-run)
            DRY_RUN=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "error: unknown option: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

case "$PROFILE" in
    dev|release-dist) ;;
    *) die "--profile must be 'dev' or 'release-dist' (got: $PROFILE)" ;;
esac

[ -n "$OUT_DIR" ] || die "--out-dir must not be empty"

if [[ "$OUT_DIR" = /* ]]; then
    ABS_OUT_DIR="$OUT_DIR"
else
    ABS_OUT_DIR="$REPO/$OUT_DIR"
fi

# Detect host prebuilt directory inside an Android NDK installation.
ndk_toolchain_bin_for() {
    local ndk_dir="$1"
    local host_tag
    for host_tag in windows-x86_64 linux-x86_64 darwin-arm64 darwin-x86_64; do
        if [ -d "$ndk_dir/toolchains/llvm/prebuilt/$host_tag/bin" ]; then
            printf '%s\n' "$ndk_dir/toolchains/llvm/prebuilt/$host_tag/bin"
            return 0
        fi
    done
    return 1
}

is_valid_ndk_dir() {
    local dir="$1"
    [ -n "$dir" ] && ndk_toolchain_bin_for "$dir" >/dev/null 2>&1
}

pick_latest_ndk_glob() {
    local base_dir="$1"
    local prefix="${2:-}"
    local candidates=()
    local d
    [ -d "$base_dir" ] || return 1
    shopt -s nullglob
    for d in "$base_dir"/${prefix}*; do
        if is_valid_ndk_dir "$d"; then
            candidates+=("$d")
        fi
    done
    shopt -u nullglob
    if [ "${#candidates[@]}" -eq 0 ]; then
        return 1
    fi
    printf '%s\n' "${candidates[@]}" | sort -V | tail -n1
}

find_ndk() {
    local raw candidate sdk_dir found

    for raw in "${ANDROID_NDK_HOME:-}" "${ANDROID_NDK_ROOT:-}"; do
        [ -n "$raw" ] || continue
        candidate="$(to_posix_path "$raw")"
        if is_valid_ndk_dir "$candidate"; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done

    for raw in "${ANDROID_SDK_ROOT:-}" "${ANDROID_HOME:-}"; do
        [ -n "$raw" ] || continue
        sdk_dir="$(to_posix_path "$raw")"
        if found="$(pick_latest_ndk_glob "$sdk_dir/ndk" "")"; then
            printf '%s\n' "$found"
            return 0
        fi
    done

    if found="$(pick_latest_ndk_glob "/d/Program/Android/Sdk/ndk" "")"; then
        printf '%s\n' "$found"
        return 0
    fi

    for raw in "${PROGRAMDATA:-}"; do
        [ -n "$raw" ] || continue
        if found="$(pick_latest_ndk_glob "$(to_posix_path "$raw")/android-sdk/ndk" "")"; then
            printf '%s\n' "$found"
            return 0
        fi
    done

    if found="$(pick_latest_ndk_glob "/d/ProgramData/android-sdk/ndk" "")"; then
        printf '%s\n' "$found"
        return 0
    fi

    if [ -n "${LOCALAPPDATA:-}" ]; then
        if found="$(pick_latest_ndk_glob "$(to_posix_path "$LOCALAPPDATA")/Android/Sdk/ndk" "")"; then
            printf '%s\n' "$found"
            return 0
        fi
    fi

    if found="$(pick_latest_ndk_glob "$REPO/work/out/tools" "android-ndk")"; then
        printf '%s\n' "$found"
        return 0
    fi

    return 1
}

# 1. Verify Rust target is installed (skip hard fail only in dry-run? No, always verify).
if ! rustup target list --installed | grep -Fxq "$TARGET"; then
    die "Rust target '$TARGET' is not installed. Run: rustup target add $TARGET"
fi

# 2. Locate Android NDK and resolve clang / ar / linker paths.
NDK_DIR=""
if ! NDK_DIR="$(find_ndk)"; then
    cat >&2 <<'EOF'
error: Android NDK was not found.

Searched in order:
  1. $ANDROID_NDK_HOME / $ANDROID_NDK_ROOT
  2. $ANDROID_SDK_ROOT/ndk/* / $ANDROID_HOME/ndk/*
  3. /d/Program/Android/Sdk/ndk/*
  4. $PROGRAMDATA/android-sdk/ndk/* / /d/ProgramData/android-sdk/ndk/*
  5. $LOCALAPPDATA/Android/Sdk/ndk/*
  6. work/out/tools/android-ndk*
EOF
    exit 1
fi

TOOLCHAIN_BIN="$(ndk_toolchain_bin_for "$NDK_DIR")"
IS_WIN_HOST=0
case "$TOOLCHAIN_BIN" in
    */windows-x86_64/bin) IS_WIN_HOST=1 ;;
esac

pick_tool() {
    local candidate
    for candidate in "$@"; do
        if [ -f "$candidate" ]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

if [ "$IS_WIN_HOST" -eq 1 ]; then
    CLANG_CC="$(pick_tool \
        "$TOOLCHAIN_BIN/${TARGET}${API_LEVEL}-clang.cmd" \
        "$TOOLCHAIN_BIN/${TARGET}${API_LEVEL}-clang.exe" \
        "$TOOLCHAIN_BIN/${TARGET}${API_LEVEL}-clang")" \
        || die "NDK clang wrapper not found for API $API_LEVEL in: $TOOLCHAIN_BIN"
    CLANG_CXX="$(pick_tool \
        "$TOOLCHAIN_BIN/${TARGET}${API_LEVEL}-clang++.cmd" \
        "$TOOLCHAIN_BIN/${TARGET}${API_LEVEL}-clang++.exe" \
        "$TOOLCHAIN_BIN/${TARGET}${API_LEVEL}-clang++")" \
        || die "NDK clang++ wrapper not found for API $API_LEVEL in: $TOOLCHAIN_BIN"
    LLVM_AR="$(pick_tool "$TOOLCHAIN_BIN/llvm-ar.exe" "$TOOLCHAIN_BIN/llvm-ar")" \
        || die "NDK llvm-ar not found in: $TOOLCHAIN_BIN"
    LLVM_RANLIB="$(pick_tool "$TOOLCHAIN_BIN/llvm-ranlib.exe" "$TOOLCHAIN_BIN/llvm-ranlib" || true)"
else
    CLANG_CC="$(pick_tool "$TOOLCHAIN_BIN/${TARGET}${API_LEVEL}-clang")" \
        || die "NDK clang wrapper not found for API $API_LEVEL in: $TOOLCHAIN_BIN"
    CLANG_CXX="$(pick_tool "$TOOLCHAIN_BIN/${TARGET}${API_LEVEL}-clang++")" \
        || die "NDK clang++ wrapper not found for API $API_LEVEL in: $TOOLCHAIN_BIN"
    LLVM_AR="$(pick_tool "$TOOLCHAIN_BIN/llvm-ar")" \
        || die "NDK llvm-ar not found in: $TOOLCHAIN_BIN"
    LLVM_RANLIB="$(pick_tool "$TOOLCHAIN_BIN/llvm-ranlib" || true)"
fi

CC_EXPORT="$(to_native_path "$CLANG_CC")"
CXX_EXPORT="$(to_native_path "$CLANG_CXX")"
AR_EXPORT="$(to_native_path "$LLVM_AR")"

export CC_aarch64_linux_android="$CC_EXPORT"
export CXX_aarch64_linux_android="$CXX_EXPORT"
export AR_aarch64_linux_android="$AR_EXPORT"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_EXPORT"
if [ -n "$LLVM_RANLIB" ]; then
    export RANLIB_aarch64_linux_android="$(to_native_path "$LLVM_RANLIB")"
fi

# 3. Assemble cargo command and artifact paths.
if [ "$PROFILE" = "release-dist" ]; then
    ARTIFACT_DIR="release-dist"
    PROFILE_ARGS=("--profile" "release-dist")
else
    ARTIFACT_DIR="debug"
    PROFILE_ARGS=()
fi

SRC_SO="$REPO/target/$TARGET/$ARTIFACT_DIR/libwolf_shell.so"
DEST_SO="$ABS_OUT_DIR/libwolf_shell.so"

if [ "$CHECK_ONLY" -eq 1 ]; then
    CMD=(cargo clippy -p wolf-shell --lib --target "$TARGET" "${PROFILE_ARGS[@]}" -- -D warnings)
else
    CMD=(cargo build -p wolf-shell --lib --target "$TARGET" "${PROFILE_ARGS[@]}")
fi

echo "==> Android NDK:   $NDK_DIR"
echo "==> Toolchain bin: $TOOLCHAIN_BIN"
echo "==> Target:        $TARGET (API $API_LEVEL, profile=$PROFILE)"
echo "==> CC:            $CC_aarch64_linux_android"
echo "==> CXX:           $CXX_aarch64_linux_android"
echo "==> AR:            $AR_aarch64_linux_android"
echo "==> Linker:        $CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER"
echo "==> Command:       ${CMD[*]}"
if [ "$CHECK_ONLY" -eq 0 ]; then
    echo "==> Output:        $SRC_SO -> $DEST_SO"
fi

if [ "$DRY_RUN" -eq 1 ]; then
    echo "dry-run: exiting without executing cargo or copying artifacts."
    exit 0
fi

# 4. Run clippy or build.
"${CMD[@]}"

if [ "$CHECK_ONLY" -eq 1 ]; then
    echo "ok: clippy check passed for $TARGET (profile=$PROFILE)"
    exit 0
fi

[ -f "$SRC_SO" ] || die "expected build output not found: $SRC_SO"

mkdir -p "$ABS_OUT_DIR"
cp -f -- "$SRC_SO" "$DEST_SO"

file_size_bytes() {
    local f="$1"
    if stat -c%s "$f" >/dev/null 2>&1; then
        stat -c%s "$f"
    elif stat -f%z "$f" >/dev/null 2>&1; then
        stat -f%z "$f"
    else
        wc -c < "$f" | tr -d ' '
    fi
}

file_sha256() {
    local f="$1"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$f" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$f" | awk '{print $1}'
    elif command -v openssl >/dev/null 2>&1; then
        openssl dgst -sha256 "$f" | awk '{print $NF}'
    else
        printf 'unavailable\n'
    fi
}

SIZE_BYTES="$(file_size_bytes "$DEST_SO")"
SHA256="$(file_sha256 "$DEST_SO")"
echo "built $DEST_SO ($SIZE_BYTES bytes, sha256=$SHA256)"
