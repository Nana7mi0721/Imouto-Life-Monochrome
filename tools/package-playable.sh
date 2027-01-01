#!/usr/bin/env bash
# tools/package-playable.sh - build a double-clickable, self-contained Windows game package.
#
# Unlike tools/package.sh (diagnostic wolf-cli drop without game data), this script
# builds the GUI launcher and bundles the unpacked game data, producing:
#
#   <out-dir>/
#     Imouto Life.exe       double-click this
#     runtime/wolf-cli.exe  engine
#     Data/                 unpacked game data, without local numbered saves
#     README.txt
#     checksums.txt
#
# Data/Save/ contains exactly one clean System.sav template.  Any SaveData*.sav
# from the working tree is deliberately excluded from the package.
#
# Usage:
#   tools/package-playable.sh [--version V] [--data-root DIR] [--out-dir DIR]
#                             [--zip-dir DIR] [--system-save FILE]
#                             [--no-zip] [--skip-build] [--force] [--dry-run]
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO"

VERSION=""
DATA_ROOT="work/Data"
MANIFEST="$REPO/tools/package/release-data.manifest"
OUT_DIR=""
ZIP_DIR=""
SYSTEM_SAVE_OPT=""
MAKE_ZIP=1
SKIP_BUILD=0
FORCE=0
DRY_RUN=0

usage() {
    cat <<'USAGE'
Usage: tools/package-playable.sh [options]

  --version V        set version (default: [workspace.package] in Cargo.toml)
  --data-root DIR    unpacked game data folder (default: work/Data)
  --out-dir DIR      package folder (default: dist/<version>/playable)
  --zip-dir DIR      where to write the zip (default: dist/<version>)
  --system-save FILE clean System.sav template (default: retail template,
                     then <data-root>/Save/System.sav)
  --no-zip           do not create a zip archive
  --skip-build       reuse target/release binaries instead of rebuilding
  --force            replace an existing --out-dir
  --dry-run          data-plan only: print filters without building/copying
  -h, --help         show this help
USAGE
}

die() {
    echo "error: $*" >&2
    exit 1
}

need_arg() {
    if [ "$#" -lt 2 ]; then
        echo "option requires a value: $1" >&2
        exit 2
    fi
}

validate_version() {
    local version="$1"
    case "$version" in
        ''|*..*|*[!0-9A-Za-z._+-]*)
            die "invalid version: $version (expected ^[0-9A-Za-z][0-9A-Za-z._+-]*$)" ;;
    esac
    case "$version" in
        [0-9A-Za-z]*) ;;
        *) die "invalid version: $version (expected ^[0-9A-Za-z][0-9A-Za-z._+-]*$)" ;;
    esac
}

