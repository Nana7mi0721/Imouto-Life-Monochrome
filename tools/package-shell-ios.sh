#!/usr/bin/env bash
# tools/package-shell-ios.sh - engine-only unsigned IPA packager for ios-shell/.
#
# Produces (without any game Data/ payload):
#   <out-dir>/ImoutoLife-<version>-shell-ios-arm64-unsigned.ipa
#   <out-dir>/SHA256SUMS.txt
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO"
if [ -f tools/env.sh ]; then
    # shellcheck disable=SC1091
    source tools/env.sh >/dev/null 2>&1
fi

export PYTHONUTF8=1
export PYTHONIOENCODING=utf-8

VERSION=""
OUT_DIR=""
LIB_OPT="${WOLF_LIB_DIR:-}"
DERIVED_DATA_OPT=""
PROJECT_OPT=""
APP_DIR_OPT=""
XCODEGEN_CMD="${XCODEGEN_BIN:-}"
XCODEBUILD_CMD="${XCODEBUILD_BIN:-}"
XCODEBUILD_CUSTOM="${XCODEBUILD_CMD}"
SKIP_BUILD=0
SKIP_XCODEGEN=0
SKIP_XCODEBUILD=0
SKIP_AUDIT=0
DRY_RUN=0

IOS_SHELL_DIR="$REPO/ios-shell"
BUILD_SCRIPT="$REPO/tools/build-shell-ios.sh"
RELEASE_AUDIT_TOOL="$REPO/tools/release_audit.py"
SCHEME="ImoutoLife"
CONFIGURATION="Release"

