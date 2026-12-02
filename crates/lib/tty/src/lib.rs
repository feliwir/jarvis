//! The terminal line discipline.
//!
//! Turns the bytes typed on a terminal into what programs read, and says
//! what to echo back; [`Pty`] is a pseudo-terminal built on it. In canonical mode, input is collected into lines
//! that can be edited before Enter hands them over; in raw mode every byte
//! is passed through at once. Plain data structure, no I/O.
#![no_std]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::vec::Vec;

pub mod pty;
pub use pty::Pty;

/// Longest line being edited; further typing is ignored until Enter.
pub const LINE_MAX: usize = 4096;
/// Most input kept for readers; older input is dropped beyond it.
pub const BACKLOG_MAX: usize = 64 * 1024;

const BACKSPACE: u8 = 0x08;
const DELETE: u8 = 0x7f;
const KILL_LINE: u8 = 0x15; // Ctrl-U
const END_OF_INPUT: u8 = 0x04; // Ctrl-D
const ERASE_WORD: u8 = 0x17; // Ctrl-W

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    /// Collect and edit lines before handing them over.
    pub canonical: bool,
    /// Show what is typed.
    pub echo: bool,
}

impl Default for Mode {
    fn default() -> Self {
        Self {
            canonical: true,
            echo: true,
        }
    }
}

/// An item ready for readers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ready {
    Byte(u8),
    /// Ctrl-D: the reader sees the end of input once.
    End,
}

#[derive(Default)]
pub struct LineDiscipline {
    mode: Mode,
    /// The line being edited.
    line: Vec<u8>,
    ready: VecDeque<Ready>,
}

impl LineDiscipline {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Switching to raw mode hands over the line being edited as it is.
    pub fn set_mode(&mut self, mode: Mode) {
        if !mode.canonical {
            let line = core::mem::take(&mut self.line);
            self.hand_over(&line);
        }
        self.mode = mode;
    }

    /// Drops the line being edited (Ctrl-C).
    pub fn discard_line(&mut self) {
        self.line.clear();
    }

    /// Whether a read would return something now (data or end of input).
    pub fn has_input(&self) -> bool {
        !self.ready.is_empty()
    }

    fn hand_over(&mut self, bytes: &[u8]) {
        self.ready
            .extend(bytes.iter().map(|&byte| Ready::Byte(byte)));
        while self.ready.len() > BACKLOG_MAX {
            self.ready.pop_front();
        }
    }

    /// Takes one typed byte. Appends what should be echoed to `echo`.
    pub fn input(&mut self, byte: u8, echo: &mut Vec<u8>) {
        let show = self.mode.echo;
        if !self.mode.canonical {
            self.hand_over(&[byte]);
            if show {
                echo.push(byte);
            }
            return;
        }
        match byte {
            b'\r' | b'\n' => {
                let mut line = core::mem::take(&mut self.line);
                line.push(b'\n');
                self.hand_over(&line);
                if show {
                    echo.extend_from_slice(b"\r\n");
                }
            }
            BACKSPACE | DELETE => {
                if self.erase_last() && show {
                    echo.extend_from_slice(b"\x08 \x08");
                }
            }
            ERASE_WORD => {
                while self.line.last() == Some(&b' ') {
                    if self.erase_last() && show {
                        echo.extend_from_slice(b"\x08 \x08");
                    }
                }
                while self.line.last().is_some_and(|&c| c != b' ') {
                    if self.erase_last() && show {
                        echo.extend_from_slice(b"\x08 \x08");
                    }
                }
            }
            KILL_LINE => {
                while self.erase_last() {
                    if show {
                        echo.extend_from_slice(b"\x08 \x08");
                    }
                }
            }
            END_OF_INPUT => {
                // Hands over what was typed so far; on an empty line, the
                // reader sees the end of input.
                if self.line.is_empty() {
                    self.ready.push_back(Ready::End);
                } else {
                    let line = core::mem::take(&mut self.line);
                    self.hand_over(&line);
                }
            }
            byte if (byte >= 0x20 || byte == b'\t') && self.line.len() < LINE_MAX => {
                self.line.push(byte);
                if show {
                    echo.push(byte);
                }
            }
            // Other control characters, and typing past the longest line,
            // are ignored.
            _ => {}
        }
    }

    /// Removes the last character of the line being edited, whole UTF-8
    /// sequence included. Returns whether there was one.
    fn erase_last(&mut self) -> bool {
        let Some(mut last) = self.line.pop() else {
            return false;
        };
        // Continuation bytes belong to the character before them.
        while last & 0xc0 == 0x80 {
            match self.line.pop() {
                Some(byte) => last = byte,
                None => break,
            }
        }
        true
    }

    /// Copies ready input into `buffer`. In canonical mode a read stops at
    /// the end of a line. Returns the number of bytes, and `true` if the
    /// reader has reached an end of input (which is consumed only when no
    /// bytes come before it).
    pub fn read(&mut self, buffer: &mut [u8]) -> (usize, bool) {
        if self.ready.front() == Some(&Ready::End) {
            self.ready.pop_front();
            return (0, true);
        }
        let mut count = 0;
        while count < buffer.len() {
            match self.ready.front() {
                Some(&Ready::Byte(byte)) => {
                    self.ready.pop_front();
                    buffer[count] = byte;
                    count += 1;
                    if self.mode.canonical && byte == b'\n' {
                        break;
                    }
                }
                _ => break,
            }
        }
        (count, false)
    }

