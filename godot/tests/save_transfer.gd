extends SceneTree

## Headless round-trip for the title-page save import/export helpers.
##
##   godot --headless --path godot --script res://tests/save_transfer.gd -- \
##       --root=<absolute scratch directory>
##
## No FileDialog is opened: the test drives the same export/validation/import
## functions the native picker callbacks use, then checks button-only hit tests.

class _TransferProbe extends "res://scripts/GameView.gd":
	var fake_title := true
	var fake_save_ui := true

	func _save_transfer_visible() -> bool:
		return fake_title and fake_save_ui


class _BgResumeMockWolf:
	var at_title_flag := false
	var save_ui_flag := false
	var last_load_request := ""
	var save_settings_calls := 0

	func is_open() -> bool:
		return true

	func at_title() -> bool:
		return at_title_flag

	func save_ui_active() -> bool:
		return save_ui_flag

	func save_to(path: String) -> bool:
		var f := FileAccess.open(path, FileAccess.WRITE)
		if f == null:
			return false
		f.store_buffer("BG_RESUME_VALID_PAYLOAD".to_utf8_buffer())
		f.close()
		return true

	func validate_save_bytes(bytes: PackedByteArray) -> bool:
		return bytes.size() > 0

	func request_load(path: String) -> bool:
		last_load_request = path
		return true

	func save_settings() -> void:
		save_settings_calls += 1


class _FakeFrontendConfig extends RefCounted:
	var save_calls := 0

	func save_config() -> void:
		save_calls += 1


class _PartialFailTransferProbe extends _TransferProbe:
	var fail_import_file := ""
	var fail_restore_file := ""

	func _replace_file_atomic(tmp_path: String, dst_path: String, sandboxed: bool = true) -> Error:
		var file_name := dst_path.get_file()
		if tmp_path.ends_with(".import-tmp") and not fail_import_file.is_empty() and file_name == fail_import_file:
			return ERR_FILE_CANT_WRITE
		if (
			tmp_path.ends_with(".tmp")
			and not dst_path.contains("Save-backup-")
			and not fail_restore_file.is_empty()
			and file_name == fail_restore_file
		):
			return ERR_FILE_CANT_WRITE
		return super._replace_file_atomic(tmp_path, dst_path, sandboxed)


const NOTICE_RECT := Rect2(716.0, 96.0, 276.0, 216.0)
const IMPORT_RECT := Rect2(800.0, 330.0, 90.0, 70.0)
const EXPORT_RECT := Rect2(898.0, 330.0, 90.0, 70.0)

var failures := 0


func _init() -> void:
	var root := ""
	var data_root := ""
	for arg in OS.get_cmdline_user_args():
		if arg.begins_with("--root="):
			root = arg.substr("--root=".length())
		elif arg.begins_with("--data-root="):
			data_root = arg.substr("--data-root=".length())
	if root.is_empty():
		root = ProjectSettings.globalize_path("res://../work/out/save_transfer_test").simplify_path()
	root = root.replace("\\", "/").trim_suffix("/")
	if not root.contains("save_transfer_test"):
		push_error("save_transfer: refusing to clean unexpected root " + root)
		quit(1)
		return
	_remove_tree(root)
	DirAccess.make_dir_recursive_absolute(root)

	_check_button_hit_tests()
	if (
		_check_zip_round_trip(root)
		and _check_zip_import_cancel(root)
		and _check_wolf_validate_save_bytes(root)
		and _check_direct_sav(root, data_root)
		and _check_security_hardening(root)
		and _check_bg_resume_lifecycle_and_mtime(root)
		and _check_skip_wolf_settings_after_import(root)
		and _check_replace_file_atomic_fallback(root)
		and _check_rollback_and_case_canonicalization(root)
	):
		print("save_transfer: zip/sav export/import/button checks=ok")
		quit(0)
	else:
		quit(1)
	_remove_tree(root)


func _check_button_hit_tests() -> void:
	var probe := _TransferProbe.new()
	_check(
		probe._save_transfer_button_at(IMPORT_RECT.get_center()) == "import",
		"import panel center selects import"
	)
	_check(
		probe._save_transfer_button_at(EXPORT_RECT.get_center()) == "export",
		"export panel center selects export"
	)
	_check(
		probe._save_transfer_button_at(Vector2(894.0, 365.0)).is_empty(),
		"the gap between the panels is not a hit"
	)
	_check(
		IMPORT_RECT.position.y >= NOTICE_RECT.end.y,
		"transfer panels start below the notice box"
	)
	_check(
		EXPORT_RECT.end.x <= NOTICE_RECT.end.x,
		"export panel stays under the notice's right edge"
	)
	_check(
		probe._default_save_archive_name().begins_with("ImoutoLife-saves-")
		and probe._default_save_archive_name().ends_with(".zip"),
		"default backup name has the documented shape"
	)
	_check(
		probe._is_document_uri("content://com.android.providers.downloads/document/1"),
		"Android SAF document URIs are recognised"
	)
	_check(
		not probe._is_document_uri("/storage/emulated/0/Download/saves.zip"),
		"ordinary filesystem paths are not treated as document URIs"
	)
	_check(
		probe._sav_target_filename("system") == "System.sav"
		and probe._sav_target_filename("slot1") == "SaveData01.sav"
		and probe._sav_target_filename("slot4") == "SaveData04.sav",
		"direct-save target actions map to exact save filenames"
	)

	probe.fake_save_ui = false
	_check(
		probe._save_transfer_button_at(IMPORT_RECT.get_center()).is_empty(),
		"buttons are hidden when the save page is closed"
	)
	probe.fake_save_ui = true
	probe.fake_title = false
	_check(
		probe._save_transfer_button_at(IMPORT_RECT.get_center()).is_empty(),
		"buttons are hidden on non-title save pages"
	)
	probe.free()


