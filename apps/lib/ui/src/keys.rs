//! Keyboard: Linux evdev key codes to keys and text, in the layout the
//! system settings say (`keyboard`, see [`layout`]).
//!
//! Wayland sends evdev codes with a keymap in xkb's format; reading that
//! needs libxkbcommon, a C library. Until there is a Rust one, keys are
//! read with the layouts below: US, whose keymap Jarvis's desktop sends
//! (for programs not on this toolkit), and others as changes to it.
//! Keys that compose with the next one elsewhere (German `^` and `´`)
//! type themselves.

use crate::Key;

/// Modifier keys held down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub logo: bool,
    pub caps_lock: bool,
    /// The right Alt key, AltGr, which types a key's third character in
    /// layouts that have one (`@` on a German Q); `alt` is held too.
    pub altgr: bool,
}

impl Modifiers {
    /// Updates for a key going down (`pressed`) or up; returns whether it
    /// was a modifier.
    pub fn update(&mut self, code: u32, pressed: bool) -> bool {
        match code {
            42 | 54 => self.shift = pressed,
            29 | 97 => self.control = pressed,
            56 => self.alt = pressed,
            100 => {
                self.alt = pressed;
                self.altgr = pressed;
            }
            125 | 126 => self.logo = pressed,
            58 => {
                if pressed {
                    self.caps_lock = !self.caps_lock;
                }
            }
            _ => return false,
        }
        true
    }
}

/// The key for `code`, if it is not text.
pub fn key(code: u32) -> Option<Key> {
    Some(match code {
        1 => Key::Escape,
        14 => Key::Backspace,
        15 => Key::Tab,
        28 | 96 => Key::Enter,
        102 => Key::Home,
        103 => Key::Up,
        104 => Key::PageUp,
        105 => Key::Left,
        106 => Key::Right,
        107 => Key::End,
        108 => Key::Down,
        109 => Key::PageDown,
        110 => Key::Insert,
        111 => Key::Delete,
        59..=68 => Key::Function((code - 58) as u8),
        87 => Key::Function(11),
        88 => Key::Function(12),
        _ => return None,
    })
}

/// Keys that type a character, and what they type with Shift.
const PLAIN: &[(u32, char, char)] = &[
    (2, '1', '!'),
    (3, '2', '@'),
    (4, '3', '#'),
    (5, '4', '$'),
    (6, '5', '%'),
    (7, '6', '^'),
    (8, '7', '&'),
    (9, '8', '*'),
    (10, '9', '('),
    (11, '0', ')'),
    (12, '-', '_'),
    (13, '=', '+'),
    (26, '[', '{'),
    (27, ']', '}'),
    (39, ';', ':'),
    (40, '\'', '"'),
    (41, '`', '~'),
    (43, '\\', '|'),
    (51, ',', '<'),
    (52, '.', '>'),
    (53, '/', '?'),
    (57, ' ', ' '),
    // The key between left Shift and Z on ISO keyboards.
    (86, '<', '>'),
    // The keypad's signs, the same in every layout.
    (55, '*', '*'),
    (74, '-', '-'),
    (78, '+', '+'),
    (98, '/', '/'),
];
/// Letter keys: Shift and Caps Lock make them capitals.
const LETTERS: &[(u32, char)] = &[
    (16, 'q'),
    (17, 'w'),
    (18, 'e'),
    (19, 'r'),
    (20, 't'),
    (21, 'y'),
    (22, 'u'),
    (23, 'i'),
    (24, 'o'),
    (25, 'p'),
    (30, 'a'),
    (31, 's'),
    (32, 'd'),
    (33, 'f'),
    (34, 'g'),
    (35, 'h'),
    (36, 'j'),
    (37, 'k'),
    (38, 'l'),
    (44, 'z'),
    (45, 'x'),
    (46, 'c'),
    (47, 'v'),
    (48, 'b'),
    (49, 'n'),
    (50, 'm'),
];

/// A keyboard layout: what keys type where they differ from US.
pub struct Layout {
    /// Its name in the settings (`keyboard`), as `de`.
    pub id: &'static str,
    /// Its name for people.
    pub name: &'static str,
    /// Keys that differ: the code, the character plain, with Shift, and
    /// with AltGr.
    keys: &'static [(u32, char, char, Option<char>)],
}

