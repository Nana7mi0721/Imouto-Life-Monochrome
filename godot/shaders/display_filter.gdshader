shader_type canvas_item;
render_mode blend_mul;

// 0 = off (layer hidden), 1 = warm paper, 2 = night dim.
uniform int filter_mode = 0;

void fragment() {
	vec3 tint = vec3(1.0);
	if (filter_mode == 1) {
		// Multiplicative tint keeps black ink at black: 0 * k == 0.
		tint = vec3(0.96, 0.92, 0.84);
	} else if (filter_mode == 2) {
		tint = vec3(0.78, 0.76, 0.72);
	}
	COLOR = vec4(tint, 1.0);
}
