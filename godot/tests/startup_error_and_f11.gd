extends SceneTree

## Headless regression for the fatal-startup dialog and the modal F11 path.
##
##   godot --headless --path godot --script res://tests/startup_error_and_f11.gd
##
## The first half drives an orphaned GameView probe, so it never opens the data
## root or touches a save. The second half launches a child Godot process with
## a nonexistent data root and requires exit code 1 instead of a silent hang.

class _InputProbe extends "res://scripts/GameView.gd":
	var fullscreen_toggles := 0
	var startup_quits := 0

	func _toggle_fullscreen() -> void:
		fullscreen_toggles += 1

	func _quit_from_startup_error() -> void:
		startup_quits += 1


func _init() -> void:
	if _check_error_ui_and_modal_f11() != 0:
		quit(1)
		return
	if _check_window_memory_and_negative_f11() != 0:
		quit(1)
		return
	var child_code: int = await _check_missing_data_exit_code()
	if child_code != 1:
		push_error(
			"startup_error_and_f11: missing-data child exited %d, expected 1"
			% child_code
		)
		quit(1)
		return
	print("startup_error_and_f11: error_ui=ok modal_f11=ok missing_data_exit=", child_code)
	quit(0)


func _check_error_ui_and_modal_f11() -> int:
	var probe := _InputProbe.new()
	probe._show_startup_error("测试原因：数据目录不存在。", "C:/missing/ImoutoLife/Data")

	if not probe._startup_error_reason.begins_with("测试原因"):
		push_error("startup_error_and_f11: the error reason was not retained")
		probe.free()
		return 1
	if probe._startup_error_path != "C:/missing/ImoutoLife/Data":
		push_error("startup_error_and_f11: the failing path was not retained")
		probe.free()
		return 1
	if probe._modal_kind != "startup_error":
		push_error("startup_error_and_f11: the fatal error modal did not open")
		probe.free()
		return 1
	if probe._modal_layer == null or not probe._modal_layer.open:
		push_error("startup_error_and_f11: the modal layer is not visible")
		probe.free()
		return 1
	if not probe._modal_layer.error_mode:
		push_error("startup_error_and_f11: the modal did not switch to the error layout")
		probe.free()
		return 1
	if probe._modal_layer.title != "启动失败":
		push_error("startup_error_and_f11: unexpected error title")
		probe.free()
		return 1
	if probe._modal_layer.labels != ["退出"] or probe._modal_actions != ["quit"]:
		push_error("startup_error_and_f11: missing the quit button")
		probe.free()
		return 1
	if probe._modal_layer.body.find("失败路径：C:/missing/ImoutoLife/Data") < 0:
		push_error("startup_error_and_f11: the error body does not show the path")
		probe.free()
		return 1
	var panel: Rect2 = probe._modal_layer.panel_rect()
	if panel != Rect2(112.0, 96.0, 800.0, 384.0):
		push_error("startup_error_and_f11: the error panel left logical coordinates")
		probe.free()
		return 1
	var buttons: Array[Rect2] = probe._modal_layer.button_rects()
	if buttons.size() != 1 or not Rect2(Vector2.ZERO, Vector2(1024.0, 576.0)).encloses(buttons[0]):
		push_error("startup_error_and_f11: the quit button is outside the logical screen")
		probe.free()
		return 1

	# F11 arrives while the fatal modal is open. It must call the shared
	# fullscreen path exactly once and must not activate the quit button.
	probe._input(_key(KEY_F11, true))
	if probe.fullscreen_toggles != 1 or probe.startup_quits != 0:
		push_error(
			"startup_error_and_f11: modal F11 toggled=%d quit=%d"
			% [probe.fullscreen_toggles, probe.startup_quits]
		)
		probe.free()
		return 1
	probe._input(_key(KEY_F11, false))
	if probe.fullscreen_toggles != 1:
		push_error("startup_error_and_f11: F11 release toggled fullscreen")
		probe.free()
		return 1

	# The visible button is the primary quit path.
	probe._input(_click(buttons[0].get_center()))
	if probe.startup_quits != 1:
		push_error("startup_error_and_f11: clicking the quit button did not quit")
		probe.free()
		return 1

	# Escape and Enter are the documented keyboard exit paths.
	probe.startup_quits = 0
	probe._input(_key(KEY_ESCAPE, true))
	if probe.startup_quits != 1:
		push_error("startup_error_and_f11: Escape did not quit the fatal error")
		probe.free()
		return 1
	probe.startup_quits = 0
	probe._input(_key(KEY_ENTER, true))
	if probe.startup_quits != 1:
		push_error("startup_error_and_f11: Enter did not quit the fatal error")
		probe.free()
		return 1

	probe.free()
	print("startup_error_and_f11: error_ui=ok modal_f11=ok")
	return 0


