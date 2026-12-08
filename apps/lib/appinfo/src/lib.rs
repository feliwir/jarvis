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
//! A program that opens a window can also declare *actions*: ways to be
//! opened showing something (a folder, a calculation), which the
//! assistant uses for the person. Each action turns named values into
//! the program's arguments, one value per argument and never through a
//! shell; `{name}` marks where a value goes, and an argument whose
//! optional value is missing is left out:
//!
//! ```toml
//! [actions.search]
//! description = "Search for files by name below a folder"
//! args = ["--search={text}", "--", "{folder}"]
//! parameters = { text = "What the names contain", folder = "Where to look" }
//! optional = ["folder"]
//! ```
//!
//! Any program can also declare *tools*: ways to run it that print an
//! answer for the assistant instead of opening a window (the weather for
//! a place, say). They are written like actions; the program is run with
//! the arguments, without a terminal or input, and what it prints is the
//! answer. The assistant sees each one as a tool of its own. A tool that
//! changes nothing says so (`changes = false`); any other runs only once
//! the user consents (`docs/behaviour.md`, "The assistant"):
//!
//! ```toml
//! [tools.forecast]
//! description = "The weather now and for the coming days at a place"
//! changes = false
//! args = ["--report", "--place={place}"]
//! parameters = { place = "The town or city" }
//! show = "place"
//! ```
//!
//! An action can also open *files*: it names the kinds of files it opens
//! by their MIME types (see [`kinds`]: a file's kind is told from its name
//! and its first bytes), and its one parameter that is not optional takes
//! the file's full path. The file browser offers it for such files, and
//! opens them with it:
//!
//! ```toml
//! [actions.open]
//! description = "Show what an archive holds"
//! args = ["--", "{archive}"]
//! parameters = { archive = "The archive, as a full path" }
//! types = ["application/zip", "application/x-tar", "application/gzip"]
//! ```
//!
//! A type takes the kinds of it too (`application/zip` takes a `.docx`);
//! `image/*` takes a whole family, `*` any file: a text editor's. An action
//! may also name endings of file names, `files = ["zip", "tar.gz"]`, for
//! kinds not known. Several programs may open the same file; [`openers`]
//! lists those that do, the one naming its very kind (or the longest
//! ending) first, then the ones for kinds it is a kind of, then the
//! family's, and those for any file last.
//!
//! A tool can name one of the program's actions to `show`: the assistant's
//! chat then shows the program itself, opened with that action and the
//! same values, inside the answer (see `ui::host`). The action takes
//! every parameter the tool does.
//!
//! A program can also make *thumbnails* of files, the small pictures a
//! file browser shows: see [`thumbnailers`].
//!
//! No list is kept anywhere: a program is found because its description
//! is installed. [`installed`] reads them all, [`pick`] finds the one
//! someone means, [`openers`] those that open a file, and
//! [`desktop::open`] asks the desktop to open it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub mod kinds;
pub mod thumbnailers;

pub use thumbnailers::{Thumbnailer, thumbnailers};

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
    /// Ways to open it showing something, by name.
    #[serde(default)]
    pub actions: BTreeMap<String, Action>,
    /// Ways to run it for an answer, by name.
    #[serde(default)]
    pub tools: BTreeMap<String, Action>,
    /// How it makes thumbnails of files, if it does.
    #[serde(default)]
    pub thumbnailer: Option<Thumbnailer>,
}

/// A way to open a program showing something, or to run it for an answer
/// (see the crate's documentation).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    /// What it does, for the assistant.
    pub description: String,
    /// The program's arguments, with `{name}` where a value goes.
    #[serde(default)]
    pub args: Vec<String>,
    /// The values it takes, with what each is.
    #[serde(default)]
    pub parameters: BTreeMap<String, String>,
    /// The parameters that may be left out.
    #[serde(default)]
    pub optional: Vec<String>,
    /// For a tool: whether it changes something (a file, a setting,
    /// anything sent). `false` lets the assistant run it without asking;
    /// a tool that does not say is taken to change something.
    #[serde(default)]
    pub changes: Option<bool>,
    /// For a tool: the action whose window the chat shows with the
    /// answer, given the same values.
    #[serde(default)]
    pub show: Option<String>,
    /// For an action: the endings of the names of the files it opens
    /// (`zip`, `tar.gz`), given as its one parameter that is not
    /// optional.
    #[serde(default)]
    pub files: Vec<String>,
    /// For an action: the kinds of files it opens, by MIME type
    /// (`image/png`, `image/*`, `*`; see [`kinds`]), given as its one
    /// parameter that is not optional.
    #[serde(default)]
    pub types: Vec<String>,
}

