extends Control

## Front-end-only display and assist settings. It deliberately does not touch
## the retail settings page or the save grid.

const LOGICAL_SIZE := Vector2(1024.0, 576.0)
const WolfTextScript := preload("res://scripts/WolfText.gd")

const PANEL := Rect2(222.0, 102.0, 580.0, 372.0)
const HEADER_HEIGHT := 48.0
const ROW_HEIGHT := 48.0
const ROW_TOP := 162.0
const LABEL_X := 246.0
const LABEL_WIDTH := 170.0
const CONTROL_X := 430.0
const CONTROL_WIDTH := 340.0
const CONTROL_HEIGHT := 32.0
const ROW_COUNT := 5
const TOUCH_TAP_MAX_MOVE := 12.0
const TOUCH_TWO_FINGER_MAX_MOVE := 36.0
const CLOSE_LABEL_SIZE := 18.0
const CLOSE_LABEL_BOLD := true
const CLOSE_LABEL_CENTRED := true

const FILTER_LABELS := ["原色", "暖纸", "暗夜"]
const SCALE_LABELS := ["锐利", "柔和"]
const DOCK_LABELS := ["自动淡出", "隐藏"]
const WINDOW_LABELS := ["记住", "不记住"]
const IDLE_THROTTLE_LABELS := ["开启", "关闭"]

const INK_SCRIM := Color(0.00, 0.00, 0.00, 0.62)
const INK_PANEL_BG := Color(0.09, 0.09, 0.11, 0.96)
const INK_SURFACE_ALT := Color(0.13, 0.13, 0.16, 0.95)
const INK_BORDER_MAIN := Color(0.82, 0.82, 0.86, 0.95)
const INK_BORDER_SUB := Color(0.42, 0.42, 0.48, 0.85)
const INK_CTRL_FOCUS_BG := Color(0.26, 0.26, 0.30, 0.98)
const INK_CTRL_ACTIVE_BG := Color(0.92, 0.92, 0.95, 0.98)
const INK_CTRL_ACTIVE_FG := Color(0.09, 0.09, 0.11, 1.00)
const INK_TEXT_PRIMARY := Color(0.95, 0.95, 0.97, 1.00)
const INK_TEXT_MUTED := Color(0.68, 0.68, 0.74, 1.00)

var bold_font: Font
var regular_font: Font
var mobile := false
var filter_mode := 0
var scale_mode := 0
var auto_save_slot := 1
var touch_dock := 0
var remember_window := 1
var idle_throttle := 0

var _open := false
var _focus := 0
var _hover_row := -1
var _hover_segment := -1
var _hover_close := false
var _touch_active := false
var _touch_points: Dictionary = {}
var _touch_starts: Dictionary = {}
var _touch_max_fingers := 0
var _touch_max_move := 0.0


func setup(bold: Font, regular: Font, is_mobile: bool) -> void:
	name = "QuickSettingsPanel"
	bold_font = bold
	regular_font = regular
	mobile = is_mobile
	position = Vector2.ZERO
	size = LOGICAL_SIZE
	mouse_filter = Control.MOUSE_FILTER_IGNORE
	z_index = 1400
	visible = false


func open() -> void:
	_open = true
	_focus = 0
	reset_input()
	visible = true
	queue_redraw()


func close() -> void:
	_open = false
	visible = false
	reset_input()
	queue_redraw()


func reset_input() -> void:
	_reset_touch()
	_hover_row = -1
	_hover_segment = -1
	_hover_close = false
	if _open:
		queue_redraw()


func is_open() -> bool:
	return _open


func tick(_delta: float) -> void:
	pass


