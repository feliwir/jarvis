//! What a program is, written into the program's own file.
//!
//! A program declares itself with [`app!`]: a name for people, what it
//! does, words it is known by, and whether it opens a window. The macro
//! puts that into an ELF section of its own, `.jarvis.app`, so it travels
//! with the file: copy a program into a directory on the `PATH` and it can
//! be found, with no list to keep up to date. [`read`] gets it back from
//! a file without running it.
//!
//! The section holds lines of `key=value` (UTF-8): `name`, `description`,
//! `keywords` (comma-separated) and `window` (`yes` or `no`).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// The section's name.
pub const SECTION: &str = ".jarvis.app";

/// What a program says it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct App {
    pub name: String,
    pub description: String,
    pub keywords: Vec<String>,
    /// Opens a window (needs a desktop), rather than running in a terminal.
    pub window: bool,
}

impl App {
    /// Reads the section's text.
    pub fn parse(text: &str) -> Option<Self> {
        let mut app = App::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim() {
                "name" => app.name = value.trim().to_string(),
                "description" => app.description = value.trim().to_string(),
                "keywords" => {
                    app.keywords = value
                        .split(',')
                        .map(|k| k.trim().to_string())
                        .filter(|k| !k.is_empty())
                        .collect()
                }
                "window" => app.window = value.trim() == "yes",
                _ => {}
            }
        }
        (!app.name.is_empty()).then_some(app)
    }
}

