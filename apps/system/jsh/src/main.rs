//! jsh, the Jarvis shell: a small POSIX-flavoured command language.
//!
//! - Commands and arguments, with `'single'` and `"double"` quotes and `\`
//!   escapes; `$NAME`, `${NAME}` and `$?` expand outside single quotes.
//! - Pipelines (`a | b`), lists (`a; b`, `a && b`, `a || b`) and comments.
//! - Redirections: `< file`, `> file`, `>> file`, `2> file`, `2>&1`.
//! - `NAME=value` before a command sets it for that command; alone, for
//!   the shell.
//! - Built-ins: `cd`, `pwd`, `exit`, `export`, `unset`, `echo`, `help`.
//!
//! Usage: `jsh` (interactive on a terminal, otherwise reads commands from
//! standard input), `jsh -c 'commands'`, or `jsh script [arguments]`.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, Write};
use std::process::{Child, Command, Stdio};

mod cli;

/// One word of a command line, before and after expansion.
#[derive(Debug, Clone, PartialEq)]
enum Token {
    Word(String),
    Pipe,
    And,
    Or,
    Semicolon,
    /// `<`, `>`, `>>`, with the file descriptor they apply to.
    Redirect(Redirect),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Redirect {
    Input,
    Output(u8),
    Append(u8),
    /// `2>&1`.
    ErrorToOutput,
}

#[derive(Debug, Default)]
struct Simple {
    assignments: Vec<(String, String)>,
    words: Vec<String>,
    input: Option<String>,
    output: Option<(String, bool)>,
    error: Option<(String, bool)>,
    error_to_output: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Joiner {
    Always,
    IfSucceeded,
    IfFailed,
}

struct Shell {
    /// Variables of the shell; exported ones also go to commands.
    variables: BTreeMap<String, String>,
    exported: std::collections::BTreeSet<String>,
    status: i32,
    positional: Vec<String>,
    /// Interactive on a terminal: each pipeline runs in a process group
    /// of its own, in the terminal's foreground, so Ctrl-C ends it and
    /// not the shell.
    job_control: bool,
}

#[derive(Debug)]
struct SyntaxError(String);

/// Splits a line at `;`, `&&` and `||` outside quotes, without expanding
/// anything: each part is expanded only when it runs, so it sees what the
/// parts before it did (`$?`, assignments).
fn split_list(line: &str) -> Result<Vec<(Joiner, String)>, SyntaxError> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut joiner = Joiner::Always;
    let mut chars = line.chars().peekable();
    let mut quote: Option<char> = None;
    let mut at_word_start = true;
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            current.push(c);
            if c == q {
                quote = None;
            } else if c == '\\'
                && q == '"'
                && let Some(next) = chars.next()
            {
                current.push(next);
            }
            continue;
        }
        let next = chars.peek().copied();
        let separator = match (c, next) {
            (';', _) => Some(Joiner::Always),
            ('&', Some('&')) => Some(Joiner::IfSucceeded),
            ('|', Some('|')) => Some(Joiner::IfFailed),
            _ => None,
        };
        if let Some(following) = separator {
            if c != ';' {
                chars.next();
            }
            if current.trim().is_empty() {
                return Err(SyntaxError("missing command".into()));
            }
            parts.push((joiner, std::mem::take(&mut current)));
            joiner = following;
            at_word_start = true;
            continue;
        }
        match c {
            '#' if at_word_start => break,
            '\'' | '"' => quote = Some(c),
            '\\' => {
                current.push(c);
                if let Some(next) = chars.next() {
                    current.push(next);
                }
                at_word_start = false;
                continue;
            }
            _ => {}
        }
        at_word_start = c == ' ' || c == '\t';
        current.push(c);
    }
    if quote.is_some() {
        return Err(SyntaxError("unterminated quote".into()));
    }
    if current.trim().is_empty() {
        if joiner != Joiner::Always {
            return Err(SyntaxError("missing command".into()));
        }
    } else {
        parts.push((joiner, current));
    }
    Ok(parts)
}