usage() {
    cat <<'USAGE'
Usage: tools/package-shell-ios.sh [options]

  --version <ver>       Package version (default: [workspace.package] in Cargo.toml;
                        must match ^[0-9A-Za-z][0-9A-Za-z._+-]*$ and not contain '..')
  --out-dir <dir>       Output directory
                        (default: work/out/dist/shell-ios/<version>)
  --lib <dir-or-a>      Prebuilt libwolf_shell.a file or directory containing it;
                        skips tools/build-shell-ios.sh and passes WOLF_LIB_DIR to xcodebuild
  --project <path>      Xcode project path (default: ios-shell/ImoutoLife.xcodeproj)
  --app-dir <dir>       Package an existing .app directory directly as Payload/ImoutoLife.app
                        (implies --skip-build --skip-xcodegen --skip-xcodebuild)
  --from-app <dir>      Alias for --app-dir
  --app <dir>           Alias for --app-dir
  --derived-data <dir>  DerivedData path for xcodebuild
                        (default: work/out/shell-ios-derived/<version>/DerivedData)
  --xcodegen <path>     xcodegen executable override (or XCODEGEN_BIN env)
  --xcodebuild <path>   xcodebuild executable/wrapper override (or XCODEBUILD_BIN env);
                        setting an explicit override also bypasses the Darwin host check
  --skip-build          Skip tools/build-shell-ios.sh (Rust staticlib build)
  --skip-xcodegen       Skip `xcodegen generate`
  --skip-xcodebuild     Skip `xcodebuild` (uses --app-dir or DerivedData Release-iphoneos app)
  --skip-audit          Skip the final release_audit.py --platform ios-shell gate
  --dry-run             Validate version/options and print planned steps without writing files
  -h, --help            Show this help message

Outputs:
  <out-dir>/ImoutoLife-<version>-shell-ios-arm64-unsigned.ipa  (engine-only, no Data/)
  <out-dir>/SHA256SUMS.txt                                      (LF, double-space SHA-256)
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

find_python() {
    local candidate
    for candidate in "${PYTHON_BIN:-}" "${PYTHON:-}" python3 python; do
        [ -n "$candidate" ] || continue
        if command -v "$candidate" >/dev/null 2>&1 \
            && "$candidate" -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 9) else 1)' >/dev/null 2>&1; then
            command -v "$candidate"
            return 0
        fi
    done
    return 1
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version=*)         VERSION="${1#*=}"; [ -n "$VERSION" ] || die "--version requires a value"; shift ;;
        --version)           need_arg "$@"; VERSION="$2"; shift 2 ;;
        --out-dir=*)         OUT_DIR="${1#*=}"; [ -n "$OUT_DIR" ] || die "--out-dir requires a value"; shift ;;
        --out-dir)           need_arg "$@"; OUT_DIR="$2"; shift 2 ;;
        --lib=*)             LIB_OPT="${1#*=}"; [ -n "$LIB_OPT" ] || die "--lib requires a value"; shift ;;
        --lib)               need_arg "$@"; LIB_OPT="$2"; shift 2 ;;
        --project=*)         PROJECT_OPT="${1#*=}"; [ -n "$PROJECT_OPT" ] || die "--project requires a value"; shift ;;
        --project)           need_arg "$@"; PROJECT_OPT="$2"; shift 2 ;;
        --app-dir=*)         APP_DIR_OPT="${1#*=}"; [ -n "$APP_DIR_OPT" ] || die "--app-dir requires a value"; shift ;;
        --app-dir)           need_arg "$@"; APP_DIR_OPT="$2"; shift 2 ;;
        --from-app=*)        APP_DIR_OPT="${1#*=}"; [ -n "$APP_DIR_OPT" ] || die "--from-app requires a value"; shift ;;
        --from-app)          need_arg "$@"; APP_DIR_OPT="$2"; shift 2 ;;
        --app=*)             APP_DIR_OPT="${1#*=}"; [ -n "$APP_DIR_OPT" ] || die "--app requires a value"; shift ;;
        --app)               need_arg "$@"; APP_DIR_OPT="$2"; shift 2 ;;
        --derived-data=*)    DERIVED_DATA_OPT="${1#*=}"; [ -n "$DERIVED_DATA_OPT" ] || die "--derived-data requires a value"; shift ;;
        --derived-data)      need_arg "$@"; DERIVED_DATA_OPT="$2"; shift 2 ;;
        --xcodegen=*)        XCODEGEN_CMD="${1#*=}"; [ -n "$XCODEGEN_CMD" ] || die "--xcodegen requires a value"; shift ;;
        --xcodegen)          need_arg "$@"; XCODEGEN_CMD="$2"; shift 2 ;;
        --xcodebuild=*)      XCODEBUILD_CMD="${1#*=}"; XCODEBUILD_CUSTOM="$XCODEBUILD_CMD"; [ -n "$XCODEBUILD_CMD" ] || die "--xcodebuild requires a value"; shift ;;
        --xcodebuild)        need_arg "$@"; XCODEBUILD_CMD="$2"; XCODEBUILD_CUSTOM="$XCODEBUILD_CMD"; shift 2 ;;
        --skip-build)        SKIP_BUILD=1; shift ;;
        --skip-xcodegen)     SKIP_XCODEGEN=1; shift ;;
        --skip-xcodebuild|--skip-xcode) SKIP_XCODEBUILD=1; shift ;;
        --skip-audit)        SKIP_AUDIT=1; shift ;;
        --dry-run)           DRY_RUN=1; shift ;;
        -h|--help)           usage; exit 0 ;;
        *)                   echo "error: unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [ -z "$VERSION" ]; then
    VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/p' "$REPO/Cargo.toml" \
        | sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' \
        | head -n1)"
fi
[ -n "$VERSION" ] || die "cannot read [workspace.package] version from Cargo.toml"
validate_version "$VERSION"

[ -f "$IOS_SHELL_DIR/project.yml" ] || die "missing XcodeGen spec: $IOS_SHELL_DIR/project.yml"
[ -f "$IOS_SHELL_DIR/Info.plist" ] || die "missing Info.plist: $IOS_SHELL_DIR/Info.plist"
[ -f "$BUILD_SCRIPT" ] || die "missing build script: $BUILD_SCRIPT"
[ -f "$RELEASE_AUDIT_TOOL" ] || die "missing release audit tool: $RELEASE_AUDIT_TOOL"

