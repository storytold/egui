//! Finishes a window's own frame after its content: rounds the corners and draws the shadow behind the window
//! ([`egui::ViewportCommand::WindowFrame`]).

#![expect(unsafe_code)]

use glow::HasContext as _;

use crate::misc_util::{compile_shader, link_program};
use crate::shader_version::ShaderVersion;

const VERT_SRC: &str = r"
#if NEW_SHADER_INTERFACE
    #define I in
#else
    #define I attribute
#endif
I vec2 a_pos;
void main() {
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
";

// Drawn twice after the window's content, over the whole framebuffer, with the blend `WindowFrame::draw` sets:
// - `u_shadow` 0 makes the pixels in the rectangle's corners, outside the rounded corners, transparent: it keeps
//   `coverage` of what is there, 0 there (anti-aliased along the arcs) and 1 everywhere else;
// - `u_shadow` 1 then draws the shadow behind what is there: it shows only where the window is transparent, around
//   the rectangle and in its corners.
const FRAG_SRC: &str = r"
#ifdef GL_ES
    #if defined(GL_FRAGMENT_PRECISION_HIGH) && GL_FRAGMENT_PRECISION_HIGH == 1
        precision highp float;
    #else
        precision mediump float;
    #endif
#endif
// Rectangles in physical pixels from the top left (min x, min y, max x, max y), and corner radii in physical
// pixels (top left, top right, bottom left, bottom right).
uniform vec4 u_rect;
uniform vec4 u_radii;
// The rounded rectangle along the middle of the shadow's fade.
uniform vec4 u_shadow_rect;
uniform vec4 u_shadow_radii;
// The shadow's colour: premultiplied, sRGB gamma, 0-1.
uniform vec4 u_shadow_color;
// The width the shadow fades over, in physical pixels (at least one).
uniform float u_shadow_fade;
// The framebuffer's height in pixels: `gl_FragCoord` counts from the bottom.
uniform float u_height;
// 0: the clip; 1: the shadow.
uniform float u_shadow;
#if NEW_SHADER_INTERFACE
    out vec4 f_color;
    #define gl_FragColor f_color
#endif

// Signed distance from `position` to the rounded rectangle `rect` with `radii`: negative inside.
float rounded_rect_distance(vec2 position, vec4 rect, vec4 radii) {
    vec2 p = position - (rect.xy + rect.zw) * 0.5;
    vec2 half_size = (rect.zw - rect.xy) * 0.5;
    float top = p.x < 0.0 ? radii.x : radii.y;
    float bottom = p.x < 0.0 ? radii.z : radii.w;
    float radius = min(p.y < 0.0 ? top : bottom, min(half_size.x, half_size.y));
    vec2 q = abs(p) - half_size + vec2(radius);
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2(0.0))) - radius;
}

void main() {
    vec2 position = vec2(gl_FragCoord.x, u_height - gl_FragCoord.y);
    if (u_shadow > 0.5) {
        float distance = rounded_rect_distance(position, u_shadow_rect, u_shadow_radii);
        // Fading linearly, as the tessellator feathers a blurred shape.
        gl_FragColor = u_shadow_color * clamp(0.5 - distance / u_shadow_fade, 0.0, 1.0);
    } else {
        vec2 offset = abs(position - (u_rect.xy + u_rect.zw) * 0.5);
        bool outside = offset.x > (u_rect.z - u_rect.x) * 0.5 || offset.y > (u_rect.w - u_rect.y) * 0.5;
        float distance = rounded_rect_distance(position, u_rect, u_radii);
        gl_FragColor = vec4(0.0, 0.0, 0.0, outside ? 1.0 : clamp(0.5 - distance, 0.0, 1.0));
    }
}
";

/// The program and the one triangle that draw the frame.
pub(crate) struct WindowFrame {
    program: glow::Program,
    u_rect: glow::UniformLocation,
    u_radii: glow::UniformLocation,
    u_shadow_rect: glow::UniformLocation,
    u_shadow_radii: glow::UniformLocation,
    u_shadow_color: glow::UniformLocation,
    u_shadow_fade: glow::UniformLocation,
    u_height: glow::UniformLocation,
    u_shadow: glow::UniformLocation,
    vbo: glow::Buffer,
    vao: crate::vao::VertexArrayObject,
}

