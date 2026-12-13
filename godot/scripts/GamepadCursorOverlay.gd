class_name GamepadCursorOverlay
extends CanvasLayer

## Virtual right-stick cursor overlay in 1024x576 logical coordinates.
## Never calls Input.warp_mouse(); maps logical coordinates to the active
## viewport rect solely for drawing the double-ring reticle.

const LOGICAL_SIZE := Vector2(1024.0, 576.0)
const DEFAULT_LAYER := 10
const INNER_DEADZONE := 0.18
const OUTER_DEADZONE := 0.95
const MIN_SPEED := 85.0
const MAX_SPEED := 620.0
const IDLE_HIDE_SEC := 2.5
const FADE_OUT_SEC := 0.25
const MOUSE_TAKEOVER_PX := 6.0
const SENS_MIN := 0.5
const SENS_MAX := 2.0


class _CursorReticle extends Control:
	const RETICLE_SIZE := Vector2(36.0, 36.0)
	const HOTSPOT := Vector2(18.0, 18.0)

	var pressed := false

	func _init() -> void:
		name = "GamepadCursorReticle"
		mouse_filter = Control.MOUSE_FILTER_IGNORE
		focus_mode = Control.FOCUS_NONE
		size = RETICLE_SIZE
		pivot_offset = HOTSPOT

	func _draw() -> void:
		var center := HOTSPOT
		var ring_radius := 8.5 if pressed else 10.5
		var outer_stroke := Color(0.04, 0.04, 0.06, 0.86)
		var inner_ring := Color(1.0, 1.0, 1.0, 0.98)
		# Dark backing stroke + pure-white ring keeps the reticle readable on both pure-black and pure-white CG.
		draw_arc(center, ring_radius, 0.0, TAU, 32, outer_stroke, 4.0, true)
		draw_arc(center, ring_radius, 0.0, TAU, 32, inner_ring, 1.8, true)
		draw_circle(center, 2.8, outer_stroke)
		draw_circle(center, 1.5, inner_ring)


var _reticle: _CursorReticle
var _cursor_pos := Vector2(512.0, 288.0)
var _viewport_rect := Rect2(Vector2.ZERO, LOGICAL_SIZE)
var _stick_axis := Vector2.ZERO
var _sensitivity := 1.0
var _cursor_visible := false
var _cursor_alpha := 0.0
var _pressed := false
var _idle_sec := 0.0
var _mouse_takeover_accum_px := 0.0
var _last_real_mouse_pos := Vector2(-1.0, -1.0)


func _init() -> void:
	name = "GamepadCursorOverlay"
	layer = DEFAULT_LAYER
	visible = false
	_reticle = _CursorReticle.new()
	_reticle.visible = false
	add_child(_reticle)
	_sync_reticle()


static func compute_velocity(stick: Vector2, sensitivity: float = 1.0) -> Vector2:
	var mag := stick.length()
	if mag <= INNER_DEADZONE + 1e-6:
		return Vector2.ZERO
	var norm := clampf(
		(mag - INNER_DEADZONE) / (OUTER_DEADZONE - INNER_DEADZONE),
		0.0,
		1.0
	)
	var sens := clampf(sensitivity, SENS_MIN, SENS_MAX)
	var speed := lerpf(MIN_SPEED, MAX_SPEED, norm * norm) * sens
	return (stick / mag) * speed


func set_viewport_rect(rect: Rect2) -> void:
	if rect.size.x <= 0.0 or rect.size.y <= 0.0:
		return
	_viewport_rect = rect
	_sync_reticle()


func get_viewport_rect() -> Rect2:
	return _viewport_rect


func set_sensitivity(value: float) -> void:
	_sensitivity = clampf(value, SENS_MIN, SENS_MAX)


func set_stick_axis(axis: Vector2) -> void:
	_stick_axis = axis
	if compute_velocity(_stick_axis, _sensitivity) != Vector2.ZERO:
		_wake_cursor()


func set_axis_component(axis_index: int, value: float) -> void:
	if axis_index == JOY_AXIS_RIGHT_X:
		_stick_axis.x = value
	elif axis_index == JOY_AXIS_RIGHT_Y:
		_stick_axis.y = value
	else:
		return
	if compute_velocity(_stick_axis, _sensitivity) != Vector2.ZERO:
		_wake_cursor()


func set_pressed(is_pressed: bool) -> void:
	_pressed = is_pressed
	if _pressed and _cursor_visible:
		_idle_sec = 0.0
		_cursor_alpha = 1.0
	_sync_reticle()


func seed_position(logical_pos: Vector2) -> void:
	_cursor_pos = logical_pos.clamp(Vector2.ZERO, LOGICAL_SIZE)
	_sync_reticle()


