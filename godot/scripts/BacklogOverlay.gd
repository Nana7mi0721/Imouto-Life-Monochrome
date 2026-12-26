extends Control

## In-game dialogue history.
##
## The runtime owns the transcript; this layer only reads it.  It is a front
## end layer so it can be drawn with the same sharp monochrome geometry as
## `_ModalLayer`, and it never forwards an event to the WOLF runtime while open.

const WolfTextScript := preload("res://scripts/WolfText.gd")

const LOGICAL_SIZE := Vector2(1024.0, 576.0)
const PANEL := Rect2(84.0, 40.0, 856.0, 496.0)
const CONTENT_RECT := Rect2(100.0, 92.0, 836.0, 404.0)
const CLOSE_RECT := Rect2(856.0, 50.0, 68.0, 28.0)
const FOOTER_TOP := 500.0
const TEXT_X := 18.0
const TEXT_WIDTH := 780.0
const BODY_PX := 19.0
const ENTRY_GAP := 16.0
const SCROLL_STEP := 72.0
const SCROLL_BAR_X := 924.0
const SCROLL_BAR_WIDTH := 4.0
const SCROLL_BAR_MIN_HEIGHT := 28.0
const MAX_ENTRIES := 200
const TOUCH_ORPHAN_TIMEOUT_MS := 15000

const INK_SCRIM := Color(0.0, 0.0, 0.0, 0.62)
const INK_PANEL_BG := Color(0.09, 0.09, 0.11, 0.96)
const INK_BORDER_MAIN := Color(0.82, 0.82, 0.86, 0.95)
const INK_BORDER_SUB := Color(0.42, 0.42, 0.48, 0.85)
const INK_TEXT_PRIMARY := Color(0.95, 0.95, 0.97, 1.0)
const INK_TEXT_MUTED := Color(0.68, 0.68, 0.74, 1.0)
const INK_FOCUS_BG := Color(0.26, 0.26, 0.30, 0.98)
const INK_SEPARATOR := Color(0.82, 0.82, 0.86, 0.14)
const INK_SCROLL_TRACK := Color(1.0, 1.0, 1.0, 0.08)
const INK_SCROLL_THUMB := Color(0.82, 0.82, 0.86, 0.65)
const INK_SPEAKER_BAR := Color(0.85, 0.85, 0.90, 0.75)
const INK_NARRATION_BAR := Color(0.50, 0.50, 0.56, 0.45)


class _ContentLayer extends Node2D:
	var overlay

	func _draw() -> void:
		if overlay != null:
			overlay._draw_content(self)


class _ScrollbarLayer extends Node2D:
	var overlay

	func _draw() -> void:
		if overlay != null:
			overlay._draw_scrollbar(self)


var bold_font: Font
var regular_font: Font
var mobile := false

var _open := false
var _entries: Array[String] = []
var _entry_y: Array[float] = []
var _entry_h: Array[float] = []
var _content_height := 0.0
var _scroll := 0.0
var _scroll_target := 0.0
var _velocity := 0.0
var _dragging := false
var _drag_last_y := 0.0
var _drag_last_usec := 0
var _hover_close := false
var _bottom_notches := 0
var _touch_points: Dictionary = {}
var _touch_starts: Dictionary = {}
var _touch_point_times: Dictionary = {}
var _scroll_touch_index := -1
var _touch_max_fingers := 0
var _touch_max_move := 0.0
var _touch_last_usec := 0
var _clip: Control
var _content: _ContentLayer
var _scrollbar: _ScrollbarLayer


func _init() -> void:
	name = "BacklogOverlay"
	size = LOGICAL_SIZE
	position = Vector2.ZERO
	mouse_filter = Control.MOUSE_FILTER_IGNORE
	# CanvasItem z_index is clamped to +/-4096; the design's larger numbers are
	# logical layer IDs, mapped here to a monotonic front-end stack.
	z_index = 1300
	visible = false

	_clip = Control.new()
	_clip.name = "ContentClip"
	_clip.position = CONTENT_RECT.position
	_clip.size = CONTENT_RECT.size
	_clip.clip_contents = true
	_clip.mouse_filter = Control.MOUSE_FILTER_IGNORE
	add_child(_clip)

	_content = _ContentLayer.new()
	_content.name = "Content"
	_content.overlay = self
	_clip.add_child(_content)

	_scrollbar = _ScrollbarLayer.new()
	_scrollbar.name = "Scrollbar"
	_scrollbar.overlay = self
	_scrollbar.z_index = 2
	add_child(_scrollbar)


