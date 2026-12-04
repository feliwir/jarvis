//! What keys send to the program, as xterm sends them.

use ui::Key;
use ui::keys::Modifiers;

/// The bytes for `key`. With `application_cursor` (a program asked for
/// it, as full-screen ones do) the arrows, Home and End send the SS3
/// form.
pub fn key(key: Key, application_cursor: bool) -> Vec<u8> {
    let cursor = |last: u8| {
        if application_cursor {
            vec![0x1b, b'O', last]
        } else {
            vec![0x1b, b'[', last]
        }
    };
    let tilde = |number: u8| format!("\x1b[{number}~").into_bytes();
    match key {
        Key::Enter => b"\r".to_vec(),
        Key::Backspace => vec![0x7f],
        Key::Tab => b"\t".to_vec(),
        Key::Escape => vec![0x1b],
        Key::Up => cursor(b'A'),
        Key::Down => cursor(b'B'),
        Key::Right => cursor(b'C'),
        Key::Left => cursor(b'D'),
        Key::Home => cursor(b'H'),
        Key::End => cursor(b'F'),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::Function(n @ 1..=4) => vec![0x1b, b'O', b'P' + n - 1],
        Key::Function(n) => match n {
            5 => tilde(15),
            6..=10 => tilde(n + 11),
            11 | 12 => tilde(n + 12),
            _ => Vec::new(),
        },
    }
}

/// The bytes for a character typed with Control or Alt held: Control
/// makes the control character (Ctrl-A is 1), Alt puts Escape in front.
/// None for chords the terminal leaves alone (with the logo key, which
/// belongs to the desktop, or Control with a key that has no control
/// character).
pub fn chord(modifiers: Modifiers, character: char) -> Option<Vec<u8>> {
    if modifiers.logo {
        return None;
    }
    let mut bytes = Vec::new();
    if modifiers.alt {
        bytes.push(0x1b);
    }
    if modifiers.control {
        bytes.push(control(character)?);
    } else {
        let mut buffer = [0; 4];
        bytes.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
    }
    Some(bytes)
}

/// The control character Control and `character` make.
fn control(character: char) -> Option<u8> {
    Some(match character {
        'a'..='z' => character as u8 - b'a' + 1,
        'A'..='Z' => character as u8 - b'A' + 1,
        ' ' | '@' | '2' => 0,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '-' | '7' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_as_xterm_sends_them() {
        assert_eq!(key(Key::Up, false), b"\x1b[A");
        assert_eq!(key(Key::Up, true), b"\x1bOA");
        assert_eq!(key(Key::Delete, false), b"\x1b[3~");
        assert_eq!(key(Key::Function(1), false), b"\x1bOP");
        assert_eq!(key(Key::Function(5), false), b"\x1b[15~");
        assert_eq!(key(Key::Function(6), false), b"\x1b[17~");
        assert_eq!(key(Key::Function(10), false), b"\x1b[21~");
        assert_eq!(key(Key::Function(12), false), b"\x1b[24~");
        assert_eq!(key(Key::Backspace, false), [0x7f]);
    }

    #[test]
    fn chords() {
        let control = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        let alt = Modifiers {
            alt: true,
            ..Modifiers::default()
        };
        let logo = Modifiers {
            logo: true,
            ..Modifiers::default()
        };
        assert_eq!(chord(control, 'c'), Some(vec![3]));
        assert_eq!(chord(control, 'D'), Some(vec![4]));
        assert_eq!(chord(control, '['), Some(vec![0x1b]));
        assert_eq!(chord(control, '1'), None);
        assert_eq!(chord(alt, 'b'), Some(b"\x1bb".to_vec()));
        assert_eq!(
            chord(
                Modifiers {
                    alt: true,
                    ..control
                },
                'x'
            ),
            Some(vec![0x1b, 0x18])
        );
        assert_eq!(chord(logo, 'q'), None);
    }
}
