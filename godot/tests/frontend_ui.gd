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


class TranscriptSource:
	var lines: Array[String] = []

	func transcript() -> Array:
		return lines.duplicate()


class RuntimeStateSource:
	var title := false
	var save_ui := false
	var submenu := false

	func at_title() -> bool:
		return title

	func save_ui_active() -> bool:
		return save_ui

	func in_submenu() -> bool:
		return submenu


var _failures := 0


func _init() -> void:
	_check_quick_dock()
	_check_quick_settings()
	_check_touch_feedback()
	_check_backlog_mirror()
	_check_hide_ui_release_guard()
	_check_quick_settings_exclusion()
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
	dock.call("set_modes", false, false)
	dock.call("set_mode", 1)
	dock.call("tick", 0.2)
	_expect(
		dock.call("handle_event", _mouse(tab), tab) == "",
		"hidden dock ignores its invisible tab"
	)
	_expect(not bool(dock.call("is_expanded")), "hidden dock stays collapsed")
	dock.call("set_mode", 0)
	dock.call("tick", 0.2)
	_expect(
		dock.call("handle_event", _touch(tab, true), tab) == "consume",
		"dock tab touch expands"
	)
	_expect(
		dock.call("handle_event", _touch(tab, false), tab) == "consume",
		"dock tab release is consumed"
	)
	var history_press: String = dock.call(
		"handle_event",
		_touch(history, true),
		history
	)
	var history_release: String = dock.call(
		"handle_event",
		_touch(history, false),
		history
	)
	_expect(history_press == "history", "expanded history press selects")
	_expect(history_release == "consume", "expanded history release is consumed")
	dock.call("set_mode", 1)
	_expect(not bool(dock.call("is_expanded")), "hiding the dock collapses it")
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
	_expect(
		not bool(panel.call("_segment_label_outline", true)),
		"active segment disables its outline"
	)
	_expect(
		bool(panel.call("_segment_label_outline", false)),
		"inactive segment keeps its outline"
	)
	_expect(
		bool(QuickSettingsScript.CLOSE_LABEL_CENTRED),
		"close label is centred"
	)
	panel.call("open")
	var close_point := Vector2(744.0, 154.0)
	var motion := InputEventMouseMotion.new()
	motion.position = close_point
	panel.call("handle_event", motion, close_point)
	_expect(bool(panel.get("_hover_close")), "close button tracks hover")
	var right_click := _mouse_button(close_point, MOUSE_BUTTON_RIGHT)
	panel.call("handle_event", right_click, close_point)
	_expect(not bool(panel.call("is_open")), "right click closes the settings panel")
	panel.call("open")
	var touch_0 := Vector2(420.0, 260.0)
	var touch_1 := Vector2(560.0, 300.0)
	panel.call("handle_event", _touch(touch_0, true, 0), touch_0)
	panel.call("handle_event", _touch(touch_1, true, 1), touch_1)
	panel.call("handle_event", _touch(touch_0, false, 0), touch_0)
	panel.call("handle_event", _touch(touch_1, false, 1), touch_1)
	_expect(not bool(panel.call("is_open")), "two-finger tap closes the settings panel")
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
	var desktop = TouchFeedbackScript.new()
	desktop.call("setup", false)
	desktop.call("set_safe_insets", 12.0, 10.0, 12.0, 10.0)
	desktop.call("show_hide_hint")
	desktop.call("tick", 0.5)
	_expect(
		bool(desktop.get("_hide_hint_active")),
		"desktop hide-ui hint keeps counting down"
	)
	desktop.call("tick", 0.8)
	_expect(
		not bool(desktop.get("_hide_hint_active")),
		"desktop hide-ui hint expires"
	)
	desktop.free()


func _check_backlog_mirror() -> void:
	var view: Control = GameViewScript.new()
	var source := TranscriptSource.new()
	view.set("wolf", source)
	source.lines = ["第一句", "……"]
	view.call("_refresh_backlog_mirror")
	var mirror: Array = view.get("_backlog_mirror")
	_expect(mirror.size() == 2, "backlog mirror starts from the transcript")
	source.lines.append("……")
	view.call("_refresh_backlog_mirror")
	_expect(mirror.size() == 3, "repeated identical lines are both retained")
	_expect(
		str(mirror[1]) == "……" and str(mirror[2]) == "……",
		"repeated line content is preserved in order"
	)
	source.lines = ["读档后第一句"]
	view.call("_refresh_backlog_mirror")
	_expect(mirror.size() == 4, "a shorter transcript starts a new mirror segment")
	source.lines.append("读档后第二句")
	view.call("_refresh_backlog_mirror")
	_expect(mirror.size() == 5, "the resumed transcript keeps appending")

	var rolling: Control = GameViewScript.new()
	var rolling_source := TranscriptSource.new()
	rolling.set("wolf", rolling_source)
	for index in range(200):
		rolling_source.lines.append("line %d" % index)
	rolling.call("_refresh_backlog_mirror")
	rolling_source.lines.pop_front()
	rolling_source.lines.append("line 200")
	rolling.call("_refresh_backlog_mirror")
	var rolling_mirror: Array = rolling.get("_backlog_mirror")
	_expect(rolling_mirror.size() == 200, "rolling transcript keeps the 200-line cap")
	_expect(str(rolling_mirror[-1]) == "line 200", "rolling transcript appends its newest line")
	_expect(str(rolling_mirror[0]) == "line 1", "rolling transcript drops only the oldest line")
	rolling.free()
	view.free()


func _check_hide_ui_release_guard() -> void:
	var view: Control = GameViewScript.new()
	view.set("_hide_ui", true)
	view.call("_exit_hide_ui")
	_expect(not bool(view.get("_hide_ui")), "hide-ui exits")
	_expect(
		bool(view.get("_modal_release_guard")),
		"hide-ui exit holds the release guard"
	)
	view.free()


func _check_quick_settings_exclusion() -> void:
	var view: Control = GameViewScript.new()
	var runtime := RuntimeStateSource.new()
	var panel = QuickSettingsScript.new()
	panel.call("setup", null, null, true)
	view.set("wolf", runtime)
	view.set("_quick_settings", panel)
	runtime.title = true
	view.call("_open_quick_settings")
	_expect(not bool(panel.call("is_open")), "title screen blocks quick settings")
	runtime.title = false
	runtime.save_ui = true
	view.call("_open_quick_settings")
	_expect(not bool(panel.call("is_open")), "save grid blocks quick settings")
	runtime.save_ui = false
	runtime.submenu = true
	view.call("_open_quick_settings")
	_expect(not bool(panel.call("is_open")), "native submenu blocks quick settings")
	runtime.submenu = false
	view.set("_hide_ui", true)
	view.call("_open_quick_settings")
	_expect(not bool(panel.call("is_open")), "hide-ui blocks quick settings")
	view.free()
	panel.free()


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
	return _mouse_button(at, MOUSE_BUTTON_LEFT)


func _mouse_button(at: Vector2, button: int) -> InputEventMouseButton:
	var event := InputEventMouseButton.new()
	event.button_index = button
	event.pressed = true
	event.position = at
	return event


func _touch(at: Vector2, pressed: bool, index := 0) -> InputEventScreenTouch:
	var event := InputEventScreenTouch.new()
	event.index = index
	event.pressed = pressed
	event.position = at
	return event


func _expect(condition: bool, what: String) -> void:
	if condition:
		return
	_failures += 1
	push_error("frontend_ui: " + what)
