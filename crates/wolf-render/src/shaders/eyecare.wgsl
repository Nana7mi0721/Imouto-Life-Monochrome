// Fullscreen multiplicative eye-care / night-mode colour filter.
//
// Drawn with BlendFactor::Dst / BlendFactor::Zero so every destination pixel is
// multiplied by `tint.rgb` in place without reading the framebuffer back; black
// letterbox bars (0, 0, 0) stay pure black.

struct Tint {
    rgb: vec3<f32>,
    // Non-zero when rendering to an sRGB attachment so tint.rgb is decoded from
    // sRGB to linear before hardware blending multiplies it against the decoded
    // destination texel.
    to_linear: u32,
};

@group(0) @binding(0) var<uniform> tint: Tint;

fn srgb_channel_to_linear(c: f32) -> f32 {
    let x = clamp(c, 0.0, 1.0);
    if x <= 0.04045 {
        return x / 12.92;
    }
    return pow((x + 0.055) / 1.055, 2.4);
}

fn srgb_to_linear(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        srgb_channel_to_linear(rgb.r),
        srgb_channel_to_linear(rgb.g),
        srgb_channel_to_linear(rgb.b),
    );
}

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u));
    let ndc = vec2<f32>(corner.x * 2.0 - 1.0, 1.0 - corner.y * 2.0);
    return vec4<f32>(ndc, 0.0, 1.0);
}

@fragment
fn fs() -> @location(0) vec4<f32> {
    var rgb = tint.rgb;
    if tint.to_linear != 0u {
        rgb = srgb_to_linear(rgb);
    }
    return vec4<f32>(rgb, 1.0);
}
