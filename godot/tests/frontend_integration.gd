extends SceneTree

## Headless integration checks for the front-end overlay stack inside the real
## GameView scene.
##
##   godot --headless --path godot --script res://tests/frontend_integration.gd -- \
##       --data-root=/absolute/Data --load-save=/absolute/SaveData01.sav

var view: Control
var data_root := ""
var load_save := ""
var failures := 0


func _init() -> void:
	for arg in OS.get_cmdline_user_args():
		if arg.begins_with("--data-root="):
			data_root = arg.substr("--data-root=".length())
		elif arg.begins_with("--load-save="):
			load_save = arg.substr("--load-save=".length())
	if data_root.is_empty() or load_save.is_empty():
		push_error("frontend_integration: pass --data-root=<Data> --load-save=<sav>")
		quit(1)
		return
	_run()


func _run() -> void:
	view = load("res://scripts/GameView.gd").new()
	view.set("load_save_path", load_save)
	view.set_anchors_preset(Control.PRESET_FULL_RECT)
	root.add_child(view)
	for _i in range(300):
		await physics_frame
		if view.wolf != null and not view.wolf.at_title():
			break
	if view.wolf == null or view.wolf.at_title():
		_fail("loaded session never started")
		_finish()
		return

	var mirror: Array = view.get("_backlog_mirror")
	mirror.clear()
	mirror.append("第一句")
	mirror.append("第二句")
	mirror.append("第三句")
	if not bool(view.call("_open_backlog")):
		_fail("backlog did not open")
		_finish()
		return
	if not bool(view.get("_backlog").call("is_open")):
		_fail("backlog state is not open")
		_finish()
		return
	var frozen_frames: int = view.game_frames
	for _i in range(5):
		await physics_frame
	if view.game_frames != frozen_frames:
		_fail("runtime advanced behind the backlog")
		_finish()
		return
	print("frontend_integration: backlog pauses the runtime")

	var before_close_clicks: int = view.runtime_left_clicks
	view._input(_key(KEY_ESCAPE))
	if bool(view.get("_backlog").call("is_open")):
		_fail("Escape did not close the backlog")
		_finish()
		return
	if not bool(view.get("_modal_release_guard")):
		_fail("closing the backlog did not immediately arm release guard")
		_finish()
		return
	view.set("mouse_down", 1)
	await process_frame
	await physics_frame
	if not bool(view.get("_modal_release_guard")) or view.runtime_left_clicks != before_close_clicks:
		_fail("held mouse bled through release guard after backlog close")
		_finish()
		return
	view.set("mouse_down", 0)
	await physics_frame
	if bool(view.get("_modal_release_guard")):
		_fail("release guard did not clear after input release")
		_finish()
		return
	print("frontend_integration: backlog close consumed the click")

	view.call("_open_quick_settings")
	if not bool(view.get("_quick_settings").call("is_open")):
		_fail("quick settings did not open")
		_finish()
		return
	var settings_frames: int = view.game_frames
	for _i in range(4):
		await physics_frame
	if view.game_frames != settings_frames:
		_fail("runtime advanced behind the settings panel")
		_finish()
		return
	view._input(_key(KEY_ESCAPE))
	await process_frame
	if bool(view.get("_quick_settings").call("is_open")):
		_fail("Escape did not close quick settings")
		_finish()
		return
	print("frontend_integration: settings pause and close")

	if not bool(view.call("_enter_hide_ui")):
		_fail("hide-ui did not enter")
		_finish()
		return
	if not bool(view.get("_hide_ui")):
		_fail("hide-ui state is false")
		_finish()
		return
	view._input(_key(KEY_H, false))
	if not bool(view.get("_hide_ui")):
		_fail("key release exited hide-ui")
		_finish()
		return
	view._input(_key(KEY_H, true))
	await process_frame
	if bool(view.get("_hide_ui")):
		_fail("a press did not exit hide-ui")
		_finish()
		return
	print("frontend_integration: hide-ui consumes the restore press")
	_finish()


func _finish() -> void:
	if view != null:
		view.queue_free()
	print("frontend_integration: failures=", failures)
	quit(0 if failures == 0 else 1)


func _fail(what: String) -> void:
	failures += 1
	push_error("frontend_integration: " + what)


func _key(code: int, pressed := true) -> InputEventKey:
	var event := InputEventKey.new()
	event.physical_keycode = code
	event.keycode = code
	event.pressed = pressed
	return event
