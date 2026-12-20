#!/usr/bin/env bash
# tools/package-ios.sh - export and build an unsigned iOS arm64 IPA.
#
# macOS only. The unsigned IPA contains only the engine/exported project
# resources; private game data can be injected later on Windows with
# tools/inject-ios-data.sh (or locally with --data-dir). By default it uses the
# newest aggressive iOS custom template bundle under
# work/out/godot-template/out/*-aggressive/ios/; official templates are only a
# fallback when no custom bundle is present.
#
# Usage:
#   tools/package-ios.sh --unsigned
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
OS="$(uname -s 2>/dev/null || echo unknown)"

cd "$REPO"
source tools/env.sh >/dev/null 2>&1
source tools/package/custom_template_lookup.sh

VERSION=""
OUT_DIR=""
DATA_DIR=""
GODOT="${GODOT_BIN:-}"
SKIP_BUILD=0
FORCE=0
UNSIGNED=1
TEMPLATE_OPT="${GODOT_TEMPLATE_IOS:-}"
TEMPLATE_BACKUP=""
CLEAN_DATA_STAGE=""
CLEAN_INJECT_DATA=""
CLEAN_TEXT=1
TEXT_MAP="$REPO/tools/package/text_cleanup_map.toml"
CLEAN_CLI="${WOLF_CLI_BIN:-}"
PYTHON_BIN="${PYTHON:-$(command -v python3 2>/dev/null || command -v python 2>/dev/null || true)}"