/// Whether `name` may name an action or a parameter: lower-case letters,
/// digits, `_` and `-`.
fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// Whether `ending` may name files: `zip`, `tar.gz`; lower-case letters,
/// digits, `+`, `-` and `_`, in parts between dots. `*` is any file.
fn is_ending(ending: &str) -> bool {
    ending == "*"
        || !ending.is_empty()
            && ending.split('.').all(|part| {
                !part.is_empty()
                    && part.chars().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '-' | '_')
                    })
            })
}

/// The pieces of an argument: text, and the names of the values in it.
fn pieces(arg: &str) -> Result<Vec<(bool, &str)>, String> {
    let mut pieces = Vec::new();
    let mut rest = arg;
    while let Some(open) = rest.find('{') {
        if open > 0 {
            pieces.push((false, &rest[..open]));
        }
        let close = rest[open..]
            .find('}')
            .ok_or_else(|| format!("{arg:?} has a {{ without a }}"))?;
        pieces.push((true, &rest[open + 1..open + close]));
        rest = &rest[open + close + 1..];
    }
    if rest.contains('}') {
        return Err(format!("{arg:?} has a }} without a {{"));
    }
    if !rest.is_empty() {
        pieces.push((false, rest));
    }
    Ok(pieces)
}

impl Action {
    fn check(&self) -> Result<(), String> {
        if self.description.trim().is_empty() {
            return Err("needs a description".into());
        }
        if let Some(name) = self.parameters.keys().find(|name| !is_name(name)) {
            return Err(format!("{name:?} is not a parameter name"));
        }
        if let Some(name) = self
            .optional
            .iter()
            .find(|name| !self.parameters.contains_key(*name))
        {
            return Err(format!("{name} is optional but not a parameter"));
        }
        let mut used = Vec::new();
        for arg in &self.args {
            for (value, name) in pieces(arg)? {
                if value {
                    if !self.parameters.contains_key(name) {
                        return Err(format!("{arg:?} uses {{{name}}}, which is not a parameter"));
                    }
                    used.push(name);
                }
            }
        }
        if let Some(name) = self
            .parameters
            .keys()
            .find(|name| !used.contains(&name.as_str()))
        {
            return Err(format!("the parameter {name} is not used in args"));
        }
        if let Some(ending) = self.files.iter().find(|ending| !is_ending(ending)) {
            return Err(format!(
                "{ending:?} is not a file name's ending (lower case, without the first dot: tar.gz)"
            ));
        }
        if let Some(pattern) = self.types.iter().find(|t| !kinds::is_pattern(t)) {
            return Err(format!(
                "{pattern:?} is not a MIME type (lower case: image/png, image/*, or *)"
            ));
        }
        if self.opens_files() && self.file_parameter().is_none() {
            return Err("opens files, so needs exactly one parameter that is not optional".into());
        }
        Ok(())
    }

    /// For an action that opens files: the parameter the file's path goes
    /// in, its one that is not optional.
    pub fn file_parameter(&self) -> Option<&str> {
        let mut needed = self
            .parameters
            .keys()
            .filter(|name| !self.optional.contains(name));
        match (needed.next(), needed.next()) {
            (Some(name), None) => Some(name),
            _ => None,
        }
    }

    /// Whether it opens files.
    pub fn opens_files(&self) -> bool {
        !self.files.is_empty() || !self.types.is_empty()
    }

    /// How well it fits the file named `name` of kind `kind`, if it opens
    /// it: its very kind (or an ending of its name, the longer the
    /// better) best, a kind it is a kind of next, its family after, and
    /// `*` least.
    fn fits(&self, name: &str, kind: &'static kinds::Kind) -> Option<u32> {
        thumbnailers::fits(&self.types, &self.files, name, kind)
    }

