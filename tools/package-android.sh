#!/usr/bin/env bash
# tools/package-android.sh - build and package the Android arm64-v8a APK.
#
# Profiles:
#   standard-lossless -> work/out/dist/android/<version>/ (VP8L + WOLFDLT1 media)
#
# Produces:
#   <profile output>/<version>/
#     ImoutoLife-<version>-android-arm64.apk       signed APK (standard)
#     README_ANDROID.txt               installation and troubleshooting guide
#     checksums.txt                    SHA-256 checksums for package files
#     SHA256SUMS.txt                   checksums for current-version APKs
#
# Packaging pipeline:
#   1. Preflight the newest local aggressive Android custom template (falling
#      back to official 4.7.x templates only when absent), JDK, SDK, NDK,
#      preset, GDExtension manifest, and data manifest.
#   2. Build libwolf_gdext.so (arm64-v8a) via tools/build-android.sh (unless
#      --skip-build) and ensure target/release-dist/media-pack.exe is built.
#   3. Pack media assets into work/out/android/media.pak (zstd auto level 9).
#   4. Stage plaintext data (without the retail Japanese font) + media.pak.blob.cfb + clean System.sav +
#      android_data_manifest.json into godot/android_data/ (always cleaned up on
#      EXIT via trap so Windows packaging is never polluted).
#   5. Export APK using Godot prebuilt templates (use_gradle_build=false; no
#      Gradle download needed).  Defaults to --debug (auto-generates a debug
#      keystore at work/out/android/debug.keystore if none is supplied) for
#      out-of-the-box local builds; pass --release + --keystore for release
#      signing.
#   6. Verify the APK contents via tools/package/android_data.py verify-apk.
#
# Usage:
#   tools/package-android.sh [options]
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO"
source tools/env.sh >/dev/null 2>&1
source tools/package/custom_template_lookup.sh

VERSION=""
DATA_ROOT="work/Data"
MANIFEST="tools/package/release-data.manifest"
OUT_DIR=""
DELTA_SRC_OPT=""
RELEASE_PROFILE="standard-lossless"
SYSTEM_SAVE_OPT=""
GODOT="${GODOT_BIN:-$(command -v godot 2>/dev/null || command -v Godot 2>/dev/null || true)}"
TEMPLATE_OPT="${GODOT_TEMPLATE_ANDROID:-}"
TEMPLATE_BACKUP=""
PRESET_NAME="Android"
NDK_OPT=""
API_LEVEL="24"
BUILD_MODE="debug"
KEYSTORE_OPT=""
KS_USER_OPT=""
KS_PASS_OPT=""
SKIP_BUILD=0
FORCE=0
DRY_RUN=0
CLEAN_TEXT=1
TEXT_MAP="$REPO/tools/package/text_cleanup_map.toml"
CLEAN_CLI="${WOLF_CLI_BIN:-}"
MEDIA_PREFIXES=(
    "Picture/"
    "cg/"
    "BGM/"
    "SE/"
    "CharaChip/"
    "SystemFile/"
    "BalloonBase_CafeLatte/"
)
ANDROID_EXCLUDED_FONTS=(
    "◆GenJyuuGothicX-P-Bold.ttf"
    "07やさしさゴシックボールド.ttf"
)

usage() {
    cat <<'USAGE'
Usage: tools/package-android.sh [options]

  --version V          package version (default: [workspace.package])
  --data-root DIR      unpacked game data (default: work/Data)
  --manifest FILE      release Data allowlist
                       (default: tools/package/release-data.manifest)
  --delta-src DIR      reuse an existing lossless staging tree named media-src
  --out-dir DIR        output folder (default: work/out/dist/android/<version>;
                       the standard output root and APK name are unchanged)
  --system-save FILE   clean System.sav to ship (default: retail template,
                       then <data-root>/Save/System.sav)
  --godot PATH         Godot editor executable (default: GODOT_BIN or PATH)
  --template FILE      custom Android template APK (default:
                       GODOT_TEMPLATE_ANDROID, else newest local aggressive
                       template; official templates are the final fallback)
  --preset NAME        export preset (default: "Android")
  --no-clean-text      keep the staged display strings byte-for-byte
  --ndk PATH           Android NDK path (forwarded to tools/build-android.sh)
  --api LEVEL          Android API level for NDK build (default: 24)
  --debug              export with Godot --export-debug and debug keystore
                       (default; auto-generates work/out/android/debug.keystore
                       when --keystore is omitted; libwolf_gdext.so is still
                       built with --release for normal game performance)
  --release            export with Godot --export-release (requires --keystore
                       or configured release keystore)
  --keystore FILE      keystore path (.keystore / .jks) for signing
  --ks-user NAME       keystore alias (debug default: androiddebugkey)
  --ks-pass PASS       keystore password (debug default: android)
  --skip-build         reuse godot/bin/android/arm64-v8a/libwolf_gdext.so
                       and target/release/wolf-cli(.exe) (media-pack.exe is
                       still built if missing)
  --force              replace an existing --out-dir
  --dry-run            preflight and data-plan only: report manifest totals,
                       template/JDK/NDK/SO status without modifying any files
  -h, --help           show this help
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

WORK_OUT_ROOT="$(realpath -m -- "$REPO/work/out")"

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
        "$WORK_OUT_ROOT/"*)
            return 0 ;;
    esac
    if is_windows_host; then
        local root_lower target_lower
        root_lower="$(printf '%s' "$WORK_OUT_ROOT" | tr '[:upper:]' '[:lower:]')"
        target_lower="$(printf '%s' "$target" | tr '[:upper:]' '[:lower:]')"
        case "$target_lower" in
            "$root_lower"|"$root_lower/")
                die "refusing $label at work/out root: $target" ;;
            "$root_lower/"*)
                return 0 ;;
        esac
    fi
    die "refusing $label outside work/out: $target"
}

safe_rm_rf_work_out() {
    require_under_work_out "deletion" "$1"
    rm -rf -- "$(realpath -m -- "$1")"
}

safe_remove_android_staging() {
    local expected actual
    expected="$(realpath -m -- "$GODOT_PROJECT/android_data")"
    actual="$(realpath -m -- "$1")"
    [ "$actual" = "$expected" ] || \
        die "refusing to delete unexpected staging path: $actual"
    rm -rf -- "$actual"
}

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