func setup(bold: Font, regular: Font) -> void:
	bold_font = bold
	regular_font = regular
	if _open:
		_measure_entries()
		_scroll = clampf(_scroll, 0.0, max_scroll())
		_scroll_target = clampf(_scroll_target, 0.0, max_scroll())
		_sync_scroll()
		_redraw_all()


func open(lines: Array) -> void:
	_entries.clear()
	var first := maxi(0, lines.size() - MAX_ENTRIES)
	for index in range(first, lines.size()):
		var line := str(lines[index])
		if not line.is_empty():
			_entries.append(line)
	_measure_entries()
	_open = true
	visible = true
	reset_input()
	_scroll = max_scroll()
	_scroll_target = _scroll
	_sync_scroll()
	_redraw_all()


func close() -> void:
	if not _open:
		return
	_open = false
	visible = false
	reset_input()


func reset_input() -> void:
	_dragging = false
	_drag_last_y = 0.0
	_drag_last_usec = 0
	_velocity = 0.0
	_hover_close = false
	_bottom_notches = 0
	_touch_points.clear()
	_touch_starts.clear()
	_touch_point_times.clear()
	_scroll_touch_index = -1
	_touch_max_fingers = 0
	_touch_max_move = 0.0
	_touch_last_usec = 0
	if _open:
		queue_redraw()


func is_open() -> bool:
	return _open


func entry_count() -> int:
	return _entries.size()


func scroll_offset() -> float:
	return _scroll


func scroll_target() -> float:
	return _scroll_target


func content_height() -> float:
	return _content_height


func max_scroll() -> float:
	return maxf(0.0, _content_height - CONTENT_RECT.size.y)


func tick(delta: float) -> void:
	if not _open:
		return
	_prune_orphan_touches(Time.get_ticks_msec())
	var changed := false
	if not _dragging and absf(_velocity) > 1.0:
		_scroll += _velocity * delta
		_velocity *= pow(0.88, delta * 60.0)
		if absf(_velocity) < 2.0:
			_velocity = 0.0
		_scroll_target = _scroll
		changed = true
	elif not _dragging and absf(_scroll - _scroll_target) > 0.05:
		var weight := clampf(delta * 18.0, 0.0, 1.0)
		_scroll = lerpf(_scroll, _scroll_target, weight)
		changed = true
	var clamped := clampf(_scroll, 0.0, max_scroll())
	if not is_equal_approx(clamped, _scroll):
		_scroll = clamped
		_scroll_target = clamped
		_velocity = 0.0
		changed = true
	if changed:
		_sync_scroll()
		_redraw_scrollbar()


## Handles one event while the overlay is open.
##
## GameView calls this before its normal input path.  A `true` return means the
## event was consumed and must not reach the WOLF runtime.
func handle_event(event: InputEvent, local: Vector2) -> bool:
	if not _open:
		return false
	if event is InputEventKey:
		_handle_key(event as InputEventKey)
		return true
	if event is InputEventJoypadButton:
		_handle_joypad(event as InputEventJoypadButton)
		return true
	if event is InputEventMouseButton:
		_handle_mouse_button(event as InputEventMouseButton, local)
		return true
	if event is InputEventMouseMotion:
		_handle_mouse_motion(event as InputEventMouseMotion, local)
		return true
	if event is InputEventScreenTouch:
		_handle_touch(event as InputEventScreenTouch, local)
		return true
	if event is InputEventScreenDrag:
		_handle_drag(event as InputEventScreenDrag, local)
		return true
	return true


func _handle_key(event: InputEventKey) -> void:
	if not event.pressed or event.echo:
		return
	var identity := event.physical_keycode
	if identity == 0:
		identity = event.keycode
	match identity:
		KEY_ESCAPE, KEY_L:
			close()
		KEY_UP:
			_nudge(-SCROLL_STEP)
		KEY_DOWN:
			_nudge(SCROLL_STEP)
		KEY_PAGEUP:
			_nudge(-CONTENT_RECT.size.y * 0.9)
		KEY_PAGEDOWN:
			_nudge(CONTENT_RECT.size.y * 0.9)
		KEY_HOME:
			_scroll_target = 0.0
			_bottom_notches = 0
			_redraw_all()
		KEY_END:
			_scroll_target = max_scroll()
			_bottom_notches = 0
			_redraw_all()


func _handle_joypad(event: InputEventJoypadButton) -> void:
	if not event.pressed:
		return
	match event.button_index:
		JOY_BUTTON_B, JOY_BUTTON_BACK:
			close()
		JOY_BUTTON_DPAD_UP:
			_nudge(-SCROLL_STEP)
		JOY_BUTTON_DPAD_DOWN:
			_nudge(SCROLL_STEP)


