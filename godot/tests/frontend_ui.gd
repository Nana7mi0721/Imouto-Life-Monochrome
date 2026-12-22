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
const BacklogOverlayScript := preload("res://scripts/BacklogOverlay.gd")
const GamepadCursorScript := preload("res://scripts/GamepadCursorOverlay.gd")


class TranscriptSource:
	var lines: Array[String] = []
	var rev := -1

	func transcript() -> Array:
		return lines.duplicate()

	func transcript_revision() -> int:
		return rev if rev >= 0 else 0


class TranscriptLegacySource:
	var lines: Array[String] = []

	func transcript() -> Array:
		return lines.duplicate()


class FakeFrontendConfig extends RefCounted:
	var values: Dictionary = {}

	func get_int(key: String, fallback: int) -> int:
		return int(values.get(key, fallback))

	func get_bool(key: String, fallback: bool) -> bool:
		return bool(values.get(key, fallback))

	func get_string(key: String, fallback: String) -> String:
		return str(values.get(key, fallback))

	func set_value(key: String, value: Variant) -> void:
		values[key] = value

	func save_config() -> bool:
		return true


class MockWolfRuntime:
	var last_key_bits := -1
	var last_buttons := -1

	func set_wheel(_notches: int) -> void:
		pass

	func set_input(key_bits: int, _raw_keys: PackedInt32Array, _mouse_pos: Vector2i, buttons: int) -> void:
		last_key_bits = key_bits
		last_buttons = buttons

	func frame() -> Dictionary:
		return {}

	func atlas_len() -> int:
		return 0

	func atlas_size() -> Vector2i:
		return Vector2i.ZERO

	func key_config_revision() -> int:
		return 0

	func key_config() -> Array:
		return []

	func save_slot_at(_x: int, _y: int) -> Dictionary:
		return {}

	func at_title() -> bool:
		return false

	func save_ui_active() -> bool:
		return false

	func in_submenu() -> bool:
		return false

	func choices_active() -> bool:
		return false

	func message_active() -> bool:
		return true

	func transcript() -> Array:
		return []

	func transcript_revision() -> int:
		return 0


