//! The finished pixels of a window's own frame ([`egui::ViewportCommand::WindowFrame`]) with the glow painter,
//! drawn offscreen in a headless EGL context (Linux): the corners are cut away, the shadow shows outside the window,
//! and without the frame the window is opaque and square again. Without an EGL device (a GPU driver, or Mesa's
//! software one) the test fails, it isn't skipped, as `egui_kittest`'s GPU tests fail without a wgpu adapter.

#![cfg(target_os = "linux")]
#![expect(unsafe_code)] // OpenGL and EGL calls

use std::sync::Arc;

use egui::{Color32, CornerRadius, Rect, Shadow, WindowFrame, pos2, vec2};
use glow::HasContext as _;
use glutin::api::egl::{device::Device, display::Display};
use glutin::config::{ConfigSurfaceTypes, ConfigTemplateBuilder};
use glutin::context::{ContextApi, ContextAttributesBuilder, Version};
use glutin::display::{GetGlDisplay as _, GlDisplay as _};

const SIZE: [u32; 2] = [128, 96];
const RED: [u8; 4] = [255, 0, 0, 255];

/// A current GL context with no window, and the egui painter on it.
struct Offscreen {
    _context: glutin::api::egl::context::PossiblyCurrentContext,
    gl: Arc<glow::Context>,
    painter: egui_glow::Painter,
}

impl Offscreen {
    fn new() -> Self {
        let device = Device::query_devices()
            .expect("the window frame pixel test needs EGL devices (EGL_EXT_device_enumeration)")
            .next()
            .expect("the window frame pixel test needs an EGL device: a GPU driver, or Mesa's software one");
        // SAFETY: no raw display handle is passed.
        let display =
            unsafe { Display::with_device(&device, None) }.expect("an EGL display on the device");
        let template = ConfigTemplateBuilder::new()
            .with_alpha_size(8)
            .with_surface_type(ConfigSurfaceTypes::empty())
            .build();
        // SAFETY: the display is valid for the duration of the call.
        let config = unsafe { display.find_configs(template) }
            .expect("EGL configs")
            .next()
            .expect("an EGL config");
        let attributes = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(Some(Version::new(3, 0))))
            .build(None);
        // SAFETY: no raw window handle is involved.
        let context = unsafe { display.create_context(&config, &attributes) }
            .expect("an OpenGL ES 3 context")
            .make_current_surfaceless()
            .expect("a current context without a surface");
        // SAFETY: the context is current on this thread.
        let gl = Arc::new(unsafe {
            glow::Context::from_loader_function_cstr(|name| {
                context.display().get_proc_address(name)
            })
        });
        let painter =
            egui_glow::Painter::new(Arc::clone(&gl), "", None, false).expect("the egui painter");
        Self {
            _context: context,
            gl,
            painter,
        }
    }

    /// A window's content (opaque red inside `content_rect`, in physical pixels, transparent elsewhere, as a
    /// transparent window clears and paints it), finished with `frame` if any at `pixels_per_point`, read back as
    /// RGBA rows from the top.
    fn draw(
        &mut self,
        content_rect: Rect,
        frame: Option<&WindowFrame>,
        pixels_per_point: f32,
    ) -> Vec<[u8; 4]> {
        let [width, height] = SIZE;
        // GL rows count from the bottom.
        let content: Vec<u8> = (0..height)
            .rev()
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .flat_map(|(x, y)| {
                if content_rect.contains(pos2(x as f32 + 0.5, y as f32 + 0.5)) {
                    RED
                } else {
                    [0; 4]
                }
            })
            .collect();
        let gl = &self.gl;
        // SAFETY: plain GL calls on the current context, with buffers of the sizes given.
        let (framebuffer, texture) = unsafe {
            let texture = gl.create_texture().expect("a texture");
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                width as i32,
                height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&content)),
            );
            let framebuffer = gl.create_framebuffer().expect("a framebuffer");
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            assert_eq!(
                gl.check_framebuffer_status(glow::FRAMEBUFFER),
                glow::FRAMEBUFFER_COMPLETE,
                "the offscreen framebuffer"
            );
            (framebuffer, texture)
        };
        if let Some(frame) = frame {
            self.painter
                .paint_window_frame(SIZE, pixels_per_point, frame);
        }
        let mut pixels = vec![0_u8; (width * height * 4) as usize];
        // SAFETY: `pixels` holds the whole framebuffer.
        unsafe {
            gl.read_pixels(
                0,
                0,
                width as i32,
                height as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_framebuffer(framebuffer);
            gl.delete_texture(texture);
        }
        // Back to rows from the top.
        let rows: Vec<&[u8]> = pixels.chunks((width * 4) as usize).rev().collect();
        rows.concat()
            .chunks(4)
            .map(|p| [p[0], p[1], p[2], p[3]])
            .collect()
    }
}