func handle_event(event: InputEvent, local: Vector2) -> Dictionary:
	var result := {"consumed": false, "changed": "", "value": 0}
	if not _open:
		return result
	result["consumed"] = true
	if event is InputEventMouseMotion:
		var close_hover := _close_rect().has_point(local)
		var row := _row_at(local)
		var segment := _segment_at(local) if row >= 0 else -1
		if row != _hover_row or segment != _hover_segment or close_hover != _hover_close:
			_hover_row = row
			_hover_segment = segment
			_hover_close = close_hover
			queue_redraw()
		return result
	if event is InputEventMouseButton:
		var mouse_event := event as InputEventMouseButton
		if mouse_event.button_index == MOUSE_BUTTON_RIGHT:
			if mouse_event.pressed:
				close()
			return result
		if mouse_event.button_index != MOUSE_BUTTON_LEFT or not mouse_event.pressed:
			return result
		if _close_rect().has_point(local) or not PANEL.has_point(local):
			close()
			return result
		var row := _row_at(local)
		if row >= 0:
			_focus = row
			var changed := _activate_row(row, local)
			result["changed"] = changed["changed"]
			result["value"] = changed["value"]
			queue_redraw()
		return result
	if event is InputEventScreenTouch:
		var touch_event := event as InputEventScreenTouch
		var touch_result := _handle_touch(touch_event, local)
		result["changed"] = touch_result.get("changed", "")
		result["value"] = touch_result.get("value", 0)
		return result
	if event is InputEventScreenDrag:
		var drag_event := event as InputEventScreenDrag
		if _touch_points.has(drag_event.index):
			_touch_points[drag_event.index] = local
			var start: Vector2 = _touch_starts.get(drag_event.index, local)
			_touch_max_move = maxf(_touch_max_move, local.distance_to(start))
		return result
	if event is InputEventJoypadButton:
		var joy_event := event as InputEventJoypadButton
		if not joy_event.pressed:
			return result
		match joy_event.button_index:
			JOY_BUTTON_B, JOY_BUTTON_BACK:
				close()
			JOY_BUTTON_DPAD_UP:
				_move_focus(-1)
			JOY_BUTTON_DPAD_DOWN:
				_move_focus(1)
			JOY_BUTTON_DPAD_LEFT:
				_apply_focus_change(result, -1)
			JOY_BUTTON_DPAD_RIGHT, JOY_BUTTON_A:
				_apply_focus_change(result, 1)
		return result
	if event is InputEventKey:
		var key_event := event as InputEventKey
		if not key_event.pressed or key_event.echo:
			return result
		var identity := key_event.physical_keycode
		if identity == 0:
			identity = key_event.keycode
		match identity:
			KEY_ESCAPE:
				close()
			KEY_UP:
				_move_focus(-1)
			KEY_DOWN, KEY_TAB:
				_move_focus(1)
			KEY_LEFT:
				_apply_focus_change(result, -1)
			KEY_RIGHT:
				_apply_focus_change(result, 1)
			KEY_ENTER, KEY_KP_ENTER, KEY_SPACE:
				_apply_focus_change(result, 1)
		return result
	return result


func _handle_touch(event: InputEventScreenTouch, local: Vector2) -> Dictionary:
	var result := {"changed": "", "value": 0}
	var index := event.index
	if event.pressed:
		if _touch_points.is_empty():
			_touch_max_fingers = 0
			_touch_max_move = 0.0
		_touch_points[index] = local
		_touch_starts[index] = local
		_touch_max_fingers = maxi(_touch_max_fingers, _touch_points.size())
		_touch_active = true
		return result
	if not _touch_points.has(index):
		return result
	var start: Vector2 = _touch_starts.get(index, local)
	_touch_max_move = maxf(_touch_max_move, local.distance_to(start))
	_touch_points.erase(index)
	_touch_starts.erase(index)
	if not _touch_points.is_empty():
		return result
	var max_fingers := _touch_max_fingers
	var max_move := _touch_max_move
	_reset_touch()
	if max_fingers >= 2:
		if max_move < TOUCH_TWO_FINGER_MAX_MOVE:
			close()
		return result
	if max_move >= TOUCH_TAP_MAX_MOVE:
		return result
	if _close_rect().has_point(start) or not PANEL.has_point(start):
		close()
		return result
	var row := _row_at(start)
	if row < 0:
		return result
	_focus = row
	var activated := _activate_row(row, start)
	result["changed"] = activated["changed"]
	result["value"] = activated["value"]
	queue_redraw()
	return result