impl WindowFrame {
    pub(crate) fn new(gl: &glow::Context, shader_version: ShaderVersion) -> Result<Self, String> {
        let header = format!(
            "{}\n#define NEW_SHADER_INTERFACE {}\n",
            shader_version.version_declaration(),
            i32::from(shader_version.is_new_shader_interface())
        );
        unsafe {
            let vert = compile_shader(gl, glow::VERTEX_SHADER, &format!("{header}{VERT_SRC}"))?;
            let frag = compile_shader(gl, glow::FRAGMENT_SHADER, &format!("{header}{FRAG_SRC}"))?;
            let program = link_program(gl, [vert, frag].iter())?;
            gl.detach_shader(program, vert);
            gl.detach_shader(program, frag);
            gl.delete_shader(vert);
            gl.delete_shader(frag);
            let uniform = |name: &str| {
                gl.get_uniform_location(program, name)
                    .ok_or_else(|| format!("window frame: no uniform {name}"))
            };
            let u_rect = uniform("u_rect")?;
            let u_radii = uniform("u_radii")?;
            let u_shadow_rect = uniform("u_shadow_rect")?;
            let u_shadow_radii = uniform("u_shadow_radii")?;
            let u_shadow_color = uniform("u_shadow_color")?;
            let u_shadow_fade = uniform("u_shadow_fade")?;
            let u_height = uniform("u_height")?;
            let u_shadow = uniform("u_shadow")?;
            // One triangle that covers the whole framebuffer.
            let vbo = gl.create_buffer()?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            let corners: [f32; 6] = [-1.0, -1.0, 3.0, -1.0, -1.0, 3.0];
            let bytes: Vec<u8> = corners.iter().flat_map(|v| v.to_ne_bytes()).collect();
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STATIC_DRAW);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            let a_pos = gl
                .get_attrib_location(program, "a_pos")
                .ok_or_else(|| "window frame: no attribute a_pos".to_owned())?;
            let vao = crate::vao::VertexArrayObject::new(
                gl,
                vbo,
                vec![crate::vao::BufferInfo {
                    location: a_pos,
                    vector_size: 2,
                    data_type: glow::FLOAT,
                    normalized: false,
                    stride: 2 * size_of::<f32>() as i32,
                    offset: 0,
                }],
            );
            Ok(Self {
                program,
                u_rect,
                u_radii,
                u_shadow_rect,
                u_shadow_radii,
                u_shadow_color,
                u_shadow_fade,
                u_height,
                u_shadow,
                vbo,
                vao,
            })
        }
    }

    /// Finishes `frame` (in points) over what the framebuffer of `screen_size_px` holds.
    pub(crate) fn draw(
        &self,
        gl: &glow::Context,
        screen_size_px: [u32; 2],
        pixels_per_point: f32,
        frame: &egui::WindowFrame,
    ) {
        let [width, height] = screen_size_px;
        let px = |points: f32| points * pixels_per_point;
        let (shadow_rect, shadow_radii, fade) = frame.shadow_fade();
        let [r, g, b, a] = frame.shadow.color.to_array().map(|c| f32::from(c) / 255.0);
        unsafe {
            let set_rect = |location: &glow::UniformLocation, rect: egui::Rect| {
                gl.uniform_4_f32(
                    Some(location),
                    px(rect.min.x),
                    px(rect.min.y),
                    px(rect.max.x),
                    px(rect.max.y),
                );
            };
            let set_radii = |location: &glow::UniformLocation,
                             radii: egui::epaint::CornerRadiusF32| {
                gl.uniform_4_f32(
                    Some(location),
                    px(radii.nw),
                    px(radii.ne),
                    px(radii.sw),
                    px(radii.se),
                );
            };
            gl.disable(glow::SCISSOR_TEST);
            gl.viewport(0, 0, width as i32, height as i32);
            gl.enable(glow::BLEND);
            gl.blend_equation(glow::FUNC_ADD);
            gl.use_program(Some(self.program));
            set_rect(&self.u_rect, frame.rect);
            set_radii(&self.u_radii, frame.corner_radius.into());
            set_rect(&self.u_shadow_rect, shadow_rect);
            set_radii(&self.u_shadow_radii, shadow_radii);
            gl.uniform_4_f32(Some(&self.u_shadow_color), r, g, b, a);
            // An unblurred shadow still gets a pixel of anti-aliasing, as the tessellator feathers it.
            gl.uniform_1_f32(Some(&self.u_shadow_fade), px(fade).max(1.0));
            gl.uniform_1_f32(Some(&self.u_height), height as f32);
            self.vao.bind(gl);
            // Keep `coverage` (the fragment's alpha) of the colour and alpha already there.
            gl.uniform_1_f32(Some(&self.u_shadow), 0.0);
            gl.blend_func(glow::ZERO, glow::SRC_ALPHA);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            if frame.shadow.color.a() > 0 {
                // Under what is there: the shadow fills what the window leaves transparent.
                gl.uniform_1_f32(Some(&self.u_shadow), 1.0);
                gl.blend_func(glow::ONE_MINUS_DST_ALPHA, glow::ONE);
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
            }
            self.vao.unbind(gl);
            gl.use_program(None);
        }
    }

    pub(crate) fn destroy(&self, gl: &glow::Context) {
        unsafe {
            gl.delete_program(self.program);
            gl.delete_buffer(self.vbo);
        }
    }
}