PYTHON_BIN="$(find_python)" || die "Python 3.9+ was not found; set PYTHON_BIN"

MARKETING_VERSION="$(printf '%s' "$VERSION" | sed -n 's/^\([0-9]\{1,\}\.[0-9]\{1,\}\.[0-9]\{1,\}\).*/\1/p')"
if [[ -z "$MARKETING_VERSION" && "$VERSION" =~ ^([0-9]+\.[0-9]+)(-|$) ]]; then
    MARKETING_VERSION="${BASH_REMATCH[1]}.0"
fi
if [ -z "$MARKETING_VERSION" ]; then
    MARKETING_VERSION="0.1.5"
fi
BUILD_NUMBER="$("$PYTHON_BIN" - "$VERSION" <<'PY'
import re
import sys

match = re.match(r"^(\d+)(?:\.(\d+))?(?:\.(\d+))?", sys.argv[1])
if not match:
    print(1)
else:
    major = int(match.group(1))
    minor = int(match.group(2) or 0)
    patch = int(match.group(3) or 0)
    print(max(1, major * 10000 + minor * 100 + patch))
PY
)"
if [ -n "${IMOUTO_IOS_BUILD_NUMBER:-}" ]; then
    [[ "$IMOUTO_IOS_BUILD_NUMBER" =~ ^[1-9][0-9]{0,9}$ ]] && [ "$IMOUTO_IOS_BUILD_NUMBER" -le 2100000000 ] ||
        die "invalid IMOUTO_IOS_BUILD_NUMBER"
    BUILD_NUMBER="$IMOUTO_IOS_BUILD_NUMBER"
fi

if [ -z "$OUT_DIR" ]; then
    OUT_DIR="$REPO/work/out/dist/shell-ios/$VERSION"
fi
OUT_DIR="$(abs_path "$OUT_DIR")"

if [ -z "$DERIVED_DATA_OPT" ]; then
    DERIVED_DATA="$REPO/work/out/shell-ios-derived/$VERSION/DerivedData"
else
    DERIVED_DATA="$DERIVED_DATA_OPT"
fi
DERIVED_DATA="$(abs_path "$DERIVED_DATA")"

if [ -n "$PROJECT_OPT" ]; then
    XCODEPROJ="$(abs_path "$PROJECT_OPT")"
else
    XCODEPROJ="$IOS_SHELL_DIR/ImoutoLife.xcodeproj"
fi

if [ -n "$APP_DIR_OPT" ]; then
    APP_DIR="$(abs_path "$APP_DIR_OPT")"
    SKIP_BUILD=1
    SKIP_XCODEGEN=1
    SKIP_XCODEBUILD=1
else
    APP_DIR=""
fi

CARGO_TARGET_ROOT="$REPO/target"
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
    CARGO_TARGET_ROOT="$(abs_path "$CARGO_TARGET_DIR")"
fi
LIB_DIR="$CARGO_TARGET_ROOT/aarch64-apple-ios/release-dist"
LIB_FILE="$LIB_DIR/libwolf_shell.a"
if [ -n "$LIB_OPT" ]; then
    LIB_RAW="$(abs_path "$LIB_OPT")"
    case "$LIB_RAW" in
        *.a)
            [ "$(basename "$LIB_RAW")" = "libwolf_shell.a" ] \
                || die "--lib static library filename must be libwolf_shell.a (got: $(basename "$LIB_RAW"))"
            LIB_FILE="$LIB_RAW"
            LIB_DIR="$(dirname "$LIB_FILE")"
            ;;
        *)
            LIB_DIR="$LIB_RAW"
            LIB_FILE="$LIB_DIR/libwolf_shell.a"
            ;;
    esac
fi

IPA_NAME="ImoutoLife-${VERSION}-shell-ios-arm64-unsigned.ipa"
IPA_PATH="$OUT_DIR/$IPA_NAME"
SUMS_PATH="$OUT_DIR/SHA256SUMS.txt"