/// Splits a line into tokens, expanding variables as it goes.
fn tokenize(line: &str, shell: &Shell) -> Result<Vec<Token>, SyntaxError> {
    let mut tokens = Vec::new();
    let mut chars = line.chars().peekable();
    let mut word = String::new();
    let mut in_word = false;
    let flush = |word: &mut String, in_word: &mut bool, tokens: &mut Vec<Token>| {
        if *in_word {
            tokens.push(Token::Word(std::mem::take(word)));
            *in_word = false;
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '#' if !in_word => break,
            ' ' | '\t' => flush(&mut word, &mut in_word, &mut tokens),
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => word.push(c),
                        None => return Err(SyntaxError("unterminated '".into())),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c @ ('"' | '\\' | '$')) => word.push(c),
                            Some(c) => {
                                word.push('\\');
                                word.push(c);
                            }
                            None => return Err(SyntaxError("unterminated \"".into())),
                        },
                        Some('$') => word.push_str(&expand(&mut chars, shell)),
                        Some(c) => word.push(c),
                        None => return Err(SyntaxError("unterminated \"".into())),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(c) = chars.next() {
                    word.push(c);
                }
            }
            '$' => {
                in_word = true;
                word.push_str(&expand(&mut chars, shell));
            }
            '|' | '&' | ';' | '<' | '>' => {
                // `2>` and `2>&1` belong to a redirection, not the word.
                let fd = if c == '>' && in_word && word == "2" {
                    word.clear();
                    in_word = false;
                    2
                } else {
                    flush(&mut word, &mut in_word, &mut tokens);
                    1
                };
                let token = match (c, chars.peek()) {
                    ('|', Some('|')) => {
                        chars.next();
                        Token::Or
                    }
                    ('|', _) => Token::Pipe,
                    ('&', Some('&')) => {
                        chars.next();
                        Token::And
                    }
                    ('&', _) => {
                        return Err(SyntaxError("background jobs are not supported".into()));
                    }
                    (';', _) => Token::Semicolon,
                    ('<', _) => Token::Redirect(Redirect::Input),
                    ('>', Some('>')) => {
                        chars.next();
                        Token::Redirect(Redirect::Append(fd))
                    }
                    ('>', Some('&')) if fd == 2 => {
                        chars.next();
                        match chars.next() {
                            Some('1') => Token::Redirect(Redirect::ErrorToOutput),
                            _ => return Err(SyntaxError("only 2>&1 is supported".into())),
                        }
                    }
                    _ => Token::Redirect(Redirect::Output(fd)),
                };
                tokens.push(token);
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    flush(&mut word, &mut in_word, &mut tokens);
    Ok(tokens)
}

/// The value of the variable after a `$`.
fn expand(chars: &mut std::iter::Peekable<std::str::Chars>, shell: &Shell) -> String {
    let mut name = String::new();
    match chars.peek() {
        Some('?') => {
            chars.next();
            return shell.status.to_string();
        }
        Some('#') => {
            chars.next();
            return shell.positional.len().saturating_sub(1).to_string();
        }
        Some(c) if c.is_ascii_digit() => {
            let index = chars.next().unwrap().to_digit(10).unwrap() as usize;
            return shell.positional.get(index).cloned().unwrap_or_default();
        }
        Some('{') => {
            chars.next();
            for c in chars.by_ref() {
                if c == '}' {
                    break;
                }
                name.push(c);
            }
        }
        _ => {
            while let Some(&c) = chars.peek() {
                if c.is_ascii_alphanumeric() || c == '_' {
                    name.push(c);
                    chars.next();
                } else {
                    break;
                }
            }
        }
    }
    if name.is_empty() {
        return "$".into();
    }
    shell.variables.get(&name).cloned().unwrap_or_default()
}

