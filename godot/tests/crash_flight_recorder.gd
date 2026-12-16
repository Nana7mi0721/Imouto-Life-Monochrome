extends SceneTree

## Headless unit checks for CrashFlightRecorder sanitization and clean-exit detection.
##
##   godot --headless --path godot --script res://tests/crash_flight_recorder.gd

const RecorderScript := preload("res://scripts/CrashFlightRecorder.gd")

var _failures := 0


func _init() -> void:
	_check_windows_and_unix_home_sanitization()
	_check_ios_and_android_sandbox_sanitization()
	_check_env_var_sanitization()
	_check_clean_exit_marker_detection()
	_check_boot_unclean_roundtrip()
	print("crash_flight_recorder: failures=", _failures)
	quit(0 if _failures == 0 else 1)


func _check_windows_and_unix_home_sanitization() -> void:
	var win_spaced: String = RecorderScript.sanitize_text(
		"open C:\\Users\\John Doe\\AppData\\Roaming\\save.sav"
	)
	_expect(
		win_spaced == "open <HOME>\\AppData\\Roaming\\save.sav",
		"Windows spaced username is sanitized: " + win_spaced
	)

	var win_cjk: String = RecorderScript.sanitize_text(
		"open D:\\Users\\张三 李四\\Documents\\Imouto\\Data"
	)
	_expect(
		win_cjk == "open <HOME>\\Documents\\Imouto\\Data",
		"Windows CJK spaced username is sanitized: " + win_cjk
	)

	var win_quoted: String = RecorderScript.sanitize_text(
		"path=\"C:\\Users\\Jane Smith\""
	)
	_expect(
		win_quoted == "path=\"<HOME>\"",
		"Windows quoted spaced username is sanitized: " + win_quoted
	)

	var win_eol: String = RecorderScript.sanitize_text("C:\\Users\\John Doe")
	_expect(
		win_eol == "<HOME>",
		"Windows username at end of string is sanitized: " + win_eol
	)

	var unc_direct: String = RecorderScript.sanitize_text(
		"read \\\\fileserver\\Users\\John Doe\\AppData\\save.sav"
	)
	_expect(
		unc_direct == "read <HOME>\\AppData\\save.sav",
		"UNC Users path is sanitized: " + unc_direct
	)

	var unc_share: String = RecorderScript.sanitize_text(
		"read \\\\fileserver\\share\\Users\\张三 李四\\Documents\\save.sav"
	)
	_expect(
		unc_share == "read <HOME>\\Documents\\save.sav",
		"UNC share Users path is sanitized: " + unc_share
	)

	var mac_home: String = RecorderScript.sanitize_text(
		"load /Users/John Doe/Library/Application Support/Imouto"
	)
	_expect(
		mac_home == "load <HOME>/Library/Application Support/Imouto",
		"macOS spaced /Users path is sanitized: " + mac_home
	)

	var linux_home: String = RecorderScript.sanitize_text(
		"load /home/张三 李四/.local/share/Imouto"
	)
	_expect(
		linux_home == "load <HOME>/.local/share/Imouto",
		"Linux CJK spaced /home path is sanitized: " + linux_home
	)

	var msys_home: String = RecorderScript.sanitize_text(
		"load /c/Users/John Doe/Desktop/game"
	)
	_expect(
		msys_home == "load <HOME>/Desktop/game",
		"MSYS spaced /c/Users path is sanitized: " + msys_home
	)

	var win_two_paths: String = RecorderScript.sanitize_text(
		"from C:\\Users\\Alice to C:\\Users\\Bob\\save.sav"
	)
	_expect(
		not win_two_paths.contains("Alice") and not win_two_paths.contains("Bob")
		and win_two_paths.ends_with("\\save.sav"),
		"two Windows paths on one line are both sanitized: " + win_two_paths
	)

	var mac_upper: String = RecorderScript.sanitize_text("/USERS/alice/save.sav")
	_expect(
		not mac_upper.to_lower().contains("alice") and mac_upper == "<HOME>/save.sav",
		"uppercase /USERS/ path is sanitized case-insensitively: " + mac_upper
	)


func _check_ios_and_android_sandbox_sanitization() -> void:
	var ios_data: String = RecorderScript.sanitize_text(
		"/private/var/mobile/Containers/Data/Application/1234-ABCD-5678/Documents/save.sav"
	)
	_expect(
		ios_data == "<SANDBOX>/Documents/save.sav",
		"iOS Data/Application path is sanitized: " + ios_data
	)

	var ios_bundle: String = RecorderScript.sanitize_text(
		"/private/var/containers/Bundle/Application/1234-ABCD-5678/Imouto.app"
	)
	_expect(
		ios_bundle == "<SANDBOX>/Imouto.app",
		"iOS Bundle/Application path is sanitized: " + ios_bundle
	)

	var ios_shared: String = RecorderScript.sanitize_text(
		"/var/mobile/Containers/Shared/AppGroup/1234-ABCD-5678/Library"
	)
	_expect(
		ios_shared == "<SANDBOX>/Library",
		"iOS Shared/AppGroup path is sanitized: " + ios_shared
	)

	var ios_rel_bundle: String = RecorderScript.sanitize_text(
		"Containers/Bundle/Application/UUID-1234/Game.app"
	)
	_expect(
		ios_rel_bundle == "<SANDBOX>/Game.app",
		"relative iOS Bundle/Application path is sanitized: " + ios_rel_bundle
	)

	var android_data: String = RecorderScript.sanitize_text(
		"/data/data/org.example.imouto/files/save.sav"
	)
	_expect(
		android_data == "<SANDBOX>/files/save.sav",
		"Android /data/data path is sanitized: " + android_data
	)

	var android_user: String = RecorderScript.sanitize_text(
		"/data/user/0/org.example.imouto/files/save.sav"
	)
	_expect(
		android_user == "<SANDBOX>/files/save.sav",
		"Android /data/user/0 path is sanitized: " + android_user
	)

	var android_emulated: String = RecorderScript.sanitize_text(
		"/storage/emulated/0/Android/data/org.example.imouto"
	)
	_expect(
		android_emulated == "<SANDBOX>/Android/data/org.example.imouto",
		"Android /storage/emulated path is sanitized: " + android_emulated
	)


