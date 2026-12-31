//! `TextEdit::drag_to_select(false)`: a focused text edit on top of a drag-sensing widget
//! leaves drags to that widget, but clicks and typing still edit the text.

use egui::text::{CCursor, CCursorRange};
use egui::{Context, Event, Id, Modifiers, PointerButton, Pos2, RawInput, Rect, Sense, TextEdit};
use egui::{pos2, vec2};

struct Fixture {
    ctx: Context,
    field: Id,
    text: String,
    drag_to_select: bool,
    time: f64,

    /// How far the widget behind the text edit has been dragged.
    parent_drag: f32,

    /// Screen position of the cursor before each char index of `text`, from the last frame.
    char_pos: Vec<Pos2>,
}

impl Fixture {
    fn new(drag_to_select: bool) -> Self {
        let mut this = Self {
            ctx: Context::default(),
            field: Id::unique("drag-to-select-field"),
            text: "12345678".to_owned(),
            drag_to_select,
            time: 0.0,
            parent_drag: 0.0,
            char_pos: Vec::new(),
        };
        this.frame(vec![]);
        this.ctx.memory_mut(|mem| mem.request_focus(this.field));
        this.frame(vec![]);
        this.set_selection(CCursorRange::one(CCursor::new(0)));
        this
    }

    fn frame(&mut self, events: Vec<Event>) {
        self.frame_after(0.5, events); // Long enough that consecutive clicks are not double-clicks.
    }

    fn frame_after(&mut self, seconds: f64, events: Vec<Event>) {
        self.time += seconds;
        let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(300.0, 30.0));
        let field = self.field;
        let drag_to_select = self.drag_to_select;
        let text = &mut self.text;
        let parent_drag = &mut self.parent_drag;
        let char_pos = &mut self.char_pos;
        let mut output = self.ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 100.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            },
            |ui| {
                // The enclosing widget that wants drags, below the text edit:
                let parent = ui.interact(rect, Id::unique("drag-parent"), Sense::drag());
                *parent_drag += parent.drag_delta().x;

                let output = ui
                    .scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                        TextEdit::singleline(text)
                            .id(field)
                            .desired_width(rect.width())
                            .drag_to_select(drag_to_select)
                            .show(ui)
                    })
                    .inner;
                *char_pos = (0..=output.galley.text().chars().count())
                    .map(|i| {
                        output.galley_pos
                            + output
                                .galley
                                .pos_from_cursor(CCursor::new(i))
                                .center()
                                .to_vec2()
                    })
                    .collect();
            },
        );
        output.textures_delta.clear();
    }

    fn selection(&self) -> Option<CCursorRange> {
        let state = TextEdit::load_state(&self.ctx, self.field)?;
        state.cursor.char_range()
    }

    fn set_selection(&self, range: CCursorRange) {
        let mut state = TextEdit::load_state(&self.ctx, self.field).expect("text edit state");
        state.cursor.set_char_range(Some(range));
        TextEdit::store_state(&self.ctx, self.field, state);
    }

    fn press(&mut self, pos: Pos2, modifiers: Modifiers) {
        self.frame(vec![
            Event::ModifiersChanged(modifiers),
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers,
            },
        ]);
    }

    fn release(&mut self, pos: Pos2, modifiers: Modifiers) {
        self.frame(vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers,
        }]);
        // The modifier keys come up after the mouse button:
        self.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
    }

    fn click(&mut self, pos: Pos2, modifiers: Modifiers) {
        self.press(pos, modifiers);
        self.release(pos, modifiers);
    }

    /// Click `count` times in quick succession: 2 is a double-click, 3 a triple-click.
    fn multi_click(&mut self, pos: Pos2, count: usize) {
        self.frame(vec![Event::PointerMoved(pos)]);
        for _ in 0..count {
            for pressed in [true, false] {
                self.frame_after(
                    0.02,
                    vec![Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    }],
                );
            }
        }
    }

    /// The selected range as sorted char indices.
    fn selected(&self) -> (usize, usize) {
        let [start, end] = self.selection().expect("selection").sorted_cursors();
        (start.index.0, end.index.0)
    }

    fn drag(&mut self, from: Pos2, to: Pos2) {
        self.press(from, Modifiers::NONE);
        for step in 1..=4 {
            let t = step as f32 / 4.0;
            self.frame(vec![Event::PointerMoved(from.lerp(to, t))]);
        }
        self.release(to, Modifiers::NONE);
    }

    fn has_focus(&self) -> bool {
        self.ctx.memory(|mem| mem.has_focus(self.field))
    }
}

