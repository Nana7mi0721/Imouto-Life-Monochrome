// Fullscreen multiplicative eye-care / night-mode colour filter.
//
// Drawn with BlendFactor::Dst / BlendFactor::Zero so every destination pixel is
// multiplied by `tint.rgb` in place without reading the framebuffer back; black
// letterbox bars (0, 0, 0) stay pure black.

struct Tint {
    rgb: vec3<f32>,
    _pad: f32,
};

@group(0) @binding(0) var<uniform> tint: Tint;

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u));
    let ndc = vec2<f32>(corner.x * 2.0 - 1.0, 1.0 - corner.y * 2.0);
    return vec4<f32>(ndc, 0.0, 1.0);
}

@fragment
fn fs() -> @location(0) vec4<f32> {
    return vec4<f32>(tint.rgb, 1.0);
}