func _reset_touch() -> void:
	_touch_points.clear()
	_touch_starts.clear()
	_touch_max_fingers = 0
	_touch_max_move = 0.0
	_touch_active = false


func _panel_rect() -> Rect2:
	return PANEL


func _close_rect() -> Rect2:
	return Rect2(PANEL.position.x + PANEL.size.x - 92.0, PANEL.position.y + 14.0, 68.0, 28.0)


func _row_rect(index: int) -> Rect2:
	return Rect2(
		Vector2(PANEL.position.x + 24.0, ROW_TOP + float(index) * ROW_HEIGHT),
		Vector2(PANEL.size.x - 48.0, ROW_HEIGHT - 6.0)
	)


func _control_rect(index: int) -> Rect2:
	return Rect2(
		Vector2(CONTROL_X, ROW_TOP + float(index) * ROW_HEIGHT + 5.0),
		Vector2(CONTROL_WIDTH, CONTROL_HEIGHT)
	)


func _row_at(local: Vector2) -> int:
	for index in range(ROW_COUNT):
		if _row_rect(index).has_point(local):
			return index
	return -1


func _segment_count(row: int) -> int:
	if row == 0:
		return 3
	if row == 1 or row == 3 or row == 4:
		return 2
	return 0


func _segment_at(local: Vector2) -> int:
	var row := _row_at(local)
	if row < 0:
		return -1
	var count := _segment_count(row)
	if count <= 0:
		return -1
	var rect := _control_rect(row)
	if not rect.has_point(local):
		return -1
	var width := rect.size.x / float(count)
	return clampi(int((local.x - rect.position.x) / width), 0, count - 1)


func _current_segment(row: int) -> int:
	match row:
		0:
			return clampi(filter_mode, 0, 2)
		1:
			return clampi(scale_mode, 0, 1)
		3:
			if mobile:
				return clampi(touch_dock, 0, 1)
			return 0 if remember_window != 0 else 1
		4:
			return 0 if idle_throttle != 0 else 1
	return 0


func _segment_labels(row: int) -> Array:
	match row:
		0:
			return FILTER_LABELS
		1:
			return SCALE_LABELS
		3:
			return DOCK_LABELS if mobile else WINDOW_LABELS
		4:
			return IDLE_THROTTLE_LABELS
	return []


func _segment_label_outline(active: bool) -> bool:
	return not active


func _activate_row(row: int, local: Vector2) -> Dictionary:
	var segment := _segment_at(local)
	if segment >= 0:
		return _set_segment(row, segment)
	if row == 2:
		var rect := _control_rect(row)
		if not rect.has_point(local):
			return {"changed": "", "value": 0}
		if local.x <= rect.position.x + 44.0:
			return _step_auto_save(-1)
		if local.x >= rect.position.x + rect.size.x - 44.0:
			return _step_auto_save(1)
	return {"changed": "", "value": 0}


func _move_focus(delta: int) -> void:
	_focus = (_focus + delta + ROW_COUNT) % ROW_COUNT
	queue_redraw()


func _apply_focus_change(result: Dictionary, direction: int) -> void:
	var changed := _change_row(_focus, direction)
	result["changed"] = changed["changed"]
	result["value"] = changed["value"]
	queue_redraw()


func _set_segment(row: int, segment: int) -> Dictionary:
	match row:
		0:
			filter_mode = clampi(segment, 0, 2)
			return {"changed": "filter", "value": filter_mode}
		1:
			scale_mode = clampi(segment, 0, 1)
			return {"changed": "scale", "value": scale_mode}
		3:
			if mobile:
				touch_dock = clampi(segment, 0, 1)
				return {"changed": "dock", "value": touch_dock}
			remember_window = 1 if segment == 0 else 0
			return {"changed": "window", "value": remember_window}
		4:
			idle_throttle = 1 if segment == 0 else 0
			return {"changed": "idle_throttle", "value": idle_throttle}
	return {"changed": "", "value": 0}


