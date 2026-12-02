//! A pseudo-terminal's state: what a terminal emulator types goes
//! through the line discipline to the programs; what the programs write
//! goes, with newlines turned into carriage return and newline, back to
//! the emulator, together with the echo. Plain data structure, no I/O;
//! the pipe server serves it.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use crate::{LineDiscipline, Mode};

/// Most output kept for the emulator; programs writing more wait.
pub const OUTPUT_MAX: usize = 64 * 1024;

/// Ctrl-C.
const INTERRUPT: u8 = 0x03;

pub struct Pty {
    discipline: LineDiscipline,
    /// For the emulator: the programs' output and the echo.
    output: VecDeque<u8>,
    /// Whether Ctrl-C interrupts (the emulator signals the group) rather
    /// than being read as a byte.
    pub signals: bool,
    /// The foreground process group (0: none), which Ctrl-C ends.
    pub group: u64,
    pub rows: u16,
    pub columns: u16,
}

impl Default for Pty {
    fn default() -> Self {
        Self::new()
    }
}

impl Pty {
    pub fn new() -> Self {
        Self {
            discipline: LineDiscipline::new(),
            output: VecDeque::new(),
            signals: true,
            group: 0,
            rows: 24,
            columns: 80,
        }
    }

    pub fn mode(&self) -> Mode {
        self.discipline.mode()
    }

    pub fn set_mode(&mut self, mode: Mode) {
        self.discipline.set_mode(mode);
    }

    /// Takes what the emulator typed; the echo goes to its output.
    pub fn type_in(&mut self, bytes: &[u8]) {
        let mut echo = Vec::new();
        for &byte in bytes {
            if byte == INTERRUPT && self.signals {
                // The emulator signals the group; the half-typed line is
                // dropped, as on Unix.
                let mode = self.discipline.mode();
                if mode.canonical {
                    self.discipline.discard_line();
                }
                if mode.echo {
                    echo.extend_from_slice(b"^C\r\n");
                }
                continue;
            }
            self.discipline.input(byte, &mut echo);
        }
        self.push_output(&echo);
    }

    /// Whether the programs have input to read (or the end of input).
    pub fn has_input(&self) -> bool {
        self.discipline.has_input()
    }

    /// What a program reads; see [`LineDiscipline::read`].
    pub fn read_input(&mut self, buffer: &mut [u8]) -> (usize, bool) {
        self.discipline.read(buffer)
    }

    /// Puts back what [`read_input`](Self::read_input) gave, for a
    /// program that went away before it got it.
    pub fn unread_input(&mut self, bytes: &[u8], end: bool) {
        self.discipline.unread(bytes, end);
    }

    /// Room for the programs' output.
    pub fn output_room(&self) -> usize {
        OUTPUT_MAX.saturating_sub(self.output.len())
    }

    /// Takes what a program wrote, as much as there is room for; returns
    /// how many bytes it took.
    pub fn write_output(&mut self, bytes: &[u8]) -> usize {
        let mut taken = 0;
        for &byte in bytes {
            let need = if byte == b'\n' { 2 } else { 1 };
            if self.output.len() + need > OUTPUT_MAX {
                break;
            }
            if byte == b'\n' {
                self.output.push_back(b'\r');
            }
            self.output.push_back(byte);
            taken += 1;
        }
        taken
    }

    fn push_output(&mut self, bytes: &[u8]) {
        // The echo is never refused; it is small, and the oldest output
        // gives way beyond the limit.
        self.output.extend(bytes);
        while self.output.len() > OUTPUT_MAX + crate::LINE_MAX {
            self.output.pop_front();
        }
    }

    pub fn has_output(&self) -> bool {
        !self.output.is_empty()
    }

    /// What the emulator reads.
    pub fn read_output(&mut self, buffer: &mut [u8]) -> usize {
        let n = buffer.len().min(self.output.len());
        for (slot, byte) in buffer.iter_mut().zip(self.output.drain(..n)) {
            *slot = byte;
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(pty: &mut Pty) -> Vec<u8> {
        let mut buffer = [0u8; 256];
        let n = pty.read_output(&mut buffer);
        buffer[..n].to_vec()
    }

    #[test]
    fn typing_echoes_and_hands_over_lines() {
        let mut pty = Pty::new();
        pty.type_in(b"ls\r");
        assert_eq!(output(&mut pty), b"ls\r\n");
        let mut buffer = [0u8; 16];
        assert_eq!(pty.read_input(&mut buffer), (3, false));
        assert_eq!(&buffer[..3], b"ls\n");
    }

    #[test]
    fn output_gets_carriage_returns() {
        let mut pty = Pty::new();
        assert_eq!(pty.write_output(b"a\nb"), 3);
        assert_eq!(output(&mut pty), b"a\r\nb");
    }

    #[test]
    fn output_is_bounded() {
        let mut pty = Pty::new();
        let big = alloc::vec![b'x'; OUTPUT_MAX + 10];
        assert_eq!(pty.write_output(&big), OUTPUT_MAX);
        assert_eq!(pty.output_room(), 0);
        assert_eq!(pty.write_output(b"y"), 0);
    }

    #[test]
    fn interrupt_drops_the_line() {
        let mut pty = Pty::new();
        pty.type_in(b"half\x03");
        assert_eq!(output(&mut pty), b"half^C\r\n");
        assert!(!pty.has_input());
        pty.type_in(b"ok\n");
        let mut buffer = [0u8; 16];
        assert_eq!(pty.read_input(&mut buffer), (3, false));
    }

    #[test]
    fn interrupt_is_a_byte_without_signals() {
        let mut pty = Pty::new();
        pty.signals = false;
        pty.set_mode(Mode {
            canonical: false,
            echo: false,
        });
        pty.type_in(b"\x03");
        let mut buffer = [0u8; 4];
        assert_eq!(pty.read_input(&mut buffer), (1, false));
        assert_eq!(buffer[0], 0x03);
    }
}