class HeadlessGameView extends "res://scripts/GameView.gd":
	func _ready() -> void:
		pass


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
	_check_idle_throttle_override()
	_check_idle_throttle_config()
	_check_touch_feedback()
	_check_backlog_mirror()
	_check_hide_ui_release_guard()
	_check_quick_settings_exclusion()
	_check_display_filter()
	_check_hidden_sprite_filter()
	_check_overlay_close_zero_bleed_and_modal_click()
	_check_safe_insets_and_toast()
	_check_backlog_scroll_touch_routing()
	_check_overlay_reset_input()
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
	var tab: Vector2 = (dock.call("_tab_rect") as Rect2).get_center()
	_expect(dock.call("handle_event", _mouse(tab), tab) == "consume", "dock tab expands")
	_expect(bool(dock.call("is_expanded")), "dock is expanded after the tab click")
	var history: Vector2 = (dock.call("_button_rect", 0) as Rect2).get_center()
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
	_expect(int(QuickSettingsScript.ROW_COUNT) == 5, "quick settings panel has 5 rows")
	var panel_rect: Rect2 = QuickSettingsScript.PANEL
	_expect(
		panel_rect.position.y >= 0.0
			and panel_rect.position.y + panel_rect.size.y <= QuickSettingsScript.LOGICAL_SIZE.y,
		"5-row quick settings panel stays inside the logical canvas"
	)
	_expect(
		absf(panel_rect.get_center().y - QuickSettingsScript.LOGICAL_SIZE.y * 0.5) < 0.01,
		"5-row quick settings panel stays vertically centred"
	)
	var panel = QuickSettingsScript.new()
	panel.call("setup", null, null, true)
	panel.call("open")
	_expect(str(panel.call("_row_label", 4)) == "静止降帧", "row 5 is the idle throttle row")
	var filter_second := Vector2(560.0, 180.0)
	var result: Dictionary = panel.call(
		"handle_event",
		_mouse(filter_second),
		filter_second
	)
	_expect(str(result.get("changed", "")) == "filter", "filter row reports a change")
	_expect(int(result.get("value", -1)) == 1, "filter row selects warm paper")
	var auto_right := Vector2(760.0, 280.0)
	var auto_result: Dictionary = panel.call(
		"handle_event",
		_mouse(auto_right),
		auto_right
	)
	_expect(str(auto_result.get("changed", "")) == "auto_save", "auto-save row changes")
	_expect(int(auto_result.get("value", -1)) == 2, "auto-save slot steps up")
	var auto_label := Vector2(300.0, 280.0)
	var label_result: Dictionary = panel.call(
		"handle_event",
		_mouse(auto_label),
		auto_label
	)
	_expect(str(label_result.get("changed", "")) == "", "clicking row 2 label reports no change")
	_expect(int(panel.get("auto_save_slot")) == 2, "clicking row 2 label does not change auto_save_slot")
	var joy_up := _joy_btn(JOY_BUTTON_DPAD_UP)
	panel.call("handle_event", joy_up, Vector2.ZERO)
	_expect(int(panel.get("_focus")) == 1, "joypad DPAD_UP moves focus to row 1")
	var joy_down := _joy_btn(JOY_BUTTON_DPAD_DOWN)
	panel.call("handle_event", joy_down, Vector2.ZERO)
	_expect(int(panel.get("_focus")) == 2, "joypad DPAD_DOWN moves focus to row 2")
	var joy_right := _joy_btn(JOY_BUTTON_DPAD_RIGHT)
	var joy_r_res: Dictionary = panel.call("handle_event", joy_right, Vector2.ZERO)
	_expect(str(joy_r_res.get("changed", "")) == "auto_save", "joypad DPAD_RIGHT steps auto_save")
	_expect(int(joy_r_res.get("value", -1)) == 3, "joypad DPAD_RIGHT increments slot to 3")
	var joy_left := _joy_btn(JOY_BUTTON_DPAD_LEFT)
	var joy_l_res: Dictionary = panel.call("handle_event", joy_left, Vector2.ZERO)
	_expect(int(joy_l_res.get("value", -1)) == 2, "joypad DPAD_LEFT decrements slot to 2")
	var joy_a := _joy_btn(JOY_BUTTON_A)
	var joy_a_res: Dictionary = panel.call("handle_event", joy_a, Vector2.ZERO)
	_expect(int(joy_a_res.get("value", -1)) == 3, "joypad A confirms/steps focused row")
	var idle_on := Vector2(500.0, 375.0)
	var idle_on_result: Dictionary = panel.call("handle_event", _mouse(idle_on), idle_on)
	_expect(
		str(idle_on_result.get("changed", "")) == "idle_throttle",
		"idle throttle row reports a change"
	)
	_expect(int(idle_on_result.get("value", -1)) == 1, "idle throttle row enables")
	_expect(int(panel.get("idle_throttle")) == 1, "idle throttle state follows the click")
	_expect(int(panel.get("_focus")) == 4, "clicking idle throttle focuses row 5")
	var idle_off := Vector2(700.0, 375.0)
	var idle_off_result: Dictionary = panel.call("handle_event", _mouse(idle_off), idle_off)
	_expect(
		str(idle_off_result.get("changed", "")) == "idle_throttle",
		"idle throttle row reports a change when disabled"
	)
	_expect(int(idle_off_result.get("value", -1)) == 0, "idle throttle row disables")
	var idle_label := Vector2(300.0, 375.0)
	var idle_label_result: Dictionary = panel.call(
		"handle_event",
		_mouse(idle_label),
		idle_label
	)
	_expect(str(idle_label_result.get("changed", "")) == "", "clicking row 5 label reports no change")
	_expect(int(panel.get("_focus")) == 4, "clicking row 5 label focuses row 5")
	var idle_key_right: Dictionary = panel.call(
		"handle_event",
		_key(KEY_RIGHT),
		Vector2.ZERO
	)
	_expect(
		str(idle_key_right.get("changed", "")) == "idle_throttle"
			and int(idle_key_right.get("value", -1)) == 1,
		"keyboard RIGHT toggles idle throttle on"
	)
	var idle_key_left: Dictionary = panel.call(
		"handle_event",
		_key(KEY_LEFT),
		Vector2.ZERO
	)
	_expect(
		str(idle_key_left.get("changed", "")) == "idle_throttle"
			and int(idle_key_left.get("value", -1)) == 0,
		"keyboard LEFT toggles idle throttle off"
	)
	var idle_key_enter: Dictionary = panel.call(
		"handle_event",
		_key(KEY_ENTER),
		Vector2.ZERO
	)
	_expect(
		str(idle_key_enter.get("changed", "")) == "idle_throttle"
			and int(idle_key_enter.get("value", -1)) == 1,
		"keyboard ENTER toggles idle throttle on"
	)
	var idle_touch := Vector2(700.0, 375.0)
	panel.call("handle_event", _touch(idle_touch, true), idle_touch)
	var idle_touch_result: Dictionary = panel.call(
		"handle_event",
		_touch(idle_touch, false),
		idle_touch
	)
	_expect(
		str(idle_touch_result.get("changed", "")) == "idle_throttle"
			and int(idle_touch_result.get("value", -1)) == 0,
		"touch tap toggles idle throttle off"
	)
	panel.call("handle_event", _key(KEY_DOWN), Vector2.ZERO)
	_expect(int(panel.get("_focus")) == 0, "keyboard DOWN wraps from row 5 to row 1")
	panel.call("handle_event", _key(KEY_UP), Vector2.ZERO)
	_expect(int(panel.get("_focus")) == 4, "keyboard UP wraps from row 1 to row 5")
	panel.call("handle_event", _joy_btn(JOY_BUTTON_DPAD_DOWN), Vector2.ZERO)
	_expect(int(panel.get("_focus")) == 0, "joypad DPAD_DOWN wraps from row 5 to row 1")
	panel.call("handle_event", _joy_btn(JOY_BUTTON_DPAD_UP), Vector2.ZERO)
	_expect(int(panel.get("_focus")) == 4, "joypad DPAD_UP wraps from row 1 to row 5")
	var idle_joy_right: Dictionary = panel.call(
		"handle_event",
		_joy_btn(JOY_BUTTON_DPAD_RIGHT),
		Vector2.ZERO
	)
	_expect(
		str(idle_joy_right.get("changed", "")) == "idle_throttle"
			and int(idle_joy_right.get("value", -1)) == 1,
		"joypad DPAD_RIGHT toggles idle throttle on"
	)
	var idle_joy_left: Dictionary = panel.call(
		"handle_event",
		_joy_btn(JOY_BUTTON_DPAD_LEFT),
		Vector2.ZERO
	)
	_expect(
		str(idle_joy_left.get("changed", "")) == "idle_throttle"
			and int(idle_joy_left.get("value", -1)) == 0,
		"joypad DPAD_LEFT toggles idle throttle off"
	)
	var joy_b := _joy_btn(JOY_BUTTON_B)
	panel.call("handle_event", joy_b, Vector2.ZERO)
	_expect(not bool(panel.call("is_open")), "joypad B closes the settings panel")
	panel.call("open")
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
	var close_point := Vector2(744.0, 130.0)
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


