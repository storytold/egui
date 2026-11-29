use egui::{Color32, Context, PassRecords, RecordShift, Rect, Ui, pos2, vec2};

fn record(ctx: &Context, mut draw: impl FnMut(&mut Ui)) -> PassRecords {
    let mut result = None;
    let output = ctx.run_ui(Default::default(), |ui| {
        let mark = ui.ctx().pass_mark();
        draw(ui);
        result = Some(ui.ctx().pass_records_since(&mark));
    });
    output.drop_without_applying_deltas();
    result.expect("the pass ran")
}

fn paint(ui: &mut Ui, x: f32, color: Color32) {
    let rect = Rect::from_min_size(pos2(x, 10.0), vec2(25.0, 20.0));
    ui.painter()
        .with_clip_rect(rect.shrink(2.0))
        .rect_filled(rect, 3.0, color);
}

#[test]
fn nested_replays_record_the_same_order_and_clips_as_real_paint() {
    let ctx = Context::default();
    let child = record(&ctx, |ui| paint(ui, 20.0, Color32::BLUE));
    let real = record(&ctx, |ui| {
        paint(ui, 10.0, Color32::RED);
        paint(ui, 20.0, Color32::BLUE);
        paint(ui, 30.0, Color32::GREEN);
    });
    let mut parent = record(&ctx, |ui| {
        paint(ui, 10.0, Color32::RED);
        ui.ctx()
            .replay_pass_records(&child, &RecordShift::none(ui.clip_rect()));
        paint(ui, 30.0, Color32::GREEN);
    });
    for _ in 0..4 {
        assert!(
            real.first_difference(&parent, 0.0).is_none(),
            "nested replay preserves real paint records"
        );
        parent = record(&ctx, |ui| {
            ui.ctx()
                .replay_pass_records(&parent, &RecordShift::none(ui.clip_rect()));
        });
    }
    let shift = RecordShift {
        offset: vec2(12.0, 8.0),
        ran_clip: Rect::EVERYTHING,
        clip: Rect::from_min_max(pos2(0.0, 0.0), pos2(45.0, 35.0)),
    };
    let moved = record(&ctx, |ui| ui.ctx().replay_pass_records(&parent, &shift));
    assert!(
        parent
            .shifted(&shift)
            .first_difference(&moved, 0.0)
            .is_none(),
        "shifted replay preserves geometry and clips"
    );
}

#[test]
fn a_replay_keeps_the_transform_applied_after_pixel_rounding() {
    let ctx = Context::default();
    let original = record(&ctx, |ui| {
        paint(ui, 10.0, Color32::RED);
        ui.ctx().graphics_mut(|graphics| {
            graphics
                .entry(ui.layer_id())
                .transform_after_rounding(egui::emath::TSTransform::from_scaling(1.25));
        });
    });
    let replayed = record(&ctx, |ui| {
        ui.ctx()
            .replay_pass_records(&original, &RecordShift::none(ui.clip_rect()));
    });
    assert!(
        original.first_difference(&replayed, 0.0).is_none(),
        "replay preserves post-rounding transforms"
    );

    let offset = vec2(12.5, 8.25);
    let shift = RecordShift {
        offset,
        ran_clip: Rect::EVERYTHING,
        clip: Rect::EVERYTHING,
    };
    let moved = record(&ctx, |ui| ui.ctx().replay_pass_records(&original, &shift));
    let expected = record(&ctx, |ui| {
        paint(ui, 10.0, Color32::RED);
        ui.ctx().graphics_mut(|graphics| {
            graphics.entry(ui.layer_id()).transform_after_rounding(
                egui::emath::TSTransform::from_translation(offset)
                    * egui::emath::TSTransform::from_scaling(1.25),
            );
        });
    });
    assert!(
        expected.first_difference(&moved, 0.0).is_none(),
        "moving replay applies its offset in screen space"
    );
}

#[test]
fn callback_records_keep_the_callback_and_use_the_flat_replay_path() {
    use egui::epaint::{PaintCallback, Shape};
    use std::sync::Arc;

    let ctx = Context::default();
    let callback: Arc<dyn core::any::Any + Send + Sync> = Arc::new(123_u32);
    let original = record(&ctx, |ui| {
        paint(ui, 10.0, Color32::RED);
        ui.painter().add(PaintCallback {
            rect: Rect::from_min_size(pos2(20.0, 20.0), vec2(30.0, 30.0)),
            callback: Arc::clone(&callback),
        });
    });
    assert!(
        original.paints_callback(),
        "the captured callback must be detected"
    );
    let output = ctx.run_ui(Default::default(), |ui| {
        ui.ctx()
            .replay_pass_records(&original, &RecordShift::none(ui.clip_rect()));
    });
    assert!(
        !output
            .shapes
            .iter()
            .any(|shape| matches!(shape.shape, Shape::PaintChunk(_))),
        "paint retention follows region visibility and callback fallback"
    );
    let callbacks: Vec<_> = output
        .shapes
        .iter()
        .filter_map(|shape| {
            if let Shape::Callback(callback) = &shape.shape {
                Some(callback)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(callbacks.len(), 1, "the callback is replayed exactly once");
    assert!(
        Arc::ptr_eq(&callbacks[0].callback, &callback),
        "replay preserves callback identity"
    );
    output.drop_without_applying_deltas();
}

#[test]
fn a_region_that_disappears_stops_contributing_retained_paint() {
    use egui::epaint::Shape;

    let ctx = Context::default();
    let original = record(&ctx, |ui| paint(ui, 10.0, Color32::RED));
    let visible = ctx.run_ui(Default::default(), |ui| {
        ui.ctx()
            .replay_pass_records(&original, &RecordShift::none(ui.clip_rect()));
    });
    assert!(
        visible
            .shapes
            .iter()
            .any(|shape| matches!(shape.shape, Shape::PaintChunk(_))),
        "paint retention follows region visibility and callback fallback"
    );
    visible.drop_without_applying_deltas();
    let hidden = ctx.run_ui(Default::default(), |_| {});
    assert!(
        !hidden
            .shapes
            .iter()
            .any(|shape| matches!(shape.shape, Shape::PaintChunk(_))),
        "paint retention follows region visibility and callback fallback"
    );
    hidden.drop_without_applying_deltas();
}
