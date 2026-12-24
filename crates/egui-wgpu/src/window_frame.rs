//! Finishes a window's own frame after its content: rounds the corners and draws the shadow behind the window
//! ([`egui::ViewportCommand::WindowFrame`]).

use std::borrow::Cow;

use egui::WindowFrame;
use wgpu::util::DeviceExt as _;

/// The frame in physical pixels, as `window_frame.wgsl` reads it.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct FrameUniform {
    rect: [f32; 4],
    radii: [f32; 4],
    shadow_rect: [f32; 4],
    shadow_radii: [f32; 4],
    shadow_color: [f32; 4],
    shadow_fade: [f32; 4],
}

impl FrameUniform {
    fn new(frame: &WindowFrame, pixels_per_point: f32) -> Self {
        use egui::emath::GuiRounding as _;
        // On the pixel grid, as egui rounds the window's content: the edges between the corners are whole pixels,
        // which the clip leaves as they are.
        let frame = &WindowFrame {
            rect: frame.rect.round_to_pixels(pixels_per_point),
            ..*frame
        };
        let px = |points: f32| points * pixels_per_point;
        let rect = |r: egui::Rect| [px(r.min.x), px(r.min.y), px(r.max.x), px(r.max.y)];
        let radii = |r: epaint::CornerRadiusF32| [px(r.nw), px(r.ne), px(r.sw), px(r.se)];
        let (shadow_rect, shadow_radii, fade) = frame.shadow_fade();
        Self {
            rect: rect(frame.rect),
            radii: radii(frame.corner_radius.into()),
            shadow_rect: rect(shadow_rect),
            shadow_radii: radii(shadow_radii),
            shadow_color: frame.shadow.color.to_array().map(|c| f32::from(c) / 255.0),
            // An unblurred shadow still gets a pixel of anti-aliasing, as the tessellator feathers it.
            shadow_fade: [px(fade).max(1.0), 0.0, 0.0, 0.0],
        }
    }
}