echo "==> wolf-shell iOS engine-only unsigned IPA packager"
echo "    version     : $VERSION (MARKETING_VERSION=$MARKETING_VERSION, CURRENT_PROJECT_VERSION=$BUILD_NUMBER)"
echo "    lib dir     : $LIB_DIR"
echo "    xcodeproj   : $XCODEPROJ"
echo "    derived-data: $DERIVED_DATA"
echo "    app-dir     : ${APP_DIR:-<xcodebuild output>}"
echo "    out-dir     : $OUT_DIR"
echo "    ipa         : $IPA_PATH"

if [ "$DRY_RUN" -eq 1 ]; then
    if [ "$SKIP_BUILD" -eq 0 ] && [ -z "$LIB_OPT" ]; then
        echo "    would run   : bash tools/build-shell-ios.sh --profile release-dist"
    else
        echo "    would skip  : Rust staticlib build"
    fi
    if [ -z "$APP_DIR_OPT" ]; then
        if [ "$SKIP_XCODEGEN" -eq 0 ]; then
            echo "    would run   : (cd ios-shell && xcodegen generate)"
        fi
        if [ "$SKIP_XCODEBUILD" -eq 0 ]; then
            echo "    would run   : xcodebuild -project $XCODEPROJ -scheme $SCHEME -configuration $CONFIGURATION -sdk iphoneos -derivedDataPath $DERIVED_DATA CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO build"
        fi
    fi
    echo "    would stage : Payload/ImoutoLife.app (engine-only; reject Data/ and *.sav; preserve Unix exec modes)"
    echo "    would write : $IPA_PATH"
    echo "    would write : $SUMS_PATH"
    if [ "$SKIP_AUDIT" -eq 0 ]; then
        echo "    would run   : $PYTHON_BIN tools/release_audit.py --platform ios-shell --dist $OUT_DIR"
    fi
    echo "dry-run: exiting without modifying any files."
    exit 0
fi

if [ -z "$APP_DIR" ]; then
    if [ "$SKIP_BUILD" -eq 0 ] && [ -z "$LIB_OPT" ]; then
        echo "==> Step 1/4: building libwolf_shell.a (release-dist, aarch64-apple-ios)"
        bash "$BUILD_SCRIPT" --profile release-dist
    else
        echo "==> Step 1/4: skipping Rust staticlib build"
    fi

    if [ -z "$XCODEGEN_CMD" ]; then
        XCODEGEN_CMD="xcodegen"
    fi
    if [ -z "$XCODEBUILD_CMD" ]; then
        XCODEBUILD_CMD="xcodebuild"
    fi

    if [ "$SKIP_XCODEGEN" -eq 0 ]; then
        echo "==> Step 2/4: generating Xcode project via xcodegen"
        command -v "$XCODEGEN_CMD" >/dev/null 2>&1 || die "xcodegen not found: $XCODEGEN_CMD (install with: brew install xcodegen)"
        if [ -n "$PROJECT_OPT" ]; then
            (cd "$IOS_SHELL_DIR" && "$XCODEGEN_CMD" generate --spec project.yml --project "$XCODEPROJ")
        else
            (cd "$IOS_SHELL_DIR" && "$XCODEGEN_CMD" generate)
        fi
    else
        echo "==> Step 2/4: skipping xcodegen (--skip-xcodegen)"
    fi

    if [ "$SKIP_XCODEBUILD" -eq 0 ]; then
        echo "==> Step 3/4: building unsigned ImoutoLife.app with xcodebuild"
        [ -d "$XCODEPROJ" ] || die "Xcode project not found: $XCODEPROJ"
        [ -s "$LIB_FILE" ] || die "libwolf_shell.a missing or empty: $LIB_FILE (build it first or pass --lib)"
        if [ -z "$XCODEBUILD_CUSTOM" ]; then
            HOST_OS="$(uname -s 2>/dev/null || echo unknown)"
            [ "$HOST_OS" = "Darwin" ] || die "xcodebuild requires macOS (current host: $HOST_OS); use --app-dir for offline packaging of a prebuilt .app"
        fi
        command -v "$XCODEBUILD_CMD" >/dev/null 2>&1 || die "xcodebuild not found: $XCODEBUILD_CMD"
        XCODE_ARGS=(
            -project "$XCODEPROJ"
            -scheme "$SCHEME"
            -configuration "$CONFIGURATION"
            -sdk iphoneos
            -derivedDataPath "$DERIVED_DATA"
            CODE_SIGNING_ALLOWED=NO
            CODE_SIGNING_REQUIRED=NO
            ARCHS=arm64
            ONLY_ACTIVE_ARCH=YES
            MARKETING_VERSION="$MARKETING_VERSION"
            CURRENT_PROJECT_VERSION="$BUILD_NUMBER"
            "WOLF_LIB_DIR=$LIB_DIR"
            build
        )
        "$XCODEBUILD_CMD" "${XCODE_ARGS[@]}"
        DEFAULT_APP="$DERIVED_DATA/Build/Products/Release-iphoneos/ImoutoLife.app"
        if [ -d "$DEFAULT_APP" ]; then
            APP_DIR="$DEFAULT_APP"
        else
            APP_DIR="$(find "$DERIVED_DATA/Build/Products" -maxdepth 3 -type d -name 'ImoutoLife.app' 2>/dev/null | head -n1 || true)"
        fi
    else
        echo "==> Step 3/4: skipping xcodebuild (--skip-xcodebuild)"
        DEFAULT_APP="$DERIVED_DATA/Build/Products/Release-iphoneos/ImoutoLife.app"
        if [ -d "$DEFAULT_APP" ]; then
            APP_DIR="$DEFAULT_APP"
        fi
    fi
