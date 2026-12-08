//! Opening programs on request (see `appinfo::desktop`): from the
//! assistant's skill that opens programs, say, or the desktop's menu.
//!
//! A request names an installed description (`appinfo`); only programs
//! it says open a window, or run in a terminal (opened in the `terminal`
//! program), are opened, so a request cannot run anything else. A
//! request for one of the program's actions gives values, which become
//! arguments only as the description's action says: one value per
//! argument, never through a shell.
//!
//! A program that is running already is not started again: its window
//! comes forward (`docs/behaviour.md`, "Opening"). Opening it for an
//! action (a file, a search) starts it anew, since a running program
//! cannot be told yet to show something else; so does the terminal, whose
//! new window is a new shell.

use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

/// Most a request may be.
const LONGEST: usize = 4096;
/// The terminal emulator programs that run in a terminal are opened in.
const TERMINAL: &str = "terminal";

pub struct Launcher {
    listener: Option<UnixListener>,
    /// Connections and what they sent so far, until a whole line came.
    pending: Vec<(UnixStream, Vec<u8>)>,
    display: String,
    runtime: String,
    /// Asked about the scale (`scale`, or `scale NUMBER` to change it):
    /// answered by `answer_scales`, which the desktop does.
    scales: Vec<(UnixStream, Option<f64>)>,
}

impl Launcher {
    /// Listens in `runtime` (`XDG_RUNTIME_DIR`); programs get `display`
    /// as `WAYLAND_DISPLAY`.
    pub fn new(runtime: &str, display: &str) -> Self {
        let path = Path::new(runtime).join(appinfo::desktop::SOCKET);
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(listener) => {
                let _ = listener.set_nonblocking(true);
                Some(listener)
            }
            Err(error) => {
                eprintln!("desktop: cannot listen on {}: {error}", path.display());
                None
            }
        };
        Self {
            listener,
            pending: Vec::new(),
            display: display.to_string(),
            runtime: runtime.to_string(),
            scales: Vec::new(),
        }
    }

    /// What to wait on.
    pub fn fds(&self) -> Vec<BorrowedFd<'_>> {
        let mut fds: Vec<_> = self.listener.iter().map(|l| l.as_fd()).collect();
        fds.extend(self.pending.iter().map(|(stream, _)| stream.as_fd()));
        fds
    }

    /// Takes new connections and answers the requests that are complete.
    /// `running` brings a program's window forward if one is open (by the
    /// program's file name), and says whether one was.
    pub fn serve(&mut self, running: &mut dyn FnMut(&str) -> bool) {
        while let Some(listener) = &self.listener {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(true);
                    self.pending.push((stream, Vec::new()));
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if crate::passing(&error) => {}
                Err(error) => {
                    // Waiting on it again would wake at once, for ever.
                    eprintln!("desktop: no more requests to open programs: {error}");
                    self.listener = None;
                }
            }
        }
        let mut index = 0;
        while index < self.pending.len() {
            let (stream, got) = &mut self.pending[index];
            let mut chunk = [0u8; 512];
            let done = loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break true,
                    Ok(n) => {
                        got.extend_from_slice(&chunk[..n]);
                        if got.contains(&b'\n') || got.len() > LONGEST {
                            break true;
                        }
                    }
                    Err(error) if error.kind() == ErrorKind::WouldBlock => break false,
                    Err(_) => break true,
                }
            };
            if !done {
                index += 1;
                continue;
            }
            let (mut stream, got) = self.pending.swap_remove(index);
            let line = String::from_utf8_lossy(&got);
            let line = line.trim_end_matches(['\n', '\r']);
            if let Some(wanted) = appinfo::desktop::scale_asked(line) {
                match wanted {
                    Ok(wanted) => self.scales.push((stream, wanted)),
                    Err(why) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.write_all(format!("error {why}\n").as_bytes());
                    }
                }
                continue;
            }
            let answer = match appinfo::desktop::Request::decode(line)
                .and_then(|request| self.open(&request, running))
            {
                Ok(name) => format!("ok {name}\n"),
                Err(why) => format!("error {}\n", why.replace('\n', " ")),
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.write_all(answer.as_bytes());
        }
    }

    /// Answers what was asked about the scale: `scale` changes it to the
    /// nearest the screen can have to the number asked for, if one was,
    /// and says what it is and the largest it can be.
    pub fn answer_scales(&mut self, scale: &mut dyn FnMut(Option<f64>) -> (f64, f64)) {
        for (mut stream, wanted) in self.scales.drain(..) {
            let (now, most) = scale(wanted);
            let _ = stream.set_nonblocking(false);
            let _ = stream.write_all(format!("ok {now} {most}\n").as_bytes());
        }
    }

    /// Opens the installed program `id` (a description's id), as a request
    /// without an action would: chosen in the menu, say.
    pub fn open_program(
        &self,
        id: &str,
        running: &mut dyn FnMut(&str) -> bool,
    ) -> Result<String, String> {
        self.open(
            &appinfo::desktop::Request {
                id: id.to_string(),
                ..Default::default()
            },
            running,
        )
    }

    /// Opens the program the request names, if its description says it
    /// opens a window or runs in a terminal, with the arguments of the
    /// action asked for.
    fn open(
        &self,
        request: &appinfo::desktop::Request,
        running: &mut dyn FnMut(&str) -> bool,
    ) -> Result<String, String> {
        let id = request.id.as_str();
        if id.is_empty() || id.contains('/') || id.starts_with('.') {
            return Err(format!("{id:?} is not a program's id"));
        }
        let app = appinfo::installed()
            .into_iter()
            .find(|app| app.id == id)
            .ok_or_else(|| format!("no program is described as {id}"))?;
        if !app.opens() {
            return Err(format!(
                "{} neither opens a window nor runs in a terminal",
                app.name
            ));
        }
        let arguments = match &request.action {
            Some(action) => app.arguments(action, &request.values)?,
            None => Vec::new(),
        };
        let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
        let path = std::env::var("PATH").unwrap_or_else(|_| "/bin".into());
        let program = app
            .program(&path)
            .ok_or_else(|| format!("{} is not installed ({})", app.name, app.exec))?;
        // Running already: its window comes forward.
        let name = Path::new(&program)
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        if request.action.is_none() && !app.terminal && name != TERMINAL && running(&name) {
            eprintln!("desktop: {} is open already: brought forward", app.name);
            return Ok(app.name);
        }
        let program = program.to_string_lossy();
        let started = if app.terminal {
            let terminal = path
                .split(':')
                .filter(|d| !d.is_empty())
                .map(|d| Path::new(d).join(TERMINAL))
                .find(|file| file.is_file())
                .ok_or_else(|| format!("no terminal is installed to run {} in", app.name))?;
            let mut command = vec!["--", &program];
            command.extend(&arguments);
            start(
                &terminal.to_string_lossy(),
                &command,
                &self.display,
                &self.runtime,
            )
        } else {
            start(&program, &arguments, &self.display, &self.runtime)
        };
        started.map_err(|e| format!("cannot start {}: {e}", app.name))?;
        eprintln!("desktop: opened {} ({program} {arguments:?})", app.name);
        Ok(app.name)
    }
}

/// Starts `program` as a client of this desktop.
pub fn start(program: &str, args: &[&str], display: &str, runtime: &str) -> std::io::Result<()> {
    std::process::Command::new(program)
        .args(args)
        .env("WAYLAND_DISPLAY", display)
        .env("XDG_RUNTIME_DIR", runtime)
        .spawn()
        .map(drop)
}
