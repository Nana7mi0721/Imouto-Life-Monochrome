#!/usr/bin/env bash
# Headless Godot checks (27 scripts): build the extension, import the project, then
#   1. start the title menu and assert it produced pictures (`smoke.gd`, P0 baseline);
#   2. verify P0 black-cover/scenery and night-UI interaction regressions (`verify_p0_fixes.gd`, `verify_ui_and_interaction_fixes.gd`);
#   3. verify mouse title navigation, WOLF key table, and mouse latch (`mouse_title.gd`, `key_map.gd`, `mouse_latch.gd`);
#   4. verify display hotkeys, QuickSettings/SafeInsets UI, and backlog overlay (`display_hotkeys.gd`, `frontend_ui.gd`, `backlog_overlay.gd`);
#   5. verify Android staging/touch/trigger/B-button dedupe, fatal startup/F11/window memory, CrashFlightRecorder sanitization, and text baseline metrics (`android_staging_async.gd`, `android_touch.gd`, `startup_error_and_f11.gd`, `crash_flight_recorder.gd`, `text_probe.gd -- --mode=check`);
#   6. verify front-end hardening: delayed SE queue, six-button navigation, picker tick freeze, and diagnostics read-only (`frontend_hardening.gd`);
#   7. verify title wheel and GameView title wheel (`title_wheel.gd`, `gameview_title_wheel.gd`);
#   8. when `SaveData01.sav` exists: verify save load, return button, load menu, save slot modal, frontend integration, and touch routing (`load_save.gd`, `save_return_button.gd`, `load_menu.gd`, `save_slot_modal.gd`, `frontend_integration.gd`, `frontend_touch_routing.gd`);
#   9. verify save roundtrip, ZIP/sav transfer hardening, and MCP audit probe/driver (`save_roundtrip.gd`, `save_transfer.gd`, `audit_probe_smoke.gd`, `audit_driver_smoke.gd`).
set -euo pipefail

cd "$(dirname "$0")/.."
source tools/env.sh >/dev/null 2>&1

REPO="$PWD"
GODOT="${GODOT_BIN:-}"
if [ -z "$GODOT" ] || [ ! -x "$GODOT" ]; then
    GODOT="$(command -v godot 2>/dev/null || command -v Godot 2>/dev/null || true)"
fi
if [ -z "$GODOT" ] || [ ! -x "$GODOT" ]; then
    for candidate in \
        "$REPO/../Godot_v4.7.2-stable/Godot_v4.7.2-stable_win64.exe" \
        "$REPO/../../tools/Godot_v4.7.2-stable/Godot_v4.7.2-stable_win64.exe" \
        "$REPO/../../Godot_v4.7.2-stable/Godot_v4.7.2-stable_win64.exe"
    do
        if [ -x "$candidate" ]; then
            GODOT="$candidate"
            break
        fi
    done
fi
if [ -z "$GODOT" ] || [ ! -x "$GODOT" ]; then
    echo "error: Godot 4.7.2 was not found." >&2
    echo "       Set GODOT_BIN or add the editor executable to PATH." >&2
    exit 2
fi
DATA_ROOT="${WOLF_DATA_ROOT:-$PWD/work/Data}"
PYTHON_BIN="${PYTHON_BIN:-${PYTHON:-}}"
if [ -z "$PYTHON_BIN" ]; then
    PYTHON_BIN="$(command -v python3 2>/dev/null || command -v python 2>/dev/null || true)"
fi
[ -n "$PYTHON_BIN" ] || {
    echo "error: Python 3 was not found; set PYTHON_BIN." >&2
    exit 2
}

to_win_path() {
    if command -v cygpath >/dev/null 2>&1; then
        cygpath -w "$1"
    else
        printf '%s\n' "$1"
    fi
}

bash tools/build-godot.sh
if [ ! -f godot/.godot/extension_list.cfg ]; then
    "$PYTHON_BIN" tools/run_godot_headless.py \
        --godot "$(to_win_path "$GODOT")" \
        --project "$(to_win_path "$REPO/godot")" \
        --mode import \
        --expect-file "$(to_win_path "$REPO/godot/.godot/extension_list.cfg")"
fi

"$GODOT" --headless --path godot --script res://tests/smoke.gd -- \
    --data-root="$DATA_ROOT"

"$GODOT" --headless --path godot --script res://tests/verify_p0_fixes.gd -- \
    --data-root="$DATA_ROOT"

"$GODOT" --headless --path godot --script res://tests/verify_ui_and_interaction_fixes.gd -- \
    --data-root="$DATA_ROOT"

"$GODOT" --headless --path godot --script res://tests/mouse_title.gd -- \
    --data-root="$DATA_ROOT"

"$GODOT" --headless --path godot --script res://tests/key_map.gd

"$GODOT" --headless --path godot --script res://tests/mouse_latch.gd

"$GODOT" --headless --path godot --script res://tests/display_hotkeys.gd

"$GODOT" --headless --path godot --script res://tests/frontend_ui.gd

"$GODOT" --headless --path godot --script res://tests/backlog_overlay.gd

"$GODOT" --headless --path godot --script res://tests/android_staging_async.gd

"$GODOT" --headless --path godot --script res://tests/android_touch.gd

"$GODOT" --headless --path godot --script res://tests/startup_error_and_f11.gd

"$GODOT" --headless --path godot --script res://tests/crash_flight_recorder.gd

"$GODOT" --headless --path godot --script res://tests/text_probe.gd -- --mode=check

"$GODOT" --headless --path godot --script res://tests/frontend_hardening.gd -- \
    --data-root="$DATA_ROOT"

"$GODOT" --headless --path godot --script res://tests/title_wheel.gd -- \
    --data-root="$DATA_ROOT"

"$GODOT" --headless --path godot --script res://tests/gameview_title_wheel.gd -- \
    --data-root="$DATA_ROOT"

SAVE="$DATA_ROOT/Save/SaveData01.sav"
if [ -f "$SAVE" ]; then
    "$GODOT" --headless --path godot --script res://tests/load_save.gd -- \
        --data-root="$DATA_ROOT" --save="$SAVE"

    "$GODOT" --headless --path godot --script res://tests/save_return_button.gd -- \
        --data-root="$DATA_ROOT" --load-save="$SAVE"

    "$GODOT" --headless --path godot --script res://tests/load_menu.gd -- \
        --data-root="$DATA_ROOT"

    "$GODOT" --headless --path godot --script res://tests/save_slot_modal.gd -- \
        --data-root="$DATA_ROOT"

    "$GODOT" --headless --path godot --script res://tests/frontend_integration.gd -- \
        --data-root="$DATA_ROOT" --load-save="$SAVE"

    "$GODOT" --headless --path godot --script res://tests/frontend_touch_routing.gd -- \
        --data-root="$DATA_ROOT" --load-save="$SAVE"
else
    echo "skip: no $SAVE"
fi

"$GODOT" --headless --path godot --script res://tests/save_roundtrip.gd -- \
    --data-root="$DATA_ROOT" --save-path="$PWD/work/out/godot_roundtrip.sav"

"$GODOT" --headless --path godot --script res://tests/save_transfer.gd -- \
    --root="$PWD/work/out/save_transfer_test" --data-root="$DATA_ROOT"

"$GODOT" --headless --path godot --script res://tests/audit_probe_smoke.gd -- \
    --data-root="$DATA_ROOT"

"$GODOT" --headless --path godot --script res://tests/audit_driver_smoke.gd -- \
    --data-root="$DATA_ROOT" \
    --report-path="$PWD/work/out/audit_driver_smoke.json"
