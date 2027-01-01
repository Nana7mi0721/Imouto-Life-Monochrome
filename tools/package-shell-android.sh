#!/usr/bin/env bash
# tools/package-shell-android.sh - standalone release-only Android arm64-v8a APK packager for wolf-shell (platforms/android/).
#
# Produces:
#   <out-dir>/
#     ImoutoLife-<version>-shell-android-arm64.apk   (when Gradle runs)
#     SHA256SUMS.txt                                 (LF, double-space SHA-256 manifest)
#
# Staging contract (aligned with crates/wolf-shell/src/android_entry.rs & android_staging.rs):
#   - Non-media allowlist staged via tools/package/release_data.py + release-data.manifest
#     (excludes media prefixes and desktop-only oversized Japanese fonts; keeps Lolita.ttf
#     and clean Save/System.sav with zero SaveData*.sav / *.prev / _bg_resume.sav)
#   - Data/staging_manifest.txt (UTF-8, LF): sorted `<rel_posix_path>\t<byte_size>` entries
#   - Data/.staging_stamp       (UTF-8, LF): `<version>-<12-hex SHA-256 over manifest + media.pak size>`
#   - Data/media.pak            (uncompressed in APK via noCompress += listOf("pak"))
#   - platforms/android/app/src/main/assets/Data is ALWAYS removed on EXIT via trap.
#
# Usage:
#   bash tools/package-shell-android.sh [options]
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO"

export PYTHONUTF8=1
export PYTHONIOENCODING=utf-8

VERSION=""
VERSION_CODE="${IMOUTO_VERSION_CODE:-106}"
DATA_ROOT="work/Data"
OUT_DIR=""
SYSTEM_SAVE_OPT=""
MEDIA_PAK_OPT=""
DELTA_SRC_OPT=""
MEDIA_RAW_OPT=""
NO_DELTA=0
SO_OPT=""
STAGE_OUT_OPT=""
GRADLE_TASK=":app:assembleRelease"
SO_PROFILE="release-dist"
KEYSTORE_OPT=""
KS_USER_OPT=""
KS_PASS_FILE_OPT=""
EXPECTED_RELEASE_CERT_SHA256="568b54bb224985839a636b523eee9699652b789225155f4a15bedacb8915d36f"
EXPECTED_CERT_SHA256_OPT=""
EXPECTED_CERT_SHA256_SET=0
GRADLE_OPT=""
SKIP_BUILD=0
SKIP_GRADLE=0
DRY_RUN=0

MANIFEST="$REPO/tools/package/release-data.manifest"
RELEASE_DATA_TOOL="$REPO/tools/package/release_data.py"
DELTA_MEDIA_TOOL="${DELTA_MEDIA_TOOL:-$REPO/tools/package/delta_media.py}"
RELEASE_AUDIT_TOOL="$REPO/tools/release_audit.py"
BUILD_SHELL_ANDROID_SCRIPT="$REPO/tools/build-shell-android.sh"

ANDROID_SHELL_DIR="$REPO/platforms/android"
APP_MAIN_DIR="$ANDROID_SHELL_DIR/app/src/main"
RES_DIR="$APP_MAIN_DIR/res"
ASSETS_DIR="$APP_MAIN_DIR/assets"
STAGE_DATA_DIR="$ASSETS_DIR/Data"
JNILIBS_DIR="$APP_MAIN_DIR/jniLibs/arm64-v8a"
JNILIBS_SO="$JNILIBS_DIR/libwolf_shell.so"
DEFAULT_MEDIA_PAK="$REPO/work/out/android/media.pak"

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

ASSETS_DIR_EXISTED=1
TMP_WORK_DIR=""

usage() {
    cat <<'USAGE'
Usage: tools/package-shell-android.sh [options]

  --version <ver>       Package version (default: [workspace.package] in Cargo.toml;
                        must match ^[0-9A-Za-z][0-9A-Za-z._+-]*$)
  --version-code <int>  Android versionCode (default: IMOUTO_VERSION_CODE or 106;
                        must be integer >= 106 to upgrade over v0.1.5 versionCode=105)
  --data-root <dir>     Unpacked game data root (default: work/Data)
  --out-dir <dir>       Output directory (default: dist/<version>/android)
  --system-save <file>  Clean retail System.sav (default: work/out/retail_saves/System.sav,
                        fallback: <data-root>/Save/System.sav)
  --media-pak <file>    Prebuilt media.pak to embed uncompressed as Data/media.pak
                        (default: reuse work/out/android/media.pak with --skip-build,
                        otherwise stage lossless VP8L + WOLFDLT1 media via delta_media.py
                        and pack via media-pack)
  --delta-src <dir>     Reuse an existing lossless delta staging tree named media-src
                        (verified via delta_media.py --verify-only instead of re-encoding;
                        cannot be combined with --no-delta)
  --media-raw <path>    Canonical RGBA decoder binary for lossless delta staging
                        (default: MEDIA_RAW_BIN, target/debug/media-raw(.exe),
                        target/release/media-raw(.exe), target/release-dist/media-raw(.exe),
                        or auto-built via cargo build -q -p wolf-game --bin media-raw)
  --no-delta            Skip lossless VP8L + WOLFDLT1 delta staging and pack raw media
                        directly from --data-root (cannot be combined with --delta-src)
  --so <file>           Prebuilt libwolf_shell.so (implies skipping build-shell-android.sh)
  --skip-build          Reuse existing libwolf_shell.so (or --so) and existing media.pak
  --skip-gradle         Run full staging, manifest/stamp generation, and release_audit.py,
                        then stop before invoking Gradle
  --stage-out <dir>     Publish a verified snapshot to a new <dir>/Data before cleanup
                        (rejects existing Data, symlinks and junctions along the path)
  --debug               Debug builds are no longer supported (release-only).
  --release             Compatibility alias; release is the default and only build mode
                        (always assembles :app:assembleRelease; requires signing
                        via --keystore/IMOUTO_KEYSTORE_FILE, --ks-user/IMOUTO_KEY_ALIAS,
                        and IMOUTO_KEYSTORE_PASSWORD or --ks-pass-file)
  --keystore <file>     Signing keystore path (mapped to IMOUTO_KEYSTORE_FILE)
  --ks-user <alias>     Keystore key alias (mapped to IMOUTO_KEY_ALIAS)
  --ks-pass-file <file> Read keystore password from the first line of <file>
                        (line ending stripped; key password uses IMOUTO_KEY_PASSWORD
                        if set, otherwise the keystore password). Migration:
                        plaintext CLI password flags are removed; use this option
                        or IMOUTO_KEYSTORE_PASSWORD / IMOUTO_KEY_PASSWORD env vars
  --expected-cert-sha256 <hex>
                        Expected release APK signing certificate SHA-256 fingerprint
                        (default: v0.1.5 release cert 568b54bb...d36f; also overridable
                        via IMOUTO_EXPECTED_CERT_SHA256; empty/invalid values rejected)
  --gradle <path>       Gradle or gradlew executable (auto-detects platforms/android/gradlew,
                        GRADLE_BIN, or gradle on PATH)
  --dry-run             Validate inputs/paths and print planned steps without writing files
  -h, --help            Show this help message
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

validate_version_code() {
    local code="$1"
    case "$code" in
        ''|*[!0-9]*)
            die "invalid --version-code: $code (expected integer >= 106)" ;;
    esac
    if [ "${#code}" -gt 10 ] || [ "$((10#$code))" -gt 2100000000 ]; then
        die "invalid --version-code (maximum 2100000000)"
    fi
    if [ "$((10#$code))" -lt 106 ]; then
        die "invalid --version-code: $code (must be >= 106 to upgrade over v0.1.5 versionCode=105)"
    fi
}

normalize_cert_sha256() {
    local raw="$1"
    local norm
    norm="$(printf '%s' "$raw" | tr -d ':\r\n' | tr '[:upper:]' '[:lower:]')"
    case "$norm" in
        ''|*[!0-9a-f]*) return 1 ;;
    esac
    [ "${#norm}" -eq 64 ] || return 1
    printf '%s\n' "$norm"
}

is_windows_host() {
    case "$(uname -s 2>/dev/null || true)" in
        MINGW*|MSYS*|CYGWIN*) return 0 ;;
        *) return 1 ;;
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
        *) path="$REPO/$raw" ;;
    esac
    realpath -m -- "$path"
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

WORK_OUT_ROOT="$(realpath -m -- "$REPO/work/out")"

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

windows_drive_roots() {
    command -v mount >/dev/null 2>&1 || return 0
    mount | sed -n 's/^\([A-Za-z]\): on \(\/[A-Za-z]\) .*/\2/p' | sort -u
}

is_valid_android_sdk_dir() {
    local dir="$1"
    [ -d "$dir/platform-tools" ] && [ -d "$dir/build-tools" ]
}

SDK_DIR=""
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

    while IFS= read -r raw; do
        [ -n "$raw" ] || continue
        candidate="$raw/ProgramData/android-sdk"
        if is_valid_android_sdk_dir "$candidate"; then
            SDK_DIR="$candidate"
            return 0
        fi
    done < <(windows_drive_roots)

    if [ -n "${LOCALAPPDATA:-}" ]; then
        candidate="$(to_posix_path "$LOCALAPPDATA")/Android/Sdk"
        if is_valid_android_sdk_dir "$candidate"; then
            SDK_DIR="$candidate"
            return 0
        fi
    fi

    if [ -n "${HOME:-}" ]; then
        for candidate in "$HOME/Android/Sdk" "$HOME/Library/Android/sdk"; do
            if is_valid_android_sdk_dir "$candidate"; then
                SDK_DIR="$candidate"
                return 0
            fi
        done
    fi

    return 1
}

