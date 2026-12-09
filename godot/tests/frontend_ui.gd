extends SceneTree

## Headless unit checks for the front-end overlay stack.
##
##   godot --headless --path godot --script res://tests/frontend_ui.gd
##
## These layers are pure front end, so the checks do not need game data. The
## full smoke run exercises the same scripts inside the real scene.

const GameViewScript := preload("res://scripts/GameView.gd")
const QuickDockScript := preload("res://scripts/QuickDock.gd")
const QuickSettingsScript := preload("res://scripts/QuickSettingsPanel.gd")
const TouchFeedbackScript := preload("res://scripts/TouchFeedback.gd")
const DisplayFilterScript := preload("res://scripts/DisplayFilterLayer.gd")

var _failures := 0


func _init() -> void:
	_check_quick_dock()
	_check_quick_settings()
	_check_touch_feedback()
	_check_display_filter()
	_check_hidden_sprite_filter()
	print("frontend_ui: failures=", _failures)
	quit(0 if _failures == 0 else 1)


func _check_quick_dock() -> void:
	var dock = QuickDockScript.new()
	dock.call("setup", null, null, true)
	dock.call("set_safe_insets", 12.0, 10.0, 12.0, 10.0)
	var plain_touch := Vector2(400.0, 300.0)
	_expect(
		dock.call("handle_event", _touch(plain_touch, true), plain_touch) == "",
		"touch outside the dock falls through"
	)
	var tab := Vector2(986.0, 26.0)
	_expect(dock.call("handle_event", _mouse(tab), tab) == "consume", "dock tab expands")
	_expect(bool(dock.call("is_expanded")), "dock is expanded after the tab click")
	var history := Vector2(660.0, 30.0)
	_expect(dock.call("handle_event", _mouse(history), history) == "history", "history button")
	dock.call("set_modes", true, true)
	dock.call("tick", 0.2)
	dock.call("tick", 7.0)
	_expect(not bool(dock.call("is_expanded")), "dock auto-collapses")
	dock.free()


func _check_quick_settings() -> void:
	var panel = QuickSettingsScript.new()
	panel.call("setup", null, null, true)
	panel.call("open")
	var filter_second := Vector2(560.0, 200.0)
	var result: Dictionary = panel.call(
		"handle_event",
		_mouse(filter_second),
		filter_second
	)
	_expect(str(result.get("changed", "")) == "filter", "filter row reports a change")
	_expect(int(result.get("value", -1)) == 1, "filter row selects warm paper")
	var auto_right := Vector2(760.0, 300.0)
	var auto_result: Dictionary = panel.call(
		"handle_event",
		_mouse(auto_right),
		auto_right
	)
	_expect(str(auto_result.get("changed", "")) == "auto_save", "auto-save row changes")
	_expect(int(auto_result.get("value", -1)) == 2, "auto-save slot steps up")
	var escape := InputEventKey.new()
	escape.physical_keycode = KEY_ESCAPE
	escape.keycode = KEY_ESCAPE
	escape.pressed = true
	panel.call("handle_event", escape, Vector2.ZERO)
	_expect(not bool(panel.call("is_open")), "Escape closes the settings panel")
	panel.free()


func _check_touch_feedback() -> void:
	var feedback = TouchFeedbackScript.new()
	feedback.call("setup", true)
	feedback.call("set_safe_insets", 12.0, 10.0, 12.0, 10.0)
	feedback.call("add_ripple", Vector2(400.0, 300.0))
	feedback.call("add_ripple", Vector2(420.0, 300.0))
	feedback.call("add_ripple", Vector2(440.0, 300.0))
	feedback.call("add_ripple", Vector2(460.0, 300.0))
	feedback.call("tick", 0.05)
	feedback.call("set_skip_badge", true)
	feedback.call("show_hide_hint")
	feedback.call("tick", 1.5)
	_expect(true, "feedback layer tolerates four ripples and a timeout")
	feedback.free()


func _check_display_filter() -> void:
	var layer = DisplayFilterScript.new()
	layer.call("setup", "res://shaders/display_filter.gdshader")
	layer.call("set_filter_mode", 1)
	_expect(bool(layer.get("visible")), "warm-paper filter is visible")
	layer.call("set_filter_mode", 0)
	_expect(not bool(layer.get("visible")), "original filter is hidden")
	layer.free()


func _check_hidden_sprite_filter() -> void:
	var view: Control = GameViewScript.new()
	var sprites := [
		{"number": -20000},
		{"number": 19500},
		{"number": 36013},
		{"number": -100000},
		{"number": 123},
	]
	var kept: Array = view.call("_filter_hidden_sprites", sprites)
	_expect(kept.size() == 2, "hide-ui keeps scenery and ordinary sprites")
	_expect(int(kept[0].get("number", 0)) == -20000, "scenery survives hide-ui")
	_expect(int(kept[1].get("number", 0)) == 123, "normal picture survives hide-ui")
	view.set("_skip_mode", true)
	var keys: PackedInt32Array = view.call("_raw_key_codes")
	_expect(keys.has(117), "skip mode holds the WOLF Ctrl key")
	view.free()


func _mouse(at: Vector2) -> InputEventMouseButton:
	var event := InputEventMouseButton.new()
	event.button_index = MOUSE_BUTTON_LEFT
	event.pressed = true
	event.position = at
	return event


func _touch(at: Vector2, pressed: bool) -> InputEventScreenTouch:
	var event := InputEventScreenTouch.new()
	event.index = 0
	event.pressed = pressed
	event.position = at
	return event


func _expect(condition: bool, what: String) -> void:
	if condition:
		return
	_failures += 1
	push_error("frontend_ui: " + what)
