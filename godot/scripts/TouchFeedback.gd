extends Node2D

## Lightweight monochrome feedback: tap ripples, the hold-to-skip badge and
## the short "tap to restore" hint. This layer never consumes input.

const LOGICAL_SIZE := Vector2(1024.0, 576.0)
const WolfTextScript := preload("res://scripts/WolfText.gd")

const RIPPLE_SLOTS := 3
const RIPPLE_SECONDS := 0.16
const SKIP_BADGE_SIZE := Vector2(96.0, 28.0)
const SKIP_BADGE_TOP_MIN := 112.0
const HIDE_HINT_SECONDS := 1.2

const INK_PANEL_BG := Color(0.09, 0.09, 0.11, 0.90)
const INK_BORDER_MAIN := Color(0.82, 0.82, 0.86, 0.95)
const INK_TEXT_PRIMARY := Color(0.95, 0.95, 0.97, 1.00)
const INK_TEXT_MUTED := Color(0.68, 0.68, 0.74, 1.00)

var mobile := true
var bold_font: Font
var regular_font: Font

var _safe_left := 12.0
var _safe_top := 10.0
var _safe_right := 12.0
var _safe_bottom := 10.0
var _ripples: Array = []
var _skip_badge := false
var _hide_hint_active := false
var _hide_hint_age := 0.0


func setup(is_mobile: bool) -> void:
	name = "TouchFeedback"
	mobile = is_mobile
	position = Vector2.ZERO
	z_index = 1100
	_skip_badge = false
	_hide_hint_active = false
	_hide_hint_age = 0.0
	_ripples = []
	for _index in range(RIPPLE_SLOTS):
		_ripples.append({"active": false, "position": Vector2.ZERO, "age": 0.0})


func set_safe_insets(left: float, top: float, right: float, bottom: float) -> void:
	_safe_left = maxf(0.0, left)
	_safe_top = maxf(0.0, top)
	_safe_right = maxf(0.0, right)
	_safe_bottom = maxf(0.0, bottom)
	queue_redraw()


func add_ripple(at: Vector2) -> void:
	if not mobile:
		return
	var slot := 0
	var oldest_age := -1.0
	for index in range(_ripples.size()):
		if not bool(_ripples[index]["active"]):
			slot = index
			oldest_age = RIPPLE_SECONDS + 1.0
			break
		var age := float(_ripples[index]["age"])
		if age > oldest_age:
			oldest_age = age
			slot = index
	_ripples[slot] = {"active": true, "position": at, "age": 0.0}
	queue_redraw()


func set_skip_badge(active: bool) -> void:
	if _skip_badge == active:
		return
	_skip_badge = active
	queue_redraw()


func show_hide_hint() -> void:
	_hide_hint_active = true
	_hide_hint_age = 0.0
	queue_redraw()


func tick(delta: float) -> void:
	var active := false
	if mobile:
		for index in range(_ripples.size()):
			if not bool(_ripples[index]["active"]):
				continue
			var age := float(_ripples[index]["age"]) + delta
			if age >= RIPPLE_SECONDS:
				_ripples[index]["active"] = false
			else:
				_ripples[index]["age"] = age
				active = true
	if _hide_hint_active:
		_hide_hint_age += delta
		if _hide_hint_age >= HIDE_HINT_SECONDS:
			_hide_hint_active = false
	if ((active or _skip_badge) and mobile) or _hide_hint_active:
		queue_redraw()


func _draw() -> void:
	if mobile:
		for ripple in _ripples:
			if not bool(ripple["active"]):
				continue
			var t := clampf(float(ripple["age"]) / RIPPLE_SECONDS, 0.0, 1.0)
			var radius := lerpf(6.0, 22.0, t)
			var alpha := 0.40 * (1.0 - t)
			if alpha <= 0.0:
				continue
			var at: Vector2 = ripple["position"]
			draw_arc(
				at,
				radius,
				0.0,
				TAU,
				28,
				Color(0.95, 0.95, 0.98, alpha),
				1.5,
				true
			)
			draw_arc(
				at,
				maxf(0.0, radius - 1.5),
				0.0,
				TAU,
				28,
				Color(0.08, 0.08, 0.10, alpha * 0.8),
				1.0,
				true
			)
		if _skip_badge:
			_draw_skip_badge()
	if _hide_hint_active:
		_draw_hide_hint()


func _draw_skip_badge() -> void:
	var badge := Rect2(
		Vector2(
			LOGICAL_SIZE.x - _safe_right - 52.0 - 8.0 - SKIP_BADGE_SIZE.x,
			maxf(_safe_top, SKIP_BADGE_TOP_MIN) + 2.0
		),
		SKIP_BADGE_SIZE
	)
	draw_rect(badge, INK_PANEL_BG, true)
	draw_rect(badge, INK_BORDER_MAIN, false, 1.0)
	var pulse := 0.55 + 0.45 * absf(sin(float(Time.get_ticks_msec()) / 260.0))
	draw_label(
		"▸▸ 快进中",
		Rect2(badge.position + Vector2(8.0, 4.0), Vector2(badge.size.x - 16.0, 20.0)),
		15.0,
		Color(0.95, 0.95, 0.98, pulse),
		false
	)


func _draw_hide_hint() -> void:
	var t := clampf(_hide_hint_age / HIDE_HINT_SECONDS, 0.0, 1.0)
	var alpha := 1.0 - t
	if alpha <= 0.0:
		return
	var text := "点击任意位置恢复界面"
	var font := regular_font if regular_font != null else bold_font
	var width := 320.0
	if font != null:
		width = font.get_string_size(
			text,
			HORIZONTAL_ALIGNMENT_LEFT,
			-1,
			15
		).x + 20.0
	var hint := Rect2(
		Vector2(LOGICAL_SIZE.x - _safe_right - width, _safe_top + 8.0),
		Vector2(width, 28.0)
	)
	draw_rect(hint, Color(0.09, 0.09, 0.11, 0.72 * alpha), true)
	draw_rect(hint, Color(0.62, 0.72, 0.86, 0.70 * alpha), false, 1.0)
	draw_label(
		text,
		Rect2(hint.position + Vector2(10.0, 4.0), Vector2(hint.size.x - 20.0, 20.0)),
		15.0,
		Color(INK_TEXT_MUTED.r, INK_TEXT_MUTED.g, INK_TEXT_MUTED.b, alpha),
		true
	)


func draw_label(text: String, box: Rect2, size: float, colour: Color, centred: bool) -> void:
	var font := bold_font if bold_font != null else regular_font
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
			"weight": 400,
			"colour": colour,
			"alpha": 1.0,
			"outline": true,
		},
		bold_font,
		regular_font
	)
