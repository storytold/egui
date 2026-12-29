//! Turning DOM `KeyboardEvent` values into egui keys and text.
//!
//! Kept free of `web-sys` so the logic can be tested natively.

use unicode_script::{Script, UnicodeScript as _};

/// Whether `key`, a `KeyboardEvent.key` value, names a key rather than the text it types.
///
/// Named key values (`Enter`, `AltGraph`, `Dead`, `Unidentified`, `F1`, `Soft1`, …) are ASCII
/// alphanumerics that start with an uppercase letter and are longer than one character.
/// Length alone doesn't decide: some keys type several characters (Arabic keyboards type `لا`
/// with one key).
pub fn is_named_key(key: &str) -> bool {
    key.len() > 1
        && key.starts_with(|c: char| c.is_ascii_uppercase())
        && key.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// The text typed by a key press with this `KeyboardEvent.key` value, if any.
pub fn text_from_key(key: &str) -> Option<&str> {
    (!key.is_empty() && !is_named_key(key)).then_some(key)
}

/// The letter key for a `KeyboardEvent.code` value `KeyA` … `KeyZ`.
fn letter_for_code(code: &str) -> Option<egui::Key> {
    let letter = code.strip_prefix("Key")?;
    if letter.len() == 1 && letter.bytes().all(|b| b.is_ascii_uppercase()) {
        egui::Key::from_name(letter)
    } else {
        None
    }
}

/// Whether a layout is Latin, from the characters its keys `KeyA` … `KeyZ` type.
///
/// Latin layouts put punctuation on a few of those keys (Dvorak's `'`, AZERTY's `,`), and
/// non-Latin ones put ASCII punctuation on some (Hebrew `/`, Greek `;`), so the majority decides.
/// `None` when there are no characters to judge by.
pub fn layout_is_latin<'a>(letter_key_chars: impl IntoIterator<Item = &'a str>) -> Option<bool> {
    let mut total = 0;
    let mut ascii_letters = 0;
    for key in letter_key_chars {
        total += 1;
        if key.len() == 1 && key.bytes().all(|b| b.is_ascii_alphabetic()) {
            ascii_letters += 1;
        }
    }
    (total > 0).then_some(2 * ascii_letters > total)
}

/// What one plain press (no modifiers) of a letter key says about the layout:
/// `Some(true)` for an ASCII letter, `Some(false)` for any other letter, `None` for punctuation.
fn press_evidence(key: &str, code: &str) -> Option<bool> {
    letter_for_code(code)?;
    let first = key.chars().next()?;
    if key.len() == 1 && first.is_ascii_alphabetic() {
        Some(true)
    } else if first.is_alphabetic() && !first.is_ascii() {
        Some(false)
    } else {
        None
    }
}

/// How many non-Latin letters in a row it takes to decide the layout isn't Latin, when there is
/// no layout map. More than one, so a Latin layout with a few non-ASCII letters on its letter
/// keys (Turkish `ı`, Northern Sami `á`) doesn't flip on every one of them.
const NON_LATIN_RUN: u8 = 3;

/// The keys of one `keydown` event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyDown {
    /// The logical key, for [`egui::Event::Key::key`].
    pub key: Option<egui::Key>,

    /// The key at this position on a US layout, for [`egui::Event::Key::physical_key`].
    pub physical_key: Option<egui::Key>,

    /// The press contradicts the layout map: the user may have switched layouts since it was read.
    pub query_layout_map: bool,
}

