class_name CrashFlightRecorder
extends RefCounted

## Fixed 32-entry ring-buffered flight recorder (<= 8 KiB UTF-8) persisted to
## user://flight_recorder.log with path sanitization and unclean-exit snapshotting.

const DEFAULT_FLIGHT_LOG_PATH := "user://flight_recorder.log"
const DEFAULT_LAST_CRASH_PATH := "user://last_crash_flight.log"
const MAX_ENTRIES := 32
const MAX_FILE_BYTES := 8192
const MAX_DETAIL_CHARS := 200
const CLEAN_EXIT_MARKER := "clean_exit"
const FLUSH_THROTTLE_MSEC := 500

var flight_log_path: String = DEFAULT_FLIGHT_LOG_PATH
var last_crash_path: String = DEFAULT_LAST_CRASH_PATH
var had_unclean_last_exit: bool = false

var _entries: Array[String] = []
var _last_crash_log: String = ""
var _start_msec: int = 0
var _clean_exit_recorded: bool = false
var _persistence_enabled: bool = true
var _last_flush_msec: int = -1
var _dirty: bool = false

static var _cached_rules: Array[Dictionary] = []
static var _cached_clean_exit_regex: RegEx = null


func _init(
	p_flight_log_path: String = DEFAULT_FLIGHT_LOG_PATH,
	p_last_crash_path: String = DEFAULT_LAST_CRASH_PATH
) -> void:
	if not p_flight_log_path.is_empty():
		flight_log_path = p_flight_log_path
	if not p_last_crash_path.is_empty():
		last_crash_path = p_last_crash_path
	_start_msec = Time.get_ticks_msec()


static func _sanitization_rules() -> Array[Dictionary]:
	if not _cached_rules.is_empty():
		return _cached_rules
	var specs: Array[Array] = [
		[
			"(?i)(?:[A-Za-z]:|\\\\\\\\[^\\\\/\\s\"'<>|]+(?:[\\\\/][^\\\\/\\s\"'<>|]+)?)[\\\\/]Users[\\\\/](?:(?!\\s*(?:[A-Za-z]:[\\\\/]|\\\\\\\\|/(?:Users|home)/))[^\\\\/:\"'<>|\\r\\n])+(?=[\\\\/\"'<>|\\r\\n]|$|\\s*(?:[A-Za-z]:[\\\\/]|\\\\\\\\|/(?:Users|home)/))",
			"<HOME>",
		],
		[
			"(?i)/[A-Za-z]/Users/[^/\\\\:\"'<>|\\r\\n]+(?=[/\\\\\"'<>|\\r\\n]|$)",
			"<HOME>",
		],
		[
			"(?i)/(?:Users|home)/[^/\\\\:\"'<>|\\r\\n]+(?=[/\\\\\"'<>|\\r\\n]|$)",
			"<HOME>",
		],
		[
			"(?i)(?:(?:/private)?/var/(?:mobile/)?)?Containers/(?:Data|Bundle|Shared)/(?:Application|AppGroup)/[^/\\\\\\s\"'<>|]+",
			"<SANDBOX>",
		],
		[
			"/data/(?:user/\\d+|data)/[^/\\\\\\s\"'<>|]+",
			"<SANDBOX>",
		],
		[
			"/storage/emulated/\\d+",
			"<SANDBOX>",
		],
		[
			"(?i)\\b(?:USERNAME|USERPROFILE|HOME)=(?:\"[^\"\\r\\n]*\"|'[^'\\r\\n]*'|(?:(?!\\s+[A-Za-z_][A-Za-z0-9_]*=)(?:<HOME>|<SANDBOX>|[^\"'<>|\\r\\n]))+)",
			"<ENV>",
		],
	]
	for spec in specs:
		var rx := RegEx.new()
		if rx.compile(str(spec[0])) == OK:
			_cached_rules.append({"regex": rx, "replacement": str(spec[1])})
	return _cached_rules


static func sanitize_text(text: String) -> String:
	if text.is_empty():
		return text
	var cleaned := text
	for rule in _sanitization_rules():
		var rx: RegEx = rule["regex"]
		cleaned = rx.sub(cleaned, str(rule["replacement"]), true)
	return cleaned