func _check_zip_round_trip(root: String) -> bool:
	var source_dir := root.path_join("source")
	var dest_dir := root.path_join("dest")
	var zip_path := root.path_join("backup.zip")
	DirAccess.make_dir_recursive_absolute(source_dir)
	DirAccess.make_dir_recursive_absolute(dest_dir)
	_write_file(source_dir.path_join("System.sav"), "new-system")
	_write_file(source_dir.path_join("SaveData01.sav"), "new-slot-one")
	_write_file(source_dir.path_join("notes.txt"), "do-not-export")

	var probe := _TransferProbe.new()
	probe.save_dir_override = source_dir
	var exported: Dictionary = probe._export_save_archive(zip_path)
	if not _check(bool(exported.get("ok", false)), "zip export succeeds"):
		probe.free()
		return false
	_check(int(exported.get("count", 0)) == 2, "zip export reports two .sav files")

	var reader := ZIPReader.new()
	_check(reader.open(zip_path) == OK, "exported zip opens")
	var files: PackedStringArray = reader.get_files()
	_check(files.has("manifest.txt"), "manifest.txt is present")
	_check(files.has("System.sav"), "System.sav is present")
	_check(files.has("SaveData01.sav"), "SaveData01.sav is present")
	_check(not files.has("notes.txt"), "unknown files are not exported")
	var manifest := reader.read_file("manifest.txt").get_string_from_utf8()
	reader.close()
	var view_constants: Dictionary = load("res://scripts/GameView.gd").get_script_constant_map()
	var app_version := str(view_constants.get("APP_VERSION_FALLBACK", ""))
	_check(
		not app_version.is_empty() and manifest.contains("version=" + app_version),
		"manifest contains the current app version"
	)
	_check(manifest.contains("created="), "manifest contains a timestamp")

	var validation: Dictionary = probe._validate_save_archive(zip_path)
	if not _check(bool(validation.get("ok", false)), "exported zip validates"):
		probe.free()
		return false
	var entries: Array = validation.get("entries", [])
	_check(entries.size() == 2, "validation returns both save payloads")
	_check(
		not bool(probe._normalise_save_archive_entry("../evil.sav").get("ok", false)),
		"path traversal is rejected"
	)
	_check(
		not bool(probe._normalise_save_archive_entry("folder/evil.sav").get("ok", false)),
		"nested archive paths are rejected"
	)
	_check(
		not bool(probe._normalise_save_archive_entry("evil.txt").get("ok", false)),
		"non-save payloads are rejected"
	)

	_write_file(dest_dir.path_join("System.sav"), "old-system")
	_write_file(dest_dir.path_join("SaveData01.sav"), "old-slot-one")
	_write_file(dest_dir.path_join("SaveData02.sav"), "old-slot-two")
	_write_file(dest_dir.path_join("keep.me"), "user-file")
	probe.save_dir_override = dest_dir
	var imported: Dictionary = probe._apply_save_import(zip_path, entries)
	if not _check(bool(imported.get("ok", false)), "zip import succeeds"):
		probe.free()
		return false
	_check(
		_read_file(dest_dir.path_join("System.sav")) == "new-system",
		"System.sav is replaced from the archive"
	)
	_check(
		_read_file(dest_dir.path_join("SaveData01.sav")) == "new-slot-one",
		"SaveData01.sav is replaced from the archive"
	)
	_check(
		not FileAccess.file_exists(dest_dir.path_join("SaveData02.sav")),
		"save slots absent from the archive are removed"
	)
	_check(
		_read_file(dest_dir.path_join("keep.me")) == "user-file",
		"unknown files inside the save directory are preserved"
	)
	var backup_dir := str(imported.get("backup", ""))
	_check(DirAccess.dir_exists_absolute(backup_dir), "a sibling backup directory exists")
	_check(
		_read_file(backup_dir.path_join("System.sav")) == "old-system",
		"backup keeps the pre-import System.sav"
	)
	_check(
		_read_file(backup_dir.path_join("SaveData02.sav")) == "old-slot-two",
		"backup keeps slots absent from the imported archive"
	)
	_check(
		_read_file(backup_dir.path_join("keep.me")) == "user-file",
		"backup copies unknown files too"
	)
	probe.free()
	_check(FileAccess.file_exists(zip_path), "source zip remains after import")
	return failures == 0


func _check_zip_import_cancel(root: String) -> bool:
	var case_root := root.path_join("cancel_case")
	var dest_dir := case_root.path_join("Save")
	DirAccess.make_dir_recursive_absolute(dest_dir)
	_write_file(dest_dir.path_join("System.sav"), "keep-system")
	_write_file(dest_dir.path_join("SaveData01.sav"), "keep-slot-one")

	var probe := _TransferProbe.new()
	probe.save_dir_override = dest_dir
	probe._save_transfer_pending_zip = root.path_join("backup.zip")
	probe._save_transfer_pending_entries = [{
		"name": "System.sav",
		"bytes": "replacement".to_utf8_buffer(),
	}]
	probe._save_transfer_pending_remove_absent = true
	probe._show_save_import_confirm("导入存档备份", "test")
	probe._modal_layer.focus_index = 1
	probe._activate_modal_focus()

	var ok := _check(
		probe._save_transfer_pending_zip.is_empty()
		and probe._save_transfer_pending_entries.is_empty(),
		"cancelling the zip confirmation clears the pending import"
	)
	ok = _check(
		_read_file(dest_dir.path_join("System.sav")) == "keep-system",
		"cancelling the zip confirmation does not write System.sav"
	) and ok
	ok = _check(
		_read_file(dest_dir.path_join("SaveData01.sav")) == "keep-slot-one",
		"cancelling the zip confirmation preserves other slots"
	) and ok
	ok = _check(
		not _has_backup_dir(case_root),
		"cancelling the zip confirmation does not create a backup"
	) and ok
	probe.free()
	return ok


