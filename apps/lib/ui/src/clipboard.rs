//! The clipboard (`docs/behaviour.md`, "Selection, clipboard and drag").
//!
//! A widget or a program copies text with [`copy`], and asks for the
//! clipboard's text with [`paste`]: it arrives as [`Event::Paste`]
//! for the widget with the keys, when the program that copied it has
//! written it (a moment later). The window's backend does the rest, with
//! the desktop's `wl_data_device`; without one, the clipboard is the
//! program's own.
//!
//! [`Event::Paste`]: crate::Event::Paste

use std::cell::RefCell;

#[derive(Default)]
struct Asked {
    copy: Option<String>,
    paste: bool,
    /// What was copied last, for a program without the desktop's
    /// clipboard (tests, a server without it).
    own: Option<String>,
}

thread_local! {
    static ASKED: RefCell<Asked> = RefCell::default();
}

/// Puts `text` on the clipboard.
pub fn copy(text: impl Into<String>) {
    let text = text.into();
    ASKED.with_borrow_mut(|asked| {
        asked.own = Some(text.clone());
        asked.copy = Some(text);
    });
}

/// Asks for the clipboard's text, to come as [`Event::Paste`].
///
/// [`Event::Paste`]: crate::Event::Paste
pub fn paste() {
    ASKED.with_borrow_mut(|asked| asked.paste = true);
}

/// What was asked since the backend last looked: text to copy, and
/// whether to paste.
pub(crate) fn take() -> (Option<String>, bool) {
    ASKED.with_borrow_mut(|asked| (asked.copy.take(), std::mem::take(&mut asked.paste)))
}

/// What this program copied last.
pub(crate) fn own() -> Option<String> {
    ASKED.with_borrow(|asked| asked.own.clone())
}