/// The key a DOM `Numpad*` code contributed to `Event::Key`'s logical-or-physical
/// fallback before `Key::Numpad*` existed: an unidentified numpad key fell back to
/// its collapsed main-row logical (`Numpad1` → `Num1`, `NumpadComma` → `Comma`).
/// The one code nothing mapped to, `NumpadMultiply` (`*` has no egui `Key`), falls
/// back to its physical identity like every other code — otherwise its press and
/// release would dispatch no `Event::Key` at all and `physical_key` could never be
/// observed. So `NumpadMultiply` is the one numpad key whose logical `key` is a
/// `Key::Numpad*` variant. `physical_key` still reports the real `Numpad*` identity
/// for consumers that opt into it.
fn logical_fallback_key(code: &str, physical_key: Option<egui::Key>) -> Option<egui::Key> {
    use egui::Key;
    match code {
        "NumpadEnter" => Some(Key::Enter),
        "NumpadComma" => Some(Key::Comma),
        "NumpadSubtract" => Some(Key::Minus),
        "NumpadDecimal" => Some(Key::Period),
        "NumpadAdd" => Some(Key::Plus),
        "NumpadEqual" => Some(Key::Equals),
        "NumpadDivide" => Some(Key::Slash),
        "Numpad0" => Some(Key::Num0),
        "Numpad1" => Some(Key::Num1),
        "Numpad2" => Some(Key::Num2),
        "Numpad3" => Some(Key::Num3),
        "Numpad4" => Some(Key::Num4),
        "Numpad5" => Some(Key::Num5),
        "Numpad6" => Some(Key::Num6),
        "Numpad7" => Some(Key::Num7),
        "Numpad8" => Some(Key::Num8),
        "Numpad9" => Some(Key::Num9),
        _ => physical_key,
    }
}

/// The [`egui::Event::Key`] a `keydown` or `keyup` sends for the keys [`KeyResolver`] resolved.
/// None when there is no logical key.
pub fn key_event(
    key: Option<egui::Key>,
    physical_key: Option<egui::Key>,
    pressed: bool,
    modifiers: egui::Modifiers,
) -> Option<egui::Event> {
    Some(egui::Event::Key {
        key: key?,
        physical_key,
        pressed,
        repeat: false, // egui will fill this in for us!
        modifiers,
    })
}

/// Turns `KeyboardEvent.key` and `KeyboardEvent.code` into egui keys.
///
/// On a non-Latin layout (Russian, Arabic, Hebrew, Greek, …) the letter keys `KeyA` … `KeyZ`
/// resolve from the key code, so letter shortcuts work whatever the key types. On a Latin layout
/// (QWERTY, Dvorak, AZERTY, …) every key resolves from the character it types.
///
/// Whether the layout is Latin is decided for the whole layout, not per key, so that Hebrew's
/// `KeyQ` (which types `/`) still gives [`egui::Key::Q`]. It comes from the layout map where the
/// browser has one (`navigator.keyboard.getLayoutMap()`, Chromium), and otherwise from the letters
/// the user types. Until either says otherwise, the layout counts as Latin.
#[derive(Debug, Default)]
pub struct KeyResolver {
    latin: Option<bool>,

    /// [`Self::latin`] came from a layout map, so presses only ask for it to be read again.
    from_layout_map: bool,

    /// Non-Latin letters typed in a row, without a layout map.
    non_latin_run: u8,

    /// The logical key each held key code resolved to on `keydown`, so its `keyup` releases the
    /// same key even if the layout changed in between.
    pressed: std::collections::HashMap<String, egui::Key>,
}

impl KeyResolver {
    /// Whether the letter keys resolve from the characters they type.
    pub fn is_latin(&self) -> bool {
        self.latin.unwrap_or(true)
    }