func _check_idle_throttle_override() -> void:
	var empty_args := PackedStringArray()
	_expect(
		GameViewScript._resolve_idle_throttle_override(empty_args, "") == -1,
		"idle throttle has no override by default"
	)
	for value in ["0", "false", "off", " OFF "]:
		_expect(
			GameViewScript._resolve_idle_throttle_override(empty_args, value) == 0,
			"WOLF_IDLE_THROTTLE=%s forces idle throttle off" % value
		)
	for value in ["1", "true", "on", " On "]:
		_expect(
			GameViewScript._resolve_idle_throttle_override(empty_args, value) == 1,
			"WOLF_IDLE_THROTTLE=%s forces idle throttle on" % value
		)
	_expect(
		GameViewScript._resolve_idle_throttle_override(empty_args, "maybe") == -1,
		"unknown WOLF_IDLE_THROTTLE is ignored"
	)
	_expect(
		GameViewScript._resolve_idle_throttle_override(
			PackedStringArray(["--no-idle-throttle"]),
			"1"
		) == 0,
		"CLI --no-idle-throttle overrides WOLF_IDLE_THROTTLE=1"
	)
	_expect(
		GameViewScript._resolve_idle_throttle_override(
			PackedStringArray(["--idle-throttle"]),
			"0"
		) == 1,
		"CLI --idle-throttle overrides WOLF_IDLE_THROTTLE=0"
	)
	_expect(
		GameViewScript._resolve_idle_throttle_override(
			PackedStringArray(["--idle-throttle", "--no-idle-throttle"]),
			"1"
		) == 0,
		"later idle throttle CLI flag wins"
	)


