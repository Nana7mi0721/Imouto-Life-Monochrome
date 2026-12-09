shader_type canvas_item;

uniform sampler2D screen_texture : hint_screen_texture, filter_linear;
// 0 = off (layer hidden), 1 = warm paper, 2 = night dim.
uniform int filter_mode = 0;

void fragment() {
	vec4 source = texture(screen_texture, SCREEN_UV);
	if (filter_mode == 1) {
		// Multiplicative tint keeps black ink at black: 0 * k == 0.
		source.rgb *= vec3(0.96, 0.92, 0.84);
	} else if (filter_mode == 2) {
		source.rgb *= vec3(0.78, 0.76, 0.72);
	}
	COLOR = source;
}