/// Splits tokens into pipelines joined by `;`, `&&` and `||`.
fn parse(tokens: Vec<Token>) -> Result<Vec<(Joiner, Vec<Simple>)>, SyntaxError> {
    let mut list = Vec::new();
    let mut pipeline = Vec::new();
    let mut simple = Simple::default();
    let mut joiner = Joiner::Always;
    let mut tokens = tokens.into_iter().peekable();
    let finish_simple =
        |simple: &mut Simple, pipeline: &mut Vec<Simple>| -> Result<(), SyntaxError> {
            let done = std::mem::take(simple);
            if done.words.is_empty() && done.assignments.is_empty() {
                return Err(SyntaxError("missing command".into()));
            }
            pipeline.push(done);
            Ok(())
        };
    while let Some(token) = tokens.next() {
        match token {
            Token::Word(word) => {
                let assignment = simple.words.is_empty()
                    && word.split_once('=').is_some_and(|(name, _)| is_name(name));
                if assignment {
                    let (name, value) = word.split_once('=').unwrap();
                    simple.assignments.push((name.into(), value.into()));
                } else {
                    simple.words.push(word);
                }
            }
            Token::Redirect(redirect) => {
                if redirect == Redirect::ErrorToOutput {
                    simple.error_to_output = true;
                    continue;
                }
                let Some(Token::Word(target)) = tokens.next() else {
                    return Err(SyntaxError("redirection without a file".into()));
                };
                match redirect {
                    Redirect::Input => simple.input = Some(target),
                    Redirect::Output(1) => simple.output = Some((target, false)),
                    Redirect::Append(1) => simple.output = Some((target, true)),
                    Redirect::Output(_) => simple.error = Some((target, false)),
                    Redirect::Append(_) => simple.error = Some((target, true)),
                    Redirect::ErrorToOutput => unreachable!(),
                }
            }
            Token::Pipe => finish_simple(&mut simple, &mut pipeline)?,
            Token::And | Token::Or | Token::Semicolon => {
                finish_simple(&mut simple, &mut pipeline)?;
                list.push((joiner, std::mem::take(&mut pipeline)));
                joiner = match token {
                    Token::And => Joiner::IfSucceeded,
                    Token::Or => Joiner::IfFailed,
                    _ => Joiner::Always,
                };
                if tokens.peek().is_none() && joiner == Joiner::Always {
                    return Ok(list);
                }
            }
        }
    }
    if !simple.words.is_empty() || !simple.assignments.is_empty() {
        finish_simple(&mut simple, &mut pipeline)?;
    } else if !pipeline.is_empty() || joiner != Joiner::Always {
        return Err(SyntaxError("missing command".into()));
    }
    if !pipeline.is_empty() {
        list.push((joiner, pipeline));
    }
    Ok(list)
}