/// The layouts there are; the first is the one until another is chosen.
pub const LAYOUTS: &[Layout] = &[
    Layout {
        id: "us",
        name: "English (US)",
        keys: &[],
    },
    Layout {
        id: "de",
        name: "German",
        keys: &[
            (41, '^', '°', None),
            (3, '2', '"', Some('²')),
            (4, '3', '§', Some('³')),
            (7, '6', '&', None),
            (8, '7', '/', Some('{')),
            (9, '8', '(', Some('[')),
            (10, '9', ')', Some(']')),
            (11, '0', '=', Some('}')),
            (12, 'ß', '?', Some('\\')),
            (13, '´', '`', None),
            (16, 'q', 'Q', Some('@')),
            (18, 'e', 'E', Some('€')),
            (21, 'z', 'Z', None),
            (26, 'ü', 'Ü', None),
            (27, '+', '*', Some('~')),
            (39, 'ö', 'Ö', None),
            (40, 'ä', 'Ä', None),
            (43, '#', '\'', None),
            (44, 'y', 'Y', None),
            (50, 'm', 'M', Some('µ')),
            (51, ',', ';', None),
            (52, '.', ':', None),
            (53, '-', '_', None),
            (86, '<', '>', Some('|')),
        ],
    },
    Layout {
        id: "gb",
        name: "English (UK)",
        keys: &[
            (41, '`', '¬', Some('¦')),
            (3, '2', '"', None),
            (4, '3', '£', None),
            (5, '4', '$', Some('€')),
            (40, '\'', '@', None),
            (43, '#', '~', None),
            (86, '\\', '|', None),
        ],
    },
];

/// The setting that names the layout.
pub const SETTING: &str = "keyboard";

/// The layout called `id`, if there is one.
pub fn layout_named(id: &str) -> Option<&'static Layout> {
    LAYOUTS.iter().find(|layout| layout.id == id)
}

/// The layout the settings say, read again at most once a second, so a
/// change in Settings reaches every program while it runs. Tests have US.
pub fn layout() -> &'static Layout {
    if cfg!(test) {
        return &LAYOUTS[0];
    }
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static CHOSEN: Mutex<Option<(crate::settings::Store, Instant)>> = Mutex::new(None);
    let mut chosen = CHOSEN.lock().unwrap_or_else(|e| e.into_inner());
    let (store, checked) =
        chosen.get_or_insert_with(|| (crate::settings::Store::system(), Instant::now()));
    if checked.elapsed() > Duration::from_secs(1) {
        store.changed();
        *checked = Instant::now();
    }
    store
        .get(SETTING)
        .and_then(layout_named)
        .unwrap_or(&LAYOUTS[0])
}

/// The character `code` types with `modifiers`, if any.
pub fn text(code: u32, modifiers: Modifiers) -> Option<char> {
    text_in(layout(), code, modifiers)
}

/// The character `code` types with `modifiers` in `layout`, if any.
pub fn text_in(layout: &Layout, code: u32, modifiers: Modifiers) -> Option<char> {
    if modifiers.control || modifiers.logo {
        return None;
    }
    if modifiers.altgr {
        return third(layout, code);
    }
    if modifiers.alt {
        return None;
    }
    typed(layout, code, modifiers)
}

/// The character `code` types with Control, Alt or the logo key held (for
/// shortcuts and terminals), as if they were not; `None` without them,
/// or where AltGr typed a character.
pub fn chord(code: u32, modifiers: Modifiers) -> Option<char> {
    chord_in(layout(), code, modifiers)
}

/// [`chord`] in `layout`.
pub fn chord_in(layout: &Layout, code: u32, modifiers: Modifiers) -> Option<char> {
    if !(modifiers.control || modifiers.alt || modifiers.logo) {
        return None;
    }
    if modifiers.altgr && !modifiers.control && !modifiers.logo && third(layout, code).is_some() {
        return None;
    }
    typed(layout, code, modifiers)
}

/// What `code` types with AltGr in `layout`.
fn third(layout: &Layout, code: u32) -> Option<char> {
    layout
        .keys
        .iter()
        .find(|(c, ..)| *c == code)
        .and_then(|&(_, _, _, third)| third)
}