func _make_synthetic_valid_sav() -> PackedByteArray:
	var plain := PackedByteArray()
	# 20-byte plaintext header (seeds at 0, 3, 9 = 0; checksum at 2; magic at 6 = 0x55)
	for _i in range(0x14):
		plain.append(0)
	plain[6] = 0x55
	plain.append(0x19) # START_BYTE
	plain.append(1) # file_version u16 LE low (1)
	plain.append(0) # file_version u16 LE high
	plain.append(0)
	plain.append(0)
	plain.append(0)
	# SavePart1 (56 bytes) + SavePart2(file_version=1: 170 bytes)
	# + SavePart3 (20 + 4 + 1 = 25 bytes, with var6=1 LE)
	# + SavePart4 (82 bytes) + SavePart5 (2 bytes)
	for _i in range(56 + 170 + 20):
		plain.append(0)
	plain.append(1)
	plain.append(0)
	plain.append(0)
	plain.append(0)
	plain.append(0)
	for _i in range(82 + 2):
		plain.append(0)
	# VariableDatabase: unknown=0x6F, type_count=0
	plain.append(0x6F)
	for _i in range(4):
		plain.append(0)
	# SavePart7 (1 byte) + END_BYTE (0x19)
	plain.append(0)
	plain.append(0x19)
	var sum := 0
	for i in range(0x14, plain.size()):
		sum = (sum + plain[i]) & 0xFF
	plain[2] = sum

	# WolfSave 3-pass XOR involution with strides 1, 2, 5
	var buf := plain.duplicate()
	var seeds := [buf[0], buf[3], buf[9]]
	var strides := [1, 2, 5]
	for pass_idx in range(3):
		var state := int(seeds[pass_idx])
		var step := int(strides[pass_idx])
		var at := 0x14
		while at < buf.size():
			state = (state * 214013 + 2531011) & 0xFFFFFFFF
			var rand_val := (state >> 16) & 0x7FFF
			buf[at] = buf[at] ^ ((rand_val >> 12) & 0xFF)
			at += step
	return buf


func _check_wolf_validate_save_bytes(root: String) -> bool:
	var wolf := WolfGame.new()
	var valid_sav := _make_synthetic_valid_sav()
	_check(
		bool(wolf.validate_save_bytes(valid_sav)),
		"real WolfGame.validate_save_bytes accepts valid synthetic .sav without data_root"
	)

	var bad_sav := "not-a-valid-wolf-save".to_utf8_buffer()
	_check(
		not bool(wolf.validate_save_bytes(bad_sav)),
		"real WolfGame.validate_save_bytes rejects arbitrary non-save bytes"
	)

	var truncated_sav := valid_sav.slice(0, valid_sav.size() - 4)
	_check(
		not bool(wolf.validate_save_bytes(truncated_sav)),
		"real WolfGame.validate_save_bytes rejects truncated .sav bytes"
	)

	var probe := _TransferProbe.new()
	probe.wolf = wolf
	var check_dir := root.path_join("wolf_validate")
	DirAccess.make_dir_recursive_absolute(check_dir)

	var valid_path := check_dir.path_join("synthetic_ok.sav")
	_write_bytes(valid_path, valid_sav)
	var valid_inspected: Dictionary = probe._inspect_save_import_source(valid_path)
	_check(
		bool(valid_inspected.get("ok", false)) and str(valid_inspected.get("kind", "")) == "sav",
		"GameView._inspect_save_import_source accepts synthetic .sav with real WolfGame"
	)

	var bad_path := check_dir.path_join("synthetic_bad.sav")
	_write_bytes(bad_path, bad_sav)
	var bad_inspected: Dictionary = probe._inspect_save_import_source(bad_path)
	_check(
		not bool(bad_inspected.get("ok", false)),
		"GameView._inspect_save_import_source rejects corrupt .sav with real WolfGame"
	)

	var bad_zip_path := check_dir.path_join("bad_payload.zip")
	var bad_packer := ZIPPacker.new()
	_check(bad_packer.open(bad_zip_path) == OK, "create ZIP with corrupt .sav payload")
	bad_packer.start_file("SaveData01.sav")
	bad_packer.write_file(bad_sav)
	bad_packer.close_file()
	bad_packer.close()
	_check(
		not bool(probe._validate_save_archive(bad_zip_path).get("ok", false)),
		"GameView._validate_save_archive rejects ZIP containing corrupt .sav via real WolfGame"
	)

	var good_zip_path := check_dir.path_join("good_payload.zip")
	var good_packer := ZIPPacker.new()
	_check(good_packer.open(good_zip_path) == OK, "create ZIP with valid synthetic .sav payload")
	good_packer.start_file("SaveData01.sav")
	good_packer.write_file(valid_sav)
	good_packer.close_file()
	good_packer.close()
	_check(
		bool(probe._validate_save_archive(good_zip_path).get("ok", false)),
		"GameView._validate_save_archive accepts ZIP containing valid synthetic .sav via real WolfGame"
	)

	probe.wolf = null
	wolf = null
	probe.free()
	return failures == 0