fn is_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Shell {
    fn new(positional: Vec<String>) -> Self {
        let mut shell = Shell {
            variables: BTreeMap::new(),
            exported: Default::default(),
            status: 0,
            positional,
            job_control: false,
        };
        for (name, value) in std::env::vars() {
            shell.exported.insert(name.clone());
            shell.variables.insert(name, value);
        }
        shell
            .variables
            .entry("PATH".into())
            .or_insert_with(|| "/bin".into());
        shell.exported.insert("PATH".into());
        shell
    }

    /// Runs one line; returns false if the shell should stop.
    fn run_line(&mut self, line: &str) -> bool {
        let parts = match split_list(line) {
            Ok(parts) => parts,
            Err(SyntaxError(message)) => {
                eprintln!("jsh: {message}");
                self.status = 2;
                return true;
            }
        };
        for (joiner, text) in parts {
            let run = match joiner {
                Joiner::Always => true,
                Joiner::IfSucceeded => self.status == 0,
                Joiner::IfFailed => self.status != 0,
            };
            if !run {
                continue;
            }
            let pipeline = match tokenize(&text, self).and_then(parse) {
                Ok(mut list) if list.len() == 1 => list.pop().unwrap().1,
                Ok(list) if list.is_empty() => continue,
                Ok(_) => unreachable!("lists were split off already"),
                Err(SyntaxError(message)) => {
                    eprintln!("jsh: {message}");
                    self.status = 2;
                    return true;
                }
            };
            match self.run_pipeline(pipeline) {
                Some(status) => self.status = status,
                None => return false,
            }
        }
        true
    }

    /// Runs a pipeline and returns its status, or `None` for `exit`.
    fn run_pipeline(&mut self, pipeline: Vec<Simple>) -> Option<i32> {
        if pipeline.len() == 1 {
            let simple = &pipeline[0];
            if simple.words.is_empty() {
                for (name, value) in &simple.assignments {
                    self.variables.insert(name.clone(), value.clone());
                }
                return Some(0);
            }
            if let Some(status) = self.builtin(simple) {
                return status;
            }
        }
        let count = pipeline.len();
        let mut children: Vec<Child> = Vec::new();
        let mut previous: Option<std::process::ChildStdout> = None;
        let mut status = 0;
        for (index, simple) in pipeline.into_iter().enumerate() {
            let last = index + 1 == count;
            match self.spawn(&simple, previous.take(), last) {
                Ok(mut child) => {
                    previous = child.stdout.take();
                    children.push(child);
                }
                Err(message) => {
                    // Reported where the command's errors would have gone.
                    match &simple.error {
                        Some((path, append)) => {
                            if let Ok(mut file) = OpenOptions::new()
                                .write(true)
                                .create(true)
                                .append(*append)
                                .truncate(!append)
                                .open(path)
                            {
                                let _ = writeln!(file, "jsh: {message}");
                            }
                        }
                        None => eprintln!("jsh: {message}"),
                    }
                    status = 127;
                    previous = None;
                }
            }
        }
        drop(previous);
        if self.job_control
            && let Some(first) = children.first()
        {
            let group = first.id();
            for child in &children {
                job::join(child.id(), group);
            }
            job::foreground(group);
        }
        let mut last_status = status;
        for mut child in children {
            last_status = match child.wait() {
                Ok(exit) => exit.code().unwrap_or_else(|| {
                    use std::os::unix::process::ExitStatusExt;
                    128 + exit.signal().unwrap_or(0)
                }),
                Err(_) => 1,
            };
        }
        if self.job_control {
            // Back at the prompt: Ctrl-C ends nothing.
            job::foreground(0);
        }
        Some(last_status)
    }

    fn spawn(
        &self,
        simple: &Simple,
        input: Option<std::process::ChildStdout>,
        last: bool,
    ) -> Result<Child, String> {
        let mut command = Command::new(&simple.words[0]);
        command.args(&simple.words[1..]);
        command.env_clear();
        for name in &self.exported {
            if let Some(value) = self.variables.get(name) {
                command.env(name, value);
            }
        }
        for (name, value) in &simple.assignments {
            command.env(name, value);
        }
        if let Some(path) = &simple.input {
            let file = File::open(path).map_err(|e| format!("{path}: {e}"))?;
            command.stdin(file);
        } else if let Some(input) = input {
            command.stdin(input);
        }
        let open = |path: &str, append: bool| {
            OpenOptions::new()
                .write(true)
                .create(true)
                .append(append)
                .truncate(!append)
                .open(path)
                .map_err(|e| format!("{path}: {e}"))
        };
        if let Some((path, append)) = &simple.output {
            let file = open(path, *append)?;
            if simple.error_to_output {
                command.stderr(file.try_clone().map_err(|e| e.to_string())?);
            }
            command.stdout(file);
        } else if !last {
            command.stdout(Stdio::piped());
        }
        if let Some((path, append)) = &simple.error {
            command.stderr(open(path, *append)?);
        }
        command.spawn().map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => format!("{}: command not found", simple.words[0]),
            _ => format!("{}: {e}", simple.words[0]),
        })
    }

    /// Runs a built-in; `Some(None)` means exit, `None` that it is not one.
    fn builtin(&mut self, simple: &Simple) -> Option<Option<i32>> {
        let args = &simple.words[1..];
        let mut out: Box<dyn Write> = match &simple.output {
            Some((path, append)) => match OpenOptions::new()
                .write(true)
                .create(true)
                .append(*append)
                .truncate(!append)
                .open(path)
            {
                Ok(file) => Box::new(file),
                Err(e) => {
                    eprintln!("jsh: {path}: {e}");
                    return Some(Some(1));
                }
            },
            None => Box::new(io::stdout()),
        };
        let status = match simple.words[0].as_str() {
            "exit" => {
                if let Some(code) = args.first().and_then(|c| c.parse().ok()) {
                    self.status = code;
                }
                return Some(None);
            }
            "cd" => {
                let target = args
                    .first()
                    .cloned()
                    .or_else(|| self.variables.get("HOME").cloned())
                    .unwrap_or_else(|| "/".into());
                match std::env::set_current_dir(&target) {
                    Ok(()) => {
                        if let Ok(dir) = std::env::current_dir() {
                            self.variables
                                .insert("PWD".into(), dir.to_string_lossy().into_owned());
                        }
                        0
                    }
                    Err(e) => {
                        eprintln!("jsh: cd: {target}: {e}");
                        1
                    }
                }
            }
            "pwd" => match std::env::current_dir() {
                Ok(dir) => {
                    let _ = writeln!(out, "{}", dir.display());
                    0
                }
                Err(e) => {
                    eprintln!("jsh: pwd: {e}");
                    1
                }
            },
            "echo" => {
                let (newline, words) = match args.first().map(String::as_str) {
                    Some("-n") => (false, &args[1..]),
                    _ => (true, args),
                };
                let _ = write!(out, "{}", words.join(" "));
                if newline {
                    let _ = writeln!(out);
                }
                0
            }
            "export" => {
                for arg in args {
                    match arg.split_once('=') {
                        Some((name, value)) if is_name(name) => {
                            self.variables.insert(name.into(), value.into());
                            self.exported.insert(name.into());
                        }
                        _ if is_name(arg) => {
                            self.exported.insert(arg.clone());
                        }
                        _ => eprintln!("jsh: export: {arg}: not a name"),
                    }
                }
                0
            }
            "unset" => {
                for arg in args {
                    self.variables.remove(arg);
                    self.exported.remove(arg);
                }
                0
            }
            "help" => {
                let _ = writeln!(
                    out,
                    "jsh: built-ins cd, pwd, exit, export, unset, echo, help.\n\
                     Programs are found in $PATH. Pipelines with |, lists with ; && ||,\n\
                     redirections < > >> 2> 2>&1, variables $NAME and $?."
                );
                0
            }
            _ => return None,
        };
        let _ = out.flush();
        Some(Some(status))
    }
}