fi

[ -n "$APP_DIR" ] && [ -d "$APP_DIR" ] || die ".app bundle directory not found: ${APP_DIR:-<none>}"
[ -s "$APP_DIR/ImoutoLife" ] || die "app main executable missing or empty: $APP_DIR/ImoutoLife"
[ -f "$APP_DIR/Info.plist" ] || die "app Info.plist missing: $APP_DIR/Info.plist"

echo "==> packaging engine-only IPA from $APP_DIR"
"$PYTHON_BIN" - \
    "$(to_native_path "$APP_DIR")" \
    "$(to_native_path "$OUT_DIR")" \
    "$(to_native_path "$IPA_PATH")" \
    "$(to_native_path "$SUMS_PATH")" \
    "$IPA_NAME" <<'PY'
import hashlib
import os
import plistlib
import re
import shutil
import stat
import sys
import tempfile
import time
import zipfile
from pathlib import Path, PurePosixPath

app_dir = Path(sys.argv[1])
out_dir = Path(sys.argv[2])
ipa_path = Path(sys.argv[3])
sums_path = Path(sys.argv[4])
ipa_name = sys.argv[5]

SAVEDATA_RE = re.compile(r"^savedata.*\.sav$", re.IGNORECASE)


def fail(message: str) -> None:
    print(f"error: {message}", file=sys.stderr)
    raise SystemExit(1)


def zip_datetime(timestamp: float) -> tuple[int, int, int, int, int, int]:
    try:
        value = time.localtime(timestamp)
    except (OSError, OverflowError, ValueError):
        return (1980, 1, 1, 0, 0, 0)
    year = min(max(value.tm_year, 1980), 2107)
    return (year, value.tm_mon, value.tm_mday, value.tm_hour, value.tm_min, value.tm_sec)


main_exe = app_dir / "ImoutoLife"
if main_exe.is_symlink() or not main_exe.is_file() or main_exe.stat().st_size <= 0:
    fail(f"app main executable must be a non-empty regular file: {main_exe}")
if (app_dir / "Data").exists() or (app_dir / "Data").is_symlink():
    fail(
        f"refusing to package engine-only IPA: {app_dir / 'Data'} exists; "
        "remove game Data from .app (inject private Data later with tools/inject-ios-data.sh)"
    )