func _check_direct_sav(root: String, data_root: String) -> bool:
	if data_root.is_empty():
		print("save_transfer: skip direct .sav check (no --data-root)")
		return true
	var source_path := data_root.path_join("Save/System.sav")
	if not FileAccess.file_exists(source_path):
		print("save_transfer: skip direct .sav check (no System.sav)")
		return true
	var dest_dir := root.path_join("direct_dest")
	DirAccess.make_dir_recursive_absolute(dest_dir)
	var wolf := WolfGame.new()
	if not wolf.open_with_save_dir(data_root, dest_dir):
		push_error("save_transfer: cannot open data root for direct .sav check")
		return false

	var probe := _TransferProbe.new()
	probe.wolf = wolf
	var inspected: Dictionary = probe._inspect_save_import_source(source_path)
	if not _check(
		bool(inspected.get("ok", false)) and str(inspected.get("kind", "")) == "sav",
		"a raw System.sav is recognised and validated"
	):
		probe.wolf = null
		wolf = null
		probe.free()
		return false
	var raw_bytes: PackedByteArray = inspected.get("bytes", PackedByteArray())
	_check(
		raw_bytes == FileAccess.get_file_as_bytes(source_path),
		"raw save bytes are retained for the target-slot import"
	)
	var invalid_path := root.path_join("not-a-save.sav")
	_write_file(invalid_path, "definitely-not-a-wolf-save")
	var invalid: Dictionary = probe._inspect_save_import_source(invalid_path)
	_check(
		not bool(invalid.get("ok", false)),
		"invalid .sav bytes are rejected before the target picker"
	)

	_write_file(dest_dir.path_join("System.sav"), "old-system")
	_write_file(dest_dir.path_join("SaveData02.sav"), "keep-slot-two")
	_write_file(dest_dir.path_join("notes.txt"), "keep-unknown")
	probe.save_dir_override = dest_dir
	var imported: Dictionary = probe._apply_save_import(
		source_path,
		[{"name": "System.sav", "bytes": raw_bytes}],
		false
	)
	if _check(bool(imported.get("ok", false)), "single .sav import succeeds"):
		_check(
			FileAccess.get_file_as_bytes(dest_dir.path_join("System.sav")) == raw_bytes,
			"single .sav replaces only the chosen target"
		)
		_check(
			_read_file(dest_dir.path_join("SaveData02.sav")) == "keep-slot-two",
			"single .sav import preserves other save slots"
		)
		_check(
			_read_file(dest_dir.path_join("notes.txt")) == "keep-unknown",
			"single .sav import preserves unknown files"
		)
		_check(
			DirAccess.dir_exists_absolute(str(imported.get("backup", ""))),
			"single .sav import creates a backup"
		)
	probe.wolf = null
	wolf = null
	probe.free()
	return failures == 0


func _make_synthetic_zip(
	flags: int,
	method: int,
	compressed: int,
	uncompressed: int,
	entry_name: String,
	tail_comment := PackedByteArray(),
	extra_dir_bytes := 0,
	corrupt_eocd_comment_len := false
) -> PackedByteArray:
	var name_bytes := entry_name.to_utf8_buffer()
	# Minimal central directory header (46 bytes + name_bytes)
	var cd := PackedByteArray()
	cd.resize(46 + name_bytes.size() + extra_dir_bytes)
	cd.fill(0)
	cd.encode_u32(0, 0x02014B50)
	cd.encode_u16(8, flags)
	cd.encode_u16(10, method)
	cd.encode_u32(20, compressed)
	cd.encode_u32(24, uncompressed)
	cd.encode_u16(28, name_bytes.size())
	for i in range(name_bytes.size()):
		cd[46 + i] = name_bytes[i]
	# Minimal local file header (30 bytes) as prefix so cd_offset > 0
	var local_hdr := PackedByteArray()
	local_hdr.resize(30)
	local_hdr.fill(0)
	local_hdr.encode_u32(0, 0x04034B50)
	var cd_offset := local_hdr.size()
	var eocd := PackedByteArray()
	eocd.resize(22 + tail_comment.size())
	eocd.fill(0)
	eocd.encode_u32(0, 0x06054B50)
	eocd.encode_u16(8, 1)
	eocd.encode_u16(10, 1)
	eocd.encode_u32(12, cd.size())
	eocd.encode_u32(16, cd_offset)
	eocd.encode_u16(20, tail_comment.size() + (1 if corrupt_eocd_comment_len else 0))
	for i in range(tail_comment.size()):
		eocd[22 + i] = tail_comment[i]
	var out := PackedByteArray()
	out.append_array(local_hdr)
	out.append_array(cd)
	out.append_array(eocd)
	return out


func _write_bytes(path: String, bytes: PackedByteArray) -> void:
	var file := FileAccess.open(path, FileAccess.WRITE)
	if file == null:
		push_error("save_transfer: cannot write bytes " + path)
		failures += 1
		return
	file.store_buffer(bytes)
	file.close()


