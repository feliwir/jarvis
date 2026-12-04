//! The program on its pseudo-terminal, and the screen its output makes.
//!
//! The terminal keeps the controlling end of the pty; the program gets
//! the terminal end as its standard input, output and error. What the
//! program writes goes through `alacritty_terminal`'s parser into its
//! grid of cells (with scrollback), which the window draws.

use std::cell::RefCell;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;

use alacritty_terminal::event::{Event as TermEvent, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Processor, Rgb};

/// The most output taken in one go, so that a program writing without
/// pause does not keep the window from drawing.
const PUMP_MAX: usize = 1 << 20;

/// The size of the grid, in cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridSize {
    pub rows: usize,
    pub columns: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

/// What the terminal reports while it parses, kept until the session
/// answers it.
#[derive(Clone, Default)]
pub struct Events(Rc<RefCell<Vec<TermEvent>>>);

impl EventListener for Events {
    fn send_event(&self, event: TermEvent) {
        self.0.borrow_mut().push(event);
    }
}

/// What a look at the program's output found.
#[derive(Debug, PartialEq, Eq)]
pub enum Pumped {
    Nothing,
    Changed,
    /// The program, and whatever it started, closed the terminal.
    Ended,
}

pub struct Session {
    pub term: Term<Events>,
    parser: Processor,
    events: Events,
    controller: File,
    /// The pty's terminal end, and the program to start on it, until it
    /// starts.
    terminal: Option<OwnedFd>,
    program: Option<(String, Vec<String>)>,
    /// The program, once started (never, if it could not be).
    child: Option<Child>,
    /// The title the program set (OSC 0 or 2), if any.
    pub title: Option<String>,
    pub size: GridSize,
    /// A cell's size in pixels, once known.
    pub cell: (f64, f64),
    /// What the wheel scrolled that is not a whole line yet, in pixels.
    pub scrolled: f64,
}

impl Session {
    /// A new pseudo-terminal of `size` for `program` with `arguments`.
    /// The program starts at the first [`resize`](Self::resize), once
    /// the window has said how large the grid is: it has no other way
    /// to learn of a later size.
    pub fn open(program: &str, arguments: &[String], size: GridSize) -> io::Result<Self> {
        let (controller, terminal) = open_pty(size)?;
        let events = Events::default();
        let config = Config {
            scrolling_history: 10_000,
            ..Config::default()
        };
        Ok(Self {
            term: Term::new(config, &size, events.clone()),
            parser: Processor::new(),
            events,
            controller: File::from(controller),
            terminal: Some(terminal),
            program: Some((program.to_string(), arguments.to_vec())),
            child: None,
            title: None,
            size,
            cell: (0.0, 0.0),
            scrolled: 0.0,
        })
    }

    /// Starts the program on the pty; if it cannot start, says why in
    /// the window.
    fn launch(&mut self) {
        let (Some((program, arguments)), Some(terminal)) =
            (self.program.take(), self.terminal.take())
        else {
            return;
        };
        match spawn(&program, &arguments, terminal) {
            Ok(child) => {
                #[cfg(target_os = "redox")]
                {
                    // The program goes into a process group of its own,
                    // which the pty knows as its foreground: Ctrl-C ends
                    // that group, not this window. (A shell then hands
                    // the pty to each command it runs, and takes it back.)
                    let pid = child.id() as libc::pid_t;
                    // SAFETY: plain calls on our own descriptor and child.
                    unsafe {
                        libc::setpgid(pid, pid);
                        libc::tcsetpgrp(self.fd(), pid);
                    }
                }
                self.child = Some(child);
            }
            Err(error) => {
                let message =
                    format!("\x1b[31mterminal: cannot start {program}: {error}\x1b[0m\r\n");
                self.parser.advance(&mut self.term, message.as_bytes());
            }
        }
    }

    /// The file to wait on for the program's output.
    pub fn fd(&self) -> RawFd {
        self.controller.as_raw_fd()
    }

