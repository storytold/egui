use std::sync::Arc;

use egui::{
    Color32, Context, FontId, Id, LayerId, Order, PassRecords, PassRecordsDiff, RecordShift, Rect,
    Role, Sense, Stroke, StrokeKind, TextureId, Ui, UiBuilder, WidgetInfo,
    epaint::{PaintCallback, TextShape},
    pos2, vec2,
};

/// The records of `part`, run in one pass of `ctx` after a label it does not include.
fn records(ctx: &Context, mut part: impl FnMut(&mut Ui)) -> PassRecords {
    let mut records = None;
    let output = ctx.run_ui(Default::default(), |ui| {
        ui.label("before");
        let mark = ui.ctx().pass_mark();
        part(ui);
        records = Some(ui.ctx().pass_records_since(&mark));
    });
    output.drop_without_applying_deltas();
    records.expect("the pass ran")
}

fn context() -> Context {
    let ctx = Context::default();
    ctx.enable_accesskit();
    ctx
}

/// A part with text, a widget and its node compares equal to itself in the next pass.
#[test]
fn identical_parts_compare_equal() {
    let ctx = context();
    let part = |ui: &mut Ui| {
        ui.label("text");
        let _ = ui.button("button");
    };
    let first = records(&ctx, part);
    let second = records(&ctx, part);
    assert!(
        !first.widgets().is_empty(),
        "the part placed widgets, so the comparison covers them"
    );
    let diff = first.first_difference(&second, 0.0);
    assert!(diff.is_none(), "{}", diff.expect("a difference"));
}

/// Two callbacks of one type (a backend wraps every callback in its own type) and one rect: the records cannot tell
/// whether they paint the same, so they are a difference.
#[test]
fn a_paint_callback_cannot_be_compared() {
    struct Wrapper {
        _content: u32,
    }
    let ctx = context();
    let callback = |content: u32| {
        move |ui: &mut Ui| {
            ui.label("text");
            ui.painter().add(PaintCallback {
                rect: Rect::from_min_size(pos2(10.0, 10.0), vec2(20.0, 20.0)),
                callback: Arc::new(Wrapper { _content: content }),
            });
        }
    };
    let first = records(&ctx, callback(1));
    let second = records(&ctx, callback(2));
    let diff = first.first_difference(&second, 0.0);
    assert!(
        matches!(diff, Some(PassRecordsDiff::Callback { index: 1, .. })),
        "{diff:?}"
    );
}

/// Shapes on two layers of one order compare equal when a third layer of that order shows up between the passes.
#[test]
fn records_on_several_layers_keep_their_order() {
    let ctx = context();
    let layer = |name: &str| LayerId::new(Order::Foreground, Id::unique(name));
    let [one, two, third] = [layer("one"), layer("two"), layer("third")];
    let pass = |with_third: bool| {
        let mut records = None;
        let output = ctx.run_ui(Default::default(), |ui| {
            if with_third {
                ui.ctx().layer_painter(third).rect_filled(
                    Rect::from_min_size(pos2(0.0, 0.0), vec2(5.0, 5.0)),
                    0.0,
                    Color32::RED,
                );
            }
            let mark = ui.ctx().pass_mark();
            for (n, layer) in [one, two].into_iter().enumerate() {
                ui.ctx().layer_painter(layer).rect_filled(
                    Rect::from_min_size(pos2(n as f32 * 10.0, 0.0), vec2(5.0, 5.0)),
                    0.0,
                    Color32::BLUE,
                );
            }
            records = Some(ui.ctx().pass_records_since(&mark));
        });
        output.drop_without_applying_deltas();
        records.expect("the pass ran")
    };
    let first = pass(false);
    let second = pass(true);
    assert_eq!(first.layers().count(), 2, "the part painted on two layers");
    let diff = first.first_difference(&second, 0.0);
    assert!(diff.is_none(), "{}", diff.expect("a difference"));
}

