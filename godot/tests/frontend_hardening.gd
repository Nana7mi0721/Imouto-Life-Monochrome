extends SceneTree

## Headless regression for the P2-W4 front-end hardening.
##
##   godot --headless --path godot --script res://tests/frontend_hardening.gd -- \
##       --data-root=/absolute/path/to/work/Data
##
## Covers the delayed-SE game-frame queue, Up/Down on the six-button save-target
## grid, `viewport.size_changed` teardown, log path sanitization, the iOS picker
## game-tick freeze and the read-only diagnostics packet array. The data-root
## argument is only needed for the diagnostics check (all other checks are pure
## front-end state), and the script skips that one when it is omitted.

class _Probe extends "res://scripts/GameView.gd":
	var played: Array[AudioStreamPlayer] = []

	func _ready() -> void:
		pass

	func _play_pending_se(player: AudioStreamPlayer) -> void:
		played.append(player)


class _CaptureRecorder extends RefCounted:
	var details: Array[String] = []

	func record(_event: String, detail: String, _flush: bool) -> String:
		details.append(detail)
		return detail


class _FrameCounterWolf extends RefCounted:
	var frames := 0

	func set_wheel(_notches: int) -> void:
		pass

	func set_input(
		_key_bits: int,
		_raw_keys: PackedInt32Array,
		_mouse: Vector2i,
		_buttons: int
	) -> void:
		pass

	func frame() -> Dictionary:
		frames += 1
		return {}


class _SinglePageAtlasWolf extends RefCounted:
	var generation := 0
	var size := Vector2i(4, 4)
	var pixels := PackedByteArray()

	func atlas_len() -> int:
		return generation

	func atlas_size() -> Vector2i:
		return size

	func atlas_pixels() -> PackedByteArray:
		return pixels


var failures := 0
var data_root := ""


func _init() -> void:
	for arg in OS.get_cmdline_user_args():
		if arg.begins_with("--data-root="):
			data_root = arg.substr("--data-root=".length())

	# Node.get_viewport() is only available once the SceneTree has started.
	await process_frame
	_check_pending_se_queue()
	_check_audio_state_across_background_loading()
	_check_modal_grid_navigation()
	_check_viewport_signal_disconnect()
	_check_frozen_capture_overlay_lifecycle()
	_check_log_sanitization()
	_check_ios_picker_pause()
	_check_single_page_atlas_scratch_reuse()
	if data_root.is_empty():
		print("frontend_hardening: skip diagnostics (no --data-root)")
	else:
		_check_diagnostics_read_only()

	if failures == 0:
		print("frontend_hardening: all checks=ok")
		quit(0)
	else:
		push_error("frontend_hardening: %d check(s) failed" % failures)
		quit(1)


func _check(condition: bool, message: String) -> void:
	if condition:
		print("frontend_hardening: ok - ", message)
	else:
		failures += 1
		push_error("frontend_hardening: FAIL - " + message)


func _check_pending_se_queue() -> void:
	var probe := _Probe.new()
	var player_a := AudioStreamPlayer.new()
	var player_b := AudioStreamPlayer.new()
	probe.add_child(player_a)
	probe.add_child(player_b)
	root.add_child(probe)

	probe._queue_pending_se(player_a, 2)
	probe._queue_pending_se(player_b, 2)
	_check(probe._pending_se.size() == 2, "two delayed SE voices are queued")
	probe._advance_pending_se()
	_check(probe.played.is_empty(), "nothing plays before the first delay elapses")
	probe._advance_pending_se()
	_check(
		probe.played.size() == 2 and probe.played.has(player_a) and probe.played.has(player_b),
		"delayed SE voices play on their due game frame"
	)

	probe._queue_pending_se(player_a, 5)
	probe._queue_pending_se(player_a, 1)
	_check(
		probe._pending_se.size() == 1 and int(probe._pending_se[0].get("frames", 0)) == 1,
		"reusing a voice replaces its old pending countdown"
	)
	probe._advance_pending_se()
	_check(probe.played.size() == 3, "the replacement countdown plays on time")

	probe._queue_pending_se(player_b, 4)
	probe._apply_sounds([{"channel": "se", "action": "stop"}])
	_check(probe._pending_se.is_empty(), "an SE stop clears every pending voice")

	probe._queue_pending_se(player_b, 4)
	probe._pause_audio_for_background()
	_check(probe._pending_se.is_empty(), "background pause clears pending SE voices")
	probe._resume_audio_after_background()

	root.remove_child(probe)
	probe.queue_free()