plist_path = app_dir / "Info.plist"
try:
    with plist_path.open("rb") as handle:
        info_plist = plistlib.load(handle)
except Exception as error:
    fail(f"cannot parse app Info.plist ({plist_path}): {error}")
if not isinstance(info_plist, dict):
    fail("app Info.plist root must be a dictionary")
exec_name = info_plist.get("CFBundleExecutable")
if isinstance(exec_name, str) and not exec_name.startswith("$(") and exec_name != "ImoutoLife":
    fail(
        f"Info.plist CFBundleExecutable={exec_name!r} does not match packaged binary 'ImoutoLife'"
    )

resolved_root = app_dir.resolve()
dir_entries: list[tuple[str, float]] = []
file_entries: list[tuple[str, Path | bytes, float, int]] = []
saw_top_dir = False

for root, dirnames, filenames in os.walk(app_dir, followlinks=False):
    root_path = Path(root)
    rel_root = root_path.relative_to(app_dir)
    dirnames.sort()
    filenames.sort()

    for dirname in list(dirnames):
        full = root_path / dirname
        rel = (rel_root / dirname).as_posix() if rel_root.parts else dirname
        if dirname == "__MACOSX" or dirname == ".DS_Store":
            dirnames.remove(dirname)
            continue
        if SAVEDATA_RE.match(dirname) or dirname.lower().endswith(".sav"):
            fail(f"forbidden save artifact name in .app directory tree: {rel}")
        if full.is_symlink():
            dirnames.remove(dirname)
            target_bytes = os.readlink(full).encode("utf-8")
            resolved_link = (full.parent / os.readlink(full)).resolve()
            if not resolved_link.is_relative_to(resolved_root):
                fail(f"symlink escapes .app bundle: {rel} -> {os.readlink(full)}")
            file_entries.append((rel, target_bytes, full.lstat().st_mtime, stat.S_IFLNK | 0o777))

    rel_dir_arc = (
        f"Payload/ImoutoLife.app/{rel_root.as_posix()}/"
        if rel_root.parts
        else "Payload/ImoutoLife.app/"
    )
    dir_entries.append((rel_dir_arc, root_path.stat().st_mtime))
    if not rel_root.parts:
        saw_top_dir = True

    for filename in filenames:
        full = root_path / filename
        rel = (rel_root / filename).as_posix() if rel_root.parts else filename
        if filename in (".DS_Store",) or filename.startswith("._"):
            continue
        lower = filename.lower()
        if SAVEDATA_RE.match(filename) or lower.endswith(".sav") or lower.endswith(".sav.prev"):
            fail(f"forbidden save artifact inside .app: {rel}")
        if full.is_symlink():
            link_text = os.readlink(full)
            resolved_link = (full.parent / link_text).resolve()
            if not resolved_link.is_relative_to(resolved_root):
                fail(f"symlink escapes .app bundle: {rel} -> {link_text}")
            file_entries.append((rel, link_text.encode("utf-8"), full.lstat().st_mtime, stat.S_IFLNK | 0o777))
            continue
        st = full.stat()
        if not stat.S_ISREG(st.st_mode):
            fail(f"non-regular file inside .app: {rel}")
        if rel == "ImoutoLife":
            mode = stat.S_IFREG | 0o755
        elif os.name != "nt" and (st.st_mode & 0o111):
            mode = stat.S_IFREG | (st.st_mode & 0o777)
        else:
            mode = stat.S_IFREG | 0o644
        file_entries.append((rel, full, st.st_mtime, mode))

if not saw_top_dir:
    fail("internal staging error: app root was not visited")

out_dir.mkdir(parents=True, exist_ok=True)
fd, tmp_name = tempfile.mkstemp(prefix=f".{ipa_name}.", suffix=".tmp", dir=str(out_dir))
os.close(fd)
tmp_zip = Path(tmp_name)

