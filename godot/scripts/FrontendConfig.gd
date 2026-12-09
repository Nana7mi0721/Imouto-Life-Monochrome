extends RefCounted

## Front-end-only preferences. Game settings (Sys52..57, volumes) stay in the
## WOLF save; this file never stores gameplay state.

const CONFIG_PATH := "user://frontend.cfg"
const SECTION := "frontend"

const DEFAULTS := {
	"filter_mode": 0,
	"scale_mode": 0,
	"auto_save_slot": 1,
	"touch_dock": 0,
	"remember_window": 1,
	"window_position": "",
}

var _config := ConfigFile.new()
var _loaded := false


func load_config() -> void:
	_config = ConfigFile.new()
	var error := _config.load(CONFIG_PATH)
	if error != OK and error != ERR_FILE_NOT_FOUND:
		push_warning("frontend config: cannot read %s (error %d)" % [CONFIG_PATH, error])
	_loaded = true


func save_config() -> bool:
	if not _loaded:
		load_config()
	var error := _config.save(CONFIG_PATH)
	if error != OK:
		push_warning("frontend config: cannot write %s (error %d)" % [CONFIG_PATH, error])
		return false
	return true


func get_int(key: String, fallback: int) -> int:
	if not _loaded:
		load_config()
	return int(_config.get_value(SECTION, key, fallback))


func get_bool(key: String, fallback: bool) -> bool:
	if not _loaded:
		load_config()
	return bool(_config.get_value(SECTION, key, fallback))


func get_string(key: String, fallback: String) -> String:
	if not _loaded:
		load_config()
	return str(_config.get_value(SECTION, key, fallback))


func set_value(key: String, value: Variant) -> void:
	if not _loaded:
		load_config()
	_config.set_value(SECTION, key, value)
	save_config()


func default_int(key: String) -> int:
	return int(DEFAULTS.get(key, 0))


func default_bool(key: String) -> bool:
	return bool(DEFAULTS.get(key, false))