func _check_idle_throttle_config() -> void:
	var view: Control = GameViewScript.new()
	var panel = QuickSettingsScript.new()
	panel.call("setup", null, null, false)
	var config := FakeFrontendConfig.new()
	view.set("_quick_settings", panel)
	view.set("_frontend_config", config)
	view.set("_idle_throttle_cli_override", -1)
	view.call("_apply_frontend_config")
	_expect(not bool(view.get("_idle_throttle_enabled")), "desktop defaults idle throttle off")
	_expect(int(panel.get("idle_throttle")) == 0, "desktop idle throttle default syncs panel off")

	config.values["idle_throttle"] = true
	view.call("_apply_frontend_config")
	_expect(
		bool(view.get("_idle_throttle_enabled")),
		"desktop persisted idle throttle on is honored"
	)
	_expect(int(panel.get("idle_throttle")) == 1, "desktop persisted idle throttle syncs panel on")
	config.values.clear()

	view.set("force_touch_mode", true)
	config.values.clear()
	view.call("_apply_frontend_config")
	_expect(bool(view.get("_idle_throttle_enabled")), "mobile defaults idle throttle on")
	_expect(int(panel.get("idle_throttle")) == 1, "mobile idle throttle default syncs panel on")

	config.values["idle_throttle"] = false
	view.call("_apply_frontend_config")
	_expect(
		not bool(view.get("_idle_throttle_enabled")),
		"persisted idle throttle off overrides mobile default"
	)
	_expect(int(panel.get("idle_throttle")) == 0, "persisted idle throttle off syncs panel off")

	config.values["idle_throttle"] = true
	view.set("force_touch_mode", false)
	view.set("_idle_throttle_cli_override", 0)
	view.call("_apply_frontend_config")
	_expect(
		not bool(view.get("_idle_throttle_enabled")),
		"override off overrides persisted idle throttle on"
	)
	_expect(int(panel.get("idle_throttle")) == 0, "override off syncs panel off")

	view.set("_idle_throttle_cli_override", 1)
	config.values["idle_throttle"] = false
	view.call("_apply_frontend_config")
	_expect(
		bool(view.get("_idle_throttle_enabled")),
		"override on overrides persisted idle throttle off"
	)
	_expect(int(panel.get("idle_throttle")) == 1, "override on syncs panel on")

	view.set("_idle_throttle_active", true)
	view.call("_apply_quick_settings_result", {"changed": "idle_throttle", "value": 0})
	_expect(not bool(view.get("_idle_throttle_enabled")), "panel toggle off disables idle throttle")
	_expect(
		not bool(view.get("_idle_throttle_active")),
		"panel toggle off wakes idle throttle immediately"
	)
	_expect(int(view.get("_idle_throttle_cli_override")) == -1, "panel toggle clears CLI override")
	_expect(
		config.values.get("idle_throttle", true) == false,
		"panel toggle persists idle_throttle to the frontend config"
	)
	view.set("_idle_throttle_cli_override", 1)
	view.call("_apply_quick_settings_result", {"changed": "idle_throttle", "value": 1})
	_expect(
		bool(view.get("_idle_throttle_enabled")),
		"panel toggle on enables idle throttle"
	)
	_expect(int(view.get("_idle_throttle_cli_override")) == -1, "panel toggle on clears CLI override")
	_expect(
		config.values.get("idle_throttle", false) == true,
		"panel toggle on persists idle_throttle to the frontend config"
	)
	view.free()
	panel.free()


