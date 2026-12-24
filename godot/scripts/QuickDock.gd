extends Control

## Mobile-only quick bar. Collapsed it is a small bookmark tab in the safe
## corner; expanded it is a single row of five actions plus a collapse button.
## It never uses Godot's themed controls and never receives input outside its
## own hit rectangles.

const LOGICAL_SIZE := Vector2(1024.0, 576.0)
const WolfTextScript := preload("res://scripts/WolfText.gd")

const TAB_SIZE := Vector2(52.0, 32.0)
const TAB_HIT_SIZE := Vector2(60.0, 44.0)
const DOCK_TOP_MIN := 112.0
const TOUCH_ORPHAN_TIMEOUT_MS := 15000
const STRIP_HEIGHT := 40.0
const STRIP_BUTTON_WIDTH := 64.0
const STRIP_BUTTON_GAP := 4.0
const STRIP_PADDING := 4.0
const STRIP_COLLAPSE_WIDTH := 36.0
const STRIP_BUTTON_HEIGHT := 32.0
const STRIP_WIDTH := (
	STRIP_PADDING * 2.0
	+ STRIP_BUTTON_WIDTH * 5.0
	+ STRIP_BUTTON_GAP * 4.0
	+ STRIP_COLLAPSE_WIDTH
	+ 4.0
)

const ACTIONS := ["history", "auto", "skip", "hide", "display"]
const LABELS := ["历史", "自动", "快进", "隐藏", "显示"]

const INK_PANEL_BG := Color(0.09, 0.09, 0.11, 0.96)
const INK_SURFACE_ALT := Color(0.13, 0.13, 0.16, 0.95)
const INK_BORDER_MAIN := Color(0.82, 0.82, 0.86, 0.95)
const INK_BORDER_SUB := Color(0.42, 0.42, 0.48, 0.85)
const INK_CTRL_FOCUS_BG := Color(0.26, 0.26, 0.30, 0.98)
const INK_CTRL_ACTIVE_BG := Color(0.92, 0.92, 0.95, 0.98)
const INK_CTRL_ACTIVE_FG := Color(0.09, 0.09, 0.11, 1.00)
const INK_TEXT_PRIMARY := Color(0.95, 0.95, 0.97, 1.00)

var bold_font: Font
var regular_font: Font
var mobile := true
var mode := 0
var auto_active := false
var skip_active := false

var _safe_left := 12.0
var _safe_top := 10.0
var _safe_right := 12.0
var _safe_bottom := 10.0
var _expanded := false
var _runtime_available := true
var _alpha := 1.0
var _idle := 0.0
var _expanded_idle := 0.0
var _hover := -1
var _touch_index := -1
var _touch_last_msec := 0


func setup(bold: Font, regular: Font, is_mobile: bool) -> void:
	name = "QuickDock"
	mobile = is_mobile
	bold_font = bold
	regular_font = regular
	position = Vector2.ZERO
	size = LOGICAL_SIZE
	mouse_filter = Control.MOUSE_FILTER_IGNORE
	z_index = 1200
	visible = mobile
	modulate = Color(1.0, 1.0, 1.0, 1.0)


func set_safe_insets(left: float, top: float, right: float, bottom: float) -> void:
	_safe_left = maxf(0.0, left)
	_safe_top = maxf(0.0, top)
	_safe_right = maxf(0.0, right)
	_safe_bottom = maxf(0.0, bottom)
	queue_redraw()


func set_modes(auto_on: bool, skip_on: bool) -> void:
	if auto_active == auto_on and skip_active == skip_on:
		return
	auto_active = auto_on
	skip_active = skip_on
	queue_redraw()


func set_mode(next_mode: int) -> void:
	var value := clampi(next_mode, 0, 1)
	if mode == value:
		if value == 1:
			collapse()
		return
	mode = value
	if mode == 1:
		collapse()
	_idle = 0.0
	queue_redraw()


func set_runtime_available(available: bool) -> void:
	if _runtime_available == available:
		return
	_runtime_available = available
	if not available:
		_expanded = false
		reset_input()
	visible = mobile and (available or _expanded)
	queue_redraw()


func is_expanded() -> bool:
	return _expanded


func collapse() -> void:
	_hover = -1
	if not _expanded:
		return
	_expanded = false
	queue_redraw()


func reset_input() -> void:
	_hover = -1
	_touch_index = -1
	_touch_last_msec = 0
	if mobile and _expanded:
		queue_redraw()


