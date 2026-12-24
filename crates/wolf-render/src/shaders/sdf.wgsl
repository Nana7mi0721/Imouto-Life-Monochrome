// Instanced 2D signed-distance-field primitive shader.
//
// Draws rounded rectangles, filled circles and stroked rings with analytic
// anti-aliasing in target pixel coordinates (either the 1024x576 logical canvas
// or the native physical swapchain for HiDPI shell overlays).

struct Screen {
    size: vec2<f32>,
    _pad: vec2<f32>,
};

@group(0) @binding(0) var<uniform> screen: Screen;

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    // Fragment position relative to the primitive centre, in target pixels.
    @location(0) local: vec2<f32>,
    // Half extents (w * 0.5, h * 0.5) in target pixels.
    @location(1) half_size: vec2<f32>,
    @location(2) fill_color: vec4<f32>,
    @location(3) border_color: vec4<f32>,
    // (corner_radius, border_width, feather_px, shape_kind)
    @location(4) params: vec4<f32>,
};

@vertex
fn vs(
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) fill_color: vec4<f32>,
    @location(2) border_color: vec4<f32>,
    @location(3) params: vec4<f32>,
) -> VsOut {
    // 0 -> (0,0), 1 -> (1,0), 2 -> (0,1), 3 -> (1,1).
    let corner = vec2<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u));

    let half_size = max(rect.zw * 0.5, vec2<f32>(0.0));
    let centre = rect.xy + half_size;
    // Expand the quad by the AA feather margin so anti-aliased fringes are not
    // clipped by the triangle strip edges.
    let pad = ceil(max(params.z, 1.0));
    let local = (corner * 2.0 - vec2<f32>(1.0)) * (half_size + vec2<f32>(pad));
    let px = centre + local;

    let ndc = vec2<f32>(
        px.x / screen.size.x * 2.0 - 1.0,
        1.0 - px.y / screen.size.y * 2.0,
    );

    var out: VsOut;
    out.clip = vec4<f32>(ndc, 0.0, 1.0);
    out.local = local;
    out.half_size = half_size;
    out.fill_color = fill_color;
    out.border_color = border_color;
    out.params = params;
    return out;
}

@fragment
fn fs(in: VsOut) -> @location(0) vec4<f32> {
    if in.half_size.x <= 0.0 || in.half_size.y <= 0.0 {
        discard;
    }

    let aa = max(in.params.z, 1e-4);
    let border_w = max(in.params.y, 0.0);
    let shape_kind = in.params.w;

    var dist: f32;
    if shape_kind < 0.5 {
        // Rounded rectangle SDF: negative inside, 0 on outer edge, positive outside.
        let r = clamp(in.params.x, 0.0, min(in.half_size.x, in.half_size.y));
        let q = abs(in.local) - (in.half_size - vec2<f32>(r));
        dist = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
    } else {
        // Circle / ring SDF inscribed in the bounding box.
        let radius = min(in.half_size.x, in.half_size.y);
        dist = length(in.local) - radius;
    }

    let half_aa = 0.5 * aa;
    let outer_cov = 1.0 - smoothstep(-half_aa, half_aa, dist);
    if outer_cov <= 0.0 {
        discard;
    }

    // Ring: stroke only between [radius - border_w, radius], hollow interior.
    if shape_kind >= 1.5 {
        let inner_cov = 1.0 - smoothstep(-half_aa, half_aa, dist + border_w);
        let ring_cov = max(outer_cov - inner_cov, 0.0);
        let final_a = in.border_color.a * ring_cov;
        if final_a <= 0.0 {
            discard;
        }
        return vec4<f32>(in.border_color.rgb, final_a);
    }

    // Filled shape without border.
    if border_w <= 0.0 {
        let final_a = in.fill_color.a * outer_cov;
        if final_a <= 0.0 {
            discard;
        }
        return vec4<f32>(in.fill_color.rgb, final_a);
    }

    // Filled shape with inset border stroke: blend fill and border in
    // premultiplied space so semi-transparent fills never grow a dark seam,
    // then un-premultiply for the straight-alpha blend state.
    let inner_cov = 1.0 - smoothstep(-half_aa, half_aa, dist + border_w);
    let fill_pm = vec4<f32>(in.fill_color.rgb * in.fill_color.a, in.fill_color.a);
    let border_pm = vec4<f32>(in.border_color.rgb * in.border_color.a, in.border_color.a);
    let body_pm = mix(border_pm, fill_pm, inner_cov);
    let final_a = body_pm.a * outer_cov;
    if final_a <= 0.0 {
        discard;
    }
    let final_rgb = select(vec3<f32>(0.0), body_pm.rgb / body_pm.a, body_pm.a > 1e-5);
    return vec4<f32>(final_rgb, final_a);
}
