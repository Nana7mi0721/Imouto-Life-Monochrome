extends SceneTree

## Headless integration checks for the front-end overlay stack inside the real
## GameView scene.
##
##   godot --headless --path godot --script res://tests/frontend_integration.gd -- \
##       --data-root=/absolute/Data --load-save=/absolute/SaveData01.sav

const GameViewScript := preload("res://scripts/GameView.gd")
const IDLE_DEFAULT_OFF_FRAMES := 200

var view: Control
var data_root := ""
var load_save := ""
var scratch_save_dir := ""
var failures := 0


class _IdleThrottleMockWolf:
	var can_throttle := true

	func set_wheel(_notches: int) -> void:
		pass

	func set_input(_key_bits: int, _raw_keys: PackedInt32Array, _mouse_pos: Vector2i, _buttons: int) -> void:
		pass

	func frame() -> Dictionary:
		return {
			"can_idle_throttle": can_throttle,
			"sprites": [{"number": 1, "z": 1, "rect": Rect2(0, 0, 10, 10), "src": Rect2(0, 0, 10, 10), "tint": Color.WHITE, "alpha": 1.0, "blend": 0}],
			"texts": [],
			"overlays": [],
			"ap": {},
		}

	func atlas_len() -> int:
		return 1

	func atlas_size() -> Vector2i:
		return Vector2i.ZERO

	func key_config_revision() -> int:
		return 0

	func key_config() -> Array:
		return []

	func at_title() -> bool:
		return false

	func save_ui_active() -> bool:
		return false

	func in_submenu() -> bool:
		return false

	func choices_active() -> bool:
		return false

	func message_active() -> bool:
		return false

	func transcript() -> Array:
		return []

	func transcript_revision() -> int:
		return 0

	func save_settings() -> void:
		pass


class _IdleThrottleConfig extends RefCounted:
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