func _check_audio_state_across_background_loading() -> void:
	var probe := _Probe.new()
	root.add_child(probe)
	probe._setup_audio()

	probe._start_looping_stream(
		probe.bgm_player, true, "Bgm/old.ogg", AudioStreamGenerator.new(), 0.0, 1.0, 0
	)
	probe._start_looping_stream(
		probe.bgs_player, false, "Bgs/old.ogg", AudioStreamGenerator.new(), 0.0, 1.0, 0
	)
	_check(
		probe._bgm_playing_file == "Bgm/old.ogg" and probe._bgs_playing_file == "Bgs/old.ogg",
		"stream start records the file actually bound to each looping player"
	)

	probe.bgm_file = "Bgm/pending.ogg"
	probe._bgm_loading = true
	probe.bgs_file = "Bgs/pending.ogg"
	probe._bgs_loading = true
	probe._pause_audio_for_background()
	_check(
		probe.bgm_file == "Bgm/old.ogg" and probe.bgs_file == "Bgs/old.ogg",
		"background pause restores the last playing tracks after cancelling in-flight loads"
	)
	_check(
		not probe._bgm_loading and not probe._bgs_loading,
		"background pause cancels in-flight BGM and BGS loads"
	)
	probe._resume_audio_after_background()

	probe._apply_sounds([{"channel": "bgm", "action": "stop"}])
	probe._apply_sounds([{"channel": "bgs", "action": "stop"}])
	_check(
		probe.bgm_file.is_empty()
		and probe.bgs_file.is_empty()
		and probe._bgm_playing_file.is_empty()
		and probe._bgs_playing_file.is_empty(),
		"explicit BGM and BGS stops clear both requested and playing track state"
	)

	root.remove_child(probe)
	probe.queue_free()


func _check_modal_grid_navigation() -> void:
	var probe := _Probe.new()
	root.add_child(probe)
	probe._ensure_modal_layer()
	probe._modal_kind = "save_transfer_target"
	probe._modal_layer.labels = ["系统", "槽 1", "槽 2", "槽 3", "槽 4", "取消"]
	probe._modal_layer.focus_index = 5

	var up := InputEventKey.new()
	up.pressed = true
	up.physical_keycode = KEY_UP
	probe._handle_modal_event(up)
	_check(probe._modal_layer.focus_index == 2, "KEY_UP moves the six-button grid up one row")

	var down := InputEventKey.new()
	down.pressed = true
	down.physical_keycode = KEY_DOWN
	probe._handle_modal_event(down)
	_check(probe._modal_layer.focus_index == 5, "KEY_DOWN moves the six-button grid down one row")

	var pad_up := InputEventJoypadButton.new()
	pad_up.pressed = true
	pad_up.button_index = JOY_BUTTON_DPAD_UP
	probe._handle_modal_event(pad_up)
	_check(probe._modal_layer.focus_index == 2, "DPAD_UP moves the six-button grid up one row")

	var pad_down := InputEventJoypadButton.new()
	pad_down.pressed = true
	pad_down.button_index = JOY_BUTTON_DPAD_DOWN
	probe._handle_modal_event(pad_down)
	_check(probe._modal_layer.focus_index == 5, "DPAD_DOWN moves the six-button grid down one row")

	probe._modal_layer.labels = ["确定", "取消"]
	probe._modal_layer.focus_index = 1
	probe._handle_modal_event(up)
	_check(probe._modal_layer.focus_index == 1, "two-button dialogs ignore vertical navigation")

	root.remove_child(probe)
	probe.queue_free()


func _check_viewport_signal_disconnect() -> void:
	var probe := _Probe.new()
	root.add_child(probe)
	var viewport := probe.get_viewport()
	if viewport == null:
		_check(false, "probe has a viewport")
		return
	var wolf_text: GDScript = load("res://scripts/WolfText.gd")
	var font: Font = ThemeDB.fallback_font
	if font == null:
		font = SystemFont.new()
	wolf_text.clear_cache()
	wolf_text.measure_height("scene-exit-cache-probe", font, 20.0, 200.0, false)
	_check(
		wolf_text._paragraph_cache.size() > 0,
		"WolfText paragraph cache is populated before teardown"
	)
	if not viewport.size_changed.is_connected(probe._update_safe_insets):
		viewport.size_changed.connect(probe._update_safe_insets)
	_check(
		viewport.size_changed.is_connected(probe._update_safe_insets),
		"viewport.size_changed is connected before teardown"
	)
	probe._exit_tree()
	_check(
		not viewport.size_changed.is_connected(probe._update_safe_insets),
		"_exit_tree disconnects viewport.size_changed"
	)
	_check(
		wolf_text._paragraph_cache.is_empty(),
		"_exit_tree clears WolfText paragraph cache"
	)
	root.remove_child(probe)
	probe.queue_free()