    /// The program's arguments for `values`, which must give every
    /// parameter that is not optional, and no others.
    pub fn arguments(&self, values: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
        if let Some(name) = values
            .keys()
            .find(|name| !self.parameters.contains_key(*name))
        {
            let known: Vec<&str> = self.parameters.keys().map(String::as_str).collect();
            return Err(format!(
                "it takes no {name}{}",
                if known.is_empty() {
                    String::new()
                } else {
                    format!(" (it takes {})", known.join(", "))
                }
            ));
        }
        let given = |name: &str| values.get(name).filter(|value| !value.is_empty());
        if let Some(name) = self
            .parameters
            .keys()
            .find(|name| !self.optional.contains(name) && given(name).is_none())
        {
            return Err(format!("it needs {name}: {}", self.parameters[name]));
        }
        if values.values().any(|value| value.contains('\0')) {
            return Err("a value holds a NUL character".into());
        }
        let mut arguments = Vec::new();
        'args: for arg in &self.args {
            let mut built = String::new();
            for (value, piece) in pieces(arg)? {
                if !value {
                    built.push_str(piece);
                } else if let Some(value) = given(piece) {
                    built.push_str(value);
                } else {
                    // An optional value that was not given.
                    continue 'args;
                }
            }
            arguments.push(built);
        }
        Ok(arguments)
    }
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
        if !app.actions.is_empty() && !app.opens() {
            return Err("only programs the desktop opens have actions".into());
        }
        for (name, action) in &app.actions {
            if !is_name(name) {
                return Err(format!("{name:?} is not an action name"));
            }
            action
                .check()
                .map_err(|why| format!("action {name}: {why}"))?;
            if action.show.is_some() {
                return Err(format!("action {name}: only tools show an action"));
            }
            if action.changes.is_some() {
                return Err(format!("action {name}: only tools say whether they change"));
            }
        }
        for (name, tool) in &app.tools {
            if !is_name(name) {
                return Err(format!("{name:?} is not a tool name"));
            }
            tool.check().map_err(|why| format!("tool {name}: {why}"))?;
            if tool.opens_files() {
                return Err(format!("tool {name}: only actions open files"));
            }
            if let Some(shown) = &tool.show {
                let Some(action) = app.actions.get(shown) else {
                    return Err(format!("tool {name} shows {shown}, which is not an action"));
                };
                if let Some(missing) = tool
                    .parameters
                    .keys()
                    .find(|p| !action.parameters.contains_key(*p))
                {
                    return Err(format!(
                        "tool {name} shows {shown}, which does not take {missing}"
                    ));
                }
            }
        }
        if let Some(thumbnailer) = &app.thumbnailer {
            thumbnailer
                .check()
                .map_err(|why| format!("thumbnailer: {why}"))?;
        }
        app.id = id.to_string();
        Ok(app)
    }

    /// Whether the desktop opens it: in a window of its own, or in a
    /// terminal window.
    pub fn opens(&self) -> bool {
        self.window || self.terminal
    }

    /// The arguments to open it with for `action`, given `values`.
    pub fn arguments(
        &self,
        action: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<Vec<String>, String> {
        let Some(found) = self.actions.get(action) else {
            let names: Vec<&str> = self.actions.keys().map(String::as_str).collect();
            return Err(if names.is_empty() {
                format!("{} has no actions", self.name)
            } else {
                format!(
                    "{} has no action {action}; it has {}",
                    self.name,
                    names.join(", ")
                )
            });
        };
        found
            .arguments(values)
            .map_err(|why| format!("{} {action}: {why}", self.name))
    }

    /// The arguments to run it with for `tool`, given `values`.
    pub fn tool_arguments(
        &self,
        tool: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<Vec<String>, String> {
        let Some(found) = self.tools.get(tool) else {
            return Err(format!("{} has no tool {tool}", self.name));
        };
        found
            .arguments(values)
            .map_err(|why| format!("{} {tool}: {why}", self.name))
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

/// The programs among `apps` the desktop opens that fit `query`, what
/// someone typed in a menu, best first: all of them by name when it is
/// empty. Every word typed must start a word of the name, id, program or
/// a keyword, or be in the name (two letters or more) or description
/// (three or more); a word at the start of the name counts most, one only
/// in the description least.
pub fn search<'a>(apps: &'a [App], query: &str) -> Vec<&'a App> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let starts_a_word = |text: &str, word: &str| {
        text.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .any(|part| part.starts_with(word))
    };
    let score = |app: &App| -> Option<u32> {
        let name = app.name.to_lowercase();
        let mut total = 0;
        for word in &words {
            total += if name.starts_with(word.as_str()) {
                8
            } else if starts_a_word(&name, word) {
                6
            } else if starts_a_word(&app.id, word) || starts_a_word(&app.exec, word) {
                5
            } else if app.keywords.iter().any(|k| starts_a_word(k, word)) {
                4
            } else if word.chars().count() >= 2 && name.contains(word.as_str()) {
                3
            } else if word.chars().count() >= 3
                && app.description.to_lowercase().contains(word.as_str())
            {
                1
            } else {
                return None;
            };
        }
        Some(total)
    };
    let mut found: Vec<(u32, &App)> = apps
        .iter()
        .filter(|app| app.opens())
        .filter_map(|app| score(app).map(|s| (s, app)))
        .collect();
    found.sort_by(|(a, x), (b, y)| {
        b.cmp(a)
            .then_with(|| x.name.to_lowercase().cmp(&y.name.to_lowercase()))
    });
    found.into_iter().map(|(_, app)| app).collect()
}