fn is_terminal() -> bool {
    use std::io::IsTerminal;
    io::stdin().is_terminal()
}

unsafe extern "C" {
    fn geteuid() -> u32;
}

/// Process groups and the terminal's foreground, for job control.
///
/// On Jarvis a signal from another process always ends its target, so
/// the shell must never be in the group Ctrl-C ends: the pipeline gets a
/// group of its own, and at the prompt the terminal has none. Elsewhere
/// the shell leaves job control alone (it would have to handle SIGTTOU
/// and the like).
mod job {
    #[cfg(target_os = "redox")]
    unsafe extern "C" {
        fn setpgid(pid: i32, group: i32) -> i32;
        fn tcsetpgrp(fd: i32, group: i32) -> i32;
    }

    /// Moves the child `pid` into process group `group` (its own when the
    /// two are the same). It may have ended already; that is fine.
    pub fn join(pid: u32, group: u32) {
        #[cfg(target_os = "redox")]
        // SAFETY: plain calls; a child that ended makes them fail.
        unsafe {
            setpgid(pid as i32, group as i32);
        }
        #[cfg(not(target_os = "redox"))]
        let _ = (pid, group);
    }

    /// Makes `group` the terminal's foreground (0: none).
    pub fn foreground(group: u32) {
        #[cfg(target_os = "redox")]
        // SAFETY: a plain call on standard input.
        unsafe {
            tcsetpgrp(0, group as i32);
        }
        #[cfg(not(target_os = "redox"))]
        let _ = group;
    }
}

