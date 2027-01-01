#!/usr/bin/env bash
# tools/package.sh - msys / git-bash equivalent of tools/package.ps1
#
# Builds wolf-cli in release mode and stages a self-contained folder under
# dist/<version>/cli/ with wolf-cli.exe, README.txt, Play-ImoutoLife.cmd
# and checksums.txt. The retail game data (~175 MB) is NOT bundled; the
# launcher resolves the data root as argument > WOLF_DATA_ROOT > .\Data.
#
# Usage:
#   tools/package.sh [--version V] [--data-root DIR] [--out-root DIR]
#                     [--verify] [--skip-build]
set -e

REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO"

if ! command -v cargo >/dev/null 2>&1; then
    # shellcheck disable=SC1091
    source tools/env.sh >/dev/null 2>&1 || true
fi

VERSION=""
DATA_ROOT=""
OUT_ROOT="dist"
VERIFY=0
SKIP_BUILD=0

usage() {
    cat <<'USAGE'
Usage: tools/package.sh [options]

  --version V        set version (default: [workspace.package] in Cargo.toml)
  --data-root DIR    unpacked game data folder (only used with --verify)
  --out-root DIR     output root (default: dist)
  --verify           run "wolf-cli.exe verify --root DIR" after staging
  --skip-build       reuse target/release/wolf-cli.exe instead of rebuilding
  -h, --help         show this help
USAGE
}

while [ $# -gt 0 ]; do
    case "$1" in
        --version)    [ "$#" -ge 2 ] || { echo "option requires a value: $1" >&2; exit 2; }; VERSION="$2"; shift 2 ;;
        --data-root)  [ "$#" -ge 2 ] || { echo "option requires a value: $1" >&2; exit 2; }; DATA_ROOT="$2"; shift 2 ;;
        --out-root)   [ "$#" -ge 2 ] || { echo "option requires a value: $1" >&2; exit 2; }; OUT_ROOT="$2"; shift 2 ;;
        --verify)     VERIFY=1; shift ;;
        --skip-build) SKIP_BUILD=1; shift ;;
        -h|--help)    usage; exit 0 ;;
        *) echo "unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [ -z "$VERSION" ]; then
    VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/p' Cargo.toml \
        | sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' \
        | head -n1)"
fi
if [ -z "$VERSION" ]; then
    echo "cannot read [workspace.package] version from Cargo.toml" >&2
    exit 1
fi

validate_version() {
    local version="$1"
    case "$version" in
        ''|*..*|*[!0-9A-Za-z._+-]*)
            echo "invalid version: $version (expected ^[0-9A-Za-z][0-9A-Za-z._+-]*\$)" >&2
            exit 2 ;;
    esac
    case "$version" in
        [0-9A-Za-z]*) ;;
        *)
            echo "invalid version: $version (expected ^[0-9A-Za-z][0-9A-Za-z._+-]*\$)" >&2
            exit 2 ;;
    esac
}

WORK_OUT_ROOT="$(realpath -m -- "$REPO/work/out")"
DIST_ROOT="$(realpath -m -- "$REPO/dist")"

is_windows_host() {
    case "$(uname -s 2>/dev/null || true)" in
        MINGW*|MSYS*|CYGWIN*) return 0 ;;
        *) return 1 ;;
    esac
}

require_under_work_out() {
    local label="$1"
    local target
    target="$(realpath -m -- "$2")"
    case "$target" in
        "$WORK_OUT_ROOT"|"$WORK_OUT_ROOT/")
            echo "error: refusing $label at work/out root: $target" >&2
            exit 2 ;;
        "$DIST_ROOT"|"$DIST_ROOT/")
            echo "error: refusing $label at dist root: $target" >&2
            exit 2 ;;
        "$WORK_OUT_ROOT/"*|"$DIST_ROOT/"*)
            return 0 ;;
    esac
    if is_windows_host; then
        local work_lower dist_lower target_lower
        work_lower="$(printf '%s' "$WORK_OUT_ROOT" | tr '[:upper:]' '[:lower:]')"
        dist_lower="$(printf '%s' "$DIST_ROOT" | tr '[:upper:]' '[:lower:]')"
        target_lower="$(printf '%s' "$target" | tr '[:upper:]' '[:lower:]')"
        case "$target_lower" in
            "$work_lower"|"$work_lower/")
                echo "error: refusing $label at work/out root: $target" >&2
                exit 2 ;;
            "$dist_lower"|"$dist_lower/")
                echo "error: refusing $label at dist root: $target" >&2
                exit 2 ;;
            "$work_lower/"*|"$dist_lower/"*)
                return 0 ;;
        esac
    fi
    echo "error: refusing $label outside dist or work/out: $target" >&2
    exit 2
}

safe_rm_rf() {
    require_under_work_out "deletion" "$1"
    rm -rf -- "$(realpath -m -- "$1")"
}

validate_version "$VERSION"

EXE="target/release/wolf-cli.exe"
if [ "$SKIP_BUILD" -eq 0 ]; then
    echo "==> cargo build --release -p wolf-cli"
    cargo build --release -p wolf-cli
else
    echo "==> skipping cargo build (--skip-build)"
fi
if [ ! -f "$EXE" ]; then
    echo "release binary missing: $EXE (run without --skip-build)" >&2
    exit 1
fi

DIST="$OUT_ROOT/$VERSION/cli"
echo "==> version $VERSION"
echo "==> staging $DIST"
safe_rm_rf "$DIST"
mkdir -p "$DIST"
cp "$EXE" "$DIST/wolf-cli.exe"

PYTHON_BIN="${PYTHON_BIN:-${PYTHON:-}}"
if [ -z "$PYTHON_BIN" ]; then
    for candidate in python3 python; do
        resolved="$(command -v "$candidate" 2>/dev/null || true)"
        if [ -n "$resolved" ] && "$resolved" -c "import sys" >/dev/null 2>&1; then
            PYTHON_BIN="$resolved"
            break
        fi
    done
fi
[ -n "$PYTHON_BIN" ] || { echo "Python 3 was not found; set PYTHON_BIN." >&2; exit 2; }

BUILT="$(date -u +%Y-%m-%d)"
render() {
    "$PYTHON_BIN" - "$1" "$2" "$VERSION" "$BUILT" <<'PY'
import sys
from pathlib import Path

src, dst, version, built = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
text = Path(src).read_text(encoding="utf-8")
text = text.replace("{{VERSION}}", version).replace("{{BUILT}}", built)
normalized = text.replace("\r\n", "\n").replace("\r", "\n")
Path(dst).write_bytes(normalized.replace("\n", "\r\n").encode("utf-8"))
PY
}
render tools/package/README.txt  "$DIST/README.txt"
render tools/package/launcher.cmd "$DIST/Play-ImoutoLife.cmd"

echo "==> writing checksums.txt"
( cd "$DIST" && sha256sum wolf-cli.exe README.txt Play-ImoutoLife.cmd > checksums.txt )

if [ "$VERIFY" -eq 1 ]; then
    if [ -z "$DATA_ROOT" ]; then echo "--verify requires --data-root" >&2; exit 2; fi
    if [ ! -d "$DATA_ROOT/BasicData" ]; then echo "no BasicData under $DATA_ROOT" >&2; exit 2; fi
    echo "==> verify --root $DATA_ROOT"
    "$REPO/$DIST/wolf-cli.exe" verify --root "$DATA_ROOT"
fi

echo "==> dist contents"
ls -l "$DIST"
echo
echo "Release drop ready: $REPO/$DIST"
echo "Game data is NOT bundled - see README.txt for data-root selection."
