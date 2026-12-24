extends SceneTree

## Headless P0 smoke test: load the GDExtension, start the title menu, run frames.
##
##   godot --headless --path godot --script res://tests/smoke.gd -- \
##       --data-root=/absolute/path/to/work/Data
##
## Exits 0 when the runtime produced pictures; 1 otherwise. This catches extension
## load failures, data-root mistakes and a VM that never reaches the title menu.

class _FrozenSnapshotProbe extends "res://scripts/GameView.gd":
	var capture_count := 0

	func _capture_frozen_frame() -> void:
		capture_count += 1
		var image := Image.create(1, 1, false, Image.FORMAT_RGBA8)
		frozen_texture = ImageTexture.create_from_image(image)


class _AtlasSyncMockWolf:
	var calls_atlas_len := 0
	var calls_page_count := 0
	var calls_page_revision := 0
	var sized_requests: Array[Vector2i] = []
	var ack_calls := 0
	var generation := 1
	var revision := 1
	var content_size := Vector2i(256, 256)
	var oversized := false
	var fill_byte := 0x11
	var corrupt_next_pixels := false
	var trim_calls := 0
	var prewarm_calls := 0

	func atlas_len() -> int:
		calls_atlas_len += 1
		return generation

	func atlas_page_count() -> int:
		calls_page_count += 1
		return 1

	func atlas_page_revision(_page: int) -> int:
		calls_page_revision += 1
		return revision

	func atlas_page_size(_page: int) -> Vector2i:
		return content_size

	func atlas_page_is_oversized(_page: int) -> bool:
		return oversized

	func atlas_page_pixels(_page: int) -> PackedByteArray:
		var out := PackedByteArray()
		out.resize(content_size.x * content_size.y * 4)
		out.fill(fill_byte)
		return out

	func atlas_page_pixels_sized(_page: int, width: int, height: int) -> PackedByteArray:
		sized_requests.append(Vector2i(width, height))
		var out := PackedByteArray()
		if corrupt_next_pixels:
			corrupt_next_pixels = false
			out.resize(maxi(0, width * height * 4 - 4))
		else:
			out.resize(width * height * 4)
		out.fill(fill_byte)
		return out

	func ack_atlas_page_uploaded(_page: int, _revision: int) -> bool:
		ack_calls += 1
		return true

	func trim_memory_caches() -> void:
		trim_calls += 1

	func prewarm_draw() -> void:
		prewarm_calls += 1

	func reset_calls() -> void:
		calls_atlas_len = 0
		calls_page_count = 0
		calls_page_revision = 0
		sized_requests.clear()
		ack_calls = 0


func _init() -> void:
	if _check_sensor_landscape() != 0:
		quit(1)
		return
	if _check_version_fallback() != 0:
		quit(1)
		return
	if _check_overlay_batch() != 0:
		quit(1)
		return
	if _check_frozen_overlay_visibility() != 0:
		quit(1)
		return
	if _check_transition_snapshot_once() != 0:
		quit(1)
		return
	if _check_atlas_sync_tiers() != 0:
		quit(1)
		return

	var root := ""
	for arg in OS.get_cmdline_user_args():
		if arg.begins_with("--data-root="):
			root = arg.substr("--data-root=".length())
	if root.is_empty():
		push_error("smoke: pass --data-root=<unpacked Data dir>")
		quit(1)
		return

	var wolf := WolfGame.new()
	if not wolf.open(root):
		push_error("smoke: open failed: " + root)
		quit(1)
		return
	if not wolf.start_title():
		push_error("smoke: start_title failed")
		quit(1)
		return
	if not wolf.has_method("trim_memory_caches"):
		push_error("smoke: WolfGame.trim_memory_caches is missing")
		quit(1)
		return
	wolf.call("trim_memory_caches")
	print("smoke: memory_trim_api=ok")

	var max_pictures := 0
	var max_sprites := 0
	var max_texts := 0
	for _i in range(240):
		var packet: Dictionary = wolf.frame()
		max_pictures = maxi(max_pictures, int(packet.get("pictures", 0)))
		max_sprites = maxi(max_sprites, packet.get("sprites", []).size())
		max_texts = maxi(max_texts, packet.get("texts", []).size())
	print("smoke: pictures=", max_pictures, " sprites=", max_sprites, " texts=", max_texts)
	if max_pictures <= 0 or max_sprites <= 0:
		push_error("smoke: the title menu produced no drawable pictures")
		quit(1)
		return
	quit(0)