#[test]
fn without_drag_to_select_a_drag_goes_to_the_widget_behind() {
    let mut fixture = Fixture::new(false);
    let before = fixture.selection();
    let (from, to) = (fixture.char_pos[2], fixture.char_pos[6]);

    fixture.drag(from, to);

    assert!(fixture.parent_drag > 0.0, "the widget behind gets the drag");
    assert_eq!(fixture.selection(), before, "the drag selects no text");
    assert!(fixture.has_focus(), "the text edit keeps focus");
}

#[test]
fn without_drag_to_select_clicks_and_typing_still_edit() {
    let mut fixture = Fixture::new(false);

    let pos = fixture.char_pos[3];
    fixture.click(pos, Modifiers::NONE);
    assert_eq!(
        fixture.selection(),
        Some(CCursorRange::one(CCursor::new(3))),
        "a click places the cursor"
    );

    let pos = fixture.char_pos[6];
    fixture.click(pos, Modifiers::SHIFT);
    let [start, end] = fixture.selection().expect("selection").sorted_cursors();
    assert_eq!(
        (start.index.0, end.index.0),
        (3, 6),
        "a shift-click extends the selection"
    );

    fixture.frame(vec![Event::Text("x".to_owned())]);
    assert_eq!(fixture.text, "123x78", "typing replaces the selection");
}

#[test]
fn by_default_a_drag_selects_text() {
    let mut fixture = Fixture::new(true);
    let (from, to) = (fixture.char_pos[2], fixture.char_pos[6]);

    fixture.drag(from, to);

    assert!(fixture.parent_drag == 0.0, "the text edit keeps the drag");
    let [start, end] = fixture.selection().expect("selection").sorted_cursors();
    assert!(start.index < end.index, "the drag selects text");
}

/// A fast shift-click, or a slow frame, can put the release of the button and of Shift
/// in the same frame. The click was still made with Shift held.
#[test]
fn shift_click_extends_when_shift_is_released_in_the_same_frame() {
    let mut fixture = Fixture::new(false);
    fixture.click(fixture.char_pos[3], Modifiers::NONE);

    let pos = fixture.char_pos[6];
    fixture.press(pos, Modifiers::SHIFT);
    fixture.frame(vec![
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::SHIFT,
        },
        Event::ModifiersChanged(Modifiers::NONE),
    ]);

    assert_eq!(fixture.selected(), (3, 6));
}

/// The opposite order: Shift goes down right after the click, in the same frame.
#[test]
fn shift_pressed_after_the_click_does_not_change_it() {
    for (clicks, expected) in [(1, (4, 4)), (2, (3, 5))] {
        let mut fixture = Fixture::new(false);
        fixture.text = "aa bb".to_owned();
        fixture.frame(vec![]);

        let pos = fixture.char_pos[4];
        fixture.multi_click(pos, clicks - 1);
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        fixture.frame_after(0.02, vec![Event::PointerMoved(pos), button(true)]);
        fixture.frame_after(
            0.02,
            vec![button(false), Event::ModifiersChanged(Modifiers::SHIFT)],
        );

        assert_eq!(fixture.selected(), expected, "after {clicks} click(s)");
    }
}

/// A double- or triple-clicked word or line stays selected when shift-clicks extend the selection
/// in either direction, whether or not a drag selects text.
#[test]
fn shift_click_keeps_the_double_or_triple_clicked_text_selected() {
    // Text, clicks at index 4, then the index of each shift-click with the expected selection:
    type Case = (&'static str, usize, &'static [(usize, (usize, usize))]);
    let cases: [Case; 4] = [
        ("aa bb", 2, &[(1, (1, 5)), (0, (0, 5)), (2, (2, 5))]),
        ("aa bb cc", 2, &[(7, (3, 7)), (8, (3, 8)), (1, (1, 5))]),
        ("aa bb cc", 3, &[(1, (0, 8))]),
        // After a plain click there is no word to keep:
        ("aa bb cc", 1, &[(7, (4, 7)), (1, (1, 4))]),
    ];

    for drag_to_select in [false, true] {
        for (text, clicks, shift_clicks) in cases {
            let mut fixture = Fixture::new(drag_to_select);
            fixture.text = text.to_owned();
            fixture.frame(vec![]);
            fixture.multi_click(fixture.char_pos[4], clicks);

            for &(index, expected) in shift_clicks {
                fixture.click(fixture.char_pos[index], Modifiers::SHIFT);
                assert_eq!(
                    fixture.selected(),
                    expected,
                    "shift-click at {index} in {text:?} after {clicks} click(s), \
                     drag_to_select({drag_to_select})"
                );
            }
        }
    }
}
