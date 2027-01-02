use crate::{
    Context, Event, FontDefinitions, Id, InteractOptions, Modifiers, PointerButton,
    PrimaryModifiers, RawInput, Rect, Response, Sense, Ui, pos2, vec2,
};

fn overlay(ui: &Ui, rect: Rect, required: PrimaryModifiers) -> Response {
    ui.interact_opt_with_primary_modifiers(
        rect,
        Id::unique("qualified overlay"),
        Sense::click_and_drag(),
        InteractOptions::default(),
        required,
    )
}

#[derive(Default, Debug)]
struct Seen {
    raw: bool,
    over: bool,
    raw_hover: bool,
    over_hover: bool,
    raw_contains: bool,
    over_contains: bool,
    over_down: bool,
    raw_drag: bool,
    over_drag: bool,
    secondary: bool,
    over_secondary: bool,
}

fn frame(ctx: &Context, events: Vec<Event>, held: Modifiers, qualified: bool) -> Seen {
    frame_with_policy(
        ctx,
        events,
        held,
        qualified.then(|| PrimaryModifiers::exact(Modifiers::ALT)),
    )
}

fn frame_with_policy(
    ctx: &Context,
    mut events: Vec<Event>,
    held: Modifiers,
    policy: Option<PrimaryModifiers>,
) -> Seen {
    let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(100.0, 80.0));
    let mut seen = Seen::default();
    events.push(Event::ModifiersChanged(held));
    let output = ctx.run_ui(
        RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(240.0, 180.0))),
            ..Default::default()
        },
        |ui| {
            let raw = ui.interact(rect, Id::unique("raw control"), Sense::click_and_drag());
            seen.raw = raw.clicked();
            seen.raw_hover = raw.hovered();
            seen.raw_drag = raw.dragged();
            seen.secondary = raw.secondary_clicked();
            if let Some(required) = policy {
                let over = overlay(ui, rect, required);
                seen.over = over.clicked();
                seen.over_hover = over.hovered();
                seen.over_drag = over.dragged();
                seen.over_secondary = over.secondary_clicked();
            }
        },
    );
    output.drop_without_applying_deltas();
    seen
}

fn context() -> Context {
    let ctx = Context::default();
    ctx.set_fonts(FontDefinitions::empty());
    ctx
}

fn button(pressed: bool, modifiers: Modifiers) -> Event {
    Event::PointerButton {
        pos: pos2(50.0, 50.0),
        button: PointerButton::Primary,
        pressed,
        modifiers,
    }
}

#[test]
fn ordinary_raw_control_is_not_blocked_by_a_qualified_overlay() {
    let ctx = context();
    frame(
        &ctx,
        vec![Event::PointerMoved(pos2(50.0, 50.0))],
        Modifiers::NONE,
        true,
    );
    let seen = frame(
        &ctx,
        vec![
            button(true, Modifiers::NONE),
            button(false, Modifiers::NONE),
        ],
        Modifiers::NONE,
        true,
    );
    assert!(seen.raw && !seen.over, "{seen:?}");
}
#[test]
fn a_same_position_alt_click_uses_press_modifiers_after_alt_is_released() {
    for release_alt_first in [false, true] {
        let ctx = context();
        frame(
            &ctx,
            vec![Event::PointerMoved(pos2(50.0, 50.0))],
            Modifiers::NONE,
            true,
        );
        let mut events = vec![button(true, Modifiers::ALT)];
        if release_alt_first {
            events.push(Event::ModifiersChanged(Modifiers::NONE));
        }
        events.push(button(
            false,
            if release_alt_first {
                Modifiers::NONE
            } else {
                Modifiers::ALT
            },
        ));
        let seen = frame(&ctx, events, Modifiers::NONE, true);
        assert!(
            !seen.raw && seen.over,
            "Alt released first={release_alt_first}: {seen:?}"
        );
    }
}

#[test]
fn ordinary_raw_control_without_overlay_is_a_positive_control() {
    let ctx = context();
    frame(
        &ctx,
        vec![Event::PointerMoved(pos2(50.0, 50.0))],
        Modifiers::NONE,
        false,
    );
    let seen = frame(
        &ctx,
        vec![
            button(true, Modifiers::NONE),
            button(false, Modifiers::NONE),
        ],
        Modifiers::NONE,
        false,
    );
    assert!(seen.raw && !seen.over, "{seen:?}");
}

