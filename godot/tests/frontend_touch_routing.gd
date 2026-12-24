extends SceneTree

## Mobile routing checks: a normal tap must still reach the runtime, while a
## tap on the quick dock must be consumed before it can advance dialogue.

var view: Control
var data_root := ""
var load_save := ""
var failures := 0


class _HoldSkipProbe extends "res://scripts/GameView.gd":
	var fake_at_title := false
	var fake_save_ui_active := false
	var fake_in_submenu := false
	var fake_choices_active := false
	var fake_message_active := true

	func _ready() -> void:
		pass

	func _wolf_at_title() -> bool:
		return fake_at_title

	func _wolf_save_ui_active() -> bool:
		return fake_save_ui_active

	func _wolf_in_submenu() -> bool:
		return fake_in_submenu

	func _wolf_choices_active() -> bool:
		return fake_choices_active

	func _wolf_message_active() -> bool:
		return fake_message_active

	func _wolf_save_slot_at(_x: int, _y: int) -> Dictionary:
		return {}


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
	var tab_rect: Rect2 = dock.call("_tab_rect")
	var tab := tab_rect.get_center()
	view._input(_touch(tab, true))
	view._input(_touch(tab, false))
	if not bool(dock.call("is_expanded")):
		_fail("tapping the dock tab did not expand it")
		_finish()
		return
	var before_dock: int = view.runtime_left_clicks
	var history_rect: Rect2 = dock.call("_button_rect", 0)
	var history := history_rect.get_center()
	view._input(_touch(history, true))
	view._input(_touch(history, false))
	await physics_frame
	await physics_frame
	if view.runtime_left_clicks != before_dock:
		_fail("a dock tap leaked into the runtime")
		_finish()
		return
	print("frontend_touch_routing: dock tap is consumed")

	var before_external: int = view.runtime_left_clicks
	var outside := Vector2(420.0, 288.0)
	view._input(_touch(outside, true))
	view._input(_touch(outside, false))
	await physics_frame
	if view.runtime_left_clicks != before_external:
		_fail("outside tap that collapsed QuickDock leaked into the runtime")
		_finish()
		return
	if bool(dock.call("is_expanded")):
		_fail("outside tap did not collapse QuickDock")
		_finish()
		return
	if not (view.get("_touch_points") as Dictionary).is_empty():
		_fail("outside QuickDock collapse left orphan touch points")
		_finish()
		return
	if int(dock.get("_touch_index")) != -1:
		_fail("QuickDock retained stale touch after external collapse release")
		_finish()
		return
	print("frontend_touch_routing: external QuickDock collapse swallows release")

	# Two-finger interleaved lift: finger 0 holds canvas, finger 1 taps QuickDock tab,
	# finger 0 lifts first, then finger 1 lifts. Zero orphan touches may remain.
	await physics_frame
	var before_interleaved: int = view.runtime_left_clicks
	view._input(_touch_idx(0, center, true))
	view._input(_touch_idx(1, tab, true))
	if not bool(dock.call("is_expanded")):
		_fail("finger 1 tapping dock tab while finger 0 held did not expand dock")
		_finish()
		return
	view._input(_touch_idx(0, center, false))
	view._input(_touch_idx(1, tab, false))
	await physics_frame
	if not (view.get("_touch_points") as Dictionary).is_empty():
		_fail("interleaved two-finger QuickDock lift left orphan touch points")
		_finish()
		return
	if int(dock.get("_touch_index")) != -1:
		_fail("QuickDock retained stale _touch_index after interleaved lift")
		_finish()
		return
	if view.runtime_left_clicks != before_interleaved + 1:
		_fail("finger 0 release after QuickDock touch was swallowed or duplicated")
		_finish()
		return
	print("frontend_touch_routing: QuickDock interleaved two-finger lift leaves zero orphans")

	dock.call("collapse")
	await physics_frame
	var before_covered_touch: int = view.runtime_left_clicks
	view._input(_touch_idx(0, tab, true))
	if not bool(dock.call("is_expanded")):
		_fail("primary touch did not expand QuickDock")
		_finish()
		return
	view._input(_touch_idx(1, outside, true))
	if int(dock.get("_touch_index")) != 0:
		_fail("secondary touch overwrote QuickDock primary touch id")
		_finish()
		return
	view._input(_touch_idx(1, outside, false))
	view._input(_touch_idx(0, tab, false))
	await physics_frame
	if view.runtime_left_clicks != before_covered_touch:
		_fail("secondary QuickDock touch leaked into the runtime")
		_finish()
		return
	if not (view.get("_touch_points") as Dictionary).is_empty():
		_fail("QuickDock secondary touch left orphan touch points")
		_finish()
		return
	if int(dock.get("_touch_index")) != -1:
		_fail("QuickDock did not clear touch id after covered multi-touch")
		_finish()
		return
	print("frontend_touch_routing: QuickDock ignores secondary touch press")

	_test_quick_dock_orphan_touch()
	_test_hold_skip_long_hold_and_choice_stop()
	_finish()


