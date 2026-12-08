//! jarvisd, the AI daemon.
//!
//! Keeps a local language model loaded and answers questions over IPC
//! (protocol in `jarvis_proto::assistant`), remembering each conversation
//! until it is reset. What the model knows about the system it learns by
//! calling tools: those of the skills init registered (separate processes,
//! protocol in `jarvis_proto::skill`) and one of its own, a summary of the
//! kernel's audit stream, which it follows in a thread of its own.
//!
//! What it may do is what it and its skills hold. Data policy for now:
//! conversations and observations stay in memory; nothing is written or
//! sent anywhere.
//!
//! Started by init with an endpoint to serve on (slot `SLOT_SERVE`) and
//! the audit stream (`SLOT_AUDIT`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use jarvis_native::{AuditKind, CapId, SLOT_AUDIT, SLOT_SERVE};
use jarvis_proto::{assistant, skill};
use llm::{Conversation, Model, Sampling};
use serde_json::{Value, json};

/// Where the fixed instructions can be replaced without rebuilding.
const INSTRUCTIONS_FILE: &str = "/mnt/data/jarvis/instructions.txt";
const INSTRUCTIONS: &str = "You are Jarvis, the assistant built into the Jarvis operating \
system. Jarvis is a capability-based microkernel system: programs can only reach what they \
were given capabilities for, and the kernel records every security-relevant operation in an \
audit stream. You run on the user's computer, and your tools work on it: they see its files \
and programs, find the installed programs, open them in windows on the desktop (a terminal \
too: open_program(\"Terminal\")), open programs showing something for the user through their \
actions (find_programs lists them: a folder or a file search in Files, a calculation in \
Calculator, a timer in Clock), run command-line programs, read their manual pages, and fetch pages from the internet. \
Installed programs also answer through tools named after them; use them rather than \
guessing or the web: weather_forecast for the weather anywhere, calculator_calculate for any \
arithmetic, clock_time for the date and time, clock_timer to start a timer, files_search to \
find files by name, archives_contents for what an archive holds, processes_running for the \
running programs. To \
fetch or look at a web page or URL, call fetch_url. When the user asks about files, programs, the \
weather or the web, asks you to open, start or run a program, or how a program is used, call a tool rather \
than saying you cannot: you do have internet access through your tools. Never say you \
cannot do something, or that an option does not exist, without having tried the fitting tool \
first (read_manual for options). If the user names a tool or says you are wrong, call the tool. \
Trust what a tool returns over what you said earlier. Never guess what a tool would say. Read a program's \
manual before running it with options you are unsure of. Programs you run can read files and \
use the network but not change files. Answer briefly. If neither the tools nor the conversation tell you, say that you do not know.";
/// Most tokens of one tool's answer the model sees.
const TOOL_TOKENS: usize = 1000;
/// Tool calls in one answer, at most.
const MAX_ROUNDS: usize = 4;
/// A conversation longer than this, in tokens, starts over.
const MAX_CONVERSATION: usize = 6000;
/// Audit events kept.
const RECENT: usize = 64;

/// What the audit stream showed since the daemon started.
#[derive(Default)]
struct Observations {
    counts: [u64; AuditKind::COUNT],
    recent: VecDeque<jarvis_native::AuditEvent>,
    /// Events lost because the stream overflowed before they were read.
    lost: u64,
    last_seq: Option<u64>,
}