GRADLE_CMD=""
find_gradle() {
    local candidate

    if [ -n "$GRADLE_OPT" ]; then
        candidate="$(abs_path "$GRADLE_OPT")"
        if [ -f "$candidate" ] && { [ -x "$candidate" ] || [[ "$candidate" == *.bat ]] || [[ "$candidate" == *.cmd ]]; }; then
            GRADLE_CMD="$candidate"
            return 0
        fi
        return 1
    fi

    if [ -x "$ANDROID_SHELL_DIR/gradlew" ]; then
        GRADLE_CMD="$ANDROID_SHELL_DIR/gradlew"
        return 0
    fi
    if is_windows_host && [ -f "$ANDROID_SHELL_DIR/gradlew.bat" ]; then
        GRADLE_CMD="$ANDROID_SHELL_DIR/gradlew.bat"
        return 0
    fi

    if [ -n "${GRADLE_BIN:-}" ]; then
        candidate="$(to_posix_path "$GRADLE_BIN")"
        if [ -f "$candidate" ] && { [ -x "$candidate" ] || [[ "$candidate" == *.bat ]] || [[ "$candidate" == *.cmd ]]; }; then
            GRADLE_CMD="$candidate"
            return 0
        fi
    fi

    for candidate in gradle gradle.bat; do
        local resolved
        resolved="$(command -v "$candidate" 2>/dev/null || true)"
        if [ -n "$resolved" ]; then
            GRADLE_CMD="$resolved"
            return 0
        fi
    done

    return 1
}

java_bin_in_home() {
    local home="$1"
    [ -n "$home" ] || return 1
    if [ -f "$home/bin/java.exe" ]; then
        printf '%s\n' "$home/bin/java.exe"
        return 0
    fi
    if [ -f "$home/bin/java" ]; then
        printf '%s\n' "$home/bin/java"
        return 0
    fi
    return 1
}

java_major_version() {
    local java_bin="$1"
    local ver_line ver_str major
    [ -f "$java_bin" ] || return 1
    ver_line="$("$java_bin" -version 2>&1 | head -n 1 || true)"
    ver_str="$(printf '%s\n' "$ver_line" | sed -n 's/.*"\([^"]*\)".*/\1/p')"
    [ -n "$ver_str" ] || return 1
    case "$ver_str" in
        1.*) major="$(printf '%s' "$ver_str" | cut -d. -f2)" ;;
        *)   major="$(printf '%s' "$ver_str" | cut -d. -f1 | sed 's/[^0-9].*$//')" ;;
    esac
    case "$major" in
        ''|*[!0-9]*) return 1 ;;
    esac
    printf '%s\n' "$((10#$major))"
}

is_compatible_jdk_major() {
    local major="$1"
    case "$major" in
        ''|*[!0-9]*) return 1 ;;
    esac
    [ "$major" -ge 17 ] && [ "$major" -le 24 ]
}

RESOLVED_JAVA_HOME=""
RESOLVED_JAVA_MAJOR=""
RESOLVED_JAVA_SOURCE=""
CURRENT_JAVA_MAJOR=""

resolve_compatible_jdk() {
    RESOLVED_JAVA_HOME=""
    RESOLVED_JAVA_MAJOR=""
    RESOLVED_JAVA_SOURCE=""
    CURRENT_JAVA_MAJOR=""

    local cur_home cur_bin cur_major candidate cand_bin cand_major
    if [ -n "${JAVA_HOME:-}" ]; then
        cur_home="$(to_posix_path "$JAVA_HOME")"
        if cur_bin="$(java_bin_in_home "$cur_home")"; then
            if cur_major="$(java_major_version "$cur_bin")"; then
                CURRENT_JAVA_MAJOR="$cur_major"
                if is_compatible_jdk_major "$cur_major"; then
                    RESOLVED_JAVA_HOME="$cur_home"
                    RESOLVED_JAVA_MAJOR="$cur_major"
                    RESOLVED_JAVA_SOURCE="JAVA_HOME"
                    return 0
                fi
            fi
        fi
    else
        cur_bin="$(command -v java 2>/dev/null || true)"
        if [ -n "$cur_bin" ]; then
            if cur_major="$(java_major_version "$cur_bin")"; then
                CURRENT_JAVA_MAJOR="$cur_major"
                if is_compatible_jdk_major "$cur_major"; then
                    RESOLVED_JAVA_MAJOR="$cur_major"
                    RESOLVED_JAVA_SOURCE="PATH ($cur_bin)"
                    return 0
                fi
            fi
        fi
    fi

    # Gradle 8.11.1 + AGP 8.7 require JDK 17-24 (JDK 25+ is incompatible); probe JDK 21 then 17.
    local candidates=()
    local raw
    for raw in "${JAVA21_HOME:-}" "${JAVA17_HOME:-}"; do
        [ -n "$raw" ] || continue
        candidates+=("$(to_posix_path "$raw")")
    done

    append_glob_candidates() {
        local pattern="$1"
        local glob_matches=()
        local m d
        # Use compgen -G on the quoted pattern so spaces in Windows paths never word-split.
        while IFS= read -r m; do
            [ -n "$m" ] && glob_matches+=("$m")
        done < <(compgen -G "$pattern" || true)
        if [ "${#glob_matches[@]}" -gt 0 ]; then
            while IFS= read -r d; do
                [ -n "$d" ] && candidates+=("$d")
            done < <(printf '%s\n' "${glob_matches[@]}" | sort -Vr)
        fi
    }

    local pattern
    if [ -n "${IMOUTO_JDK_SEARCH_ROOT:-}" ]; then
        local custom_root
        custom_root="$(to_posix_path "$IMOUTO_JDK_SEARCH_ROOT")"
        for pattern in \
            "$custom_root/Program Files/Java/jdk-21*" \
            "$custom_root/Program Files/Eclipse Adoptium/jdk-21*" \
            "$custom_root/Program Files/Microsoft/jdk-21*" \
            "$custom_root/Program Files/Java/jdk-17*" \
            "$custom_root/Program Files/Eclipse Adoptium/jdk-17*" \
            "$custom_root/Program Files/Microsoft/jdk-17*"
        do
            append_glob_candidates "$pattern"
        done
    fi

    if [ -n "${PROGRAMFILES:-}" ]; then
        local pf_root
        pf_root="$(to_posix_path "$PROGRAMFILES")"
        candidates+=(
            "$pf_root/Java/latest/jdk-21"
            "$pf_root/Java/latest/jdk-17"
        )
        for pattern in \
            "$pf_root/Java/jdk-21*" \
            "$pf_root/Eclipse Adoptium/jdk-21*" \
            "$pf_root/Microsoft/jdk-21*" \
            "$pf_root/Java/jdk-17*" \
            "$pf_root/Eclipse Adoptium/jdk-17*" \
            "$pf_root/Microsoft/jdk-17*"
        do
            append_glob_candidates "$pattern"
        done
    fi

    candidates+=(
        "/c/Program Files/Java/latest/jdk-21"
        "/c/Program Files/Java/latest/jdk-17"
    )

    local search_patterns=(
        "/c/Program Files/Java/jdk-21*"
        "/c/Program Files/Eclipse Adoptium/jdk-21*"
        "/c/Program Files/Microsoft/jdk-21*"
        "/usr/lib/jvm/java-21-*"
        "/Library/Java/JavaVirtualMachines/jdk-21*/Contents/Home"
        "/c/Program Files/Java/jdk-17*"
        "/c/Program Files/Eclipse Adoptium/jdk-17*"
        "/c/Program Files/Microsoft/jdk-17*"
        "/usr/lib/jvm/java-17-*"
        "/Library/Java/JavaVirtualMachines/jdk-17*/Contents/Home"
    )

    for pattern in "${search_patterns[@]}"; do
        append_glob_candidates "$pattern"
    done

    for candidate in "${candidates[@]}"; do
        [ -d "$candidate" ] || continue
        if cand_bin="$(java_bin_in_home "$candidate")"; then
            if cand_major="$(java_major_version "$cand_bin")"; then
                if is_compatible_jdk_major "$cand_major"; then
                    RESOLVED_JAVA_HOME="$candidate"
                    RESOLVED_JAVA_MAJOR="$cand_major"
                    if [ -n "$CURRENT_JAVA_MAJOR" ]; then
                        RESOLVED_JAVA_SOURCE="auto-selected JDK $cand_major (overriding incompatible JDK $CURRENT_JAVA_MAJOR)"
                    else
                        RESOLVED_JAVA_SOURCE="auto-selected JDK $cand_major"
                    fi
                    return 0
                fi
            fi
        fi
    done

    return 1
}

COMPILE_SDK=""
COMPILE_SDK_SOURCE=""
resolve_compile_sdk() {
    if [ -n "${IMOUTO_COMPILE_SDK:-}" ]; then
        case "$IMOUTO_COMPILE_SDK" in
            ''|*[!0-9]*)
                die "invalid IMOUTO_COMPILE_SDK: $IMOUTO_COMPILE_SDK (expected integer >= 35)" ;;
        esac
        if [ "$((10#$IMOUTO_COMPILE_SDK))" -lt 35 ]; then
            die "invalid IMOUTO_COMPILE_SDK: $IMOUTO_COMPILE_SDK (must be >= 35)"
        fi
        COMPILE_SDK="$((10#$IMOUTO_COMPILE_SDK))"
        COMPILE_SDK_SOURCE="IMOUTO_COMPILE_SDK env"
        return 0
    fi

    if [ -n "$SDK_DIR" ]; then
        if [ -d "$SDK_DIR/platforms/android-35" ]; then
            COMPILE_SDK="35"
            COMPILE_SDK_SOURCE="auto (android-35 present)"
        elif [ -d "$SDK_DIR/platforms/android-36" ]; then
            COMPILE_SDK="36"
            COMPILE_SDK_SOURCE="auto (android-35 absent, android-36 present; targetSdk=35)"
        else
            COMPILE_SDK="35"
            COMPILE_SDK_SOURCE="default (platforms/android-35 not found)"
        fi
    else
        COMPILE_SDK="35"
        COMPILE_SDK_SOURCE="default"
    fi
}