#[test]
fn a_changed_shape_is_the_first_difference() {
    let ctx = context();
    let first = records(&ctx, |ui| {
        ui.label("left");
    });
    let second = records(&ctx, |ui| {
        ui.label("right");
    });
    let diff = first.first_difference(&second, 0.0);
    assert!(
        matches!(
            diff,
            Some(PassRecordsDiff::Shape {
                index: 0,
                left: Some(_),
                right: Some(_),
                ..
            })
        ),
        "{diff:?}"
    );
}

/// A widget that paints nothing and places the same rect, with another AccessKit label.
#[test]
fn a_changed_node_is_the_first_difference() {
    let ctx = context();
    let widget = |label: &'static str| {
        move |ui: &mut Ui| {
            let response = ui.allocate_response(vec2(20.0, 20.0), Sense::click());
            response.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
        }
    };
    let first = records(&ctx, widget("left"));
    let second = records(&ctx, widget("right"));
    let Some(PassRecordsDiff::Node {
        left: Some((left_id, left)),
        right: Some((right_id, right)),
        ..
    }) = first.first_difference(&second, 0.0)
    else {
        panic!("{:?}", first.first_difference(&second, 0.0));
    };
    assert_eq!(left_id, right_id, "the same widget's node");
    assert_ne!(left.label(), right.label());
}

/// A member node whose registered parent, created before the part, is another.
#[test]
fn a_changed_parent_is_the_first_difference() {
    let ctx = context();
    let member = Id::unique("member");
    let [one, other] = [Id::unique("one"), Id::unique("other")];
    let under = |parent: Id| {
        move |ui: &mut Ui| {
            ui.ctx().register_accesskit_parent(member, parent);
            ui.ctx()
                .accesskit_node_builder(member, |node| node.set_role(Role::RadioButton));
        }
    };
    let parents = |ctx: &Context, parent: Id| {
        let mut records = None;
        let output = ctx.run_ui(Default::default(), |ui| {
            for id in [one, other] {
                ui.ctx()
                    .accesskit_node_builder(id, |node| node.set_role(Role::Group));
            }
            let mark = ui.ctx().pass_mark();
            under(parent)(ui);
            records = Some(ui.ctx().pass_records_since(&mark));
        });
        output.drop_without_applying_deltas();
        records.expect("the pass ran")
    };
    let first = parents(&ctx, one);
    let second = parents(&ctx, other);
    let diff = first.first_difference(&second, 0.0);
    assert!(
        matches!(
            diff,
            Some(PassRecordsDiff::Parent {
                left: Some((left_member, left_parent)),
                right: Some((right_member, right_parent)),
                ..
            }) if left_member == member && right_member == member && left_parent == one && right_parent == other
        ),
        "{diff:?}"
    );
}

/// A part with text, a widget, its node and a clip of its own, run `down` below where it ran first, equals its first
/// records replayed moved by `down`.
#[test]
fn records_replayed_at_an_offset_equal_the_part_run_there() {
    let ctx = context();
    let part = |ui: &mut Ui| {
        ui.label("text");
        let _ = ui.button("button");
        ui.scope(|ui| {
            let inner = Rect::from_min_size(ui.cursor().min, vec2(30.0, 10.0));
            ui.set_clip_rect(inner.intersect(ui.clip_rect()));
            ui.painter()
                .rect_filled(inner.expand(4.0), 0.0, Color32::RED);
            ui.label("clipped");
        });
    };
    // The records of the pass, the clip the part ran under, and what `inside` added below the space.
    let pass = |ctx: &Context, space: f32, inside: &mut dyn FnMut(&mut Ui)| {
        let mut out = None;
        let output = ctx.run_ui(Default::default(), |ui| {
            ui.label("before");
            ui.add_space(space);
            let mark = ui.ctx().pass_mark();
            inside(ui);
            out = Some((ui.ctx().pass_records_since(&mark), ui.clip_rect()));
        });
        output.drop_without_applying_deltas();
        out.expect("the pass ran")
    };
    let down = vec2(0.0, 40.0);
    let (first, clip) = pass(&ctx, 0.0, &mut |ui: &mut Ui| part(ui));
    let (there, clip_there) = pass(&ctx, down.y, &mut |ui: &mut Ui| part(ui));
    assert!(!first.paints_callback());
    let shift = RecordShift {
        offset: down,
        ran_clip: clip,
        clip: clip_there,
    };
    let (replayed, _) = pass(&ctx, down.y, &mut |ui: &mut Ui| {
        ui.ctx().replay_pass_records(&first, &shift);
    });
    assert!(
        first.first_difference(&there, 0.0).is_some(),
        "the part run lower differs from its first run"
    );
    let diff = replayed.first_difference(&there, 0.0);
    assert!(diff.is_none(), "{}", diff.expect("a difference"));
    let diff = first.shifted(&shift).first_difference(&there, 0.0);
    assert!(
        diff.is_none(),
        "shifted records are what the replay adds: {}",
        diff.expect("a difference")
    );
}

