extends ColorRect

## Full-screen multiplicative eye-care tint using hardware BLEND_MODE_MUL
## (avoids a full-screen backbuffer copy under gl_compatibility). Sits above the
## runtime canvas and below every front-end widget, and never receives pointer input.

const LOGICAL_SIZE := Vector2(1024.0, 576.0)
const WARM_PAPER_COLOR := Color(0.96, 0.92, 0.84, 1.0)
const NIGHT_DIM_COLOR := Color(0.78, 0.76, 0.72, 1.0)

var _material: CanvasItemMaterial


func setup(_shader_path: String = "") -> void:
	name = "DisplayFilterLayer"
	position = Vector2.ZERO
	size = LOGICAL_SIZE
	mouse_filter = Control.MOUSE_FILTER_IGNORE
	z_index = 1000
	color = Color.WHITE
	_material = CanvasItemMaterial.new()
	_material.blend_mode = CanvasItemMaterial.BLEND_MODE_MUL
	material = _material
	visible = false


func set_filter_mode(mode: int) -> void:
	if _material == null:
		visible = false
		return
	var clamped := clampi(mode, 0, 2)
	if clamped == 1:
		color = WARM_PAPER_COLOR
		visible = true
	elif clamped == 2:
		color = NIGHT_DIM_COLOR
		visible = true
	else:
		color = Color.WHITE
		visible = false