func _count_active_ripples(feedback: Node) -> int:
	var count := 0
	for ripple in (feedback.get("_ripples") as Array):
		if bool(ripple.get("active", false)):
			count += 1
	return count


func _check_touch_feedback() -> void:
	var feedback = TouchFeedbackScript.new()
	feedback.call("setup", true)
	feedback.call("set_safe_insets", 12.0, 10.0, 12.0, 10.0)
	feedback.call("add_ripple", Vector2(400.0, 300.0))
	feedback.call("add_ripple", Vector2(420.0, 300.0))
	feedback.call("add_ripple", Vector2(440.0, 300.0))
	feedback.call("add_ripple", Vector2(460.0, 300.0))
	_expect(_count_active_ripples(feedback) == 3, "feedback caps active ripples at 3 slots")
	feedback.call("tick", 0.05)
	_expect(_count_active_ripples(feedback) == 3, "active ripples persist before RIPPLE_SECONDS")
	feedback.call("set_skip_badge", true)
	feedback.call("show_hide_hint")
	_expect(bool(feedback.get("_skip_badge")), "skip badge turns on")
	_expect(bool(feedback.get("_hide_hint_active")), "hide hint turns on")
	feedback.call("tick", 1.5)
	_expect(_count_active_ripples(feedback) == 0, "all ripples expire after timeout")
	_expect(not bool(feedback.get("_hide_hint_active")), "mobile hide hint expires after timeout")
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
	var source := TranscriptLegacySource.new()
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
	var rolling_source := TranscriptLegacySource.new()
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

	# R2-15: ["……"] (rev 1) -> [] (rev 2) -> ["……"] (rev 3) must retain both lines.
	var r2_view: Control = GameViewScript.new()
	var rev_source := TranscriptSource.new()
	r2_view.set("wolf", rev_source)
	rev_source.lines = ["……"]
	rev_source.rev = 1
	r2_view.call("_refresh_backlog_mirror")
	rev_source.lines = []
	rev_source.rev = 2
	r2_view.call("_refresh_backlog_mirror")
	rev_source.lines = ["……"]
	rev_source.rev = 3
	r2_view.call("_refresh_backlog_mirror")
	var r2_mirror: Array = r2_view.get("_backlog_mirror")
	_expect(r2_mirror.size() == 2 and str(r2_mirror[0]) == "……" and str(r2_mirror[1]) == "……", "backlog mirror resets overlap baseline across empty transcript revision")
	r2_view.free()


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


func _check_overlay_close_zero_bleed_and_modal_click() -> void:
	var view := HeadlessGameView.new()
	view.set_process(false)
	view.set_physics_process(false)
	root.add_child(view)
	var mock_wolf := MockWolfRuntime.new()
	var panel = QuickSettingsScript.new()
	panel.call("setup", null, null, false)
	var backlog = BacklogOverlayScript.new()
	backlog.call("setup", null, null)
	var gp_cursor = GamepadCursorScript.new()
	view.set("wolf", mock_wolf)
	view.set("_quick_settings", panel)
	view.set("_backlog", backlog)
	view.set("_gamepad_cursor", gp_cursor)
	view.call("_ensure_modal_layer")

	# Closing QuickSettings via _input() must arm _modal_release_guard before _physics_process().
	panel.call("open")
	view.set("_quick_settings_was_open", true)
	view.set("mouse_down", 1)
	view._input(_joy_btn(JOY_BUTTON_B))
	_expect(not bool(panel.call("is_open")), "QuickSettings closes on joypad B via _input")
	_expect(bool(view.get("_modal_release_guard")), "QuickSettings close arms release guard immediately")
	view._physics_process(0.016)
	_expect(mock_wolf.last_buttons == 0, "no mouse bleed-through on physics tick right after QuickSettings close")

	# Closing Backlog via _input() must also arm _modal_release_guard before _physics_process().
	backlog.call("open", ["line 1"])
	view.set("_backlog_was_open", true)
	view.set("mouse_down", 1)
	var escape := InputEventKey.new()
	escape.physical_keycode = KEY_ESCAPE
	escape.keycode = KEY_ESCAPE
	escape.pressed = true
	view._input(escape)
	_expect(not bool(backlog.call("is_open")), "Backlog closes on Escape via _input")
	_expect(bool(view.get("_modal_release_guard")), "Backlog close arms release guard immediately")
	view._physics_process(0.016)
	_expect(mock_wolf.last_buttons == 0, "no mouse bleed-through on physics tick right after Backlog close")

	# Clicking inside modal panel (not on a button) keeps modal open; clicking outside closes it.
	view.call("_open_quit_app_modal")
	_expect(str(view.get("_modal_kind")) == "quit_app", "quit_app modal opens")
	view._input(_mouse(Vector2(300.0, 200.0)))
	_expect(str(view.get("_modal_kind")) == "quit_app", "mouse click inside modal panel does not close it")
	view._input(_mouse(Vector2(20.0, 20.0)))
	_expect(str(view.get("_modal_kind")) == "", "mouse click outside modal panel closes it")

	# Mouse button press hides visible gamepad cursor immediately.
	gp_cursor.call("show_cursor", Vector2(400.0, 300.0))
	_expect(bool(gp_cursor.call("is_cursor_visible")), "gamepad cursor shown before mouse click")
	view._input(_mouse(Vector2(420.0, 300.0)))
	_expect(not bool(gp_cursor.call("is_cursor_visible")), "mouse press immediately hides gamepad cursor")

	gp_cursor.free()
	backlog.free()
	panel.free()
	root.remove_child(view)
	view.free()