class _IdleThrottleProbe extends "res://scripts/GameView.gd":
	func _ready() -> void:
		pass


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

	# R2-05 (a): Draw 2 blended batches, trim caches, verify every _batch_pool slot has atlas == null.
	view.set("_modal_release_guard", false)
	await physics_frame
	var blend_items := [
		{
			"sprite": {
				"number": 10,
				"z": 10,
				"rect": Rect2(0.0, 0.0, 32.0, 32.0),
				"src": Rect2(0.0, 0.0, 32.0, 32.0),
				"tint": Color.WHITE,
				"alpha": 1.0,
				"blend": 1,
			},
			"z": 10,
			"seq": 0,
		},
		{
			"sprite": {
				"number": 11,
				"z": 11,
				"rect": Rect2(32.0, 0.0, 32.0, 32.0),
				"src": Rect2(0.0, 0.0, 32.0, 32.0),
				"tint": Color.WHITE,
				"alpha": 1.0,
				"blend": 2,
			},
			"z": 11,
			"seq": 1,
		},
	]
	view.call("_sync_blend_batches", blend_items, [])
	var pool: Array = view.get("_batch_pool")
	if pool.size() < 2 or pool[0].atlas == null or pool[1].atlas == null:
		_fail("2 blended batches did not bind atlas before trim")
		_finish()
		return
	view.call("_trim_memory_caches_for_background")
	if view.get("atlas_texture") != null or view.get("frozen_texture") != null:
		_fail("trim_memory_caches did not clear GameView textures")
		_finish()
		return
	for batch in pool:
		if (
			batch.atlas != null
			or batch.frozen_texture != null
			or batch.save_transfer_texture != null
			or not batch.items.is_empty()
			or not batch.overlays.is_empty()
		):
			_fail("trim_memory_caches left stale texture/item references in _batch_pool")
			_finish()
			return
	view.wolf.prewarm_draw()
	view.call("_sync_atlas")
	print("frontend_integration: _trim_memory_caches clears _batch_pool")

	# R2-05 (b): Open Backlog, simulate PAUSED -> RESUMED, verify atlas_texture is rebuilt.
	scratch_save_dir = ProjectSettings.globalize_path("res://../work/out/frontend_integration_save").simplify_path()
	DirAccess.make_dir_recursive_absolute(scratch_save_dir)
	view.set("save_dir_override", scratch_save_dir)
	if not bool(view.call("_open_backlog")):
		_fail("backlog did not open before PAUSED->RESUMED check")
		_finish()
		return
	view._notification(Node.NOTIFICATION_APPLICATION_PAUSED)
	if view.get("atlas_texture") != null:
		_fail("APPLICATION_PAUSED did not clear atlas_texture")
		_finish()
		return
	view._notification(Node.NOTIFICATION_APPLICATION_RESUMED)
	if view.get("atlas_texture") == null:
		_fail("APPLICATION_RESUMED did not rebuild atlas_texture while backlog open")
		_finish()
		return
	view._input(_key(KEY_ESCAPE))
	view.set("_modal_release_guard", false)
	await process_frame
	print("frontend_integration: PAUSED->RESUMED rebuilds atlas behind backlog")

	# R2-14: desktop idle throttle defaults off; enabled throttle suppresses static
	# redraws and turns off immediately from the settings panel.
	var throttle_probe := _IdleThrottleProbe.new()
	throttle_probe.set_process(false)
	throttle_probe.set_physics_process(false)
	root.add_child(throttle_probe)
	throttle_probe.call("_ensure_modal_layer")
	var mock_wolf := _IdleThrottleMockWolf.new()
	throttle_probe.set("wolf", mock_wolf)
	var throttle_config := _IdleThrottleConfig.new()
	throttle_probe.set("_frontend_config", throttle_config)
	throttle_probe.set("_idle_throttle_cli_override", -1)
	throttle_probe.call("_apply_frontend_config")
	if bool(throttle_probe.get("_idle_throttle_enabled")):
		_fail("desktop idle throttle should default off")
		_dispose_probe(throttle_probe)
		_finish()
		return
	for _i in range(IDLE_DEFAULT_OFF_FRAMES):
		throttle_probe._physics_process(0.016)
	if bool(throttle_probe.get("_idle_throttle_active")):
		_fail("desktop default idle throttle activated during static frames")
		_dispose_probe(throttle_probe)
		_finish()
		return
	print("frontend_integration: desktop idle throttle defaults off")

	throttle_probe.set("force_touch_mode", true)
	throttle_probe.call("_apply_frontend_config")
	if not bool(throttle_probe.get("_idle_throttle_enabled")):
		_fail("mobile idle throttle should default on")
		_dispose_probe(throttle_probe)
		_finish()
		return
	throttle_probe.set("force_touch_mode", false)
	print("frontend_integration: mobile idle throttle defaults on")

	throttle_probe.set("_idle_throttle_enabled", true)
	for _i in range(GameViewScript.IDLE_THROTTLE_ENTER_FRAMES - 1):
		throttle_probe._physics_process(0.016)
	if bool(throttle_probe.get("_idle_throttle_active")):
		_fail("idle throttle activated before IDLE_THROTTLE_ENTER_FRAMES")
		_dispose_probe(throttle_probe)
		_finish()
		return
	throttle_probe._physics_process(0.016)
	if not bool(throttle_probe.get("_idle_throttle_active")):
		_fail("idle throttle did not activate at IDLE_THROTTLE_ENTER_FRAMES")
		_dispose_probe(throttle_probe)
		_finish()
		return
	# One throttled frame records steady-state snapshot, then 25 static frames must not increment redraws.
	throttle_probe._physics_process(0.016)
	var redraws_before: int = int(throttle_probe.get("_redraw_requests"))
	for _i in range(25):
		throttle_probe._physics_process(0.016)
	if not bool(throttle_probe.get("_idle_throttle_active")):
		_fail("idle throttle dropped out unexpectedly during static frames")
		_dispose_probe(throttle_probe)
		_finish()
		return
	if int(throttle_probe.get("_redraw_requests")) != redraws_before:
		_fail(
			"idle throttle continued redrawing during 25 static frames: before=%d after=%d"
			% [redraws_before, int(throttle_probe.get("_redraw_requests"))]
		)
		_dispose_probe(throttle_probe)
		_finish()
		return
	var wake_motion := InputEventMouseMotion.new()
	wake_motion.position = Vector2(400.0, 300.0)
	throttle_probe._input(wake_motion)
	if bool(throttle_probe.get("_idle_throttle_active")):
		_fail("mouse motion did not wake idle throttle")
		_dispose_probe(throttle_probe)
		_finish()
		return
	if int(throttle_probe.get("_redraw_requests")) <= redraws_before:
		_fail("waking idle throttle did not trigger an immediate redraw")
		_dispose_probe(throttle_probe)
		_finish()
		return
	print("frontend_integration: idle throttle suppresses static redraws and wakes cleanly")

	for _i in range(GameViewScript.IDLE_THROTTLE_ENTER_FRAMES):
		throttle_probe._physics_process(0.016)
		if bool(throttle_probe.get("_idle_throttle_active")):
			break
	if not bool(throttle_probe.get("_idle_throttle_active")):
		_fail("idle throttle did not re-enter before panel toggle")
		_dispose_probe(throttle_probe)
		_finish()
		return
	throttle_probe.call(
		"_apply_quick_settings_result",
		{"changed": "idle_throttle", "value": 0}
	)
	if bool(throttle_probe.get("_idle_throttle_active")):
		_fail("turning idle throttle off did not wake immediately")
		_dispose_probe(throttle_probe)
		_finish()
		return
	if bool(throttle_probe.get("_idle_throttle_enabled")):
		_fail("turning idle throttle off did not disable the feature")
		_dispose_probe(throttle_probe)
		_finish()
		return
	if int(throttle_probe.get("_idle_throttle_cli_override")) != -1:
		_fail("panel toggle did not clear the CLI override")
		_dispose_probe(throttle_probe)
		_finish()
		return
	if throttle_config.values.get("idle_throttle", true) != false:
		_fail("idle throttle toggle was not persisted to the frontend config")
		_dispose_probe(throttle_probe)
		_finish()
		return
	for _i in range(IDLE_DEFAULT_OFF_FRAMES):
		throttle_probe._physics_process(0.016)
	if bool(throttle_probe.get("_idle_throttle_active")):
		_fail("idle throttle reactivated after being turned off")
		_dispose_probe(throttle_probe)
		_finish()
		return
	print("frontend_integration: idle throttle toggle off wakes immediately")
	throttle_probe.call("_apply_quick_settings_result", {"changed": "idle_throttle", "value": 1})
	if not bool(throttle_probe.get("_idle_throttle_enabled")):
		_fail("turning idle throttle on did not enable the feature")
		_dispose_probe(throttle_probe)
		_finish()
		return
	if throttle_config.values.get("idle_throttle", false) != true:
		_fail("idle throttle toggle on was not persisted to the frontend config")
		_dispose_probe(throttle_probe)
		_finish()
		return
	for _i in range(GameViewScript.IDLE_THROTTLE_ENTER_FRAMES):
		throttle_probe._physics_process(0.016)
		if bool(throttle_probe.get("_idle_throttle_active")):
			break
	if not bool(throttle_probe.get("_idle_throttle_active")):
		_fail("idle throttle did not re-enter after being turned back on")
		_dispose_probe(throttle_probe)
		_finish()
		return
	print("frontend_integration: idle throttle toggle on re-enters after threshold")
	_dispose_probe(throttle_probe)
	_finish()


func _dispose_probe(probe: Node) -> void:
	if probe.get_parent() != null:
		probe.get_parent().remove_child(probe)
	probe.free()


func _finish() -> void:
	if view != null:
		view.queue_free()
	if not scratch_save_dir.is_empty() and DirAccess.dir_exists_absolute(scratch_save_dir):
		var dir := DirAccess.open(scratch_save_dir)
		if dir != null:
			for file_name in dir.get_files():
				DirAccess.remove_absolute(scratch_save_dir.path_join(file_name))
		DirAccess.remove_absolute(scratch_save_dir)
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
