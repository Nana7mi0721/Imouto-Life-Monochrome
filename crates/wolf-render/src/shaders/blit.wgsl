// Full-screen upscale of the 1024x576 logical framebuffer onto the swapchain.
//
// Why a quadratic blit inside the shader instead of a textureless fullscreen
// triangle plus a viewport: the requirements are integer-only scaling and
// centring. Expressing that as "the NDC rect the logical image occupies"
// (centre + +/- half) keeps the letterbox trivial -- the cleared surface shows
// through outside the quad -- and keeps the sampler at Nearest so each logical
// pixel becomes an exact scale x scale block. Handing the scaling to the OS or
// the driver (e.g. by configuring a smaller swapchain and letting Windows
// stretch it) produces bilinear-ish artefacts and, on mixed-DPI Windows
// displays, an unpredictable stretch we cannot test.

struct Quad {
    // Centre of the logical image in NDC, y up.
    centre: vec2<f32>,
    // Half extent of the logical image in NDC (always positive).
    half: vec2<f32>,
    // flags.x != 0u when sampling a raw Rgba8Unorm view into an sRGB swapchain
    // (adapters lacking DownlevelFlags::VIEW_FORMATS): decode sRGB -> linear
    // before the swapchain attachment encodes linear -> sRGB.
    flags: vec4<u32>,
};

@group(0) @binding(0) var<uniform> quad: Quad;
@group(0) @binding(1) var src_tex: texture_2d<f32>;
@group(0) @binding(2) var src_smp: sampler;

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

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
fn vs(@builtin(vertex_index) vi: u32) -> VsOut {
    let corner = vec2<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u));

    // corner is y-down; NDC is y-up, hence the minus on y.
    let ndc = vec2<f32>(
        quad.centre.x + (corner.x * 2.0 - 1.0) * quad.half.x,
        quad.centre.y - (corner.y * 2.0 - 1.0) * quad.half.y,
    );

    var out: VsOut;
    out.clip = vec4<f32>(ndc, 0.0, 1.0);
    // corner doubles as the uv: top-left corner samples texel (0,0).
    out.uv = corner;
    return out;
}

@fragment
fn fs(in: VsOut) -> @location(0) vec4<f32> {
    // Plain copy on non-sRGB swapchains and on sRGB swapchains when the caller
    // can bind an Rgba8UnormSrgb view (sample-decode + write-encode is the
    // identity). When DownlevelFlags::VIEW_FORMATS is unavailable on an sRGB
    // swapchain, quad.flags.x is set so we decode sRGB -> linear explicitly
    // and avoid double gamma encoding. The nearest sampler plus a ClampToEdge
    // address mode means uv == 1.0 lands on the last texel, not on a wrapped
    // neighbour.
    let sample = textureSample(src_tex, src_smp, in.uv);
    if quad.flags.x != 0u {
        return vec4<f32>(srgb_to_linear(sample.rgb), sample.a);
    }
    return sample;
}
