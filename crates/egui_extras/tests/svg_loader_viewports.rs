//! The SVG loader keeps an image for as long as any viewport uses it.
#![cfg(feature = "svg")]

use std::sync::Arc;

use egui::load::{ImagePoll, SizeHint};
use egui::{ColorImage, Context, RawInput, ViewportBuilder, ViewportId};

const URI: &str = "bytes://icon.svg";
const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8"/></svg>"#;

fn input(viewport_id: ViewportId) -> RawInput {
    RawInput {
        viewport_id,
        viewports: core::iter::once((viewport_id, egui::ViewportInfo::default())).collect(),
        ..Default::default()
    }
}

/// Run one pass of the root viewport that shows `windows` in this order, and return the icon each one got.
fn show(ctx: &Context, windows: &[(ViewportId, u32)]) -> Vec<Arc<ColorImage>> {
    let mut images = Vec::new();
    ctx.run_ui(input(ViewportId::ROOT), |ui| {
        for &(id, width) in windows {
            images.push(ui.ctx().show_viewport_immediate(
                id,
                ViewportBuilder::default(),
                |ui, _| match ui.ctx().try_load_image(URI, SizeHint::Width(width)) {
                    Ok(ImagePoll::Ready { image }) => image,
                    Ok(ImagePoll::Pending { .. }) => panic!("the bytes are there"),
                    Err(err) => panic!("{err}"),
                },
            ));
        }
    })
    .textures_delta
    .clear();
    images
}

fn cached_bytes(ctx: &Context) -> usize {
    ctx.loaders()
        .image
        .lock()
        .iter()
        .map(|loader| loader.byte_size())
        .sum()
}

#[test]
fn an_svg_shown_at_two_sizes_in_two_windows_is_rasterized_once() {
    Context::set_immediate_viewport_renderer(|ctx, immediate| {
        let mut show = immediate.viewport_ui_cb;
        ctx.run_ui(input(immediate.ids.this), |ui| show(ui))
            .textures_delta
            .clear();
    });
    let ctx = Context::default();
    ctx.set_embed_viewports(false);
    egui_extras::install_image_loaders(&ctx);
    ctx.include_bytes(URI, SVG);
    let first = ViewportId::from_hash_of("first");
    let second = ViewportId::from_hash_of("second");

    // The windows open some passes apart, so their pass counts differ, and the later one is drawn first.
    for _ in 0..5 {
        show(&ctx, &[(first, 16)]);
    }
    let one_size = cached_bytes(&ctx);
    let windows = [(second, 32), (first, 16)];
    let images = show(&ctx, &windows);
    for _ in 0..10 {
        for (image, before) in core::iter::zip(show(&ctx, &windows), &images) {
            assert!(Arc::ptr_eq(&image, before), "the SVG was rasterized again");
        }
    }

    // The second window closes: its size is dropped in the pass that no longer shows it.
    show(&ctx, &[(first, 16)]);
    assert_eq!(cached_bytes(&ctx), one_size);

    show(&ctx, &[]);
    assert_eq!(cached_bytes(&ctx), one_size, "the only size stays cached");
}