/// Asking the desktop to open a program in a window.
///
/// The desktop listens on `$XDG_RUNTIME_DIR/jarvis-desktop` (a Unix
/// stream socket). A request is one line, `open <id>`, naming an
/// installed description, followed for an action by a tab, its name,
/// and a tab and `name=value` for each value (with `\\`, `\t`, `\n` and
/// `\r` escaped as in Rust); the answer is one line, `ok <name>` or
/// `error <why>`. The desktop reads the description itself and opens
/// only programs it says open a window or run in a terminal (those in
/// the `terminal` program), with the arguments of declared actions.
/// A program's action that opens a file (see [`openers`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opener<'a> {
    pub app: &'a App,
    /// The action's name.
    pub action: &'a str,
    /// The parameter the file's path goes in.
    pub parameter: &'a str,
}

impl Opener<'_> {
    /// What to ask the desktop for to open `path` with it.
    pub fn request(&self, path: &Path) -> desktop::Request {
        desktop::Request {
            id: self.app.id.clone(),
            action: Some(self.action.to_string()),
            values: [(self.parameter.to_string(), path.display().to_string())].into(),
        }
    }
}

/// The programs that open the file at `path`, by its kind (read from
/// it, see [`kinds::of`]): best fitting first, then by name. One action
/// per program, its best fitting one.
pub fn openers<'a>(apps: &'a [App], path: &Path) -> Vec<Opener<'a>> {
    openers_of(apps, path, kinds::of(path))
}