/// A part whose ids an invisible `Ui` (a sizing pass) registered earlier in the pass, before a widget that is not the
/// part's, holds what the same part holds in a pass with no sizing `Ui`: its own `Ui` and widgets, above that widget.
#[test]
fn a_part_after_a_sizing_pass_of_its_ids_holds_them_as_a_fresh_part_does() {
    let ctx = context();
    ctx.options_mut(|options| options.warn_on_id_clash = false);
    let buttons = |ui: &mut Ui| {
        let _ = ui.button("a");
        let _ = ui.button("b");
    };
    let builder = || UiBuilder::new().scope_id(Id::unique("part"));
    let pass = |ctx: &Context, sweep: bool| {
        let mut out = None;
        let output = ctx.run_ui(Default::default(), |ui| {
            if sweep {
                // A sizing pass takes no room where it measures.
                buttons(&mut ui.new_child(builder().invisible().sizing_pass()));
            }
            let _ = ui.button("between");
            let mark = ui.ctx().pass_mark();
            ui.scope_builder(builder(), buttons);
            out = Some(ui.ctx().pass_records_since(&mark));
        });
        output.drop_without_applying_deltas();
        out.expect("the pass ran")
    };
    let fresh = pass(&ctx, false);
    let after_sweep = pass(&ctx, true);
    assert!(
        after_sweep
            .widgets()
            .iter()
            .any(|widget| widget.id == Id::unique("part")),
        "the part's own `Ui` is in its records: {:?}",
        after_sweep
            .widgets()
            .iter()
            .map(|w| (w.id, w.visible, w.enabled))
            .collect::<Vec<_>>()
    );
    let diff = after_sweep.first_difference(&fresh, 0.0);
    assert!(diff.is_none(), "{}", diff.expect("a difference"));
}

/// What an invisible painter adds and what an invisible, disabled `Ui` registers (a sizing pass's root included) take
/// no part in the pass, so the records hold none of it.
#[test]
fn records_hold_no_empty_shapes_or_sizing_widgets() {
    let ctx = context();
    let records = records(&ctx, |ui: &mut Ui| {
        ui.scope_builder(UiBuilder::new().invisible(), |ui| {
            ui.painter().rect_filled(
                Rect::from_min_size(pos2(0.0, 0.0), vec2(10.0, 10.0)),
                0.0,
                Color32::RED,
            );
            let _ = ui.button("hidden");
        });
        let builder = UiBuilder::new()
            .layer_id(ui.layer_id())
            .max_rect(ui.max_rect())
            .disabled()
            .invisible()
            .sizing_pass();
        let mut root = Ui::new(ui.ctx().clone(), Id::unique("measure"), builder);
        root.label("measured");
    });
    let diff = records.first_difference(&PassRecords::default(), 0.0);
    assert!(diff.is_none(), "{:?}", diff.expect("a difference"));
}

/// Records know whether they hold a paint callback, which a replay adds only where it was made.
#[test]
fn records_know_they_paint_a_callback() {
    let ctx = context();
    let records = records(&ctx, |ui: &mut Ui| {
        ui.painter().add(PaintCallback {
            rect: Rect::from_min_size(pos2(10.0, 10.0), vec2(20.0, 20.0)),
            callback: Arc::new(()),
        });
    });
    assert!(records.paints_callback());
}

