#!/usr/bin/env bash
set -euo pipefail

script=${BASH_SOURCE[0]//\\//}
tools_dir=${script%/*}
[[ "$tools_dir" != "$script" ]] || tools_dir=.
if [[ -z ${PYTHON_BIN:-} ]]; then
    if command -v python >/dev/null 2>&1; then PYTHON_BIN=python; else PYTHON_BIN=python3; fi
fi
exec "$PYTHON_BIN" -B -X utf8 "$tools_dir/package/linux_bundle.py" package "$@"
