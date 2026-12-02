//! What the installed programs are.
//!
//! Each program that wants to be found ships a description, a TOML file
//! (the `[app]` section of its recipe, see `tools/cook`) installed as
//! `<id>.toml` in an applications directory (`/share/apps`,
//! or those in `APPS_PATH`, separated by colons):
//!
//! ```toml
//! name = "Assistant"
//! description = "Ask Jarvis questions in a window"
//! keywords = ["chat", "ai"]
//! exec = "assistant"   # a program on the PATH, or a full path
//! window = true        # opens a window
//! ```
//!
//! A program that works in a terminal (a shell, a full-screen program)
//! says `terminal = true` instead: the desktop opens it in a terminal
//! window. A description with neither runs only from a command line.
//!
//! No list is kept anywhere: a program is found because its description
//! is installed. [`installed`] reads them all, [`pick`] finds the one
//! someone means, and [`desktop::open`] asks the desktop to open it.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Where descriptions are, when `APPS_PATH` does not say.
pub const APPS_PATH: &str = "/share/apps";

/// What a program is, from its description.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    /// The description's file name without `.toml`.
    #[serde(skip)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub keywords: Vec<String>,
    /// The program to run: a name on the `PATH`, or a full path.
    pub exec: String,
    /// Opens a window (needs a desktop).
    #[serde(default)]
    pub window: bool,
    /// Runs in a terminal: the desktop opens it in a terminal window.
    #[serde(default)]
    pub terminal: bool,
}

impl App {
    /// Reads a description; `id` is its file name without `.toml`.
    pub fn parse(id: &str, text: &str) -> Result<Self, String> {
        let mut app: App = toml::from_str(text).map_err(|e| e.to_string())?;
        if app.name.trim().is_empty() || app.exec.trim().is_empty() {
            return Err("a description needs a name and exec".into());
        }
        if app.window && app.terminal {
            return Err("a program opens a window or runs in a terminal, not both".into());
        }
        app.id = id.to_string();
        Ok(app)
    }

    /// Whether the desktop opens it: in a window of its own, or in a
    /// terminal window.
    pub fn opens(&self) -> bool {
        self.window || self.terminal
    }

    /// The program file to run, found on `path` (a `PATH` value) if `exec`
    /// is only a name.
    pub fn program(&self, path: &str) -> Option<PathBuf> {
        if self.exec.contains('/') {
            let file = PathBuf::from(&self.exec);
            return file.is_file().then_some(file);
        }
        path.split(':')
            .filter(|d| !d.is_empty())
            .map(|d| Path::new(d).join(&self.exec))
            .find(|file| file.is_file())
    }
}

/// The applications directories, from `APPS_PATH`.
pub fn directories() -> String {
    std::env::var("APPS_PATH").unwrap_or_else(|_| APPS_PATH.into())
}

/// Every description in the directories of `directories` (colon-separated);
/// the first of an id wins. Files that are not descriptions are skipped,
/// with what is wrong in the second list.
pub fn installed_in(directories: &str) -> (Vec<App>, Vec<String>) {
    let mut apps: Vec<App> = Vec::new();
    let mut problems = Vec::new();
    for directory in directories.split(':').filter(|d| !d.is_empty()) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        files.sort();
        for file in files {
            if file.extension().is_none_or(|e| e != "toml") {
                continue;
            }
            let Some(id) = file.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if apps.iter().any(|app| app.id == id) {
                continue;
            }
            match std::fs::read_to_string(&file)
                .map_err(|e| e.to_string())
                .and_then(|text| App::parse(id, &text))
            {
                Ok(app) => apps.push(app),
                Err(why) => problems.push(format!("{}: {why}", file.display())),
            }
        }
    }
    (apps, problems)
}

/// Every installed description (see [`installed_in`]).
pub fn installed() -> Vec<App> {
    installed_in(&directories()).0
}

