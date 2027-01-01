//! The Emacs-style Control keys of the macOS text system in a focused `TextEdit`.

use egui::os::OperatingSystem;
use egui::text::{CCursor, CCursorRange};
use egui::{Context, Event, Id, Key, Modifiers, RawInput, TextEdit};

struct Field {
    ctx: Context,
    id: Id,
    text: String,
    multiline: bool,
}

impl Field {
    fn new(os: OperatingSystem, text: &str, multiline: bool, caret: usize) -> Self {
        let ctx = Context::default();
        ctx.set_os(os);
        let mut field = Self {
            ctx,
            id: Id::unique("mac-control-keys"),
            text: text.to_owned(),
            multiline,
        };
        field.frame(vec![]);
        field
            .ctx
            .memory_mut(|memory| memory.request_focus(field.id));
        field.frame(vec![]);
        field.select(caret, caret);
        field
    }

    fn select(&mut self, anchor: usize, caret: usize) {
        let mut state = TextEdit::load_state(&self.ctx, self.id).expect("a shown text field");
        state.cursor.set_char_range(Some(CCursorRange::two(
            CCursor::new(anchor),
            CCursor::new(caret),
        )));
        state.store(&self.ctx, self.id);
        self.frame(vec![]);
    }

    fn caret(&self) -> usize {
        let state = TextEdit::load_state(&self.ctx, self.id).expect("a shown text field");
        state.cursor.char_range().expect("a cursor").primary.index.0
    }

    fn frame(&mut self, events: Vec<Event>) {
        let input = RawInput {
            events,
            ..Default::default()
        };
        let (id, multiline, text) = (self.id, self.multiline, &mut self.text);
        let mut output = self.ctx.run_ui(input, |ui| {
            let edit = if multiline {
                TextEdit::multiline(text)
            } else {
                TextEdit::singleline(text)
            };
            ui.add(edit.id(id));
        });
        output.textures_delta.clear();
    }

    fn ctrl(&mut self, key: Key) {
        let modifiers = Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        };
        let event = |pressed| Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        };
        self.frame(vec![event(true), event(false)]);
    }
}

#[test]
fn ctrl_d_deletes_forward() {
    let mut field = Field::new(OperatingSystem::Mac, "Lisbon", false, 2);
    field.ctrl(Key::D);
    assert_eq!(field.text, "Libon");
    assert_eq!(field.caret(), 2, "the caret stays put");

    field.select(0, 3);
    field.ctrl(Key::D);
    assert_eq!(field.text, "on", "a selection goes");
}

#[test]
fn ctrl_t_swaps_the_characters_around_the_caret() {
    let mut field = Field::new(OperatingSystem::Mac, "Lsibon", false, 2);
    field.ctrl(Key::T);
    assert_eq!(field.text, "Lisbon");
    assert_eq!(field.caret(), 3, "the caret moves past the pair");

    let mut field = Field::new(OperatingSystem::Mac, "Porot", false, 5);
    field.ctrl(Key::T);
    assert_eq!(field.text, "Porto", "at the end, the last two swap");

    for line_break in ["\n", "\r\n"] {
        let text = format!("ab{line_break}cd");
        let line_start = text.chars().count() - 2;
        let mut field = Field::new(OperatingSystem::Mac, &text, true, line_start);
        field.ctrl(Key::T);
        assert_eq!(field.text, text, "nothing at the start of a line");

        field.select(2, 2);
        field.ctrl(Key::T);
        assert_eq!(
            field.text,
            format!("ba{line_break}cd"),
            "at the end of a line, the last two swap"
        );
    }
}

#[test]
fn ctrl_o_opens_a_line_without_moving_the_caret() {
    let mut field = Field::new(OperatingSystem::Mac, "ab", true, 1);
    field.ctrl(Key::O);
    assert_eq!(field.text, "a\nb");
    assert_eq!(field.caret(), 1);

    let mut field = Field::new(OperatingSystem::Mac, "ab", false, 1);
    field.ctrl(Key::O);
    assert_eq!(field.text, "ab", "a one-line field has no lines to open");
}

#[test]
fn ctrl_y_pastes_back_what_ctrl_k_deleted() {
    let mut field = Field::new(OperatingSystem::Mac, "Lisbon, Portugal", false, 6);
    field.ctrl(Key::K);
    assert_eq!(field.text, "Lisbon");
    field.select(0, 0);
    field.ctrl(Key::Y);
    assert_eq!(field.text, ", PortugalLisbon");
}

#[test]
fn ctrl_y_after_ctrl_w_pastes_the_word() {
    let mut field = Field::new(OperatingSystem::Mac, "old town", false, 8);
    field.ctrl(Key::W);
    assert_eq!(field.text, "old ");
    field.select(0, 0);
    field.ctrl(Key::Y);
    assert_eq!(field.text, "townold ");
}

#[test]
fn off_macos_the_keys_are_left_to_the_app() {
    let mut field = Field::new(OperatingSystem::Windows, "Lisbon", false, 2);
    for key in [Key::D, Key::T, Key::Y] {
        field.ctrl(key);
    }
    assert_eq!(field.text, "Lisbon");
}