func _check_security_hardening(root: String) -> bool:
	var sec_dir := root.path_join("security")
	DirAccess.make_dir_recursive_absolute(sec_dir)
	var probe := _TransferProbe.new()
	var view_constants: Dictionary = load("res://scripts/GameView.gd").get_script_constant_map()
	_check(
		int(view_constants.get("SAVE_ARCHIVE_MAX_BYTES", 0)) == 64 * 1024 * 1024,
		"SAVE_ARCHIVE_MAX_BYTES is tightened to 64 MiB"
	)

	# 1. Reserved DOS names, _ prefix, invalid chars, DEL, trailing space/dot.
	for bad_name in [
		"CON.sav",
		"con.sav",
		"NUL.sav",
		"PRN.sav",
		"AUX.sav",
		"COM1.sav",
		"LPT9.sav",
		"con.extra.sav",
		"_bg_resume.sav",
		"_private.sav",
		"bad<name.sav",
		"bad>name.sav",
		"bad\"name.sav",
		"bad|name.sav",
		"bad?name.sav",
		"bad*name.sav",
		"bad" + String.chr(0x7F) + ".sav",
		"SaveData01 .sav",
		"SaveData01..sav",
		"SaveData01.sav ",
		"SaveData01.sav.",
	]:
		_check(
			not bool(probe._normalise_save_archive_entry(bad_name).get("ok", false)),
			"rejects unsafe archive entry name: " + bad_name
		)

	# 2. Forged EOCD inside comment: real EOCD is still located if comment has PK\x05\x06,
	#    while corrupted comment_len EOCD is rejected.
	var forged_comment := PackedByteArray()
	forged_comment.resize(22)
	forged_comment.fill(0)
	forged_comment.encode_u32(0, 0x06054B50)
	forged_comment.encode_u16(10, 99)
	forged_comment.encode_u16(20, 99)
	var valid_with_forged_comment := _make_synthetic_zip(0, 0, 128, 128, "System.sav", forged_comment)
	var forged_comment_path := sec_dir.path_join("forged_comment.zip")
	_write_bytes(forged_comment_path, valid_with_forged_comment)
	_check(
		bool(probe._check_save_archive_limits(forged_comment_path).get("ok", false)),
		"real EOCD survives forged EOCD signature inside trailing comment"
	)

	var bad_comment_len_zip := _make_synthetic_zip(0, 0, 128, 128, "System.sav", PackedByteArray(), 0, true)
	var bad_comment_len_path := sec_dir.path_join("bad_comment_len.zip")
	_write_bytes(bad_comment_len_path, bad_comment_len_zip)
	_check(
		not bool(probe._check_save_archive_limits(bad_comment_len_path).get("ok", false)),
		"EOCD with mismatched comment length is rejected"
	)

	var trailing_dir_zip := _make_synthetic_zip(0, 0, 128, 128, "System.sav", PackedByteArray(), 8)
	var trailing_dir_path := sec_dir.path_join("trailing_dir.zip")
	_write_bytes(trailing_dir_path, trailing_dir_zip)
	_check(
		not bool(probe._check_save_archive_limits(trailing_dir_path).get("ok", false)),
		"central directory with trailing unconsumed bytes is rejected"
	)

	# 3. Encrypted, ZIP64, excessive compression ratio, and method!=0 compressed=0 uncompressed>0.
	var enc_path := sec_dir.path_join("encrypted.zip")
	_write_bytes(enc_path, _make_synthetic_zip(0x1, 8, 64, 128, "System.sav"))
	_check(not bool(probe._check_save_archive_limits(enc_path).get("ok", false)), "encrypted ZIP is rejected")

	var zip64_path := sec_dir.path_join("zip64.zip")
	_write_bytes(zip64_path, _make_synthetic_zip(0, 8, 0xFFFFFFFF, 128, "System.sav"))
	_check(not bool(probe._check_save_archive_limits(zip64_path).get("ok", false)), "ZIP64 archive is rejected")

	var ratio_path := sec_dir.path_join("ratio_bomb.zip")
	_write_bytes(ratio_path, _make_synthetic_zip(0, 8, 10, 10 * 2048 + 1, "System.sav"))
	_check(not bool(probe._check_save_archive_limits(ratio_path).get("ok", false)), "excessive compression ratio is rejected")

	var zero_comp_path := sec_dir.path_join("zero_comp.zip")
	_write_bytes(zero_comp_path, _make_synthetic_zip(0, 8, 0, 1024, "System.sav"))
	_check(
		not bool(probe._check_save_archive_limits(zero_comp_path).get("ok", false)),
		"deflated entry with compressed=0 and uncompressed>0 is rejected"
	)

	# 4. Single .sav > 32 MiB is rejected by _inspect_save_import_source().
	var big_sav_path := sec_dir.path_join("too_big.sav")
	var f := FileAccess.open(big_sav_path, FileAccess.WRITE)
	if f != null:
		f.store_buffer(PackedByteArray([0x57, 0x4F, 0x4C, 0x46]))
		f.seek(32 * 1024 * 1024)
		f.store_8(0x01)
		f.close()
	var big_res: Dictionary = probe._inspect_save_import_source(big_sav_path)
	_check(not bool(big_res.get("ok", false)), ">32 MiB single .sav import is rejected")

	probe.free()
	return failures == 0


func _check_bg_resume_lifecycle_and_mtime(root: String) -> bool:
	var bg_dir := root.path_join("bg_resume_dir")
	DirAccess.make_dir_recursive_absolute(bg_dir)
	var probe := _TransferProbe.new()
	probe.save_dir_override = bg_dir
	var mock_wolf := _BgResumeMockWolf.new()
	probe.wolf = mock_wolf

	# PAUSED writes _bg_resume.sav; RESUMED deletes it.
	probe._notification(Node.NOTIFICATION_APPLICATION_PAUSED)
	var bg_path := probe._bg_resume_path()
	_check(FileAccess.file_exists(bg_path), "APPLICATION_PAUSED writes _bg_resume.sav")
	probe._notification(Node.NOTIFICATION_APPLICATION_RESUMED)
	_check(not FileAccess.file_exists(bg_path), "APPLICATION_RESUMED deletes _bg_resume.sav")

	# _bg_resume.sav newer than normal saves -> offers bg_resume modal.
	_write_file(bg_dir.path_join("SaveData01.sav"), "older-save")
	OS.delay_msec(1100)
	probe._notification(Node.NOTIFICATION_APPLICATION_PAUSED)
	_check(FileAccess.file_exists(bg_path), "PAUSED writes fresh _bg_resume.sav")
	probe._bg_resume_checked = false
	probe._modal_kind = ""
	probe._maybe_offer_bg_resume_on_title()
	_check(probe._modal_kind == "bg_resume", "fresh _bg_resume.sav opens bg_resume modal")
	probe._close_modal()

	# R2-03: System.sav written strictly AFTER _bg_resume.sav (T+1 vs T) must NOT suppress bg_resume,
	# and PAUSED -> RESUMED while bg_resume modal is open must preserve _bg_resume.sav until confirmed.
	probe._notification(Node.NOTIFICATION_APPLICATION_PAUSED)
	_check(FileAccess.file_exists(bg_path), "PAUSED writes _bg_resume.sav before System.sav T+1 check")
	OS.delay_msec(1100)
	_write_file(bg_dir.path_join("System.sav"), "newer-system-settings")
	probe._bg_resume_checked = false
	probe._modal_kind = ""
	probe._maybe_offer_bg_resume_on_title()
	_check(probe._modal_kind == "bg_resume", "newer System.sav does not suppress bg_resume modal")
	_check(FileAccess.file_exists(bg_path), "newer System.sav does not delete _bg_resume.sav")
	probe._notification(Node.NOTIFICATION_APPLICATION_PAUSED)
	probe._notification(Node.NOTIFICATION_APPLICATION_RESUMED)
	_check(FileAccess.file_exists(bg_path), "PAUSED->RESUMED while bg_resume modal is open preserves _bg_resume.sav")
	_check(probe._modal_kind == "bg_resume", "bg_resume modal remains open after PAUSED->RESUMED")
	probe._modal_layer.focus_index = 0
	mock_wolf.last_load_request = ""
	probe._activate_modal_focus()
	_check(mock_wolf.last_load_request == bg_path, "confirming bg_resume modal after PAUSED->RESUMED loads _bg_resume.sav")
	probe._pending_delete_bg_resume = false
	probe._delete_bg_resume_snapshot()

	# R2-03: Same-second (>=) SaveData01.sav mtime deletes _bg_resume.sav without opening modal.
	probe._notification(Node.NOTIFICATION_APPLICATION_PAUSED)
	_write_file(bg_dir.path_join("SaveData01.sav"), "same-second-save")
	probe._bg_resume_checked = false
	probe._modal_kind = ""
	probe._maybe_offer_bg_resume_on_title()
	_check(probe._modal_kind.is_empty(), "same-second SaveData01.sav suppresses bg_resume modal via >=")
	_check(not FileAccess.file_exists(bg_path), "same-second SaveData01.sav deletes _bg_resume.sav")

	# A normal .sav written strictly after _bg_resume.sav causes silent deletion without modal.
	probe._notification(Node.NOTIFICATION_APPLICATION_PAUSED)
	OS.delay_msec(1100)
	_write_file(bg_dir.path_join("SaveData01.sav"), "newer-save")
	probe._bg_resume_checked = false
	probe._modal_kind = ""
	probe._maybe_offer_bg_resume_on_title()
	_check(probe._modal_kind.is_empty(), "stale _bg_resume.sav older than SaveData01.sav does not open modal")
	_check(not FileAccess.file_exists(bg_path), "stale _bg_resume.sav is silently deleted")

	# Manual save (_activate_save_slot "save") also deletes _bg_resume.sav.
	probe._notification(Node.NOTIFICATION_APPLICATION_PAUSED)
	_check(FileAccess.file_exists(bg_path), "PAUSED writes _bg_resume.sav before manual save check")
	probe._modal_slot = {"slot": 1, "path": bg_dir.path_join("SaveData01.sav")}
	probe._modal_click = Vector2i(100, 100)
	probe._activate_save_slot("save")
	_check(not FileAccess.file_exists(bg_path), "manual save deletes _bg_resume.sav")

	probe.wolf = null
	probe.free()
	return failures == 0


