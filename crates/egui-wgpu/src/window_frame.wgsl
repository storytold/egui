// Finishes a window's own frame (`egui::ViewportCommand::WindowFrame`), drawn after the window's content, over the
// whole target:
// - `fs_clip` makes the pixels in the rectangle's corners, outside the rounded corners, transparent: with a blend that
//   keeps `coverage` of what is there, 0 there (anti-aliased along the arcs) and 1 everywhere else;
// - `fs_shadow_*` then draws the shadow behind what is there, with a "destination over" blend: it shows only where the
//   window is transparent, around the rectangle and in its corners.

struct Frame {
    // The rectangle in physical pixels: min x, min y, max x, max y.
    rect: vec4<f32>,
    // Its corner radii in physical pixels: top left, top right, bottom left, bottom right.
    radii: vec4<f32>,
    // The rounded rectangle along the middle of the shadow's fade, as `rect` and `radii`.
    shadow_rect: vec4<f32>,
    shadow_radii: vec4<f32>,
    // The shadow's colour: premultiplied, sRGB gamma, 0-1.
    shadow_color: vec4<f32>,
    // The width the shadow fades over, in physical pixels (at least one), and padding.
    shadow_fade: vec4<f32>,
};

@group(0) @binding(0) var<uniform> frame: Frame;

// One triangle that covers the whole target.
@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u);
    let y = f32(index & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

// Signed distance from `position` to the rounded rectangle `rect` with `radii`: negative inside.
fn rounded_rect_distance(position: vec2<f32>, rect: vec4<f32>, radii: vec4<f32>) -> f32 {
    let p = position - (rect.xy + rect.zw) * 0.5;
    let half_size = (rect.zw - rect.xy) * 0.5;
    // The radius of the corner `p` is nearest to.
    let top = select(radii.y, radii.x, p.x < 0.0);
    let bottom = select(radii.w, radii.z, p.x < 0.0);
    let radius = min(select(bottom, top, p.y < 0.0), min(half_size.x, half_size.y));
    let q = abs(p) - half_size + vec2<f32>(radius);
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2<f32>(0.0))) - radius;
}

@fragment
fn fs_clip(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let half_size = (frame.rect.zw - frame.rect.xy) * 0.5;
    let outside = any(abs(position.xy - (frame.rect.xy + frame.rect.zw) * 0.5) > half_size);
    let distance = rounded_rect_distance(position.xy, frame.rect, frame.radii);
    let coverage = select(clamp(0.5 - distance, 0.0, 1.0), 1.0, outside);
    return vec4<f32>(0.0, 0.0, 0.0, coverage);
}

// The shadow at `position`, premultiplied, in sRGB gamma: fading linearly across `shadow_fade.x`, as the tessellator
// feathers a blurred shape.
fn shadow_at(position: vec2<f32>) -> vec4<f32> {
    let distance = rounded_rect_distance(position, frame.shadow_rect, frame.shadow_radii);
    let alpha = clamp(0.5 - distance / frame.shadow_fade.x, 0.0, 1.0);
    return frame.shadow_color * alpha;
}

// 0-1 linear  from  0-1 sRGB gamma, as `egui.wgsl` converts for a linear framebuffer.
fn linear_from_gamma_rgb(srgb: vec3<f32>) -> vec3<f32> {
    let cutoff = srgb < vec3<f32>(0.04045);
    let lower = srgb / vec3<f32>(12.92);
    let higher = pow((srgb + vec3<f32>(0.055)) / vec3<f32>(1.055), vec3<f32>(2.4));
    return select(higher, lower, cutoff);
}

@fragment
fn fs_shadow_gamma_framebuffer(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return shadow_at(position.xy);
}

@fragment
fn fs_shadow_linear_framebuffer(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let shadow = shadow_at(position.xy);
    return vec4<f32>(linear_from_gamma_rgb(shadow.rgb), shadow.a);
}