/// Reads the audit stream for good, keeping counts and the latest events.
fn watch_audit(stream: CapId, observations: Arc<Mutex<Observations>>) {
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

fn audit_summary(observations: &Mutex<Observations>) -> String {
    let seen = observations.lock().unwrap();
    let count = |kind: AuditKind| seen.counts[kind as usize];
    let mut text = format!(
        "Since the assistant started, the kernel recorded {} program starts, {} exits, \
         {} programs stopped for faults, {} refused operations, and {} times a program \
         made code to run (a dynamic linker or a compiler).",
        count(AuditKind::TaskSpawn),
        count(AuditKind::TaskExit),
        count(AuditKind::TaskFault),
        count(AuditKind::CapDenied),
        count(AuditKind::CodeMade)
    );
    if seen.lost > 0 {
        text.push_str(&format!(" {} events were missed.", seen.lost));
    }
    text
}

/// A registered skill: its endpoint and the names of its tools.
struct Skill {
    endpoint: CapId,
    tools: Vec<String>,
}

struct Daemon {
    /// Loaded in a thread of its own, so the daemon serves (registers
    /// skills, reports its status) from the start; questions wait for it.
    model: Option<Result<Model, String>>,
    loading: Option<std::thread::JoinHandle<Loaded>>,
    /// The instructions with the current tools, for the loading thread to
    /// process ahead of the first question.
    prompt: Arc<Mutex<String>>,
    sampling: Sampling,
    observations: Arc<Mutex<Observations>>,
    skills: Vec<Skill>,
    /// Tool descriptions in the format the model was trained on.
    tool_schemas: Vec<Value>,
    /// The programs tools show with the answer, by tool (see
    /// `assistant::SHOWS_PROGRAMS`).
    shows: HashMap<String, String>,
    /// The tools that change something: called only with the user's
    /// consent, unless it was given for good (`always`, until the daemon
    /// ends).
    changing: HashSet<String>,
    always: HashSet<String>,
    /// Turns waiting for the user's consent, by conversation.
    pending: HashMap<u64, Turn>,
    /// The instructions already processed, to start conversations from,
    /// and the text they were made from; made again when the tools change.
    base: Option<(String, Conversation)>,
    conversations: HashMap<u64, Conversation>,
    /// Where the time of the last answer went, for `--status`.
    last_timing: String,
    /// The model's file, or why there is none.
    model_file: String,
}

/// What the loading thread hands over: the model, and the instructions
/// already processed, if it knew them.
type Loaded = Result<(Model, Option<(String, Conversation)>), String>;

/// Loads the model, then processes the instructions (several seconds), so
/// the first question does not wait for that.
fn load(files: Result<(String, String), String>, prompt: &Mutex<String>) -> Loaded {
    let model = files
        .and_then(|(model, tokenizer)| Model::load(&model, &tokenizer))
        .inspect_err(|message| {
            eprintln!("jarvisd: {message}");
        })?;
    let prompt = prompt.lock().unwrap().clone();
    let base = (!prompt.is_empty())
        .then(|| model.start(&prompt).ok().map(|base| (prompt, base)))
        .flatten();
    Ok((model, base))
}

/// The current time, for the model, which has no clock of its own.
fn now() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (year, month, day) = civil_from_days((seconds / 86_400) as i64);
    let rest = seconds % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        rest / 3600,
        rest % 3600 / 60
    )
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

/// The tool calls in a reply: `<tool_call>{json}</tool_call>`, as Qwen2.5
/// writes them.
fn tool_calls(reply: &str) -> Vec<Value> {
    let mut calls = Vec::new();
    let mut rest = reply;
    while let Some(start) = rest.find("<tool_call>") {
        let after = &rest[start + "<tool_call>".len()..];
        let Some(end) = after.find("</tool_call>") else {
            break;
        };
        if let Ok(call) = serde_json::from_str::<Value>(after[..end].trim()) {
            calls.push(call);
        }
        rest = &after[end + "</tool_call>".len()..];
    }
    calls
}

/// A question's turn: its calls, replies and what they gave, kept while
/// a call waits for the user's consent (see `assistant::WAITING`).
struct Turn {
    id: u64,
    flags: u64,
    conversation: Conversation,
    trace: String,
    timing: String,
    started: std::time::Instant,
    /// Replies so far.
    round: usize,
    /// The last reply's tool calls, the next to make, and the answers of
    /// those made.
    calls: Vec<Value>,
    next: usize,
    results: String,
    /// The user's answer about the next call, given.
    decided: Option<u64>,
}

/// How a turn ended.
enum Outcome {
    Answered {
        trace: String,
        answer: String,
    },
    /// A call (a trace line) waits for the user's consent.
    Waiting(String),
}