fn main() {
    use clap::Parser;
    let cli = cli::Cli::parse();
    if let Some(commands) = cli.commands {
        let mut positional = vec!["jsh".to_string()];
        positional.extend(cli.args);
        let mut shell = Shell::new(positional);
        for line in commands.lines() {
            if !shell.run_line(line) {
                break;
            }
        }
        std::process::exit(shell.status);
    }
    let script = match cli.args.first() {
        Some(path) => match std::fs::read_to_string(path) {
            Ok(text) => Some((text, cli.args.clone())),
            Err(e) => {
                eprintln!("jsh: {path}: {e}");
                std::process::exit(127);
            }
        },
        None => None,
    };
    if let Some((text, positional)) = script {
        let mut shell = Shell::new(positional);
        for line in text.lines() {
            if !shell.run_line(line) {
                break;
            }
        }
        std::process::exit(shell.status);
    }

    let interactive = is_terminal();
    let mut shell = Shell::new(vec!["jsh".into()]);
    if interactive {
        shell.job_control = true;
        // Whoever started the shell may have made it the foreground.
        job::foreground(0);
    }
    let stdin = io::stdin();
    let mut line = String::new();
    loop {
        if interactive {
            let directory = std::env::current_dir()
                .map(|d| d.display().to_string())
                .unwrap_or_default();
            // As on Unix: `#` for root, `$` for everyone else.
            // SAFETY: no arguments.
            let sign = if unsafe { geteuid() } == 0 { '#' } else { '$' };
            print!("{directory} {sign} ");
            let _ = io::stdout().flush();
        }
        line.clear();
        match stdin.lock().read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if !shell.run_line(line.trim_end_matches('\n')) {
            break;
        }
    }
    if interactive {
        println!();
    }
    std::process::exit(shell.status);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell() -> Shell {
        let mut shell = Shell::new(vec!["jsh".into(), "one".into()]);
        shell.variables.insert("NAME".into(), "world".into());
        shell.status = 3;
        shell
    }

    fn words(line: &str) -> Vec<Token> {
        tokenize(line, &shell()).unwrap()
    }

    fn word(text: &str) -> Token {
        Token::Word(text.into())
    }

    #[test]
    fn quoting_and_expansion() {
        assert_eq!(
            words(r#"echo 'a $NAME' "b $NAME" c\ d $? ${NAME}x $1 # gone"#),
            [
                word("echo"),
                word("a $NAME"),
                word("b world"),
                word("c d"),
                word("3"),
                word("worldx"),
                word("one"),
            ]
        );
        assert_eq!(words("a''"), [word("a")]);
        assert_eq!(words("x=''"), [word("x=")]);
    }

    #[test]
    fn operators_and_redirections() {
        assert_eq!(
            words("a|b&&c||d;e<f>g 2>h 2>&1 >>i"),
            [
                word("a"),
                Token::Pipe,
                word("b"),
                Token::And,
                word("c"),
                Token::Or,
                word("d"),
                Token::Semicolon,
                word("e"),
                Token::Redirect(Redirect::Input),
                word("f"),
                Token::Redirect(Redirect::Output(1)),
                word("g"),
                Token::Redirect(Redirect::Output(2)),
                word("h"),
                Token::Redirect(Redirect::ErrorToOutput),
                Token::Redirect(Redirect::Append(1)),
                word("i"),
            ]
        );
    }

    #[test]
    fn lists_split_outside_quotes() {
        let parts = split_list("a 'x;y' && b \"p||q\" || c; d # e; f").unwrap();
        let texts: Vec<_> = parts.iter().map(|(j, t)| (*j, t.trim())).collect();
        assert_eq!(
            texts,
            [
                (Joiner::Always, "a 'x;y'"),
                (Joiner::IfSucceeded, "b \"p||q\""),
                (Joiner::IfFailed, "c"),
                (Joiner::Always, "d"),
            ]
        );
        assert!(split_list("a && ").is_err());
        assert!(split_list("; a").is_err());
        assert_eq!(split_list("a | b").unwrap().len(), 1);
    }

    #[test]
    fn parsing() {
        let list = parse(words("A=1 cmd x > out | wc && next; last")).unwrap();
        assert_eq!(list.len(), 3);
        let (joiner, pipeline) = &list[0];
        assert_eq!(*joiner, Joiner::Always);
        assert_eq!(pipeline.len(), 2);
        assert_eq!(pipeline[0].assignments, [("A".into(), "1".into())]);
        assert_eq!(pipeline[0].words, ["cmd", "x"]);
        assert_eq!(pipeline[0].output, Some(("out".into(), false)));
        assert_eq!(list[1].0, Joiner::IfSucceeded);
        assert_eq!(list[2].0, Joiner::Always);
        assert!(parse(words("a |")).is_err());
        assert!(parse(words("| a")).is_err());
        assert!(parse(words("a > ")).is_err());
        assert!(parse(words("a;")).is_ok());
        assert!(tokenize("echo 'open", &shell()).is_err());
    }
}