func _check_safe_insets_and_toast() -> void:
	# 16:9 full canvas with 90 px left notch.
	var r16_9: Dictionary = GameViewScript._compute_safe_insets(
		Rect2i(0, 0, 1920, 1080),
		Rect2i(90, 0, 1830, 1080)
	)
	_expect(absf(float(r16_9["left"]) - 56.0) < 0.1, "16:9 maps left notch into logical pixels")
	_expect(float(r16_9["right"]) == 12.0 and float(r16_9["top"]) == 10.0, "16:9 keeps min margins elsewhere")

	# 19.5:9 (2340x1080 -> 210 px pillarbox each side): notch inside pillarbox does not shift canvas.
	var r19_5_inner: Dictionary = GameViewScript._compute_safe_insets(
		Rect2i(0, 0, 2340, 1080),
		Rect2i(120, 0, 2220, 1080)
	)
	_expect(float(r19_5_inner["left"]) == 12.0, "19.5:9 notch inside pillarbox keeps minimum left inset")
	# 260 px notch intrudes 50 px into the 1920-wide 16:9 canvas -> 50 * 1024/1920 + 8 = 34.67.
	var r19_5_intrude: Dictionary = GameViewScript._compute_safe_insets(
		Rect2i(0, 0, 2340, 1080),
		Rect2i(260, 0, 2080, 1080)
	)
	_expect(absf(float(r19_5_intrude["left"]) - (50.0 * 1024.0 / 1920.0 + 8.0)) < 0.1, "19.5:9 intruding notch uses 16:9 canvas overlap")

	# 4:3 (2048x1536 -> 192 px top/bottom letterbox): bars inside letterbox do not push HUD.
	var r4_3_inner: Dictionary = GameViewScript._compute_safe_insets(
		Rect2i(0, 0, 2048, 1536),
		Rect2i(0, 40, 2048, 1456)
	)
	_expect(float(r4_3_inner["top"]) == 10.0 and float(r4_3_inner["bottom"]) == 10.0, "4:3 letterbox margins keep minimum top/bottom")
	var r4_3_intrude: Dictionary = GameViewScript._compute_safe_insets(
		Rect2i(0, 0, 2048, 1536),
		Rect2i(0, 0, 2048, 1296)
	)
	_expect(absf(float(r4_3_intrude["bottom"]) - 30.0) < 0.1, "4:3 intruding bottom bar converts against 1152-tall 16:9 canvas")

	# 21:9 (2520x1080 -> 300 px pillarbox each side) with 150 px side notch + 40 px bottom bar.
	var r21_9: Dictionary = GameViewScript._compute_safe_insets(
		Rect2i(0, 0, 2520, 1080),
		Rect2i(150, 0, 2370, 1040)
	)
	_expect(float(r21_9["left"]) == 12.0, "21:9 side notch inside pillarbox keeps minimum left inset")
	_expect(absf(float(r21_9["bottom"]) - (40.0 * 576.0 / 1080.0 + 6.0)) < 0.1, "21:9 bottom bar converts accurately")

	# Mobile Toast sits below QuickDock and TouchFeedback skip badge with zero overlap.
	var view: Control = GameViewScript.new()
	view.set("force_touch_mode", true)
	view.set("_safe_top", 24.0)
	view.set("_safe_right", 32.0)
	view.call("_ensure_modal_layer")
	var dock = QuickDockScript.new()
	dock.call("setup", null, null, true)
	dock.call("set_safe_insets", 12.0, 24.0, 32.0, 10.0)
	var modal_layer = view.get("_modal_layer")
	var toast_rect: Rect2 = modal_layer.call("toast_rect")
	var dock_tab_rect: Rect2 = dock.call("_tab_rect")
	var dock_exp_rect: Rect2 = dock.call("_expanded_rect")
	var skip_badge_rect := Rect2(
		Vector2(1024.0 - 32.0 - 52.0 - 8.0 - 96.0, 112.0 + 2.0),
		Vector2(96.0, 28.0)
	)
	var top_hud := Rect2(0.0, 0.0, 1024.0, 36.0)
	var day_counter := Rect2(940.0, 50.0, 60.0, 54.0)
	_expect(absf(toast_rect.position.y - 160.0) < 0.01, "mobile toast y sits below the 112 px dock floor")
	_expect(absf(skip_badge_rect.position.y - 114.0) < 0.01, "skip badge y follows the 112 px dock floor")
	_expect(not toast_rect.intersects(dock_tab_rect), "mobile toast does not overlap collapsed QuickDock tab")
	_expect(not toast_rect.intersects(dock_exp_rect), "mobile toast does not overlap expanded QuickDock strip")
	_expect(not toast_rect.intersects(skip_badge_rect), "mobile toast does not overlap TouchFeedback skip badge")
	_expect(not toast_rect.intersects(top_hud), "mobile toast clears top HUD")
	_expect(not toast_rect.intersects(day_counter), "mobile toast clears day counter")
	_expect(not dock_tab_rect.intersects(top_hud), "collapsed QuickDock clears top HUD")
	_expect(not dock_tab_rect.intersects(day_counter), "collapsed QuickDock clears day counter")
	_expect(not dock_exp_rect.intersects(top_hud), "expanded QuickDock clears top HUD")
	_expect(not dock_exp_rect.intersects(day_counter), "expanded QuickDock clears day counter")
	dock.free()
	var modal_canvas = view.get("_modal_canvas_layer")
	if modal_canvas != null:
		modal_canvas.free()
	view.free()