abs_path() {
    local path
    case "$1" in
        /*) path="$1" ;;
        *) path="$REPO/$1" ;;
    esac
    realpath -m -- "$path"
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
            die "refusing $label at work/out root: $target" ;;
        "$DIST_ROOT"|"$DIST_ROOT/")
            die "refusing $label at dist root: $target" ;;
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
                die "refusing $label at work/out root: $target" ;;
            "$dist_lower"|"$dist_lower/")
                die "refusing $label at dist root: $target" ;;
            "$work_lower/"*|"$dist_lower/"*)
                return 0 ;;
        esac
    fi
    die "refusing $label outside dist or work/out: $target"
}

safe_rm_rf() {
    require_under_work_out "deletion" "$1"
    rm -rf -- "$(realpath -m -- "$1")"
}

find_python() {
    local candidate
    for candidate in "${PYTHON_BIN:-}" "${PYTHON:-}" python3 python; do
        [ -n "$candidate" ] || continue
        if command -v "$candidate" >/dev/null 2>&1; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version)     need_arg "$@"; VERSION="$2"; shift 2 ;;
        --data-root)   need_arg "$@"; DATA_ROOT="$2"; shift 2 ;;
        --out-dir)     need_arg "$@"; OUT_DIR="$2"; shift 2 ;;
        --zip-dir)     need_arg "$@"; ZIP_DIR="$2"; shift 2 ;;
        --system-save) need_arg "$@"; SYSTEM_SAVE_OPT="$2"; shift 2 ;;
        --no-zip)      MAKE_ZIP=0; shift ;;
        --skip-build)  SKIP_BUILD=1; shift ;;
        --force)       FORCE=1; shift ;;
        --dry-run)     DRY_RUN=1; shift ;;
        -h|--help)     usage; exit 0 ;;
        *) echo "unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [ -z "$VERSION" ]; then
    VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/p' Cargo.toml \
        | sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' \
        | head -n1)"
fi
[ -n "$VERSION" ] || die "cannot read [workspace.package] version from Cargo.toml"
validate_version "$VERSION"

PYTHON_BIN="$(find_python)" || die "Python 3 was not found; set PYTHON_BIN."
"$PYTHON_BIN" -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 8) else 1)' || \
    die "Python 3.8 or newer is required: $PYTHON_BIN"

DATA_ROOT="$(abs_path "$DATA_ROOT")"
[ -d "$DATA_ROOT/BasicData" ] || die "data root has no BasicData: $DATA_ROOT"
[ -f "$MANIFEST" ] || die "release manifest not found: $MANIFEST"

if [ -z "$OUT_DIR" ]; then
    OUT_DIR="$REPO/dist/$VERSION/playable"
fi
if [ -z "$ZIP_DIR" ]; then
    ZIP_DIR="$REPO/dist/$VERSION"
fi
OUT_DIR="$(abs_path "$OUT_DIR")"
ZIP_DIR="$(abs_path "$ZIP_DIR")"
ZIP_PATH="$ZIP_DIR/Imouto Life-$VERSION-playable.zip"

copy_data_without_saves() {
    local root="$1"
    local dest="$2"
    local dry="$3"
    local filtered_saves filtered_count rel

    filtered_saves="$(find "$root" -type f -iname 'SaveData*.sav' -printf '%P\n' \
        | LC_ALL=C sort || true)"
    if [ "$dry" -eq 1 ] && [ -n "$filtered_saves" ]; then
        while IFS= read -r rel; do
            [ -n "$rel" ] || continue
            echo "  filtered local save: $rel"
        done <<< "$filtered_saves"
    fi
    filtered_count="$(printf '%s\n' "$filtered_saves" | sed '/^$/d' | wc -l)"

    "$PYTHON_BIN" - "$REPO" "$root" "$MANIFEST" "$dest" "$SYSTEM_SAVE" "$dry" <<'PY'
import re
import sys
from pathlib import Path, PurePosixPath

repo, root, manifest, dest, system_save, dry = sys.argv[1:7]
sys.path.insert(0, str(Path(repo) / "tools" / "package"))
import release_data

manifest_path = Path(manifest)
entries = release_data.read_manifest(manifest_path)
savedata_re = re.compile(r"^savedata.*\.sav(?:\..*)?$", re.IGNORECASE)
for entry in entries:
    parts = PurePosixPath(entry).parts
    if parts and parts[0].casefold() == "save":
        release_data.fail(f"release manifest must not contain Save entries: {entry}")
    if any(savedata_re.match(part) for part in parts):
        release_data.fail(f"release manifest must not contain player saves: {entry}")

sizes, total = release_data.manifest_files(Path(root), entries)
save = release_data.validate_system_save(Path(system_save))
total += save.stat().st_size
if dry == "1":
    print(f"  would copy: {len(entries) + 1} files / {total} bytes (manifest whitelist)")
else:
    release_data.stage(Path(root), manifest_path, Path(dest), save, [], False)
    print(f"  copied: {len(entries) + 1} files / {total} bytes (manifest whitelist)")
PY
    echo "  filtered numbered saves: $filtered_count"
}

verify_save_layout() {
    local data_dir="$1"
    local unexpected entries

    unexpected="$(find "$data_dir" -type f -iname 'SaveData*.sav' -print)"
    if [ -n "$unexpected" ]; then
        echo "unexpected local numbered save(s) in package:" >&2
        printf '%s\n' "$unexpected" >&2
        return 1
    fi
    [ -f "$data_dir/Save/System.sav" ] || {
        echo "package is missing Data/Save/System.sav" >&2
        return 1
    }
    entries="$(find "$data_dir/Save" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort)"
    if [ "$entries" != "System.sav" ]; then
        echo "Data/Save/ must contain exactly System.sav, found:" >&2
        printf '%s\n' "$entries" >&2
        return 1
    fi
}

SYSTEM_SAVE=""
SYSTEM_SAVE_SOURCE=""
if [ -n "$SYSTEM_SAVE_OPT" ]; then
    SYSTEM_SAVE="$(abs_path "$SYSTEM_SAVE_OPT")"
    SYSTEM_SAVE_SOURCE="--system-save"
elif [ -f "$REPO/work/out/retail_saves/System.sav" ]; then
    SYSTEM_SAVE="$REPO/work/out/retail_saves/System.sav"
    SYSTEM_SAVE_SOURCE="work/out/retail_saves/System.sav"
elif [ -f "$DATA_ROOT/Save/System.sav" ]; then
    SYSTEM_SAVE="$DATA_ROOT/Save/System.sav"
    SYSTEM_SAVE_SOURCE="$DATA_ROOT/Save/System.sav (fallback)"
    echo "warning: clean retail template not found at work/out/retail_saves/System.sav" >&2
    echo "warning: falling back to $SYSTEM_SAVE" >&2
    echo "warning: the fallback may contain local system settings; prefer the retail template for release" >&2
else
    die "no clean System.sav template found (checked work/out/retail_saves/System.sav and $DATA_ROOT/Save/System.sav)"
fi
[ -s "$SYSTEM_SAVE" ] || die "System.sav template is empty: $SYSTEM_SAVE"
[ "$(basename "$SYSTEM_SAVE" | tr '[:upper:]' '[:lower:]')" = "system.sav" ] || \
    die "System.sav template must be named System.sav: $SYSTEM_SAVE"

echo "==> version $VERSION"
echo "==> System.sav template: $SYSTEM_SAVE_SOURCE"
echo "    $SYSTEM_SAVE"
echo "    sha256=$(sha256sum "$SYSTEM_SAVE" | awk '{print $1}')"

if [ "$DRY_RUN" -eq 1 ]; then
    echo "==> dry-run (data plan only; does not check release binaries)"
    copy_data_without_saves "$DATA_ROOT" "$OUT_DIR/Data" 1
    echo "    would add one clean Data/Save/System.sav"
    echo "==> dry run: would build -p wolf-cli -p imouto-launcher"
    echo "==> dry run: would create package in: $OUT_DIR"
    if [ "$MAKE_ZIP" -eq 1 ]; then
        echo "==> dry run: would create zip: $ZIP_PATH"
    fi
    exit 0
fi

if [ -e "$OUT_DIR" ]; then
    if [ "$FORCE" -ne 1 ]; then
        echo "output folder already exists: $OUT_DIR" >&2
        echo "pass --force to replace it" >&2
        exit 2
    fi
    case "$OUT_DIR" in
        "$REPO/work/out/"*|"$REPO/dist/"*) ;;
        *)
            die "refusing to delete unexpected output folder: $OUT_DIR"
            ;;
    esac
    echo "==> replacing $OUT_DIR"
    safe_rm_rf "$OUT_DIR"
fi

ENGINE="$REPO/target/release/wolf-cli.exe"
LAUNCHER="$REPO/target/release/imouto-life.exe"

if [ "$SKIP_BUILD" -eq 0 ]; then
    echo "==> cargo build --release -p wolf-cli -p imouto-launcher"
    source tools/env.sh >/dev/null 2>&1
    cargo build --release -p wolf-cli -p imouto-launcher
fi
if [ ! -f "$ENGINE" ]; then
    echo "release engine missing: $ENGINE (run without --skip-build)" >&2
    exit 1
fi
if [ ! -f "$LAUNCHER" ]; then
    echo "release launcher missing: $LAUNCHER (run without --skip-build)" >&2
    exit 1
fi

echo "==> staging $OUT_DIR"
mkdir -p "$OUT_DIR/runtime" "$OUT_DIR/Data"
cp "$ENGINE" "$OUT_DIR/runtime/wolf-cli.exe"
cp "$LAUNCHER" "$OUT_DIR/Imouto Life.exe"

echo "==> copying game data (without local saves)"
copy_data_without_saves "$DATA_ROOT" "$OUT_DIR/Data" 0
mkdir -p "$OUT_DIR/Data/Save"
cp -p -- "$SYSTEM_SAVE" "$OUT_DIR/Data/Save/System.sav"
verify_save_layout "$OUT_DIR/Data" || die "save payload validation failed"

BUILT="$(date -u +%Y-%m-%d)"
"$PYTHON_BIN" - "$REPO/tools/package/PLAYABLE_README.txt" "$OUT_DIR/README.txt" "$VERSION" "$BUILT" <<'PY'
import sys
from pathlib import Path

src, dst, version, built = sys.argv[1:5]
text = Path(src).read_text(encoding="utf-8")
text = text.replace("{{VERSION}}", version).replace("{{BUILT}}", built)
normalized = text.replace("\r\n", "\n").replace("\r", "\n")
Path(dst).write_bytes(normalized.replace("\n", "\r\n").encode("utf-8"))
PY

echo "==> writing checksums.txt"
(
    cd "$OUT_DIR"
    sha256sum "Imouto Life.exe" runtime/wolf-cli.exe README.txt > checksums.txt
)

if [ "$MAKE_ZIP" -eq 1 ]; then
    mkdir -p "$ZIP_DIR"
    echo "==> creating $ZIP_PATH"
    rm -f "$ZIP_PATH"
    PARENT="$(dirname "$OUT_DIR")"
    BASE="$(basename "$OUT_DIR")"
    ZIP_WIN="$(cygpath -w "$ZIP_PATH")"
    (
        cd "$PARENT"
        /c/Windows/System32/tar.exe -a -c -f "$ZIP_WIN" "$BASE"
    )
fi

echo "==> auditing playable package payload"
"$PYTHON_BIN" "$REPO/tools/release_audit.py" --dist "$OUT_DIR"

echo "==> package contents"
find "$OUT_DIR" -maxdepth 2 -type f -printf '%12s  %P\n' | sort -k2
du -sh "$OUT_DIR"
echo
echo "Playable package ready: $OUT_DIR"
echo "Double-click: $OUT_DIR/Imouto Life.exe"