func _handle_mouse_button(event: InputEventMouseButton, local: Vector2) -> void:
	if event.button_index == MOUSE_BUTTON_WHEEL_UP:
		if event.pressed:
			_bottom_notches = 0
			_scroll_target = clampf(_scroll_target - SCROLL_STEP, 0.0, max_scroll())
			_redraw_scrollbar()
		return
	if event.button_index == MOUSE_BUTTON_WHEEL_DOWN:
		if event.pressed:
			if _scroll_target >= max_scroll() - 0.5:
				_bottom_notches += 1
				if _bottom_notches >= 2:
					close()
					return
			else:
				_bottom_notches = 0
				_scroll_target = clampf(_scroll_target + SCROLL_STEP, 0.0, max_scroll())
			_redraw_scrollbar()
		return
	if event.button_index == MOUSE_BUTTON_RIGHT:
		if event.pressed:
			close()
		return
	if event.button_index != MOUSE_BUTTON_LEFT:
		return
	if event.pressed:
		_bottom_notches = 0
		if CLOSE_RECT.has_point(local) or not PANEL.has_point(local):
			close()
			return
		if CONTENT_RECT.has_point(local):
			_dragging = true
			_drag_last_y = local.y
			_drag_last_usec = Time.get_ticks_usec()
			_velocity = 0.0
		return
	if _dragging:
		if Time.get_ticks_usec() - _drag_last_usec > 100_000:
			_velocity = 0.0
		_dragging = false
		_drag_last_usec = 0


func _handle_mouse_motion(event: InputEventMouseMotion, local: Vector2) -> void:
	var hover := CLOSE_RECT.has_point(local)
	if hover != _hover_close:
		_hover_close = hover
		queue_redraw()
	if not _dragging:
		return
	var now := Time.get_ticks_usec()
	var elapsed := maxf(0.001, float(now - _drag_last_usec) / 1_000_000.0)
	var delta_y := local.y - _drag_last_y
	_drag_last_y = local.y
	_drag_last_usec = now
	if is_zero_approx(delta_y):
		return
	_scroll = clampf(_scroll - delta_y, 0.0, max_scroll())
	_scroll_target = _scroll
	_velocity = clampf(-delta_y / elapsed, -2400.0, 2400.0)
	_sync_scroll()
	_redraw_scrollbar()


func _prune_orphan_touches(now_ms: int) -> void:
	if _touch_points.is_empty():
		return
	var pruned_any := false
	for idx in _touch_points.keys():
		var last_ms := int(_touch_point_times.get(idx, 0))
		if now_ms - last_ms > TOUCH_ORPHAN_TIMEOUT_MS:
			_touch_points.erase(idx)
			_touch_starts.erase(idx)
			_touch_point_times.erase(idx)
			if idx == _scroll_touch_index:
				_scroll_touch_index = -1
			pruned_any = true
	if pruned_any:
		if _touch_points.is_empty():
			_scroll_touch_index = -1
			_touch_max_fingers = 0
			_touch_max_move = 0.0
			_touch_last_usec = 0
			_velocity = 0.0
		elif _scroll_touch_index == -1:
			_scroll_touch_index = int(_touch_points.keys()[0])
			_touch_last_usec = Time.get_ticks_usec()


func _handle_touch(event: InputEventScreenTouch, local: Vector2) -> void:
	var now_ms := Time.get_ticks_msec()
	_prune_orphan_touches(now_ms)
	var index := event.index
	if event.pressed:
		if _touch_points.is_empty():
			_scroll_touch_index = index
			_touch_max_fingers = 0
			_touch_max_move = 0.0
			_touch_last_usec = Time.get_ticks_usec()
		_touch_points[index] = local
		_touch_starts[index] = local
		_touch_point_times[index] = now_ms
		_touch_max_fingers = maxi(_touch_max_fingers, _touch_points.size())
		return
	if not _touch_points.has(index):
		return
	var start: Vector2 = _touch_starts.get(index, local)
	_touch_max_move = maxf(_touch_max_move, local.distance_to(start))
	_touch_points.erase(index)
	_touch_starts.erase(index)
	_touch_point_times.erase(index)
	if index == _scroll_touch_index:
		if Time.get_ticks_usec() - _touch_last_usec > 100_000:
			_velocity = 0.0
		_scroll_touch_index = -1
	if not _touch_points.is_empty():
		return
	var max_fingers := _touch_max_fingers
	var max_move := _touch_max_move
	var start_point := start
	_touch_max_fingers = 0
	_touch_max_move = 0.0
	if max_fingers >= 2:
		if max_move < 36.0:
			close()
		return
	if max_move < 12.0:
		if CLOSE_RECT.has_point(start_point) or not PANEL.has_point(start_point):
			close()