    /// Set the layout from the characters a layout map gives for `KeyA` … `KeyZ`.
    pub fn set_layout_map<'a>(&mut self, letter_key_chars: impl IntoIterator<Item = &'a str>) {
        if let Some(latin) = layout_is_latin(letter_key_chars) {
            self.latin = Some(latin);
            self.from_layout_map = true;
            self.non_latin_run = 0;
        }
    }

    /// Resolve a `keydown`. `plain` is true when no modifier (Shift, Ctrl, Alt, Meta, `AltGr`) is
    /// held, the only presses that tell us about the layout.
    pub fn key_down(&mut self, key: &str, code: &str, plain: bool) -> KeyDown {
        let mut query_layout_map = false;
        if let Some(latin) = plain.then(|| press_evidence(key, code)).flatten() {
            if self.from_layout_map {
                query_layout_map = latin != self.is_latin();
            } else if latin {
                self.latin = Some(true);
                self.non_latin_run = 0;
            } else {
                self.non_latin_run = self.non_latin_run.saturating_add(1);
                if NON_LATIN_RUN <= self.non_latin_run {
                    self.latin = Some(false);
                }
            }
        }

        let physical_key = egui::Key::from_name(code);
        // Modifier keys, and keys that type something egui has no key for, fall back to the
        // physical key.
        let logical_key = self
            .resolve(key, code)
            .or_else(|| logical_fallback_key(code, physical_key));
        if let Some(logical_key) = logical_key
            && !code.is_empty()
        {
            self.pressed.insert(code.to_owned(), logical_key);
        }
        KeyDown {
            key: logical_key,
            physical_key,
            query_layout_map,
        }
    }

    /// Resolve a `keyup`: the logical key and the physical key.
    pub fn key_up(&mut self, key: &str, code: &str) -> (Option<egui::Key>, Option<egui::Key>) {
        let physical_key = egui::Key::from_name(code);
        let logical_key = self
            .pressed
            .remove(code)
            .or_else(|| self.resolve(key, code))
            .or_else(|| logical_fallback_key(code, physical_key));
        (logical_key, physical_key)
    }

    /// Forget the held keys, when focus is lost and their `keyup` events go elsewhere.
    pub fn clear_pressed(&mut self) {
        self.pressed.clear();
    }

    fn resolve(&self, key: &str, code: &str) -> Option<egui::Key> {
        if !self.is_latin()
            && let Some(letter) = letter_for_code(code)
        {
            return Some(letter);
        }
        egui::Key::from_name(key)
    }
}

/// What the keys type according to `navigator.keyboard.getLayoutMap()`, for
/// [`egui::Context::set_keyboard_layout`].
///
/// The browser doesn't tell when the user switches layouts, so after a plain press that differs
/// from the map, the map is to be read again. It can still differ then, as a press after a dead
/// key does (`^` and `E` give `ê`), or the Japanese `¥` key (it types `\`).
///
/// It is another layout's map only while the active layout has no Latin letters: Chromium then
/// gives the first layout that types ASCII. A letter of a script that the map doesn't have shows
/// that.
#[derive(Debug, Default)]
pub struct LayoutMap {
    /// The map, for the keys egui knows.
    layout: egui::KeyboardLayout,

    /// Whether the map is the active layout's, as far as the letters typed tell.
    validity: MapValidity,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MapValidity {
    #[default]
    Active,

    /// The last letter typed is of a script that the map doesn't have.
    OtherScript,

    /// The same, and the map has been read since. A different one after that means that the user
    /// has switched layouts.
    OtherScriptAndRead,
}

impl LayoutMap {
    /// Set the map just read, from each `KeyboardEvent.code` and what it types.
    pub fn set<'a>(&mut self, entries: impl IntoIterator<Item = (&'a str, &'a str)>) {
        let layout = egui::KeyboardLayout::new(entries.into_iter().filter_map(|(code, typed)| {
            Some((egui::Key::from_name(code)?, Some(single_char(typed)?), None))
        }));
        let changed = layout != self.layout;
        self.layout = layout;
        self.validity = match self.validity {
            MapValidity::Active => MapValidity::Active,
            MapValidity::OtherScriptAndRead if changed => MapValidity::Active,
            MapValidity::OtherScript | MapValidity::OtherScriptAndRead => {
                MapValidity::OtherScriptAndRead
            }
        };
    }

    /// Compare a `keydown` without modifiers or Caps Lock to the map. Returns whether the map is to
    /// be read again.
    pub fn plain_key_down(&mut self, key: &str, code: &str) -> bool {
        let Some(typed) = single_char(key) else {
            return false;
        };
        let Some(expected) =
            egui::Key::from_name(code).and_then(|key| self.layout.char_at(key, false))
        else {
            return false;
        };
        let was_active = self.validity == MapValidity::Active;
        // Digits and punctuation can be the same on layouts of different scripts.
        if let Some(script) = letter_script(typed) {
            self.validity = if self.has_script(script) {
                MapValidity::Active
            } else {
                MapValidity::OtherScript
            };
        }
        typed != expected || (!was_active && self.validity == MapValidity::Active)
    }