fn pixel(pixels: &[[u8; 4]], x: u32, y: u32) -> [u8; 4] {
    pixels[(y * SIZE[0] + x) as usize]
}

#[test]
fn a_framed_window_has_transparent_corners_and_a_shadow_and_is_square_again_without_its_frame() {
    let mut offscreen = Offscreen::new();
    let rect = Rect::from_min_max(pos2(24.0, 20.0), pos2(104.0, 70.0));
    let framed = WindowFrame {
        rect,
        corner_radius: CornerRadius::same(10),
        shadow: Shadow {
            offset: [0, 4],
            blur: 12,
            spread: 0,
            color: Color32::from_black_alpha(120),
        },
    };

    // Floating: the content stops at the rectangle, the band around it is transparent.
    let with_frame = offscreen.draw(rect, Some(&framed), 1.0);
    let center = pixel(&with_frame, 64, 45);
    assert_eq!(center, RED, "the window's inside keeps its content");
    for (x, y) in [(24, 20), (103, 20), (24, 69), (103, 69)] {
        let corner = pixel(&with_frame, x, y);
        assert!(
            corner[0] < 40 && corner[3] < center[3],
            "the content is cut away at the corner ({x}, {y}): {corner:?}"
        );
    }
    assert_eq!(
        pixel(&with_frame, 64, 20),
        RED,
        "the top edge between the corners"
    );
    let below = pixel(&with_frame, 64, 74);
    assert!(
        below[3] > 0 && below[0] == 0,
        "the shadow shows outside the window: {below:?}"
    );
    assert_eq!(
        pixel(&with_frame, 1, 1)[3],
        0,
        "past the shadow the band stays transparent"
    );

    // The frame cleared (maximized: the content fills the window): opaque to the square corners, no shadow.
    let whole = Rect::from_min_size(pos2(0.0, 0.0), vec2(SIZE[0] as f32, SIZE[1] as f32));
    let cleared = offscreen.draw(whole, None, 1.0);
    assert!(
        cleared.iter().all(|p| *p == RED),
        "without a frame every pixel is the window's own"
    );
    let square = WindowFrame {
        rect: whole,
        corner_radius: CornerRadius::ZERO,
        shadow: Shadow::NONE,
    };
    let squared = offscreen.draw(whole, Some(&square), 1.0);
    assert!(
        squared.iter().all(|p| *p == RED),
        "a square frame without a shadow leaves the window as it is"
    );

    offscreen.painter.destroy();
}

#[test]
fn at_a_fractional_scale_the_edges_stay_opaque_and_the_shadow_meets_them() {
    let mut offscreen = Offscreen::new();
    let pixels_per_point = 1.25;
    // Edges at .4 and .6 of a physical pixel: egui paints the content to the nearest whole pixels.
    let rect = Rect::from_min_max(pos2(24.32, 20.32), pos2(83.68, 56.48));
    let content = Rect::from_min_max(pos2(30.0, 25.0), pos2(105.0, 71.0));
    let framed = WindowFrame {
        rect,
        corner_radius: CornerRadius::same(8),
        shadow: Shadow {
            offset: [0, 4],
            blur: 12,
            spread: 0,
            color: Color32::from_black_alpha(120),
        },
    };
    let pixels = offscreen.draw(content, Some(&framed), pixels_per_point);
    for (x, y, edge) in [
        (30, 48, "left"),
        (104, 48, "right"),
        (67, 25, "top"),
        (67, 70, "bottom"),
    ] {
        assert_eq!(
            pixel(&pixels, x, y),
            RED,
            "the {edge} edge's outermost pixel keeps the content"
        );
    }
    let corner = pixel(&pixels, 104, 70);
    assert!(corner[0] < 40, "the corner is still cut away: {corner:?}");
    let below = pixel(&pixels, 67, 71);
    assert!(
        below[3] > 0 && below[0] == 0,
        "the shadow starts at the edge, no gap: {below:?}"
    );
    offscreen.painter.destroy();
}