/// The program among `apps` that `wanted` (words a person or the
/// assistant used: "assistant", "the chat") means. `Err` holds the
/// candidates that fit equally well, none if none fits.
pub fn pick<'a>(apps: &'a [App], wanted: &str) -> Result<&'a App, Vec<&'a App>> {
    let wanted = wanted.trim().to_lowercase();
    let score = |app: &App| -> u32 {
        let name = app.name.to_lowercase();
        let id = app.id.to_lowercase();
        let exec = app.exec.to_lowercase();
        let keywords: Vec<String> = app.keywords.iter().map(|k| k.to_lowercase()).collect();
        if wanted.is_empty() {
            0
        } else if wanted == name || wanted == id || wanted == exec {
            4
        } else if keywords.contains(&wanted) {
            3
        } else if wanted.contains(&name) || name.contains(&wanted) || wanted.contains(&id) {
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
    let top: Vec<&App> = apps
        .iter()
        .filter(|a| best > 0 && score(a) == best)
        .collect();
    match top.as_slice() {
        [one] => Ok(one),
        _ => Err(top),
    }
}

/// Asking the desktop to open a program in a window.
///
/// The desktop listens on `$XDG_RUNTIME_DIR/jarvis-desktop` (a Unix
/// stream socket). A request is one line, `open <id>`, naming an
/// installed description; the answer is one line, `ok <name>` or
/// `error <why>`. The desktop reads the description itself and opens
/// only programs it says open a window or run in a terminal (those in
/// the `terminal` program).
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

    /// Asks the desktop to open the program described as `id`; returns
    /// the name it opened it as.
    pub fn open(id: &str) -> Result<String, String> {
        let socket = socket().ok_or("XDG_RUNTIME_DIR is not set, so there is no desktop to ask")?;
        let mut stream = UnixStream::connect(&socket)
            .map_err(|e| format!("no desktop is running ({}: {e})", socket.display()))?;
        writeln!(stream, "open {id}").map_err(|e| e.to_string())?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str, keywords: &[&str]) -> App {
        App {
            id: id.into(),
            name: name.into(),
            exec: id.into(),
            keywords: keywords.iter().map(|k| k.to_string()).collect(),
            window: true,
            ..App::default()
        }
    }

    #[test]
    fn a_description_is_read() {
        let text = "name = \"Assistant\"\ndescription = \"Ask\"\nkeywords = [\"chat\"]\n\
                    exec = \"assistant\"\nwindow = true\n";
        let app = App::parse("assistant", text).unwrap();
        assert_eq!(app.id, "assistant");
        assert_eq!(app.keywords, ["chat"]);
        assert!(app.window);
        assert!(App::parse("x", "name = \"X\"").is_err(), "exec is needed");
        assert!(App::parse("x", "name = \"X\"\nexec = \"x\"\nwindw = true").is_err());
        let shell = App::parse("sh", "name = \"Shell\"\nexec = \"sh\"\nterminal = true").unwrap();
        assert!(shell.terminal && shell.opens());
        assert!(
            App::parse(
                "x",
                "name = \"X\"\nexec = \"x\"\nwindow = true\nterminal = true"
            )
            .is_err()
        );
    }

    #[test]
    fn the_shipped_descriptions_are_valid() {
        // Every recipe's [app] section (tools/cook writes it to
        // /share/apps).
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let mut checked = 0;
        let mut stack = vec![root.join("recipes")];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() && !path.ends_with("target") {
                    stack.push(path);
                } else if path.file_name().is_some_and(|n| n == "recipe.toml") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let recipe: toml::Table = toml::from_str(&text).unwrap();
                    if let Some(app) = recipe.get("app") {
                        let app = toml::to_string(app).unwrap();
                        App::parse("test", &app)
                            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                        checked += 1;
                    }
                }
            }
        }
        assert!(
            checked > 0,
            "no descriptions found under {}",
            root.display()
        );
    }

    #[test]
    fn descriptions_are_found_in_their_directories() {
        let dir = std::env::temp_dir().join(format!("appinfo-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.toml"), "name = \"A\"\nexec = \"a\"\n").unwrap();
        std::fs::write(dir.join("broken.toml"), "name = 3").unwrap();
        std::fs::write(dir.join("notes.txt"), "not a description").unwrap();
        let (apps, problems) = installed_in(dir.to_str().unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].id, "a");
        assert_eq!(problems.len(), 1);
    }

    #[test]
    fn a_program_is_picked_by_name_id_or_keyword() {
        let apps = [
            app("assistant", "Assistant", &["chat", "ai"]),
            app("term", "Terminal", &["shell", "console"]),
        ];
        let name = |r: Result<&App, _>| r.map(|a| a.name.clone());
        assert_eq!(name(pick(&apps, "Assistant")), Ok("Assistant".into()));
        assert_eq!(name(pick(&apps, "term")), Ok("Terminal".into()));
        assert_eq!(name(pick(&apps, "shell")), Ok("Terminal".into()));
        assert_eq!(name(pick(&apps, "the terminal")), Ok("Terminal".into()));
        assert_eq!(
            name(pick(&apps, "an AI chat window")),
            Ok("Assistant".into())
        );
        assert!(pick(&apps, "paint").unwrap_err().is_empty());
    }
}