func _change_row(row: int, direction: int) -> Dictionary:
	if row == 2:
		return _step_auto_save(direction)
	var count := _segment_count(row)
	if count <= 0:
		return {"changed": "", "value": 0}
	var current := _current_segment(row)
	var next := (current + direction + count) % count
	return _set_segment(row, next)


func _step_auto_save(direction: int) -> Dictionary:
	var next := clampi(auto_save_slot + direction, 0, 20)
	if next == auto_save_slot:
		return {"changed": "", "value": auto_save_slot}
	auto_save_slot = next
	return {"changed": "auto_save", "value": auto_save_slot}


func _draw() -> void:
	if not _open:
		return
	draw_rect(Rect2(Vector2.ZERO, LOGICAL_SIZE), INK_SCRIM, true)
	draw_rect(PANEL, INK_PANEL_BG, true)
	draw_rect(PANEL, INK_BORDER_MAIN, false, 2.0)
	draw_rect(
		Rect2(PANEL.position + Vector2(4.0, 4.0), PANEL.size - Vector2(8.0, 8.0)),
		Color(0.82, 0.82, 0.86, 0.18),
		false,
		1.0
	)
	_draw_label(
		"显示与辅助设置",
		Rect2(Vector2(PANEL.position.x + 24.0, PANEL.position.y + 16.0), Vector2(360.0, 30.0)),
		22.0,
		true,
		INK_TEXT_PRIMARY,
		false
	)
	var close_rect := _close_rect()
	var close_fill := INK_CTRL_FOCUS_BG if _hover_close else INK_SURFACE_ALT
	draw_rect(close_rect, close_fill, true)
	draw_rect(close_rect, INK_BORDER_SUB, false, 1.0)
	_draw_label(
		"关闭",
		close_rect,
		CLOSE_LABEL_SIZE,
		CLOSE_LABEL_BOLD,
		INK_TEXT_PRIMARY,
		CLOSE_LABEL_CENTRED
	)
	draw_line(
		Vector2(PANEL.position.x, PANEL.position.y + HEADER_HEIGHT),
		Vector2(PANEL.position.x + PANEL.size.x, PANEL.position.y + HEADER_HEIGHT),
		INK_BORDER_SUB,
		1.0
	)
	for row in range(ROW_COUNT):
		_draw_row(row)
	draw_line(
		Vector2(PANEL.position.x + 24.0, PANEL.position.y + 316.0),
		Vector2(PANEL.position.x + PANEL.size.x - 24.0, PANEL.position.y + 316.0),
		INK_BORDER_SUB,
		1.0
	)
	_draw_label(
		"设置自动保存 · Esc / 点击外部关闭",
		Rect2(Vector2(PANEL.position.x, PANEL.position.y + 330.0), Vector2(PANEL.size.x, 22.0)),
		15.0,
		false,
		INK_TEXT_MUTED,
		true
	)