    /// The active layout, or `None` when the map is another layout's.
    pub fn keyboard_layout(&self) -> Option<egui::KeyboardLayout> {
        (self.validity == MapValidity::Active).then(|| self.layout.clone())
    }

    fn has_script(&self, script: Script) -> bool {
        self.layout
            .keys()
            .any(|(_, plain, _)| plain.and_then(letter_script) == Some(script))
    }
}

/// The script of a letter, if it belongs to a single one.
fn letter_script(c: char) -> Option<Script> {
    let script = c.script();
    (c.is_alphabetic() && !matches!(script, Script::Common | Script::Inherited)).then_some(script)
}

/// The only character of `text`.
fn single_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    chars.next().filter(|_| chars.next().is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A few keys of a layout map: the ones right of `L` and `P`, a letter and a digit.
    type Entries = [(&'static str, &'static str); 4];
    const US_MAP: Entries = [
        ("BracketLeft", "["),
        ("Semicolon", ";"),
        ("KeyZ", "z"),
        ("Digit1", "1"),
    ];
    const GERMAN_MAP: Entries = [
        ("BracketLeft", "ü"),
        ("Semicolon", "ö"),
        ("KeyZ", "y"),
        ("Digit1", "1"),
    ];

    /// The character on the key right of `P`, as an app gets it.
    fn right_of_p(map: &LayoutMap) -> Option<char> {
        map.keyboard_layout()?
            .char_at(egui::Key::OpenBracket, false)
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
    #[cfg_attr(not(target_arch = "wasm32"), test)]
    fn layout_map_names_the_keys() {
        let mut map = LayoutMap::default();
        map.set(core::iter::chain(
            GERMAN_MAP,
            [
                ("Backquote", "半角/全角"), // the Japanese key's label, not a character
                ("IntlRo", "ろ"),           // egui has no such key
            ],
        ));
        let expected = egui::KeyboardLayout::new([
            (egui::Key::OpenBracket, Some('ü'), None),
            (egui::Key::Semicolon, Some('ö'), None),
            (egui::Key::Z, Some('y'), None),
            (egui::Key::Num1, Some('1'), None),
        ]);
        assert_eq!(map.keyboard_layout(), Some(expected));
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
    #[cfg_attr(not(target_arch = "wasm32"), test)]
    fn layout_map_follows_a_switch_between_latin_layouts() {
        let mut map = LayoutMap::default();
        map.set(US_MAP);
        assert!(!map.plain_key_down("[", "BracketLeft"));
        assert!(map.plain_key_down("ö", "Semicolon"));
        map.set(GERMAN_MAP);
        assert_eq!(right_of_p(&map), Some('ü'));
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
    #[cfg_attr(not(target_arch = "wasm32"), test)]
    fn layout_map_of_another_layout_is_rejected() {
        // Russian is active, and the browser gives the US layout.
        let mut map = LayoutMap::default();
        map.set(US_MAP);
        assert!(map.plain_key_down("я", "KeyZ"));
        map.set(US_MAP);
        assert_eq!(right_of_p(&map), None);

        // A digit is the same on both, and the page getting the focus reads the map again.
        assert!(!map.plain_key_down("1", "Digit1"));
        map.set(US_MAP);
        assert_eq!(right_of_p(&map), None);

        // The user switches to the US layout.
        assert!(map.plain_key_down("z", "KeyZ"));
        map.set(US_MAP);
        assert_eq!(right_of_p(&map), Some('['));
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
    #[cfg_attr(not(target_arch = "wasm32"), test)]
    fn layout_map_is_rejected_only_for_another_script() {
        const US: [(&str, &str); 5] = [
            ("KeyE", "e"),
            ("KeyQ", "q"),
            ("BracketLeft", "["),
            ("IntlBackslash", "₩"),
            ("IntlYen", "¥"),
        ];
        const RUSSIAN: [(&str, &str); 5] = [
            ("KeyE", "у"),
            ("KeyQ", "й"),
            ("BracketLeft", "х"),
            ("IntlBackslash", "/"),
            ("IntlYen", "¥"),
        ];
        // The map, what a press types, and whether the map is kept.
        for (entries, code, typed, kept) in [
            (US, "KeyE", "ê", true), // after the dead key `^`
            (US, "KeyE", "ẹ", true),
            (US, "BracketLeft", "ə", true), // Azerbaijani
            (US, "KeyE", "ꞑ", true),        // Latin, but far from the others in Unicode
            (US, "KeyE", "µ", true),        // of no script
            (US, "IntlBackslash", "\\", true),
            (US, "IntlYen", "\\", true),
            (US, "KeyQ", "/", true), // Hebrew, but not told by punctuation
            (US, "KeyE", "ק", false),
            (US, "KeyE", "ε", false),
            (US, "KeyE", "ث", false),
            (US, "KeyE", "ำ", false),
            (US, "BracketLeft", "х", false),
            (RUSSIAN, "KeyE", "і", true), // Ukrainian
            (RUSSIAN, "KeyE", "e", false),
        ] {
            let mut map = LayoutMap::default();
            map.set(entries);
            map.plain_key_down(typed, code);
            map.set(entries);
            assert_eq!(map.keyboard_layout().is_some(), kept, "{code} {typed}");
        }
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
    #[cfg_attr(not(target_arch = "wasm32"), test)]
    fn layout_map_follows_a_switch_in_the_background() {
        // German is active, then Russian, for which the browser gives the US layout.
        let mut map = LayoutMap::default();
        map.set(GERMAN_MAP);
        assert!(map.plain_key_down("я", "KeyZ"));
        map.set(US_MAP);
        assert_eq!(right_of_p(&map), None);

        // The user switches back to German in another window.
        map.set(GERMAN_MAP);
        assert_eq!(right_of_p(&map), Some('ü'));
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
    #[cfg_attr(not(target_arch = "wasm32"), test)]
    fn layout_map_ignores_presses_that_type_nothing() {
        let mut map = LayoutMap::default();
        map.set(GERMAN_MAP);
        for (key, code) in [
            ("Dead", "BracketLeft"),
            ("Process", "KeyZ"),
            ("Enter", "Enter"),
            ("1", "Numpad1"),
            ("a", ""),
        ] {
            assert!(!map.plain_key_down(key, code), "{key} {code}");
        }
        assert_eq!(right_of_p(&map), Some('ü'));
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
    #[cfg_attr(not(target_arch = "wasm32"), test)]
    fn named_keys_are_not_text() {
        for key in [
            "AltGraph",
            "Dead",
            "Unidentified",
            "Process",
            "Compose",
            "Enter",
            "Escape",
            "Esc",
            "F1",
            "F12",
            "Soft1",
            "GroupNext",
            "KanaMode",
            "HangulMode",
            "Shift",
            "ArrowLeft",
            "AudioVolumeUp",
            "",
        ] {
            assert_eq!(text_from_key(key), None, "{key:?}");
        }
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
    #[cfg_attr(not(target_arch = "wasm32"), test)]
    fn printable_keys_are_text() {
        for key in [
            "a", "A", "F", "1", " ", "/", "é", "ф", "Ж", "ש", "ب", "لا", "λ", "ß", "😀",
        ] {
            assert_eq!(text_from_key(key), Some(key), "{key:?}");
        }
    }

    /// What `KeyA` … `KeyZ` type on each layout, without modifiers.
    const RUSSIAN: [&str; 26] = [
        "ф", "и", "с", "в", "у", "а", "п", "р", "ш", "о", "л", "д", "ь", "т", "щ", "з", "й", "к",
        "ы", "е", "г", "м", "ц", "ч", "н", "я",
    ];
    const ARABIC: [&str; 26] = [
        "ش", "لا", "ؤ", "ي", "ث", "ب", "ل", "ا", "ه", "ت", "ن", "م", "ة", "ى", "خ", "ح", "ض", "ق",
        "س", "ف", "ع", "ر", "ص", "ء", "غ", "ئ",
    ];
    const HEBREW: [&str; 26] = [
        "ש", "נ", "ב", "ג", "ק", "כ", "ע", "י", "ן", "ח", "ל", "ך", "צ", "מ", "ם", "פ", "/", "ר",
        "ד", "א", "ו", "ה", "'", "ס", "ט", "ז",
    ];
    const GREEK: [&str; 26] = [
        "α", "β", "ψ", "δ", "ε", "φ", "γ", "η", "ι", "ξ", "κ", "λ", "μ", "ν", "ο", "π", ";", "ρ",
        "σ", "τ", "θ", "ω", "ς", "χ", "υ", "ζ",
    ];
    const DVORAK: [&str; 26] = [
        "a", "x", "j", "e", ".", "u", "i", "d", "c", "h", "t", "n", "m", "b", "r", "l", "'", "p",
        "o", "y", "g", "k", ",", "q", "f", ";",
    ];
    const AZERTY: [&str; 26] = [
        "q", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", ",", "n", "o", "p", "a", "r",
        "s", "t", "u", "v", "z", "x", "y", "w",
    ];

    const LAYOUTS: [(&str, [&str; 26], bool); 6] = [
        ("Russian", RUSSIAN, false),
        ("Arabic", ARABIC, false),
        ("Hebrew", HEBREW, false),
        ("Greek", GREEK, false),
        ("Dvorak", DVORAK, true),
        ("AZERTY", AZERTY, true),
    ];

    fn code(i: usize) -> String {
        format!("Key{}", char::from(b'A' + i as u8))
    }

    /// The key each letter position resolves to.
    fn resolved(resolver: &mut KeyResolver, layout: &[&str; 26]) -> Vec<Option<egui::Key>> {
        (0..26)
            .map(|i| {
                let key = resolver.key_down(layout[i], &code(i), false).key;
                resolver.key_up(layout[i], &code(i));
                key
            })
            .collect()
    }

    fn assert_resolves_like(
        name: &str,
        resolver: &mut KeyResolver,
        layout: &[&str; 26],
        latin: bool,
    ) {
        for (i, key) in resolved(resolver, layout).into_iter().enumerate() {
            let expected = if latin {
                // Letters as typed; punctuation as typed (Dvorak `KeyQ` is `'`).
                egui::Key::from_name(layout[i])
            } else {
                egui::Key::from_name(&code(i))
            };
            assert_eq!(key, expected, "{name} {} types {:?}", code(i), layout[i]);
        }
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
    #[cfg_attr(not(target_arch = "wasm32"), test)]
    fn layout_map_decides_per_layout() {
        for (name, layout, latin) in LAYOUTS {
            assert_eq!(layout_is_latin(layout), Some(latin), "{name}");

            let mut resolver = KeyResolver::default();
            resolver.set_layout_map(layout);
            assert_resolves_like(name, &mut resolver, &layout, latin);
        }
        assert_eq!(layout_is_latin([]), None);
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
    #[cfg_attr(not(target_arch = "wasm32"), test)]
    fn typed_letters_decide_without_layout_map() {
        // A word typed on the layout, as indices into its table.
        let word = [5, 14, 17, 12, 0]; // KeyF KeyO KeyR KeyM KeyA
        for (name, layout, latin) in LAYOUTS {
            let mut resolver = KeyResolver::default();
            for &i in &word {
                resolver.key_down(layout[i], &code(i), true);
                resolver.key_up(layout[i], &code(i));
            }
            assert_eq!(resolver.is_latin(), latin, "{name}");
            assert_resolves_like(name, &mut resolver, &layout, latin);
        }
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
    #[cfg_attr(not(target_arch = "wasm32"), test)]
    fn hebrew_shortcut_on_punctuation_letter_key() {
        let mut resolver = KeyResolver::default();
        resolver.set_layout_map(HEBREW);
        // Ctrl+Q types `/` on Hebrew.
        let down = resolver.key_down("/", "KeyQ", false);
        assert_eq!(down.key, Some(egui::Key::Q));
        assert_eq!(down.physical_key, Some(egui::Key::Q));
        // Digits and punctuation keys still resolve as typed.
        assert_eq!(
            resolver.key_down(".", "Slash", false).key,
            Some(egui::Key::Period)
        );
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
    #[cfg_attr(not(target_arch = "wasm32"), test)]
    fn switching_layouts_without_layout_map() {
        let mut resolver = KeyResolver::default();
        let type_key = |resolver: &mut KeyResolver, key: &str, code: &str| {
            resolver.key_down(key, code, true);
            resolver.key_up(key, code);
        };

        // Fewer than `NON_LATIN_RUN` letters (Turkish `ı`) don't flip the layout.
        type_key(&mut resolver, "ı", "KeyI");
        assert!(resolver.is_latin());

        for (key, code) in [("п", "KeyG"), ("р", "KeyH"), ("и", "KeyB")] {
            type_key(&mut resolver, key, code);
        }
        assert!(!resolver.is_latin());

        // Spaces and punctuation don't count either way.
        type_key(&mut resolver, " ", "Space");
        type_key(&mut resolver, ".", "Slash");
        assert!(!resolver.is_latin());

        // Shifted or modified presses don't count: Hebrew types Latin capitals with Shift.
        resolver.key_down("E", "KeyE", false);
        assert!(!resolver.is_latin());

        type_key(&mut resolver, "q", "KeyQ");
        assert!(resolver.is_latin());
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
    #[cfg_attr(not(target_arch = "wasm32"), test)]
    fn contradicting_press_asks_for_layout_map() {
        let mut resolver = KeyResolver::default();
        resolver.set_layout_map(DVORAK);
        assert!(!resolver.key_down("o", "KeyS", true).query_layout_map);
        assert!(!resolver.key_down("'", "KeyQ", true).query_layout_map);
        assert!(resolver.key_down("ы", "KeyS", true).query_layout_map);
        // The layout map stays in charge until it is read again.
        assert!(resolver.is_latin());
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
    #[cfg_attr(not(target_arch = "wasm32"), test)]
    fn key_up_releases_the_key_pressed() {
        let mut resolver = KeyResolver::default();
        resolver.set_layout_map(HEBREW);
        assert_eq!(
            resolver.key_down("/", "KeyQ", false).key,
            Some(egui::Key::Q)
        );

        // The user switches to a Latin layout while holding the key.
        resolver.set_layout_map(DVORAK);
        assert_eq!(resolver.key_up("/", "KeyQ").0, Some(egui::Key::Q));
        assert_eq!(resolver.key_up("'", "KeyQ").0, Some(egui::Key::Quote));

        resolver.key_down("'", "KeyQ", false);
        resolver.clear_pressed();
        assert_eq!(resolver.key_up("/", "KeyQ").0, Some(egui::Key::Slash));
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
    #[cfg_attr(not(target_arch = "wasm32"), test)]
    fn numpad_logical_fallback_keeps_pre_numpad_variants() {
        let mut resolver = KeyResolver::default();

        // An unrecognized logical key with an identified numpad code emits the
        // collapsed main-row logical it had before `Key::Numpad*` existed, while
        // `physical_key` still reports the real numpad identity.
        for (code, logical, physical) in [
            ("NumpadEnter", egui::Key::Enter, egui::Key::NumpadEnter),
            ("Numpad1", egui::Key::Num1, egui::Key::Numpad1),
            ("NumpadComma", egui::Key::Comma, egui::Key::NumpadComma),
            (
                "NumpadSubtract",
                egui::Key::Minus,
                egui::Key::NumpadSubtract,
            ),
            ("NumpadDecimal", egui::Key::Period, egui::Key::NumpadDecimal),
            ("NumpadAdd", egui::Key::Plus, egui::Key::NumpadAdd),
            ("NumpadEqual", egui::Key::Equals, egui::Key::NumpadEqual),
            ("NumpadDivide", egui::Key::Slash, egui::Key::NumpadDivide),
        ] {
            let down = resolver.key_down("Unidentified", code, true);
            assert_eq!(down.key, Some(logical), "key_down {code}");
            assert_eq!(down.physical_key, Some(physical), "physical {code}");
            let (up_key, up_physical) = resolver.key_up("Unidentified", code);
            assert_eq!(up_key, Some(logical), "key_up {code}");
            assert_eq!(up_physical, Some(physical), "physical up {code}");
        }

        // `NumpadMultiply` has no logical egui key: the standard browser pair
        // `key="*"`, `code="NumpadMultiply"` resolves `*` to `None`. The press and
        // release must still dispatch `Event::Key`, so it reports its physical
        // identity — the same fallback every unidentified code uses.
        let down = resolver.key_down("*", "NumpadMultiply", true);
        assert_eq!(down.key, Some(egui::Key::NumpadMultiply));
        assert_eq!(down.physical_key, Some(egui::Key::NumpadMultiply));
        let (up_key, up_physical) = resolver.key_up("*", "NumpadMultiply");
        assert_eq!(up_key, Some(egui::Key::NumpadMultiply));
        assert_eq!(up_physical, Some(egui::Key::NumpadMultiply));

        // The same holds for an `Unidentified` logical value.
        let down = resolver.key_down("Unidentified", "NumpadMultiply", true);
        assert_eq!(down.key, Some(egui::Key::NumpadMultiply));
        assert_eq!(down.physical_key, Some(egui::Key::NumpadMultiply));
        assert_eq!(
            resolver.key_up("Unidentified", "NumpadMultiply").0,
            Some(egui::Key::NumpadMultiply)
        );
    }

    /// What `on_keydown` and `on_keyup` push for a press and release of `code` typing `key`, and
    /// for a release whose press went elsewhere (focus moved while the key was held).
    fn press_and_release(
        key: &str,
        code: &str,
        modifiers: egui::Modifiers,
    ) -> [Option<egui::Event>; 3] {
        let mut resolver = KeyResolver::default();
        let down = resolver.key_down(key, code, modifiers.is_none());
        let (up_key, up_physical_key) = resolver.key_up(key, code);
        let (lone_up_key, lone_up_physical_key) = KeyResolver::default().key_up(key, code);
        [
            key_event(down.key, down.physical_key, true, modifiers),
            key_event(up_key, up_physical_key, false, modifiers),
            key_event(lone_up_key, lone_up_physical_key, false, modifiers),
        ]
    }

    #[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
    #[cfg_attr(not(target_arch = "wasm32"), test)]
    fn numpad_presses_and_releases_send_logical_and_physical_keys() {
        use egui::Key;

        // (`KeyboardEvent.key`, `KeyboardEvent.code`, logical `key`, `physical_key`)
        let cases = [
            // `*` has no logical egui key: its physical identity is the logical key too.
            (
                "*",
                "NumpadMultiply",
                Key::NumpadMultiply,
                Key::NumpadMultiply,
            ),
            // An unrecognized logical key keeps the logical key it had before
            // `Key::Numpad*` existed.
            ("Unidentified", "Numpad1", Key::Num1, Key::Numpad1),
            ("Unidentified", "NumpadEnter", Key::Enter, Key::NumpadEnter),
            // Recognized logical keys are unchanged.
            ("1", "Numpad1", Key::Num1, Key::Numpad1),
            ("1", "Digit1", Key::Num1, Key::Num1),
            ("Enter", "NumpadEnter", Key::Enter, Key::NumpadEnter),
            ("Enter", "Enter", Key::Enter, Key::Enter),
        ];
        for modifiers in [egui::Modifiers::NONE, egui::Modifiers::SHIFT] {
            for (key, code, logical, physical_key) in cases {
                let [down, up, lone_up] = press_and_release(key, code, modifiers);
                for (event, pressed) in [(down, true), (up, false), (lone_up, false)] {
                    assert_eq!(
                        event,
                        Some(egui::Event::Key {
                            key: logical,
                            physical_key: Some(physical_key),
                            pressed,
                            repeat: false,
                            modifiers,
                        }),
                        "{code} typing {key:?}, pressed: {pressed}, {modifiers:?}"
                    );
                }
            }
        }
    }
}