fn raw_modifiers(index: u32) -> Modifiers {
    Modifiers {
        alt: index & 1 != 0,
        ctrl: index & 2 != 0,
        shift: index & 4 != 0,
        mac_cmd: index & 8 != 0,
        command: index & 16 != 0,
    }
}
#[test]
fn exact_raw_flags_and_explicit_unions_do_not_invent_platform_aliases() {
    for wanted in 0..32 {
        let required = PrimaryModifiers::exact(raw_modifiers(wanted));
        for actual in 0..32 {
            assert_eq!(required.accepts(raw_modifiers(actual)), wanted == actual);
        }
    }
    let accepted =
        PrimaryModifiers::exact(Modifiers::ALT).union(PrimaryModifiers::exact(Modifiers {
            alt: true,
            command: true,
            ..Modifiers::NONE
        }));
    for actual in 0..32 {
        let ctx = context();
        frame_with_policy(
            &ctx,
            vec![Event::PointerMoved(pos2(50.0, 50.0))],
            Modifiers::NONE,
            Some(accepted),
        );
        let mods = raw_modifiers(actual);
        let seen = frame_with_policy(
            &ctx,
            vec![button(true, mods), button(false, Modifiers::NONE)],
            Modifiers::NONE,
            Some(accepted),
        );
        assert_eq!(
            seen.over,
            accepted.accepts(mods),
            "raw flags{actual}:{seen:?}"
        );
        assert_eq!(
            seen.raw,
            !accepted.accepts(mods),
            "raw flags{actual}:{seen:?}"
        );
    }
}
#[test]
fn hover_uses_held_modifiers_and_secondary_starts_on_the_raw_control() {
    let ctx = context();
    frame(
        &ctx,
        vec![Event::PointerMoved(pos2(50.0, 50.0))],
        Modifiers::NONE,
        true,
    );
    // The registration takes effect in the next input pass.
    let ordinary = frame(&ctx, vec![], Modifiers::NONE, true);
    assert!(ordinary.raw_hover && !ordinary.over_hover, "{ordinary:?}");
    let alt = frame(&ctx, vec![], Modifiers::ALT, true);
    assert!(!alt.raw_hover && alt.over_hover, "{alt:?}");
    let shift_alt = Modifiers {
        alt: true,
        shift: true,
        ..Modifiers::NONE
    };
    let unmatched = frame(&ctx, vec![], shift_alt, true);
    assert!(
        unmatched.raw_hover && !unmatched.over_hover,
        "{unmatched:?}"
    );
    let secondary = |pressed| Event::PointerButton {
        pos: pos2(50.0, 50.0),
        button: PointerButton::Secondary,
        pressed,
        modifiers: Modifiers::ALT,
    };
    let seen = frame(
        &ctx,
        vec![secondary(true), secondary(false)],
        Modifiers::ALT,
        true,
    );
    assert!(seen.secondary && !seen.over_secondary, "{seen:?}");
}
#[test]
fn press_capture_does_not_become_a_drag_only_because_modifiers_changed() {
    let ctx = context();
    frame(
        &ctx,
        vec![Event::PointerMoved(pos2(50.0, 50.0))],
        Modifiers::NONE,
        true,
    );
    let press = frame(
        &ctx,
        vec![button(true, Modifiers::ALT)],
        Modifiers::NONE,
        true,
    );
    assert!(!press.raw_drag && !press.over_drag, "{press:?}");
    let release = frame(
        &ctx,
        vec![button(false, Modifiers::NONE)],
        Modifiers::NONE,
        true,
    );
    assert!(release.over && !release.raw, "{release:?}");
}
#[test]
fn established_drags_keep_their_owner_across_modifier_changes() {
    for started_alt in [false, true] {
        let ctx = context();
        frame(
            &ctx,
            vec![Event::PointerMoved(pos2(50.0, 50.0))],
            Modifiers::NONE,
            true,
        );
        let before = if started_alt {
            Modifiers::ALT
        } else {
            Modifiers::NONE
        };
        let after = if started_alt {
            Modifiers::NONE
        } else {
            Modifiers::ALT
        };
        frame(&ctx, vec![button(true, before)], before, true);
        let drag = frame(
            &ctx,
            vec![Event::PointerMoved(pos2(80.0, 70.0))],
            after,
            true,
        );
        assert_eq!(
            (drag.raw_drag, drag.over_drag),
            (!started_alt, started_alt),
            "{drag:?}"
        );
    }
}
#[test]
fn same_position_presses_are_not_aliased_by_position_or_final_held_modifiers() {
    for last_alt in [false, true] {
        let ctx = context();
        frame(
            &ctx,
            vec![Event::PointerMoved(pos2(50.0, 50.0))],
            Modifiers::NONE,
            true,
        );
        let first = if last_alt {
            Modifiers::NONE
        } else {
            Modifiers::ALT
        };
        let last = if last_alt {
            Modifiers::ALT
        } else {
            Modifiers::NONE
        };
        let seen = frame(
            &ctx,
            vec![
                button(true, first),
                button(false, first),
                button(true, last),
                button(false, last),
            ],
            Modifiers::NONE,
            true,
        );
        // egui has one clicked owner per pass; verify the final completed click's owner.
        assert_eq!((seen.raw, seen.over), (!last_alt, last_alt), "{seen:?}");
    }
}
#[test]
fn a_secondary_press_at_the_same_position_uses_its_own_candidate_set() {
    for last_primary in [false, true] {
        let ctx = context();
        frame(
            &ctx,
            vec![Event::PointerMoved(pos2(50.0, 50.0))],
            Modifiers::NONE,
            true,
        );
        let secondary = |pressed| Event::PointerButton {
            pos: pos2(50.0, 50.0),
            button: PointerButton::Secondary,
            pressed,
            modifiers: Modifiers::ALT,
        };
        let primary = vec![button(true, Modifiers::ALT), button(false, Modifiers::ALT)];
        let second = vec![secondary(true), secondary(false)];
        let events = if last_primary {
            core::iter::chain(second, primary).collect()
        } else {
            core::iter::chain(primary, second).collect()
        };
        let seen = frame(&ctx, events, Modifiers::ALT, true);
        if last_primary {
            assert!(seen.over && !seen.raw, "{seen:?}");
        } else {
            assert!(seen.secondary && !seen.over_secondary, "{seen:?}");
        }
    }
}
#[test]
fn replayed_shifted_records_keep_the_policy_even_in_a_fresh_context() {
    let producer = context();
    let mut captured = None;
    let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(100.0, 80.0));
    producer
        .run_ui(RawInput::default(), |ui| {
            let mark = ui.ctx().pass_mark();
            overlay(ui, rect, PrimaryModifiers::exact(Modifiers::ALT));
            captured = Some(ui.ctx().pass_records_since(&mark));
        })
        .drop_without_applying_deltas();
    let records = captured.unwrap();
    let mut different = records.clone();
    different.primary_modifiers.insert(
        Id::unique("qualified overlay"),
        PrimaryModifiers::exact(Modifiers::CTRL),
    );
    assert!(matches!(
        records.first_difference(&different, 0.0),
        Some(crate::PassRecordsDiff::Widget { .. })
    ));
    assert!(
        records
            .first_difference(&different, 0.0)
            .unwrap()
            .to_string()
            .contains("primary modifiers")
    );
    assert!(records.first_difference(&records.clone(), 0.0).is_none());
    for offset in [vec2(0.0, 0.0), vec2(20.0, 10.0)] {
        let shifted = records.shifted(&crate::RecordShift {
            offset,
            ran_clip: Rect::EVERYTHING,
            clip: Rect::EVERYTHING,
        });
        for alt in [false, true] {
            let ctx = context();
            let mods = if alt { Modifiers::ALT } else { Modifiers::NONE };
            let at = pos2(50.0, 50.0) + offset;
            let mut result = (false, false);
            for click in [false, false, true] {
                let mut events = vec![Event::PointerMoved(at)];
                if click {
                    for pressed in [true, false] {
                        events.push(Event::PointerButton {
                            pos: at,
                            button: PointerButton::Primary,
                            pressed,
                            modifiers: mods,
                        });
                    }
                }
                events.push(Event::ModifiersChanged(Modifiers::NONE));
                ctx.run_ui(
                    RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        let raw = ui.interact(
                            rect.translate(offset),
                            Id::unique("raw control"),
                            Sense::click_and_drag(),
                        );
                        ctx.replay_pass_records(
                            &shifted,
                            &crate::RecordShift::none(Rect::EVERYTHING),
                        );
                        result = (
                            raw.clicked(),
                            ctx.read_response(Id::unique("qualified overlay"))
                                .unwrap()
                                .clicked(),
                        );
                    },
                )
                .drop_without_applying_deltas();
            }
            assert_eq!(result, (!alt, alt), "offset{offset:?},alt{alt}");
        }
    }
}
#[test]
fn repeated_widget_registration_unions_admission_and_unrestricted_calls_stay_unrestricted() {
    let ctx = context();
    frame(&ctx, vec![], Modifiers::NONE, true);
    let widget = ctx
        .widget_rect_last_pass(Id::unique("qualified overlay"))
        .unwrap();
    let mut rects = crate::WidgetRects::default();
    rects.insert_with_primary_modifiers(
        widget.layer_id,
        widget,
        InteractOptions::default(),
        Some(PrimaryModifiers::exact(Modifiers::ALT)),
    );
    rects.insert_with_primary_modifiers(
        widget.layer_id,
        widget,
        InteractOptions::default(),
        Some(PrimaryModifiers::exact(Modifiers::CTRL)),
    );
    let allowed = rects.primary_modifiers[&widget.id];
    assert!(
        allowed.accepts(Modifiers::ALT)
            && allowed.accepts(Modifiers::CTRL)
            && !allowed.accepts(Modifiers::NONE)
    );
    let different = crate::WidgetRects::default();
    assert!(rects != different);
    rects.insert(widget.layer_id, widget, InteractOptions::default());
    assert!(!rects.primary_modifiers.contains_key(&widget.id));
    rects.clear();
    assert!(rects.primary_modifiers.is_empty());
    rects.insert(widget.layer_id, widget, InteractOptions::default());
    rects.insert_with_primary_modifiers(
        widget.layer_id,
        widget,
        InteractOptions::default(),
        Some(PrimaryModifiers::exact(Modifiers::ALT)),
    );
    assert!(!rects.primary_modifiers.contains_key(&widget.id));
}

