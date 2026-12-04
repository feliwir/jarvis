//! jarvis: talk to the AI daemon.
//!
//! - `jarvis QUESTION`  asks, in this shell's conversation
//! - `jarvis --new`     forgets this shell's conversation
//! - `jarvis --status`  shows the model, the tools and what it observed
//! - `jarvis`           asks line by line until the end of input
//!
//! A conversation belongs to the shell `jarvis` runs in (its parent
//! process), so follow-up questions from the same shell continue it. The
//! tools the assistant used are listed, dimmed, as it calls them, and the
//! answer is printed as the model writes it. It reaches the
//! daemon through the capability it inherited (slot `SLOT_ASSISTANT`);
//! programs started without one cannot ask.

use std::io::{BufRead, IsTerminal, Write};

use clap::Parser;
use jarvis_native::SLOT_ASSISTANT;
use jarvis_proto::assistant;

mod cli;

fn call(daemon: jarvis_native::CapId, op: u64, text: &str) -> Result<(String, String), String> {
    let conversation = std::os::unix::process::parent_id() as u64;
    let reply = jarvis_native::call_endpoint(daemon, [op, conversation, 0, 0], text.as_bytes())
        .map_err(|error| format!("the assistant is not answering ({error:?})"))?;
    let split = (reply.words[1] as usize).min(reply.data.len());
    let trace = String::from_utf8_lossy(&reply.data[..split]).into_owned();
    let answer = String::from_utf8_lossy(&reply.data[split..]).into_owned();
    match reply.words[0] {
        assistant::OK => Ok((trace, answer)),
        assistant::BAD_REQUEST => Err("the assistant did not understand the request".into()),
        _ => Err(format!("the assistant failed: {answer}")),
    }
}

/// Says so if the daemon is still loading its model, as the first
/// question then waits for it.
fn note_loading(daemon: jarvis_native::CapId) {
    if let Ok((_, status)) = call(daemon, assistant::STATUS, "")
        && status
            .lines()
            .next()
            .is_some_and(|line| line.ends_with("(loading)"))
    {
        eprintln!("\x1b[2mjarvis: the model is still loading, one moment\x1b[0m");
    }
}

/// Prints the tools used, dimmed, then the answer.
fn show(trace: &str, answer: &str) {
    for line in trace.lines() {
        eprintln!("\x1b[2m· {line}\x1b[0m");
    }
    println!("{}", answer.trim_end());
}

/// Asks `question` and prints the answer while the daemon makes it: the
/// daemon writes it into a pipe while this thread's call waits in
/// another thread (see `assistant::ASK`).
fn ask_streaming(daemon: jarvis_native::CapId, question: &str) -> Result<(), String> {
    let mut ends = [0; 2];
    // SAFETY: `ends` has room for both descriptors.
    if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
        return call(daemon, assistant::ASK, question).map(|(trace, answer)| show(&trace, &answer));
    }
    let [reader, writer] = ends;
    let Some(file) = jarvis_native::fd_cap(writer) else {
        // SAFETY: both are ours.
        unsafe { libc::close(reader) };
        unsafe { libc::close(writer) };
        return call(daemon, assistant::ASK, question).map(|(trace, answer)| show(&trace, &answer));
    };
    let conversation = std::os::unix::process::parent_id() as u64;
    let question = question.to_owned();
    let asking = std::thread::spawn(move || {
        let reply = jarvis_native::call_endpoint_passing(
            daemon,
            [assistant::ASK, conversation, 0, 0],
            question.as_bytes(),
            file,
        );
        // The daemon let go of its copy; with this one gone too, the
        // reader sees the end.
        // SAFETY: the descriptor is this thread's to close now.
        unsafe { libc::close(writer) };
        reply
    });
    let mut printed = Printer::default();
    let mut chunk = [0u8; 512];
    loop {
        // SAFETY: reads into `chunk`.
        let n = unsafe { libc::read(reader, chunk.as_mut_ptr().cast(), chunk.len()) };
        if n <= 0 {
            break;
        }
        printed.take(&chunk[..n as usize]);
    }
    // SAFETY: ours.
    unsafe { libc::close(reader) };
    printed.finish();
    let reply = asking
        .join()
        .map_err(|_| "the question was lost".to_string())?
        .map_err(|error| format!("the assistant is not answering ({error:?})"))?;
    match reply.words[0] {
        assistant::OK => Ok(()),
        assistant::BAD_REQUEST => Err("the assistant did not understand the request".into()),
        _ => Err(format!(
            "the assistant failed: {}",
            String::from_utf8_lossy(&reply.data)
        )),
    }
}

/// Prints a streamed answer: tool lines dimmed on standard error, the
/// answer's text on standard output as it comes.
#[derive(Default)]
struct Printer {
    /// In a tool line, collected until its end.
    tool: Option<Vec<u8>>,
    /// Text of the answer printed, and whether it ended a line.
    text: bool,
    at_line_start: bool,
}

impl Printer {
    fn take(&mut self, bytes: &[u8]) {
        let mut out = std::io::stdout().lock();
        let mut text = Vec::new();
        for &byte in bytes {
            match &mut self.tool {
                Some(line) if byte == b'\n' => {
                    let _ = out.write_all(&text);
                    let _ = out.flush();
                    text.clear();
                    let line = String::from_utf8_lossy(line);
                    match line.strip_prefix(assistant::FAILED_MARK) {
                        Some(why) => eprintln!("\x1b[2m  failed: {why}\x1b[0m"),
                        None => eprintln!("\x1b[2m· {line}\x1b[0m"),
                    }
                    self.tool = None;
                }
                Some(line) => line.push(byte),
                None if byte == assistant::TRACE_MARK => self.tool = Some(Vec::new()),
                None => {
                    text.push(byte);
                    self.text = true;
                    self.at_line_start = byte == b'\n';
                }
            }
        }
        let _ = out.write_all(&text);
        let _ = out.flush();
    }

    /// Ends the answer's last line.
    fn finish(&mut self) {
        if self.text && !self.at_line_start {
            println!();
        }
    }
}

fn main() {
    let cli = cli::Cli::parse();
    let Some(daemon) = jarvis_native::slot(SLOT_ASSISTANT) else {
        eprintln!(
            "jarvis: no assistant is available to this program. init starts it only \
             when its model is on the data disk (/mnt/data/models); on the host, \
             tools/fetch-model.sh fetches it and the next cargo run-x86 copies it onto the disk."
        );
        std::process::exit(1);
    };
    let result = if cli.status {
        call(daemon, assistant::STATUS, "")
    } else if cli.new {
        call(daemon, assistant::RESET, "")
            .map(|_| (String::new(), "Starting a new conversation.".into()))
    } else if !cli.question.is_empty() {
        note_loading(daemon);
        if let Err(message) = ask_streaming(daemon, &cli.question.join(" ")) {
            eprintln!("jarvis: {message}");
            std::process::exit(1);
        }
        std::process::exit(0)
    } else {
        let interactive = std::io::stdin().is_terminal();
        let mut line = String::new();
        loop {
            if interactive {
                print!("jarvis> ");
                let _ = std::io::stdout().flush();
            }
            line.clear();
            match std::io::stdin().lock().read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) if line.trim().is_empty() => continue,
                Ok(_) => {
                    note_loading(daemon);
                    if let Err(message) = ask_streaming(daemon, line.trim()) {
                        eprintln!("jarvis: {message}");
                    }
                }
            }
        }
        std::process::exit(0)
    };
    match result {
        Ok((trace, answer)) => show(&trace, &answer),
        Err(message) => {
            eprintln!("jarvis: {message}");
            std::process::exit(1);
        }
    }
}
