extends ColorRect

## Full-screen multiplicative eye-care tint. It sits above the runtime canvas
## and below every front-end widget, and never receives pointer input.

const LOGICAL_SIZE := Vector2(1024.0, 576.0)

var _material: ShaderMaterial


func setup(shader_path: String) -> void:
	name = "DisplayFilterLayer"
	position = Vector2.ZERO
	size = LOGICAL_SIZE
	mouse_filter = Control.MOUSE_FILTER_IGNORE
	z_index = 1000
	color = Color.WHITE
	var shader: Shader = null
	if ResourceLoader.exists(shader_path):
		shader = load(shader_path) as Shader
	if shader != null:
		_material = ShaderMaterial.new()
		_material.shader = shader
		material = _material
	visible = false


func set_filter_mode(mode: int) -> void:
	if _material == null:
		visible = false
		return
	var clamped := clampi(mode, 0, 2)
	_material.set_shader_parameter("filter_mode", clamped)
	visible = clamped != 0