/// Declares what this program is. Put it once in the program, outside any
/// function:
///
/// ```ignore
/// appinfo::app! {
///     name: "Assistant",
///     description: "Ask Jarvis questions and see its answers",
///     keywords: "chat, ai, help",
///     window: true,
/// }
/// ```
#[macro_export]
macro_rules! app {
    (
        name: $name:literal,
        description: $description:literal,
        keywords: $keywords:literal,
        window: $window:tt $(,)?
    ) => {
        const _: () = {
            const TEXT: &str = concat!(
                "name=", $name, "\n",
                "description=", $description, "\n",
                "keywords=", $keywords, "\n",
                "window=", $crate::__yes_no!($window), "\n",
            );
            #[used]
            #[unsafe(link_section = ".jarvis.app")]
            static APP: [u8; TEXT.len()] = $crate::__bytes(TEXT);
        };
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __yes_no {
    (true) => {
        "yes"
    };
    (false) => {
        "no"
    };
}

#[doc(hidden)]
pub const fn __bytes<const N: usize>(text: &str) -> [u8; N] {
    let mut out = [0u8; N];
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < N {
        out[index] = bytes[index];
        index += 1;
    }
    out
}

/// Most the section may hold; more is not a program description.
const MOST: u64 = 4096;

/// What the program at `path` says it is: `None` if it is not an ELF
/// program or says nothing. Reads only the headers and the section.
pub fn read(path: &Path) -> Option<App> {
    let mut file = File::open(path).ok()?;
    let mut header = [0u8; 64];
    file.read_exact(&mut header).ok()?;
    // 64-bit little-endian ELF.
    if &header[..4] != b"\x7fELF" || header[4] != 2 || header[5] != 1 {
        return None;
    }
    let u16_at = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
    let u32_at = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    let u64_at = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    let table = u64_at(&header, 0x28);
    let entry_size = u16_at(&header, 0x3a) as usize;
    let count = u16_at(&header, 0x3c) as usize;
    let names_index = u16_at(&header, 0x3e) as usize;
    if entry_size < 64 || count == 0 || count > 4096 || names_index >= count {
        return None;
    }
    let mut sections = vec![0u8; entry_size * count];
    file.seek(SeekFrom::Start(table)).ok()?;
    file.read_exact(&mut sections).ok()?;
    let section = |index: usize| &sections[index * entry_size..(index + 1) * entry_size];
    // (name offset, file offset, size)
    let describe = |s: &[u8]| (u32_at(s, 0) as u64, u64_at(s, 0x18), u64_at(s, 0x20));
    let (_, names_at, names_size) = describe(section(names_index));
    if names_size > 1 << 20 {
        return None;
    }
    let mut names = vec![0u8; names_size as usize];
    file.seek(SeekFrom::Start(names_at)).ok()?;
    file.read_exact(&mut names).ok()?;
    for index in 0..count {
        let (name, at, size) = describe(section(index));
        let name = names.get(name as usize..)?;
        let end = name.iter().position(|&b| b == 0)?;
        if &name[..end] != SECTION.as_bytes() || size > MOST {
            continue;
        }
        let mut text = vec![0u8; size as usize];
        file.seek(SeekFrom::Start(at)).ok()?;
        file.read_exact(&mut text).ok()?;
        return App::parse(std::str::from_utf8(&text).ok()?);
    }
    None
}

/// Every program in the directories of `path` (a `PATH` value) that says
/// what it is, with its file; the first of a name wins, as on the `PATH`.
pub fn installed(path: &str) -> Vec<(std::path::PathBuf, App)> {
    let mut found: Vec<(std::path::PathBuf, App)> = Vec::new();
    for directory in path.split(':').filter(|d| !d.is_empty()) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        let mut files: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        files.sort();
        for file in files {
            let taken = found
                .iter()
                .any(|(other, _)| other.file_name() == file.file_name());
            if taken {
                continue;
            }
            if let Some(app) = read(&file) {
                found.push((file, app));
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    crate::app! {
        name: "Test program",
        description: "Checks that a program can say what it is",
        keywords: "test, check",
        window: true,
    }

    #[test]
    fn a_program_reads_what_it_says_it_is() {
        let me = std::env::current_exe().unwrap();
        let app = read(&me).expect("the test binary describes itself");
        assert_eq!(app.name, "Test program");
        assert_eq!(app.keywords, ["test", "check"]);
        assert!(app.window);
    }

    fn app(path: &str, name: &str, keywords: &[&str]) -> (std::path::PathBuf, App) {
        let app = App {
            name: name.into(),
            keywords: keywords.iter().map(|k| k.to_string()).collect(),
            window: true,
            ..App::default()
        };
        (path.into(), app)
    }

    #[test]
    fn a_program_is_picked_by_name_file_or_keyword() {
        let apps = [
            app("/bin/assistant", "Assistant", &["chat", "ai"]),
            app("/bin/term", "Terminal", &["shell", "console"]),
        ];
        let name = |r: Result<&(std::path::PathBuf, App), _>| r.map(|(_, a)| a.name.clone());
        assert_eq!(name(pick(&apps, "Assistant")), Ok("Assistant".into()));
        assert_eq!(name(pick(&apps, "term")), Ok("Terminal".into()));
        assert_eq!(name(pick(&apps, "shell")), Ok("Terminal".into()));
        assert_eq!(name(pick(&apps, "the terminal")), Ok("Terminal".into()));
        assert_eq!(name(pick(&apps, "an AI chat window")), Ok("Assistant".into()));
        assert!(pick(&apps, "paint").unwrap_err().is_empty());
    }

    #[test]
    fn other_files_say_nothing() {
        assert_eq!(read(Path::new("Cargo.toml")), None);
    }
}

/// The program among `apps` that `wanted` (words a person or the
/// assistant used: "assistant", "the chat", "/bin/assistant") means.
/// `Err` holds the candidates that fit equally well, none if none fits.
pub fn pick<'a>(
    apps: &'a [(std::path::PathBuf, App)],
    wanted: &str,
) -> Result<&'a (std::path::PathBuf, App), Vec<&'a (std::path::PathBuf, App)>> {
    let wanted = wanted.trim().to_lowercase();
    let score = |(path, app): &(std::path::PathBuf, App)| -> u32 {
        let name = app.name.to_lowercase();
        let file = path
            .file_name()
            .map(|f| f.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let keywords: Vec<String> = app.keywords.iter().map(|k| k.to_lowercase()).collect();
        if wanted.is_empty() {
            0
        } else if wanted == name || wanted == file || path.to_string_lossy() == wanted {
            4
        } else if keywords.contains(&wanted) {
            3
        } else if wanted.contains(&name) || name.contains(&wanted) || wanted.contains(&file) {
            2
        } else if wanted
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| keywords.iter().any(|k| k == word))
        {
            1
        } else {
            0
        }
    };
    let best = apps.iter().map(score).max().unwrap_or(0);
    let top: Vec<_> = apps.iter().filter(|a| best > 0 && score(a) == best).collect();
    match top.as_slice() {
        [one] => Ok(one),
        _ => Err(top),
    }
}

/// Asking the desktop to open a program in a window.
///
/// The desktop listens on `$XDG_RUNTIME_DIR/jarvis-desktop` (a Unix
/// stream socket). A request is one line, `open <path>`; the answer is one
/// line, `ok <name>` or `error <why>`. The desktop opens only programs
/// that say they open a window ([`App::window`]).
pub mod desktop {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};

    /// The socket's name in `XDG_RUNTIME_DIR`.
    pub const SOCKET: &str = "jarvis-desktop";

    /// Where the desktop listens, from the environment.
    pub fn socket() -> Option<PathBuf> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
        Some(Path::new(&runtime).join(SOCKET))
    }

    /// Asks the desktop to open the program at `path`; returns the name
    /// it opened it as.
    pub fn open(path: &Path) -> Result<String, String> {
        let socket = socket().ok_or("XDG_RUNTIME_DIR is not set, so there is no desktop to ask")?;
        let mut stream = UnixStream::connect(&socket)
            .map_err(|e| format!("no desktop is running ({}: {e})", socket.display()))?;
        writeln!(stream, "open {}", path.display()).map_err(|e| e.to_string())?;
        let mut answer = String::new();
        BufReader::new(stream)
            .read_line(&mut answer)
            .map_err(|e| e.to_string())?;
        let answer = answer.trim_end();
        match answer.split_once(' ') {
            Some(("ok", name)) => Ok(name.to_string()),
            Some(("error", why)) => Err(why.to_string()),
            _ => Err(format!("the desktop answered {answer:?}")),
        }
    }
}
