use alloc::collections::BTreeMap;

use crate::Key;

/// What the keys type on the active keyboard layout, for naming a key the way it is labeled on
/// the user's keyboard.
///
/// Get it from [`crate::Context::keyboard_layout`].
///
/// ```
/// # use egui::{Key, KeyboardLayout};
/// // The key right of `P` on a German keyboard:
/// let layout = KeyboardLayout::new([(Key::OpenBracket, Some('ü'), Some('Ü'))]);
/// assert_eq!(layout.char_at(Key::OpenBracket, false), Some('ü'));
/// assert_eq!(layout.char_at(Key::OpenBracket, true), Some('Ü'));
/// assert_eq!(layout.char_at(Key::Slash, false), None);
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyboardLayout {
    /// What each physical key types without modifiers, and with Shift.
    keys: BTreeMap<Key, [Option<char>; 2]>,
}

impl KeyboardLayout {
    /// From each physical key, the character it types without modifiers, and the one it types
    /// with Shift.
    ///
    /// A dead key is given by its accent. `None` means that the key types nothing there, that it
    /// types more than one character, or that the integration can't tell.
    pub fn new(keys: impl IntoIterator<Item = (Key, Option<char>, Option<char>)>) -> Self {
        Self {
            keys: keys
                .into_iter()
                .filter(|(_, plain, shifted)| plain.is_some() || shifted.is_some())
                .map(|(key, plain, shifted)| (key, [plain, shifted]))
                .collect(),
        }
    }

    /// The character `physical_key` types without modifiers, or with only Shift held.
    ///
    /// For a dead key this is the accent it adds to the next letter.
    ///
    /// `None` means "don't know".
    pub fn char_at(&self, physical_key: Key, shift: bool) -> Option<char> {
        self.keys.get(&physical_key)?[usize::from(shift)]
    }

    /// Each known physical key, with the character it types without modifiers and the one it
    /// types with Shift.
    pub fn keys(&self) -> impl Iterator<Item = (Key, Option<char>, Option<char>)> + '_ {
        self.keys
            .iter()
            .map(|(&key, &[plain, shifted])| (key, plain, shifted))
    }

    /// Is no key known?
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}