func _test_quick_dock_orphan_touch() -> void:
	var dock = load("res://scripts/QuickDock.gd").new()
	dock.setup(null, null, true)
	var tab: Vector2 = (dock._tab_rect() as Rect2).get_center()
	var btn0: Vector2 = (dock._button_rect(0) as Rect2).get_center()
	var btn1: Vector2 = (dock._button_rect(1) as Rect2).get_center()

	if dock.handle_event(_touch_idx(1, tab, true), tab) != "consume":
		_fail("orphan setup: tab press did not consume")
		dock.free()
		return
	if int(dock.get("_touch_index")) != 1 or int(dock.get("_touch_last_msec")) <= 0:
		_fail("orphan setup: dock did not capture touch 1 with timestamp")
		dock.free()
		return
	if dock.handle_event(_touch_idx(2, btn0, true), btn0) != "consume":
		_fail("orphan setup: secondary finger press was not swallowed before timeout")
		dock.free()
		return
	dock.handle_event(_touch_idx(2, btn0, false), btn0)

	dock.set("_touch_last_msec", Time.get_ticks_msec() - 16000)
	dock.tick(0.016)
	if int(dock.get("_touch_index")) != -1 or int(dock.get("_touch_last_msec")) != 0:
		_fail("QuickDock tick did not prune orphaned touch after 15s")
		dock.free()
		return
	if dock.handle_event(_touch_idx(2, btn0, true), btn0) != "history":
		_fail("new touch after tick prune was swallowed instead of activating button")
		dock.free()
		return
	if int(dock.get("_touch_index")) != 2:
		_fail("new touch after tick prune was not tracked")
		dock.free()
		return
	if dock.handle_event(_touch_idx(2, btn0, false), btn0) != "consume":
		_fail("release of new touch after prune was not consumed")
		dock.free()
		return
	if int(dock.get("_touch_index")) != -1 or int(dock.get("_touch_last_msec")) != 0:
		_fail("normal release did not clear _touch_index and _touch_last_msec")
		dock.free()
		return

	if dock.handle_event(_touch_idx(1, btn1, true), btn1) != "auto":
		_fail("second press setup on expanded button 1 failed")
		dock.free()
		return
	dock.set("_touch_last_msec", Time.get_ticks_msec() - 16000)
	if dock.handle_event(_touch_idx(3, btn0, true), btn0) != "history":
		_fail("new touch in handle_event was swallowed by aged _touch_index")
		dock.free()
		return
	if int(dock.get("_touch_index")) != 3:
		_fail("new touch after handle_event prune did not become primary")
		dock.free()
		return
	var before_drag := Time.get_ticks_msec()
	dock.handle_event(_drag_idx(3, btn0), btn0)
	var refreshed := int(dock.get("_touch_last_msec"))
	if refreshed < before_drag or Time.get_ticks_msec() - refreshed > 1000:
		_fail("matching drag did not refresh _touch_last_msec")
		dock.free()
		return
	dock.handle_event(_touch_idx(3, btn0, false), btn0)
	dock.reset_input()
	if int(dock.get("_touch_index")) != -1 or int(dock.get("_touch_last_msec")) != 0:
		_fail("reset_input did not clear touch id and timestamp")
		dock.free()
		return

	var probe := _HoldSkipProbe.new()
	var dock2 = load("res://scripts/QuickDock.gd").new()
	dock2.setup(null, null, true)
	probe.set("_quick_dock", dock2)
	dock2.handle_event(_touch_idx(5, tab, true), tab)
	dock2.set("_touch_last_msec", Time.get_ticks_msec() - 16000)
	probe._prune_orphan_touches()
	if int(dock2.get("_touch_index")) != -1 or int(dock2.get("_touch_last_msec")) != 0:
		_fail("GameView._prune_orphan_touches did not prune QuickDock orphan with empty _touch_points")
		probe.free()
		dock2.free()
		return

	probe.free()
	dock2.free()
	dock.free()
	print("frontend_touch_routing: QuickDock orphan touch timeout verified")


func _drag_idx(index: int, at: Vector2) -> InputEventScreenDrag:
	var event := InputEventScreenDrag.new()
	event.index = index
	event.position = at
	return event