clean_staged_text() {
    local staged="$1"
    if [ "$CLEAN_TEXT" -eq 0 ]; then
        echo "==> display-text cleanup skipped (--no-clean-text)"
        return 0
    fi
    ensure_clean_cli
    echo "==> cleaning display text in $staged"
    "$CLEAN_CLI" clean-data --in "$staged" --map "$TEXT_MAP" --blob-suffix .blob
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

PYTHON_BIN="$(find_python)" || die "Python 3 was not found; set PYTHON_BIN."
"$PYTHON_BIN" -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 9) else 1)' || \
    die "Python 3.9 or newer is required: $PYTHON_BIN"
export PYTHON_BIN
export PYTHON="$PYTHON_BIN"

to_posix_path() {
    local raw="$1"
    [ -n "$raw" ] || return 0
    if command -v cygpath >/dev/null 2>&1; then
        cygpath -u "$raw"
    else
        printf '%s\n' "$raw"
    fi
}

to_win_path() {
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
        *) path="$REPO/$raw" ;;
    esac
    realpath -m -- "$path"
}

restore_export_preset() {
    if [ -n "$TEMPLATE_BACKUP" ] && [ -f "$TEMPLATE_BACKUP" ]; then
        cp -f -- "$TEMPLATE_BACKUP" "$PRESET_FILE"
        rm -f -- "$TEMPLATE_BACKUP"
        TEMPLATE_BACKUP=""
    fi
}

apply_preset_overrides() {
    if [ -n "$TEMPLATE_OPT" ]; then
        [ -f "$TEMPLATE_OPT" ] || die "custom Android template not found: $TEMPLATE_OPT"
    fi
    TEMPLATE_BACKUP="$REPO/work/out/export_presets.android.$$.cfg"
    mkdir -p "$REPO/work/out"
    cp -f -- "$PRESET_FILE" "$TEMPLATE_BACKUP"
    local patch_args=(
        --preset-file "$PRESET_FILE"
        --preset "$PRESET_NAME"
        --set "version/name=$VERSION"
        --set-raw "version/code=$VERSION_CODE"
    )
    if [ -n "$TEMPLATE_OPT" ]; then
        patch_args+=(
            --template "$TEMPLATE_OPT"
            --template-key "custom_template/$BUILD_MODE"
        )
    fi
    "$PYTHON_BIN" "$PRESET_TEMPLATE_TOOL" \
        "${patch_args[@]}"
    grep -Fq "version/name=\"$VERSION\"" "$PRESET_FILE" || \
        die "failed to apply version/name=$VERSION to Android export preset"
    grep -Fq "version/code=$VERSION_CODE" "$PRESET_FILE" || \
        die "failed to apply version/code=$VERSION_CODE to Android export preset"
    echo "==> Android preset version: $VERSION (code=$VERSION_CODE)"
    if [ -n "$TEMPLATE_OPT" ]; then
        echo "==> custom Android $BUILD_MODE template: $TEMPLATE_OPT"
    fi
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version)     need_arg "$@"; VERSION="$2"; shift 2 ;;
        --data-root)   need_arg "$@"; DATA_ROOT="$2"; shift 2 ;;
        --manifest)    need_arg "$@"; MANIFEST="$2"; shift 2 ;;
        --delta-src)   need_arg "$@"; DELTA_SRC_OPT="$2"; shift 2 ;;
        --out-dir)     need_arg "$@"; OUT_DIR="$2"; shift 2 ;;
        --system-save) need_arg "$@"; SYSTEM_SAVE_OPT="$2"; shift 2 ;;
        --godot)       need_arg "$@"; GODOT="$2"; shift 2 ;;
        --template)    need_arg "$@"; TEMPLATE_OPT="$2"; shift 2 ;;
        --preset)      need_arg "$@"; PRESET_NAME="$2"; shift 2 ;;
        --no-clean-text) CLEAN_TEXT=0; shift ;;
        --ndk)         need_arg "$@"; NDK_OPT="$2"; shift 2 ;;
        --api)         need_arg "$@"; API_LEVEL="$2"; shift 2 ;;
        --debug)       BUILD_MODE="debug"; shift ;;
        --release)     BUILD_MODE="release"; shift ;;
        --keystore)    need_arg "$@"; KEYSTORE_OPT="$2"; shift 2 ;;
        --ks-user)     need_arg "$@"; KS_USER_OPT="$2"; shift 2 ;;
        --ks-pass)     need_arg "$@"; KS_PASS_OPT="$2"; shift 2 ;;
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
if [ -z "$TEMPLATE_OPT" ]; then
    if TEMPLATE_OPT="$(find_latest_aggressive_template "$REPO" android)"; then
        echo "==> using default aggressive custom Android template: $TEMPLATE_OPT"
    fi
fi
BASE_VERSION="${VERSION%%-*}"
VERSION_CODE="$("$PYTHON_BIN" - "$BASE_VERSION" <<'PY'
import re
import sys

match = re.match(r"^(\d+)(?:\.(\d+))?(?:\.(\d+))?", sys.argv[1])
if not match:
    print(1)
else:
    major = int(match.group(1))
    minor = int(match.group(2) or 0)
    patch = int(match.group(3) or 0)
    print(major * 10000 + minor * 100 + patch)
PY
)"
PROFILE_LABEL="standard-lossless（统一无损媒体）"
PROFILE_NOTE="standard-lossless：media.pak 由完整 VP8L、JPG 元数据剥离与 WOLFDLT1 Modes 1-3 有界差分自动择优生成。"
DEFAULT_OUT_ROOT="$REPO/work/out/dist/android"

DATA_ROOT="$(abs_path "$DATA_ROOT")"
[ -d "$DATA_ROOT/BasicData" ] || die "data root has no BasicData: $DATA_ROOT"
MANIFEST="$(abs_path "$MANIFEST")"
[ -f "$MANIFEST" ] || die "release manifest not found: $MANIFEST"

if [ -z "$OUT_DIR" ]; then
    OUT_DIR="$DEFAULT_OUT_ROOT/$VERSION"
fi
OUT_DIR="$(abs_path "$OUT_DIR")"