fn layered_frame(ctx: &Context, events: Vec<Event>, extend: bool) -> Seen {
    let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(100.0, 80.0));
    let mut seen = Seen::default();
    ctx.run_ui(
        RawInput {
            events,
            ..Default::default()
        },
        |ui| {
            let raw = ui.interact(rect, Id::unique("raw control"), Sense::click_and_drag());
            seen.raw = raw.clicked();
            seen.raw_hover = raw.hovered();
            seen.raw_contains = raw.contains_pointer();
            seen.raw_drag = raw.dragged();
            seen.secondary = raw.secondary_clicked();
            let layer = crate::LayerId::new(crate::Order::Foreground, Id::unique("foreground"));
            let front = ui.new_child(crate::UiBuilder::new().layer_id(layer));
            let mut over = front.interact_opt_with_primary_modifiers(
                rect,
                Id::unique("qualified overlay"),
                if extend {
                    Sense::click()
                } else {
                    Sense::click_and_drag()
                },
                InteractOptions::default(),
                PrimaryModifiers::exact(Modifiers::ALT),
            );
            if extend {
                over = over.interact(Sense::drag());
            }
            seen.over = over.clicked();
            seen.over_hover = over.hovered();
            seen.over_contains = over.contains_pointer();
            seen.over_down = over.is_pointer_button_down_on();
            seen.over_drag = over.dragged();
        },
    )
    .drop_without_applying_deltas();
    seen
}