/// The programs that open the file at `path`, of kind `kind` (when
/// known already, so the file is not read again).
pub fn openers_of<'a>(apps: &'a [App], path: &Path, kind: &'static kinds::Kind) -> Vec<Opener<'a>> {
    let Some(name) = path.file_name().map(|name| name.to_string_lossy()) else {
        return Vec::new();
    };
    let mut found: Vec<(u32, Opener<'a>)> = apps
        .iter()
        .filter(|app| app.opens())
        .filter_map(|app| {
            app.actions
                .iter()
                .filter_map(|(action, found)| {
                    let fit = found.fits(&name, kind)?;
                    let parameter = found.file_parameter()?;
                    Some((
                        fit,
                        Opener {
                            app,
                            action,
                            parameter,
                        },
                    ))
                })
                .max_by_key(|(fit, _)| *fit)
        })
        .collect();
    found.sort_by(|(a_fit, a), (b_fit, b)| {
        b_fit
            .cmp(a_fit)
            .then_with(|| a.app.name.to_lowercase().cmp(&b.app.name.to_lowercase()))
            .then_with(|| a.app.id.cmp(&b.app.id))
    });
    found.into_iter().map(|(_, opener)| opener).collect()
}

pub mod desktop {
    use std::collections::BTreeMap;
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

    /// What is asked: a program, and maybe an action with its values.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct Request {
        pub id: String,
        pub action: Option<String>,
        pub values: BTreeMap<String, String>,
    }

    fn escape(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '\t' => out.push_str("\\t"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                c => out.push(c),
            }
        }
        out
    }

    fn unescape(text: &str) -> Result<String, String> {
        let mut out = String::with_capacity(text.len());
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            out.push(match chars.next() {
                Some('\\') => '\\',
                Some('t') => '\t',
                Some('n') => '\n',
                Some('r') => '\r',
                other => return Err(format!("unknown escape \\{}", other.unwrap_or(' '))),
            });
        }
        Ok(out)
    }

    impl Request {
        /// The request's line, without the line end.
        pub fn encode(&self) -> String {
            let mut line = format!("open {}", self.id);
            if let Some(action) = &self.action {
                line.push('\t');
                line.push_str(action);
                for (name, value) in &self.values {
                    line.push_str(&format!("\t{name}={}", escape(value)));
                }
            }
            line
        }

        /// Reads a request's line (without the line end).
        pub fn decode(line: &str) -> Result<Self, String> {
            let mut fields = line.split('\t');
            let id = fields
                .next()
                .and_then(|first| first.strip_prefix("open "))
                .ok_or("unknown request")?;
            let mut request = Request {
                id: id.to_string(),
                ..Request::default()
            };
            request.action = fields.next().map(str::to_string);
            for field in fields {
                let (name, value) = field
                    .split_once('=')
                    .ok_or_else(|| format!("{field:?} is not name=value"))?;
                request.values.insert(name.to_string(), unescape(value)?);
            }
            Ok(request)
        }
    }

    /// The screen's scale, as the desktop says it: how many pixels a unit
    /// is now, and the most it can be on this screen.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Scale {
        pub now: f64,
        pub most: f64,
    }

    /// Whether `line` asks about the scale (`scale`, or `scale NUMBER` to
    /// change it): the number asked for, if any, or why it is not one.
    pub fn scale_asked(line: &str) -> Option<Result<Option<f64>, String>> {
        let rest = line.strip_prefix("scale")?;
        if rest.is_empty() {
            return Some(Ok(None));
        }
        let number = rest.strip_prefix(' ')?;
        Some(match number.parse::<f64>() {
            Ok(wanted) if wanted.is_finite() && wanted > 0.0 => Ok(Some(wanted)),
            _ => Err(format!("{number:?} is not a scale")),
        })
    }

    /// Asks the desktop for the scale, and to change it to the nearest
    /// the screen can have to `wanted`, if given (it is remembered).
    pub fn scale(wanted: Option<f64>) -> Result<Scale, String> {
        let line = match wanted {
            Some(wanted) => format!("scale {wanted}"),
            None => "scale".to_string(),
        };
        let answer = ask(&line)?;
        let mut numbers = answer.split(' ').map(str::parse::<f64>);
        match (numbers.next(), numbers.next()) {
            (Some(Ok(now)), Some(Ok(most))) => Ok(Scale { now, most }),
            _ => Err(format!("the desktop answered {answer:?}")),
        }
    }

    /// Asks the desktop to open the program described as `id`; returns
    /// the name it opened it as.
    pub fn open(id: &str) -> Result<String, String> {
        send(&Request {
            id: id.to_string(),
            ..Request::default()
        })
    }

    /// Asks the desktop to open a program as `request` says; returns the
    /// name it opened it as.
    pub fn send(request: &Request) -> Result<String, String> {
        ask(&request.encode())
    }

    /// Sends the desktop `line`; returns what follows its "ok".
    fn ask(line: &str) -> Result<String, String> {
        let socket = socket().ok_or("XDG_RUNTIME_DIR is not set, so there is no desktop to ask")?;
        let mut stream = UnixStream::connect(&socket)
            .map_err(|e| format!("no desktop is running ({}: {e})", socket.display()))?;
        writeln!(stream, "{line}").map_err(|e| e.to_string())?;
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
    fn the_desktop_is_asked_about_the_scale() {
        use desktop::scale_asked;
        assert_eq!(scale_asked("scale"), Some(Ok(None)));
        assert_eq!(scale_asked("scale 1.5"), Some(Ok(Some(1.5))));
        assert!(matches!(scale_asked("scale x"), Some(Err(_))));
        assert!(matches!(scale_asked("scale -1"), Some(Err(_))));
        assert_eq!(scale_asked("scales"), None);
        assert_eq!(scale_asked("open files"), None);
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
    fn actions_become_arguments() {
        let text = r#"
name = "Files"
exec = "files"
window = true
[actions.search]
description = "Search"
args = ["--search={text}", "--", "{folder}"]
parameters = { text = "What", folder = "Where" }
optional = ["folder"]
[actions.home]
description = "Home"
"#;
        let app = App::parse("files", text).unwrap();
        let values = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect()
        };
        assert_eq!(
            app.arguments(
                "search",
                &values(&[("text", "-rf a b"), ("folder", "/x y")])
            ),
            Ok(vec!["--search=-rf a b".into(), "--".into(), "/x y".into()])
        );
        assert_eq!(
            app.arguments("search", &values(&[("text", "report")])),
            Ok(vec!["--search=report".into(), "--".into()])
        );
        assert_eq!(app.arguments("home", &values(&[])), Ok(vec![]));
        assert!(
            app.arguments("search", &values(&[]))
                .unwrap_err()
                .contains("needs text")
        );
        assert!(
            app.arguments("search", &values(&[("text", "a"), ("x", "b")]))
                .is_err()
        );
        assert!(
            app.arguments("delete", &values(&[]))
                .unwrap_err()
                .contains("search")
        );

        let bad = |actions: &str| {
            App::parse(
                "x",
                &format!("name = \"X\"\nexec = \"x\"\nwindow = true\n{actions}"),
            )
            .is_err()
        };
        assert!(bad("[actions.a]\ndescription = \"A\"\nargs = [\"{b}\"]"));
        assert!(bad(
            "[actions.a]\ndescription = \"A\"\nparameters = { b = \"B\" }"
        ));
        assert!(bad(
            "[actions.a]\ndescription = \"A\"\nargs = [\"{b\"]\nparameters = { b = \"B\" }"
        ));
        assert!(bad("[actions.A]\ndescription = \"A\""));
        assert!(bad("[actions.a]\ndescription = \"\""));
        assert!(!bad(
            "[actions.a]\ndescription = \"A\"\nargs = [\"-n{b}x\"]\nparameters = { b = \"B\" }"
        ));
        assert!(
            App::parse(
                "x",
                "name = \"X\"\nexec = \"x\"\n[actions.a]\ndescription = \"A\""
            )
            .is_err(),
            "a command-line program has no actions"
        );
    }

    /// Every recipe's `[app]` is a description this library accepts: a
    /// mistake there would otherwise only show when the program is
    /// looked for.
    #[test]
    fn every_recipe_describes_its_program() {
        let recipes = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../recipes");
        let mut described = 0;
        for entry in std::fs::read_dir(&recipes).unwrap().flatten() {
            let Ok(text) = std::fs::read_to_string(entry.path().join("recipe.toml")) else {
                continue;
            };
            let recipe: toml::Table = toml::from_str(&text).unwrap();
            let Some(app) = recipe.get("app") else {
                continue;
            };
            let id = entry.file_name().to_string_lossy().into_owned();
            let text = toml::to_string(app).unwrap();
            let app = App::parse(&id, &text).unwrap_or_else(|why| panic!("recipes/{id}: {why}"));
            // A type not known would never fit a file.
            for action in app.actions.values() {
                for mime in action.types.iter().filter(|t| !t.ends_with('*')) {
                    assert!(
                        kinds::by_mime(mime).is_some(),
                        "recipes/{id}: {mime} is not known"
                    );
                }
            }
            described += 1;
        }
        assert!(described > 5, "found the recipes");
    }

    #[test]
    fn any_program_has_tools() {
        let text = r#"
name = "Weather"
exec = "weather"
[tools.forecast]
description = "The weather at a place"
args = ["--report", "--place={place}"]
parameters = { place = "The town" }
"#;
        let app = App::parse("weather", text).unwrap();
        let values: BTreeMap<String, String> = [("place".into(), "Wiesloch".into())].into();
        assert_eq!(
            app.tool_arguments("forecast", &values),
            Ok(vec!["--report".into(), "--place=Wiesloch".into()])
        );
        assert!(app.tool_arguments("forecast", &BTreeMap::new()).is_err());
        assert!(app.tool_arguments("radar", &values).is_err());
        let shows = |show: &str| {
            App::parse(
                "weather",
                &format!(
                    "name = \"W\"\nexec = \"w\"\nwindow = true\n\
                     [actions.place]\ndescription = \"P\"\nargs = [\"{{place}}\"]\n\
                     parameters = {{ place = \"P\" }}\n\
                     [tools.forecast]\ndescription = \"F\"\nargs = [\"{{place}}\"]\n\
                     parameters = {{ place = \"P\" }}\nshow = \"{show}\"\n"
                ),
            )
        };
        assert_eq!(
            shows("place").unwrap().tools["forecast"].show.as_deref(),
            Some("place")
        );
        assert!(shows("radar").is_err());
        assert!(
            App::parse(
                "x",
                "name = \"X\"\nexec = \"x\"\n[tools.Bad]\ndescription = \"A\""
            )
            .is_err()
        );
    }

    #[test]
    fn requests_survive_the_line() {
        use desktop::Request;
        let request = Request {
            id: "files".into(),
            action: Some("search".into()),
            values: [
                ("text".to_string(), "a\tb\nc\\d=e".to_string()),
                ("folder".to_string(), "/home".to_string()),
            ]
            .into(),
        };
        let line = request.encode();
        assert!(!line.contains('\n'));
        assert_eq!(Request::decode(&line), Ok(request));
        assert_eq!(
            Request::decode("open terminal"),
            Ok(Request {
                id: "terminal".into(),
                ..Request::default()
            })
        );
        assert!(Request::decode("close terminal").is_err());
        assert!(Request::decode("open files\tsearch\ttext").is_err());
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
    fn a_menu_finds_programs_as_they_are_typed() {
        let mut files = app("files", "Files", &["folders", "file manager"]);
        files.description = "Browse folders and files".into();
        let mut shell = app("jsh", "Shell", &["commands"]);
        shell.window = false;
        shell.terminal = true;
        let mut grep = app("grep", "Grep", &[]);
        grep.window = false;
        let apps = [
            app("vulkan-tools", "Vulkan Cube", &["vkcube", "gpu"]),
            app("assistant", "Assistant", &["chat", "ai"]),
            app("terminal", "Terminal", &["shell", "console"]),
            files,
            shell,
            grep,
        ];
        let names = |query: &str| -> Vec<String> {
            search(&apps, query)
                .iter()
                .map(|a| a.name.clone())
                .collect()
        };
        // Everything the desktop opens, by name; not command-line tools.
        assert_eq!(
            names(""),
            ["Assistant", "Files", "Shell", "Terminal", "Vulkan Cube"]
        );
        assert_eq!(names("  "), names(""));
        // One letter: the starts of words only (vulkan-tools).
        assert_eq!(names("t"), ["Terminal", "Vulkan Cube"]);
        assert_eq!(names("TER"), ["Terminal"]);
        assert_eq!(names("ista"), ["Assistant"]);
        // A word of the name, a keyword, the id.
        assert_eq!(names("cube"), ["Vulkan Cube"]);
        assert_eq!(names("vkc"), ["Vulkan Cube"]);
        assert_eq!(names("jsh"), ["Shell"]);
        // The name first, then a keyword.
        assert_eq!(names("sh"), ["Shell", "Terminal"]);
        // In the description only.
        assert_eq!(names("browse"), ["Files"]);
        // Every word must fit.
        assert_eq!(names("vulkan gpu"), ["Vulkan Cube"]);
        assert!(names("vulkan chat").is_empty());
        assert!(names("grep").is_empty());
        assert!(names("paint").is_empty());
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

    fn opener(id: &str, name: &str, files: &[&str]) -> App {
        App::parse(
            id,
            &format!(
                "name = {name:?}\nexec = {id:?}\nwindow = true\n\
                 [actions.open]\ndescription = \"Opens one\"\n\
                 args = [\"--depth={{depth}}\", \"--\", \"{{file}}\"]\n\
                 parameters = {{ file = \"The file\", depth = \"How deep\" }}\n\
                 optional = [\"depth\"]\nfiles = {files:?}\n"
            ),
        )
        .unwrap()
    }

    #[test]
    fn programs_open_files_by_their_endings() {
        let apps = vec![
            opener("archives", "Archives", &["zip", "tar.gz", "gz"]),
            opener("unzip", "Unzip", &["zip"]),
            opener("gunzip", "Gunzip", &["gz"]),
        ];
        let names = |path: &str| -> Vec<&str> {
            openers(&apps, Path::new(path))
                .iter()
                .map(|o| o.app.id.as_str())
                .collect()
        };
        // Ties by name; the longer ending first; case does not matter.
        assert_eq!(names("/a/Photos.ZIP"), ["archives", "unzip"]);
        assert_eq!(names("/a/b.tar.gz"), ["archives", "gunzip"]);
        assert_eq!(names("/a/b.gz"), ["archives", "gunzip"]);
        // Only whole endings, after a dot, with a name before.
        assert!(names("/a/notazip").is_empty());
        assert!(names("/a/.zip").is_empty());
        assert!(names("/a/b.txt").is_empty());
        // The path goes in the parameter that is not optional.
        let request =
            openers(&apps, Path::new("/home/a b.zip"))[0].request(Path::new("/home/a b.zip"));
        assert_eq!(request.action.as_deref(), Some("open"));
        assert_eq!(
            request.values,
            [("file".to_string(), "/home/a b.zip".to_string())].into()
        );
        assert_eq!(
            apps[0].arguments("open", &request.values).unwrap(),
            ["--", "/home/a b.zip"]
        );
        // A program for any file comes after those for the file's kind,
        // and opens files of no kind too.
        let mut apps = apps;
        apps.push(opener("editor", "Editor", &["*"]));
        let names = |path: &str| -> Vec<&str> {
            openers(&apps, Path::new(path))
                .iter()
                .map(|o| o.app.id.as_str())
                .collect()
        };
        assert_eq!(names("/a/b.zip"), ["archives", "unzip", "editor"]);
        assert_eq!(names("/a/notes"), ["editor"]);
        assert_eq!(names("/a/.profile"), ["editor"]);
    }

    fn typed(id: &str, name: &str, types: &[&str]) -> App {
        App::parse(
            id,
            &format!(
                "name = {name:?}\nexec = {id:?}\nwindow = true\n\
                 [actions.open]\ndescription = \"Opens one\"\n\
                 args = [\"--\", \"{{file}}\"]\n\
                 parameters = {{ file = \"The file\" }}\ntypes = {types:?}\n"
            ),
        )
        .unwrap()
    }

    #[test]
    fn programs_open_files_by_their_kinds() {
        let apps = vec![
            typed("images", "Images", &["image/png", "image/jpeg"]),
            typed("paint", "Paint", &["image/*"]),
            typed("archives", "Archives", &["application/zip"]),
            typed("editor", "Editor", &["text/*", "*"]),
            opener("words", "Words", &["docx"]),
        ];
        let names = |name: &str, bytes: &[u8]| -> Vec<&str> {
            let kind = kinds::detect(name, bytes);
            openers_of(&apps, Path::new(name), kind)
                .iter()
                .map(|o| o.app.id.as_str())
                .collect()
        };
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
        // Its very kind first, the family's next, anything last; by the
        // content, whatever the name says.
        assert_eq!(names("a.png", png), ["images", "paint", "editor"]);
        assert_eq!(names("a.dat", png), ["images", "paint", "editor"]);
        assert_eq!(names("a", png), ["images", "paint", "editor"]);
        // A kind of a zip: the program for its ending, then for zips.
        assert_eq!(
            names("a.docx", b"PK\x03\x04"),
            ["words", "archives", "editor"]
        );
        assert_eq!(names("a.json", b"{}"), ["editor"]);
        assert_eq!(names("a.png", b"not a picture"), ["editor"]);
        // A file that is not there is its name's kind.
        let kind = kinds::of(Path::new("/nowhere/a.png"));
        assert_eq!(kind.mime, "image/png");
        assert_eq!(
            openers(&apps, Path::new("/nowhere/a.png"))[0].app.id,
            "images"
        );
    }

    #[test]
    fn opening_files_is_declared_properly() {
        let parse = |action: &str| {
            App::parse(
                "x",
                &format!("name = \"X\"\nexec = \"x\"\nwindow = true\n[actions.open]\n{action}"),
            )
        };
        let base = "description = \"Opens\"\nargs = [\"{a}\", \"{b}\"]\n";
        // Two parameters it needs: which takes the file?
        assert!(
            parse(&format!(
                "{base}parameters = {{ a = \"A\", b = \"B\" }}\nfiles = [\"zip\"]"
            ))
            .is_err()
        );
        assert!(
            parse(&format!(
                "{base}parameters = {{ a = \"A\", b = \"B\" }}\noptional = [\"b\"]\nfiles = [\"zip\"]"
            ))
            .is_ok()
        );
        for bad in ["\".zip\"", "\"ZIP\"", "\"tar..gz\"", "\"\"", "\"z p\""] {
            assert!(
                parse(&format!(
                    "{base}parameters = {{ a = \"A\", b = \"B\" }}\noptional = [\"b\"]\nfiles = [{bad}]"
                ))
                .is_err(),
                "{bad}"
            );
        }
        for bad in ["\"image\"", "\"Image/png\"", "\"*/png\"", "\"\""] {
            assert!(
                parse(&format!(
                    "{base}parameters = {{ a = \"A\", b = \"B\" }}\noptional = [\"b\"]\ntypes = [{bad}]"
                ))
                .is_err(),
                "{bad}"
            );
        }
        assert!(
            parse(&format!(
                "{base}parameters = {{ a = \"A\", b = \"B\" }}\ntypes = [\"image/*\"]"
            ))
            .is_err()
        );
        // Tools answer; they open no files.
        let tool = App::parse(
            "x",
            "name = \"X\"\nexec = \"x\"\n[tools.t]\ndescription = \"T\"\nargs = [\"{a}\"]\n\
             parameters = { a = \"A\" }\nfiles = [\"zip\"]\n",
        );
        assert!(tool.is_err());
    }
}