    /// Takes what the program wrote, without waiting.
    pub fn pump(&mut self) -> Pumped {
        let mut pumped = Pumped::Nothing;
        let mut taken = 0;
        let mut buffer = vec![0u8; 64 * 1024];
        // Before the program starts, or if it could not, nobody writes.
        while self.child.is_some() && taken < PUMP_MAX && readable(self.fd()) {
            match self.controller.read(&mut buffer) {
                Ok(0) => {
                    pumped = Pumped::Ended;
                    break;
                }
                Ok(n) => {
                    self.parser.advance(&mut self.term, &buffer[..n]);
                    taken += n;
                    pumped = Pumped::Changed;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                // Linux answers EIO once the program's side is closed.
                Err(_) => {
                    pumped = Pumped::Ended;
                    break;
                }
            }
        }
        if self.answer() && pumped == Pumped::Nothing {
            pumped = Pumped::Changed;
        }
        pumped
    }

    /// Answers what the terminal reported while parsing (replies to
    /// queries go back to the program); returns whether the title
    /// changed.
    fn answer(&mut self) -> bool {
        let events: Vec<_> = self.events.0.borrow_mut().drain(..).collect();
        let mut changed = false;
        for event in events {
            match event {
                TermEvent::PtyWrite(text) => self.send(text.as_bytes()),
                TermEvent::Title(title) => {
                    self.title = Some(title);
                    changed = true;
                }
                TermEvent::ResetTitle => {
                    self.title = None;
                    changed = true;
                }
                TermEvent::ColorRequest(index, format) => {
                    let color = crate::view::color_at(self.term.colors(), index);
                    let rgb = Rgb {
                        r: color.r,
                        g: color.g,
                        b: color.b,
                    };
                    self.send(format(rgb).as_bytes());
                }
                TermEvent::TextAreaSizeRequest(format) => {
                    let size = self.window_size();
                    self.send(format(size).as_bytes());
                }
                _ => {}
            }
        }
        changed
    }

    fn window_size(&self) -> WindowSize {
        WindowSize {
            num_lines: self.size.rows as u16,
            num_cols: self.size.columns as u16,
            cell_width: self.cell.0 as u16,
            cell_height: self.cell.1 as u16,
        }
    }

    /// Sends what was typed to the program.
    pub fn send(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        while !rest.is_empty() {
            match self.controller.write(rest) {
                Ok(0) => break,
                Ok(n) => rest = &rest[n..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    }

    /// Typed input: shows the bottom again, then sends it.
    pub fn type_in(&mut self, bytes: &[u8]) {
        self.term.scroll_display(Scroll::Bottom);
        self.send(bytes);
    }

    /// Ctrl-C: interrupts the program in the foreground.
    pub fn interrupt(&mut self) {
        // On Jarvis the terminal signals the pty's foreground group
        // itself (the pty server leaves that to the emulator); the byte
        // still goes through, for the line discipline to drop the line
        // and echo ^C, or for the program to read when it took signals
        // off. Elsewhere the kernel signals.
        #[cfg(target_os = "redox")]
        {
            let fd = self.fd();
            // SAFETY: plain calls on our own descriptor; `settings` is
            // plain data the call fills.
            unsafe {
                let mut settings: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(fd, &mut settings) == 0 && settings.c_lflag & libc::ISIG != 0 {
                    let group = libc::tcgetpgrp(fd);
                    if group > 0 {
                        libc::kill(-group, libc::SIGINT);
                    }
                }
            }
        }
        self.type_in(&[0x03]);
    }

    /// The window has room for `size` cells now.
    pub fn resize(&mut self, size: GridSize) {
        if size != self.size {
            self.change_size(size);
        }
        self.launch();
    }

    fn change_size(&mut self, size: GridSize) {
        self.size = size;
        self.term.resize(size);
        let window = libc::winsize {
            ws_row: size.rows as u16,
            ws_col: size.columns as u16,
            ws_xpixel: (size.columns as f64 * self.cell.0) as u16,
            ws_ypixel: (size.rows as f64 * self.cell.1) as u16,
        };
        // SAFETY: `window` lives across the call.
        unsafe { libc::ioctl(self.fd(), libc::TIOCSWINSZ as _, &window) };
    }

    /// Scrolls back (negative) or forward through the output by `pixels`.
    pub fn scroll(&mut self, pixels: f64) {
        let line = self.cell.1.max(1.0);
        self.scrolled += pixels;
        let lines = (self.scrolled / line).trunc();
        if lines == 0.0 {
            return;
        }
        self.scrolled -= lines * line;
        let mode = *self.term.mode();
        if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
            // Full-screen programs (pagers, editors) have no scrollback:
            // the wheel moves them with the arrow keys, as xterm does.
            let key = if lines < 0.0 {
                ui::Key::Up
            } else {
                ui::Key::Down
            };
            let bytes = crate::input::key(key, mode.contains(TermMode::APP_CURSOR));
            for _ in 0..lines.abs() as usize {
                self.send(&bytes);
            }
        } else {
            self.term.scroll_display(Scroll::Delta(-lines as i32));
        }
    }

    /// The program's exit code, once it ended.
    pub fn finish(&mut self) -> i32 {
        let status = self.child.as_mut().map(|child| child.wait());
        status.and_then(|s| s.ok()?.code()).unwrap_or(0)
    }
}

/// Starts `program` with `arguments`, with `terminal` (a pty's terminal
/// end) as its standard input, output and error.
fn spawn(program: &str, arguments: &[String], terminal: OwnedFd) -> io::Result<Child> {
    let mut command = Command::new(program);
    command
        .args(arguments)
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .stdin(Stdio::from(terminal.try_clone()?))
        .stdout(Stdio::from(terminal.try_clone()?))
        .stderr(Stdio::from(terminal));
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: only async-signal-safe calls, between fork and exec.
        unsafe {
            command.pre_exec(|| {
                // A session of its own, with the pty as its terminal: the
                // kernel then sends Ctrl-C's signal itself.
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    // Our copies of the terminal end close with `command`, so that the
    // program's end is the last and its exit hangs the pty up.
    command.spawn()
}

/// A new pseudo-terminal of `size`: its controlling and its terminal end.
fn open_pty(size: GridSize) -> io::Result<(OwnedFd, OwnedFd)> {
    let window = libc::winsize {
        ws_row: size.rows as u16,
        ws_col: size.columns as u16,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let (mut controller, mut terminal) = (-1, -1);
    // SAFETY: the out-pointers are valid; no name is asked for.
    let result = unsafe {
        libc::openpty(
            &mut controller,
            &mut terminal,
            std::ptr::null_mut(),
            std::ptr::null(),
            &window,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openpty` made both, and they are ours alone now.
    let ends = unsafe {
        (
            OwnedFd::from_raw_fd(controller),
            OwnedFd::from_raw_fd(terminal),
        )
    };
    // The program must not inherit the controlling end, or the pty would
    // never hang up.
    // SAFETY: a plain call on our own descriptor.
    unsafe { libc::fcntl(controller, libc::F_SETFD, libc::FD_CLOEXEC) };
    Ok(ends)
}

/// Whether reading `fd` would not wait.
fn readable(fd: RawFd) -> bool {
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid entry; no waiting.
    let ready = unsafe { libc::poll(&mut poll, 1, 0) };
    ready > 0 && poll.revents != 0
}