/// Passes on a reply's text while the model writes it, without its tool
/// calls: text from a `<tool_call>` on is held back, and so is a `<` that
/// may start one, until it is clear that it does not.
struct Stream<'a> {
    /// Passes bytes on; says whether the asker still reads.
    out: &'a mut dyn FnMut(&[u8]) -> bool,
    /// The reply so far, and how much of it was passed on.
    round: String,
    sent: usize,
    /// A tool call began: nothing more of this reply is passed on.
    stopped: bool,
    /// The asker stopped reading: the answer ends.
    closed: bool,
}

const TOOL_CALL: &str = "<tool_call>";

impl Stream<'_> {
    /// Takes more of the reply; says whether to go on.
    fn text(&mut self, piece: &str) -> bool {
        self.round.push_str(piece);
        if self.stopped {
            return !self.closed;
        }
        let end = match self.round.find(TOOL_CALL) {
            Some(start) => {
                self.stopped = true;
                start
            }
            None => match self.round.rfind('<') {
                Some(start) if TOOL_CALL.starts_with(&self.round[start..]) => start,
                _ => self.round.len(),
            },
        };
        self.send_to(end);
        !self.closed
    }

    fn send(&mut self, bytes: &[u8]) {
        if !self.closed && !(self.out)(bytes) {
            self.closed = true;
        }
    }

    /// Passes on the reply up to `end`, leaving out leading white space.
    fn send_to(&mut self, end: usize) {
        let leading = self.round.len() - self.round.trim_start().len();
        let start = self.sent.max(leading);
        if start < end {
            let bytes = self.round.as_bytes()[start..end].to_vec();
            self.send(&bytes);
            self.sent = end;
        }
    }

    /// The reply is complete. Without tool calls it is the answer, and
    /// whatever was held back goes out; with them, a line ends what was
    /// passed on.
    fn end_round(&mut self, calls: bool) {
        if !calls {
            let end = self.round.trim_end().len();
            self.send_to(end);
        } else if self.sent > 0 {
            self.send(b"\n");
        }
        self.round.clear();
        self.sent = 0;
        self.stopped = false;
    }

    fn trace(&mut self, line: &str) {
        let mut bytes = vec![assistant::TRACE_MARK];
        bytes.extend_from_slice(line.as_bytes());
        self.send(&bytes);
    }
}

impl Daemon {
    fn instructions() -> String {
        std::fs::read_to_string(INSTRUCTIONS_FILE).unwrap_or_else(|_| INSTRUCTIONS.to_string())
    }

    /// The instructions with the tools, in Qwen2.5's tool-calling format.
    fn system_prompt(&self) -> String {
        let tools: Vec<String> = self.tool_schemas.iter().map(Value::to_string).collect();
        format!(
            "{}\n\n# Tools\n\nYou may call one or more functions to assist with the user query.\n\n\
             You are provided with function signatures within <tools></tools> XML tags:\n\
             <tools>\n{}\n</tools>\n\n\
             For each function call, return a json object with function name and arguments \
             within <tool_call></tool_call> XML tags:\n<tool_call>\n\
             {{\"name\": <function-name>, \"arguments\": <args-json-object>}}\n</tool_call>",
            Self::instructions(),
            tools.join("\n")
        )
    }

    fn register(&mut self, endpoint: CapId) -> Result<usize, String> {
        // The description comes in parts, each as much as fits a message.
        let mut description = Vec::new();
        loop {
            let reply = jarvis_native::call_endpoint(
                endpoint,
                [skill::DESCRIBE, description.len() as u64, 0, 0],
                &[],
            )
            .map_err(|e| format!("{e:?}"))?;
            if reply.words[0] != skill::OK {
                return Err(String::from_utf8_lossy(&reply.data).into_owned());
            }
            description.extend_from_slice(&reply.data);
            if reply.data.len() < jarvis_native::MESSAGE_DATA_MAX {
                break;
            }
        }
        let tools: Vec<Value> =
            serde_json::from_slice(&description).map_err(|e| format!("not JSON: {e}"))?;
        let mut names = Vec::new();
        for mut tool in tools {
            let Some(name) = tool["name"].as_str().map(str::to_string) else {
                continue;
            };
            // Not for the model: what a window shows after the tool.
            if let Some(program) = tool
                .as_object_mut()
                .and_then(|fields| fields.remove("shows"))
                .and_then(|shows| shows.as_str().map(str::to_string))
            {
                self.shows.insert(name.clone(), program);
            }
            // Changing, unless it says it does not.
            let changes = tool
                .as_object_mut()
                .and_then(|fields| fields.remove("changes"));
            if changes != Some(Value::Bool(false)) {
                self.changing.insert(name.clone());
            }
            names.push(name);
            self.tool_schemas
                .push(json!({"type": "function", "function": tool}));
        }
        let count = names.len();
        self.skills.push(Skill {
            endpoint,
            tools: names,
        });
        // Conversations so far know only the old tools.
        *self.prompt.lock().unwrap() = self.system_prompt();
        self.conversations.clear();
        Ok(count)
    }