try:
    with zipfile.ZipFile(tmp_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6, allowZip64=True) as archive:
        root_info = zipfile.ZipInfo("Payload/", date_time=(1980, 1, 1, 0, 0, 0))
        root_info.create_system = 3
        root_info.compress_type = zipfile.ZIP_STORED
        root_info.external_attr = ((stat.S_IFDIR | 0o755) & 0xFFFF) << 16 | 0x10
        archive.writestr(root_info, b"")

        for arcname, mtime in dir_entries:
            info = zipfile.ZipInfo(arcname, date_time=zip_datetime(mtime))
            info.create_system = 3
            info.compress_type = zipfile.ZIP_STORED
            info.external_attr = ((stat.S_IFDIR | 0o755) & 0xFFFF) << 16 | 0x10
            archive.writestr(info, b"")

        for rel, source, mtime, mode in sorted(file_entries, key=lambda item: item[0]):
            arcname = f"Payload/ImoutoLife.app/{rel}"
            info = zipfile.ZipInfo(arcname, date_time=zip_datetime(mtime))
            info.create_system = 3
            info.external_attr = (mode & 0xFFFF) << 16
            if (mode & 0o170000) == stat.S_IFLNK or PurePosixPath(rel).suffix.lower() in (".png", ".car", ".pak"):
                info.compress_type = zipfile.ZIP_STORED
            else:
                info.compress_type = zipfile.ZIP_DEFLATED
            if isinstance(source, bytes):
                archive.writestr(info, source)
            else:
                with archive.open(info, "w") as dst, source.open("rb") as src:
                    shutil.copyfileobj(src, dst, 1024 * 1024)

    with zipfile.ZipFile(tmp_zip, "r") as archive:
        bad = archive.testzip()
        if bad is not None:
            fail(f"IPA CRC verification failed on entry: {bad}")
        infos = {info.filename: info for info in archive.infolist()}
        exe_info = infos.get("Payload/ImoutoLife.app/ImoutoLife")
        if exe_info is None:
            fail("packaged IPA missing Payload/ImoutoLife.app/ImoutoLife")
        if exe_info.create_system != 3 or ((exe_info.external_attr >> 16) & 0o111) == 0:
            fail("packaged main executable lost Unix executable permissions")
        for name in archive.namelist():
            normalized = name.replace("\\", "/")
            if "\\" in name or ".." in PurePosixPath(normalized).parts:
                fail(f"unsafe member path in IPA: {name!r}")
            if normalized.startswith("Payload/ImoutoLife.app/Data/") or normalized == "Payload/ImoutoLife.app/Data":
                fail(f"engine-only IPA must not contain Data/: {name}")

    os.replace(tmp_zip, ipa_path)
finally:
    if tmp_zip.exists():
        tmp_zip.unlink(missing_ok=True)

digest = hashlib.sha256()
with ipa_path.open("rb") as handle:
    for chunk in iter(lambda: handle.read(1024 * 1024), b""):
        digest.update(chunk)
hex_digest = digest.hexdigest()

tmp_sums = sums_path.with_name(f".{sums_path.name}.{os.getpid()}.tmp")
try:
    with tmp_sums.open("w", encoding="utf-8", newline="\n") as handle:
        handle.write(f"{hex_digest}  {ipa_name}\n")
    os.replace(tmp_sums, sums_path)
finally:
    if tmp_sums.exists():
        tmp_sums.unlink(missing_ok=True)

print(f"wrote {ipa_name} ({ipa_path.stat().st_size} bytes, files={len(file_entries)}, dirs={len(dir_entries)})")
print(f"sha256: {hex_digest}  {ipa_name}")
PY

if [ "$SKIP_AUDIT" -eq 0 ]; then
    echo "==> auditing iOS shell engine-only IPA with release_audit.py"
    "$PYTHON_BIN" "$(to_native_path "$RELEASE_AUDIT_TOOL")" \
        --platform ios-shell \
        --dist "$(to_native_path "$OUT_DIR")"
fi

echo "==> iOS shell engine-only unsigned IPA ready"
echo "    ipa  : $IPA_PATH"
echo "    sums : $SUMS_PATH"