#[test]
fn foreground_overlay_does_not_turn_a_plain_press_into_a_drag() {
    for key in [PointerButton::Primary, PointerButton::Secondary] {
        let ctx = context();
        let at = pos2(50.0, 50.0);
        let press = |pressed| Event::PointerButton {
            pos: at,
            button: key,
            pressed,
            modifiers: Modifiers::NONE,
        };
        layered_frame(&ctx, vec![Event::PointerMoved(at)], false);
        let down = layered_frame(&ctx, vec![press(true)], false);
        assert!(!down.raw_drag && !down.over_drag, "{down:?}");
        let held = layered_frame(&ctx, vec![Event::ModifiersChanged(Modifiers::ALT)], false);
        assert!(!held.raw_drag && !held.over_drag, "{held:?}");
        let up = layered_frame(&ctx, vec![press(false)], false);
        assert!(
            if key == PointerButton::Primary {
                up.raw
            } else {
                up.secondary
            },
            "{up:?}"
        );
    }
}

#[test]
fn extending_the_response_preserves_primary_admission() {
    for modifiers in [Modifiers::NONE, Modifiers::ALT] {
        let ctx = context();
        layered_frame(&ctx, vec![Event::PointerMoved(pos2(50.0, 50.0))], true);
        let up = layered_frame(
            &ctx,
            vec![button(true, modifiers), button(false, modifiers)],
            true,
        );
        assert_eq!(
            (up.raw, up.over),
            (modifiers == Modifiers::NONE, modifiers == Modifiers::ALT),
            "{up:?}"
        );
    }
}