func _check_skip_wolf_settings_after_import(root: String) -> bool:
	var probe := _TransferProbe.new()
	var mock_wolf := _BgResumeMockWolf.new()
	var config := _FakeFrontendConfig.new()
	probe.wolf = mock_wolf
	probe._frontend_config = config
	var save_dir := root.path_join("settings_skip/Save")
	DirAccess.make_dir_recursive_absolute(save_dir)
	probe.save_dir_override = save_dir

	probe._save_settings_on_exit()
	_check(mock_wolf.save_settings_calls == 1, "before import exit saves wolf settings")
	_check(config.save_calls == 1, "before import exit saves frontend config")

	var slot_result: Dictionary = probe._apply_save_import(
		"",
		[{"name": "SaveData01.sav", "bytes": "slot-only".to_utf8_buffer()}],
		false
	)
	_check(bool(slot_result.get("ok", false)), "slot-only import succeeds")
	_check(not probe._skip_wolf_save_settings_on_exit, "slot-only import leaves exit save enabled")
	probe._save_settings_on_exit()
	_check(mock_wolf.save_settings_calls == 2, "exit after slot-only import saves wolf settings")
	_check(config.save_calls == 2, "exit after slot-only import saves frontend config")

	var zip_path := root.path_join("settings_skip/system_backup.zip")
	var packer := ZIPPacker.new()
	var zip_open_err := packer.open(zip_path)
	_check(zip_open_err == OK, "create ZIP backup containing System.sav")
	if zip_open_err == OK:
		packer.start_file("System.sav")
		packer.write_file("imported-system".to_utf8_buffer())
		packer.close_file()
		packer.start_file("SaveData01.sav")
		packer.write_file("imported-slot".to_utf8_buffer())
		packer.close_file()
		packer.close()
	var system_result: Dictionary = probe._apply_save_import(zip_path, [])
	_check(bool(system_result.get("ok", false)), "import containing System.sav succeeds")
	_check(_read_file(save_dir.path_join("System.sav")) == "imported-system", "import writes System.sav")
	_check(probe._skip_wolf_save_settings_on_exit, "import containing System.sav sets skip flag")
	probe._save_settings_on_exit()
	_check(mock_wolf.save_settings_calls == 2, "exit after System.sav import skips wolf.save_settings")
	_check(config.save_calls == 3, "exit after System.sav import still saves frontend config")
	probe._notification(Node.NOTIFICATION_APPLICATION_PAUSED)
	_check(mock_wolf.save_settings_calls == 2, "background pause after System.sav import skips wolf.save_settings")
	_check(config.save_calls == 4, "background pause after System.sav import still saves frontend config")
	probe._exit_tree()
	_check(mock_wolf.save_settings_calls == 2, "_exit_tree after System.sav import skips wolf.save_settings")
	_check(config.save_calls == 5, "_exit_tree after System.sav import still saves frontend config")
	_check(
		_read_file(save_dir.path_join("System.sav")) == "imported-system",
		"System.sav remains imported after pause and exit"
	)
	probe.free()

	var fail_probe := _PartialFailTransferProbe.new()
	var fail_mock := _BgResumeMockWolf.new()
	fail_probe.wolf = fail_mock
	var fail_dir := root.path_join("settings_skip/fail_save")
	DirAccess.make_dir_recursive_absolute(fail_dir)
	_write_file(fail_dir.path_join("System.sav"), "old-fail-system")
	fail_probe.save_dir_override = fail_dir
	fail_probe.fail_import_file = "SaveData02.sav"
	var fail_result: Dictionary = fail_probe._apply_save_import(
		"",
		[
			{"name": "System.sav", "bytes": "new-fail-system".to_utf8_buffer()},
			{"name": "SaveData02.sav", "bytes": "new-fail-slot".to_utf8_buffer()},
		],
		false
	)
	_check(not bool(fail_result.get("ok", true)), "partial import failure returns ok=false")
	_check(
		not fail_probe._skip_wolf_save_settings_on_exit,
		"failed import containing System.sav leaves skip flag false"
	)
	_check(
		_read_file(fail_dir.path_join("System.sav")) == "old-fail-system",
		"failed import rolls back System.sav"
	)
	fail_probe._save_settings_on_exit()
	_check(fail_mock.save_settings_calls == 1, "failed System.sav import still saves settings on exit")
	fail_probe.free()

	var direct_probe := _TransferProbe.new()
	var direct_mock := _BgResumeMockWolf.new()
	direct_probe.wolf = direct_mock
	var direct_dir := root.path_join("settings_skip/direct_save")
	DirAccess.make_dir_recursive_absolute(direct_dir)
	_write_file(direct_dir.path_join("System.sav"), "old-direct-system")
	direct_probe.save_dir_override = direct_dir
	direct_probe._ensure_modal_layer()
	direct_probe._save_transfer_pending_raw_bytes = "direct-system".to_utf8_buffer()
	direct_probe._save_transfer_pending_zip = root.path_join("settings_skip/direct.sav")
	direct_probe._save_transfer_pending_kind = "sav"
	direct_probe._choose_sav_import_target("system")
	direct_probe._modal_layer.focus_index = 0
	direct_probe._activate_modal_focus()
	_check(direct_probe._skip_wolf_save_settings_on_exit, "direct .sav System import sets skip flag")
	_check(_read_file(direct_dir.path_join("System.sav")) == "direct-system", "direct .sav import writes System.sav")
	direct_probe._save_settings_on_exit()
	_check(direct_mock.save_settings_calls == 0, "direct .sav System import skips wolf.save_settings")
	direct_probe.free()
	return failures == 0


