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
	if _check_transition_snapshot_once() != 0:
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
