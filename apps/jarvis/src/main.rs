//! jarvis: talk to the AI daemon.
//!
//! - `jarvis QUESTION`  asks, in this shell's conversation
//! - `jarvis --new`     forgets this shell's conversation
//! - `jarvis --status`  shows the model, the tools and what it observed
//! - `jarvis`           asks line by line until the end of input
//!
//! A conversation belongs to the shell `jarvis` runs in (its parent
//! process), so follow-up questions from the same shell continue it. The
//! tools the assistant used are listed before its answer. It reaches the
//! daemon through the capability it inherited (slot `SLOT_ASSISTANT`);
//! programs started without one cannot ask.

use std::io::{BufRead, IsTerminal, Write};

use jarvis_native::SLOT_ASSISTANT;
use jarvis_proto::assistant;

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

fn main() {
    let Some(daemon) = jarvis_native::slot(SLOT_ASSISTANT) else {
        eprintln!(
            "jarvis: no assistant is available to this program. init starts it only \
             when its model is on the data disk (/mnt/data/models); on the host, \
             tools/fetch-model.sh fetches it and the next cargo run-x86 copies it onto the disk."
        );
        std::process::exit(1);
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("--status") => call(daemon, assistant::STATUS, ""),
        Some("--new") => call(daemon, assistant::RESET, "")
            .map(|_| (String::new(), "Starting a new conversation.".into())),
        Some(_) => {
            note_loading(daemon);
            call(daemon, assistant::ASK, &args.join(" "))
        }
        None => {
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
                        match call(daemon, assistant::ASK, line.trim()) {
                            Ok((trace, answer)) => show(&trace, &answer),
                            Err(message) => eprintln!("jarvis: {message}"),
                        }
                    }
                }
            }
            std::process::exit(0)
        }
    };
    match result {
        Ok((trace, answer)) => show(&trace, &answer),
        Err(message) => {
            eprintln!("jarvis: {message}");
            std::process::exit(1);
        }
    }
}