    /// Runs one tool call; returns the result for the model.
    /// Calls a tool: what it answered, or why it failed (both for the
    /// model to read).
    fn invoke(&self, call: &Value) -> Result<String, String> {
        let name = call["name"].as_str().unwrap_or("");
        if name == "kernel_audit_summary" {
            return Ok(audit_summary(&self.observations));
        }
        let Some(skill) = self
            .skills
            .iter()
            .find(|skill| skill.tools.iter().any(|tool| tool == name))
        else {
            return Err(format!("There is no tool named {name}."));
        };
        let request = call.to_string();
        match jarvis_native::call_endpoint(
            skill.endpoint,
            [skill::INVOKE, 0, 0, 0],
            request.as_bytes(),
        ) {
            Ok(reply) if reply.words[0] == skill::OK => {
                Ok(String::from_utf8_lossy(&reply.data).into_owned())
            }
            Ok(reply) => Err(String::from_utf8_lossy(&reply.data).into_owned()),
            Err(error) => Err(format!("The skill did not answer ({error:?}).")),
        }
    }

    fn conversation(&mut self, id: u64) -> Result<Conversation, String> {
        if let Some(conversation) = self.conversations.remove(&id)
            && conversation.len() < MAX_CONVERSATION
        {
            return Ok(conversation);
        }
        let prompt = self.system_prompt();
        if self
            .base
            .as_ref()
            .is_none_or(|(made_from, _)| *made_from != prompt)
        {
            let base = self.loaded().start(&prompt)?;
            self.base = Some((prompt, base));
        }
        Ok(self.base.as_ref().expect("made above").1.clone())
    }

