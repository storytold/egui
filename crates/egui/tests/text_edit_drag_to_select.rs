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
        self.time += 0.5; // Long enough that consecutive clicks are not double-clicks.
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
