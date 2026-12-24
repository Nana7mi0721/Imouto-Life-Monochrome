#!/usr/bin/env bash
# tools/package-shell.sh - standalone single-executable Windows portable packager for wolf-shell.
#
# Produces a single-exe portable release without wolf-launcher:
#   <out-dir>/
#     ImoutoLife-<version>-shell-windows-amd64/
#       Imouto Life.exe      (target/release-dist/wolf-shell.exe)
#       Data/                (clean release allowlist + retail Save/System.sav, zero SaveData*.sav)
#       PLAYER_GUIDE.md      (if present)
#       README.md            (if present)
#       LICENSE              (if present)
#     ImoutoLife-<version>-shell-windows-amd64.zip
#     SHA256SUMS.txt         (LF, double-space SHA-256 manifest)
#
# Usage:
#   bash tools/package-shell.sh [--version V] [--data-root DIR] [--out-dir DIR]
#                               [--system-save FILE] [--skip-build] [--dry-run] [-h|--help]
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO"

VERSION=""
DATA_ROOT="work/Data"
OUT_DIR=""
SYSTEM_SAVE_OPT=""
MANIFEST="$REPO/tools/package/release-data.manifest"
RELEASE_DATA_TOOL="$REPO/tools/package/release_data.py"
RELEASE_AUDIT_TOOL="$REPO/tools/release_audit.py"
SKIP_BUILD=0
DRY_RUN=0

MEDIA_PREFIXES=(
    "Picture"
    "cg"
    "BGM"
    "SE"
    "CharaChip"
    "SystemFile"
    "BalloonBase_CafeLatte"
)

usage() {
    cat <<'USAGE'
Usage: tools/package-shell.sh [options]

  --version <ver>       Package version (default: [workspace.package] in Cargo.toml)
  --data-root <dir>     Game data root directory (default: work/Data)
  --out-dir <dir>       Output directory (default: work/out/dist/shell/<version>)
  --system-save <file>  Clean System.sav template (default: work/out/retail_saves/System.sav,
                        falling back to <data-root>/Save/System.sav)
  --skip-build          Reuse existing target/release-dist/wolf-shell.exe without rebuilding
  --dry-run             Print planned build/stage/zip/audit steps without writing files
  -h, --help            Show this help message
USAGE
}

die() {
    echo "error: $*" >&2
    exit 1
}

