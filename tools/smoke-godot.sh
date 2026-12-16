#!/usr/bin/env bash
# Headless Godot checks: build the extension, import the project, then
#   1. start the title menu and assert it produced pictures;
#   2. check the Godot -> WOLF key table and key-bit rules (no game data);
#   3. check the mouse press/wheel latch (no game data);
#   4. navigate the title with wheel notches through WolfGame;
#   5. drive wheel + arrow through the real GameView scene script;
#   6. load the retail SaveData01.sav and assert the resumed map draws;
#   7. walk the real title -> load screen -> slot 3 -> bedroom path;
#   8. new-game save -> fresh-session load round trip.
#   9. the front-end save-slot confirmation (click a used slot, cancel, load).
#  10. the P0 black-cover/scenery and night-UI interaction regressions.
#  11. the F4/F8/F5/W/F11 presentation hotkey dispatch and sizing cycle.
#  12. the MCP audit probe (VM snapshot, text checks, stall/flicker detectors).
#  13. the MCP coverage driver (safe title planning, report and no save writes).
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