func _count_wolfbak_files(path: String) -> int:
	var count := 0
	var dir := DirAccess.open(path)
	if dir == null:
		return 0
	for file_name in dir.get_files():
		if file_name.contains(".wolfbak-"):
			count += 1
	return count


func _check_replace_file_atomic_fallback(root: String) -> bool:
	var dir := root.path_join("replace_atomic")
	DirAccess.make_dir_recursive_absolute(dir)
	var probe := _TransferProbe.new()
	probe.wolf = null

	var dst_path := dir.path_join("target.sav")
	var tmp_path := dir.path_join("target.sav.tmp")
	_write_file(dst_path, "old-target")
	_write_file(tmp_path, "new-target")
	_check(probe._replace_file_atomic(tmp_path, dst_path) == OK, "fallback replaces existing target")
	_check(_read_file(dst_path) == "new-target", "fallback swap commits new target")
	_check(not FileAccess.file_exists(tmp_path), "fallback swap consumes tmp file")
	_check(_count_wolfbak_files(dir) == 0, "fallback swap cleans up backup file")

	_write_file(dst_path, "old-preserved")
	var fail_err := probe._replace_file_atomic(dir.path_join("missing.tmp"), dst_path)
	_check(fail_err != OK, "fallback swap fails when tmp is missing")
	_check(_read_file(dst_path) == "old-preserved", "fallback swap failure restores old target")
	_check(_count_wolfbak_files(dir) == 0, "fallback swap failure leaves no backup file")

	var fresh_dst := dir.path_join("fresh.sav")
	var fresh_tmp := dir.path_join("fresh.sav.tmp")
	_write_file(fresh_tmp, "fresh-target")
	_check(probe._replace_file_atomic(fresh_tmp, fresh_dst) == OK, "fallback succeeds when destination is absent")
	_check(_read_file(fresh_dst) == "fresh-target", "fallback absent destination receives tmp contents")

	var absent_dst := dir.path_join("absent.sav")
	var absent_err := probe._replace_file_atomic(dir.path_join("absent.tmp"), absent_dst)
	_check(absent_err != OK, "fallback reports missing tmp with absent destination")
	_check(not FileAccess.file_exists(absent_dst), "absent destination is not created on failure")
	_check(_count_wolfbak_files(dir) == 0, "absent destination failure leaves no backup file")
	probe.free()
	return failures == 0