find_media_pack_bin() {
    local candidate
    if [ -n "${MEDIA_PACK_BIN:-}" ]; then
        candidate="$(abs_path "$MEDIA_PACK_BIN")"
        [ -f "$candidate" ] && [ -x "$candidate" ] || return 1
        printf '%s\n' "$candidate"
        return 0
    fi
    for candidate in \
        "$REPO/target/release-dist/media-pack.exe" \
        "$REPO/target/release-dist/media-pack"
    do
        if [ -f "$candidate" ] && [ -x "$candidate" ]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

find_media_raw_bin() {
    local candidate
    if [ -n "$MEDIA_RAW_OPT" ]; then
        candidate="$(abs_path "$MEDIA_RAW_OPT")"
        [ -f "$candidate" ] && [ -x "$candidate" ] || return 1
        printf '%s\n' "$candidate"
        return 0
    fi
    if [ -n "${MEDIA_RAW_BIN:-}" ]; then
        candidate="$(abs_path "$MEDIA_RAW_BIN")"
        [ -f "$candidate" ] && [ -x "$candidate" ] || return 1
        printf '%s\n' "$candidate"
        return 0
    fi
    for candidate in \
        "$REPO/target/debug/media-raw.exe" \
        "$REPO/target/debug/media-raw" \
        "$REPO/target/release/media-raw.exe" \
        "$REPO/target/release/media-raw" \
        "$REPO/target/release-dist/media-raw.exe" \
        "$REPO/target/release-dist/media-raw"
    do
        if [ -f "$candidate" ] && [ -x "$candidate" ]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    candidate="$(command -v media-raw.exe 2>/dev/null || command -v media-raw 2>/dev/null || true)"
    if [ -n "$candidate" ] && [ -x "$candidate" ]; then
        printf '%s\n' "$candidate"
        return 0
    fi
    return 1
}

find_build_tool() {
    local name="$1" candidate dir
    local names=("$name")
    if is_windows_host; then
        if [ "$name" = "apksigner" ]; then
            names=("apksigner.bat" "$name")
        else
            names=("$name.exe" "$name")
        fi
    fi
    if [ -n "$SDK_DIR" ]; then
        while IFS= read -r dir; do
            for candidate in "${names[@]}"; do
                if [ -f "$dir/$candidate" ] && { [ -x "$dir/$candidate" ] || [[ "$candidate" == *.bat ]]; }; then
                    printf '%s\n' "$dir/$candidate"
                    return 0
                fi
            done
        done < <(printf '%s\n' "$SDK_DIR"/build-tools/* | sort -Vr)
    fi
    for candidate in "${names[@]}"; do
        command -v "$candidate" 2>/dev/null && return 0
    done
    return 1
}

APKSIGNER_BIN=""
find_apksigner() {
    if [ -n "${APKSIGNER:-}" ]; then
        APKSIGNER_BIN="$(to_posix_path "$APKSIGNER")"
        [ -f "$APKSIGNER_BIN" ] && { [ -x "$APKSIGNER_BIN" ] || [[ "$APKSIGNER_BIN" == *.bat || "$APKSIGNER_BIN" == *.cmd ]]; }
    else
        APKSIGNER_BIN="$(find_build_tool apksigner)"
    fi
}

verify_release_apk_cert() {
    local apk_path="$1"
    local expected_sha256="$2"
    [ -n "$expected_sha256" ] || die "internal error: expected APK certificate SHA-256 must not be empty"
    local apk_arg="$apk_path"
    if is_windows_host; then
        case "$APKSIGNER_BIN" in
            *.bat|*.BAT|*.cmd|*.CMD|*.exe|*.EXE)
                apk_arg="$(to_native_path "$apk_path")"
                ;;
        esac
    fi

    local verify_output line digest="" subjects=0 signers=0
    verify_output="$("$APKSIGNER_BIN" verify --print-certs "$apk_arg" 2>&1)" || \
        die "apksigner verify failed for release APK"
    # Never echo certificate subjects or diagnostics that may contain signing paths.
    while IFS= read -r line; do
        line="${line%$'\r'}"
        case "$line" in
            "Signer #"*" certificate DN: "*)
                subjects=$((subjects + 1))
                [[ "$line" == "Signer #1 certificate DN: "?* ]] || die "expected exactly one APK signer"
                if printf '%s\n' "$line" | grep -qiE 'android[[:space:]]*debug'; then
                    die "Android debug signing certificate refused"
                fi ;;
            "Signer #"*" certificate SHA-256 digest: "*)
                signers=$((signers + 1))
                [[ "$line" == "Signer #1 certificate SHA-256 digest: "* ]] || die "expected exactly one APK signer"
                digest="$(normalize_cert_sha256 "${line#*: }")" || die "invalid APK certificate digest" ;;
        esac
    done <<< "$verify_output"
    [ "$signers" -eq 1 ] && [ "$subjects" -eq 1 ] || die "expected exactly one APK signer with a certificate subject and digest"
    [ "$digest" = "$expected_sha256" ] || die "APK signing certificate SHA-256 mismatch ($EXPECTED_CERT_SHA256_SOURCE)"
    echo "verified APK signing cert SHA-256 ($EXPECTED_CERT_SHA256_SOURCE)"
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version=*)     VERSION="${1#*=}"; [ -n "$VERSION" ] || die "--version requires a value"; shift ;;
        --version)       need_arg "$@"; VERSION="$2"; shift 2 ;;
        --version-code=*) VERSION_CODE="${1#*=}"; [ -n "$VERSION_CODE" ] || die "--version-code requires a value"; shift ;;
        --version-code)  need_arg "$@"; VERSION_CODE="$2"; shift 2 ;;
        --data-root=*)   DATA_ROOT="${1#*=}"; [ -n "$DATA_ROOT" ] || die "--data-root requires a value"; shift ;;
        --data-root)     need_arg "$@"; DATA_ROOT="$2"; shift 2 ;;
        --out-dir=*)     OUT_DIR="${1#*=}"; [ -n "$OUT_DIR" ] || die "--out-dir requires a value"; shift ;;
        --out-dir)       need_arg "$@"; OUT_DIR="$2"; shift 2 ;;
        --system-save=*) SYSTEM_SAVE_OPT="${1#*=}"; [ -n "$SYSTEM_SAVE_OPT" ] || die "--system-save requires a value"; shift ;;
        --system-save)   need_arg "$@"; SYSTEM_SAVE_OPT="$2"; shift 2 ;;
        --media-pak=*)   MEDIA_PAK_OPT="${1#*=}"; [ -n "$MEDIA_PAK_OPT" ] || die "--media-pak requires a value"; shift ;;
        --media-pak)     need_arg "$@"; MEDIA_PAK_OPT="$2"; shift 2 ;;
        --delta-src=*)   DELTA_SRC_OPT="${1#*=}"; [ -n "$DELTA_SRC_OPT" ] || die "--delta-src requires a value"; shift ;;
        --delta-src)     need_arg "$@"; DELTA_SRC_OPT="$2"; shift 2 ;;
        --media-raw=*)   MEDIA_RAW_OPT="${1#*=}"; [ -n "$MEDIA_RAW_OPT" ] || die "--media-raw requires a value"; shift ;;
        --media-raw)     need_arg "$@"; MEDIA_RAW_OPT="$2"; shift 2 ;;
        --no-delta)      NO_DELTA=1; shift ;;
        --so=*)          SO_OPT="${1#*=}"; [ -n "$SO_OPT" ] || die "--so requires a value"; shift ;;
        --so)            need_arg "$@"; SO_OPT="$2"; shift 2 ;;
        --stage-out=*)   STAGE_OUT_OPT="${1#*=}"; [ -n "$STAGE_OUT_OPT" ] || die "--stage-out requires a value"; shift ;;
        --stage-out)     need_arg "$@"; STAGE_OUT_OPT="$2"; shift 2 ;;
        --keystore=*)    KEYSTORE_OPT="${1#*=}"; [ -n "$KEYSTORE_OPT" ] || die "--keystore requires a value"; shift ;;
        --keystore)      need_arg "$@"; KEYSTORE_OPT="$2"; shift 2 ;;
        --ks-user=*)     KS_USER_OPT="${1#*=}"; [ -n "$KS_USER_OPT" ] || die "--ks-user requires a value"; shift ;;
        --ks-user)       need_arg "$@"; KS_USER_OPT="$2"; shift 2 ;;
        --ks-pass-file=*) KS_PASS_FILE_OPT="${1#*=}"; [ -n "$KS_PASS_FILE_OPT" ] || die "--ks-pass-file requires a value"; shift ;;
        --ks-pass-file)  need_arg "$@"; KS_PASS_FILE_OPT="$2"; shift 2 ;;
        --ks-pass|--ks-pass=*)
            die "--ks-pass plaintext command-line password option has been removed; use IMOUTO_KEYSTORE_PASSWORD / IMOUTO_KEY_PASSWORD environment variables or --ks-pass-file <path> instead" ;;
        --expected-cert-sha256=*)
            EXPECTED_CERT_SHA256_SET=1
            EXPECTED_CERT_SHA256_OPT="${1#*=}"
            [ -n "$EXPECTED_CERT_SHA256_OPT" ] || die "--expected-cert-sha256 requires a non-empty 64-hex SHA-256 fingerprint"
            shift ;;
        --expected-cert-sha256)
            need_arg "$@"
            EXPECTED_CERT_SHA256_SET=1
            EXPECTED_CERT_SHA256_OPT="$2"
            shift 2 ;;
        --gradle=*)      GRADLE_OPT="${1#*=}"; [ -n "$GRADLE_OPT" ] || die "--gradle requires a value"; shift ;;
        --gradle)        need_arg "$@"; GRADLE_OPT="$2"; shift 2 ;;
        --debug)         die "--debug has been removed: Android shell packaging is release-only (always :app:assembleRelease); omit --debug or pass --release with formal release signing credentials (--keystore/IMOUTO_KEYSTORE_FILE, --ks-user/IMOUTO_KEY_ALIAS, and IMOUTO_KEYSTORE_PASSWORD or --ks-pass-file)" ;;
        --release)       shift ;;
        --skip-build)    SKIP_BUILD=1; shift ;;
        --skip-gradle)   SKIP_GRADLE=1; shift ;;
        --dry-run)       DRY_RUN=1; shift ;;
        -h|--help)       usage; exit 0 ;;
        *)               echo "error: unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

# 1. Validate version, Python, and required repo helpers.
if [ -z "$VERSION" ]; then
    VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/p' "$REPO/Cargo.toml" \
        | sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' \
        | head -n1)"
fi
[ -n "$VERSION" ] || die "cannot read [workspace.package] version from Cargo.toml"
validate_version "$VERSION"
validate_version_code "$VERSION_CODE"
VERSION_CODE="$((10#$VERSION_CODE))"

PYTHON_BIN="$(find_python)" || die "Python 3 was not found; set PYTHON_BIN."
"$PYTHON_BIN" -I -B -S -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 9) else 1)' || \
    die "Python 3.9 or newer is required: $PYTHON_BIN"

[ -f "$MANIFEST" ] || die "release manifest not found: $MANIFEST"
[ -f "$RELEASE_DATA_TOOL" ] || die "release data helper not found: $RELEASE_DATA_TOOL"
DELTA_MEDIA_TOOL="$(abs_path "$DELTA_MEDIA_TOOL")"
[ -f "$DELTA_MEDIA_TOOL" ] || die "delta media helper not found: $DELTA_MEDIA_TOOL"
[ -f "$RELEASE_AUDIT_TOOL" ] || die "release audit helper not found: $RELEASE_AUDIT_TOOL"
if [ -n "$DELTA_SRC_OPT" ] && [ "$NO_DELTA" -eq 1 ]; then
    die "--delta-src cannot be combined with --no-delta"
fi
[ -f "$ANDROID_SHELL_DIR/app/build.gradle.kts" ] || \
    die "Android shell Gradle build file missing: $ANDROID_SHELL_DIR/app/build.gradle.kts"
[ -f "$RES_DIR/mipmap-anydpi-v26/ic_launcher.xml" ] || \
    die "Android adaptive launcher icon XML missing: $RES_DIR/mipmap-anydpi-v26/ic_launcher.xml"
[ -f "$RES_DIR/mipmap-xxxhdpi/ic_launcher_foreground.png" ] || \
    die "Android adaptive launcher foreground PNG missing: $RES_DIR/mipmap-xxxhdpi/ic_launcher_foreground.png"

# 2. Validate signing options early so missing release credentials fail fast.
KEYSTORE_PATH=""
if [ -n "$KEYSTORE_OPT" ]; then
    KEYSTORE_PATH="$(abs_path "$KEYSTORE_OPT")"
    [ -f "$KEYSTORE_PATH" ] || die "keystore file not found"
elif [ -n "${IMOUTO_KEYSTORE_FILE:-}" ]; then
    KEYSTORE_PATH="$(abs_path "$IMOUTO_KEYSTORE_FILE")"
    [ -f "$KEYSTORE_PATH" ] || die "IMOUTO_KEYSTORE_FILE does not exist"
fi

KEY_ALIAS="${KS_USER_OPT:-${IMOUTO_KEY_ALIAS:-}}"
KEYSTORE_PASS=""
if [ -n "$KS_PASS_FILE_OPT" ]; then
    KS_PASS_FILE="$(abs_path "$KS_PASS_FILE_OPT")"
    [ -f "$KS_PASS_FILE" ] || die "--ks-pass-file file not found"
    [ -r "$KS_PASS_FILE" ] || die "--ks-pass-file is not readable"
    IFS= read -r KEYSTORE_PASS < "$KS_PASS_FILE" || [ -n "$KEYSTORE_PASS" ] || \
        die "--ks-pass-file is empty or first line is empty"
    KEYSTORE_PASS="${KEYSTORE_PASS%$'\r'}"
    [ -n "$KEYSTORE_PASS" ] || die "--ks-pass-file first line is empty"
fi
if [ -z "$KEYSTORE_PASS" ]; then
    KEYSTORE_PASS="${IMOUTO_KEYSTORE_PASSWORD:-}"
fi
KEY_PASS="${IMOUTO_KEY_PASSWORD:-$KEYSTORE_PASS}"

if [ "$SKIP_GRADLE" -eq 0 ]; then
    if [ -z "$KEYSTORE_PATH" ]; then
        die "Android shell packaging is release-only and requires --keystore <file> (or IMOUTO_KEYSTORE_FILE)"
    fi
    if [ -z "$KEY_ALIAS" ]; then
        die "Android shell packaging is release-only and requires --ks-user <alias> (or IMOUTO_KEY_ALIAS)"
    fi
    if [ "$(printf '%s' "$KEY_ALIAS" | tr '[:upper:]' '[:lower:]')" = "androiddebugkey" ] || \
        [ "$(basename -- "$KEYSTORE_PATH" | tr '[:upper:]' '[:lower:]')" = "debug.keystore" ]; then
        die "Android debug signing credentials refused"
    fi
    if [ -z "$KEYSTORE_PASS" ]; then
        die "Android shell packaging is release-only and requires IMOUTO_KEYSTORE_PASSWORD env var or --ks-pass-file <file>"
    fi
fi

ACTIVE_EXPECTED_CERT_SHA256=""
EXPECTED_CERT_SHA256_SOURCE=""
if [ "$EXPECTED_CERT_SHA256_SET" -eq 1 ]; then
    ACTIVE_EXPECTED_CERT_SHA256="$(normalize_cert_sha256 "$EXPECTED_CERT_SHA256_OPT")" || \
        die "invalid --expected-cert-sha256: expected a non-empty 64-hex-char SHA-256 fingerprint (colons optional)"
    EXPECTED_CERT_SHA256_SOURCE="--expected-cert-sha256"
elif [ "${IMOUTO_EXPECTED_CERT_SHA256+set}" = "set" ]; then
    ACTIVE_EXPECTED_CERT_SHA256="$(normalize_cert_sha256 "$IMOUTO_EXPECTED_CERT_SHA256")" || \
        die "invalid IMOUTO_EXPECTED_CERT_SHA256: expected a non-empty 64-hex-char SHA-256 fingerprint (colons optional)"
    EXPECTED_CERT_SHA256_SOURCE="IMOUTO_EXPECTED_CERT_SHA256 env"
else
    ACTIVE_EXPECTED_CERT_SHA256="$(normalize_cert_sha256 "$EXPECTED_RELEASE_CERT_SHA256")" || \
        die "internal error: invalid default EXPECTED_RELEASE_CERT_SHA256"
    EXPECTED_CERT_SHA256_SOURCE="default (v0.1.5 release cert)"
fi

# 3. Validate data root, System.sav, output paths, media.pak, and .so inputs.
DATA_ROOT="$(abs_path "$DATA_ROOT")"
[ -d "$DATA_ROOT/BasicData" ] || die "data root has no BasicData directory: $DATA_ROOT"

if [ -z "$OUT_DIR" ]; then
    OUT_DIR="$REPO/dist/$VERSION/android"
fi
OUT_DIR="$(abs_path "$OUT_DIR")"

# realpath and cygpath can both follow junctions before Python sees the path.
stage_snapshot() {
    MSYS2_ARG_CONV_EXCL='*' "$PYTHON_BIN" -I -B -S - "$1" "$STAGE_OUT_DIR" \
        "$(to_native_path "$DATA_ROOT")" \
        "$(to_native_path "$REPO")" \
        "$(to_native_path "$STAGE_DATA_DIR")" <<'PY'
import os
import re
import shutil
import stat
import sys
import tempfile
from pathlib import Path

mode, raw = sys.argv[1:3]
data_root, repo, source = map(Path, sys.argv[3:])


def refuse(reason):
    raise SystemExit(f"error: refusing --stage-out {raw}: {reason}")


if os.name == "nt" and re.match(r"^/[a-zA-Z](/|$)", raw):
    raw = raw[1] + ":" + (raw[2:] or "/")
if Path(raw).anchor and not Path(raw).is_absolute():
    refuse("use a relative or fully qualified path")
out = Path.cwd() / raw


def checked_stat(path):
    info = path.lstat()
    if stat.S_ISLNK(info.st_mode) or (
        os.name == "nt" and info.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT
    ):
        refuse(f"symlink or reparse point: {path}")
    return info


def check_destination(*, create=False):
    for path in (*reversed(out.parents), out):
        try:
            info = checked_stat(path)
        except FileNotFoundError:
            if not create:
                continue
            path.mkdir()
            info = checked_stat(path)
        if not stat.S_ISDIR(info.st_mode):
            refuse(f"not a directory: {path}")

    current = out.resolve()
    if current == current.parent or current == repo:
        refuse("unsafe directory")
    for protected in (data_root, repo / "work/Data", source.parent):
        protected = protected.resolve()
        if current == protected or current in protected.parents or protected in current.parents:
            refuse(f"overlaps {protected}")
    try:
        (out / "Data").lstat()
    except FileNotFoundError:
        return
    refuse("Data already exists")


def publish_new(candidate):
    # POSIX rename alone can replace an empty directory created after the last check.
    if os.name == "nt":
        os.rename(candidate, "Data")
        return
    import ctypes
    libc = ctypes.CDLL(None, use_errno=True)
    if sys.platform == "linux" and hasattr(libc, "renameat2"):
        rename = libc.renameat2
        rename.argtypes = (ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint)
        AT_FDCWD, RENAME_NOREPLACE = -100, 1
        args = (AT_FDCWD, os.fsencode(candidate), AT_FDCWD, b"Data", RENAME_NOREPLACE)
    elif sys.platform == "darwin" and hasattr(libc, "renamex_np"):
        rename = libc.renamex_np
        rename.argtypes = (ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint)
        RENAME_EXCL = 0x00000004
        args = (os.fsencode(candidate), b"Data", RENAME_EXCL)
    else:
        refuse("atomic no-replace rename unavailable")
    rename.restype = ctypes.c_int
    if rename(*args) != 0:
        raise OSError(ctypes.get_errno(), "cannot publish new Data directory")


def snapshot(root):
    files = {}

    def visit(path):
        info = checked_stat(path)
        name = path.relative_to(root).as_posix()
        if stat.S_ISDIR(info.st_mode):
            files[name] = None
            for child in path.iterdir():
                visit(child)
        elif stat.S_ISREG(info.st_mode):
            files[name] = hash_file(path)
        else:
            refuse(f"unexpected file type: {path}")

    visit(root)
    if files.get("Save/System.sav") != RETAIL_SYSTEM:
        refuse("System.sav SHA-256 does not match the retail template")
    return files


def export():
    expected = snapshot(source)
    check_destination(create=True)
    parent = checked_stat(out)
    # Relative names keep both publication and cleanup in the same working directory.
    os.chdir(out)
    if not os.path.samestat(parent, os.stat(".")):
        refuse("directory changed before copying")
    temp = tempfile.mkdtemp(prefix=".android-stage-", dir=".")
    scratch = Path(os.path.basename(temp))
    owned = checked_stat(scratch)
    try:
        candidate = scratch / "Data"
        shutil.copytree(source, candidate, symlinks=True)
        copied = checked_stat(candidate)
        if not stat.S_ISDIR(copied.st_mode) or not copied.st_ino:
            refuse("cannot identify copied Data directory")
        if snapshot(candidate) != expected:
            refuse("copied Data differs from staging")
        check_destination()
        if not os.path.samestat(parent, checked_stat(out)) or not os.path.samestat(
            owned, checked_stat(scratch)
        ):
            refuse("directory changed during copy")
        if not os.path.samestat(copied, checked_stat(candidate)):
            refuse("copied Data directory changed after verification")
        publish_new(candidate)
    except BaseException:
        print(f"error: --stage-out failed, scratch retained at {out / scratch}", file=sys.stderr)
        raise

    # A verified directory identity does not establish ownership of later arrivals.
    try:
        if not os.path.samestat(parent, os.stat(".")) or not os.path.samestat(owned, scratch.lstat()):
            raise OSError("scratch or parent directory changed")
        scratch.rmdir()
    except OSError as error:
        print(f"warning: Data published, scratch retained at {out / scratch}: {error}", file=sys.stderr)


try:
    check_destination()
    if mode == "export":
        sys.path.insert(0, str(repo / "tools/package"))
        from build_manifest import RETAIL_SYSTEM, hash_file
        export()
except OSError as error:
    refuse(error)
PY
}

STAGE_OUT_DIR="$STAGE_OUT_OPT"
if [ -n "$STAGE_OUT_DIR" ]; then
    stage_snapshot check
fi

verify_retail_system() {
    "$PYTHON_BIN" -I -B -S - "$(to_native_path "$REPO/tools/package")" "$(to_native_path "$1")" <<'PY'
import sys
from pathlib import Path

sys.path.insert(0, sys.argv[1])
from build_manifest import RETAIL_SYSTEM, hash_file

template = Path(sys.argv[2])
if not template.is_file() or hash_file(template) != RETAIL_SYSTEM:
    raise SystemExit("error: System.sav SHA-256 does not match the retail template")
PY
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
    echo "warning: clean retail System.sav not found at work/out/retail_saves/System.sav" >&2
    echo "warning: falling back to $SYSTEM_SAVE" >&2
else
    die "no clean System.sav template found (checked work/out/retail_saves/System.sav and $DATA_ROOT/Save/System.sav)"
fi
[ -s "$SYSTEM_SAVE" ] || die "System.sav template is missing or empty: $SYSTEM_SAVE"
[ "$(basename "$SYSTEM_SAVE" | tr '[:upper:]' '[:lower:]')" = "system.sav" ] || \
    die "System.sav template must be named System.sav: $SYSTEM_SAVE"
verify_retail_system "$SYSTEM_SAVE"

MEDIA_PAK_MODE=""
MEDIA_PAK_SRC=""
if [ -n "$MEDIA_PAK_OPT" ]; then
    MEDIA_PAK_SRC="$(abs_path "$MEDIA_PAK_OPT")"
    [ -s "$MEDIA_PAK_SRC" ] || die "specified --media-pak is missing or empty: $MEDIA_PAK_SRC"
    MEDIA_PAK_MODE="prebuilt"
elif [ "$SKIP_BUILD" -eq 1 ] && [ -s "$DEFAULT_MEDIA_PAK" ]; then
    MEDIA_PAK_SRC="$DEFAULT_MEDIA_PAK"
    MEDIA_PAK_MODE="reused"
else
    MEDIA_PAK_SRC="$DEFAULT_MEDIA_PAK"
    MEDIA_PAK_MODE="build-pack"
fi

DELTA_MEDIA_ROOT="$REPO/work/out/delta/shell-$VERSION/media-src"
DELTA_REPORT="$REPO/work/out/delta/shell-$VERSION/delta-report.json"
DELTA_SRC=""
if [ -n "$DELTA_SRC_OPT" ]; then
    DELTA_SRC="$(abs_path "$DELTA_SRC_OPT")"
    [ -d "$DELTA_SRC" ] || die "delta media staging tree missing: $DELTA_SRC"
    [ "$(basename "$DELTA_SRC")" = "media-src" ] || \
        die "delta media staging tree must be named media-src: $DELTA_SRC"
fi

DELTA_MODE=""
if [ "$MEDIA_PAK_MODE" != "build-pack" ]; then
    DELTA_MODE="skipped ($MEDIA_PAK_MODE media.pak)"
elif [ "$NO_DELTA" -eq 1 ]; then
    DELTA_MODE="disabled (--no-delta)"
elif [ -n "$DELTA_SRC" ]; then
    DELTA_MODE="verify-reuse ($DELTA_SRC)"
else
    DELTA_MODE="lossless-delta ($DELTA_MEDIA_ROOT)"
fi

SO_SRC=""
SO_MODE=""
if [ -n "$SO_OPT" ]; then
    SO_SRC="$(abs_path "$SO_OPT")"
    [ -s "$SO_SRC" ] || die "specified --so is missing or empty: $SO_SRC"
    SO_MODE="prebuilt"
elif [ "$SKIP_BUILD" -eq 1 ]; then
    SO_SRC="$JNILIBS_SO"
    SO_MODE="reused"
else
    SO_SRC="$JNILIBS_SO"
    SO_MODE="build"
fi

if [ -n "$GRADLE_OPT" ]; then
    find_gradle || die "specified --gradle executable not found or not executable: $GRADLE_OPT"
fi

APK_NAME="ImoutoLife-${VERSION}-shell-android-arm64.apk"
APK_PATH="$OUT_DIR/$APK_NAME"
SUMS_PATH="$OUT_DIR/SHA256SUMS.txt"

echo "==> wolf-shell Android APK packager (release-only)"
echo "    version     : $VERSION (release, task=$GRADLE_TASK)"
echo "    version-code: $VERSION_CODE"
echo "    cert-sha256 : $EXPECTED_CERT_SHA256_SOURCE"
echo "    data-root   : $DATA_ROOT"
echo "    system-save : $SYSTEM_SAVE ($SYSTEM_SAVE_SOURCE)"
echo "    media-pak   : $MEDIA_PAK_SRC ($MEDIA_PAK_MODE)"
echo "    delta-media : $DELTA_MODE"
echo "    native-so   : $SO_SRC ($SO_MODE)"
echo "    stage-dir   : $STAGE_DATA_DIR (auto-cleaned on EXIT)"
if [ -n "$STAGE_OUT_DIR" ]; then
    echo "    stage-out   : $STAGE_OUT_DIR/Data"
fi
echo "    out-dir     : $OUT_DIR"
if [ "$SKIP_GRADLE" -eq 0 ]; then
    echo "    apk         : $APK_PATH"
fi

# 4. Dry-run mode: validate inputs and print planned pipeline without modifying any files.
if [ "$DRY_RUN" -eq 1 ]; then
    echo "==> [dry-run] Step 1/5: native library (libwolf_shell.so)"
    case "$SO_MODE" in
        prebuilt)
            echo "    would copy prebuilt --so: $SO_SRC -> $JNILIBS_SO" ;;
        reused)
            if [ -s "$JNILIBS_SO" ]; then
                echo "    would reuse existing: $JNILIBS_SO (--skip-build)"
            else
                echo "    would require existing: $JNILIBS_SO (--skip-build; currently absent)"
            fi ;;
        build)
            echo "    would run: bash tools/build-shell-android.sh --profile $SO_PROFILE --out-dir $JNILIBS_DIR" ;;
    esac

    echo "==> [dry-run] Step 2/5: media.pak"
    case "$MEDIA_PAK_MODE" in
        prebuilt)
            echo "    would embed prebuilt --media-pak: $MEDIA_PAK_SRC -> $STAGE_DATA_DIR/media.pak"
            echo "    would skip delta_media.py and media-raw (prebuilt media.pak)" ;;
        reused)
            echo "    would reuse existing media.pak: $MEDIA_PAK_SRC (--skip-build)"
            echo "    would skip delta_media.py and media-raw (reused media.pak)" ;;
        build-pack)
            if MEDIA_PACK_BIN_FOUND="$(find_media_pack_bin)"; then
                echo "    media-pack available: $MEDIA_PACK_BIN_FOUND"
            elif [ -n "${MEDIA_PACK_BIN:-}" ]; then
                echo "warning: a real run would stop because MEDIA_PACK_BIN is not an executable file: $MEDIA_PACK_BIN" >&2
            else
                echo "    would build: cargo build -q --profile release-dist -p wolf-format --bin media-pack"
            fi
            if [ "$NO_DELTA" -eq 1 ]; then
                echo "    delta-media : disabled (--no-delta; skipping delta_media.py and media-raw)"
                echo "    would pack raw media prefixes (${MEDIA_PREFIXES[*]}) from $DATA_ROOT -> $MEDIA_PAK_SRC"
            else
                if MEDIA_RAW_FOUND="$(find_media_raw_bin)"; then
                    echo "    media-raw available: $MEDIA_RAW_FOUND"
                elif [ -n "$MEDIA_RAW_OPT" ]; then
                    echo "warning: a real run would stop because --media-raw is not an executable file: $MEDIA_RAW_OPT" >&2
                elif [ -n "${MEDIA_RAW_BIN:-}" ]; then
                    echo "warning: a real run would stop because MEDIA_RAW_BIN is not an executable file: $MEDIA_RAW_BIN" >&2
                else
                    echo "    would build: cargo build -q -p wolf-game --bin media-raw"
                fi
                DELTA_TARGET_ROOT="${DELTA_SRC:-$DELTA_MEDIA_ROOT}"
                if [ -n "$DELTA_SRC" ]; then
                    echo "    lossless delta staging: would verify and reuse $DELTA_SRC (--verify-only)"
                else
                    echo "    lossless delta staging: $DELTA_MEDIA_ROOT (VP8L + WOLFDLT1 Modes 1-3)"
                    echo "    would write report    : $DELTA_REPORT"
                fi
                DELTA_PLAN_ARGS=(
                    "$(to_native_path "$DELTA_MEDIA_TOOL")"
                    --root "$(to_native_path "$DATA_ROOT")"
                    --manifest "$(to_native_path "$MANIFEST")"
                    --dest "$(to_native_path "$DELTA_TARGET_ROOT")"
                    --dry-run
                )
                if [ -n "$DELTA_SRC" ]; then
                    DELTA_PLAN_ARGS+=(--verify-only)
                fi
                for prefix in "${MEDIA_PREFIXES[@]}"; do
                    DELTA_PLAN_ARGS+=(--include-prefix "$prefix")
                done
                "$PYTHON_BIN" "${DELTA_PLAN_ARGS[@]}"
                echo "    would pack media prefixes (${MEDIA_PREFIXES[*]}) from $DELTA_TARGET_ROOT -> $MEDIA_PAK_SRC"
            fi ;;
    esac

    echo "==> [dry-run] Step 3/5: stage assets/Data, generate manifest & stamp, audit"
    if [ "$MEDIA_PAK_MODE" = "build-pack" ]; then
        PLAN_ARGS=(
            "$(to_native_path "$RELEASE_DATA_TOOL")" plan
            --root "$(to_native_path "$DATA_ROOT")"
            --manifest "$(to_native_path "$MANIFEST")"
            --system-save "$(to_native_path "$SYSTEM_SAVE")"
        )
        for prefix in "${MEDIA_PREFIXES[@]}"; do
            PLAN_ARGS+=(--exclude-prefix "$prefix")
        done
        for font in "${ANDROID_EXCLUDED_FONTS[@]}"; do
            if grep -Fqx -- "$font" "$MANIFEST"; then
                PLAN_ARGS+=(--exclude-file "$font")
            fi
        done
        "$PYTHON_BIN" "${PLAN_ARGS[@]}"
    else
        "$PYTHON_BIN" - \
            "$(to_native_path "$REPO/tools/package")" \
            "$(to_native_path "$DATA_ROOT")" \
            "$(to_native_path "$MANIFEST")" \
            "$(to_native_path "$SYSTEM_SAVE")" \
            "$(to_native_path "$MEDIA_PAK_SRC")" \
            "${MEDIA_PREFIXES[@]}" \
            -- \
            "${ANDROID_EXCLUDED_FONTS[@]}" <<'PY'
import sys
from pathlib import Path

pkg_dir = Path(sys.argv[1])
root = Path(sys.argv[2]).resolve()
manifest = Path(sys.argv[3]).resolve()
system_save = Path(sys.argv[4]).resolve()
media_pak = Path(sys.argv[5]).resolve()
rest = sys.argv[6:]
sep = rest.index("--")
prefixes = rest[:sep]
excluded_fonts = rest[sep + 1 :]

sys.path.insert(0, str(pkg_dir))
import release_data  # noqa: E402

excludes = release_data.normalize_prefixes(prefixes + excluded_fonts)
entries = release_data.filter_entries(release_data.read_manifest(manifest), excludes)
sizes, total = release_data.manifest_files(root, entries)
save_size = release_data.validate_system_save(system_save).stat().st_size
media_size = media_pak.stat().st_size
print(
    f"    non-media manifest plan: {len(entries)} files / {total} bytes "
    f"(+ Save/System.sav {save_size} bytes, + media.pak {media_size} bytes)"
)
PY
    fi
    echo "    would generate: $STAGE_DATA_DIR/staging_manifest.txt (UTF-8, LF)"
    echo "    would generate: $STAGE_DATA_DIR/.staging_stamp (<version>-<12hex>, LF)"
    echo "    would run     : $PYTHON_BIN tools/release_audit.py --dist $STAGE_DATA_DIR --platform generic"
    if [ -n "$STAGE_OUT_DIR" ]; then
        echo "    would copy    : $STAGE_DATA_DIR -> $STAGE_OUT_DIR/Data"
    fi

    echo "==> [dry-run] Step 4/5: Gradle assembly"
    if [ "$SKIP_GRADLE" -eq 1 ]; then
        echo "    would skip Gradle (--skip-gradle)"
    else
        if find_gradle; then
            echo "    gradle        : $GRADLE_CMD"
        else
            echo "    gradle        : not detected (real run needs platforms/android/gradlew, --gradle, GRADLE_BIN, or gradle on PATH)"
        fi
        if find_android_sdk; then
            echo "    android-sdk   : $SDK_DIR"
        else
            echo "    android-sdk   : not detected (real run needs ANDROID_HOME / ANDROID_SDK_ROOT)"
        fi
        resolve_compile_sdk
        echo "    compile-sdk   : $COMPILE_SDK ($COMPILE_SDK_SOURCE)"
        if resolve_compatible_jdk; then
            if [ -n "$RESOLVED_JAVA_HOME" ]; then
                echo "    java          : JDK $RESOLVED_JAVA_MAJOR at $RESOLVED_JAVA_HOME ($RESOLVED_JAVA_SOURCE)"
            else
                echo "    java          : JDK $RESOLVED_JAVA_MAJOR via $RESOLVED_JAVA_SOURCE"
            fi
        else
            echo "    java          : incompatible or missing JDK (found=${CURRENT_JAVA_MAJOR:-none}; real run requires JDK 17-24)"
        fi
        echo "    would run     : (cd $ANDROID_SHELL_DIR && IMOUTO_COMPILE_SDK=$COMPILE_SDK IMOUTO_VERSION_NAME=$VERSION IMOUTO_VERSION_CODE=$VERSION_CODE <gradle> $GRADLE_TASK --no-daemon)"
    fi

    echo "==> [dry-run] Step 5/5: APK verification, SHA256SUMS.txt, and audit"
    if [ "$SKIP_GRADLE" -eq 1 ]; then
        echo "    would skip APK export and SHA256SUMS.txt (--skip-gradle)"
    else
        echo "    would verify  : aapt2 dump badging (release ID, version, API 26, arm64-v8a)"
        echo "    would verify  : zipalign -c -P 16 4 and every ELF LOAD segment (16 KB)"
        echo "    would copy APK: <verified-gradle-output> -> $APK_PATH"
        echo "    would inspect : lib/arm64-v8a/libwolf_shell.so, uncompressed assets/Data/media.pak,"
        echo "                    assets/Data/staging_manifest.txt, assets/Data/.staging_stamp,"
        echo "                    assets/Data/Save/System.sav, zero SaveData*.sav"
        if find_apksigner; then
            echo "    apksigner     : $APKSIGNER_BIN"
        else
            echo "    apksigner     : not detected (real run requires apksigner to verify release APK cert)"
        fi
        echo "    would verify  : apksigner certificate SHA-256 ($EXPECTED_CERT_SHA256_SOURCE)"
        echo "    would write   : $SUMS_PATH (LF, double-space SHA-256)"
        echo "    would run     : $PYTHON_BIN tools/release_audit.py --dist $OUT_DIR --platform android-shell"
    fi
    echo "dry-run: exiting without modifying any files."
    exit 0
fi

# Only clean up a tree created by this invocation.
if [ -e "$STAGE_DATA_DIR" ] || [ -L "$STAGE_DATA_DIR" ] || [ -L "$ASSETS_DIR" ]; then
    die "refusing to overwrite existing or linked Android asset staging directory"
fi
STAGE_OWNED=0
if [ -d "$ASSETS_DIR" ]; then
    ASSETS_DIR_EXISTED=1
else
    ASSETS_DIR_EXISTED=0
fi

cleanup() {
    local expected actual
    expected="$REPO/platforms/android/app/src/main/assets/Data"
    if [ "$STAGE_OWNED" -eq 1 ] && [ -d "$STAGE_DATA_DIR" ] && [ ! -L "$STAGE_DATA_DIR" ]; then
        actual="$(realpath -m -- "$STAGE_DATA_DIR")"
        if [ "$actual" = "$expected" ]; then
            rm -rf -- "$actual"
            echo "==> cleaned temporary staging directory: $actual"
        else
            echo "warning: refusing to delete unexpected staging path: $actual" >&2
        fi
    fi
    if [ "$ASSETS_DIR_EXISTED" -eq 0 ] && [ -d "$ASSETS_DIR" ]; then
        rmdir -- "$ASSETS_DIR" 2>/dev/null || true
    fi
    if [ -n "$TMP_WORK_DIR" ] && [ -e "$TMP_WORK_DIR" ]; then
        safe_rm_rf_work_out "$TMP_WORK_DIR"
    fi
}
trap cleanup EXIT

mkdir -p "$REPO/work/out"
TMP_WORK_DIR="$(mktemp -d "$REPO/work/out/shell-android-stage.XXXXXX")"

# 6. Prepare native library libwolf_shell.so (only required when Gradle will run).
if [ "$SKIP_GRADLE" -eq 0 ]; then
    case "$SO_MODE" in
        prebuilt)
            echo "==> Step 1/5: copying prebuilt libwolf_shell.so -> $JNILIBS_SO"
            mkdir -p "$JNILIBS_DIR"
            if [ "$(realpath -m -- "$SO_SRC")" != "$(realpath -m -- "$JNILIBS_SO")" ]; then
                cp -f -- "$SO_SRC" "$JNILIBS_SO"
            fi
            ;;
        reused)
            echo "==> Step 1/5: reusing existing libwolf_shell.so (--skip-build)"
            [ -s "$JNILIBS_SO" ] || \
                die "existing libwolf_shell.so not found at $JNILIBS_SO (run without --skip-build or pass --so FILE)"
            ;;
        build)
            echo "==> Step 1/5: building libwolf_shell.so via tools/build-shell-android.sh (--profile $SO_PROFILE)"
            [ -f "$BUILD_SHELL_ANDROID_SCRIPT" ] || \
                die "Android shell build script missing: $BUILD_SHELL_ANDROID_SCRIPT"
            bash "$BUILD_SHELL_ANDROID_SCRIPT" --profile "$SO_PROFILE" --out-dir "$JNILIBS_DIR"
            [ -s "$JNILIBS_SO" ] || die "build-shell-android.sh did not produce: $JNILIBS_SO"
            ;;
    esac
else
    echo "==> Step 1/5: skipping native .so installation (--skip-gradle)"
fi

# 7. Prepare media.pak (embed prebuilt, reuse, or stage lossless delta + pack via media-pack).
case "$MEDIA_PAK_MODE" in
    prebuilt)
        echo "==> Step 2/5: using prebuilt media.pak (--media-pak): $MEDIA_PAK_SRC"
        if [ -n "$DELTA_SRC" ]; then
            echo "    note: skipping --delta-src because prebuilt --media-pak is used"
        fi
        ;;
    reused)
        echo "==> Step 2/5: reusing existing media.pak (--skip-build): $MEDIA_PAK_SRC"
        if [ -n "$DELTA_SRC" ]; then
            echo "    note: skipping --delta-src because existing media.pak is reused"
        fi
        ;;
    build-pack)
        MEDIA_PACK_TOOL=""
        if [ -n "${MEDIA_PACK_BIN:-}" ]; then
            MEDIA_PACK_TOOL="$(find_media_pack_bin)" || \
                die "MEDIA_PACK_BIN binary not found or not executable: $MEDIA_PACK_BIN"
        fi

        PACK_SOURCE_ROOT="$DATA_ROOT"
        if [ "$NO_DELTA" -eq 1 ]; then
            echo "==> Step 2/5: packing raw media prefixes (--no-delta) from $DATA_ROOT -> $MEDIA_PAK_SRC"
        else
            echo "==> Step 2/5: staging lossless VP8L + WOLFDLT1 media and packing -> $MEDIA_PAK_SRC"
            MEDIA_RAW_TOOL=""
            if [ -n "$MEDIA_RAW_OPT" ]; then
                MEDIA_RAW_TOOL="$(find_media_raw_bin)" || \
                    die "--media-raw binary not found or not executable: $MEDIA_RAW_OPT"
            elif [ -n "${MEDIA_RAW_BIN:-}" ]; then
                MEDIA_RAW_TOOL="$(find_media_raw_bin)" || \
                    die "MEDIA_RAW_BIN binary not found or not executable: $MEDIA_RAW_BIN"
            elif ! MEDIA_RAW_TOOL="$(find_media_raw_bin)"; then
                echo "    building media-raw (canonical RGBA decoder)"
                if [ -f "$REPO/tools/env.sh" ]; then
                    # shellcheck disable=SC1091
                    source "$REPO/tools/env.sh" >/dev/null
                fi
                cargo build -q -p wolf-game --bin media-raw
                MEDIA_RAW_TOOL="$(find_media_raw_bin)" || \
                    die "media-raw binary missing after cargo build"
            fi

            DELTA_ARGS=(
                "$(to_native_path "$DELTA_MEDIA_TOOL")"
                --root "$(to_native_path "$DATA_ROOT")"
                --manifest "$(to_native_path "$MANIFEST")"
            )
            for prefix in "${MEDIA_PREFIXES[@]}"; do
                DELTA_ARGS+=(--include-prefix "$prefix")
            done
            DELTA_ARGS+=(--raw-decoder "$(to_native_path "$MEDIA_RAW_TOOL")")
            if [ -n "$DELTA_SRC" ]; then
                echo "    verifying existing lossless delta staging: $DELTA_SRC"
                DELTA_ARGS+=(--dest "$(to_native_path "$DELTA_SRC")" --verify-only)
            else
                mkdir -p "$(dirname "$DELTA_REPORT")"
                echo "    staging lossless delta media: $DELTA_MEDIA_ROOT"
                DELTA_ARGS+=(
                    --dest "$(to_native_path "$DELTA_MEDIA_ROOT")"
                    --report-json "$(to_native_path "$DELTA_REPORT")"
                )
            fi
            "$PYTHON_BIN" "${DELTA_ARGS[@]}"
            PACK_SOURCE_ROOT="${DELTA_SRC:-$DELTA_MEDIA_ROOT}"
            [ -d "$PACK_SOURCE_ROOT" ] || \
                die "lossless media staging tree missing: $PACK_SOURCE_ROOT"
        fi

        if [ -z "$MEDIA_PACK_TOOL" ] && ! MEDIA_PACK_TOOL="$(find_media_pack_bin)"; then
            echo "    building media-pack (release-dist)"
            if [ -f "$REPO/tools/env.sh" ]; then
                # shellcheck disable=SC1091
                source "$REPO/tools/env.sh" >/dev/null
            fi
            cargo build -q --profile release-dist -p wolf-format --bin media-pack
            MEDIA_PACK_TOOL="$(find_media_pack_bin)" || \
                die "media-pack binary missing after cargo build"
        fi
        mkdir -p "$(dirname "$MEDIA_PAK_SRC")"
        TMP_MEDIA_PAK="$TMP_WORK_DIR/media.pak"
        PACK_ARGS=(
            --root "$(to_native_path "$PACK_SOURCE_ROOT")"
            --manifest "$(to_native_path "$MANIFEST")"
            --output "$(to_native_path "$TMP_MEDIA_PAK")"
            --compression auto
            --zstd-level 9
        )
        for prefix in "${MEDIA_PREFIXES[@]}"; do
            PACK_ARGS+=(--include-prefix "$prefix")
        done
        "$MEDIA_PACK_TOOL" "${PACK_ARGS[@]}"
        [ -s "$TMP_MEDIA_PAK" ] || die "media-pack produced an empty archive: $TMP_MEDIA_PAK"
        mv -f -- "$TMP_MEDIA_PAK" "$MEDIA_PAK_SRC"
        ;;
esac
[ -s "$MEDIA_PAK_SRC" ] || die "media.pak is missing or empty: $MEDIA_PAK_SRC"

# 8. Stage non-media data, embed media.pak, generate staging_manifest.txt & .staging_stamp, and audit.
echo "==> Step 3/5: staging Data into $STAGE_DATA_DIR"
mkdir -p "$ASSETS_DIR"
mkdir "$STAGE_DATA_DIR" || die "Android staging directory already in use"
STAGE_OWNED=1

STAGE_ARGS=(
    "$(to_native_path "$RELEASE_DATA_TOOL")" stage
    --root "$(to_native_path "$DATA_ROOT")"
    --manifest "$(to_native_path "$MANIFEST")"
    --dest "$(to_native_path "$STAGE_DATA_DIR")"
    --system-save "$(to_native_path "$SYSTEM_SAVE")"
)
for prefix in "${MEDIA_PREFIXES[@]}"; do
    STAGE_ARGS+=(--exclude-prefix "$prefix")
done
for font in "${ANDROID_EXCLUDED_FONTS[@]}"; do
    STAGE_ARGS+=(--exclude-prefix "$font")
done
"$PYTHON_BIN" "${STAGE_ARGS[@]}"
verify_retail_system "$STAGE_DATA_DIR/Save/System.sav"

cp -f -- "$MEDIA_PAK_SRC" "$STAGE_DATA_DIR/media.pak"

"$PYTHON_BIN" - \
    "$(to_native_path "$STAGE_DATA_DIR")" \
    "$VERSION" \
    "${ANDROID_EXCLUDED_FONTS[@]}" <<'PY'
import hashlib
import os
import re
import sys
import tempfile
from pathlib import Path

stage_dir = Path(sys.argv[1]).resolve()
version = sys.argv[2]
excluded_fonts = {name.casefold() for name in sys.argv[3:]}

SKIP_MANIFEST_FILES = {"media.pak", "staging_manifest.txt", ".staging_stamp"}
SAVEDATA_RE = re.compile(r"^savedata.*\.sav$", re.IGNORECASE)


def fail(msg: str) -> None:
    print(f"error: {msg}", file=sys.stderr)
    raise SystemExit(1)


def validate_rel(rel: str) -> None:
    if not rel:
        fail("staging manifest path must not be empty")
    if "\x00" in rel or "\\" in rel or ":" in rel or rel.startswith("/"):
        fail(f"invalid staging manifest path: {rel!r}")
    for segment in rel.split("/"):
        if segment in ("", ".", ".."):
            fail(f"invalid staging manifest path segment in: {rel!r}")


media_pak = stage_dir / "media.pak"
if not media_pak.is_file() or media_pak.stat().st_size <= 0:
    fail(f"staged Data/media.pak is missing or empty: {media_pak}")

entries: list[tuple[str, int]] = []
save_entries: list[str] = []

for root, dirnames, filenames in os.walk(stage_dir):
    dirnames.sort()
    for dname in dirnames:
        if Path(root, dname).is_symlink():
            fail(f"staged Data contains symlink directory: {Path(root, dname)}")
    for fname in sorted(filenames):
        full = Path(root, fname)
        if full.is_symlink():
            fail(f"staged Data contains symlink file: {full}")
        rel = full.relative_to(stage_dir).as_posix()
        validate_rel(rel)
        lower_name = fname.casefold()
        if lower_name in excluded_fonts:
            fail(f"excluded desktop font leaked into staged Data: {rel}")
        if SAVEDATA_RE.match(fname) or lower_name.endswith(".prev") or lower_name == "_bg_resume.sav":
            fail(f"dirty save artifact leaked into staged Data: {rel}")
        if rel.split("/", 1)[0].casefold() == "save":
            save_entries.append(rel)
        if rel in SKIP_MANIFEST_FILES:
            continue
        entries.append((rel, full.stat().st_size))

entries.sort(key=lambda item: item[0])
entry_map = dict(entries)
entry_names = [rel for rel, _ in entries]

if "Save/System.sav" not in entry_map or entry_map["Save/System.sav"] <= 0:
    fail("staged Data is missing non-empty Save/System.sav")
if save_entries != ["Save/System.sav"]:
    fail(f"staged Data/Save/ must contain only System.sav, found: {save_entries}")
if "Lolita.ttf" not in entry_names:
    fail("staged Data is missing required font Lolita.ttf")

# Include content in the stamp even when an update preserves names and byte sizes.
payload_hash = hashlib.sha256()
for rel, _ in entries:
    with (stage_dir / rel).open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            payload_hash.update(chunk)
manifest_lines = ["# Generated by tools/package-shell-android.sh\n",
                  f"# staged-sha256 {payload_hash.hexdigest()}\n"]
for rel, size in entries:
    manifest_lines.append(f"{rel}\t{size}\n")
manifest_text = "".join(manifest_lines)
manifest_bytes = manifest_text.encode("utf-8")

manifest_path = stage_dir / "staging_manifest.txt"
tmp_manifest_fd, tmp_manifest_raw = tempfile.mkstemp(
    prefix=".staging_manifest.", suffix=".tmp", dir=stage_dir
)
tmp_manifest = Path(tmp_manifest_raw)
try:
    with os.fdopen(tmp_manifest_fd, "wb") as handle:
        handle.write(manifest_bytes)
    os.chmod(tmp_manifest, 0o644)
    os.replace(tmp_manifest, manifest_path)
except BaseException:
    if tmp_manifest.exists():
        tmp_manifest.unlink()
    raise

media_size = media_pak.stat().st_size
stamp_hash = hashlib.sha256()
stamp_hash.update(manifest_bytes)
stamp_hash.update(b"\nmedia.pak\t")
stamp_hash.update(str(media_size).encode("ascii"))
stamp_hash.update(b"\n")
stamp_value = f"{version}-{stamp_hash.hexdigest()[:12]}"

stamp_path = stage_dir / ".staging_stamp"
tmp_stamp_fd, tmp_stamp_raw = tempfile.mkstemp(
    prefix=".staging_stamp.", suffix=".tmp", dir=stage_dir
)
tmp_stamp = Path(tmp_stamp_raw)
try:
    with os.fdopen(tmp_stamp_fd, "w", encoding="utf-8", newline="\n") as handle:
        handle.write(f"{stamp_value}\n")
    os.chmod(tmp_stamp, 0o644)
    os.replace(tmp_stamp, stamp_path)
except BaseException:
    if tmp_stamp.exists():
        tmp_stamp.unlink()
    raise

print(
    f"generated Data/staging_manifest.txt ({len(entries)} entries) "
    f"and Data/.staging_stamp ({stamp_value}, media.pak={media_size} bytes)"
)
PY

echo "==> auditing staged Data directory with release_audit.py"
"$PYTHON_BIN" "$(to_native_path "$RELEASE_AUDIT_TOOL")" \
    --dist "$(to_native_path "$STAGE_DATA_DIR")" \
    --platform generic

if [ -n "$STAGE_OUT_DIR" ]; then
    echo "==> copying staged Data tree to $STAGE_OUT_DIR/Data"
    stage_snapshot export
fi

if [ "$SKIP_GRADLE" -eq 1 ]; then
    echo "==> Step 4/5: skipping Gradle assembly (--skip-gradle)"
    echo "==> Step 5/5: skipping APK verification and SHA256SUMS.txt (--skip-gradle)"
    if [ -n "$STAGE_OUT_DIR" ]; then
        echo "staged Data snapshot ready: $STAGE_OUT_DIR/Data"
    fi
    exit 0
fi

# 9. Resolve Gradle, Android SDK, signing environment, and assemble APK.
echo "==> Step 4/5: assembling Android APK ($GRADLE_TASK)"
find_gradle || die "Gradle executable not found (checked platforms/android/gradlew, --gradle, GRADLE_BIN, and PATH)"

if find_android_sdk; then
    export ANDROID_HOME="$(to_native_path "$SDK_DIR")"
    export ANDROID_SDK_ROOT="$ANDROID_HOME"
    echo "    Android SDK : $SDK_DIR"
else
    echo "warning: Android SDK not auto-detected; relying on existing environment or local.properties" >&2
fi

resolve_compile_sdk
export IMOUTO_COMPILE_SDK="$COMPILE_SDK"
echo "    compileSdk  : $COMPILE_SDK ($COMPILE_SDK_SOURCE)"
if [ -n "$SDK_DIR" ] && [ ! -d "$SDK_DIR/platforms/android-$COMPILE_SDK" ]; then
    die "Android SDK platform android-$COMPILE_SDK not found under $SDK_DIR/platforms (install android-$COMPILE_SDK or set IMOUTO_COMPILE_SDK)"
fi

if ! resolve_compatible_jdk; then
    die "no compatible JDK (17-24) found for Gradle 8.11.1 (detected JDK=${CURRENT_JAVA_MAJOR:-none}); install JDK 21/17 or set JAVA21_HOME / JAVA_HOME"
fi
if [ -n "$RESOLVED_JAVA_HOME" ]; then
    export JAVA_HOME="$(to_native_path "$RESOLVED_JAVA_HOME")"
    export PATH="$RESOLVED_JAVA_HOME/bin:$PATH"
    echo "    Java        : JDK $RESOLVED_JAVA_MAJOR at $RESOLVED_JAVA_HOME ($RESOLVED_JAVA_SOURCE)"
else
    echo "    Java        : JDK $RESOLVED_JAVA_MAJOR via $RESOLVED_JAVA_SOURCE"
fi

export IMOUTO_VERSION_NAME="$VERSION"
export IMOUTO_VERSION_CODE="$VERSION_CODE"

if [ -n "$KEYSTORE_PATH" ]; then
    export IMOUTO_KEYSTORE_FILE="$(to_native_path "$KEYSTORE_PATH")"
fi
if [ -n "$KEY_ALIAS" ]; then
    export IMOUTO_KEY_ALIAS="$KEY_ALIAS"
fi
if [ -n "$KEYSTORE_PASS" ]; then
    export IMOUTO_KEYSTORE_PASSWORD="$KEYSTORE_PASS"
fi
if [ -n "$KEY_PASS" ]; then
    export IMOUTO_KEY_PASSWORD="$KEY_PASS"
fi

echo "    Gradle      : $GRADLE_CMD $GRADLE_TASK --no-daemon"
(
    cd "$ANDROID_SHELL_DIR"
    "$GRADLE_CMD" "$GRADLE_TASK" --no-daemon
)

APK_CANDIDATE_DIR="$ANDROID_SHELL_DIR/app/build/outputs/apk/release"
BUILT_APK="$APK_CANDIDATE_DIR/app-release.apk"
[ -f "$BUILT_APK" ] && [ ! -L "$BUILT_APK" ] && [ -s "$BUILT_APK" ] || \
    die "signed release APK not found in $APK_CANDIDATE_DIR (check signing credentials)"

echo "==> Step 5/5: verifying APK, writing SHA256SUMS.txt, and auditing $OUT_DIR"
CANDIDATE="$TMP_WORK_DIR/$APK_NAME"
cp -- "$BUILT_APK" "$CANDIDATE"
CANDIDATE_NATIVE="$(to_native_path "$CANDIDATE")"
if ! find_apksigner; then
    die "apksigner not found (checked APKSIGNER, Android SDK build-tools, and PATH); required to verify release APK certificate fingerprint"
fi
echo "    apksigner   : $APKSIGNER_BIN"
verify_release_apk_cert "$CANDIDATE" "$ACTIVE_EXPECTED_CERT_SHA256"
AAPT2_BIN="$(find_build_tool aapt2)" || die "aapt2 not found in SDK build-tools or PATH"
ZIPALIGN_BIN="$(find_build_tool zipalign)" || die "zipalign not found in SDK build-tools or PATH"
"$AAPT2_BIN" dump badging "$CANDIDATE_NATIVE" >"$TMP_WORK_DIR/badging.txt" || die "aapt2 dump badging failed"
"$ZIPALIGN_BIN" -c -P 16 4 "$CANDIDATE_NATIVE" || die "APK zipalign 16 KB check failed (requires build-tools 35+)"
echo "verified APK zipalign -c -P 16 4"
"$PYTHON_BIN" "$(to_native_path "$RELEASE_AUDIT_TOOL")" --dist "$CANDIDATE_NATIVE" --platform android-shell
"$PYTHON_BIN" "$(to_native_path "$REPO/tools/package/android_apk.py")" \
    "$CANDIDATE_NATIVE" "$(to_native_path "$STAGE_DATA_DIR")" \
    "$(to_native_path "$TMP_WORK_DIR/badging.txt")" "$VERSION" "$VERSION_CODE"
verify_retail_system "$STAGE_DATA_DIR/Save/System.sav"

mkdir -p "$OUT_DIR"
cp -f -- "$CANDIDATE" "$APK_PATH"
[ -s "$APK_PATH" ] || die "failed to copy APK to: $APK_PATH"

"$PYTHON_BIN" - \
    "$(to_native_path "$SUMS_PATH")" \
    "$(to_native_path "$APK_PATH")" <<'PY'
import hashlib
import os
import sys
import tempfile
from pathlib import Path

sums_path = Path(sys.argv[1]).resolve()
apk_path = Path(sys.argv[2]).resolve()

digest = hashlib.sha256()
with apk_path.open("rb") as handle:
    for chunk in iter(lambda: handle.read(1024 * 1024), b""):
        digest.update(chunk)

line = f"{digest.hexdigest()}  {apk_path.name}\n"
tmp_sums_fd, tmp_sums_raw = tempfile.mkstemp(
    prefix=".SHA256SUMS.", suffix=".tmp", dir=sums_path.parent
)
tmp_sums = Path(tmp_sums_raw)
try:
    with os.fdopen(tmp_sums_fd, "w", encoding="utf-8", newline="\n") as handle:
        handle.write(line)
    os.chmod(tmp_sums, 0o644)
    os.replace(tmp_sums, sums_path)
except BaseException:
    if tmp_sums.exists():
        tmp_sums.unlink()
    raise
print(f"sha256: {line.strip()}")
PY

"$PYTHON_BIN" "$(to_native_path "$RELEASE_AUDIT_TOOL")" \
    --dist "$(to_native_path "$OUT_DIR")" \
    --platform android-shell

echo "==> Android shell APK package ready"
echo "    apk  : $APK_PATH"
echo "    sums : $SUMS_PATH"
