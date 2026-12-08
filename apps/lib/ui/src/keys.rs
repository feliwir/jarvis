//! Keyboard: Linux evdev key codes to keys and text, US layout.
//!
//! Wayland sends evdev codes with a keymap in xkb's format; reading that
//! needs libxkbcommon, a C library. Until there is a Rust one, keys are
//! read with the US layout below, which is also the keymap Jarvis's
//! desktop sends.

use crate::Key;

/// Modifier keys held down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub logo: bool,
    pub caps_lock: bool,
}

impl Modifiers {
    /// Updates for a key going down (`pressed`) or up; returns whether it
    /// was a modifier.
    pub fn update(&mut self, code: u32, pressed: bool) -> bool {
        match code {
            42 | 54 => self.shift = pressed,
            29 | 97 => self.control = pressed,
            56 | 100 => self.alt = pressed,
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

/// The character `code` types with `modifiers`, if any.
pub fn text(code: u32, modifiers: Modifiers) -> Option<char> {
    if modifiers.control || modifiers.alt || modifiers.logo {
        return None;
    }
    typed(code, modifiers)
}

/// The character `code` types with Control, Alt or the logo key held (for
/// shortcuts and terminals), as if they were not; `None` without them.
pub fn chord(code: u32, modifiers: Modifiers) -> Option<char> {
    if !(modifiers.control || modifiers.alt || modifiers.logo) {
        return None;
    }
    typed(code, modifiers)
}

fn typed(code: u32, modifiers: Modifiers) -> Option<char> {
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
}