func _check_frozen_capture_overlay_lifecycle() -> void:
	var probe := _Probe.new()
	root.add_child(probe)
	var filter_layer = load("res://scripts/DisplayFilterLayer.gd").new()
	filter_layer.setup("")
	var feedback = load("res://scripts/TouchFeedback.gd").new()
	feedback.setup(true)
	var dock = load("res://scripts/QuickDock.gd").new()
	dock.setup(null, null, true)
	probe.add_child(filter_layer)
	probe.add_child(feedback)
	probe.add_child(dock)
	probe.set("_display_filter", filter_layer)
	probe.set("_touch_feedback", feedback)
	probe.set("_quick_dock", dock)

	filter_layer.set_filter_mode(1)
	probe._hide_overlays_for_frozen_capture()
	_check(
		not filter_layer.visible and not feedback.visible and not dock.visible,
		"frozen capture hides all three visible overlays"
	)
	probe._hide_overlays_for_frozen_capture()
	_check(
		(probe.get("_frozen_capture_hidden_overlays") as Array).size() == 3
			and not filter_layer.visible
			and not feedback.visible
			and not dock.visible,
		"repeated frozen capture hide is idempotent and keeps original set"
	)

	filter_layer.set_filter_mode(0)
	dock.set_runtime_available(false)
	probe._restore_frozen_capture_overlays()
	_check(
		not filter_layer.visible and feedback.visible and not dock.visible,
		"restore keeps filter-mode-0 filter and disabled dock hidden"
	)
	_check(
		(probe.get("_frozen_capture_hidden_overlays") as Array).is_empty(),
		"restore clears the recorded hidden overlay list"
	)

	feedback.visible = false
	probe._restore_frozen_capture_overlays()
	_check(
		not feedback.visible and not filter_layer.visible and not dock.visible,
		"second restore after later state change does not re-show overlays"
	)

	feedback.visible = false
	filter_layer.set_filter_mode(0)
	dock.visible = false
	probe._hide_overlays_for_frozen_capture()
	probe._restore_frozen_capture_overlays()
	_check(
		not filter_layer.visible and not feedback.visible and not dock.visible,
		"overlays already hidden before capture stay hidden after restore"
	)

	filter_layer.set_filter_mode(2)
	feedback.visible = true
	dock.set_runtime_available(true)
	probe._hide_overlays_for_frozen_capture()
	RenderingServer.frame_post_draw.connect(
		probe._restore_frozen_capture_overlays, CONNECT_ONE_SHOT
	)
	_check(
		RenderingServer.frame_post_draw.is_connected(probe._restore_frozen_capture_overlays),
		"pending frame_post_draw restore callback is connected before release"
	)
	probe._freeze_viewport = SubViewport.new()
	probe.add_child(probe._freeze_viewport)
	probe.frozen_texture = ImageTexture.create_from_image(
		Image.create(2, 2, false, Image.FORMAT_RGBA8)
	)
	probe._release_freeze_viewport()
	_check(
		not RenderingServer.frame_post_draw.is_connected(probe._restore_frozen_capture_overlays),
		"_release_freeze_viewport disconnects pending frame_post_draw callback"
	)
	_check(
		filter_layer.visible
			and feedback.visible
			and dock.visible
			and (probe.get("_frozen_capture_hidden_overlays") as Array).is_empty(),
		"_release_freeze_viewport restores overlays still logically visible"
	)
	_check(
		probe._freeze_viewport == null and probe.frozen_texture == null,
		"_release_freeze_viewport clears viewport and frozen texture"
	)

	probe._hide_overlays_for_frozen_capture()
	RenderingServer.frame_post_draw.connect(
		probe._restore_frozen_capture_overlays, CONNECT_ONE_SHOT
	)
	probe._clear_frozen_frame()
	_check(
		not RenderingServer.frame_post_draw.is_connected(probe._restore_frozen_capture_overlays)
			and filter_layer.visible
			and feedback.visible
			and dock.visible,
		"_clear_frozen_frame disconnects pending restore and restores overlays"
	)

	if RenderingServer.frame_post_draw.is_connected(probe._restore_frozen_capture_overlays):
		RenderingServer.frame_post_draw.disconnect(probe._restore_frozen_capture_overlays)
	root.remove_child(probe)
	probe.queue_free()


