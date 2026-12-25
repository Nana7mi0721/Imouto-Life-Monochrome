extends SceneTree

## Headless regression for the dialogue-history overlay.
##
##   godot --headless --path godot --script res://tests/backlog_overlay.gd
##
## No game data is read: the overlay is exercised with a fallback face and
## synthetic events.  Drawing itself is covered by the normal smoke run.

var OverlayScript := preload("res://scripts/BacklogOverlay.gd")
var TextScript := preload("res://scripts/WolfText.gd")


func _init() -> void:
	var failures := 0
	var font := _test_font()
	if font == null:
		push_error("backlog_overlay: no fallback font")
		quit(1)
		return

	failures += _check(
		TextScript.measure_height("短句", font, 19.0, 780.0, false, true) > 0.0,
		"measure_height returns a positive height"
	)
	failures += _check(
		TextScript.measure_height("短句", font, 19.0, 780.0, false, false) > 0.0,
		"measure_height supports unwrapped rows"
	)
	var long_text := "这是一段用于检查自动换行高度的长文本。".repeat(12)
	failures += _check(
		TextScript.measure_height(long_text, font, 19.0, 780.0, false, true)
			> TextScript.line_pitch(19.0),
		"long text measures more than one line"
	)

	var overlay = OverlayScript.new()
	overlay.setup(font, font)
	overlay.mobile = false

	var lines: Array = []
	for index in range(40):
		lines.append("第 %02d 条：%s" % [index + 1, "回声在走廊尽头慢慢散开。".repeat(4)])
	overlay.open(lines)
	failures += _check(overlay.is_open(), "open marks the overlay visible")
	failures += _check(overlay.entry_count() == 40, "all entries are retained")
	failures += _check(overlay.content_height() > 404.0, "content exceeds the viewport")
	failures += _check(overlay.max_scroll() > 0.0, "scroll range is positive")
	failures += _check(
		is_equal_approx(overlay.scroll_offset(), overlay.max_scroll()),
		"open starts at the newest line"
	)

	var wheel_up := _wheel(MOUSE_BUTTON_WHEEL_UP)
	failures += _check(
		overlay.handle_event(wheel_up, Vector2(500.0, 300.0)),
		"wheel event is consumed"
	)
	for _step in range(40):
		overlay.tick(1.0 / 60.0)
	failures += _check(
		overlay.scroll_offset() < overlay.max_scroll() - 1.0,
		"wheel up scrolls toward the past"
	)

	var wheel_down := _wheel(MOUSE_BUTTON_WHEEL_DOWN)
	overlay.open(lines)
	overlay.handle_event(wheel_down, Vector2(500.0, 300.0))
	overlay.handle_event(wheel_down, Vector2(500.0, 300.0))
	failures += _check(not overlay.is_open(), "two wheel-down notches at the end close")

	overlay.open(lines)
	failures += _check(
		overlay.handle_event(_key(KEY_ESCAPE), Vector2.ZERO),
		"Escape is consumed"
	)
	failures += _check(not overlay.is_open(), "Escape closes")

	overlay.open(lines)
	overlay.handle_event(_left_click(true), Vector2(16.0, 16.0))
	failures += _check(not overlay.is_open(), "a click outside the panel closes")

	overlay.open(lines)
	overlay.handle_event(_touch(0, true), Vector2(890.0, 64.0))
	overlay.handle_event(_touch(0, false), Vector2(890.0, 64.0))
	failures += _check(not overlay.is_open(), "the close button accepts a touch tap")

	# Two fresh fingers tapping inside the panel close the overlay.
	overlay.open(lines)
	overlay.handle_event(_touch(0, true), Vector2(400.0, 300.0))
	overlay.handle_event(_touch(1, true), Vector2(520.0, 300.0))
	overlay.handle_event(_touch(0, false), Vector2(400.0, 300.0))
	overlay.handle_event(_touch(1, false), Vector2(520.0, 300.0))
	failures += _check(not overlay.is_open(), "a fresh two-finger tap closes the overlay")

	# An orphaned touch older than TOUCH_ORPHAN_TIMEOUT_MS is pruned so a later
	# single-finger tap inside the panel does not falsely trigger two-finger close.
	overlay.open(lines)
	overlay.handle_event(_touch(0, true), Vector2(400.0, 300.0))
	overlay._touch_point_times[0] = (
		Time.get_ticks_msec() - (OverlayScript.TOUCH_ORPHAN_TIMEOUT_MS + 1000)
	)
	overlay.handle_event(_touch(1, true), Vector2(520.0, 300.0))
	overlay.handle_event(_touch(1, false), Vector2(520.0, 300.0))
	failures += _check(
		overlay.is_open(),
		"an orphaned touch older than TOUCH_ORPHAN_TIMEOUT_MS does not trigger two-finger close"
	)
	failures += _check(
		overlay._touch_points.is_empty() and overlay._touch_point_times.is_empty(),
		"touch dictionaries are empty after pruning orphan and releasing single tap"
	)

	# Selective pruning drops only timed-out touches and keeps active ones.
	overlay.handle_event(_touch(0, true), Vector2(400.0, 300.0))
	overlay.handle_event(_touch(1, true), Vector2(520.0, 300.0))
	var now_ms := Time.get_ticks_msec()
	overlay._touch_point_times[0] = now_ms - (OverlayScript.TOUCH_ORPHAN_TIMEOUT_MS + 1000)
	overlay._touch_point_times[1] = now_ms
	overlay._prune_orphan_touches(now_ms)
	failures += _check(
		not overlay._touch_points.has(0)
			and not overlay._touch_point_times.has(0)
			and overlay._touch_points.has(1)
			and overlay._touch_point_times.has(1),
		"selective orphan pruning removes only timed-out fingers"
	)
	overlay.reset_input()
	failures += _check(
		overlay._touch_point_times.is_empty(),
		"reset_input clears _touch_point_times"
	)

	overlay.open(lines)
	failures += _check(
		overlay.handle_event(_key(KEY_L), Vector2.ZERO),
		"L is consumed while open"
	)
	failures += _check(not overlay.is_open(), "L closes")

	overlay.open([])
	failures += _check(overlay.entry_count() == 0, "empty transcript stays empty")
	failures += _check(overlay.max_scroll() == 0.0, "empty transcript has no scroll range")
	overlay.tick(1.0 / 60.0)
	overlay.close()
	failures += _check(not overlay.is_open(), "empty overlay closes cleanly")

	var many: Array = []
	for index in range(250):
		many.append("line %d" % index)
	overlay.open(many)
	failures += _check(overlay.entry_count() == 200, "the newest 200 entries are retained")
	failures += _check(
		TextScript.measure_height("", font, 19.0, 780.0, false, true) == 0.0,
		"empty text measures zero"
	)
	overlay.close()

	overlay.free()
	print("backlog_overlay: failures=", failures)
	quit(0 if failures == 0 else 1)


func _test_font() -> Font:
	var font: Font = ThemeDB.fallback_font
	if font != null:
		return font
	var system := SystemFont.new()
	system.font_names = PackedStringArray(["sans-serif"])
	system.allow_system_fallback = true
	return system


func _wheel(button: int) -> InputEventMouseButton:
	var event := InputEventMouseButton.new()
	event.button_index = button
	event.pressed = true
	event.factor = 1.0
	return event


func _left_click(pressed: bool) -> InputEventMouseButton:
	var event := InputEventMouseButton.new()
	event.button_index = MOUSE_BUTTON_LEFT
	event.pressed = pressed
	return event


func _touch(index: int, pressed: bool) -> InputEventScreenTouch:
	var event := InputEventScreenTouch.new()
	event.index = index
	event.pressed = pressed
	return event


func _key(code: int) -> InputEventKey:
	var event := InputEventKey.new()
	event.keycode = code
	event.physical_keycode = code
	event.pressed = true
	return event


func _check(condition: bool, what: String) -> int:
	if condition:
		return 0
	push_error("backlog_overlay: " + what)
	return 1
