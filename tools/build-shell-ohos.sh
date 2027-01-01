#!/usr/bin/env bash
set -euo pipefail

usage() {
    printf '%s\n' \
        'Usage: tools/build-shell-ohos.sh [--check-only] [--dry-run]' \
        '       tools/build-shell-ohos.sh --build-unsigned-hap [--profile debug|release|release-dist] [--game-data <path>] [--media-pak <file>] [--no-media-pak] [--keep-extra-fonts] [--allow-empty-data] [--keep-staged-rawfile] [--dry-run]' \
        '       tools/build-shell-ohos.sh -h | --help' \
        '  --check-only          Offline development probe for aarch64-unknown-linux-ohos (default).' \
        '  --build-unsigned-hap  Build libwolf_shell.so and package entry-default-unsigned.hap.' \
        '  --profile <p>         Rust profile for --build-unsigned-hap (debug, release, or release-dist; default release; release-dist maps to hvigor buildMode=release).' \
        '  --game-data <path>    Stage read-only game data directory into HAP rawfile/wolf_data/.' \
        '  --media-pak <file>    Embed pruned media.pak (default: work/out/android/media.pak when present).' \
        '  --no-media-pak        Stage loose media files instead of pruned media.pak.' \
        '  --keep-extra-fonts    Keep secondary bundled Japanese fonts instead of matching Android/iOS.' \
        '  --allow-empty-data    Allow building an empty-shell HAP when no game data is found.' \
        '  --keep-staged-rawfile Keep rawfile/wolf_data/ after packaging.' \
        '  --dry-run             Print the plan without running tools or writing files.' \
        '  Exit 0 for clean checks/build, 1 for blockers or failures, 2 for bad options.' \
        '  Checks use local Rust, DEVECO_HOME, DEVECO_SDK_HOME or OHOS_SDK_HOME and PATH.' \
        '  No installation, signing or device access.'
}

dry_run=0
show_help=0
build_hap=0
profile="release"
game_data=""
media_pak=""
no_media_pak=0
keep_extra_fonts=0
allow_empty_data=0
keep_staged_rawfile=0
expect_profile=0
expect_game_data=0
expect_media_pak=0

for arg in "$@"; do
    if (( expect_profile )); then
        case "$arg" in
            debug|release|release-dist) profile="$arg" ;;
            *) printf '%s\n' 'error: --profile expects debug, release, or release-dist' >&2; usage >&2; exit 2 ;;
        esac
        expect_profile=0
        continue
    fi
    if (( expect_game_data )); then
        if [[ -z "$arg" ]]; then
            printf '%s\n' 'error: --game-data expects a non-empty path' >&2
            usage >&2
            exit 2
        fi
        game_data="$arg"
        expect_game_data=0
        continue
    fi
    if (( expect_media_pak )); then
        if [[ -z "$arg" ]]; then
            printf '%s\n' 'error: --media-pak expects a non-empty path' >&2
            usage >&2
            exit 2
        fi
        media_pak="$arg"
        expect_media_pak=0
        continue
    fi
    case "$arg" in
        --check-only) ;;
        --build-unsigned-hap) build_hap=1 ;;
        --profile) expect_profile=1 ;;
        --profile=debug) profile="debug" ;;
        --profile=release) profile="release" ;;
        --profile=release-dist) profile="release-dist" ;;
        --game-data) expect_game_data=1 ;;
        --game-data=*)
            game_data="${arg#--game-data=}"
            if [[ -z "$game_data" ]]; then
                printf '%s\n' 'error: --game-data expects a non-empty path' >&2
                usage >&2
                exit 2
            fi
            ;;
        --media-pak) expect_media_pak=1 ;;
        --media-pak=*)
            media_pak="${arg#--media-pak=}"
            if [[ -z "$media_pak" ]]; then
                printf '%s\n' 'error: --media-pak expects a non-empty path' >&2
                usage >&2
                exit 2
            fi
            ;;
        --no-media-pak) no_media_pak=1 ;;
        --keep-extra-fonts) keep_extra_fonts=1 ;;
        --allow-empty-data) allow_empty_data=1 ;;
        --keep-staged-rawfile) keep_staged_rawfile=1 ;;
        --dry-run) dry_run=1 ;;
        -h|--help) show_help=1 ;;
        *) printf '%s\n' 'error: unsupported option' >&2; usage >&2; exit 2 ;;
    esac
