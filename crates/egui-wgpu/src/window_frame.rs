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
        // Keep `coverage` (the fragment's alpha) of the colour and alpha already there.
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
    use super::FrameUniform;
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
}