usage() {
    cat <<'USAGE'
Usage: tools/package-ios.sh [options]

  --version V        package version (default: [workspace.package])
  --out-dir DIR      output folder (default: work/out/dist/ios/<version>)
  --data-dir DIR     copy an unpacked Data directory into the .app before
                     zipping (private local full build; CI must omit this)
  --godot PATH       Godot editor executable (default: GODOT_BIN or PATH)
  --skip-build       reuse godot/bin/ios/libwolf_gdext.a and
                     target/release/wolf-cli(.exe)
  --template FILE    custom iOS release template zip (default:
                     GODOT_TEMPLATE_IOS, else newest local aggressive
                     template; official ios.zip is the final fallback)
  --no-clean-text    keep the staged display strings byte-for-byte
  --unsigned         build without code signing (the only supported mode;
                     kept explicit for CI and release scripts)
  --force            replace an existing --out-dir under work/out
  -h, --help         show this help

Outputs:
  <out-dir>/ImoutoLife-<version>-ios-arm64-unsigned.ipa
  <out-dir>/SHA256SUMS.txt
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
    case "$1" in
        /*) printf '%s\n' "$1" ;;
        *) printf '%s/%s\n' "$REPO" "$1" ;;
    esac
}

HAS_GNU_REALPATH_M=0
if realpath -m -- / >/dev/null 2>&1; then
    HAS_GNU_REALPATH_M=1
fi

resolve_path() {
    if [ "$HAS_GNU_REALPATH_M" -eq 1 ]; then
        realpath -m -- "$1"
    elif [ -n "${PYTHON_BIN:-}" ]; then
        "$PYTHON_BIN" -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$1"
    else
        die "neither GNU realpath -m nor Python 3 is available to resolve paths"
    fi
}

WORK_OUT_ROOT="$(resolve_path "$REPO/work/out")"

is_windows_host() {
    case "$(uname -s 2>/dev/null || true)" in
        MINGW*|MSYS*|CYGWIN*) return 0 ;;
        *) return 1 ;;
    esac
}

require_under_work_out() {
    local label="$1"
    local target
    target="$(resolve_path "$2")"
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

safe_rm_rf() {
    require_under_work_out "deletion" "$1"
    rm -rf -- "$(resolve_path "$1")"
}

restore_export_preset() {
    if [ -n "$TEMPLATE_BACKUP" ] && [ -f "$TEMPLATE_BACKUP" ]; then
        cp -f -- "$TEMPLATE_BACKUP" "$PRESET_FILE"
        rm -f -- "$TEMPLATE_BACKUP"
        TEMPLATE_BACKUP=""
    fi
}

cleanup_temp() {
    restore_export_preset
    if [ -n "$CLEAN_DATA_STAGE" ] && [ -e "$CLEAN_DATA_STAGE" ]; then
        safe_rm_rf "$CLEAN_DATA_STAGE"
    fi
}
trap cleanup_temp EXIT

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

clean_data_for_injection() {
    local source="$1"
    local system_save="$REPO/work/out/retail_saves/System.sav"
    if [ ! -f "$system_save" ]; then
        system_save="$source/Save/System.sav"
        [ -f "$system_save" ] || \
            die "no clean System.sav template found (checked work/out/retail_saves/System.sav and $source/Save/System.sav)"
        echo "warning: clean retail template not found; using $system_save" >&2
        echo "warning: source System.sav may contain local settings" >&2
    fi
    mkdir -p "$REPO/work/out"
    CLEAN_DATA_STAGE="$REPO/work/out/ios-data-clean.$$"
    safe_rm_rf "$CLEAN_DATA_STAGE"
    mkdir -p "$CLEAN_DATA_STAGE"
    echo "==> staging clean release Data for iOS injection"
    "$PYTHON_BIN" "$RELEASE_DATA_TOOL" stage-ios \
        --root "$source" \
        --manifest "$REPO/tools/package/release-data.manifest" \
        --dest "$CLEAN_DATA_STAGE/Data" \
        --system-save "$system_save" \
        --media-pak "$source/media.pak"
    CLEAN_INJECT_DATA="$CLEAN_DATA_STAGE/Data"
    if [ "$CLEAN_TEXT" -eq 1 ]; then
        ensure_clean_cli
        echo "==> cleaning display text in $CLEAN_DATA_STAGE/Data"
        "$CLEAN_CLI" clean-data --in "$CLEAN_DATA_STAGE/Data" --map "$TEXT_MAP"
    else
        echo "==> display-text cleanup skipped (--no-clean-text)"
    fi
}

verify_custom_template() {
    local listing name
    [ -n "$TEMPLATE_OPT" ] || return 0
    TEMPLATE_OPT="$(abs_path "$TEMPLATE_OPT")"
    [ -f "$TEMPLATE_OPT" ] || die "custom iOS template not found: $TEMPLATE_OPT"
    command -v unzip >/dev/null 2>&1 || die "unzip was not found"
    listing="$(unzip -Z1 "$TEMPLATE_OPT")" || die "cannot read custom iOS template: $TEMPLATE_OPT"
    for name in \
        godot_apple_embedded.xcodeproj/project.pbxproj \
        godot_apple_embedded/export_options.plist \
        libgodot.ios.release.xcframework/Info.plist \
        libgodot.ios.release.xcframework/ios-arm64/libgodot.a
    do
        grep -Fxq "$name" <<< "$listing" || \
            die "custom iOS template is missing: $name"
    done
}

apply_preset_overrides() {
    [ -n "$PYTHON_BIN" ] || die "Python 3 was not found; set PYTHON"
    [ -f "$PRESET_TEMPLATE_TOOL" ] || \
        die "export-template helper missing: $PRESET_TEMPLATE_TOOL"
    if [ -n "$TEMPLATE_OPT" ]; then
        [ -f "$TEMPLATE_OPT" ] || die "custom iOS template not found: $TEMPLATE_OPT"
    fi
    TEMPLATE_BACKUP="$REPO/work/out/export_presets.ios.$$.cfg"
    mkdir -p "$REPO/work/out"
    cp -f -- "$PRESET_FILE" "$TEMPLATE_BACKUP"
    local patch_args=(
        --preset-file "$PRESET_FILE"
        --preset "iOS"
        --set "application/short_version=$BASE_VERSION"
        --set "application/version=$VERSION_CODE"
    )
    if [ -n "$TEMPLATE_OPT" ]; then
        patch_args+=(--template "$TEMPLATE_OPT")
    fi
    "$PYTHON_BIN" "$PRESET_TEMPLATE_TOOL" \
        "${patch_args[@]}"
    grep -Fq "application/short_version=\"$BASE_VERSION\"" "$PRESET_FILE" || \
        die "failed to apply application/short_version=$BASE_VERSION to iOS export preset"
    grep -Fq "application/version=\"$VERSION_CODE\"" "$PRESET_FILE" || \
        die "failed to apply application/version=$VERSION_CODE to iOS export preset"
    echo "==> iOS preset version: $BASE_VERSION (build=$VERSION_CODE)"
    if [ -n "$TEMPLATE_OPT" ]; then
        echo "==> custom iOS template: $TEMPLATE_OPT"
    fi
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version)   need_arg "$@"; VERSION="$2"; shift 2 ;;
        --out-dir)   need_arg "$@"; OUT_DIR="$2"; shift 2 ;;
        --data-dir)  need_arg "$@"; DATA_DIR="$2"; shift 2 ;;
        --godot)     need_arg "$@"; GODOT="$2"; shift 2 ;;
        --template)  need_arg "$@"; TEMPLATE_OPT="$2"; shift 2 ;;
        --no-clean-text) CLEAN_TEXT=0; shift ;;
        --skip-build) SKIP_BUILD=1; shift ;;
        --unsigned)  UNSIGNED=1; shift ;;
        --force)     FORCE=1; shift ;;
        -h|--help)   usage; exit 0 ;;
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

case "$OS" in
    Darwin) ;;
    MINGW*|MSYS*|CYGWIN*)
        echo "error: tools/package-ios.sh requires macOS with Xcode." >&2
        echo "       On Windows, first build the engine-only IPA in macOS/CI, then run:" >&2
        echo "         bash tools/inject-ios-data.sh <unsigned.ipa> <Data> [--font FILE]" >&2
        exit 1
        ;;
    *)
        echo "error: tools/package-ios.sh requires macOS with Xcode; current host is $OS." >&2
        exit 1
        ;;
esac

if [ -z "$TEMPLATE_OPT" ]; then
    if TEMPLATE_OPT="$(find_latest_aggressive_template "$REPO" ios)"; then
        echo "==> using default aggressive custom iOS template: $TEMPLATE_OPT"
    else
        echo "warning: no aggressive custom iOS template found; falling back to official ios.zip" >&2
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

if [ -z "$OUT_DIR" ]; then
    OUT_DIR="$REPO/work/out/dist/ios/$VERSION"
fi
OUT_DIR="$(abs_path "$OUT_DIR")"
mkdir -p "$(dirname "$OUT_DIR")"
OUT_DIR="$(cd "$(dirname "$OUT_DIR")" && pwd -P)/$(basename "$OUT_DIR")"
OUT_DIR="$(resolve_path "$OUT_DIR")"
require_under_work_out "output directory" "$OUT_DIR"

if [ -n "$DATA_DIR" ]; then
    DATA_DIR="$(abs_path "$DATA_DIR")"
    [ -d "$DATA_DIR/BasicData" ] || die "data directory has no BasicData: $DATA_DIR"
    [ -f "$DATA_DIR/media.pak" ] || \
        die "data directory has no unified media.pak: $DATA_DIR"
    for media in Picture cg BGM SE CharaChip SystemFile BalloonBase_CafeLatte; do
        [ ! -e "$DATA_DIR/$media" ] || \
            die "data directory contains loose media (build with package-godot.sh or package-android.sh): $DATA_DIR/$media"
    done
    DATA_DIR="$(cd "$DATA_DIR" && pwd -P)"
fi

if [ -e "$OUT_DIR" ]; then
    if [ "$FORCE" -ne 1 ]; then
        echo "output folder already exists: $OUT_DIR" >&2
        echo "pass --force to replace it" >&2
        exit 2
    fi
    safe_rm_rf "$OUT_DIR"
fi
mkdir -p "$OUT_DIR"

PRESET_FILE="$REPO/godot/export_presets.cfg"
GDEXT_FILE="$REPO/godot/bin/wolf_gdext.gdextension"
IOS_LIB="$REPO/godot/bin/ios/libwolf_gdext.a"
BUILD_SCRIPT="$REPO/tools/build-ios.sh"
IOS_ICON="$REPO/godot/icon_android.png"
PRESET_TEMPLATE_TOOL="$REPO/tools/package/export_preset_template.py"
GODOT_HEADLESS_TOOL="$REPO/tools/run_godot_headless.py"
RELEASE_AUDIT_TOOL="$REPO/tools/release_audit.py"
RELEASE_DATA_TOOL="$REPO/tools/package/release_data.py"
grep -Fxq 'window/handheld/orientation=4' "$REPO/godot/project.godot" || \
    die "godot/project.godot must set window/handheld/orientation=4 (sensorLandscape)"
[ -f "$PRESET_FILE" ] || die "missing export preset file: $PRESET_FILE"
[ -f "$GDEXT_FILE" ] || die "missing GDExtension manifest: $GDEXT_FILE"
[ -f "$GODOT_HEADLESS_TOOL" ] || \
    die "Godot headless wrapper missing: $GODOT_HEADLESS_TOOL"
[ -f "$RELEASE_AUDIT_TOOL" ] || \
    die "release audit helper missing: $RELEASE_AUDIT_TOOL"
[ -f "$RELEASE_DATA_TOOL" ] || \
    die "release data helper missing: $RELEASE_DATA_TOOL"
[ -f "$IOS_ICON" ] || die "missing iOS app icon: $IOS_ICON"
PRESET_INDEX="$(awk -v target="iOS" '
    /^\[preset\.[0-9]+\]$/ {
        idx = $0
        sub(/^\[preset\./, "", idx)
        sub(/\]$/, "", idx)
        in_preset = 1
        next
    }
    /^\[/ { in_preset = 0; next }
    in_preset && $0 == "name=\"" target "\"" { print idx; found = 1; exit }
    END { if (!found) exit 1 }
' "$PRESET_FILE")" || die "export preset not found: iOS"
extract_section() {
    awk -v header="$1" '
        $0 == header { in_section = 1; next }
        /^\[/ { if (in_section) exit; next }
        in_section { print }
    ' "$PRESET_FILE"
}
PRESET_SECTION="$(extract_section "[preset.${PRESET_INDEX}]")"
PRESET_OPTIONS="$(extract_section "[preset.${PRESET_INDEX}.options]")"
for expected in \
    'name="iOS"' \
    'platform="iOS"'
do
    grep -Fq -- "$expected" <<< "$PRESET_SECTION" || \
        die "export preset iOS is missing: $expected"
done
for expected in \
    'icons/icon_1024x1024="res://icon_android.png"' \
    'application/export_project_only=true'
do
    grep -Fq -- "$expected" <<< "$PRESET_OPTIONS" || \
        die "export preset iOS is missing: $expected"
done
PRESET_EXCLUDE_FILTER="$(printf '%s\n' "$PRESET_SECTION" \
    | sed -n 's/^exclude_filter="\(.*\)"$/\1/p' | head -n 1)"
[ -n "$PRESET_EXCLUDE_FILTER" ] || \
    die "export preset iOS is missing: exclude_filter"
IFS=',' read -r -a PRESET_EXCLUDE_TOKENS <<< "$PRESET_EXCLUDE_FILTER"
for required_token in \
    'addons/godot_ai/*' \
    'tests/*' \
    'bin/~*' \
    'bin/*.dll' \
    'bin/*.pdb' \
    'bin/android/*.so' \
    'bin/android/**/*.so' \
    'icon_titlebar*.png' \
    'icon_windows.png' \
    'window_icon.ico' \
    'icon_android.png'
do
    token_found=0
    for token in "${PRESET_EXCLUDE_TOKENS[@]}"; do
        if [ "$token" = "$required_token" ]; then
            token_found=1
            break
        fi
    done
    [ "$token_found" -eq 1 ] || \
        die "export preset iOS exclude_filter must contain: $required_token"
done
grep -Eq '^ios\.release\.arm64[[:space:]]*=' "$GDEXT_FILE" || \
    die "$GDEXT_FILE does not declare ios.release.arm64"
verify_custom_template

if [ "$SKIP_BUILD" -eq 0 ]; then
    [ -f "$BUILD_SCRIPT" ] || die "iOS build script missing: $BUILD_SCRIPT"
    echo "==> building iOS GDExtension"
    ( cd "$REPO" && bash tools/build-ios.sh )
else
    echo "==> skipping GDExtension build (--skip-build)"
fi
[ -f "$IOS_LIB" ] || die "iOS GDExtension static library missing: $IOS_LIB"

if [ -z "$GODOT" ]; then
    GODOT="$(command -v godot 2>/dev/null || command -v Godot 2>/dev/null || true)"
fi
[ -n "$GODOT" ] || die "Godot executable not found; pass --godot PATH or set GODOT_BIN"
[ -x "$GODOT" ] || die "Godot executable is not executable: $GODOT"

if [ ! -f "$REPO/godot/.godot/extension_list.cfg" ]; then
    echo "==> importing Godot project"
    "$PYTHON_BIN" "$GODOT_HEADLESS_TOOL" \
        --godot "$GODOT" \
        --project "$REPO/godot" \
        --mode import \
        --expect-file "$REPO/godot/.godot/extension_list.cfg"
fi

EXPORT_TARGET="$OUT_DIR/ImoutoLife.xcodeproj"
echo "==> exporting Godot iOS project only: $EXPORT_TARGET"
apply_preset_overrides
"$PYTHON_BIN" "$GODOT_HEADLESS_TOOL" \
    --godot "$GODOT" \
    --project "$REPO/godot" \
    --mode export \
    --timeout 600 \
    --shutdown-grace 20 \
    --expect-file "$EXPORT_TARGET" \
    -- --export-release "iOS" "$EXPORT_TARGET"

find_xcodeproj() {
    local candidate
    for candidate in \
        "$OUT_DIR/ImoutoLife.xcodeproj" \
        "$OUT_DIR/ImoutoLife/ImoutoLife.xcodeproj"
    do
        if [ -d "$candidate" ]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    candidate="$(find "$OUT_DIR" -type d -name '*.xcodeproj' -print 2>/dev/null | head -n1 || true)"
    if [ -n "$candidate" ]; then
        printf '%s\n' "$candidate"
    fi
    return 0
}

XCODEPROJ="$(find_xcodeproj)"
[ -n "$XCODEPROJ" ] || die "Godot export did not create an .xcodeproj under: $OUT_DIR"

if [ -n "$TEMPLATE_OPT" ]; then
    EXPORTED_IOS_LIB="$(find "$OUT_DIR" -type f \
        -path '*/ios-arm64/libgodot.a' \
        -print -quit 2>/dev/null || true)"
    [ -n "$EXPORTED_IOS_LIB" ] || \
        die "exported project is missing its ios-arm64/libgodot.a library"
    TEMPLATE_LIB_SHA="$(unzip -p "$TEMPLATE_OPT" \
        'libgodot.ios.release.xcframework/ios-arm64/libgodot.a' \
        | shasum -a 256 | awk '{print $1}')"
    EXPORTED_LIB_SHA="$(shasum -a 256 "$EXPORTED_IOS_LIB" | awk '{print $1}')"
    [ "$TEMPLATE_LIB_SHA" = "$EXPORTED_LIB_SHA" ] || \
        die "exported iOS library does not match the custom template"
    echo "==> custom iOS template library sha256=$EXPORTED_LIB_SHA"
fi

XCODEBUILD="$(command -v xcodebuild 2>/dev/null || true)"
[ -n "$XCODEBUILD" ] || die "xcodebuild was not found; install Xcode and select it with xcode-select"
for tool in ditto unzip shasum; do
    command -v "$tool" >/dev/null 2>&1 || die "required macOS tool not found: $tool"
done
"$XCODEBUILD" -version >/dev/null 2>&1 || \
    die "xcodebuild is present but not usable; run xcodebuild -license accept"

XCODE_LIST=""
if ! XCODE_LIST="$("$XCODEBUILD" -list -project "$XCODEPROJ" 2>&1)"; then
    printf '%s\n' "$XCODE_LIST" >&2
    die "xcodebuild -list failed for: $XCODEPROJ"
fi
SCHEMES="$(printf '%s\n' "$XCODE_LIST" | awk '
        /Schemes:/ { in_schemes = 1; next }
        in_schemes && /^[[:space:]]*$/ { exit }
        in_schemes {
            gsub(/^[[:space:]]+|[[:space:]]+$/, "");
            if (length($0)) print
        }
    ')"
[ -n "$SCHEMES" ] || die "cannot detect an Xcode scheme in: $XCODEPROJ"

SCHEME=""
for preferred in godot_apple_embedded ImoutoLife; do
    if printf '%s\n' "$SCHEMES" | grep -Fxq "$preferred"; then
        SCHEME="$preferred"
        break
    fi
done
if [ -z "$SCHEME" ]; then
    SCHEME="$(printf '%s\n' "$SCHEMES" | head -n1)"
fi
[ -n "$SCHEME" ] || die "cannot choose an Xcode scheme in: $XCODEPROJ"
echo "==> Xcode scheme: $SCHEME"

DERIVED_DATA="$OUT_DIR/DerivedData"
echo "==> building unsigned Release .app"
"$XCODEBUILD" \
    -project "$XCODEPROJ" \
    -scheme "$SCHEME" \
    -configuration Release \
    -sdk iphoneos \
    -derivedDataPath "$DERIVED_DATA" \
    CODE_SIGNING_ALLOWED=NO \
    CODE_SIGNING_REQUIRED=NO \
    build

APP_SRC=""
if [ -d "$DERIVED_DATA/Build/Products" ]; then
    APP_SRC="$(find "$DERIVED_DATA/Build/Products" -type d -name '*.app' -print 2>/dev/null | head -n1 || true)"
fi
[ -n "$APP_SRC" ] || die "xcodebuild did not produce an .app under: $DERIVED_DATA/Build/Products"

STAGE_DIR="$OUT_DIR/ipa-stage"
safe_rm_rf "$STAGE_DIR"
mkdir -p "$STAGE_DIR/Payload"
APP_NAME="$(basename "$APP_SRC")"
APP_DEST="$STAGE_DIR/Payload/$APP_NAME"
echo "==> staging Payload/$APP_NAME"
ditto "$APP_SRC" "$APP_DEST"

if [ -n "$DATA_DIR" ]; then
    clean_data_for_injection "$DATA_DIR"
    INJECT_DATA="$CLEAN_INJECT_DATA"
    [ -d "$INJECT_DATA/BasicData" ] || die "cleaned Data has no BasicData: $INJECT_DATA"
    echo "==> injecting private Data into $APP_DEST/Data"
    safe_rm_rf "$APP_DEST/Data"
    ditto "$INJECT_DATA" "$APP_DEST/Data"
    [ -d "$APP_DEST/Data/BasicData" ] || die "injected Data has no BasicData: $APP_DEST/Data"
fi

IOS_PCK="$(find "$APP_DEST" -type f -name '*.pck' -print -quit 2>/dev/null || true)"
[ -n "$IOS_PCK" ] || die "exported iOS app is missing its PCK: $APP_DEST"
"$PYTHON_BIN" "$RELEASE_DATA_TOOL" verify-pck \
    --pck "$IOS_PCK" \
    --forbid-prefix "addons/godot_ai/" \
    --forbid-prefix "tests/" \
    --forbid-bytes "_mcp_game_helper" \
    --require "bin/wolf_gdext.gdextension" \
    --require "project.binary"

IPA_NAME="ImoutoLife-${VERSION}-ios-arm64-unsigned.ipa"
IPA_PATH="$OUT_DIR/$IPA_NAME"
echo "==> writing $IPA_NAME"
(
    cd "$STAGE_DIR"
    ditto -c -k --norsrc --keepParent Payload "$IPA_PATH"
)

unzip -Z1 "$IPA_PATH" | grep -Eq '^Payload/[^/]+\.app(/|$)' || \
    die "IPA verification failed: missing Payload/*.app in $IPA_PATH"
if [ -n "$DATA_DIR" ]; then
    unzip -Z1 "$IPA_PATH" | grep -Eq '^Payload/[^/]+\.app/Data/BasicData(/|$)' || \
        die "IPA verification failed: missing Data/BasicData in $IPA_PATH"
fi

safe_rm_rf "$STAGE_DIR"
safe_rm_rf "$DERIVED_DATA"
(
    cd "$OUT_DIR"
    shasum -a 256 "$IPA_NAME" > SHA256SUMS.txt
)

if [ -n "$DATA_DIR" ]; then
    echo "==> auditing iOS release payload"
    "$PYTHON_BIN" "$RELEASE_AUDIT_TOOL" \
        --dist "$IPA_PATH" \
        --dist "$OUT_DIR/SHA256SUMS.txt" \
        --platform ios
else
    # Internal engine-only IPA omits Data; full Data enforcement runs after local injection.
    echo "==> auditing iOS engine-only payload"
    "$PYTHON_BIN" "$RELEASE_AUDIT_TOOL" \
        --dist "$IPA_PATH" \
        --dist "$OUT_DIR/SHA256SUMS.txt" \
        --platform generic
fi

echo "==> unsigned iOS IPA ready"
echo "    IPA: $IPA_PATH"
echo "    sums: $OUT_DIR/SHA256SUMS.txt"
if [ -n "$DATA_DIR" ]; then
    echo "    note: this local IPA contains private game data; do not redistribute it"
else
    echo "    note: engine-only IPA; inject private Data with tools/inject-ios-data.sh"
fi