func _handle_drag(event: InputEventScreenDrag, local: Vector2) -> void:
	var now_ms := Time.get_ticks_msec()
	_prune_orphan_touches(now_ms)
	var index := event.index
	if not _touch_points.has(index):
		return
	var previous: Vector2 = _touch_points[index]
	_touch_points[index] = local
	_touch_point_times[index] = now_ms
	var start: Vector2 = _touch_starts.get(index, local)
	_touch_max_move = maxf(_touch_max_move, local.distance_to(start))
	if index != _scroll_touch_index:
		return
	var now := Time.get_ticks_usec()
	var elapsed := maxf(0.001, float(now - _touch_last_usec) / 1_000_000.0)
	_touch_last_usec = now
	var delta_y := local.y - previous.y
	if is_zero_approx(delta_y):
		return
	_scroll = clampf(_scroll - delta_y, 0.0, max_scroll())
	_scroll_target = _scroll
	_velocity = clampf(-delta_y / elapsed, -2400.0, 2400.0)
	_sync_scroll()
	_redraw_scrollbar()


func _nudge(delta: float) -> void:
	_scroll_target = clampf(_scroll_target + delta, 0.0, max_scroll())
	_bottom_notches = 0
	_redraw_all()


func _measure_entries() -> void:
	_entry_y.clear()
	_entry_h.clear()
	var y := 0.0
	for text in _entries:
		var height := _measure_entry(text)
		_entry_y.append(y)
		_entry_h.append(height)
		y += height + ENTRY_GAP
	_content_height = 0.0 if _entries.is_empty() else maxf(0.0, y - ENTRY_GAP) + 10.0


func _measure_entry(text: String) -> float:
	var height := WolfTextScript.measure_height(
		text,
		regular_font,
		BODY_PX,
		TEXT_WIDTH,
		false,
		true
	)
	if height > 0.0:
		return height
	var fallback_lines := maxi(1, ceili(float(text.length()) / 32.0))
	return float(fallback_lines) * WolfTextScript.line_pitch(BODY_PX)


func _sync_scroll() -> void:
	_scroll = clampf(_scroll, 0.0, max_scroll())
	if _content != null:
		_content.position = Vector2(0.0, -_scroll)
		_content.queue_redraw()


func _redraw_all() -> void:
	queue_redraw()
	if _content != null:
		_content.queue_redraw()
	if _scrollbar != null:
		_scrollbar.queue_redraw()


func _redraw_scrollbar() -> void:
	if _scrollbar != null:
		_scrollbar.queue_redraw()


func _draw() -> void:
	if not _open:
		return
	draw_rect(Rect2(Vector2.ZERO, LOGICAL_SIZE), INK_SCRIM, true)
	draw_rect(PANEL, INK_PANEL_BG, true)
	draw_rect(PANEL, INK_BORDER_MAIN, false, 2.0)
	draw_rect(PANEL.grow(-4.0), Color(0.82, 0.82, 0.86, 0.18), false, 1.0)

	_draw_label(
		self,
		"对话记录",
		Rect2(108.0, 48.0, 240.0, 30.0),
		24.0,
		true,
		INK_TEXT_PRIMARY,
		"left"
	)
	var count_text := "共 %d 条" % _entries.size()
	_draw_label(
		self,
		count_text,
		Rect2(640.0, 54.0, 190.0, 22.0),
		15.0,
		false,
		INK_TEXT_MUTED,
		"right"
	)

	var close_fill := INK_FOCUS_BG if _hover_close else Color(0.14, 0.14, 0.16, 0.98)
	draw_rect(CLOSE_RECT, close_fill, true)
	draw_rect(CLOSE_RECT, INK_BORDER_SUB, false, 1.0)
	_draw_label(
		self,
		"关闭",
		CLOSE_RECT,
		18.0,
		true,
		INK_TEXT_PRIMARY,
		"center"
	)

	draw_line(Vector2(104.0, 88.0), Vector2(920.0, 88.0), INK_BORDER_SUB, 1.0)
	draw_line(Vector2(104.0, FOOTER_TOP), Vector2(920.0, FOOTER_TOP), INK_BORDER_SUB, 1.0)
	var hint := (
		"上下滑动翻页 · 点击空白处或双指关闭"
		if mobile
		else "滚轮 / ↑↓ 翻页 · Esc / 右键 关闭"
	)
	_draw_label(
		self,
		hint,
		Rect2(104.0, 504.0, 816.0, 22.0),
		15.0,
		false,
		INK_TEXT_MUTED,
		"center"
	)
	if _entries.is_empty():
		_draw_label(
			self,
			"暂无对话记录",
			Rect2(PANEL.position.x, 262.0, PANEL.size.x, 28.0),
			18.0,
			false,
			INK_TEXT_MUTED,
			"center"
		)


