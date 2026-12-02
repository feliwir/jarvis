//! Opening programs on request (see `appinfo::desktop`): from the
//! assistant's skill that opens programs, say, and later a launcher.
//!
//! Only programs that say in their own file that they open a window are
//! opened (`appinfo`), so a request cannot run anything else.

use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

/// Most a request may be.
const LONGEST: usize = 4096;

pub struct Launcher {
    listener: Option<UnixListener>,
    /// Connections and what they sent so far, until a whole line came.
    pending: Vec<(UnixStream, Vec<u8>)>,
    display: String,
    runtime: String,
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
        }
    }

    /// What to wait on.
    pub fn fds(&self) -> Vec<BorrowedFd<'_>> {
        let mut fds: Vec<_> = self.listener.iter().map(|l| l.as_fd()).collect();
        fds.extend(self.pending.iter().map(|(stream, _)| stream.as_fd()));
        fds
    }

    /// Takes new connections and answers the requests that are complete.
    pub fn serve(&mut self) {
        if let Some(listener) = &self.listener {
            while let Ok((stream, _)) = listener.accept() {
                let _ = stream.set_nonblocking(true);
                self.pending.push((stream, Vec::new()));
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
            let answer = match line.trim_end().split_once(' ') {
                Some(("open", path)) => match self.open(Path::new(path)) {
                    Ok(name) => format!("ok {name}\n"),
                    Err(why) => format!("error {why}\n"),
                },
                _ => "error unknown request\n".to_string(),
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.write_all(answer.as_bytes());
        }
    }

    /// Opens the program at `path` if it says it opens a window.
    fn open(&self, path: &Path) -> Result<String, String> {
        if !path.is_absolute() {
            return Err(format!("{} is not a full path", path.display()));
        }
        let app = appinfo::read(path)
            .ok_or_else(|| format!("{} does not say what it is", path.display()))?;
        if !app.window {
            return Err(format!("{} does not open a window", app.name));
        }
        start(&path.to_string_lossy(), &[], &self.display, &self.runtime)
            .map_err(|e| format!("cannot start {}: {e}", app.name))?;
        eprintln!("desktop: opened {} ({})", app.name, path.display());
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
