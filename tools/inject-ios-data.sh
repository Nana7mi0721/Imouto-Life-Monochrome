#!/usr/bin/env bash
# tools/inject-ios-data.sh - inject private Data into an unsigned iOS IPA.
#
# Windows-friendly wrapper around tools/package/ios_inject_data.py. It uses
# Python's zipfile module and does not require the zip CLI.
#
# Usage:
#   tools/inject-ios-data.sh <engine-only.ipa> <Data> [--font FILE] [--out FILE]
#          [--expected-version VERSION] [--force] [--no-clean-text] [--skip-build]
#
# The Data argument may be a release package output that was played locally.
# Before injection it is restaged from release-data.manifest with a clean
# System.sav and the existing media.pak, so local saves never enter the IPA.
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO"
source tools/env.sh >/dev/null 2>&1

PYTHON="${PYTHON_BIN:-}"
if [ -z "$PYTHON" ]; then
    PYTHON="$(command -v python 2>/dev/null || command -v python3 2>/dev/null || true)"
fi
[ -n "$PYTHON" ] || {
    echo "error: Python 3 was not found; set PYTHON_BIN or install Python 3." >&2
    exit 1
}
"$PYTHON" -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 8) else 1)' || {
    echo "error: Python 3.8 or newer is required: $PYTHON" >&2
    exit 1
}

die() {
    echo "error: $*" >&2
    exit 1
}

HAS_GNU_REALPATH_M=0
if realpath -m -- / >/dev/null 2>&1; then
    HAS_GNU_REALPATH_M=1
fi

resolve_path() {
    if [ "$HAS_GNU_REALPATH_M" -eq 1 ]; then
        realpath -m -- "$1"
    else
        "$PYTHON" -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$1"
    fi
}

WORK_OUT_ROOT="$(resolve_path "$REPO/work/out")"
safe_rm_rf_work_out() {
    local target
    target="$(resolve_path "$1")"
    case "$target" in
        "$WORK_OUT_ROOT"|"$WORK_OUT_ROOT/")
            die "refusing to delete work/out root: $target" ;;
        "$WORK_OUT_ROOT/"*)
            rm -rf -- "$target" ;;
        *)
            die "refusing to delete outside work/out: $target" ;;
    esac
}

usage() {
    cat <<'USAGE'
Usage: tools/inject-ios-data.sh <engine-only.ipa> <Data> [options]

  --font FILE        copy FILE to Data/NotoSansCJKsc-Bold.otf
  --out FILE         output IPA (default: <input>-full.ipa)
  --expected-version VERSION
                     require this full candidate version for renamed IPA files
  --force            replace an existing output
  --no-clean-text    keep the staged display strings byte-for-byte
  --skip-build       reuse target/release/wolf-cli(.exe) instead of building it
                     (wrapper-only; not passed to ios_inject_data.py)
  -h, --help         show this help
USAGE
}

CLEAN_TEXT=1
SKIP_BUILD=0
CLEAN_DATA_STAGE=""
CLEAN_CLI="${WOLF_CLI_BIN:-}"
TEXT_MAP="$REPO/tools/package/text_cleanup_map.toml"
RELEASE_DATA_TOOL="$REPO/tools/package/release_data.py"
RELEASE_MANIFEST="$REPO/tools/package/release-data.manifest"
POSITIONALS=()
PASSTHROUGH=()
while [ "$#" -gt 0 ]; do
    case "$1" in
        --no-clean-text)
            CLEAN_TEXT=0
            shift
            ;;
        --font|--out|--expected-version)
            [ "$#" -ge 2 ] || die "option $1 requires a value"
            PASSTHROUGH+=("$1" "$2")
            shift 2
            ;;
        --force)
            PASSTHROUGH+=("$1")
            shift
            ;;
        --skip-build)
            SKIP_BUILD=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        -*)
            die "unknown option: $1"
            ;;
        *)
            POSITIONALS+=("$1")
            shift
            ;;
    esac
done
[ "${#POSITIONALS[@]}" -eq 2 ] || {
    echo "usage: tools/inject-ios-data.sh <engine-only.ipa> <Data> [--font FILE] [--out FILE] [--expected-version VERSION] [--force] [--no-clean-text] [--skip-build]" >&2
    exit 2
}

IPA="${POSITIONALS[0]}"
INJECT_DATA="${POSITIONALS[1]}"
[ -d "$INJECT_DATA/BasicData" ] || die "data directory has no BasicData: $INJECT_DATA"
[ -f "$INJECT_DATA/media.pak" ] || \
    die "data directory has no unified media.pak: $INJECT_DATA"