GODOT_PROJECT="$REPO/godot"
PRESET_FILE="$GODOT_PROJECT/export_presets.cfg"
GDEXT_FILE="$GODOT_PROJECT/bin/wolf_gdext.gdextension"
SO_FILE="$GODOT_PROJECT/bin/android/arm64-v8a/libwolf_gdext.so"
STAGE_DATA_DIR="$GODOT_PROJECT/android_data"
ANDROID_WORK_DIR="$REPO/work/out/android"
MEDIA_PAK="$ANDROID_WORK_DIR/media.pak"
DEFAULT_DEBUG_KEYSTORE="$ANDROID_WORK_DIR/debug.keystore"
MEDIA_PACK_BIN="$REPO/target/release-dist/media-pack.exe"
MEDIA_RAW_BIN="$REPO/target/debug/media-raw.exe"
RELEASE_DATA_TOOL="$REPO/tools/package/release_data.py"
LOSSLESS_MEDIA_TOOL="$REPO/tools/package/lossless_media.py"
DELTA_MEDIA_TOOL="$REPO/tools/package/delta_media.py"
ANDROID_DATA_TOOL="$REPO/tools/package/android_data.py"
PRESET_TEMPLATE_TOOL="$REPO/tools/package/export_preset_template.py"
BUILD_ANDROID_SCRIPT="$REPO/tools/build-android.sh"
GODOT_HEADLESS_TOOL="$REPO/tools/run_godot_headless.py"
RELEASE_AUDIT_TOOL="$REPO/tools/release_audit.py"
DELTA_MEDIA_ROOT="$REPO/work/out/delta/$VERSION/media-src"
DELTA_REPORT="$REPO/work/out/delta/$VERSION/delta-report.json"
PACK_SOURCE_ROOT="$DATA_ROOT"
APK_NAME="ImoutoLife-${VERSION}-android-arm64.apk"
ANDROID_ARTIFACT_NAMES=(
    "ImoutoLife-${VERSION}-android-arm64.apk"
)
APK_PATH="$OUT_DIR/$APK_NAME"

[ -f "$RELEASE_DATA_TOOL" ] || die "release Data helper missing: $RELEASE_DATA_TOOL"
[ -f "$LOSSLESS_MEDIA_TOOL" ] || \
    die "lossless media helper missing: $LOSSLESS_MEDIA_TOOL"
[ -f "$DELTA_MEDIA_TOOL" ] || \
    die "delta media helper missing: $DELTA_MEDIA_TOOL"
[ -f "$ANDROID_DATA_TOOL" ] || die "Android Data helper missing: $ANDROID_DATA_TOOL"
[ -f "$PRESET_TEMPLATE_TOOL" ] || die "export-template helper missing: $PRESET_TEMPLATE_TOOL"
[ -f "$BUILD_ANDROID_SCRIPT" ] || die "Android build script missing: $BUILD_ANDROID_SCRIPT"
[ -f "$GODOT_HEADLESS_TOOL" ] || \
    die "Godot headless wrapper missing: $GODOT_HEADLESS_TOOL"
[ -f "$RELEASE_AUDIT_TOOL" ] || \
    die "release audit helper missing: $RELEASE_AUDIT_TOOL"
[ -x "$GODOT" ] || die "Godot executable not found: $GODOT"
[ -f "$PRESET_FILE" ] || die "missing export preset file: $PRESET_FILE"
[ -f "$GDEXT_FILE" ] || die "missing GDExtension manifest: $GDEXT_FILE"
grep -Fxq 'window/handheld/orientation=4' "$GODOT_PROJECT/project.godot" || \
    die "godot/project.godot must set window/handheld/orientation=4 (sensorLandscape)"

DELTA_SRC=""
if [ -n "$DELTA_SRC_OPT" ]; then
    DELTA_SRC="$(abs_path "$DELTA_SRC_OPT")"
    [ -d "$DELTA_SRC" ] || die "delta media staging tree missing: $DELTA_SRC"
    [ "$(basename "$DELTA_SRC")" = "media-src" ] || \
        die "delta media staging tree must be named media-src: $DELTA_SRC"
fi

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
else
    die "no clean System.sav template found (checked work/out/retail_saves/System.sav and $DATA_ROOT/Save/System.sav)"
fi
[ -s "$SYSTEM_SAVE" ] || die "System.sav template is empty: $SYSTEM_SAVE"
[ "$(basename "$SYSTEM_SAVE" | tr '[:upper:]' '[:lower:]')" = "system.sav" ] || \
    die "System.sav template must be named System.sav: $SYSTEM_SAVE"