func _draw_content(canvas: CanvasItem) -> void:
	if _entries.is_empty():
		return
	var view_top := _scroll - 24.0
	var view_bottom := _scroll + CONTENT_RECT.size.y + 24.0
	for index in range(_entries.size()):
		var y := _entry_y[index]
		var height := _entry_h[index]
		if y + height < view_top or y > view_bottom:
			continue
		var text := _entries[index]
		var speaker := _is_speaker_line(text)
		var bar_colour := INK_SPEAKER_BAR if speaker else INK_NARRATION_BAR
		canvas.draw_rect(Rect2(12.0, y, 3.0, maxf(6.0, height)), bar_colour, true)
		WolfTextScript.draw_text(
			canvas,
			{
				"text": text,
				"rect": Rect2(TEXT_X, y, TEXT_WIDTH, height + 4.0),
				"font_px": BODY_PX,
				"weight": 400,
				"colour": INK_TEXT_PRIMARY,
				"alpha": 1.0,
				"outline": true,
				"wrap": true,
			},
			bold_font,
			regular_font
		)
		if index < _entries.size() - 1:
			var line_y := y + height + ENTRY_GAP * 0.5
			canvas.draw_line(
				Vector2(TEXT_X, line_y),
				Vector2(TEXT_X + TEXT_WIDTH, line_y),
				INK_SEPARATOR,
				1.0
			)


func _draw_scrollbar(canvas: CanvasItem) -> void:
	var track := Rect2(
		SCROLL_BAR_X,
		CONTENT_RECT.position.y,
		SCROLL_BAR_WIDTH,
		CONTENT_RECT.size.y
	)
	canvas.draw_rect(track, INK_SCROLL_TRACK, true)
	var maximum := max_scroll()
	var thumb_height := CONTENT_RECT.size.y
	if maximum > 0.0 and _content_height > 0.0:
		thumb_height = maxf(
			SCROLL_BAR_MIN_HEIGHT,
			CONTENT_RECT.size.y * CONTENT_RECT.size.y / _content_height
		)
	thumb_height = clampf(thumb_height, SCROLL_BAR_MIN_HEIGHT, CONTENT_RECT.size.y)
	var ratio := 0.0 if maximum <= 0.0 else clampf(_scroll / maximum, 0.0, 1.0)
	var thumb_y := CONTENT_RECT.position.y + ratio * (CONTENT_RECT.size.y - thumb_height)
	canvas.draw_rect(
		Rect2(SCROLL_BAR_X, thumb_y, SCROLL_BAR_WIDTH, thumb_height),
		INK_SCROLL_THUMB,
		true
	)


func _draw_label(
	canvas: CanvasItem,
	text: String,
	box: Rect2,
	font_px: float,
	bold: bool,
	colour: Color,
	align: String
) -> void:
	var font := bold_font if bold else regular_font
	if font == null or text.is_empty():
		return
	var px := maxi(1, int(round(font_px)))
	var width := font.get_string_size(text, HORIZONTAL_ALIGNMENT_LEFT, -1, px).x
	var x := box.position.x
	if align == "center":
		x += maxf(0.0, (box.size.x - width) * 0.5)
	elif align == "right":
		x += maxf(0.0, box.size.x - width)
	var pitch := WolfTextScript.line_pitch(font_px)
	var origin := Vector2(x, box.position.y + maxf(0.0, (box.size.y - pitch) * 0.5))
	WolfTextScript.draw_text(
		canvas,
		{
			"text": text,
			"rect": Rect2(origin, Vector2(width + 8.0, pitch)),
			"font_px": font_px,
			"weight": 700 if bold else 400,
			"colour": colour,
			"alpha": 1.0,
			"outline": true,
		},
		bold_font,
		regular_font
	)


func _is_speaker_line(text: String) -> bool:
	if text.begins_with("「") or text.begins_with("『"):
		return true
	var colon := text.find("：")
	if colon < 0:
		colon = text.find(":")
	return colon > 0 and colon <= 12