/// Records moved up by a whole pixel from positions off the float grid differ from the part run there by rounding
/// only: they compare equal within a tolerance of 1/256 pt. A part run there 1/64 pt lower does not.
#[test]
fn geometry_compares_within_the_tolerance() {
    let ctx = context();
    // A strip of rects at tenths of a point below the cursor: positions no binary fraction holds.
    let part = |lower: f32| {
        move |ui: &mut Ui| {
            let top = ui.cursor().min.y + lower;
            for tenth in 1..10 {
                let y = top + tenth as f32 * 0.1;
                let rect = Rect::from_min_size(pos2(10.0, y), vec2(4.0, 1.0));
                ui.painter().rect_filled(rect, 0.0, Color32::RED);
            }
        }
    };
    let pass = |ctx: &Context, space: f32, lower: f32| {
        let mut out = None;
        let output = ctx.run_ui(Default::default(), |ui| {
            ui.label("before");
            ui.add_space(space);
            let mark = ui.ctx().pass_mark();
            part(lower)(ui);
            out = Some((ui.ctx().pass_records_since(&mark), ui.clip_rect()));
        });
        output.drop_without_applying_deltas();
        out.expect("the pass ran")
    };
    let (first, clip) = pass(&ctx, 40.0, 0.0);
    let (there, clip_there) = pass(&ctx, 0.0, 0.0);
    let shift = RecordShift {
        offset: vec2(0.0, -40.0),
        ran_clip: clip,
        clip: clip_there,
    };
    let moved = first.shifted(&shift);
    assert!(
        moved.first_difference(&there, 0.0).is_some(),
        "the moved positions differ from the run's by rounding"
    );
    let diff = moved.first_difference(&there, 1.0 / 256.0);
    assert!(diff.is_none(), "{}", diff.expect("a difference"));
    let (lower, _) = pass(&ctx, 0.0, 1.0 / 64.0);
    assert!(
        matches!(
            moved.first_difference(&lower, 1.0 / 256.0),
            Some(PassRecordsDiff::Shape { index: 0, .. })
        ),
        "a part 1/64 pt lower is a difference"
    );
}

/// The tolerance covers positions only: a shift moves no stroke width, texture coordinate, angle or opacity, so a
/// difference in one far below the tolerance is a difference.
#[test]
fn only_positions_compare_within_the_tolerance() {
    let ctx = context();
    let tiny = 1.0 / 1024.0;
    let at = Rect::from_min_size(pos2(10.0, 30.0), vec2(20.0, 20.0));
    let stroked = |width: f32| {
        move |ui: &mut Ui| {
            ui.painter().rect_stroke(
                at,
                0.0,
                Stroke::new(width, Color32::RED),
                StrokeKind::Inside,
            );
        }
    };
    let image = |u: f32| {
        move |ui: &mut Ui| {
            let uv = Rect::from_min_max(pos2(u, 0.0), pos2(u + 0.5, 0.5));
            ui.painter()
                .image(TextureId::Managed(0), at, uv, Color32::WHITE);
        }
    };
    let text = |opacity: f32| {
        move |ui: &mut Ui| {
            let galley =
                ui.painter()
                    .layout_no_wrap("text".to_owned(), FontId::default(), Color32::RED);
            ui.painter()
                .add(TextShape::new(at.min, galley, Color32::RED).with_opacity_factor(opacity));
        }
    };
    let within = 1.0 / 256.0;
    let differs = |a: &PassRecords, b: &PassRecords| {
        matches!(
            a.first_difference(b, within),
            Some(PassRecordsDiff::Shape { .. })
        )
    };
    let moved = |offset: f32| {
        move |ui: &mut Ui| {
            ui.painter()
                .rect_filled(at.translate(vec2(offset, offset)), 0.0, Color32::RED);
        }
    };
    assert!(
        records(&ctx, moved(0.0))
            .first_difference(&records(&ctx, moved(tiny)), within)
            .is_none(),
        "a position within the tolerance compares equal"
    );
    assert!(
        differs(
            &records(&ctx, stroked(1.0)),
            &records(&ctx, stroked(1.0 + tiny))
        ),
        "a stroke width differs"
    );
    assert!(
        differs(
            &records(&ctx, image(0.25)),
            &records(&ctx, image(0.25 + tiny))
        ),
        "a texture coordinate differs"
    );
    assert!(
        differs(&records(&ctx, text(0.5)), &records(&ctx, text(0.5 + tiny))),
        "an opacity differs"
    );
}