    /// Puts back what [`read`](Self::read) gave (`bytes`, or the end of
    /// input with `end`), as if it had not been read: for a reader that
    /// went away before it got it.
    pub fn unread(&mut self, bytes: &[u8], end: bool) {
        if end {
            self.ready.push_front(Ready::End);
        }
        for &byte in bytes.iter().rev() {
            self.ready.push_front(Ready::Byte(byte));
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    fn feed(tty: &mut LineDiscipline, bytes: &[u8]) -> Vec<u8> {
        let mut echo = Vec::new();
        for &byte in bytes {
            tty.input(byte, &mut echo);
        }
        echo
    }

    fn read_all(tty: &mut LineDiscipline) -> Vec<u8> {
        let mut buffer = [0u8; 256];
        let (n, _) = tty.read(&mut buffer);
        buffer[..n].to_vec()
    }

    #[test]
    fn lines_arrive_only_after_enter() {
        let mut tty = LineDiscipline::new();
        let echo = feed(&mut tty, b"ls -l");
        assert_eq!(echo, b"ls -l");
        assert!(!tty.has_input());
        let echo = feed(&mut tty, b"\r");
        assert_eq!(echo, b"\r\n");
        assert_eq!(read_all(&mut tty), b"ls -l\n");
    }

    #[test]
    fn editing() {
        let mut tty = LineDiscipline::new();
        let echo = feed(&mut tty, b"cat x\x7fy");
        assert_eq!(echo, b"cat x\x08 \x08y");
        feed(&mut tty, b" more words\x17\x17\x17z\n");
        assert_eq!(read_all(&mut tty), b"cat z\n");
        feed(&mut tty, b"oops\x15fine\n");
        assert_eq!(read_all(&mut tty), b"fine\n");
        // Erasing an empty line echoes nothing.
        assert!(feed(&mut tty, b"\x7f\x7f").is_empty());
    }

    #[test]
    fn erasing_removes_whole_characters() {
        let mut tty = LineDiscipline::new();
        feed(&mut tty, "aé€".as_bytes());
        feed(&mut tty, b"\x7f\x7f\n");
        assert_eq!(read_all(&mut tty), b"a\n");
    }

    #[test]
    fn reads_stop_at_line_ends() {
        let mut tty = LineDiscipline::new();
        feed(&mut tty, b"one\ntwo\n");
        assert_eq!(read_all(&mut tty), b"one\n");
        assert_eq!(read_all(&mut tty), b"two\n");
    }

    #[test]
    fn end_of_input() {
        let mut tty = LineDiscipline::new();
        let mut buffer = [0u8; 16];
        feed(&mut tty, b"partial\x04");
        assert_eq!(tty.read(&mut buffer), (7, false));
        feed(&mut tty, b"\x04");
        assert_eq!(tty.read(&mut buffer), (0, true));
        assert_eq!(tty.read(&mut buffer), (0, false));
    }

    #[test]
    fn raw_mode_passes_bytes_through() {
        let mut tty = LineDiscipline::new();
        feed(&mut tty, b"ab");
        tty.set_mode(Mode {
            canonical: false,
            echo: false,
        });
        // The half-typed line is handed over on the switch.
        assert_eq!(read_all(&mut tty), b"ab");
        let echo = feed(&mut tty, b"\x7f\x03q");
        assert!(echo.is_empty());
        assert_eq!(read_all(&mut tty), b"\x7f\x03q");
    }

    #[test]
    fn no_echo_in_canonical_mode() {
        let mut tty = LineDiscipline::new();
        tty.set_mode(Mode {
            canonical: true,
            echo: false,
        });
        assert!(feed(&mut tty, b"secret\n").is_empty());
        assert_eq!(read_all(&mut tty), b"secret\n");
    }

    #[test]
    fn long_lines_and_backlog_are_bounded() {
        let mut tty = LineDiscipline::new();
        let echo = feed(&mut tty, &[b'x'; LINE_MAX + 10]);
        assert_eq!(echo.len(), LINE_MAX);
        tty.set_mode(Mode {
            canonical: false,
            echo: false,
        });
        feed(&mut tty, &alloc::vec![b'y'; BACKLOG_MAX + 100]);
        assert!(tty.ready.len() <= BACKLOG_MAX);
    }

    #[test]
    fn what_was_read_can_be_put_back() {
        let mut tty = LineDiscipline::new();
        feed(&mut tty, b"one\ntwo\n");
        let mut buffer = [0u8; 16];
        let (n, end) = tty.read(&mut buffer);
        assert_eq!(&buffer[..n], b"one\n");
        tty.unread(&buffer[..n], end);
        assert_eq!(tty.read(&mut buffer), (4, false));
        assert_eq!(&buffer[..4], b"one\n");
        assert_eq!(tty.read(&mut buffer), (4, false));
        assert_eq!(&buffer[..4], b"two\n");
    }
}