func show_cursor(at_pos: Vector2 = Vector2(-1.0, -1.0)) -> void:
	if at_pos.x >= 0.0 and at_pos.y >= 0.0:
		_cursor_pos = at_pos.clamp(Vector2.ZERO, LOGICAL_SIZE)
	_wake_cursor()


func hide_cursor() -> void:
	_cursor_visible = false
	_cursor_alpha = 0.0
	_pressed = false
	_idle_sec = 0.0
	_mouse_takeover_accum_px = 0.0
	_sync_reticle()


func step(delta: float, stick_override: Variant = null) -> bool:
	if stick_override is Vector2:
		_stick_axis = stick_override as Vector2
	if delta <= 0.0:
		return _cursor_visible
	var vel := compute_velocity(_stick_axis, _sensitivity)
	if vel != Vector2.ZERO:
		_wake_cursor()
		_cursor_pos = (_cursor_pos + vel * delta).clamp(Vector2.ZERO, LOGICAL_SIZE)
		_idle_sec = 0.0
		_cursor_alpha = 1.0
		_sync_reticle()
		return true
	if not _cursor_visible:
		return false
	if _pressed:
		_idle_sec = 0.0
		_cursor_alpha = 1.0
		_sync_reticle()
		return true
	_idle_sec += delta
	if _idle_sec + 1e-6 >= IDLE_HIDE_SEC:
		hide_cursor()
		return false
	var fade_start := maxf(0.0, IDLE_HIDE_SEC - FADE_OUT_SEC)
	if _idle_sec > fade_start and FADE_OUT_SEC > 0.0:
		_cursor_alpha = clampf((IDLE_HIDE_SEC - _idle_sec) / FADE_OUT_SEC, 0.0, 1.0)
	else:
		_cursor_alpha = 1.0
	_sync_reticle()
	return true


func on_mouse_motion(logical_pos: Vector2, relative_px: float = -1.0) -> bool:
	var clamped := logical_pos.clamp(Vector2.ZERO, LOGICAL_SIZE)
	if not _cursor_visible:
		_last_real_mouse_pos = clamped
		_mouse_takeover_accum_px = 0.0
		return false
	var step_dist := relative_px
	if step_dist < 0.0:
		var ref_pos := _last_real_mouse_pos if _last_real_mouse_pos.x >= 0.0 else _cursor_pos
		step_dist = clamped.distance_to(ref_pos)
	_last_real_mouse_pos = clamped
	_mouse_takeover_accum_px += maxf(0.0, step_dist)
	if _mouse_takeover_accum_px > MOUSE_TAKEOVER_PX:
		hide_cursor()
		return true
	return false


func on_touch_event() -> void:
	_stick_axis = Vector2.ZERO
	hide_cursor()


func update_cursor(pos: Vector2, visible_flag: bool, alpha: float = 1.0, pressed: bool = false) -> void:
	_cursor_pos = pos.clamp(Vector2.ZERO, LOGICAL_SIZE)
	_cursor_alpha = clampf(alpha, 0.0, 1.0)
	_cursor_visible = visible_flag and _cursor_alpha > 0.001
	_pressed = pressed and _cursor_visible
	if not _cursor_visible:
		_idle_sec = 0.0
		_mouse_takeover_accum_px = 0.0
	_sync_reticle()


func is_cursor_visible() -> bool:
	return _cursor_visible


func get_cursor_position() -> Vector2:
	return _cursor_pos


func get_draw_position() -> Vector2:
	return _logical_to_viewport(_cursor_pos)


func get_cursor_alpha() -> float:
	return _cursor_alpha


func is_cursor_pressed() -> bool:
	return _pressed


func _wake_cursor() -> void:
	if not _cursor_visible:
		_cursor_visible = true
		_mouse_takeover_accum_px = 0.0
		_last_real_mouse_pos = Vector2(-1.0, -1.0)
	_idle_sec = 0.0
	_cursor_alpha = 1.0
	_sync_reticle()


func _logical_to_viewport(logical_pos: Vector2) -> Vector2:
	if _viewport_rect.size.x <= 0.0 or _viewport_rect.size.y <= 0.0:
		return logical_pos
	return _viewport_rect.position + Vector2(
		(logical_pos.x / LOGICAL_SIZE.x) * _viewport_rect.size.x,
		(logical_pos.y / LOGICAL_SIZE.y) * _viewport_rect.size.y
	)


func _sync_reticle() -> void:
	visible = _cursor_visible
	if _reticle == null:
		return
	_reticle.visible = _cursor_visible
	_reticle.position = _logical_to_viewport(_cursor_pos) - _reticle.pivot_offset
	_reticle.modulate = Color(1.0, 1.0, 1.0, _cursor_alpha)
	if _reticle.pressed != _pressed:
		_reticle.pressed = _pressed
		_reticle.queue_redraw()