func _check_rollback_and_case_canonicalization(root: String) -> bool:
	# 1. R2-18 + R2-22a: CON .foo.sav, 82 CJK chars (>240 UTF-8 bytes), and case canonicalization.
	var probe := _PartialFailTransferProbe.new()
	_check(
		not bool(probe._normalise_save_archive_entry("CON .foo.sav").get("ok", false)),
		"rejects CON .foo.sav with trailing space before dot"
	)
	var cjk_long := "测".repeat(82) + ".sav"
	_check(cjk_long.length() == 86 and cjk_long.to_utf8_buffer().size() > 240, "test CJK string exceeds 240 UTF-8 bytes")
	_check(
		not bool(probe._normalise_save_archive_entry(cjk_long).get("ok", false)),
		"rejects 82-CJK-char filename exceeding 240 UTF-8 bytes"
	)
	var sys_norm: Dictionary = probe._normalise_save_archive_entry("system.sav")
	_check(bool(sys_norm.get("ok", false)) and str(sys_norm.get("name", "")) == "System.sav", "normalizes system.sav -> System.sav")
	var slot_norm: Dictionary = probe._normalise_save_archive_entry("SAVEDATA04.SAV")
	_check(bool(slot_norm.get("ok", false)) and str(slot_norm.get("name", "")) == "SaveData04.sav", "normalizes SAVEDATA04.SAV -> SaveData04.sav")

	# 2. Pre-seed SaveData01.sav (A), import ZIP containing savedata01.sav (B) -> only SaveData01.sav with B remains.
	var case_save_dir := root.path_join("case_canonical/Save")
	DirAccess.make_dir_recursive_absolute(case_save_dir)
	_write_file(case_save_dir.path_join("SaveData01.sav"), "content-A")
	var case_zip := root.path_join("case_canonical/import.zip")
	var packer := ZIPPacker.new()
	_check(packer.open(case_zip) == OK, "create lowercase-entry ZIP")
	packer.start_file("savedata01.sav")
	packer.write_file("content-B".to_utf8_buffer())
	packer.close_file()
	packer.close()
	probe.save_dir_override = case_save_dir
	var case_res: Dictionary = probe._apply_save_import(case_zip, [])
	_check(bool(case_res.get("ok", false)), "import with savedata01.sav succeeds")
	var case_dir := DirAccess.open(case_save_dir)
	var sav_files: Array[String] = []
	if case_dir != null:
		for f in case_dir.get_files():
			if f.get_extension().to_lower() == "sav":
				sav_files.append(f)
	_check(sav_files == ["SaveData01.sav"], "only canonical SaveData01.sav remains after import: " + str(sav_files))
	_check(_read_file(case_save_dir.path_join("SaveData01.sav")) == "content-B", "SaveData01.sav has imported content B")

	# 3. R2-02: Multi-slot import failing mid-way on SaveData02.sav keeps System.sav & SaveData03.sav intact.
	var rb_save_dir := root.path_join("rollback_ok/Save")
	DirAccess.make_dir_recursive_absolute(rb_save_dir)
	_write_file(rb_save_dir.path_join("System.sav"), "orig-system")
	_write_file(rb_save_dir.path_join("SaveData02.sav"), "orig-slot2")
	_write_file(rb_save_dir.path_join("SaveData03.sav"), "orig-slot3")
	_write_file(rb_save_dir.path_join("_bg_resume.sav"), "keep-bg")
	probe.save_dir_override = rb_save_dir
	probe.fail_import_file = "SaveData02.sav"
	probe.fail_restore_file = ""
	var rb_res: Dictionary = probe._apply_save_import(
		"",
		[
			{"name": "System.sav", "bytes": "new-system".to_utf8_buffer()},
			{"name": "SaveData02.sav", "bytes": "new-slot2".to_utf8_buffer()},
			{"name": "SaveData04.sav", "bytes": "new-slot4".to_utf8_buffer()},
		]
	)
	_check(not bool(rb_res.get("ok", true)), "partial import failure returns ok=false")
	_check(bool(rb_res.get("rollback_ok", false)), "rollback reports ok=true when all backups restore")
	_check(_read_file(rb_save_dir.path_join("System.sav")) == "orig-system", "System.sav rolled back to orig-system")
	_check(_read_file(rb_save_dir.path_join("SaveData02.sav")) == "orig-slot2", "SaveData02.sav preserved as orig-slot2")
	_check(_read_file(rb_save_dir.path_join("SaveData03.sav")) == "orig-slot3", "SaveData03.sav preserved as orig-slot3")
	_check(_read_file(rb_save_dir.path_join("_bg_resume.sav")) == "keep-bg", "_bg_resume.sav preserved during rollback")
	_check(not FileAccess.file_exists(rb_save_dir.path_join("SaveData04.sav")), "SaveData04.sav not created after failure")

	# 4. R2-02: Incomplete rollback continues restoring other slots and warns with backup_dir.
	var rb_partial_dir := root.path_join("rollback_partial/Save")
	DirAccess.make_dir_recursive_absolute(rb_partial_dir)
	_write_file(rb_partial_dir.path_join("System.sav"), "orig-system")
	_write_file(rb_partial_dir.path_join("SaveData02.sav"), "orig-slot2")
	_write_file(rb_partial_dir.path_join("SaveData03.sav"), "orig-slot3")
	probe.save_dir_override = rb_partial_dir
	probe.fail_import_file = "SaveData02.sav"
	probe.fail_restore_file = "SaveData02.sav"
	var partial_res: Dictionary = probe._apply_save_import(
		"",
		[
			{"name": "System.sav", "bytes": "new-system".to_utf8_buffer()},
			{"name": "SaveData02.sav", "bytes": "new-slot2".to_utf8_buffer()},
		]
	)
	_check(not bool(partial_res.get("ok", true)), "incomplete rollback import returns ok=false")
	_check(not bool(partial_res.get("rollback_ok", true)), "incomplete rollback reports rollback_ok=false")
	_check(
		str(partial_res.get("message", "")).contains("Save-backup-"),
		"incomplete rollback message tells user where backup directory is"
	)
	_check(_read_file(rb_partial_dir.path_join("System.sav")) == "orig-system", "best-effort rollback still restores System.sav")
	_check(_read_file(rb_partial_dir.path_join("SaveData03.sav")) == "orig-slot3", "best-effort rollback preserves SaveData03.sav")

	probe.free()
	return failures == 0


func _has_backup_dir(root: String) -> bool:
	var dir := DirAccess.open(root)
	if dir == null:
		return false
	for child_name in dir.get_directories():
		if child_name.begins_with("Save-backup-"):
			return true
	return false


func _write_file(path: String, text: String) -> void:
	var file := FileAccess.open(path, FileAccess.WRITE)
	if file == null:
		push_error("save_transfer: cannot write " + path)
		failures += 1
		return
	file.store_string(text)
	file.close()


func _read_file(path: String) -> String:
	var file := FileAccess.open(path, FileAccess.READ)
	if file == null:
		return ""
	var text := file.get_as_text()
	file.close()
	return text


func _remove_tree(path: String) -> void:
	if not DirAccess.dir_exists_absolute(path):
		return
	var dir := DirAccess.open(path)
	if dir == null:
		return
	for file_name in dir.get_files():
		DirAccess.remove_absolute(path.path_join(file_name))
	for child_name in dir.get_directories():
		_remove_tree(path.path_join(child_name))
	DirAccess.remove_absolute(path)


func _check(condition: bool, message: String) -> bool:
	if not condition:
		failures += 1
		push_error("save_transfer: " + message)
	return condition