func _check_backlog_scroll_touch_routing() -> void:
	var backlog = BacklogOverlayScript.new()
	backlog.call("setup", null, null)
	backlog.call("open", ["line 1"])
	backlog.set("_content_height", 2000.0)
	backlog.set("_scroll", 1000.0)
	backlog.set("_scroll_target", 1000.0)

	var primary_start := Vector2(420.0, 280.0)
	var secondary_start := Vector2(580.0, 280.0)
	backlog.call("handle_event", _touch(primary_start, true, 0), primary_start)
	backlog.call("handle_event", _touch(secondary_start, true, 1), secondary_start)
	_expect(int(backlog.get("_scroll_touch_index")) == 0, "Backlog keeps the first touch as scroll owner")

	backlog.call("handle_event", _drag(Vector2(580.0, 160.0), 1), Vector2(580.0, 160.0))
	_expect(
		absf(float(backlog.get("_scroll")) - 1000.0) < 0.01,
		"Backlog ignores secondary-finger drag displacement"
	)
	backlog.call("handle_event", _drag(Vector2(420.0, 260.0), 0), Vector2(420.0, 260.0))
	_expect(
		absf(float(backlog.get("_scroll")) - 1020.0) < 0.01,
		"Backlog scrolls only from the primary touch"
	)
	_expect(
		int(backlog.get("_scroll_touch_index")) == 0,
		"Backlog secondary drag does not replace the primary touch"
	)
	backlog.set("_touch_last_usec", Time.get_ticks_usec() - 200_000)
	backlog.call("handle_event", _touch(Vector2(420.0, 260.0), false, 0), Vector2(420.0, 260.0))
	_expect(
		float(backlog.get("_velocity")) == 0.0,
		"Backlog clears stale touch inertia after a long pause before release"
	)
	backlog.call("handle_event", _touch(Vector2(580.0, 160.0), false, 1), Vector2(580.0, 160.0))

	backlog.call("reset_input")
	backlog.set("_dragging", true)
	backlog.set("_velocity", 900.0)
	backlog.set("_drag_last_usec", Time.get_ticks_usec() - 200_000)
	var mouse_release := InputEventMouseButton.new()
	mouse_release.button_index = MOUSE_BUTTON_LEFT
	mouse_release.pressed = false
	var release_at := Vector2(420.0, 260.0)
	backlog.call("handle_event", mouse_release, release_at)
	_expect(float(backlog.get("_velocity")) == 0.0, "Backlog clears stale mouse inertia after a long pause")
	_expect(not bool(backlog.get("_dragging")), "Backlog ends mouse drag on release")
	_expect(int(backlog.get("_scroll_touch_index")) == -1, "Backlog reset clears the scroll touch owner")
	backlog.free()