func _check_env_var_sanitization() -> void:
	var env_user: String = RecorderScript.sanitize_text("USERNAME=alice_dev")
	_expect(
		not env_user.contains("alice_dev") and env_user == "<ENV>",
		"USERNAME env var is sanitized: " + env_user
	)

	var env_profile: String = RecorderScript.sanitize_text(
		"USERPROFILE=C:\\Users\\John Doe\\AppData"
	)
	_expect(
		not env_profile.contains("John") and not env_profile.contains("Doe") and env_profile == "<ENV>",
		"USERPROFILE env var with spaced path is sanitized: " + env_profile
	)

	var env_home: String = RecorderScript.sanitize_text("HOME=/home/john doe")
	_expect(
		not env_home.contains("john") and not env_home.contains("doe") and env_home == "<ENV>",
		"HOME env var with spaced path is sanitized: " + env_home
	)

	var env_quoted: String = RecorderScript.sanitize_text("username=\"John Doe\"")
	_expect(
		not env_quoted.contains("John") and env_quoted == "<ENV>",
		"quoted username env var is sanitized: " + env_quoted
	)

	var env_spaced_kv: String = RecorderScript.sanitize_text("USERNAME=John Doe ok=1")
	_expect(
		not env_spaced_kv.contains("John") and not env_spaced_kv.contains("Doe")
		and env_spaced_kv.contains("ok=1") and env_spaced_kv == "<ENV> ok=1",
		"unquoted USERNAME with spaces stops before next key=value: " + env_spaced_kv
	)


func _check_clean_exit_marker_detection() -> void:
	_expect(
		not RecorderScript._line_has_clean_exit(
			"2026-01-01T00:00:00Z +0.1s [boot] data=C:\\builds\\clean_exit_test\\Data"
		),
		"path containing clean_exit is not treated as clean_exit marker"
	)
	_expect(
		not RecorderScript._line_has_clean_exit(
			"2026-01-01T00:00:00Z +1.0s [error] failed /tmp/clean_exit/crash.log"
		),
		"error line referencing clean_exit directory is not treated as clean_exit marker"
	)
	_expect(
		RecorderScript._line_has_clean_exit(
			"2026-01-01T00:00:00Z +2.0s [clean_exit] graceful"
		),
		"actual [clean_exit] marker is detected"
	)
	_expect(
		RecorderScript._line_has_clean_exit(
			"2026-01-01T00:00:00Z +2.0s [CLEAN_EXIT] graceful"
		),
		"case-insensitive [CLEAN_EXIT] marker is detected"
	)


func _check_boot_unclean_roundtrip() -> void:
	var flight_path := "user://test_crash_flight_recorder.log"
	var last_crash_path := "user://test_last_crash_flight_recorder.log"
	_remove_user_file(flight_path)
	_remove_user_file(last_crash_path)

	var seed_file := FileAccess.open(flight_path, FileAccess.WRITE)
	_expect(seed_file != null, "seed flight log opens for write")
	if seed_file != null:
		seed_file.store_string(
			"2026-01-01T00:00:00Z +0.1s [boot] data=C:\\Users\\John Doe\\clean_exit_build\\Data\n"
		)
		seed_file.close()

	var recorder = RecorderScript.new(flight_path, last_crash_path)
	var unclean: bool = recorder.boot("relaunch")
	_expect(unclean, "boot classifies path containing clean_exit as unclean prior exit")
	var crash_log: String = recorder.get_last_crash_log()
	_expect(
		crash_log.contains("<HOME>\\clean_exit_build\\Data") and not crash_log.contains("John"),
		"last crash snapshot sanitizes spaced username: " + crash_log
	)
	_expect(recorder.mark_clean_exit("done"), "mark_clean_exit records [clean_exit]")

	var recorder_clean = RecorderScript.new(flight_path, last_crash_path)
	var unclean_after: bool = recorder_clean.boot("verify_clean")
	_expect(not unclean_after, "boot after mark_clean_exit sees clean prior exit")

	_remove_user_file(flight_path)
	_remove_user_file(last_crash_path)


func _remove_user_file(path: String) -> void:
	var abs_path := ProjectSettings.globalize_path(path)
	if FileAccess.file_exists(abs_path):
		var _err := DirAccess.remove_absolute(abs_path)


func _expect(condition: bool, what: String) -> void:
	if condition:
		return
	_failures += 1
	push_error("crash_flight_recorder: " + what)