func _check_sensor_landscape() -> int:
	var orientation := int(ProjectSettings.get_setting(
		"display/window/handheld/orientation", -1
	))
	if orientation != DisplayServer.SCREEN_SENSOR_LANDSCAPE:
		push_error(
			"smoke: display/window/handheld/orientation=%d, expected %d"
			% [orientation, DisplayServer.SCREEN_SENSOR_LANDSCAPE]
		)
		return 1
	print("smoke: handheld_orientation=sensor_landscape")
	return 0


func _check_version_fallback() -> int:
	var script: Script = load("res://scripts/GameView.gd")
	if script == null:
		push_error("smoke: cannot load GameView.gd for the version check")
		return 1
	var constants: Dictionary = script.get_script_constant_map()
	var fallback := str(constants.get("APP_VERSION_FALLBACK", ""))
	if fallback.is_empty():
		push_error("smoke: GameView.gd has no APP_VERSION_FALLBACK")
		return 1

	var cargo_path := ProjectSettings.globalize_path("res://").path_join(
		"../Cargo.toml"
	).simplify_path()
	var cargo := FileAccess.open(cargo_path, FileAccess.READ)
	if cargo == null:
		push_error("smoke: cannot read Cargo.toml at " + cargo_path)
		return 1
	var cargo_text := cargo.get_as_text()
	cargo.close()

	var cargo_version := ""
	var in_workspace_package := false
	for raw_line in cargo_text.split("\n"):
		var line := raw_line.strip_edges()
		if line.begins_with("["):
			in_workspace_package = line == "[workspace.package]"
			continue
		if not in_workspace_package or not line.begins_with("version"):
			continue
		var parts := line.split("=", true, 1)
		if parts.size() == 2 and parts[0].strip_edges() == "version":
			cargo_version = parts[1].strip_edges().trim_prefix("\"").trim_suffix("\"")
			break

	if cargo_version.is_empty():
		push_error("smoke: Cargo.toml has no [workspace.package].version")
		return 1
	if fallback != cargo_version:
		push_error(
			"smoke: APP_VERSION_FALLBACK=%s, Cargo.toml workspace version=%s"
			% [fallback, cargo_version]
		)
		return 1
	print("smoke: app_version_fallback=", fallback)
	return 0


func _check_overlay_batch() -> int:
	var view := _FrozenSnapshotProbe.new()
	var batches: Array[Dictionary] = [{
		"blend": 3,
		"items": [],
		"overlays": [],
	}]
	var overlays := [{
		"kind": "colour",
		"color": Color.WHITE,
		"alpha": 0.5,
	}]
	view._append_overlay_batch(batches, overlays)
	if (
		batches.size() != 2
		or int(batches[-1]["blend"]) != 0
		or not batches[-1]["items"].is_empty()
		or batches[-1]["overlays"] != overlays
	):
		push_error("smoke: overlays must get a normal-blend batch after a mixed sprite")
		view.free()
		return 1

	var normal: Array[Dictionary] = [{
		"blend": 0,
		"items": [],
		"overlays": [],
	}]
	view._append_overlay_batch(normal, overlays)
	if (
		normal.size() != 1
		or not normal[0]["items"].is_empty()
		or normal[0]["overlays"] != overlays
	):
		push_error("smoke: overlays should reuse a final normal-blend batch")
		view.free()
		return 1

	print("smoke: overlay_normal_batch=ok")
	view.free()
	return 0