/// Replayed children must attach to a parent whose live node replaces its cached node.
fn replayed_accesskit_parent(live_parent: Option<bool>) -> egui::accesskit::TreeUpdate {
    let ctx = context();
    let parent = Id::unique("replayed-parent");
    let cached = [Id::unique("cached-first"), Id::unique("cached-second")];
    let live = [Id::unique("live-first"), Id::unique("live-second")];
    let mut saved = None;
    let first = ctx.run_pass(Default::default(), |ctx| {
        let mark = ctx.pass_mark();
        ctx.accesskit_node_builder(parent, |node| node.set_role(Role::GenericContainer));
        for child in cached {
            ctx.register_accesskit_parent(child, parent);
            ctx.accesskit_node_builder(child, |node| node.set_role(Role::Button));
        }
        saved = Some(ctx.pass_records_since(&mark));
    });
    first.drop_without_applying_deltas();
    let second = ctx.run_pass(Default::default(), |ctx| {
        if let Some(already_linked) = live_parent {
            ctx.accesskit_node_builder(parent, |node| {
                node.set_role(Role::Group);
                node.set_label("live parent");
            });
            for child in live {
                ctx.register_accesskit_parent(child, parent);
                ctx.accesskit_node_builder(child, |node| node.set_role(Role::Button));
            }
            if already_linked {
                ctx.accesskit_node_builder(parent, |node| {
                    node.set_children(vec![
                        live[0].accesskit_id(),
                        cached[0].accesskit_id(),
                        live[1].accesskit_id(),
                        cached[1].accesskit_id(),
                    ]);
                });
            }
        }
        ctx.replay_pass_records(
            saved.as_ref().expect("recorded first pass"),
            &RecordShift::none(Rect::EVERYTHING),
        );
    });
    let update = second
        .platform_output
        .accesskit_update
        .clone()
        .expect("AccessKit enabled");
    second.drop_without_applying_deltas();
    update
}

fn assert_replayed_accesskit_children(live_parent: Option<bool>) {
    let update = replayed_accesskit_parent(live_parent);
    let nodes: std::collections::HashMap<_, _> = update.nodes.into_iter().collect();
    let mut pending = vec![update.tree.expect("root tree").root];
    let mut reached = std::collections::HashSet::new();
    while let Some(id) = pending.pop() {
        if reached.insert(id)
            && let Some(node) = nodes.get(&id)
        {
            pending.extend(node.children());
        }
    }
    let parent = Id::unique("replayed-parent").accesskit_id();
    let cached = [
        Id::unique("cached-first").accesskit_id(),
        Id::unique("cached-second").accesskit_id(),
    ];
    let live = [
        Id::unique("live-first").accesskit_id(),
        Id::unique("live-second").accesskit_id(),
    ];
    for child in cached {
        assert!(
            reached.contains(&child),
            "replayed child {child:?} is detached; parent={:?}",
            nodes[&parent].children()
        );
    }
    let expected = match live_parent {
        None => cached.to_vec(),
        Some(false) => vec![live[0], live[1], cached[0], cached[1]],
        Some(true) => vec![live[0], cached[0], live[1], cached[1]],
    };
    assert_eq!(
        nodes[&parent].children(),
        expected,
        "preserve live/cached child order without duplicating children"
    );
    if live_parent.is_some() {
        assert_eq!(
            nodes[&parent].label(),
            Some("live parent"),
            "the live parent remains authoritative"
        );
        assert_eq!(
            nodes[&parent].role(),
            Role::Group,
            "replay must not replace the live parent role"
        );
    }
}

#[test]
fn replay_attaches_children_to_a_parent_already_live() {
    assert_replayed_accesskit_children(Some(false));
}

#[test]
fn replay_keeps_an_absent_parents_cached_child_order() {
    assert_replayed_accesskit_children(None);
}

#[test]
fn replay_preserves_a_live_parents_existing_child_order_without_duplicates() {
    assert_replayed_accesskit_children(Some(true));
}
