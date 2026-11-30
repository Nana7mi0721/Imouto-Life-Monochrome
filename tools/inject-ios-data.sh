#!/usr/bin/env bash
# tools/inject-ios-data.sh - inject private Data into an unsigned iOS IPA.
#
# Windows-friendly wrapper around tools/package/ios_inject_data.py. It uses
# Python's zipfile module and does not require the zip CLI.
#
# Usage:
#   tools/inject-ios-data.sh <engine-only.ipa> <Data> [--font FILE] [--out FILE]
#                                  [--force] [--no-clean-text]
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

CLEAN_TEXT=1
CLEAN_DATA_STAGE=""
POSITIONALS=()
PASSTHROUGH=()
while [ "$#" -gt 0 ]; do
    case "$1" in
        --no-clean-text)
            CLEAN_TEXT=0
            shift
            ;;
        --font|--out)
            [ "$#" -ge 2 ] || die "option $1 requires a value"
            PASSTHROUGH+=("$1" "$2")
            shift 2
            ;;
        --force)
            PASSTHROUGH+=("$1")
            shift
            ;;
        -h|--help)
            exec "$PYTHON" "$REPO/tools/package/ios_inject_data.py" "$@"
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
    echo "usage: tools/inject-ios-data.sh <engine-only.ipa> <Data> [--font FILE] [--out FILE] [--force] [--no-clean-text]" >&2
    exit 2
}

IPA="${POSITIONALS[0]}"
INJECT_DATA="${POSITIONALS[1]}"
[ -d "$INJECT_DATA/BasicData" ] || die "data directory has no BasicData: $INJECT_DATA"
[ -f "$IPA" ] || die "iOS input IPA does not exist: $IPA"

if [ "$CLEAN_TEXT" -eq 1 ]; then
    TEXT_MAP="$REPO/tools/package/text_cleanup_map.toml"
    [ -f "$TEXT_MAP" ] || die "text cleanup map is missing: $TEXT_MAP"
    CLEAN_CLI="${WOLF_CLI_BIN:-}"
    if [ -z "$CLEAN_CLI" ]; then
        for candidate in \
            "$REPO/target/release/wolf-cli.exe" \
            "$REPO/target/release/wolf-cli"
        do
            if [ -x "$candidate" ]; then
                CLEAN_CLI="$candidate"
                break
            fi
        done
    fi
    if [ -z "$CLEAN_CLI" ]; then
        echo "==> building wolf-cli for display-text cleanup"
        ( cd "$REPO" && cargo build -q --release -p wolf-cli )
        for candidate in \
            "$REPO/target/release/wolf-cli.exe" \
            "$REPO/target/release/wolf-cli"
        do
            if [ -x "$candidate" ]; then
                CLEAN_CLI="$candidate"
                break
            fi
        done
    fi
    [ -x "$CLEAN_CLI" ] || die "wolf-cli executable is missing after build"

    mkdir -p "$REPO/work/out"
    CLEAN_DATA_STAGE="$REPO/work/out/ios-inject-clean.$$"
    rm -rf -- "$CLEAN_DATA_STAGE"
    mkdir -p "$CLEAN_DATA_STAGE"
    cleanup() {
        if [ -e "$CLEAN_DATA_STAGE" ]; then
            rm -rf -- "$CLEAN_DATA_STAGE"
        fi
    }
    trap cleanup EXIT
    echo "==> staging iOS Data for display-text cleanup"
    cp -a "$INJECT_DATA" "$CLEAN_DATA_STAGE/Data"
    echo "==> cleaning display text in $CLEAN_DATA_STAGE/Data"
    "$CLEAN_CLI" clean-data --in "$CLEAN_DATA_STAGE/Data" --map "$TEXT_MAP"
    INJECT_DATA="$CLEAN_DATA_STAGE/Data"
else
    echo "==> display-text cleanup skipped (--no-clean-text)"
fi

"$PYTHON" "$REPO/tools/package/ios_inject_data.py" \
    "$IPA" "$INJECT_DATA" "${PASSTHROUGH[@]}"