func _check_frozen_overlay_visibility() -> int:
	var view := _FrozenSnapshotProbe.new()
	var filter: Control = load("res://scripts/DisplayFilterLayer.gd").new()
	var feedback: CanvasItem = load("res://scripts/TouchFeedback.gd").new()
	var dock: Control = load("res://scripts/QuickDock.gd").new()
	filter.visible = true
	feedback.visible = true
	dock.visible = false
	view.set("_display_filter", filter)
	view.set("_touch_feedback", feedback)
	view.set("_quick_dock", dock)
	view.call("_hide_overlays_for_frozen_capture")
	if filter.visible or feedback.visible or dock.visible:
		push_error("smoke: frozen capture must hide only currently visible overlays")
		filter.free()
		feedback.free()
		dock.free()
		view.free()
		return 1
	if (view.get("_frozen_capture_hidden_overlays") as Array).size() != 2:
		push_error("smoke: frozen capture must retain the original hidden-state set")
		filter.free()
		feedback.free()
		dock.free()
		view.free()
		return 1
	view.call("_restore_frozen_capture_overlays")
	if not filter.visible or not feedback.visible or dock.visible:
		push_error("smoke: frozen capture must restore only overlays that were visible")
		filter.free()
		feedback.free()
		dock.free()
		view.free()
		return 1
	filter.free()
	feedback.free()
	dock.free()
	view.free()
	return 0


func _check_transition_snapshot_once() -> int:
	var view := _FrozenSnapshotProbe.new()
	var frozen_overlay := [{"kind": "frozen"}]
	view._update_frozen_frame({
		"freeze": true,
		"transition_active": true,
		"overlays": frozen_overlay,
	})
	if view.capture_count != 1 or view.frozen_texture == null:
		push_error("smoke: the first freeze must capture exactly once")
		view.free()
		return 1

	var frozen := view.frozen_texture
	for _i in range(600):
		view._update_frozen_frame({
			"transition_active": true,
			"overlays": frozen_overlay,
		})
	if view.capture_count != 1 or view.frozen_texture != frozen:
		push_error("smoke: transition_active frames must reuse the frozen texture")
		view.free()
		return 1

	view._update_frozen_frame({"transition_active": false, "overlays": []})
	if view.frozen_texture != null:
		push_error("smoke: the frozen texture must be released after the transition")
		view.free()
		return 1

	view._update_frozen_frame({
		"freeze": true,
		"transition_active": true,
		"overlays": frozen_overlay,
	})
	if view.capture_count != 2:
		push_error("smoke: a new transition must be allowed one new freeze capture")
		view.free()
		return 1

	print("smoke: transition_freeze_captures=", view.capture_count)
	view.free()
	return 0