func _check_overlay_reset_input() -> void:
	var view := HeadlessGameView.new()
	var backlog = BacklogOverlayScript.new()
	backlog.call("setup", null, null)
	var panel = QuickSettingsScript.new()
	panel.call("setup", null, null, true)
	var dock = QuickDockScript.new()
	dock.call("setup", null, null, true)
	view.set("_backlog", backlog)
	view.set("_quick_settings", panel)
	view.set("_quick_dock", dock)

	# Simulate Backlog LMB drag then FOCUS_OUT.
	backlog.call("open", ["line 1", "line 2"])
	var lmb_down := InputEventMouseButton.new()
	lmb_down.button_index = MOUSE_BUTTON_LEFT
	lmb_down.pressed = true
	lmb_down.position = Vector2(400.0, 200.0)
	backlog.call("handle_event", lmb_down, Vector2(400.0, 200.0))
	view._notification(Node.NOTIFICATION_WM_WINDOW_FOCUS_OUT)
	_expect(backlog.has_method("reset_input"), "BacklogOverlay implements reset_input()")
	_expect(not bool(backlog.get("_dragging")), "FOCUS_OUT clears Backlog drag state via reset_input()")
	_expect((backlog.get("_touch_points") as Dictionary).is_empty(), "FOCUS_OUT clears Backlog touch points")

	# Simulate QuickSettings touch 0 then APPLICATION_PAUSED.
	panel.call("open")
	panel.call("handle_event", _touch(Vector2(420.0, 260.0), true, 0), Vector2(420.0, 260.0))
	view._notification(Node.NOTIFICATION_APPLICATION_PAUSED)
	_expect(panel.has_method("reset_input"), "QuickSettingsPanel implements reset_input()")
	_expect((panel.get("_touch_points") as Dictionary).is_empty(), "APPLICATION_PAUSED clears QuickSettings touch points via reset_input()")
	_expect(not bool(panel.get("_touch_active")), "APPLICATION_PAUSED clears QuickSettings _touch_active")
	_expect(dock.has_method("reset_input"), "QuickDock implements reset_input()")

	dock.free()
	panel.free()
	backlog.free()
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


func _drag(at: Vector2, index := 0) -> InputEventScreenDrag:
	var event := InputEventScreenDrag.new()
	event.index = index
	event.position = at
	return event


func _joy_btn(button: JoyButton, pressed := true) -> InputEventJoypadButton:
	var event := InputEventJoypadButton.new()
	event.button_index = button
	event.pressed = pressed
	return event


func _key(code: int) -> InputEventKey:
	var event := InputEventKey.new()
	event.physical_keycode = code
	event.keycode = code
	event.pressed = true
	return event


func _expect(condition: bool, what: String) -> void:
	if condition:
		return
	_failures += 1
	push_error("frontend_ui: " + what)
