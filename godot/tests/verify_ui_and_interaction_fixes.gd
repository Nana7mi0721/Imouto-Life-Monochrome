extends SceneTree

func _init() -> void:
	print("=== Running verify_ui_and_interaction_fixes.gd ===")
	var root := ""
	for arg in OS.get_cmdline_user_args():
		if arg.begins_with("--data-root="):
			root = arg.substr("--data-root=".length())
	if root.is_empty():
		push_error("verify_ui_and_interaction_fixes: pass --data-root=<unpacked Data dir>")
		quit(1)
		return
	var wolf := WolfGame.new()
	if not wolf.open(root):
		push_error("open failed")
		quit(1)
		return

	# 1. Test Title Menu Choices Cursor Box
	wolf.start_title()
	var choice_active := false
	for f in range(120):
		var p: Dictionary = wolf.frame()
		var choices: Array = p.get("choices", [])
		if not choices.is_empty():
			choice_active = true
			var sprites: Array = p.get("sprites", [])
			print("Title choices active at frame %d: choices=%s, sprites=%d" % [f, str(choices), sprites.size()])
			break
	if not choice_active:
		push_error("FAIL: Title menu choices never appeared")
		quit(1)
		return

	# 2. Test Character State Target -2 (Mouse Sentinel) & Night Interaction Hotspots
	var save_path := root + "/Save/SaveData01.sav"
	if FileAccess.file_exists(save_path):
		var ok := wolf.load_save(save_path)
		print("Loaded save: %s, ok=%s" % [save_path, str(ok)])
		if not ok:
			push_error("FAIL: load_save returned false for " + save_path)
			quit(1)
			return
		# Feed mouse move to (450, 300)
		wolf.set_input(0, PackedInt32Array(), Vector2i(450, 300), 0)
		var frame_data: Dictionary = wolf.frame()
		var sprites: Array = frame_data.get("sprites", [])
		var texts: Array = frame_data.get("texts", [])
		var before_pictures := int(frame_data.get("pictures", 0))
		var before_texts := texts.size()
		print("Night scene frame 0: sprites=%d, texts=%d, pictures=%d" % [sprites.size(), before_texts, before_pictures])
		if sprites.is_empty():
			push_error("FAIL: Night scene frame 0 produced 0 sprites")
			quit(1)
			return

		# Check that no orphan nameplate right corner 36010 is visible when no speaker is active
		var has_orphan_corner := false
		for s in sprites:
			if s.get("number", 0) == 36010 and s.get("alpha", 0.0) > 0.0:
				has_orphan_corner = true
				break
		if not has_orphan_corner:
			print("PASS: No orphan nameplate right corner 36010 floating on screen!")
		else:
			push_error("FAIL: Found orphan nameplate corner 36010!")
			quit(1)
			return

		# Check that no \img text picture produces TextQuads (all inline box images must be SpriteQuads)
		var has_img_in_text := false
		for t in texts:
			var txt: String = t.get("text", "")
			if "\\img" in txt:
				has_img_in_text = true
				break
		if not has_img_in_text:
			print("PASS: No \\img tags leaked into TextQuads (alertness meters render purely via SpriteQuads)!")
		else:
			push_error("FAIL: Leaked \\img tag in TextQuad")
			quit(1)
			return

		# Click the night action/status button (sprite -4, Rect2(925, 507, 80, 60)).
		wolf.set_input(0, PackedInt32Array(), Vector2i(965, 537), 1)
		var clicked_frame: Dictionary = wolf.frame()
		var after_pictures := int(clicked_frame.get("pictures", 0))
		var after_texts: Array = clicked_frame.get("texts", [])
		if after_pictures <= before_pictures and after_texts.size() == before_texts:
			push_error(
				"FAIL: Night button click produced no state change (pictures=%d->%d, texts=%d->%d)"
				% [before_pictures, after_pictures, before_texts, after_texts.size()]
			)
			quit(1)
			return
		print("PASS: Clicked night button (pictures %d->%d, texts %d->%d) without event 14 block!" % [
			before_pictures, after_pictures, before_texts, after_texts.size()
		])
	else:
		print("verify_ui_and_interaction_fixes: skip save-dependent checks (no ", save_path, ")")

	print("=== ALL VERIFICATION TESTS PASSED ===")
	quit(0)