/// Draws the frame: the last two draws of a pass, over the whole target.
pub(crate) struct WindowFramer {
    clip: wgpu::RenderPipeline,
    shadow: wgpu::RenderPipeline,
    uniform: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

impl WindowFramer {
    /// A framer for passes that draw to `format` with the renderer's `options` (its samples and depth attachment).
    pub(crate) fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        options: &crate::RendererOptions,
    ) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("egui_window_frame"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(include_str!("window_frame.wgsl"))),
        });
        let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("egui_window_frame_uniform"),
            contents: bytemuck::bytes_of(&FrameUniform::new(
                &WindowFrame {
                    rect: egui::Rect::NOTHING,
                    corner_radius: egui::CornerRadius::ZERO,
                    shadow: egui::Shadow::NONE,
                },
                1.0,
            )),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("egui_window_frame_layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("egui_window_frame_bind_group"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("egui_window_frame_pipeline_layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |label: &str, fragment: &str, blend: wgpu::BlendComponent| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_main"),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                primitive: wgpu::PrimitiveState::default(),
                // The pass's depth attachment, untouched.
                depth_stencil: options
                    .depth_stencil_format
                    .map(|format| wgpu::DepthStencilState {
                        format,
                        depth_write_enabled: Some(false),
                        depth_compare: Some(wgpu::CompareFunction::Always),
                        stencil: wgpu::StencilState::default(),
                        bias: wgpu::DepthBiasState::default(),
                    }),
                multisample: wgpu::MultisampleState {
                    count: options.msaa_samples.max(1),
                    mask: !0,
                    alpha_to_coverage_enabled: false,
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(fragment),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState {
                            color: blend,
                            alpha: blend,
                        }),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        // Keep `coverage` (the fragment's alpha) of the color and alpha already there. On an sRGB target the blend
        // runs on linear values, so an anti-aliased pixel along an arc keeps `coverage` of its linear color, which is
        // a little brighter than `coverage` of its gamma color; egui's own anti-aliased edges blend the same way on
        // such a target.
        let clip = pipeline(
            "egui_window_frame_clip",
            "fs_clip",
            wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Zero,
                dst_factor: wgpu::BlendFactor::SrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
        );
        // Under what is there: the shadow fills what the window leaves transparent.
        let shadow = pipeline(
            "egui_window_frame_shadow",
            if format.is_srgb() {
                "fs_shadow_linear_framebuffer"
            } else {
                "fs_shadow_gamma_framebuffer"
            },
            wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::OneMinusDstAlpha,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
        );
        Self {
            clip,
            shadow,
            uniform,
            bind_group,
        }
    }

    /// Finishes `frame` (in points) over what `pass` has drawn to a target of `size_in_pixels`.
    pub(crate) fn draw(
        &self,
        queue: &wgpu::Queue,
        pass: &mut wgpu::RenderPass<'static>,
        size_in_pixels: [u32; 2],
        frame: &WindowFrame,
        pixels_per_point: f32,
    ) {
        let [width, height] = size_in_pixels;
        if width == 0 || height == 0 {
            return;
        }
        queue.write_buffer(
            &self.uniform,
            0,
            bytemuck::bytes_of(&FrameUniform::new(frame, pixels_per_point)),
        );
        // The content's last draw left its own viewport and scissor rectangle: the frame covers the whole target.
        pass.set_viewport(0.0, 0.0, width as f32, height as f32, 0.0, 1.0);
        pass.set_scissor_rect(0, 0, width, height);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.set_pipeline(&self.clip);
        pass.draw(0..3, 0..1);
        if frame.shadow.color.a() > 0 {
            pass.set_pipeline(&self.shadow);
            pass.draw(0..3, 0..1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FrameUniform, WindowFramer};
    use egui::{Color32, CornerRadius, Rect, Shadow, WindowFrame, pos2};

    fn frame(shadow: Shadow) -> WindowFrame {
        WindowFrame {
            rect: Rect::from_min_max(pos2(20.0, 20.0), pos2(220.0, 120.0)),
            corner_radius: CornerRadius::same(8),
            shadow,
        }
    }

    #[test]
    fn the_frame_is_in_physical_pixels() {
        let shadow = Shadow {
            offset: [0, 4],
            blur: 12,
            spread: 0,
            color: Color32::from_black_alpha(80),
        };
        let at_1 = FrameUniform::new(&frame(shadow), 1.0);
        let at_2 = FrameUniform::new(&frame(shadow), 2.0);
        for (two, one) in [
            (at_2.rect, at_1.rect),
            (at_2.radii, at_1.radii),
            (at_2.shadow_rect, at_1.shadow_rect),
        ] {
            assert!(core::iter::zip(two, one).all(|(two, one)| two > one));
        }
        assert!(at_2.shadow_fade[0] > at_1.shadow_fade[0]);
    }

    #[test]
    fn an_unblurred_shadow_keeps_a_pixel_of_anti_aliasing() {
        let sharp = Shadow {
            blur: 0,
            ..Shadow::NONE
        };
        assert!(FrameUniform::new(&frame(sharp), 1.0).shadow_fade[0] >= 1.0);
    }

    /// The finished pixels of a window drawn offscreen: its content (opaque red inside `content_rect`, in physical
    /// pixels, transparent elsewhere, as a transparent window clears and paints it), then `frame` if any at
    /// `pixels_per_point`, read back as RGBA.
    struct Offscreen {
        device: wgpu::Device,
        queue: wgpu::Queue,
    }

    const SIZE: [u32; 2] = [128, 96];
    const RED: [u8; 4] = [255, 0, 0, 255];

    impl Offscreen {
        fn new() -> Self {
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                backends: wgpu::Backends::all() - wgpu::Backends::BROWSER_WEBGPU,
                ..wgpu::InstanceDescriptor::new_without_display_handle()
            });
            // As egui_kittest's GPU tests: a software adapter if there is one, else any; without an adapter the test
            // fails, it isn't skipped.
            let request = |force_fallback_adapter| {
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::LowPower,
                    force_fallback_adapter,
                    ..Default::default()
                }))
            };
            let adapter = request(true).or_else(|_| request(false)).expect(
                "the window frame pixel test needs a wgpu adapter: a GPU, or a software one such as lavapipe",
            );
            let (device, queue) =
                pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                    .expect("a wgpu device");
            Self { device, queue }
        }

        fn draw(
            &self,
            format: wgpu::TextureFormat,
            content_rect: egui::Rect,
            frame: Option<&WindowFrame>,
            pixels_per_point: f32,
        ) -> Vec<[u8; 4]> {
            use wgpu::util::DeviceExt as _;
            let [width, height] = SIZE;
            let content: Vec<u8> = (0..height)
                .flat_map(|y| (0..width).map(move |x| (x, y)))
                .flat_map(|(x, y)| {
                    if content_rect.contains(pos2(x as f32 + 0.5, y as f32 + 0.5)) {
                        RED
                    } else {
                        [0; 4]
                    }
                })
                .collect();
            let texture = self.device.create_texture_with_data(
                &self.queue,
                &wgpu::TextureDescriptor {
                    label: Some("window_frame_test"),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::COPY_SRC
                        | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &content,
            );
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            if let Some(frame) = frame {
                let framer =
                    WindowFramer::new(&self.device, format, &crate::RendererOptions::default());
                let mut pass = encoder
                    .begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("window_frame_test"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Load,
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    })
                    .forget_lifetime();
                framer.draw(&self.queue, &mut pass, SIZE, frame, pixels_per_point);
            }
            let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("window_frame_test_readback"),
                size: u64::from(row * height),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                texture.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(row),
                        rows_per_image: Some(height),
                    },
                },
                wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
            );
            self.queue.submit([encoder.finish()]);
            buffer.slice(..).map_async(wgpu::MapMode::Read, |result| {
                result.expect("map the readback");
            });
            self.device
                .poll(wgpu::PollType::wait_indefinitely())
                .expect("wait for the readback");
            let data = buffer
                .slice(..)
                .get_mapped_range()
                .expect("read the mapped readback");
            (0..height)
                .flat_map(|y| (0..width).map(move |x| (x, y)))
                .map(|(x, y)| {
                    let at = (y * row + x * 4) as usize;
                    [data[at], data[at + 1], data[at + 2], data[at + 3]]
                })
                .collect()
        }
    }

    fn pixel(pixels: &[[u8; 4]], x: u32, y: u32) -> [u8; 4] {
        pixels[(y * SIZE[0] + x) as usize]
    }

    #[test]
    fn a_framed_window_has_transparent_corners_and_a_shadow_and_is_square_again_without_its_frame()
    {
        let offscreen = Offscreen::new();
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
        for format in [
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureFormat::Rgba8UnormSrgb,
        ] {
            // Floating: the content stops at the rectangle, the band around it is transparent.
            let with_frame = offscreen.draw(format, rect, Some(&framed), 1.0);
            let center = pixel(&with_frame, 64, 45);
            assert_eq!(
                center, RED,
                "{format:?}: the window's inside keeps its content"
            );
            for (x, y) in [(24, 20), (103, 20), (24, 69), (103, 69)] {
                let corner = pixel(&with_frame, x, y);
                assert!(
                    corner[0] < 40 && corner[3] < center[3],
                    "{format:?}: the content is cut away at the corner ({x}, {y}): {corner:?}"
                );
            }
            // Along an edge, away from the corners, the window stays square and opaque.
            assert_eq!(
                pixel(&with_frame, 64, 20),
                RED,
                "{format:?}: the top edge between the corners"
            );
            let below = pixel(&with_frame, 64, 74);
            assert!(
                below[3] > 0 && below[0] == 0,
                "{format:?}: the shadow shows outside the window: {below:?}"
            );
            let far = pixel(&with_frame, 1, 1);
            assert_eq!(
                far[3], 0,
                "{format:?}: past the shadow the band stays transparent: {far:?}"
            );

            // The frame cleared (maximized: the content fills the window): opaque to the square corners, no shadow.
            let whole =
                Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(SIZE[0] as f32, SIZE[1] as f32));
            let cleared = offscreen.draw(format, whole, None, 1.0);
            assert!(
                cleared.iter().all(|p| *p == RED),
                "{format:?}: without a frame every pixel is the window's own"
            );
            // And a frame that is only a rectangle (no radius, no shadow) changes nothing inside it.
            let square = WindowFrame {
                rect: whole,
                corner_radius: CornerRadius::ZERO,
                shadow: Shadow::NONE,
            };
            let squared = offscreen.draw(format, whole, Some(&square), 1.0);
            assert!(
                squared.iter().all(|p| *p == RED),
                "{format:?}: a square frame without a shadow leaves the window as it is"
            );
        }
    }

    #[test]
    fn at_a_fractional_scale_the_edges_stay_opaque_and_the_shadow_meets_them() {
        let offscreen = Offscreen::new();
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
        for format in [
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureFormat::Rgba8UnormSrgb,
        ] {
            let pixels = offscreen.draw(format, content, Some(&framed), pixels_per_point);
            for (x, y, edge) in [
                (30, 48, "left"),
                (104, 48, "right"),
                (67, 25, "top"),
                (67, 70, "bottom"),
            ] {
                assert_eq!(
                    pixel(&pixels, x, y),
                    RED,
                    "{format:?}: the {edge} edge's outermost pixel keeps the content"
                );
            }
            let corner = pixel(&pixels, 104, 70);
            assert!(
                corner[0] < 40,
                "{format:?}: the corner is still cut away: {corner:?}"
            );
            let below = pixel(&pixels, 67, 71);
            assert!(
                below[3] > 0 && below[0] == 0,
                "{format:?}: the shadow starts at the edge, no gap: {below:?}"
            );
        }
    }
}
