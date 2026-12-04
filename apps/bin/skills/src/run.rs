//! Running a program for a tool: with a time limit, its output gathered
//! up to a limit, nothing to read from.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// What a program did.
pub struct Ran {
    /// The exit code; `None` if it was stopped at the time limit or by a
    /// signal.
    pub code: Option<i32>,
    pub stdout: String,
    /// The same, as the program wrote it (not necessarily UTF-8).
    pub stdout_bytes: Vec<u8>,
    pub stderr: String,
    pub timed_out: bool,
}

/// Runs `command`, stopping it after `limit`; keeps at most `most` bytes
/// of each output.
pub fn run(command: &mut Command, limit: Duration, most: usize) -> Result<Ran, String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start {:?}: {e}", command.get_program()))?;
    let gather = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            if let Some(mut pipe) = pipe {
                let mut chunk = [0u8; 4096];
                // Read to the end, so the program is never stuck writing.
                while let Ok(n) = pipe.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    let room = most.saturating_sub(kept.len());
                    kept.extend_from_slice(&chunk[..n.min(room)]);
                }
            }
            kept
        })
    };
    let stdout = gather(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let stderr = gather(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() >= limit => {
                timed_out = true;
                let _ = child.kill();
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("waiting for the program: {e}")),
        }
    };
    let stdout_bytes = stdout.join().unwrap_or_default();
    Ok(Ran {
        code: status.and_then(|s| s.code()).filter(|_| !timed_out),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stdout_bytes,
        stderr: String::from_utf8_lossy(&stderr.join().unwrap_or_default()).into_owned(),
        timed_out,
    })
}

/// Splits a command line into words: spaces separate them, single and
/// double quotes keep spaces in, a backslash escapes the next character.
/// No variables, globs, pipes or redirections: no shell.
pub fn words(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') | (None, '\\') => {
                word.push(chars.next().ok_or("a backslash at the end")?);
                in_word = true;
            }
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                in_word = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            (None, c) => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if quote.is_some() {
        return Err("a quote is not closed".into());
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::words;

    #[test]
    fn command_lines_are_split_into_words() {
        assert_eq!(
            words("curl -sS https://x/").unwrap(),
            ["curl", "-sS", "https://x/"]
        );
        assert_eq!(
            words("echo 'a b' \"c d\" e\\ f").unwrap(),
            ["echo", "a b", "c d", "e f"]
        );
        assert_eq!(words("printf ''").unwrap(), ["printf", ""]);
        assert!(words("echo 'open").is_err());
    }
}