func _test_hold_skip_long_hold_and_choice_stop() -> void:
	var probe := _HoldSkipProbe.new()
	probe.force_touch_mode = true
	probe.wolf = RefCounted.new()
	var center := Vector2(512.0, 288.0)

	# Engage hold-skip, then simulate >15s stationary hold before orphan pruning runs.
	probe._input(_touch_idx(0, center, true))
	_age_hold_start(probe)
	probe._update_hold_skip(0.016)
	if not probe._hold_skip_active:
		_fail("hold-skip did not engage after hold threshold")
		probe.free()
		return
	probe._touch_last_msec[0] = Time.get_ticks_msec() - 16000
	probe._update_hold_skip(0.016)
	probe._prune_orphan_touches()
	if not probe._hold_skip_active or not probe._touch_points.has(0):
		_fail("hold-skip >15s was pruned as orphan instead of staying active")
		probe.free()
		return

	# R2-06 + C-01 (c): 2-frame message gap during hold-skip keeps hold-skip active.
	probe.fake_choices_active = false
	probe.fake_message_active = false
	probe._update_hold_skip(0.016)
	probe._update_hold_skip(0.016)
	if not probe._hold_skip_active:
		_fail("hold-skip dropped out during brief 2-frame message gap")
		probe.free()
		return
	probe.fake_message_active = true
	probe._update_hold_skip(0.016)

	# R2-06 (a): Choices appearing stops hold-skip, and lifting finger afterwards emits mouse_latch == 0.
	probe.fake_choices_active = true
	probe.mouse_latch = 0
	probe._update_hold_skip(0.016)
	if probe._hold_skip_active:
		_fail("hold-skip did not auto-stop when choices became active")
		probe.free()
		return
	probe._input(_touch_idx(0, center, false))
	if probe.mouse_latch != 0:
		_fail("lifting finger after choice-stopped hold-skip leaked mouse_latch=%d" % probe.mouse_latch)
		probe.free()
		return

	# R2-06 (b): Hold-skip active + second finger down -> both lift -> mouse_latch == 0.
	probe.fake_choices_active = false
	probe.mouse_latch = 0
	probe._input(_touch_idx(0, center, true))
	_age_hold_start(probe)
	probe._update_hold_skip(0.016)
	if not probe._hold_skip_active:
		_fail("hold-skip did not re-engage before two-finger test")
		probe.free()
		return
	probe._input(_touch_idx(1, Vector2(600.0, 288.0), true))
	probe._update_hold_skip(0.016)
	probe._input(_touch_idx(0, center, false))
	probe._input(_touch_idx(1, Vector2(600.0, 288.0), false))
	if probe.mouse_latch != 0:
		_fail("two-finger release after hold-skip leaked mouse_latch=%d" % probe.mouse_latch)
		probe.free()
		return

	# Selective orphan pruning: timed-out finger 1 is erased without dropping active finger 0.
	probe.fake_choices_active = false
	probe._input(_touch_idx(0, center, true))
	probe._input(_touch_idx(1, Vector2(600.0, 288.0), true))
	probe._touch_last_msec[0] = Time.get_ticks_msec()
	probe._touch_last_msec[1] = Time.get_ticks_msec() - 16000
	probe._prune_orphan_touches()
	if not probe._touch_points.has(0) or probe._touch_points.has(1):
		_fail("_prune_orphan_touches did not selectively remove only timed-out finger")
		probe.free()
		return

	probe.free()
	print("frontend_touch_routing: hold-skip >15s & choice auto-stop verified")


func _age_hold_start(probe: Node) -> void:
	# Time.get_ticks_usec() can still be below 500ms on fast headless runs; a
	# negative start would trip the positive-value guard in _update_hold_skip.
	if Time.get_ticks_usec() < 600000:
		OS.delay_msec(600)
	probe.set("_touch_hold_started_usec", Time.get_ticks_usec() - 500000)


func _finish() -> void:
	if view != null:
		view.queue_free()
	print("frontend_touch_routing: failures=", failures)
	quit(0 if failures == 0 else 1)


func _fail(what: String) -> void:
	failures += 1
	push_error("frontend_touch_routing: " + what)


func _touch(at: Vector2, pressed: bool) -> InputEventScreenTouch:
	return _touch_idx(0, at, pressed)


func _touch_idx(index: int, at: Vector2, pressed: bool) -> InputEventScreenTouch:
	var event := InputEventScreenTouch.new()
	event.index = index
	event.pressed = pressed
	event.position = at
	return event