func prune_orphan_touch() -> void:
	if _touch_index < 0:
		return
	if Time.get_ticks_msec() - _touch_last_msec > TOUCH_ORPHAN_TIMEOUT_MS:
		_touch_index = -1
		_touch_last_msec = 0


func tick(delta: float) -> void:
	prune_orphan_touch()
	if not mobile:
		return
	if not _runtime_available:
		if _alpha != 0.0:
			_alpha = 0.0
			modulate = Color(1.0, 1.0, 1.0, 0.0)
		return
	if _expanded:
		_expanded_idle += delta
		if _expanded_idle >= 6.0:
			collapse()
	else:
		_idle += delta
	var target := 1.0
	if not _expanded:
		if mode == 1:
			target = 0.0
		elif auto_active or skip_active:
			target = 0.65
		elif _idle >= 3.0:
			target = 0.28
	var next_alpha := lerpf(_alpha, target, clampf(delta * 8.0, 0.0, 1.0))
	if absf(next_alpha - _alpha) > 0.002:
		_alpha = next_alpha
		modulate = Color(1.0, 1.0, 1.0, _alpha)
		queue_redraw()


func handle_event(event: InputEvent, local: Vector2) -> String:
	prune_orphan_touch()
	if not mobile or not _runtime_available or mode == 1:
		return ""
	if event is InputEventMouseMotion:
		var next_hover := _button_at(local) if _expanded else -1
		if next_hover != _hover:
			_hover = next_hover
			queue_redraw()
		return ""
	if event is InputEventMouseButton:
		var mouse_event := event as InputEventMouseButton
		if mouse_event.button_index != MOUSE_BUTTON_LEFT or not mouse_event.pressed:
			return ""
		_idle = 0.0
		if not _expanded:
			if _tab_hit_rect().has_point(local):
				_expanded = true
				_expanded_idle = 0.0
				_hover = -1
				queue_redraw()
				return "consume"
			return ""
		_expanded_idle = 0.0
		if _collapse_rect().has_point(local):
			collapse()
			return "collapse"
		var index := _button_at(local)
		if index >= 0:
			return ACTIONS[index]
		if not _expanded_rect().has_point(local):
			collapse()
		return "consume"
	if event is InputEventScreenTouch:
		var touch_event := event as InputEventScreenTouch
		if not touch_event.pressed:
			if _touch_index >= 0 and touch_event.index == _touch_index:
				_touch_index = -1
				_touch_last_msec = 0
				return "consume"
			return ""
		if _touch_index >= 0 and touch_event.index != _touch_index:
			return "consume"
		_idle = 0.0
		if not _expanded:
			if _tab_hit_rect().has_point(local):
				_touch_index = touch_event.index
				_touch_last_msec = Time.get_ticks_msec()
				_expanded = true
				_expanded_idle = 0.0
				queue_redraw()
				return "consume"
			if _touch_index >= 0:
				_touch_last_msec = Time.get_ticks_msec()
			return ""
		_touch_index = touch_event.index
		_touch_last_msec = Time.get_ticks_msec()
		_expanded_idle = 0.0
		if _collapse_rect().has_point(local):
			collapse()
			return "collapse"
		var index := _button_at(local)
		if index >= 0:
			return ACTIONS[index]
		if not _expanded_rect().has_point(local):
			collapse()
		return "consume"
	if event is InputEventScreenDrag:
		var drag_event := event as InputEventScreenDrag
		if _touch_index >= 0 and drag_event.index == _touch_index:
			_touch_last_msec = Time.get_ticks_msec()
			return "consume"
		return ""
	return ""


func _tab_rect() -> Rect2:
	return Rect2(
		Vector2(LOGICAL_SIZE.x - _safe_right - TAB_SIZE.x, _dock_top()),
		TAB_SIZE
	)


func _tab_hit_rect() -> Rect2:
	var rect := _tab_rect()
	return Rect2(
		rect.position - (TAB_HIT_SIZE - TAB_SIZE) * 0.5,
		TAB_HIT_SIZE
	)


func _expanded_rect() -> Rect2:
	return Rect2(
		Vector2(LOGICAL_SIZE.x - _safe_right - STRIP_WIDTH, _dock_top()),
		Vector2(STRIP_WIDTH, STRIP_HEIGHT)
	)