fn typed(layout: &Layout, code: u32, modifiers: Modifiers) -> Option<char> {
    if let Some(&(_, plain, shifted, _)) = layout.keys.iter().find(|(c, ..)| *c == code) {
        // Caps Lock makes letters capitals, and only letters.
        let letter = plain.to_uppercase().eq(std::iter::once(shifted));
        let upper = modifiers.shift != (modifiers.caps_lock && letter);
        return Some(if upper { shifted } else { plain });
    }
    if let Some(&(_, letter)) = LETTERS.iter().find(|(c, _)| *c == code) {
        let upper = modifiers.shift != modifiers.caps_lock;
        return Some(if upper {
            letter.to_ascii_uppercase()
        } else {
            letter
        });
    }
    PLAIN
        .iter()
        .find(|(c, _, _)| *c == code)
        .map(|&(_, plain, shifted)| if modifiers.shift { shifted } else { plain })
}

/// A US keymap in xkb's text format, for a compositor to send its
/// clients (`wl_keyboard.keymap`): the codes above, with shift levels.
pub const XKB_KEYMAP: &str = include_str!("us.xkb");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_and_shift() {
        let mut modifiers = Modifiers::default();
        assert_eq!(text(30, modifiers), Some('a'));
        modifiers.update(42, true);
        assert_eq!(text(30, modifiers), Some('A'));
        assert_eq!(text(2, modifiers), Some('!'));
        modifiers.update(42, false);
        modifiers.update(58, true);
        assert_eq!(text(30, modifiers), Some('A'));
        assert_eq!(key(28), Some(Key::Enter));
        assert_eq!(text(28, modifiers), None);
    }

    #[test]
    fn chords_and_function_keys() {
        let mut modifiers = Modifiers::default();
        assert_eq!(chord(46, modifiers), None);
        modifiers.update(29, true);
        assert_eq!(text(46, modifiers), None);
        assert_eq!(chord(46, modifiers), Some('c'));
        assert_eq!(key(59), Some(Key::Function(1)));
        assert_eq!(key(88), Some(Key::Function(12)));
    }

    #[test]
    fn a_german_keyboard_types_as_its_keys_say() {
        let de = layout_named("de").unwrap();
        let mut modifiers = Modifiers::default();
        assert_eq!(text_in(de, 21, modifiers), Some('z'));
        assert_eq!(text_in(de, 44, modifiers), Some('y'));
        assert_eq!(text_in(de, 26, modifiers), Some('ü'));
        assert_eq!(text_in(de, 27, modifiers), Some('+'));
        assert_eq!(text_in(de, 53, modifiers), Some('-'));
        assert_eq!(text_in(de, 30, modifiers), Some('a'), "as US where alike");
        modifiers.update(42, true);
        assert_eq!(text_in(de, 39, modifiers), Some('Ö'));
        assert_eq!(text_in(de, 11, modifiers), Some('='));
        assert_eq!(text_in(de, 3, modifiers), Some('"'));
        modifiers.update(42, false);
        // Caps Lock: capitals of letters, not of the rest.
        modifiers.update(58, true);
        assert_eq!(text_in(de, 40, modifiers), Some('Ä'));
        assert_eq!(text_in(de, 12, modifiers), Some('ß'));
        assert_eq!(text_in(de, 2, modifiers), Some('1'));
        modifiers.update(58, true);
        // AltGr.
        modifiers.update(100, true);
        assert_eq!(text_in(de, 16, modifiers), Some('@'));
        assert_eq!(text_in(de, 18, modifiers), Some('€'));
        assert_eq!(text_in(de, 86, modifiers), Some('|'));
        assert_eq!(chord_in(de, 16, modifiers), None, "typed, not a chord");
        assert_eq!(text_in(de, 30, modifiers), None);
        assert_eq!(
            chord_in(de, 30, modifiers),
            Some('a'),
            "Alt+A where AltGr types nothing"
        );
        modifiers.update(100, false);
        // Shortcuts by what the key says: Ctrl+Z, Ctrl+Plus.
        modifiers.update(29, true);
        assert_eq!(chord_in(de, 21, modifiers), Some('z'));
        assert_eq!(chord_in(de, 27, modifiers), Some('+'));
        assert_eq!(text_in(de, 27, modifiers), None);
    }

    #[test]
    fn a_british_keyboard_and_the_choice_of_layouts() {
        let gb = layout_named("gb").unwrap();
        let mut modifiers = Modifiers::default();
        modifiers.update(42, true);
        assert_eq!(text_in(gb, 4, modifiers), Some('£'));
        assert_eq!(text_in(gb, 40, modifiers), Some('@'));
        assert_eq!(layout().id, "us");
        assert!(layout_named("xx").is_none());
        let ids: Vec<&str> = LAYOUTS.iter().map(|l| l.id).collect();
        assert_eq!(ids, ["us", "de", "gb"]);
    }
}
