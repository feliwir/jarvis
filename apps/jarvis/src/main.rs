//! jarvis: talk to the AI daemon.
//!
//! - `jarvis QUESTION`  asks once and prints the answer
//! - `jarvis --status`  prints what the daemon knows about the system
//! - `jarvis`           asks line by line until the end of input
//!
//! It reaches the daemon through the capability it inherited (slot
//! `SLOT_ASSISTANT`); programs started without one cannot ask.

use std::io::{BufRead, IsTerminal, Write};

use jarvis_native::SLOT_ASSISTANT;
use jarvis_proto::assistant;

fn ask(daemon: jarvis_native::CapId, op: u64, text: &str) -> Result<String, String> {
    let reply = jarvis_native::call_endpoint(daemon, [op, 0, 0, 0], text.as_bytes())
        .map_err(|error| format!("the assistant is not answering ({error:?})"))?;
    let answer = String::from_utf8_lossy(&reply.data).into_owned();
    match reply.words[0] {
        assistant::OK => Ok(answer),
        assistant::BAD_REQUEST => Err("the assistant did not understand the request".into()),
        _ => Err(format!("the assistant failed: {answer}")),
    }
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
        Some("--status") => ask(daemon, assistant::STATUS, ""),
        Some(_) => ask(daemon, assistant::ASK, &args.join(" ")),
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
                    Ok(_) => match ask(daemon, assistant::ASK, line.trim()) {
                        Ok(answer) => println!("{}", answer.trim()),
                        Err(message) => eprintln!("jarvis: {message}"),
                    },
                }
            }
            std::process::exit(0)
        }
    };
    match result {
        Ok(answer) => println!("{}", answer.trim_end()),
        Err(message) => {
            eprintln!("jarvis: {message}");
            std::process::exit(1);
        }
    }
}