func _dock_top() -> float:
	return maxf(_safe_top, DOCK_TOP_MIN)


func _button_rect(index: int) -> Rect2:
	var strip := _expanded_rect()
	return Rect2(
		Vector2(
			strip.position.x + STRIP_PADDING
				+ float(index) * (STRIP_BUTTON_WIDTH + STRIP_BUTTON_GAP),
			strip.position.y + (STRIP_HEIGHT - STRIP_BUTTON_HEIGHT) * 0.5
		),
		Vector2(STRIP_BUTTON_WIDTH, STRIP_BUTTON_HEIGHT)
	)


func _collapse_rect() -> Rect2:
	var strip := _expanded_rect()
	return Rect2(
		Vector2(
			strip.position.x + STRIP_WIDTH - STRIP_PADDING - STRIP_COLLAPSE_WIDTH,
			strip.position.y + (STRIP_HEIGHT - STRIP_BUTTON_HEIGHT) * 0.5
		),
		Vector2(STRIP_COLLAPSE_WIDTH, STRIP_BUTTON_HEIGHT)
	)


func _button_at(local: Vector2) -> int:
	for index in range(ACTIONS.size()):
		if _button_rect(index).has_point(local):
			return index
	return -1


func _draw() -> void:
	if not mobile:
		return
	if _expanded:
		_draw_expanded()
		return
	var tab := _tab_rect()
	draw_rect(tab, INK_PANEL_BG, true)
	draw_rect(tab, INK_BORDER_SUB, false, 1.0)
	var line_colour := Color(0.82, 0.82, 0.86, 0.90)
	for row in range(3):
		var y := tab.position.y + 11.0 + float(row) * 5.0
		draw_line(
			Vector2(tab.position.x + 18.0, y),
			Vector2(tab.position.x + 34.0, y),
			line_colour,
			1.0
		)
	if auto_active or skip_active:
		draw_rect(
			Rect2(Vector2(tab.position.x + 42.0, tab.position.y + 5.0), Vector2(6.0, 6.0)),
			Color(0.95, 0.95, 0.98, 1.0),
			true
		)


func _draw_expanded() -> void:
	var strip := _expanded_rect()
	draw_rect(strip, INK_PANEL_BG, true)
	draw_rect(strip, INK_BORDER_MAIN, false, 1.5)
	for index in range(ACTIONS.size()):
		var rect := _button_rect(index)
		var active: bool = (
			(ACTIONS[index] == "auto" and auto_active)
			or (ACTIONS[index] == "skip" and skip_active)
		)
		var hovered := index == _hover
		var fill := INK_SURFACE_ALT
		var text_colour := INK_TEXT_PRIMARY
		if active:
			fill = INK_CTRL_ACTIVE_BG
			text_colour = INK_CTRL_ACTIVE_FG
		elif hovered:
			fill = INK_CTRL_FOCUS_BG
		draw_rect(rect, fill, true)
		draw_rect(
			rect,
			INK_BORDER_MAIN if active or hovered else INK_BORDER_SUB,
			false,
			1.5 if active else 1.0
		)
		_draw_label(
			LABELS[index],
			rect,
			18.0,
			not active,
			text_colour
		)
	var collapse_rect := _collapse_rect()
	draw_rect(collapse_rect, INK_SURFACE_ALT, true)
	draw_rect(collapse_rect, INK_BORDER_SUB, false, 1.0)
	_draw_label("×", collapse_rect, 20.0, true, INK_TEXT_PRIMARY)


func _draw_label(
	text: String,
	rect: Rect2,
	size: float,
	outline: bool,
	colour: Color
) -> void:
	var font := bold_font if bold_font != null else regular_font
	if font == null:
		return
	var px := maxi(1, int(round(size)))
	var width := font.get_string_size(text, HORIZONTAL_ALIGNMENT_LEFT, -1, px).x
	var pitch := WolfTextScript.line_pitch(size)
	var origin := Vector2(
		rect.position.x + maxf(0.0, (rect.size.x - width) * 0.5),
		rect.position.y + (rect.size.y - pitch) * 0.5
	)
	WolfTextScript.draw_text(
		self,
		{
			"text": text,
			"rect": Rect2(origin, Vector2(width + 8.0, pitch)),
			"font_px": size,
			"weight": 700,
			"colour": colour,
			"alpha": 1.0,
			"outline": outline,
		},
		bold_font,
		regular_font
	)