func boot(detail: String = "") -> bool:
	_start_msec = Time.get_ticks_msec()
	_entries.clear()
	_clean_exit_recorded = false
	had_unclean_last_exit = false
	_last_crash_log = ""
	_persistence_enabled = true
	_last_flush_msec = -1
	_dirty = false

	if FileAccess.file_exists(flight_log_path):
		var prev_raw := FileAccess.get_file_as_string(flight_log_path)
		var last_line := _last_non_empty_line(prev_raw)
		if not last_line.is_empty() and not _line_has_clean_exit(last_line):
			had_unclean_last_exit = true
			var prev_lines := _parse_sanitized_lines(prev_raw)
			var snapshot := _cap_lines_to_bytes(prev_lines, MAX_FILE_BYTES)
			_last_crash_log = snapshot.strip_edges()
			if not snapshot.is_empty() and not _write_text_atomic(last_crash_path, snapshot):
				_persistence_enabled = false
				push_warning(
					"CrashFlightRecorder: failed to archive crash log (%s); degrading to memory-only mode"
					% last_crash_path
				)

	if _last_crash_log.is_empty() and FileAccess.file_exists(last_crash_path):
		var saved_raw := FileAccess.get_file_as_string(last_crash_path)
		var saved_lines := _parse_sanitized_lines(saved_raw)
		_last_crash_log = _cap_lines_to_bytes(saved_lines, MAX_FILE_BYTES).strip_edges()

	record("boot", detail, true)
	return had_unclean_last_exit


func record(event: String, detail: String = "", flush: bool = true) -> String:
	var clean_event := sanitize_text(event).replace("\r", " ").replace("\n", " ").strip_edges().to_lower()
	clean_event = clean_event.replace(" ", "_")
	if clean_event.is_empty():
		clean_event = "event"
	var clean_detail := _sanitize_inline(detail, MAX_DETAIL_CHARS)
	var uptime_sec := maxf(0.0, float(Time.get_ticks_msec() - _start_msec) / 1000.0)
	var utc_str := Time.get_datetime_string_from_system(true) + "Z"
	var line := "%s +%.1fs [%s]" % [utc_str, uptime_sec, clean_event]
	if not clean_detail.is_empty():
		line += " " + clean_detail
	line = sanitize_text(line)
	_entries.append(line)
	while _entries.size() > MAX_ENTRIES:
		_entries.pop_front()
	_dirty = true
	if clean_event == CLEAN_EXIT_MARKER:
		_clean_exit_recorded = true
	if flush and _persistence_enabled:
		var critical := _is_critical_event(clean_event, clean_detail) or _clean_exit_recorded
		var now_msec := Time.get_ticks_msec()
		var interval_elapsed := _last_flush_msec < 0 or (now_msec - _last_flush_msec) >= FLUSH_THROTTLE_MSEC
		if critical or interval_elapsed:
			flush_to_disk()
	return line


func mark_clean_exit(detail: String = "graceful") -> bool:
	if _clean_exit_recorded:
		if _dirty:
			flush_to_disk()
		return true
	record(CLEAN_EXIT_MARKER, detail, true)
	return _clean_exit_recorded


func flush() -> bool:
	return flush_to_disk()


func flush_to_disk() -> bool:
	if not _persistence_enabled:
		return false
	var payload := serialize_entries()
	if payload.is_empty():
		_dirty = false
		return false
	var ok := _write_text_atomic(flight_log_path, payload)
	if ok:
		_last_flush_msec = Time.get_ticks_msec()
		_dirty = false
	else:
		_persistence_enabled = false
		push_warning(
			"CrashFlightRecorder: disk write failed (%s); degrading to memory-only mode"
			% flight_log_path
		)
	return ok


func is_persistence_enabled() -> bool:
	return _persistence_enabled


static func _is_critical_event(clean_event: String, detail: String = "") -> bool:
	if clean_event in [
		"boot",
		"open",
		"game_data_loaded",
		"font_loaded",
		"audio_init_done",
		"boot_done",
		"window_created",
		"first_frame_done",
		"pause",
		"resume",
		"shutdown",
		CLEAN_EXIT_MARKER,
		"panic",
		"error",
		"crash",
		"save",
		"load",
		"bg_resume",
	]:
		return true
	if clean_event.begins_with("boot_") or clean_event.begins_with("renderer_init_") or clean_event.begins_with("device_lost_"):
		return true
	var combined := clean_event + " " + detail.to_lower()
	for keyword in ["device_lost_", "clean_exit", "panic", "error", "crash", "corrupt", "failed"]:
		if combined.contains(keyword):
			return true
	return false


func serialize_entries() -> String:
	return _cap_lines_to_bytes(_entries, MAX_FILE_BYTES)