done

if (( expect_profile )); then
    printf '%s\n' 'error: missing value for --profile' >&2
    usage >&2
    exit 2
fi

if (( expect_game_data )); then
    printf '%s\n' 'error: missing value for --game-data' >&2
    usage >&2
    exit 2
fi

if (( expect_media_pak )); then
    printf '%s\n' 'error: missing value for --media-pak' >&2
    usage >&2
    exit 2
fi

if (( show_help )); then
    usage
    exit 0
fi

if (( dry_run )); then
    if (( build_hap )); then
        hvigor_mode="$profile"
        cargo_profile_flag=""
        if [[ "$profile" == "release-dist" ]]; then
            hvigor_mode="release"
            cargo_profile_flag=" --profile release-dist"
        elif [[ "$profile" == "release" ]]; then
            cargo_profile_flag=" --release"
        fi
        printf '%s\n' \
            "OHOS dry-run (build unsigned HAP, profile=$profile)" \
            'Run offline probe (platforms/harmony/probe.py).' \
            'Stage game data (if provided or work/Data exists) -> platforms/harmony/entry/src/main/resources/rawfile/wolf_data/' \
            "cargo build --offline --frozen --target aarch64-unknown-linux-ohos -p wolf-shell --lib${cargo_profile_flag} (profile=$profile)" \
            'Copy libwolf_shell.so -> platforms/harmony/entry/libs/arm64-v8a/libwolf_shell.so' \
            "hvigorw assembleHap --mode module -p product=default -p buildMode=$hvigor_mode --no-daemon" \
            'Print unsigned HAP path and SHA-256; verify work/Data/Save/System.sav unchanged.' \
            'No tools executed. No build or HAP output.'
    else
        printf '%s\n' \
            'OHOS dry-run (check only)' \
            'rustc --print target-list' \
            'rustc --target aarch64-unknown-linux-ohos --print cfg' \
            'rustc --target aarch64-unknown-linux-ohos --print target-libdir (check libstd)' \
            'Locate DevEco Studio, SDK, native headers, hvigor and hdc locally.' \
            'cargo tree --offline --frozen --target aarch64-unknown-linux-ohos -p wolf-shell --edges normal --prefix none' \
            'No tools executed. No build or HAP output.'
    fi
    exit 0
fi

script=${BASH_SOURCE[0]//\\//}
tools_dir=${script%/*}
[[ "$tools_dir" != "$script" ]] || tools_dir=.
if [[ -z ${PYTHON_BIN:-} ]]; then
    if command -v python >/dev/null 2>&1; then PYTHON_BIN=python; else PYTHON_BIN=python3; fi
fi
if ! command -v "$PYTHON_BIN" >/dev/null 2>&1; then
    printf '%s\n' 'BLOCKED Python interpreter unavailable' >&2
    exit 1
fi

if (( build_hap )); then
    py_args=(--profile "$profile")
    if [[ -n "$game_data" ]]; then
        py_args+=(--game-data "$game_data")
    fi
    if [[ -n "$media_pak" ]]; then
        py_args+=(--media-pak "$media_pak")
    fi
    if (( no_media_pak )); then
        py_args+=(--no-media-pak)
    fi
    if (( keep_extra_fonts )); then
        py_args+=(--keep-extra-fonts)
    fi
    if (( allow_empty_data )); then
        py_args+=(--allow-empty-data)
    fi
    if (( keep_staged_rawfile )); then
        py_args+=(--keep-staged-rawfile)
    fi
    exec "$PYTHON_BIN" -I -B -X utf8 "$tools_dir/../platforms/harmony/build_unsigned_hap.py" "${py_args[@]}"
fi

exec "$PYTHON_BIN" -I -B -X utf8 "$tools_dir/../platforms/harmony/probe.py"
