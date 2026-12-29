#!/usr/bin/env bash
# tools/build-shell-ios.sh - build or clippy-check the iOS arm64 wolf-shell staticlib.
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO"
if [ -f tools/env.sh ]; then
    # shellcheck disable=SC1091
    source tools/env.sh >/dev/null 2>&1
fi

export PYTHONUTF8=1
export PYTHONIOENCODING=utf-8

TARGET="aarch64-apple-ios"
VERSION=""
PROFILE="release-dist"
OUT_DIR=""
CHECK_ONLY=0
DRY_RUN=0

usage() {
    cat <<'USAGE'
Usage: tools/build-shell-ios.sh [options]

  --version <ver>               Full candidate version, including any prerelease suffix
                                (default: current build identity or workspace version)
  --profile <release-dist|release|dev>
                                Cargo build profile (default: release-dist)
  --out-dir <dir>               Optional directory to copy libwolf_shell.a into
                                (default: leave in Cargo target directory)
  --check-only                  Run cargo clippy for aarch64-apple-ios with -D warnings
  --dry-run                     Validate target/profile and print planned command
                                without invoking cargo
  -h, --help                    Show this help message
USAGE
}

die() {
    echo "error: $*" >&2
    exit 1
}

need_arg() {
    if [ "$#" -lt 2 ] || [ -z "$2" ]; then
        echo "error: option requires a non-empty value: $1" >&2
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

abs_path() {
    local raw path
    raw="$(to_posix_path "$1")"
    case "$raw" in
        /*) path="$raw" ;;
        *)  path="$REPO/$raw" ;;
    esac
    if realpath -m -- "$path" >/dev/null 2>&1; then
        realpath -m -- "$path"
    else
        printf '%s\n' "$path"
    fi
}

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

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version=*)   VERSION="${1#*=}"; [ -n "$VERSION" ] || die "--version requires a value"; shift ;;
        --version)     need_arg "$@"; VERSION="$2"; shift 2 ;;
        --profile=*)   PROFILE="${1#*=}"; [ -n "$PROFILE" ] || die "--profile requires a value"; shift ;;
        --profile)     need_arg "$@"; PROFILE="$2"; shift 2 ;;
        --out-dir=*)   OUT_DIR="${1#*=}"; [ -n "$OUT_DIR" ] || die "--out-dir requires a value"; shift ;;
        --out-dir)     need_arg "$@"; OUT_DIR="$2"; shift 2 ;;
        --check-only)  CHECK_ONLY=1; shift ;;
        --dry-run)     DRY_RUN=1; shift ;;
        -h|--help)     usage; exit 0 ;;
        *)             echo "error: unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

case "$PROFILE" in
    release-dist) ARTIFACT_DIR="release-dist"; PROFILE_ARGS=(--profile release-dist) ;;
    release)      ARTIFACT_DIR="release";      PROFILE_ARGS=(--profile release) ;;
    dev)          ARTIFACT_DIR="debug";        PROFILE_ARGS=() ;;
    *) die "--profile must be 'release-dist', 'release', or 'dev' (got: $PROFILE)" ;;
esac

if [ -n "${IMOUTO_BUILD_ID:-}" ] && [ -z "$VERSION" ]; then
    # The standalone Actions step supplies the candidate through GITHUB_ENV.
    [[ "$IMOUTO_BUILD_ID" =~ ^imouto/[a-f0-9]{40}/([^/]+)/$ ]] || die "invalid IMOUTO_BUILD_ID"
    VERSION="${BASH_REMATCH[1]}"
elif [ -z "$VERSION" ]; then
    VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/p' "$REPO/Cargo.toml" \
        | sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' \
        | head -n1)"
fi
[[ "$VERSION" =~ ^[0-9]+(\.[0-9]+){1,3}(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?$ ]] || die "invalid version: $VERSION"
HEAD_SHA="$(git rev-parse --verify HEAD)" || die "cannot resolve Git HEAD"
[[ "$HEAD_SHA" =~ ^[a-f0-9]{40}$ ]] || die "expected a full Git commit SHA"
BUILD_ID="imouto/$HEAD_SHA/$VERSION/"
[ "${IMOUTO_BUILD_ID:-$BUILD_ID}" = "$BUILD_ID" ] || die "IMOUTO_BUILD_ID does not match Git HEAD and version"
export IMOUTO_BUILD_ID="$BUILD_ID"

TARGET_ROOT="$REPO/target"
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
    TARGET_ROOT="$(abs_path "$CARGO_TARGET_DIR")"
fi
SRC_A="$TARGET_ROOT/$TARGET/$ARTIFACT_DIR/libwolf_shell.a"

ABS_OUT_DIR=""
DEST_A=""
if [ -n "$OUT_DIR" ]; then
    ABS_OUT_DIR="$(abs_path "$OUT_DIR")"
    DEST_A="$ABS_OUT_DIR/libwolf_shell.a"
fi

TARGET_INSTALLED=0
if command -v rustup >/dev/null 2>&1; then
    if rustup target list --installed | grep -Fxq "$TARGET"; then
        TARGET_INSTALLED=1
    fi
fi

if [ "$DRY_RUN" -eq 0 ]; then
    command -v rustup >/dev/null 2>&1 || die "rustup was not found on PATH"
    if [ "$TARGET_INSTALLED" -eq 0 ]; then
        echo "==> installing Rust target: $TARGET"
        rustup target add "$TARGET" || die "failed to install Rust target '$TARGET' via rustup target add"
        rustup target list --installed | grep -Fxq "$TARGET" || \
            die "Rust target '$TARGET' still not listed after rustup target add"
    fi
fi

if [ "$CHECK_ONLY" -eq 1 ]; then
    CMD=(cargo clippy -p wolf-shell --lib --target "$TARGET" "${PROFILE_ARGS[@]}" -- -D warnings)
else
    # Only staticlib: the cdylib target links libwolf_shell.dylib standalone and fails
    # on wolf_ios_*_picker symbols that belong to the Xcode ObjC host.
    CMD=(cargo rustc "${PROFILE_ARGS[@]}" --target "$TARGET" -p wolf-shell --lib --crate-type staticlib)
fi

HOST_OS="$(uname -s 2>/dev/null || echo unknown)"
echo "==> wolf-shell iOS static library ($TARGET)"
echo "    build ID    : $IMOUTO_BUILD_ID"
echo "    host        : $HOST_OS"
echo "    profile     : $PROFILE (dir=$ARTIFACT_DIR)"
echo "    check-only  : $CHECK_ONLY"
echo "    command     : ${CMD[*]}"
echo "    artifact    : $SRC_A"
if [ -n "$ABS_OUT_DIR" ]; then
    echo "    copy to     : $DEST_A"
fi

if [ "$DRY_RUN" -eq 1 ]; then
    if [ "$TARGET_INSTALLED" -eq 1 ]; then
        echo "    rust target : $TARGET installed"
    else
        echo "    rust target : $TARGET not installed (would run: rustup target add $TARGET)"
    fi
    if command -v xcodebuild >/dev/null 2>&1; then
        echo "    xcodebuild  : $(command -v xcodebuild)"
    else
        echo "    xcodebuild  : not on PATH (required for non-dry-run macOS Xcode builds)"
    fi
    echo "dry-run: exiting without executing cargo or copying artifacts."
    exit 0
fi

[ "$HOST_OS" = "Darwin" ] || die "building libwolf_shell.a for $TARGET requires macOS with Xcode (current host: $HOST_OS)"
command -v cargo >/dev/null 2>&1 || die "cargo was not found on PATH"

"${CMD[@]}"

if [ "$CHECK_ONLY" -eq 1 ]; then
    echo "ok: clippy check passed for $TARGET (profile=$PROFILE)"
    exit 0
fi

[ -s "$SRC_A" ] || die "expected static library missing or empty after cargo build: $SRC_A"
xcrun lipo "$SRC_A" -verify_arch arm64 || die "static library is missing arm64: $SRC_A"
echo "==> verified arm64 static library"

FINAL_A="$SRC_A"
if [ -n "$ABS_OUT_DIR" ]; then
    mkdir -p "$ABS_OUT_DIR"
    if [ "$(abs_path "$SRC_A")" != "$(abs_path "$DEST_A")" ]; then
        cp -f -- "$SRC_A" "$DEST_A"
    fi
    [ -s "$DEST_A" ] || die "failed to copy static library to: $DEST_A"
    FINAL_A="$DEST_A"
fi

SIZE_BYTES="$(file_size_bytes "$FINAL_A")"
SHA256="$(file_sha256 "$FINAL_A")"
echo "built $FINAL_A ($SIZE_BYTES bytes, sha256=$SHA256)"
