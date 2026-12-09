extends SceneTree

## Mobile routing checks: a normal tap must still reach the runtime, while a
## tap on the quick dock must be consumed before it can advance dialogue.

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
		push_error("frontend_touch_routing: missing data/save arguments")
		quit(1)
		return
	_run()


func _run() -> void:
	view = load("res://scripts/GameView.gd").new()
	view.set("load_save_path", load_save)
	view.set("force_touch_mode", true)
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

	var before_clicks: int = view.runtime_left_clicks
	var center := Vector2(512.0, 288.0)
	view._input(_touch(center, true))
	view._input(_touch(center, false))
	await physics_frame
	await physics_frame
	if view.runtime_left_clicks <= before_clicks:
		_fail("a normal tap did not reach the runtime")
		_finish()
		return
	print("frontend_touch_routing: normal tap reaches the runtime")

	var dock = view.get("_quick_dock")
	var tab := Vector2(986.0, 26.0)
	view._input(_touch(tab, true))
	view._input(_touch(tab, false))
	if not bool(dock.call("is_expanded")):
		_fail("tapping the dock tab did not expand it")
		_finish()
		return
	var before_dock: int = view.runtime_left_clicks
	var history := Vector2(660.0, 30.0)
	view._input(_touch(history, true))
	view._input(_touch(history, false))
	await physics_frame
	await physics_frame
	if view.runtime_left_clicks != before_dock:
		_fail("a dock tap leaked into the runtime")
		_finish()
		return
	print("frontend_touch_routing: dock tap is consumed")
	_finish()


func _finish() -> void:
	if view != null:
		view.queue_free()
	print("frontend_touch_routing: failures=", failures)
	quit(0 if failures == 0 else 1)


func _fail(what: String) -> void:
	failures += 1
	push_error("frontend_touch_routing: " + what)


func _touch(at: Vector2, pressed: bool) -> InputEventScreenTouch:
	var event := InputEventScreenTouch.new()
	event.index = 0
	event.pressed = pressed
	event.position = at
	return event