# Validate Android preset in export_presets.cfg.
extract_preset_index() {
    awk -v target="$PRESET_NAME" '
        /^\[preset\.[0-9]+\]$/ {
            idx = $0
            sub(/^\[preset\./, "", idx)
            sub(/\]$/, "", idx)
            in_preset = 1
            next
        }
        /^\[/ {
            in_preset = 0
            next
        }
        in_preset && $0 == "name=\"" target "\"" {
            print idx
            found = 1
            exit
        }
        END {
            if (!found) exit 1
        }
    ' "$PRESET_FILE"
}

extract_section() {
    local header="$1"
    awk -v hdr="$header" '
        $0 == hdr { in_sec = 1; next }
        /^\[/ { if (in_sec) exit }
        in_sec { print }
    ' "$PRESET_FILE"
}

PRESET_INDEX="$(extract_preset_index)" || die "export preset not found: $PRESET_NAME"
PRESET_SECTION="$(extract_section "[preset.${PRESET_INDEX}]")"
PRESET_OPTIONS="$(extract_section "[preset.${PRESET_INDEX}.options]")"

for expected in \
    'platform="Android"' \
    'export_filter="all_resources"'
do
    grep -Fq -- "$expected" <<< "$PRESET_SECTION" || \
        die "export preset $PRESET_NAME ([preset.$PRESET_INDEX]) is missing: $expected"
done
grep -Fq 'android_data/*' <<< "$PRESET_SECTION" || \
    die "export preset $PRESET_NAME include_filter must include android_data/*"
grep -Fq 'bin/android/arm64-v8a/*.so' <<< "$PRESET_SECTION" || \
    die "export preset $PRESET_NAME exclude_filter must exclude bin/android/arm64-v8a/*.so"
if grep -Eq '^include_filter=.*bin/android/.*\.so' <<< "$PRESET_SECTION"; then
    die "export preset $PRESET_NAME include_filter must not pack Android .so files into the PCK"
fi
grep -Fq 'addons/godot_ai/*' <<< "$PRESET_SECTION" || \
    die "export preset $PRESET_NAME exclude_filter must exclude addons/godot_ai/*"
grep -Fq 'tests/*' <<< "$PRESET_SECTION" || \
    die "export preset $PRESET_NAME exclude_filter must exclude tests/*"
grep -Fq 'bin/*.dll' <<< "$PRESET_SECTION" || \
    die "export preset $PRESET_NAME exclude_filter must exclude bin/*.dll"
grep -Fq 'architectures/arm64-v8a=true' <<< "$PRESET_OPTIONS" || \
    die "export preset $PRESET_NAME must enable architectures/arm64-v8a=true"
grep -Fq 'gradle_build/use_gradle_build=false' <<< "$PRESET_OPTIONS" || \
    die "export preset $PRESET_NAME must set gradle_build/use_gradle_build=false"

grep -Fq 'android.debug.arm64 = "res://bin/android/arm64-v8a/libwolf_gdext.so"' "$GDEXT_FILE" || \
    die "$GDEXT_FILE does not declare android.debug.arm64"
grep -Fq 'android.release.arm64 = "res://bin/android/arm64-v8a/libwolf_gdext.so"' "$GDEXT_FILE" || \
    die "$GDEXT_FILE does not declare android.release.arm64"

TEMPLATE_DIR=""
check_android_templates() {
    local version_line template_key template_root
    local missing=0
    local name

    if [ -n "$TEMPLATE_OPT" ]; then
        if [ ! -f "$TEMPLATE_OPT" ]; then
            echo "error: custom Android template not found: $TEMPLATE_OPT" >&2
            return 1
        fi
        echo "==> Android export template: custom $BUILD_MODE template ($TEMPLATE_OPT)"
        return 0
    fi

    version_line="$("$GODOT" --version 2>/dev/null | head -n1 | tr -d '\r')"
    template_key="$(printf '%s\n' "$version_line" \
        | sed -E 's/^([0-9]+\.[0-9]+(\.[0-9]+)?)\.(stable|beta[0-9]+|rc[0-9]+).*/\1.\3/')"
    if [ "$template_key" = "$version_line" ] || [ -z "$template_key" ]; then
        echo "error: cannot derive Godot export-template version from: $version_line" >&2
        return 1
    fi
    template_root="${GODOT_EXPORT_TEMPLATES:-$(to_posix_path "${APPDATA:-$HOME/AppData/Roaming}")/Godot/export_templates}"
    TEMPLATE_DIR="$template_root/$template_key"

    for name in android_debug.apk android_release.apk; do
        if [ ! -f "$TEMPLATE_DIR/$name" ]; then
            echo "  missing: $TEMPLATE_DIR/$name" >&2
            missing=1
        fi
    done
    if [ "$missing" -ne 0 ]; then
        echo "error: Godot Android export templates for $template_key are incomplete." >&2
        echo "       Expected directory: $TEMPLATE_DIR" >&2
        echo "       Install official templates via Godot Editor > Manage Export Templates." >&2
        return 1
    fi
    echo "==> Android export templates: $TEMPLATE_DIR (android_debug.apk, android_release.apk)"
}

JDK_DIR=""
KEYTOOL_BIN=""
windows_drive_roots() {
    command -v mount >/dev/null 2>&1 || return 0
    mount | sed -n 's/^\([A-Za-z]\): on \(\/[A-Za-z]\) .*/\2/p' | sort -u
}

find_jdk() {
    local raw candidate kt_bin d root drive java_bin java_home
    local search_list=(
        "${JAVA_HOME:-}"
        "${JAVA21_HOME:-}"
    )
    local search_roots=()

    for root in "${ProgramW6432:-}" "${ProgramFiles:-}"; do
        [ -n "$root" ] || continue
        search_roots+=("$(to_posix_path "$root")")
    done
    for drive in $(windows_drive_roots); do
        [ -d "$drive" ] || continue
        search_roots+=("$drive/Program Files" "$drive")
    done
    if [ -n "${LOCALAPPDATA:-}" ]; then
        search_roots+=("$(to_posix_path "$LOCALAPPDATA")/Programs/Eclipse Adoptium")
    fi
    if [ -n "${USERPROFILE:-}" ]; then
        search_roots+=("$(to_posix_path "$USERPROFILE")/.jdks")
    fi

    shopt -s nullglob
    for root in "${search_roots[@]}"; do
        for d in "$root"/Java/jdk-* "$root"/Eclipse\ Adoptium/jdk-* "$root"/jdk-*; do
            search_list+=("$d")
        done
    done
    shopt -u nullglob

    java_bin="$(command -v java.exe 2>/dev/null || command -v java 2>/dev/null || true)"
    if [ -n "$java_bin" ]; then
        java_home="$("$java_bin" -XshowSettings:properties -version 2>&1 \
            | sed -n 's/^[[:space:]]*java\.home = //p' | head -n1 | tr -d '\r')"
        [ -n "$java_home" ] && search_list+=("$java_home")
    fi

    for raw in "${search_list[@]}"; do
        [ -n "$raw" ] || continue
        candidate="$(to_posix_path "$raw")"
        if [ -x "$candidate/bin/keytool.exe" ]; then
            JDK_DIR="$candidate"
            KEYTOOL_BIN="$candidate/bin/keytool.exe"
            return 0
        elif [ -x "$candidate/bin/keytool" ]; then
            JDK_DIR="$candidate"
            KEYTOOL_BIN="$candidate/bin/keytool"
            return 0
        fi
    done

    kt_bin="$(command -v keytool.exe 2>/dev/null || command -v keytool 2>/dev/null || true)"
    if [ -n "$kt_bin" ] && [ -x "$kt_bin" ]; then
        KEYTOOL_BIN="$kt_bin"
        JDK_DIR="$(cd "$(dirname "$kt_bin")/.." && pwd)"
        return 0
    fi
    return 1
}

is_valid_ndk_dir() {
    local dir="$1"
    [ -n "$dir" ] && [ -d "$dir/toolchains/llvm/prebuilt/windows-x86_64/bin" ]
}

ndk_revision() {
    local dir="$1"
    if [ -f "$dir/source.properties" ]; then
        awk -F= '/^Pkg.Revision[[:space:]]*=/ {
            gsub(/[[:space:]]/, "", $2)
            print $2
            exit
        }' "$dir/source.properties"
    fi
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

NDK_DIR=""
SDK_DIR=""
find_ndk() {
    local candidate raw sdk_dir found

    if [ -n "$NDK_OPT" ]; then
        candidate="$(to_posix_path "$NDK_OPT")"
        if is_valid_ndk_dir "$candidate"; then
            NDK_DIR="$candidate"
            return 0
        fi
        return 1
    fi

    for raw in "${ANDROID_NDK_HOME:-}" "${ANDROID_NDK_ROOT:-}"; do
        [ -n "$raw" ] || continue
        candidate="$(to_posix_path "$raw")"
        if is_valid_ndk_dir "$candidate"; then
            NDK_DIR="$candidate"
            return 0
        fi
    done

    for raw in "${ANDROID_HOME:-}" "${ANDROID_SDK_ROOT:-}"; do
        [ -n "$raw" ] || continue
        sdk_dir="$(to_posix_path "$raw")"
        if found="$(pick_latest_ndk_glob "$sdk_dir/ndk" "")"; then
            NDK_DIR="$found"
            return 0
        fi
    done

    for raw in "${PROGRAMDATA:-}"; do
        [ -n "$raw" ] || continue
        if found="$(pick_latest_ndk_glob "$(to_posix_path "$raw")/android-sdk/ndk" "")"; then
            NDK_DIR="$found"
            return 0
        fi
    done
    for raw in $(windows_drive_roots); do
        if found="$(pick_latest_ndk_glob "$raw/ProgramData/android-sdk/ndk" "")"; then
            NDK_DIR="$found"
            return 0
        fi
    done

    if [ -n "${LOCALAPPDATA:-}" ]; then
        local local_app
        local_app="$(to_posix_path "$LOCALAPPDATA")"
        if found="$(pick_latest_ndk_glob "$local_app/Android/Sdk/ndk" "")"; then
            NDK_DIR="$found"
            return 0
        fi
    fi

    if found="$(pick_latest_ndk_glob "$REPO/work/out/tools" "android-ndk")"; then
        NDK_DIR="$found"
        return 0
    fi

    return 1
}

is_valid_android_sdk_dir() {
    local dir="$1"
    [ -d "$dir/platform-tools" ] || return 1
    [ -d "$dir/build-tools" ] || return 1
    return 0
}

find_android_sdk() {
    local raw candidate

    for raw in "${ANDROID_HOME:-}" "${ANDROID_SDK_ROOT:-}"; do
        [ -n "$raw" ] || continue
        candidate="$(to_posix_path "$raw")"
        if is_valid_android_sdk_dir "$candidate"; then
            SDK_DIR="$candidate"
            return 0
        fi
    done
    for raw in "${PROGRAMDATA:-}"; do
        [ -n "$raw" ] || continue
        candidate="$(to_posix_path "$raw")/android-sdk"
        if is_valid_android_sdk_dir "$candidate"; then
            SDK_DIR="$candidate"
            return 0
        fi
    done
    for raw in $(windows_drive_roots); do
        candidate="$raw/ProgramData/android-sdk"
        if is_valid_android_sdk_dir "$candidate"; then
            SDK_DIR="$candidate"
            return 0
        fi
    done
    if [ -n "${LOCALAPPDATA:-}" ]; then
        candidate="$(to_posix_path "$LOCALAPPDATA")/Android/Sdk"
        if is_valid_android_sdk_dir "$candidate"; then
            SDK_DIR="$candidate"
            return 0
        fi
    fi
    return 1
}

publish_sha256sums() {
    local dir="$1"
    shift
    local name
    local tmp="$dir/.SHA256SUMS.tmp"
    mkdir -p "$dir"
    : > "$tmp"
    for name in "$@"; do
        if [ -f "$dir/$name" ]; then
            (cd "$dir" && sha256sum -- "$name") >> "$tmp"
        fi
    done
    if [ -s "$tmp" ]; then
        mv -f -- "$tmp" "$dir/SHA256SUMS.txt"
    else
        rm -f -- "$tmp"
        rm -f -- "$dir/SHA256SUMS.txt"
    fi
}

echo "==> version $VERSION"
echo "==> release profile: $RELEASE_PROFILE"
echo "==> Godot preset: $PRESET_NAME ([preset.$PRESET_INDEX], mode=$BUILD_MODE)"
echo "==> Data manifest: $MANIFEST"
echo "==> System.sav template: $SYSTEM_SAVE_SOURCE"
echo "    $SYSTEM_SAVE"
echo "    sha256=$(sha256sum "$SYSTEM_SAVE" | awk '{print $1}')"

if [ "$DRY_RUN" -eq 1 ]; then
    echo "==> dry-run (Android preflight & data plan only; no files modified)"
    PACK_PREFIX_SUMMARY=""
    RELEASE_PLAN_ARGS=(
        plan
        --root "$DATA_ROOT"
        --manifest "$MANIFEST"
        --system-save "$SYSTEM_SAVE"
    )
    for prefix in "${MEDIA_PREFIXES[@]}"; do
        PACK_PREFIX_SUMMARY="${PACK_PREFIX_SUMMARY}${PACK_PREFIX_SUMMARY:+, }$prefix"
        RELEASE_PLAN_ARGS+=(--exclude-prefix "$prefix")
    done
    for font in "${ANDROID_EXCLUDED_FONTS[@]}"; do
        if grep -Fqx -- "$font" "$MANIFEST"; then
            RELEASE_PLAN_ARGS+=(--exclude-file "$font")
        fi
    done
    DELTA_ARGS=(
        --root "$DATA_ROOT"
        --manifest "$MANIFEST"
        --dest "${DELTA_SRC:-$DELTA_MEDIA_ROOT}"
        --dry-run
    )
    for prefix in "${MEDIA_PREFIXES[@]}"; do
        DELTA_ARGS+=(--include-prefix "$prefix")
        echo "      $prefix"
    done
    if [ -n "$DELTA_SRC" ]; then
        echo "==> lossless media staging: would reuse $DELTA_SRC"
    else
        echo "==> lossless media staging: $DELTA_MEDIA_ROOT"
        echo "    would write report: $DELTA_REPORT"
    fi
    "$PYTHON_BIN" "$DELTA_MEDIA_TOOL" "${DELTA_ARGS[@]}"
    PACK_SOURCE_ROOT="${DELTA_SRC:-$DELTA_MEDIA_ROOT}"
    echo "    would pack exact VP8L + WOLFDLT1 Modes 1-3 media from the staged tree"
    echo "==> media pack: android_data/media.pak ($RELEASE_PROFILE profile)"
    echo "    include prefixes: $PACK_PREFIX_SUMMARY"
    echo "    compression: auto (per-entry zstd level 9 when smaller)"
    echo "    Android staging also excludes the retail Japanese fonts:"
    echo "      ◆GenJyuuGothicX-P-Bold.ttf"
    echo "      07やさしさゴシックボールド.ttf"
    "$PYTHON_BIN" "$RELEASE_DATA_TOOL" "${RELEASE_PLAN_ARGS[@]}"
    echo "    would create media.pak: $MEDIA_PAK"
    echo "    would stage temporarily: $STAGE_DATA_DIR (auto-cleaned on EXIT)"

    if [ -x "$MEDIA_PACK_BIN" ]; then
        echo "==> dry run: media-pack available: $MEDIA_PACK_BIN"
    else
        echo "==> dry run: media-pack not built yet: $MEDIA_PACK_BIN"
        echo "    a real run builds it with: cargo build -q --profile release-dist -p wolf-format --bin media-pack"
    fi

    if check_android_templates; then
        echo "==> dry run: Android export templates available"
    else
        echo "warning: a real export would stop because Android export templates are missing" >&2
    fi
    if [ -n "$TEMPLATE_OPT" ]; then
        echo "==> dry run: would use custom Android template: $TEMPLATE_OPT"
    fi

    if find_jdk; then
        JAVA_VER="$("$JDK_DIR/bin/java.exe" -version 2>&1 | head -n1 | tr -d '\r' || true)"
        echo "==> dry run: JDK available: $JDK_DIR (${JAVA_VER:-keytool ready})"
    else
        echo "warning: JDK/keytool not found; set JAVA_HOME or JAVA21_HOME" >&2
    fi

    if rustup target list --installed | grep -Fxq "aarch64-linux-android"; then
        echo "==> dry run: Rust target aarch64-linux-android installed"
    else
        echo "warning: Rust target aarch64-linux-android not installed (run: rustup target add aarch64-linux-android)" >&2
    fi

    if find_ndk; then
        echo "==> dry run: Android NDK available: $NDK_DIR (Pkg.Revision $(ndk_revision "$NDK_DIR"))"
    else
        echo "==> dry run: Android NDK not detected (real build needs ANDROID_NDK_HOME or --ndk <PATH>, unless --skip-build)"
    fi
    if find_android_sdk; then
        echo "==> dry run: Android SDK available: $SDK_DIR"
    else
        echo "warning: Android SDK not detected; Godot export needs ANDROID_HOME/ANDROID_SDK_ROOT or editor settings" >&2
    fi

    if [ -f "$SO_FILE" ]; then
        SO_SIZE="$(stat -c%s "$SO_FILE")"
        echo "==> dry run: existing arm64 GDExtension found: $SO_FILE ($SO_SIZE bytes)"
    else
        echo "==> dry run: arm64 GDExtension not built yet: $SO_FILE"
    fi

    if [ "$SKIP_BUILD" -eq 0 ]; then
        echo "==> dry run: would build GDExtension with: bash tools/build-android.sh --dist --api $API_LEVEL"
    else
        echo "==> dry run: would reuse existing $SO_FILE (--skip-build)"
    fi

    if [ "$BUILD_MODE" = "debug" ]; then
        if [ -n "$KEYSTORE_OPT" ]; then
            echo "==> dry run: debug keystore: $(abs_path "$KEYSTORE_OPT")"
        elif [ -f "$DEFAULT_DEBUG_KEYSTORE" ]; then
            echo "==> dry run: debug keystore available: $DEFAULT_DEBUG_KEYSTORE"
        else
            echo "==> dry run: would generate debug keystore: $DEFAULT_DEBUG_KEYSTORE"
        fi
    else
        if [ -n "$KEYSTORE_OPT" ]; then
            echo "==> dry run: release keystore: $(abs_path "$KEYSTORE_OPT")"
        else
            echo "warning: --release without --keystore relies on keystore/release in export_presets.cfg or GODOT_ANDROID_KEYSTORE_RELEASE_PATH" >&2
        fi
    fi

    echo "==> dry run: would export $RELEASE_PROFILE APK to: $APK_PATH"
    echo "==> dry run: would verify APK with: $PYTHON_BIN tools/package/android_data.py verify-apk --apk \"$APK_PATH\" --require-so"
    echo "==> dry run: would publish SHA256SUMS.txt in: $OUT_DIR"
    echo "    it will cover whichever of these current-version artifacts exist:"
    for name in "${ANDROID_ARTIFACT_NAMES[@]}"; do
        echo "      $name"
    done
    if [ -e "$OUT_DIR" ] && [ "$FORCE" -ne 1 ]; then
        echo "    note: output exists; a real run requires --force"
    fi
    exit 0
fi

# Real packaging starts here.
if [ -e "$OUT_DIR" ] && [ "$FORCE" -ne 1 ]; then
    echo "output folder already exists: $OUT_DIR" >&2
    echo "pass --force to replace it" >&2
    exit 2
fi

check_android_templates || exit 1
if ! find_jdk; then
    die "JDK/keytool not found; install JDK 21+ and set JAVA_HOME or JAVA21_HOME"
fi
echo "==> JDK: $JDK_DIR"
export JAVA_HOME="$(to_win_path "$JDK_DIR")"
export PATH="$JDK_DIR/bin:$PATH"
if find_android_sdk; then
    export ANDROID_HOME="$(to_win_path "$SDK_DIR")"
    export ANDROID_SDK_ROOT="$ANDROID_HOME"
    echo "==> Android SDK: $SDK_DIR"
else
    echo "warning: Android SDK not detected; Godot export will rely on editor settings" >&2
fi

# Always clean up temporary godot/android_data and staged launcher icons on exit so Windows export stays spotless.
cleanup() {
    restore_export_preset
    if [ -d "$STAGE_DATA_DIR" ] || [ -e "$STAGE_DATA_DIR" ]; then
        safe_remove_android_staging "$STAGE_DATA_DIR"
        echo "==> cleaned temporary staging directory: $STAGE_DATA_DIR"
    fi
    rm -f -- \
        "$GODOT_PROJECT/bin/~icon_android.png" \
        "$GODOT_PROJECT/bin/~icon_android.png.import" \
        "$GODOT_PROJECT/bin/~icon_android_fg.png" \
        "$GODOT_PROJECT/bin/~icon_android_fg.png.import" \
        "$GODOT_PROJECT/bin/~icon_android_bg.png" \
        "$GODOT_PROJECT/bin/~icon_android_bg.png.import"
}
trap cleanup EXIT

# 1. Build libwolf_gdext.so (arm64-v8a) and media-pack.exe.
if [ "$SKIP_BUILD" -eq 0 ]; then
    echo "==> building Android arm64-v8a GDExtension"
    BUILD_ARGS=(--dist --api "$API_LEVEL")
    if [ -n "$NDK_OPT" ]; then
        BUILD_ARGS+=(--ndk "$NDK_OPT")
    elif find_ndk; then
        BUILD_ARGS+=(--ndk "$NDK_DIR")
    fi
    bash "$BUILD_ANDROID_SCRIPT" "${BUILD_ARGS[@]}"
    echo "==> building media packer"
    cargo build -q --profile release-dist -p wolf-format --bin media-pack
    echo "==> building canonical RGBA decoder"
    cargo build -q -p wolf-game --bin media-raw
else
    echo "==> skipping Android GDExtension build (--skip-build)"
    if [ ! -x "$MEDIA_PACK_BIN" ]; then
        echo "==> media-pack missing; building it despite --skip-build"
        cargo build -q --profile release-dist -p wolf-format --bin media-pack
    fi
    if [ ! -x "$MEDIA_RAW_BIN" ]; then
        echo "==> media-raw missing; building it despite --skip-build"
        cargo build -q -p wolf-game --bin media-raw
    fi
fi

[ -s "$SO_FILE" ] || die "Android arm64 GDExtension missing or empty: $SO_FILE"
[ -x "$MEDIA_PACK_BIN" ] || die "media packer missing after build: $MEDIA_PACK_BIN"
[ -x "$MEDIA_RAW_BIN" ] || die "canonical RGBA decoder missing after build: $MEDIA_RAW_BIN"

DELTA_ARGS=(
    --root "$DATA_ROOT"
    --manifest "$MANIFEST"
)
for prefix in "${MEDIA_PREFIXES[@]}"; do
    DELTA_ARGS+=(--include-prefix "$prefix")
done
DELTA_ARGS+=(--raw-decoder "$(to_win_path "$MEDIA_RAW_BIN")")
if [ -n "$DELTA_SRC" ]; then
    echo "==> verifying existing lossless media staging: $DELTA_SRC"
    DELTA_ARGS+=(--dest "$DELTA_SRC" --verify-only)
else
    mkdir -p "$(dirname "$DELTA_REPORT")"
    echo "==> staging exact VP8L + WOLFDLT1 Modes 1-3 media: $DELTA_MEDIA_ROOT"
    DELTA_ARGS+=(
        --dest "$DELTA_MEDIA_ROOT"
        --report-json "$DELTA_REPORT"
    )
fi
"$PYTHON_BIN" "$DELTA_MEDIA_TOOL" "${DELTA_ARGS[@]}"
PACK_SOURCE_ROOT="${DELTA_SRC:-$DELTA_MEDIA_ROOT}"
[ -d "$PACK_SOURCE_ROOT" ] || \
    die "lossless media staging tree missing: $PACK_SOURCE_ROOT"

# 2. Pack media into work/out/android/media.pak.
mkdir -p "$ANDROID_WORK_DIR"
rm -f -- "$MEDIA_PAK"
PACK_ARGS=(
    --root "$(to_win_path "$PACK_SOURCE_ROOT")"
    --manifest "$(to_win_path "$MANIFEST")"
    --output "$(to_win_path "$MEDIA_PAK")"
    --compression auto
    --zstd-level 9
)
STAGE_EXCLUDES=()
for prefix in "${MEDIA_PREFIXES[@]}"; do
    PACK_ARGS+=(--include-prefix "$prefix")
    STAGE_EXCLUDES+=(--exclude-prefix "$prefix")
done

echo "==> packing $RELEASE_PROFILE media into $MEDIA_PAK"
"$MEDIA_PACK_BIN" "${PACK_ARGS[@]}"
[ -s "$MEDIA_PAK" ] || die "media packer did not produce a non-empty file: $MEDIA_PAK"

# 3. Stage Android data into godot/android_data/.
echo "==> staging Android data into $STAGE_DATA_DIR"
"$PYTHON_BIN" "$ANDROID_DATA_TOOL" stage \
    --root "$DATA_ROOT" \
    --manifest "$MANIFEST" \
    --media-pak "$MEDIA_PAK" \
    --system-save "$SYSTEM_SAVE" \
    --version "$VERSION" \
    --dest "$STAGE_DATA_DIR" \
    "${STAGE_EXCLUDES[@]}"
clean_staged_text "$STAGE_DATA_DIR"
if [ "$CLEAN_TEXT" -eq 1 ]; then
    "$PYTHON_BIN" "$ANDROID_DATA_TOOL" refresh-manifest --dest "$STAGE_DATA_DIR"
fi

# 3b. Stage temporary Android launcher icons into godot/bin/~icon_android*.png (auto-cleaned on EXIT).
ANDROID_ICON_SRC=""
if [ -f "$REPO/tools/package/icon_android.png" ]; then
    ANDROID_ICON_SRC="$REPO/tools/package/icon_android.png"
elif [ -f "$DATA_ROOT/icon_android.png" ]; then
    ANDROID_ICON_SRC="$DATA_ROOT/icon_android.png"
else
    die "Android launcher icon not found (checked tools/package/icon_android.png and $DATA_ROOT/icon_android.png)"
fi
echo "==> staging Android launcher icons from $ANDROID_ICON_SRC"
"$PYTHON_BIN" "$ANDROID_DATA_TOOL" stage-icons \
    --src "$ANDROID_ICON_SRC" \
    --dest-dir "$GODOT_PROJECT/bin"

# 4. Prepare signing keystore.
if [ "$BUILD_MODE" = "debug" ]; then
    KS_USER="${KS_USER_OPT:-androiddebugkey}"
    KS_PASS="${KS_PASS_OPT:-android}"
    if [ -n "$KEYSTORE_OPT" ]; then
        KEYSTORE_PATH="$(abs_path "$KEYSTORE_OPT")"
        [ -f "$KEYSTORE_PATH" ] || die "specified debug keystore does not exist: $KEYSTORE_PATH"
    else
        KEYSTORE_PATH="$DEFAULT_DEBUG_KEYSTORE"
        if [ ! -f "$KEYSTORE_PATH" ]; then
            echo "==> generating debug keystore: $KEYSTORE_PATH"
            WOLF_ANDROID_KS_PASS="$KS_PASS" "$KEYTOOL_BIN" -genkeypair -v \
                -keystore "$(to_win_path "$KEYSTORE_PATH")" \
                -storepass:env WOLF_ANDROID_KS_PASS \
                -alias "$KS_USER" \
                -keypass:env WOLF_ANDROID_KS_PASS \
                -keyalg RSA \
                -keysize 2048 \
                -validity 10000 \
                -dname "CN=Android Debug,O=Android,C=US"
        fi
    fi
    export GODOT_ANDROID_KEYSTORE_DEBUG_PATH="$(to_win_path "$KEYSTORE_PATH")"
    export GODOT_ANDROID_KEYSTORE_DEBUG_USER="$KS_USER"
    export GODOT_ANDROID_KEYSTORE_DEBUG_PASSWORD="$KS_PASS"
    EXPORT_FLAG="--export-debug"
else
    if [ -n "$KEYSTORE_OPT" ]; then
        KEYSTORE_PATH="$(abs_path "$KEYSTORE_OPT")"
        [ -f "$KEYSTORE_PATH" ] || die "specified release keystore does not exist: $KEYSTORE_PATH"
        [ -n "$KS_USER_OPT" ] || die "--release with --keystore requires --ks-user"
        [ -n "$KS_PASS_OPT" ] || die "--release with --keystore requires --ks-pass"
        export GODOT_ANDROID_KEYSTORE_RELEASE_PATH="$(to_win_path "$KEYSTORE_PATH")"
        export GODOT_ANDROID_KEYSTORE_RELEASE_USER="$KS_USER_OPT"
        export GODOT_ANDROID_KEYSTORE_RELEASE_PASSWORD="$KS_PASS_OPT"
    elif [ -z "${GODOT_ANDROID_KEYSTORE_RELEASE_PATH:-}" ]; then
        die "--release requires --keystore/--ks-user/--ks-pass (or GODOT_ANDROID_KEYSTORE_RELEASE_PATH); for unsigned/local testing use --debug"
    fi
    EXPORT_FLAG="--export-release"
fi

# 5. Ensure Godot project is imported (also refreshes resource registry for android_data/).
if [ ! -f "$GODOT_PROJECT/.godot/extension_list.cfg" ]; then
    echo "==> importing Godot project"
    "$PYTHON_BIN" "$GODOT_HEADLESS_TOOL" \
        --godot "$(to_win_path "$GODOT")" \
        --project "$(to_win_path "$GODOT_PROJECT")" \
        --mode import \
        --expect-file "$(to_win_path "$GODOT_PROJECT/.godot/extension_list.cfg")"
fi

# 6. Prepare output directory safely.
if [ -e "$OUT_DIR" ]; then
    echo "==> replacing $OUT_DIR"
    safe_rm_rf_work_out "$OUT_DIR"
fi
mkdir -p "$OUT_DIR"

# 7. Export APK.
GODOT_PROJECT_WIN="$(to_win_path "$GODOT_PROJECT")"
APK_PATH_WIN="$(to_win_path "$APK_PATH")"
apply_preset_overrides
echo "==> exporting Android APK ($BUILD_MODE): $APK_PATH"
"$PYTHON_BIN" "$GODOT_HEADLESS_TOOL" \
    --godot "$(to_win_path "$GODOT")" \
    --project "$GODOT_PROJECT_WIN" \
    --mode export \
    --timeout 600 \
    --shutdown-grace 20 \
    --expect-file "$APK_PATH_WIN" \
    -- "$EXPORT_FLAG" "$PRESET_NAME" "$APK_PATH_WIN"
[ -s "$APK_PATH" ] || die "Godot export did not produce APK: $APK_PATH"

# 8. Verify APK contents.
echo "==> verifying exported APK"
"$PYTHON_BIN" "$ANDROID_DATA_TOOL" verify-apk --apk "$APK_PATH" --require-so

# 9. Write README_ANDROID.txt and checksums.txt.
BUILT="$(date -u +%Y-%m-%d)"
if [ "$BUILD_MODE" = "release" ]; then
    SIGNING_NOTE="$(printf '%s\n' \
        "  - 本包由正式 release keystore 签名。" \
        "  - 自 0.1.3 起，正式包使用新的 release 证书签名；该证书与" \
        "    0.1.2 及更早版本的证书不同。" \
        "  - 从 0.1.2 或更早版本升级：请先在旧版中备份存档，再卸载旧版，" \
        "    最后安装本 APK。直接覆盖安装会因签名不一致而失败。" \
        "  - 卸载应用会删除其私有目录中的存档；未备份的数据无法恢复。" \
        "  - 首次安装本签名版本后，后续正式版可沿用同一证书覆盖升级。")"
else
    SIGNING_NOTE="$(printf '%s\n' \
        "  - debug 构建使用本地 debug keystore 签名，仅适合自测与验证；" \
        "    覆盖安装不同签名版本前请先卸载旧版（注意备份存档）。")"
fi
echo "==> writing README_ANDROID.txt"
sed 's/$/\r/' > "$OUT_DIR/README_ANDROID.txt" <<EOF
========================================================================
 妹！生活 ～单色～ Godot  —  Android APK 发布包（$RELEASE_PROFILE）  v$VERSION
 发布类型：$PROFILE_LABEL    构建模式：$BUILD_MODE
 架构：arm64-v8a    构建日期（UTC）：$BUILT
========================================================================

【安装方式】
  1. 将「$APK_NAME」传到 Android 设备（仅支持 64 位 arm64-v8a）。
  2. 在系统设置中允许安装未知来源应用，点击 APK 安装即可。
  3. 也可通过 USB 调试使用 adb 安装：
       adb install -r "$APK_NAME"

【首次启动说明】
  - BasicData、MapData 及初始 System.sav 会在首次启动时释放到本地应用数据目录。
  - media.pak 以未压缩资源形式留在 APK 内，由游戏直接随机读取，
    不再复制一份到应用数据目录，因此不会额外占用约 100 MB 手机空间。
  - media.pak 对能受益的条目按条启用 zstd 压缩。$PROFILE_NOTE
  - 界面文字使用设备系统自带的简体中文字体，不随 APK 携带原版日文字体。
  - 本 APK 不申请网络权限，所有存档均保存在设备本地。

【签名说明】
$SIGNING_NOTE

【文件清单】
  $APK_NAME           ← Android 安装包（arm64-v8a）
  README_ANDROID.txt  ← 本说明
  checksums.txt       ← 发布包内部文件 SHA-256 校验值
  SHA256SUMS.txt      ← 当前版本 APK 的 SHA-256 校验值
EOF

echo "==> writing checksums.txt"
(
    cd "$OUT_DIR"
    printf '# release profile: %s\n' "$RELEASE_PROFILE" > .checksums.tmp
    find . -type f ! -name 'checksums.txt' ! -name '.checksums.tmp' -print0 \
        | LC_ALL=C sort -z \
        | while IFS= read -r -d '' file; do
            sha256sum -- "$file"
        done >> .checksums.tmp
    mv .checksums.tmp checksums.txt
)

publish_sha256sums "$OUT_DIR" "${ANDROID_ARTIFACT_NAMES[@]}"

echo "==> auditing Android release payload"
"$PYTHON_BIN" "$RELEASE_AUDIT_TOOL" --dist "$OUT_DIR" --platform android

echo "==> Android package contents"
ls -lh "$OUT_DIR"
echo
echo "Android $RELEASE_PROFILE APK ready: $APK_PATH"
if [ -f "$OUT_DIR/SHA256SUMS.txt" ]; then
    echo "Artifact checksums: $OUT_DIR/SHA256SUMS.txt"
fi