func _check_atlas_sync_tiers() -> int:
	var view := _FrozenSnapshotProbe.new()
	var wolf := _AtlasSyncMockWolf.new()
	view.set("wolf", wolf)
	view.set("log_perf", true)

	view.call("_sync_atlas")
	if (
		view.atlas_textures.size() != 1
		or view.atlas_textures[0] == null
		or view.atlas_pixel_sizes[0] != Vector2i(1024, 512)
	):
		push_error("smoke: 256x256 content must allocate the 1024x512 texture tier")
		view.free()
		return 1
	if wolf.sized_requests != [Vector2i(1024, 512)]:
		push_error("smoke: fixed tier upload must request sized pixels: %s" % [wolf.sized_requests])
		view.free()
		return 1
	if int(view.get("perf_spike_sync_copy_bytes")) != 1024 * 512 * 4:
		push_error("smoke: spike copy byte counter must match the uploaded tier")
		view.free()
		return 1
	if int(view.get("perf_spike_upload_rebuilds")) != 1:
		push_error("smoke: first atlas upload must record one texture build")
		view.free()
		return 1
	var first_tex: ImageTexture = view.atlas_textures[0]
	var first_image: Image = view.atlas_scratch_image

	wolf.content_size = Vector2i(1024, 512)
	wolf.revision += 1
	wolf.generation += 1
	wolf.reset_calls()
	view.call("_sync_atlas")
	if view.atlas_textures[0] != first_tex or view.atlas_scratch_image != first_image:
		push_error("smoke: same-tier content growth must reuse the texture and shared Image buffer")
		view.free()
		return 1
	if int(view.get("perf_spike_upload_rebuilds")) != 0 or int(view.get("perf_spike_page_resizes")) != 0:
		push_error("smoke: same-tier growth must not rebuild or resize the GPU texture")
		view.free()
		return 1

	wolf.content_size = Vector2i(1024, 768)
	wolf.revision += 1
	wolf.generation += 1
	wolf.sized_requests.clear()
	view.call("_sync_atlas")
	if (
		view.atlas_textures[0] == first_tex
		or view.atlas_pixel_sizes[0] != Vector2i(1024, 1024)
		or wolf.sized_requests != [Vector2i(1024, 1024)]
	):
		push_error("smoke: content past 512 rows must resize once to the 1024x1024 tier")
		view.free()
		return 1
	if int(view.get("perf_spike_page_resizes")) != 1 or int(view.get("perf_spike_upload_rebuilds")) != 1:
		push_error("smoke: tier resize must report one page resize and one rebuild")
		view.free()
		return 1

	# Same-size dedicated 1024x576 pages must reuse the GPU texture via update()
	# instead of rebuilding on every eviction, and must not evict the 1024x512
	# scratch buffer from the per-size pool.
	wolf.oversized = true
	wolf.content_size = Vector2i(1024, 576)
	wolf.revision += 1
	wolf.generation += 1
	view.call("_sync_atlas")
	var dedicated_tex: ImageTexture = view.atlas_textures[0]
	if (
		dedicated_tex == null
		or view.atlas_pixel_sizes[0] != Vector2i(1024, 576)
		or int(view.get("perf_spike_upload_rebuilds")) != 1
	):
		push_error("smoke: switching a page slot to 1024x576 dedicated must resize once")
		view.free()
		return 1

	wolf.fill_byte = 0x22
	wolf.revision += 1
	wolf.generation += 1
	view.call("_sync_atlas")
	if (
		view.atlas_textures[0] != dedicated_tex
		or int(view.get("perf_spike_upload_rebuilds")) != 0
		or int(view.get("perf_spike_page_resizes")) != 0
	):
		push_error("smoke: replacing a 1024x576 dedicated page with 1024x576 must reuse ImageTexture.update()")
		view.free()
		return 1

	wolf.oversized = false
	wolf.content_size = Vector2i(1024, 512)
	wolf.revision += 1
	wolf.generation += 1
	view.call("_sync_atlas")
	if view.atlas_scratch_image != first_image:
		push_error("smoke: returning to 1024x512 must reuse the pooled scratch Image")
		view.free()
		return 1

	wolf.oversized = false
	wolf.content_size = Vector2i(1024, 768)
	wolf.revision += 1
	wolf.generation += 1
	view.call("_sync_atlas")

	wolf.corrupt_next_pixels = true
	wolf.revision += 1
	wolf.generation += 1
	var bad_generation := wolf.generation
	view.call("_sync_atlas")
	if int(view.atlas_len) == bad_generation or view.atlas_texture != null:
		push_error("smoke: malformed atlas page must not commit its generation")
		view.free()
		return 1
	view.call("_sync_atlas")
	if int(view.atlas_len) != bad_generation or view.atlas_texture == null:
		push_error("smoke: corrected atlas page must upload on the next sync")
		view.free()
		return 1

	wolf.reset_calls()
	view.call("_sync_atlas")
	if wolf.calls_atlas_len != 1 or wolf.calls_page_count != 0 or wolf.calls_page_revision != 0:
		push_error(
			"smoke: unchanged atlas must early-out after one atlas_len() call (len=%d count=%d rev=%d)"
			% [wolf.calls_atlas_len, wolf.calls_page_count, wolf.calls_page_revision]
		)
		view.free()
		return 1

	wolf.trim_calls = 0
	wolf.prewarm_calls = 0
	view.call("_notification", Node.NOTIFICATION_OS_MEMORY_WARNING)
	if (
		wolf.trim_calls != 1
		or wolf.prewarm_calls != 1
		or view.atlas_texture == null
	):
		push_error("smoke: foreground memory warning must trim then restore the render caches")
		view.free()
		return 1

	view.set("_app_audio_paused", true)
	wolf.trim_calls = 0
	wolf.prewarm_calls = 0
	view.call("_notification", Node.NOTIFICATION_OS_MEMORY_WARNING)
	if wolf.trim_calls != 1 or wolf.prewarm_calls != 0 or view.atlas_texture != null:
		push_error("smoke: background memory warning must only trim caches")
		view.free()
		return 1

	print("smoke: atlas_sync_tiers=ok")
	view.free()
	return 0