func _check_log_sanitization() -> void:
	var probe := _Probe.new()
	var raw := "C:\\Users\\alice\\AppData\\Roaming\\Godot\\app_userdata\\save.sav"
	var clean: String = probe._sanitize_log_text(raw)
	_check(
		clean.contains("<HOME>") and not clean.contains("alice"),
		"_sanitize_log_text removes the Windows home directory"
	)

	var recorder := _CaptureRecorder.new()
	probe._flight_recorder = recorder
	probe._record_flight("load", raw)
	_check(
		recorder.details.size() == 1
		and recorder.details[0].contains("<HOME>")
		and not recorder.details[0].contains("alice"),
		"_record_flight sanitizes path details"
	)
	probe.free()


func _check_ios_picker_pause() -> void:
	var probe := _Probe.new()
	root.add_child(probe)
	var fake := _FrameCounterWolf.new()
	probe.wolf = fake
	probe._ios_picker_mode = "import"
	probe._physics_process(1.0 / 60.0)
	_check(fake.frames == 0, "the iOS picker freezes the game tick")
	probe._ios_picker_mode = ""
	probe.wolf = null
	root.remove_child(probe)
	probe.queue_free()


func _make_solid_rgba8(size: Vector2i, r: int, g: int, b: int, a: int) -> PackedByteArray:
	var bytes := PackedByteArray()
	bytes.resize(size.x * size.y * 4)
	for i in range(0, bytes.size(), 4):
		bytes[i] = r
		bytes[i + 1] = g
		bytes[i + 2] = b
		bytes[i + 3] = a
	return bytes


func _check_single_page_atlas_scratch_reuse() -> void:
	var probe := _Probe.new()
	var fake := _SinglePageAtlasWolf.new()
	probe.wolf = fake

	fake.generation = 1
	fake.size = Vector2i(4, 4)
	fake.pixels = _make_solid_rgba8(fake.size, 255, 0, 0, 255)
	probe._sync_atlas()
	var first_image: Image = probe.atlas_scratch_image
	_check(
		first_image != null
			and first_image.get_size() == Vector2i(4, 4)
			and first_image.get_format() == Image.FORMAT_RGBA8
			and first_image.get_pixel(0, 0).is_equal_approx(Color(1.0, 0.0, 0.0, 1.0)),
		"single-page atlas creates initial RGBA8 scratch image"
	)

	fake.generation = 2
	fake.pixels = _make_solid_rgba8(fake.size, 0, 255, 0, 255)
	probe._sync_atlas()
	_check(
		probe.atlas_scratch_image == first_image
			and probe.atlas_scratch_image.get_pixel(0, 0).is_equal_approx(
				Color(0.0, 1.0, 0.0, 1.0)
			),
		"single-page atlas reuses scratch image via set_data when size and format match"
	)

	fake.generation = 3
	fake.size = Vector2i(8, 4)
	fake.pixels = _make_solid_rgba8(fake.size, 0, 0, 255, 255)
	probe._sync_atlas()
	var resized_image: Image = probe.atlas_scratch_image
	_check(
		resized_image != null
			and resized_image != first_image
			and resized_image.get_size() == Vector2i(8, 4)
			and resized_image.get_pixel(0, 0).is_equal_approx(Color(0.0, 0.0, 1.0, 1.0)),
		"single-page atlas recreates scratch image when dimensions change"
	)

	var wrong_format := Image.create_empty(8, 4, false, Image.FORMAT_RGB8)
	probe.atlas_scratch_image = wrong_format
	fake.generation = 4
	fake.pixels = _make_solid_rgba8(fake.size, 255, 255, 0, 255)
	probe._sync_atlas()
	_check(
		probe.atlas_scratch_image != null
			and probe.atlas_scratch_image != wrong_format
			and probe.atlas_scratch_image.get_format() == Image.FORMAT_RGBA8
			and probe.atlas_scratch_image.get_pixel(0, 0).is_equal_approx(
				Color(1.0, 1.0, 0.0, 1.0)
			),
		"single-page atlas recreates scratch image when format differs"
	)

	probe.wolf = null
	probe.free()


func _check_diagnostics_read_only() -> void:
	var wolf := WolfGame.new()
	if not wolf.open(data_root):
		_check(false, "WolfGame.open for diagnostics (" + data_root + ")")
		return
	var packet: Dictionary = wolf.frame()
	var diagnostics: Variant = packet.get("diagnostics", null)
	_check(
		diagnostics is Array and (diagnostics as Array).is_read_only(),
		"packet diagnostics array is read-only"
	)