need_arg() {
    if [ "$#" -lt 2 ] || [ -z "$2" ]; then
        echo "option requires a non-empty value: $1" >&2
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

abs_path() {
    local raw="$1"
    local path
    if command -v cygpath >/dev/null 2>&1; then
        raw="$(cygpath -u "$raw")"
    fi
    case "$raw" in
        /*) path="$raw" ;;
        *) path="$REPO/$raw" ;;
    esac
    realpath -m -- "$path"
}

py_path() {
    if command -v cygpath >/dev/null 2>&1; then
        cygpath -w "$1"
    else
        printf '%s\n' "$1"
    fi
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version=*)     VERSION="${1#*=}"; [ -n "$VERSION" ] || die "--version requires a value"; shift ;;
        --version)       need_arg "$@"; VERSION="$2"; shift 2 ;;
        --data-root=*)   DATA_ROOT="${1#*=}"; [ -n "$DATA_ROOT" ] || die "--data-root requires a value"; shift ;;
        --data-root)     need_arg "$@"; DATA_ROOT="$2"; shift 2 ;;
        --out-dir=*)     OUT_DIR="${1#*=}"; [ -n "$OUT_DIR" ] || die "--out-dir requires a value"; shift ;;
        --out-dir)       need_arg "$@"; OUT_DIR="$2"; shift 2 ;;
        --system-save=*) SYSTEM_SAVE_OPT="${1#*=}"; [ -n "$SYSTEM_SAVE_OPT" ] || die "--system-save requires a value"; shift ;;
        --system-save)   need_arg "$@"; SYSTEM_SAVE_OPT="$2"; shift 2 ;;
        --skip-build)    SKIP_BUILD=1; shift ;;
        --dry-run)       DRY_RUN=1; shift ;;
        -h|--help)       usage; exit 0 ;;
        *)               echo "unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [ -z "$VERSION" ]; then
    VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/p' "$REPO/Cargo.toml" \
        | sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' \
        | head -n1)"
fi
[ -n "$VERSION" ] || die "cannot read [workspace.package] version from Cargo.toml"
validate_version "$VERSION"

PYTHON_BIN="$(find_python)" || die "Python 3 was not found; set PYTHON_BIN."
"$PYTHON_BIN" -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 8) else 1)' || \
    die "Python 3.8 or newer is required: $PYTHON_BIN"

DATA_ROOT="$(abs_path "$DATA_ROOT")"
[ -d "$DATA_ROOT/BasicData" ] || die "data root has no BasicData directory: $DATA_ROOT"
[ -f "$MANIFEST" ] || die "release manifest not found: $MANIFEST"
[ -f "$RELEASE_DATA_TOOL" ] || die "release data helper not found: $RELEASE_DATA_TOOL"

if [ -z "$OUT_DIR" ]; then
    OUT_DIR="$REPO/work/out/dist/shell/$VERSION"
fi
OUT_DIR="$(abs_path "$OUT_DIR")"

PACKAGE_NAME="ImoutoLife-$VERSION-shell-windows-amd64"
STAGE_DIR="$OUT_DIR/$PACKAGE_NAME"
ZIP_NAME="$PACKAGE_NAME.zip"
ZIP_PATH="$OUT_DIR/$ZIP_NAME"
SUMS_PATH="$OUT_DIR/SHA256SUMS.txt"
SHELL_BIN="$REPO/target/release-dist/wolf-shell.exe"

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
    echo "warning: retail System.sav template not found at work/out/retail_saves/System.sav" >&2
    echo "warning: falling back to $SYSTEM_SAVE" >&2
else
    die "no clean System.sav template found (checked work/out/retail_saves/System.sav and $DATA_ROOT/Save/System.sav)"
fi
[ -s "$SYSTEM_SAVE" ] || die "System.sav template is empty: $SYSTEM_SAVE"
[ "$(basename "$SYSTEM_SAVE" | tr '[:upper:]' '[:lower:]')" = "system.sav" ] || \
    die "System.sav template must be named System.sav: $SYSTEM_SAVE"

DATA_MODE="unpacked-manifest"
if [ -f "$DATA_ROOT/media.pak" ]; then
    DATA_MODE="media-pak"
fi

DOC_FILES=()
for doc in PLAYER_GUIDE.md LICENSE README.md; do
    if [ -f "$REPO/$doc" ]; then
        DOC_FILES+=("$doc")
    fi
done

echo "==> wolf-shell portable packager"
echo "    version     : $VERSION"
echo "    data-root   : $DATA_ROOT ($DATA_MODE)"
echo "    system-save : $SYSTEM_SAVE ($SYSTEM_SAVE_SOURCE)"
echo "    out-dir     : $OUT_DIR"
echo "    stage-dir   : $STAGE_DIR"
echo "    zip         : $ZIP_PATH"

if [ "$DRY_RUN" -eq 1 ]; then
    echo "==> [dry-run] Step 1/4: build wolf-shell"
    if [ "$SKIP_BUILD" -eq 0 ]; then
        echo "    would run: cargo build -p wolf-shell --profile release-dist"
    else
        echo "    would reuse: $SHELL_BIN (--skip-build)"
    fi
    echo "    would verify executable: $SHELL_BIN"

    echo "==> [dry-run] Step 2/4: stage portable layout in $STAGE_DIR"
    echo "    would copy: $SHELL_BIN -> $STAGE_DIR/Imouto Life.exe"
    if [ "$DATA_MODE" = "media-pak" ]; then
        PLAN_ARGS=(
            "$(py_path "$RELEASE_DATA_TOOL")" plan
            --root "$(py_path "$DATA_ROOT")"
            --manifest "$(py_path "$MANIFEST")"
            --system-save "$(py_path "$SYSTEM_SAVE")"
        )
        for prefix in "${MEDIA_PREFIXES[@]}"; do
            PLAN_ARGS+=(--exclude-prefix "$prefix")
        done
        echo "    would stage Data/ via release_data.py stage-ios (media.pak + plaintext allowlist + System.sav)"
    else
        PLAN_ARGS=(
            "$(py_path "$RELEASE_DATA_TOOL")" plan
            --root "$(py_path "$DATA_ROOT")"
            --manifest "$(py_path "$MANIFEST")"
            --system-save "$(py_path "$SYSTEM_SAVE")"
        )
        echo "    would stage Data/ via release_data.py stage (release allowlist + System.sav)"
    fi
    "$PYTHON_BIN" "${PLAN_ARGS[@]}"
    if [ "${#DOC_FILES[@]}" -gt 0 ]; then
        echo "    would copy docs: ${DOC_FILES[*]}"
    fi

    echo "==> [dry-run] Step 3/4: compress zip via Python zipfile"
    echo "    would create: $ZIP_PATH"

    echo "==> [dry-run] Step 4/4: generate SHA256SUMS.txt and run release_audit.py"
    echo "    would write : $SUMS_PATH (LF, double-space SHA-256)"
    if [ -f "$RELEASE_AUDIT_TOOL" ]; then
        echo "    would run   : $PYTHON_BIN tools/release_audit.py --platform windows-archive --dist $OUT_DIR"
    fi
    exit 0
fi

# Step 1: Build single-executable wolf-shell binary.
if [ "$SKIP_BUILD" -eq 0 ]; then
    echo "==> Step 1/4: cargo build -p wolf-shell --profile release-dist"
    # shellcheck source=/dev/null
    source "$REPO/tools/env.sh" >/dev/null 2>&1
    cargo build -p wolf-shell --profile release-dist
else
    echo "==> Step 1/4: skipping build (--skip-build)"
fi
[ -f "$SHELL_BIN" ] || die "built binary missing: $SHELL_BIN (run without --skip-build)"

# Step 2: Stage output folder with Imouto Life.exe, clean Data/, and docs.
echo "==> Step 2/4: staging $STAGE_DIR"
case "$STAGE_DIR" in
    ""|"/"|"$REPO"|"$REPO/")
        die "refusing to clean unsafe staging path: $STAGE_DIR" ;;
esac
mkdir -p "$OUT_DIR"
if [ -e "$STAGE_DIR" ]; then
    rm -rf -- "$STAGE_DIR"
fi
mkdir -p "$STAGE_DIR"

cp -- "$SHELL_BIN" "$STAGE_DIR/Imouto Life.exe"

if [ "$DATA_MODE" = "media-pak" ]; then
    "$PYTHON_BIN" "$(py_path "$RELEASE_DATA_TOOL")" stage-ios \
        --root "$(py_path "$DATA_ROOT")" \
        --manifest "$(py_path "$MANIFEST")" \
        --dest "$(py_path "$STAGE_DIR/Data")" \
        --system-save "$(py_path "$SYSTEM_SAVE")" \
        --media-pak "$(py_path "$DATA_ROOT/media.pak")"
else
    "$PYTHON_BIN" "$(py_path "$RELEASE_DATA_TOOL")" stage \
        --root "$(py_path "$DATA_ROOT")" \
        --manifest "$(py_path "$MANIFEST")" \
        --dest "$(py_path "$STAGE_DIR/Data")" \
        --system-save "$(py_path "$SYSTEM_SAVE")"
fi

# Defensive verification: zero numbered saves anywhere in staged Data/, exact System.sav in Data/Save/.
UNEXPECTED_SAVES="$(find "$STAGE_DIR/Data" -type f -iname 'SaveData*.sav' -print)"
if [ -n "$UNEXPECTED_SAVES" ]; then
    echo "unexpected SaveData*.sav in staged package:" >&2
    printf '%s\n' "$UNEXPECTED_SAVES" >&2
    exit 1
fi
[ -f "$STAGE_DIR/Data/Save/System.sav" ] || die "staged package is missing Data/Save/System.sav"
SAVE_ENTRIES="$(find "$STAGE_DIR/Data/Save" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort)"
if [ "$SAVE_ENTRIES" != "System.sav" ]; then
    echo "Data/Save/ must contain only System.sav, found:" >&2
    printf '%s\n' "$SAVE_ENTRIES" >&2
    exit 1
fi

for doc in "${DOC_FILES[@]}"; do
    cp -- "$REPO/$doc" "$STAGE_DIR/$doc"
done

# Step 3: Compress staged folder into a deterministic portable ZIP via Python zipfile.
echo "==> Step 3/4: creating $ZIP_PATH"
"$PYTHON_BIN" - "$(py_path "$STAGE_DIR")" "$(py_path "$ZIP_PATH")" <<'PY'
import os
import sys
import zipfile
from pathlib import Path

stage_dir = Path(sys.argv[1]).resolve()
zip_path = Path(sys.argv[2]).resolve()
parent_dir = stage_dir.parent
tmp_zip = zip_path.with_suffix(".zip.tmp")

files = []
for root, dirnames, filenames in os.walk(stage_dir):
    dirnames.sort()
    for name in sorted(filenames):
        full = Path(root) / name
        rel = full.relative_to(parent_dir).as_posix()
        files.append((rel, full))
files.sort(key=lambda item: item[0])

with zipfile.ZipFile(tmp_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
    for rel, full in files:
        info = zipfile.ZipInfo(filename=rel, date_time=(2026, 1, 1, 0, 0, 0))
        info.compress_type = zipfile.ZIP_DEFLATED
        mode = 0o755 if rel.lower().endswith(".exe") else 0o644
        info.external_attr = mode << 16
        zf.writestr(info, full.read_bytes())

os.replace(tmp_zip, zip_path)
print(f"zipped {len(files)} file(s) -> {zip_path} ({zip_path.stat().st_size} bytes)")
PY

# Step 4: Write LF double-space SHA256SUMS.txt and audit the output payload.
echo "==> Step 4/4: writing $SUMS_PATH and auditing payload"
"$PYTHON_BIN" - "$(py_path "$ZIP_PATH")" "$(py_path "$SUMS_PATH")" <<'PY'
import hashlib
import os
import sys
from pathlib import Path

zip_path = Path(sys.argv[1]).resolve()
sums_path = Path(sys.argv[2]).resolve()

digest = hashlib.sha256()
with zip_path.open("rb") as handle:
    for chunk in iter(lambda: handle.read(1024 * 1024), b""):
        digest.update(chunk)

line = f"{digest.hexdigest()}  {zip_path.name}\n"
tmp_sums = sums_path.with_suffix(".txt.tmp")
with tmp_sums.open("w", encoding="utf-8", newline="\n") as handle:
    handle.write(line)
os.replace(tmp_sums, sums_path)
print(f"sha256: {line.strip()}")
PY

if [ -f "$RELEASE_AUDIT_TOOL" ]; then
    "$PYTHON_BIN" "$(py_path "$RELEASE_AUDIT_TOOL")" \
        --platform windows-archive \
        --dist "$(py_path "$OUT_DIR")"
fi

echo "==> portable shell package ready"
echo "    folder : $STAGE_DIR"
echo "    zip    : $ZIP_PATH"
echo "    sums   : $SUMS_PATH"
