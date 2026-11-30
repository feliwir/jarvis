//! jarvisd, the AI daemon.
//!
//! Keeps a local language model loaded, watches the kernel's audit stream,
//! and answers questions about the system over IPC (protocol in
//! `jarvis_proto::assistant`). Each answer starts from a system prompt
//! made of fixed instructions and the facts the context sources report
//! right then: what runs, what the kernel recorded, storage, time and
//! memory. The sources are separate on purpose: each is to become a skill
//! service of its own.
//!
//! What it may do is what it holds: the audit stream (to read), its
//! endpoint, and the files of an ordinary process. It changes nothing on
//! the system. Data policy: observations stay in memory; nothing is
//! written or sent anywhere.
//!
//! Started by init with an endpoint to serve on (slot `SLOT_SERVE`) and
//! the audit stream (`SLOT_AUDIT`).

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use jarvis_native::{AuditKind, SLOT_AUDIT, SLOT_SERVE};
use jarvis_proto::assistant;
use llm::{Model, Sampling};

/// Where the fixed instructions can be replaced without rebuilding.
const INSTRUCTIONS_FILE: &str = "/mnt/data/jarvis/instructions.txt";
const INSTRUCTIONS: &str = "You are Jarvis, the assistant built into the Jarvis operating \
system. Jarvis is a capability-based microkernel system: programs can only reach what they \
were given capabilities for, and the kernel records every security-relevant operation in \
an audit stream that you can read. Answer briefly and only from the facts below; if they \
do not say, say that you do not know.";
/// Audit events kept for the context.
const RECENT: usize = 64;

/// What the audit stream showed since the daemon started.
#[derive(Default)]
struct Observations {
    counts: [u64; 8],
    recent: VecDeque<jarvis_native::AuditEvent>,
    /// Events lost because the stream overflowed before they were read.
    lost: u64,
    last_seq: Option<u64>,
}

/// Reads the audit stream for good, keeping counts and the latest events.
fn watch_audit(stream: jarvis_native::CapId, observations: Arc<Mutex<Observations>>) {
    loop {
        let Ok(event) = jarvis_native::audit_read(stream, true) else {
            return;
        };
        let mut seen = observations.lock().unwrap();
        if let Some(last) = seen.last_seq {
            seen.lost += event.seq.saturating_sub(last + 1);
        }
        seen.last_seq = Some(event.seq);
        seen.counts[event.kind as usize] += 1;
        if seen.recent.len() == RECENT {
            seen.recent.pop_front();
        }
        seen.recent.push_back(event);
    }
}

// ---- context sources ----

fn time_and_memory(out: &mut String) {
    let info = jarvis_native::system_info();
    let uptime = info.ticks / info.tick_hz.max(1) as u64;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rest) = (now / 86_400, now % 86_400);
    let (year, month, day) = civil_from_days(days as i64);
    let _ = writeln!(
        out,
        "- It is {year:04}-{month:02}-{day:02} {:02}:{:02} UTC. The system has been up for {} minutes.",
        rest / 3600,
        rest % 3600 / 60,
        uptime / 60
    );
    let _ = writeln!(
        out,
        "- Free memory: {} MiB.",
        info.free_frames * 4096 / (1024 * 1024)
    );
}

fn processes(out: &mut String) {
    match jarvis_native::processes() {
        Ok(list) => {
            let running: Vec<String> = list
                .iter()
                .filter(|p| !p.ended)
                .map(|p| format!("{} (process {})", p.name, p.pid))
                .collect();
            let _ = writeln!(
                out,
                "- {} programs are running: {}.",
                running.len(),
                running.join(", ")
            );
        }
        Err(_) => out.push_str("- The list of programs is not available.\n"),
    }
}

fn audit(out: &mut String, observations: &Mutex<Observations>) {
    let seen = observations.lock().unwrap();
    let count = |kind: AuditKind| seen.counts[kind as usize];
    let _ = writeln!(
        out,
        "- Since the assistant started, the kernel recorded {} program starts, {} exits, \
         {} programs stopped for faults, and {} refused operations.",
        count(AuditKind::TaskSpawn),
        count(AuditKind::TaskExit),
        count(AuditKind::TaskFault),
        count(AuditKind::CapDenied)
    );
    if seen.lost > 0 {
        let _ = writeln!(out, "- {} audit events were missed.", seen.lost);
    }
}

fn storage(out: &mut String) {
    let mounted: Vec<String> = std::fs::read_dir("/mnt")
        .map(|dir| {
            dir.filter_map(|entry| entry.ok())
                .map(|entry| format!("/mnt/{}", entry.file_name().to_string_lossy()))
                .collect()
        })
        .unwrap_or_default();
    if mounted.is_empty() {
        out.push_str("- No disks are mounted.\n");
    } else {
        let _ = writeln!(out, "- Disks are mounted at {}.", mounted.join(", "));
    }
}

/// Gregorian date of a day count since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The facts every answer starts from.
fn context(observations: &Mutex<Observations>) -> String {
    let mut facts = String::new();
    time_and_memory(&mut facts);
    processes(&mut facts);
    audit(&mut facts, observations);
    storage(&mut facts);
    facts
}

fn instructions() -> String {
    std::fs::read_to_string(INSTRUCTIONS_FILE).unwrap_or_else(|_| INSTRUCTIONS.to_string())
}

fn main() {
    let (Some(endpoint), Some(stream)) = (
        jarvis_native::slot(SLOT_SERVE),
        jarvis_native::slot(SLOT_AUDIT),
    ) else {
        eprintln!("jarvisd: started without an endpoint or the audit stream");
        std::process::exit(1);
    };
    let observations = Arc::new(Mutex::new(Observations::default()));
    let watched = observations.clone();
    std::thread::spawn(move || watch_audit(stream, watched));

    let mut model = match Model::load(llm::DEFAULT_MODEL, llm::DEFAULT_TOKENIZER) {
        Ok(model) => model,
        Err(message) => {
            eprintln!("jarvisd: {message}");
            std::process::exit(1);
        }
    };
    let sampling = Sampling {
        max_tokens: 160,
        ..Sampling::default()
    };

    let mut request = jarvis_native::receive(endpoint);
    loop {
        let message = match request {
            Ok(message) => message,
            Err(_) => {
                request = jarvis_native::receive(endpoint);
                continue;
            }
        };
        if message.closed {
            request = jarvis_native::receive(endpoint);
            continue;
        }
        let facts = context(&observations);
        let (status, answer) = match message.words[0] {
            assistant::STATUS => (assistant::OK, facts),
            assistant::ASK => match String::from_utf8(message.data) {
                Ok(question) if !question.trim().is_empty() => {
                    let system = format!(
                        "{}\n\nFacts about the system right now:\n{facts}",
                        instructions()
                    );
                    let mut answer = String::new();
                    match model.chat(&system, question.trim(), &sampling, |text| {
                        answer.push_str(text)
                    }) {
                        Ok(_) => (assistant::OK, answer),
                        Err(error) => (assistant::FAILED, error),
                    }
                }
                _ => (assistant::BAD_REQUEST, String::new()),
            },
            _ => (assistant::BAD_REQUEST, String::new()),
        };
        // An answer longer than a message is cut at a character boundary.
        let mut length = answer.len().min(jarvis_native::MESSAGE_DATA_MAX);
        while !answer.is_char_boundary(length) {
            length -= 1;
        }
        request =
            jarvis_native::reply_receive(endpoint, [status, 0, 0, 0], &answer.as_bytes()[..length]);
    }
}