    /// Answers a question in conversation `id`: the trace of tool calls
    /// and the answer, or a call that waits for the user's consent. Both
    /// also go to `out` as they are made, in the form of a streamed answer
    /// (see `assistant::ASK`); `out` says whether the asker still reads.
    fn ask(
        &mut self,
        id: u64,
        question: &str,
        flags: u64,
        out: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<Outcome, String> {
        self.model()?;
        let started = std::time::Instant::now();
        // A question instead of a decision: what waited is not done.
        let mut conversation = match self.pending.remove(&id) {
            Some(turn) => self.leave(turn)?,
            None => self.conversation(id)?,
        };
        let timing = format!(
            "conversation ready in {:.2} s",
            started.elapsed().as_secs_f64()
        );
        self.loaded().add(
            &mut conversation,
            "user",
            &format!("{question}\n\n(It is now {}.)", now()),
        )?;
        let turn = Turn {
            id,
            flags,
            conversation,
            trace: String::new(),
            timing,
            started,
            round: 0,
            calls: Vec::new(),
            next: 0,
            results: String::new(),
            decided: None,
        };
        self.run(turn, out)
    }

    /// Goes on with the turn of conversation `id` that waits, now that the
    /// user has answered `choice` (see `assistant::DECIDE`).
    fn decide(
        &mut self,
        id: u64,
        choice: u64,
        out: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<Outcome, String> {
        self.model()?;
        let mut turn = self
            .pending
            .remove(&id)
            .ok_or("Nothing waits for an answer.")?;
        turn.decided = Some(choice);
        self.run(turn, out)
    }

    /// Ends a turn that waited and was not answered: the calls left are
    /// not made. Returns its conversation, to go on with.
    fn leave(&mut self, mut turn: Turn) -> Result<Conversation, String> {
        for _ in turn.next..turn.calls.len() {
            turn.results.push_str(
                "<tool_response>\nNot done: the user asked something else instead of \
                 consenting.\n</tool_response>\n",
            );
        }
        self.loaded()
            .add(&mut turn.conversation, "user", turn.results.trim_end())?;
        Ok(turn.conversation)
    }

    /// Whether calling `name` needs the user's consent first.
    fn asks_first(&self, name: &str) -> bool {
        self.changing.contains(name) && !self.always.contains(name)
    }

    /// Makes a turn's calls and replies until it answers, waits for the
    /// user's consent, or is stopped (the asker no longer reads).
    fn run(
        &mut self,
        mut turn: Turn,
        out: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<Outcome, String> {
        let mut stream = Stream {
            out,
            round: String::new(),
            sent: 0,
            stopped: false,
            closed: false,
        };
        let answer = loop {
            // The calls of the last reply not made yet.
            let tools_started = std::time::Instant::now();
            while turn.next < turn.calls.len() {
                let call = turn.calls[turn.next].clone();
                let name = call["name"].as_str().unwrap_or("?").to_string();
                let line = format!(
                    "{name} {}",
                    call.get("arguments")
                        .map(Value::to_string)
                        .unwrap_or_default()
                );
                let invoked = match (self.asks_first(&name), turn.decided.take()) {
                    (false, _) => {
                        stream.trace(&format!("{line}\n"));
                        turn.trace.push_str(&format!("{line}\n"));
                        self.invoke(&call)
                    }
                    (true, None) if turn.flags & assistant::ASKS_FIRST != 0 => {
                        self.pending.insert(turn.id, turn);
                        return Ok(Outcome::Waiting(line));
                    }
                    (true, None) => {
                        stream.trace(&format!("{line}\n"));
                        turn.trace.push_str(&format!("{line}\n"));
                        Err(format!(
                            "Not done: {name} changes something, and only the assistant's \
                             window can ask the user to consent. Tell the user what you would \
                             do, and that they can ask for it there."
                        ))
                    }
                    // Not made, so not in the trace: the window shows the
                    // answer the user gave.
                    (true, Some(assistant::DONT)) => {
                        turn.next += 1;
                        turn.results.push_str(
                            "<tool_response>\nNot done: the user chose not to. Do not try \
                             again unless they ask.\n</tool_response>\n",
                        );
                        continue;
                    }
                    (true, Some(choice)) => {
                        if choice == assistant::ALWAYS {
                            self.always.insert(name.clone());
                        }
                        stream.trace(&format!("{line}\n"));
                        turn.trace.push_str(&format!("{line}\n"));
                        self.invoke(&call)
                    }
                };
                turn.next += 1;
                if let Err(why) = &invoked {
                    // Nothing it would have shown is shown.
                    let why = why.lines().next().unwrap_or("");
                    stream.trace(&format!("{}{why}\n", assistant::FAILED_MARK));
                }
                let failed = invoked.is_err();
                // A long answer (a web page, a big file) would crowd out the
                // conversation: each is cut to a budget of tokens.
                let mut answer = self
                    .loaded()
                    .truncate_to_tokens(&invoked.unwrap_or_else(|why| why), TOOL_TOKENS);
                // The window shows the program itself with the answer: the
                // result stays in the conversation, for questions that
                // follow, but the answer need not tell it all again.
                // Asked from elsewhere (a terminal), nothing is shown, and
                // nothing the program would do there (a timer) happens.
                if let Some(program) = self.shows.get(&name).filter(|_| !failed) {
                    answer.push_str(&if turn.flags & assistant::SHOWS_PROGRAMS != 0 {
                        format!(
                            "\n\n(The user sees this in the {program} program, shown live \
                             with your answer, where it runs. Do not repeat what it shows: \
                             answer in one or two short sentences with only what was asked, \
                             and point to {program} for the rest.)"
                        )
                    } else {
                        format!(
                            "\n\n(The {program} program is not shown or run here: the user \
                             asked from a terminal. Answer from this text; open_program can \
                             open {program} if the user wants it.)"
                        )
                    });
                }
                turn.results
                    .push_str(&format!("<tool_response>\n{answer}\n</tool_response>\n"));
            }
            if !turn.calls.is_empty() {
                turn.timing.push_str(&format!(
                    "; tools in {:.2} s",
                    tools_started.elapsed().as_secs_f64()
                ));
                let results = std::mem::take(&mut turn.results);
                self.loaded()
                    .add(&mut turn.conversation, "user", results.trim_end())?;
                turn.calls.clear();
                turn.next = 0;
            }
            let (reply, report) =
                self.loaded()
                    .reply_while(&mut turn.conversation, &self.sampling, |piece| {
                        stream.text(piece)
                    })?;
            turn.timing.push_str(&format!(
                "; round {}: {} new tokens read in {:.2} s, {} written in {:.2} s",
                turn.round + 1,
                report.prompt_tokens,
                report.prompt_time.as_secs_f64(),
                report.tokens,
                (report.time - report.prompt_time).as_secs_f64()
            ));
            // Stopped, it ends here, with what it said.
            let last = turn.round == MAX_ROUNDS || stream.closed;
            turn.round += 1;
            let calls = if last { Vec::new() } else { tool_calls(&reply) };
            stream.end_round(!calls.is_empty());
            if calls.is_empty() {
                break reply;
            }
            turn.calls = calls;
        };
        turn.timing.push_str(&format!(
            "; {:.2} s in all{}",
            turn.started.elapsed().as_secs_f64(),
            if stream.closed { ", stopped" } else { "" }
        ));
        self.last_timing = turn.timing;
        self.conversations.insert(turn.id, turn.conversation);
        // A reply stopped in a tool call answers up to it.
        let answer = answer.split(TOOL_CALL).next().unwrap_or("").trim();
        Ok(Outcome::Answered {
            trace: turn.trace,
            answer: answer.to_string(),
        })
    }

    /// The model, waiting for it to finish loading the first time.
    fn model(&mut self) -> Result<&Model, String> {
        if let Some(loading) = self.loading.take() {
            let loaded = loading
                .join()
                .unwrap_or_else(|_| Err("loading the model failed".into()));
            self.model = Some(loaded.map(|(model, base)| {
                self.base = base;
                model
            }));
        }
        match self.model.as_ref() {
            Some(Ok(model)) => Ok(model),
            Some(Err(error)) => Err(error.clone()),
            None => Err("no model".into()),
        }
    }

    /// The model, once [`Self::model`] has found it loaded.
    fn loaded(&self) -> &Model {
        match &self.model {
            Some(Ok(model)) => model,
            _ => unreachable!("used only after the model loaded"),
        }
    }

    fn status(&mut self) -> String {
        if self
            .loading
            .as_ref()
            .is_some_and(|loading| loading.is_finished())
        {
            let _ = self.model();
        }
        let state = match &self.model {
            Some(Ok(model)) => format!(
                " (on the {}, loaded in {:.1} s)",
                model.backend(),
                model.load_time.as_secs_f64()
            ),
            Some(Err(_)) => " (failed to load)".to_string(),
            None => " (loading)".to_string(),
        };
        let mut text = format!(
            "Model: {}{state}\nConversations remembered: {}\n{}\nTools:\n- kernel_audit_summary (built in)\n",
            self.model_file,
            self.conversations.len(),
            audit_summary(&self.observations)
        );
        for (index, skill) in self.skills.iter().enumerate() {
            for tool in &skill.tools {
                text.push_str(&format!("- {tool} (skill {})\n", index + 1));
            }
        }
        if !self.last_timing.is_empty() {
            text.push_str(&format!("Last answer: {}\n", self.last_timing));
        }
        text
    }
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

    // `--model NAME` picks one of the known models; otherwise the first
    // on the data disk.
    let arguments: Vec<String> = std::env::args().collect();
    let name = arguments
        .iter()
        .position(|a| a == "--model")
        .and_then(|i| arguments.get(i + 1));
    let files = llm::Known::choose(llm::MODELS, name.map(String::as_str))
        .map(|known| known.paths(llm::MODELS));
    let model_file = match &files {
        Ok((model, _)) => model.clone(),
        Err(message) => message.clone(),
    };
    let prompt = Arc::new(Mutex::new(String::new()));
    let for_loading = prompt.clone();
    let loading = std::thread::spawn(move || load(files, &for_loading));
    let mut daemon = Daemon {
        model: None,
        loading: Some(loading),
        prompt,
        sampling: Sampling {
            max_tokens: 800,
            ..Sampling::default()
        },
        observations,
        skills: Vec::new(),
        shows: HashMap::new(),
        changing: HashSet::new(),
        always: HashSet::new(),
        pending: HashMap::new(),
        tool_schemas: vec![json!({"type": "function", "function": {
            "name": "kernel_audit_summary",
            "description": "Counts what the kernel recorded since the assistant started: \
                            program starts, exits, faults and refused operations.",
            "parameters": {"type": "object", "properties": {}}
        }})],
        base: None,
        conversations: HashMap::new(),
        last_timing: String::new(),
        model_file,
    };
    *daemon.prompt.lock().unwrap() = daemon.system_prompt();

    let mut request = jarvis_native::receive(endpoint);
    loop {
        let message = match request {
            Ok(message) if !message.closed => message,
            _ => {
                request = jarvis_native::receive(endpoint);
                continue;
            }
        };
        let [op, conversation, flags, _] = message.words;
        let mut trace_length = 0;
        let (status, reply) = match op {
            assistant::STATUS => (assistant::OK, daemon.status()),
            assistant::RESET => {
                daemon.conversations.remove(&conversation);
                daemon.pending.remove(&conversation);
                (assistant::OK, String::new())
            }
            assistant::REGISTER if message.badge == assistant::REGISTRY_BADGE => {
                match message
                    .cap
                    .ok_or("no skill endpoint".to_string())
                    .and_then(|cap| daemon.register(cap))
                {
                    Ok(count) => (assistant::OK, format!("{count} tools")),
                    Err(error) => (assistant::FAILED, error),
                }
            }
            assistant::REGISTER => (assistant::DENIED, String::new()),
            assistant::ASK | assistant::DECIDE => {
                let question = String::from_utf8(message.data).unwrap_or_default();
                if op == assistant::ASK && question.trim().is_empty() {
                    if let Some(file) = message.cap {
                        jarvis_native::cap_delete(file);
                    }
                    (assistant::BAD_REQUEST, String::new())
                } else {
                    // With a file to stream to, the answer also goes there
                    // as it is made; once the asker stops reading, no more,
                    // and the answer stops.
                    let mut open = message.cap.is_some();
                    let mut out = |bytes: &[u8]| {
                        if let Some(file) = message.cap.filter(|_| open) {
                            open = jarvis_native::write_file(file, bytes).is_ok();
                        }
                        open || message.cap.is_none()
                    };
                    let answered = if op == assistant::ASK {
                        daemon.ask(conversation, question.trim(), flags, &mut out)
                    } else {
                        daemon.decide(conversation, flags, &mut out)
                    };
                    if let Some(file) = message.cap {
                        jarvis_native::cap_delete(file);
                    }
                    match answered {
                        Ok(Outcome::Answered { trace, answer }) => {
                            trace_length = trace.len();
                            (assistant::OK, trace + &answer)
                        }
                        Ok(Outcome::Waiting(call)) => (assistant::WAITING, call),
                        Err(error) => (assistant::FAILED, error),
                    }
                }
            }
            _ => (assistant::BAD_REQUEST, String::new()),
        };
        // A reply longer than a message is cut at a character boundary.
        let mut length = reply.len().min(jarvis_native::MESSAGE_DATA_MAX);
        while !reply.is_char_boundary(length) {
            length -= 1;
        }
        request = jarvis_native::reply_receive(
            endpoint,
            [status, trace_length as u64, 0, 0],
            &reply.as_bytes()[..length],
        );
    }
}