func _check_window_memory_and_negative_f11() -> int:
	const GameViewScript := preload("res://scripts/GameView.gd")
	var primary := Rect2i(0, 0, 1920, 1040)
	var secondary_left := Rect2i(-1920, 0, 1920, 1040)
	var screens: Array[Rect2i] = [primary, secondary_left]

	# 1. Windows DWM x = -7 invisible border does not falsely trigger recentering.
	var dwm_clamped: Rect2i = GameViewScript._compute_clamped_window_rect(
		Vector2i(-7, 100),
		Vector2i(1024, 576),
		screens,
		primary
	)
	if dwm_clamped.position.y != 100 or dwm_clamped.position.x != 0:
		push_error("startup_error_and_f11: DWM x=-7 triggered unexpected recenter: " + str(dwm_clamped))
		return 1

	# DWM x = -7 on negative secondary monitor (-1927, 100) stays on secondary monitor.
	var dwm_sec: Rect2i = GameViewScript._compute_clamped_window_rect(
		Vector2i(-1927, 100),
		Vector2i(1024, 576),
		screens,
		primary
	)
	if dwm_sec.position != Vector2i(-1920, 100):
		push_error("startup_error_and_f11: secondary DWM x=-1927 moved off secondary monitor: " + str(dwm_sec))
		return 1

	# Window whose center is just below screen bottom uses largest intersection area (no x recenter).
	var edge_straddle: Rect2i = GameViewScript._compute_clamped_window_rect(
		Vector2i(500, 800),
		Vector2i(1024, 576),
		screens,
		primary
	)
	if edge_straddle.position.x != 500 or edge_straddle.position.y != 464:
		push_error("startup_error_and_f11: edge straddle recentered x unexpectedly: " + str(edge_straddle))
		return 1

	# 2. Negative-coordinate secondary monitor F11 enter/exit round-trip using _has_windowed_position_before_fullscreen.
	var probe: Control = GameViewScript.new()
	probe.set("_windowed_position_before_fullscreen", Vector2i(-1600, 120))
	probe.set("_windowed_size_before_fullscreen", Vector2i(1024, 576))
	probe.set("_has_windowed_position_before_fullscreen", true)
	probe.set("_fullscreen_active", true)

	var restore_connected: Dictionary = probe.call("_compute_fullscreen_restore_rect", screens, primary)
	if not bool(restore_connected.get("has_position", false)):
		push_error("startup_error_and_f11: negative secondary F11 restore lost position flag")
		probe.free()
		return 1
	if restore_connected.get("rect", Rect2i()) != Rect2i(-1600, 120, 1024, 576):
		push_error("startup_error_and_f11: negative secondary F11 restore failed: " + str(restore_connected))
		probe.free()
		return 1

	# If secondary monitor was disconnected before leaving fullscreen, clamp onto primary.
	var primary_only: Array[Rect2i] = [primary]
	var restore_disconnected: Dictionary = probe.call("_compute_fullscreen_restore_rect", primary_only, primary)
	if restore_disconnected.get("rect", Rect2i()) != Rect2i(448, 232, 1024, 576):
		push_error("startup_error_and_f11: disconnected secondary F11 restore did not clamp to primary: " + str(restore_disconnected))
		probe.free()
		return 1

	# 3. _save_window_position() policy: skip minimized/maximized, use prior windowed pos in fullscreen.
	var res_min: Dictionary = probe.call("_resolve_window_position_for_save", DisplayServer.WINDOW_MODE_MINIMIZED, Vector2i(100, 100))
	if bool(res_min.get("save", true)):
		push_error("startup_error_and_f11: minimized window position was not skipped")
		probe.free()
		return 1
	var res_max: Dictionary = probe.call("_resolve_window_position_for_save", DisplayServer.WINDOW_MODE_MAXIMIZED, Vector2i(0, 0))
	if bool(res_max.get("save", true)):
		push_error("startup_error_and_f11: maximized window position was not skipped")
		probe.free()
		return 1
	var res_fs: Dictionary = probe.call("_resolve_window_position_for_save", DisplayServer.WINDOW_MODE_FULLSCREEN, Vector2i(0, 0))
	if not bool(res_fs.get("save", false)) or res_fs.get("position", Vector2i()) != Vector2i(-1600, 120):
		push_error("startup_error_and_f11: fullscreen did not save prior negative windowed position: " + str(res_fs))
		probe.free()
		return 1
	probe.set("_has_windowed_position_before_fullscreen", false)
	var res_fs_unset: Dictionary = probe.call("_resolve_window_position_for_save", DisplayServer.WINDOW_MODE_FULLSCREEN, Vector2i(0, 0))
	if bool(res_fs_unset.get("save", true)):
		push_error("startup_error_and_f11: fullscreen without prior windowed position should not save (0,0)")
		probe.free()
		return 1
	probe.set("_fullscreen_active", false)
	var res_win: Dictionary = probe.call("_resolve_window_position_for_save", DisplayServer.WINDOW_MODE_WINDOWED, Vector2i(240, 160))
	if not bool(res_win.get("save", false)) or res_win.get("position", Vector2i()) != Vector2i(240, 160):
		push_error("startup_error_and_f11: ordinary windowed position was not saved: " + str(res_win))
		probe.free()
		return 1

	probe.free()
	print("startup_error_and_f11: window_memory=ok negative_f11=ok")
	return 0


func _check_missing_data_exit_code() -> int:
	var project_root := ProjectSettings.globalize_path("res://")
	var missing := project_root.path_join("__missing_data_root_for_test__").simplify_path()
	var args := PackedStringArray([
		"--headless",
		"--path",
		project_root,
		"--",
		"--data-root=" + missing,
	])
	var pid := OS.create_process(OS.get_executable_path(), args)
	if pid <= 0:
		push_error("startup_error_and_f11: could not launch the missing-data child")
		return -1

	var deadline := Time.get_ticks_msec() + 20000
	while OS.is_process_running(pid):
		if Time.get_ticks_msec() >= deadline:
			OS.kill(pid)
			push_error("startup_error_and_f11: missing-data child hung for 20 s")
			return -2
		await create_timer(0.05).timeout
	# Let the process table publish the exit status after the wait loop.
	await create_timer(0.05).timeout
	return OS.get_process_exit_code(pid)


func _key(code: int, pressed: bool) -> InputEventKey:
	var event := InputEventKey.new()
	event.physical_keycode = code
	event.keycode = code
	event.pressed = pressed
	return event


func _click(position: Vector2) -> InputEventMouseButton:
	var event := InputEventMouseButton.new()
	event.button_index = MOUSE_BUTTON_LEFT
	event.pressed = true
	event.position = position
	return event