func _draw_row(row: int) -> void:
	var row_rect := _row_rect(row)
	if row == _focus:
		draw_rect(row_rect, Color(0.82, 0.82, 0.86, 0.06), true)
	_draw_label(
		_row_label(row),
		Rect2(Vector2(LABEL_X, row_rect.position.y + 9.0), Vector2(LABEL_WIDTH, 24.0)),
		19.0,
		true,
		INK_TEXT_PRIMARY,
		false
	)
	if row == 2:
		_draw_stepper(row)
		return
	var labels := _segment_labels(row)
	var count := labels.size()
	if count <= 0:
		return
	var rect := _control_rect(row)
	var width := rect.size.x / float(count)
	var current := _current_segment(row)
	for index in range(count):
		var segment_rect := Rect2(
			Vector2(rect.position.x + float(index) * width, rect.position.y),
			Vector2(width, rect.size.y)
		)
		var active := index == current
		var hovered := row == _hover_row and index == _hover_segment
		var fill := INK_SURFACE_ALT
		var text_colour := INK_TEXT_PRIMARY
		if active:
			fill = INK_CTRL_ACTIVE_BG
			text_colour = INK_CTRL_ACTIVE_FG
		elif hovered:
			fill = INK_CTRL_FOCUS_BG
		draw_rect(segment_rect, fill, true)
		draw_rect(
			segment_rect,
			INK_BORDER_MAIN if active else INK_BORDER_SUB,
			false,
			1.5 if active else 1.0
		)
		_draw_label(
			str(labels[index]),
			segment_rect,
			18.0,
			active,
			text_colour,
			true,
			_segment_label_outline(active)
		)
	if row == _focus:
		draw_rect(rect, Color(0.95, 0.95, 0.98, 0.55), false, 1.0)


func _draw_stepper(row: int) -> void:
	var rect := _control_rect(row)
	draw_rect(rect, INK_SURFACE_ALT, true)
	draw_rect(rect, INK_BORDER_SUB, false, 1.0)
	var arrow_width := 44.0
	draw_line(
		Vector2(rect.position.x + arrow_width, rect.position.y + 4.0),
		Vector2(rect.position.x + arrow_width, rect.position.y + rect.size.y - 4.0),
		INK_BORDER_SUB,
		1.0
	)
	draw_line(
		Vector2(rect.position.x + rect.size.x - arrow_width, rect.position.y + 4.0),
		Vector2(rect.position.x + rect.size.x - arrow_width, rect.position.y + rect.size.y - 4.0),
		INK_BORDER_SUB,
		1.0
	)
	_draw_label(
		"◀",
		Rect2(Vector2(rect.position.x, rect.position.y), Vector2(arrow_width, rect.size.y)),
		17.0,
		true,
		INK_TEXT_PRIMARY,
		true
	)
	_draw_label(
		"▶",
		Rect2(
			Vector2(rect.position.x + rect.size.x - arrow_width, rect.position.y),
			Vector2(arrow_width, rect.size.y)
		),
		17.0,
		true,
		INK_TEXT_PRIMARY,
		true
	)
	var value_text := "关闭" if auto_save_slot <= 0 else "槽位 %d" % auto_save_slot
	_draw_label(
		value_text,
		Rect2(
			Vector2(rect.position.x + arrow_width, rect.position.y),
			Vector2(rect.size.x - arrow_width * 2.0, rect.size.y)
		),
		18.0,
		true,
		INK_TEXT_PRIMARY,
		true
	)


func _row_label(row: int) -> String:
	match row:
		0:
			return "护眼色调"
		1:
			return "画面缩放"
		2:
			return "每日自动存档"
		3:
			return "触控工具栏" if mobile else "记住窗口位置"
		4:
			return "静止降帧"
	return ""


func _draw_label(
	text: String,
	box: Rect2,
	size: float,
	bold: bool,
	colour: Color,
	centred: bool,
	outline: bool = true
) -> void:
	var font := bold_font if bold else regular_font
	if font == null:
		font = bold_font if bold_font != null else regular_font
	if font == null:
		return
	var px := maxi(1, int(round(size)))
	var width := font.get_string_size(text, HORIZONTAL_ALIGNMENT_LEFT, -1, px).x
	var pitch := WolfTextScript.line_pitch(size)
	var x := box.position.x
	if centred:
		x += maxf(0.0, (box.size.x - width) * 0.5)
	WolfTextScript.draw_text(
		self,
		{
			"text": text,
			"rect": Rect2(
				Vector2(x, box.position.y + maxf(0.0, (box.size.y - pitch) * 0.5)),
				Vector2(width + 8.0, pitch)
			),
			"font_px": size,
			"weight": 700 if bold else 400,
			"colour": colour,
			"alpha": 1.0,
			"outline": outline,
		},
		bold_font,
		regular_font
	)