#[test]
fn widgets_at_uses_the_current_hover_modifiers() {
    let ctx = context();
    let pos = pos2(50.0, 50.0);
    for (mods, target) in [
        (Modifiers::NONE, "raw control"),
        (Modifiers::ALT, "qualified overlay"),
    ] {
        frame(&ctx, vec![Event::PointerMoved(pos)], mods, true);
        let (_, click, drag) = ctx.widgets_at(crate::ViewportId::ROOT, pos).unwrap();
        assert_eq!(click, Some(Id::unique(target)));
        assert_eq!(drag, click);
    }
}

#[test]
fn pending_qualified_press_keeps_its_owner_while_hover_uses_held_modifiers() {
    let ctx = context();
    let at = pos2(50.0, 50.0);
    layered_frame(&ctx, vec![Event::PointerMoved(at)], false);
    let down = layered_frame(
        &ctx,
        vec![
            Event::ModifiersChanged(Modifiers::ALT),
            button(true, Modifiers::ALT),
        ],
        false,
    );
    assert!(
        down.over_hover && down.over_contains && down.over_down && !down.over_drag,
        "{down:?}"
    );

    let held = layered_frame(&ctx, vec![Event::ModifiersChanged(Modifiers::NONE)], false);
    assert!(
        !held.over_hover && !held.over_contains && held.over_down && !held.over_drag,
        "{held:?}"
    );
    // Containment returns to the underlying widget, but egui suppresses its hover
    // while a different widget owns the press.
    assert!(
        held.raw_contains && !held.raw_hover && !held.raw_drag,
        "{held:?}"
    );

    let up = layered_frame(&ctx, vec![button(false, Modifiers::NONE)], false);
    assert!(up.over && !up.raw && !up.over_down, "{up:?}");
}

#[test]
fn visible_registration_replaces_the_invisible_sizing_policy() {
    let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(100.0, 80.0));
    let id = Id::unique("visible replacement");
    for visible_qualified in [false, true] {
        for modifiers in [Modifiers::NONE, Modifiers::ALT] {
            let ctx = context();
            let mut clicks = (false, false);
            for events in [
                vec![Event::PointerMoved(pos2(50.0, 50.0))],
                vec![button(true, modifiers), button(false, modifiers)],
            ] {
                ctx.run_ui(
                    RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        let raw = ui.interact(rect, Id::unique("raw control"), Sense::click());
                        let hidden = ui.new_child(crate::UiBuilder::new().invisible());
                        if visible_qualified {
                            hidden.interact(rect, id, Sense::click());
                        } else {
                            hidden.interact_opt_with_primary_modifiers(
                                rect,
                                id,
                                Sense::click(),
                                InteractOptions::default(),
                                PrimaryModifiers::exact(Modifiers::ALT),
                            );
                        }
                        let visible = if visible_qualified {
                            ui.interact_opt_with_primary_modifiers(
                                rect,
                                id,
                                Sense::click(),
                                InteractOptions::default(),
                                PrimaryModifiers::exact(Modifiers::ALT),
                            )
                        } else {
                            ui.interact(rect, id, Sense::click())
                        };
                        clicks = (raw.clicked(), visible.clicked());
                    },
                )
                .drop_without_applying_deltas();
            }
            let overlay_click = !visible_qualified || modifiers == Modifiers::ALT;
            assert_eq!(clicks, (!overlay_click, overlay_click));
        }
    }
}
