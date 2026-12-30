#!/usr/bin/env bash
set -euo pipefail

usage() {
    printf '%s\n' \
        'Usage: tools/build-shell-ohos.sh [--check-only] [--dry-run]' \
        '       tools/build-shell-ohos.sh -h | --help' \
        '  --check-only   Offline development probe for aarch64-unknown-linux-ohos (default).' \
        '  --dry-run      Print the plan without running tools or writing files.' \
        '  Exit 0 for clean checks, 1 for blockers or incomplete evidence, 2 for bad options.' \
        '  Checks use local Rust, DEVECO_HOME, DEVECO_SDK_HOME or OHOS_SDK_HOME and PATH.' \
        '  No installation, build, signing, device access or HAP output.'
}

dry_run=0
show_help=0
for arg in "$@"; do
    case "$arg" in
        --check-only) ;;
        --dry-run) dry_run=1 ;;
        -h|--help) show_help=1 ;;
        *) printf '%s\n' 'error: unsupported option' >&2; usage >&2; exit 2 ;;
    esac
done

if (( show_help )); then
    usage
    exit 0
fi

if (( dry_run )); then
    printf '%s\n' \
        'OHOS dry-run (check only)' \
        'rustc --print target-list' \
        'rustc --target aarch64-unknown-linux-ohos --print cfg' \
        'rustc --target aarch64-unknown-linux-ohos --print target-libdir (check libstd)' \
        'Locate DevEco Studio, SDK, native headers, hvigor and hdc locally.' \
        'cargo tree --offline --frozen --target aarch64-unknown-linux-ohos -p wolf-shell --edges normal --prefix none' \
        'No tools executed. No build or HAP output.'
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
exec "$PYTHON_BIN" -I -B -X utf8 "$tools_dir/../harmony-shell/probe.py"