for media in Picture cg BGM SE CharaChip SystemFile BalloonBase_CafeLatte; do
    [ ! -e "$INJECT_DATA/$media" ] || \
        die "data directory contains loose media (pack media.pak with package-shell.sh or package-shell-android.sh): $INJECT_DATA/$media"
done
[ -f "$IPA" ] || die "iOS input IPA does not exist: $IPA"

cleanup() {
    if [ -n "$CLEAN_DATA_STAGE" ] && [ -e "$CLEAN_DATA_STAGE" ]; then
        safe_rm_rf_work_out "$CLEAN_DATA_STAGE"
    fi
}
trap cleanup EXIT

SOURCE_DATA="$INJECT_DATA"
SYSTEM_SAVE="$REPO/work/out/retail_saves/System.sav"
if [ -f "$SYSTEM_SAVE" ]; then
    echo "==> clean System.sav template: work/out/retail_saves/System.sav"
else
    SYSTEM_SAVE="$SOURCE_DATA/Save/System.sav"
    [ -f "$SYSTEM_SAVE" ] || \
        die "no clean System.sav template found (checked work/out/retail_saves/System.sav and $SOURCE_DATA/Save/System.sav)"
    echo "warning: clean retail template not found; using $SYSTEM_SAVE" >&2
    echo "warning: source System.sav may contain local settings; prefer work/out/retail_saves/System.sav" >&2
fi
if find "$SOURCE_DATA/Save" -maxdepth 1 -type f -iname 'savedata*.sav*' -print -quit 2>/dev/null | grep -q .; then
    echo "warning: ignoring local save files under $SOURCE_DATA/Save while staging release Data" >&2
fi

mkdir -p "$REPO/work/out"
CLEAN_DATA_STAGE="$REPO/work/out/ios-inject-data.$$"
safe_rm_rf_work_out "$CLEAN_DATA_STAGE"
mkdir -p "$CLEAN_DATA_STAGE"
echo "==> staging clean release Data for iOS injection"
"$PYTHON" "$RELEASE_DATA_TOOL" stage-ios \
    --root "$SOURCE_DATA" \
    --manifest "$RELEASE_MANIFEST" \
    --dest "$CLEAN_DATA_STAGE/Data" \
    --system-save "$SYSTEM_SAVE" \
    --media-pak "$SOURCE_DATA/media.pak"
INJECT_DATA="$CLEAN_DATA_STAGE/Data"

ensure_clean_cli() {
    [ "$CLEAN_TEXT" -eq 1 ] || return 0
    [ -f "$TEXT_MAP" ] || die "text cleanup map is missing: $TEXT_MAP"

    if [ -n "$CLEAN_CLI" ]; then
        [ -x "$CLEAN_CLI" ] || \
            die "WOLF_CLI_BIN is not executable: $CLEAN_CLI"
        "$CLEAN_CLI" clean-data --help >/dev/null 2>&1 || \
            die "WOLF_CLI_BIN does not provide a working 'clean-data --help': $CLEAN_CLI"
        return 0
    fi

    if [ "$SKIP_BUILD" -eq 0 ]; then
        echo "==> building wolf-cli for display-text cleanup"
        ( cd "$REPO" && cargo build -q --release -p wolf-cli )
    fi

    for candidate in \
        "$REPO/target/release/wolf-cli.exe" \
        "$REPO/target/release/wolf-cli"
    do
        if [ -x "$candidate" ]; then
            CLEAN_CLI="$candidate"
            break
        fi
    done

    if [ -z "$CLEAN_CLI" ]; then
        if [ "$SKIP_BUILD" -eq 1 ]; then
            die "wolf-cli was not found in target/release; remove --skip-build to build it or set WOLF_CLI_BIN"
        fi
        die "wolf-cli executable is missing after build"
    fi

    "$CLEAN_CLI" clean-data --help >/dev/null 2>&1 || {
        if [ "$SKIP_BUILD" -eq 1 ]; then
            die "wolf-cli at $CLEAN_CLI is stale or unusable; remove --skip-build to rebuild it or set WOLF_CLI_BIN"
        fi
        die "wolf-cli at $CLEAN_CLI failed 'clean-data --help' after build"
    }
}

if [ "$CLEAN_TEXT" -eq 1 ]; then
    ensure_clean_cli

    echo "==> cleaning display text in $CLEAN_DATA_STAGE/Data"
    "$CLEAN_CLI" clean-data --in "$CLEAN_DATA_STAGE/Data" --map "$TEXT_MAP"
else
    echo "==> display-text cleanup skipped (--no-clean-text)"
fi

"$PYTHON" "$REPO/tools/package/ios_inject_data.py" \
    "$IPA" "$INJECT_DATA" "${PASSTHROUGH[@]}"
