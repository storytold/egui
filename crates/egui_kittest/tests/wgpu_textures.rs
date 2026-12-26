#![cfg(feature = "wgpu")]

use std::sync::Arc;

use egui::{
    Color32, ColorImage, TextureHandle, TextureId, TextureOptions, Vec2, epaint::ImageDelta,
    mutex::Mutex,
};
use egui_kittest::{
    Harness,
    wgpu::{WgpuTestRenderer, create_render_state, default_wgpu_setup},
};
use egui_wgpu::{RendererOptions, wgpu};

fn image(size: [usize; 2], color: Color32) -> ColorImage {
    ColorImage::new(size, vec![color; size[0] * size[1]])
}

/// A full update of a managed texture at the size it already has writes into that texture, and
/// keeps its bind group while the options stay the same. A full update at another size allocates
/// a new texture of that size.
#[test]
fn full_update_at_the_same_size_reuses_the_texture() {
    let state = create_render_state(default_wgpu_setup(), RendererOptions::PREDICTABLE);
    let mut renderer = state.renderer.write();
    let id = TextureId::Managed(1);
    let set = |renderer: &mut egui_wgpu::Renderer, delta: &ImageDelta| {
        renderer.update_texture(&state.device, &state.queue, id, delta);
        let texture = renderer.texture(&id).expect("the texture is allocated");
        (
            texture.texture.clone().expect("a managed texture"),
            texture.bind_group.clone(),
        )
    };

    let (first, first_group) = set(
        &mut renderer,
        &ImageDelta::full(image([64, 32], Color32::RED), TextureOptions::LINEAR),
    );
    let (second, second_group) = set(
        &mut renderer,
        &ImageDelta::full(image([64, 32], Color32::BLUE), TextureOptions::LINEAR),
    );
    assert!(first == second, "the same size writes into the texture");
    assert!(
        first_group == second_group,
        "the same options keep the bind group"
    );

    let (third, third_group) = set(
        &mut renderer,
        &ImageDelta::full(image([64, 32], Color32::GREEN), TextureOptions::NEAREST),
    );
    assert!(first == third, "other options still write into the texture");
    assert!(
        first_group != third_group,
        "other options make a new bind group"
    );

    let (fourth, _) = set(
        &mut renderer,
        &ImageDelta::full(image([32, 64], Color32::WHITE), TextureOptions::NEAREST),
    );
    assert!(first != fourth, "another size allocates a new texture");
    assert_eq!(
        fourth.size(),
        wgpu::Extent3d {
            width: 32,
            height: 64,
            depth_or_array_layers: 1
        }
    );
}

/// An image set again at the same size draws its new pixels.
#[test]
fn image_set_again_at_the_same_size_draws_its_new_pixels() {
    let color = Arc::new(Mutex::new(Color32::RED));
    let shown = Arc::clone(&color);
    let mut texture: Option<TextureHandle> = None;
    let mut harness = Harness::builder()
        .with_size(Vec2::new(40.0, 40.0))
        .wgpu()
        .build_ui(move |ui| {
            let pixels = image([8, 8], *shown.lock());
            let handle = match &mut texture {
                Some(handle) => {
                    handle.set(pixels, TextureOptions::NEAREST);
                    handle
                }
                None => texture.insert(ui.ctx().load_texture(
                    "image",
                    pixels,
                    TextureOptions::NEAREST,
                )),
            };
            ui.painter().image(
                handle.id(),
                ui.ctx().content_rect(),
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        });

    let center = |harness: &mut Harness<'_>| {
        let rendered = harness.render().expect("rendered");
        let [r, g, b, _] = rendered
            .get_pixel(rendered.width() / 2, rendered.height() / 2)
            .0;
        Color32::from_rgb(r, g, b)
    };
    assert_eq!(center(&mut harness), Color32::RED);
    *color.lock() = Color32::BLUE;
    harness.run();
    assert_eq!(center(&mut harness), Color32::BLUE);
}

/// Shapes, text and an image look the same with the default texture sampling, which takes a
/// shortcut for plain shapes on a software adapter, as with the predictable one.
#[test]
fn default_sampling_draws_the_same_picture_as_predictable_sampling() {
    let render = |options: RendererOptions| {
        let mut texture: Option<TextureHandle> = None;
        let mut harness = Harness::builder()
            .with_size(Vec2::new(120.0, 80.0))
            .renderer(WgpuTestRenderer::from_render_state(create_render_state(
                default_wgpu_setup(),
                options,
            )))
            .build_ui(move |ui| {
                // The first texel, at uv (0, 0), is not white.
                let texture = texture.get_or_insert_with(|| {
                    let mut pixels = image([2, 2], Color32::BLUE);
                    pixels.pixels[0] = Color32::RED;
                    ui.ctx()
                        .load_texture("image", pixels, TextureOptions::NEAREST)
                });
                let painter = ui.painter();
                painter.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(4.0, 4.0), Vec2::splat(40.0)),
                    8.0,
                    Color32::from_rgba_unmultiplied(200, 120, 40, 180),
                );
                painter.image(
                    texture.id(),
                    egui::Rect::from_min_size(egui::pos2(60.0, 4.0), Vec2::splat(40.0)),
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
                painter.text(
                    egui::pos2(4.0, 50.0),
                    egui::Align2::LEFT_TOP,
                    "Text",
                    egui::FontId::default(),
                    Color32::WHITE,
                );
            });
        harness.render().expect("rendered")
    };

    let predictable = render(RendererOptions::PREDICTABLE);
    let default = render(RendererOptions {
        dithering: false,
        ..Default::default()
    });
    let difference = predictable
        .as_raw()
        .iter()
        .zip(default.as_raw())
        .map(|(a, b)| a.abs_diff(*b))
        .max();
    assert!(difference <= Some(2), "difference {difference:?}");
}