func has_unclean_last_exit() -> bool:
	return had_unclean_last_exit


func get_last_crash_log() -> String:
	return _last_crash_log


func get_entries() -> Array[String]:
	return _entries.duplicate()


func get_entry_count() -> int:
	return _entries.size()


static func _clean_exit_regex() -> RegEx:
	if _cached_clean_exit_regex != null:
		return _cached_clean_exit_regex
	var rx := RegEx.new()
	var pattern := "(?i)^\\S+\\s+\\+[0-9]+(?:\\.[0-9]+)?\\s*s\\s+\\[%s\\](?:\\s|$)" % CLEAN_EXIT_MARKER
	if rx.compile(pattern) == OK:
		_cached_clean_exit_regex = rx
	return _cached_clean_exit_regex


static func _line_has_clean_exit(line: String) -> bool:
	var rx := _clean_exit_regex()
	return rx != null and rx.search(line) != null


static func _last_non_empty_line(raw: String) -> String:
	var lines := raw.split("\n", false)
	for i in range(lines.size() - 1, -1, -1):
		var trimmed := lines[i].strip_edges()
		if not trimmed.is_empty():
			return trimmed
	return ""


static func _sanitize_inline(raw: String, max_chars: int) -> String:
	var clean := sanitize_text(raw).replace("\r", " ").replace("\n", " ").strip_edges()
	if clean.length() > max_chars:
		clean = clean.left(maxi(0, max_chars - 3)) + "..."
	return clean


static func _parse_sanitized_lines(raw: String) -> Array[String]:
	var parsed: Array[String] = []
	for ln in raw.split("\n", false):
		var clean := _sanitize_inline(ln, 240)
		if not clean.is_empty():
			parsed.append(clean)
	while parsed.size() > MAX_ENTRIES:
		parsed.pop_front()
	return parsed


static func _cap_lines_to_bytes(lines: Array[String], max_bytes: int) -> String:
	if lines.is_empty() or max_bytes <= 1:
		return ""
	var start := 0
	var text := "\n".join(lines) + "\n"
	while text.to_utf8_buffer().size() > max_bytes and start < lines.size() - 1:
		start += 1
		text = "\n".join(lines.slice(start)) + "\n"
	if text.to_utf8_buffer().size() > max_bytes:
		var single := lines[lines.size() - 1]
		while single.length() > 0 and (single + "\n").to_utf8_buffer().size() > max_bytes:
			single = single.left(single.length() - 1)
		text = "" if single.is_empty() else (single + "\n")
	return text


static func _resolve_path(path: String) -> String:
	return ProjectSettings.globalize_path(path) if path.contains("://") else path


static func _write_text_atomic(target_path: String, content: String) -> bool:
	var target_abs := _resolve_path(target_path)
	var base_dir := target_abs.get_base_dir()
	if base_dir.is_empty() or DirAccess.make_dir_recursive_absolute(base_dir) != OK:
		return false
	var part_abs := target_abs + ".tmp"
	if FileAccess.file_exists(part_abs):
		var _rm_err := DirAccess.remove_absolute(part_abs)
	var file := FileAccess.open(part_abs, FileAccess.WRITE)
	if file == null:
		return false
	var stored := file.store_string(content)
	file.flush()
	var write_err := file.get_error()
	file.close()
	if not stored or write_err != OK:
		var _rm_fail := DirAccess.remove_absolute(part_abs)
		return false
	return _commit_part_file(part_abs, target_abs)


static func _commit_part_file(part_abs: String, target_abs: String) -> bool:
	if DirAccess.rename_absolute(part_abs, target_abs) == OK:
		return true
	if not FileAccess.file_exists(target_abs):
		var _rm_err := DirAccess.remove_absolute(part_abs)
		return false
	var swap_abs := "%s.swap.%d.tmp" % [target_abs, Time.get_ticks_usec()]
	if FileAccess.file_exists(swap_abs):
		var _rm_swap := DirAccess.remove_absolute(swap_abs)
	if DirAccess.rename_absolute(target_abs, swap_abs) != OK:
		var _rm_part := DirAccess.remove_absolute(part_abs)
		return false
	if DirAccess.rename_absolute(part_abs, target_abs) != OK:
		var _restore_err := DirAccess.rename_absolute(swap_abs, target_abs)
		var _rm_part2 := DirAccess.remove_absolute(part_abs)
		return false
	if FileAccess.file_exists(swap_abs):
		var _rm_swap2 := DirAccess.remove_absolute(swap_abs)
	return true
