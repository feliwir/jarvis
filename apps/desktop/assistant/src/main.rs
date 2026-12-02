//! The assistant in a window.
//!
//! A chat with Jarvis's AI daemon: the question goes to `jarvisd` the way
//! the `jarvis` command sends it (streamed through a pipe, see
//! `jarvis_proto::assistant::ASK`), and the answer appears as it is
//! written, with the tools the assistant called shown above it.
//!
//! The call waits until the answer is complete, so it runs in a thread of
//! its own and hands what arrives to the window through a channel, which
//! the window looks at on every tick.


appinfo::app! {
    name: "Assistant",
    description: "Ask Jarvis questions in a window and watch the answer being written",
    keywords: "jarvis, chat, ai, ask, help, questions",
    window: true,
}

use std::sync::mpsc;

use gfx::TextStyle;
use gfx::palette::*;
use ui::*;

/// What a turn of the conversation is.
enum Turn {
    Question(String),
    Answer {
        tools: Vec<String>,
        text: String,
        done: bool,
    },
    Problem(String),
}

/// What the asking thread reports.
enum Arrived {
    Tool(String),
    Text(String),
    Done,
    #[cfg_attr(not(target_os = "redox"), allow(dead_code))]
    Failed(String),
}

#[derive(Clone, Debug)]
enum Message {
    Edit(String),
    Send,
    New,
}

struct Assistant {
    draft: String,
    turns: Vec<Turn>,
    arriving: Option<mpsc::Receiver<Arrived>>,
}

impl App for Assistant {
    type Message = Message;

    fn title(&self) -> String {
        "Assistant".into()
    }

    fn update(&mut self, message: Message) {
        match message {
            Message::Edit(text) => self.draft = text,
            Message::Send => {
                let question = self.draft.trim().to_string();
                if question.is_empty() || self.arriving.is_some() {
                    return;
                }
                self.draft.clear();
                self.turns.push(Turn::Question(question.clone()));
                self.turns.push(Turn::Answer {
                    tools: Vec::new(),
                    text: String::new(),
                    done: false,
                });
                let (sender, receiver) = mpsc::channel();
                std::thread::spawn(move || ask(&question, &sender));
                self.arriving = Some(receiver);
            }
            Message::New => {
                if self.arriving.is_none() {
                    forget();
                    self.turns.clear();
                }
            }
        }
    }

    fn tick(&mut self) -> bool {
        let Some(receiver) = &self.arriving else {
            return false;
        };
        let mut changed = false;
        while let Ok(arrived) = receiver.try_recv() {
            changed = true;
            let last = self.turns.last_mut();
            match (arrived, last) {
                (Arrived::Tool(line), Some(Turn::Answer { tools, .. })) => tools.push(line),
                (Arrived::Text(more), Some(Turn::Answer { text, .. })) => text.push_str(&more),
                (Arrived::Done, Some(Turn::Answer { done, .. })) => {
                    *done = true;
                    self.arriving = None;
                    break;
                }
                (Arrived::Failed(problem), _) => {
                    if matches!(self.turns.last(), Some(Turn::Answer { text, .. }) if text.is_empty())
                    {
                        self.turns.pop();
                    }
                    self.turns.push(Turn::Problem(problem));
                    self.arriving = None;
                    break;
                }
                _ => {}
            }
        }
        changed
    }

    fn view(&self) -> Element<Message> {
        let mut items: Vec<Element<Message>> = self.turns.iter().map(turn).collect();
        if items.is_empty() {
            items.push(
                column(
                    SPACE_2,
                    vec![
                        text_line("Ask Jarvis", TextStyle::sans(HEADLINE).semibold(), TEXT),
                        label(
                            "About the files, the programs and the system. Jarvis calls tools \
                             to look, and shows which.",
                        ),
                    ],
                )
                .el()
                .padding(SPACE_4),
            );
        }
        let busy = self.arriving.is_some();
        column(
            0.0,
            vec![
                title_bar(self.title()),
                scroll(column(SPACE_3, items).el().padding(SPACE_4))
                    .stick_to_end()
                    .el()
                    .grow(1.0),
                row(
                    SPACE_2,
                    vec![
                        button(
                            "New",
                            (!busy && !self.turns.is_empty()).then_some(Message::New),
                        )
                        .kind(ButtonKind::Subtle)
                        .el(),
                        text_input(self.draft.clone(), "Ask Jarvis…", Message::Edit)
                            .on_submit(Message::Send)
                            .autofocus()
                            .el()
                            .grow(1.0),
                        button(
                            if busy { "Thinking…" } else { "Ask" },
                            (!busy && !self.draft.trim().is_empty()).then_some(Message::Send),
                        )
                        .kind(ButtonKind::Primary)
                        .el(),
                    ],
                )
                .el()
                .padding(SPACE_4),
            ],
        )
        .el()
    }
}

/// One turn, as a bubble.
fn turn(turn: &Turn) -> Element<Message> {
    match turn {
        Turn::Question(text) => label(text.clone())
            .padding_xy(SPACE_3, SPACE_2)
            .background(BLUE[7])
            .radius(RADIUS_PANEL)
            .el()
            .align(1.0, 0.0),
        Turn::Answer { tools, text, done } => {
            let mut parts: Vec<Element<Message>> = tools
                .iter()
                .map(|tool| text_styled(format!("· {tool}"), TextStyle::mono(LABEL), TEXT_MUTED))
                .collect();
            let shown = if text.is_empty() && !done {
                "…".to_string()
            } else {
                text.trim().to_string()
            };
            parts.push(label(shown));
            column(SPACE_1, parts)
                .el()
                .padding_xy(SPACE_3, SPACE_2)
                .background(SURFACE)
                .radius(RADIUS_PANEL)
                .border(BORDER)
                .el()
                .align(0.0, 0.0)
        }
        Turn::Problem(text) => text_styled(text.clone(), TextStyle::sans(BODY), RED[4]),
    }
}

/// Asks the daemon `question` and reports what arrives.
#[cfg(target_os = "redox")]
fn ask(question: &str, report: &mpsc::Sender<Arrived>) {
    use jarvis_proto::assistant;
    let Some(daemon) = jarvis_native::slot(jarvis_native::SLOT_ASSISTANT) else {
        let _ = report.send(Arrived::Failed(
            "No assistant is running: its model is not on the data disk.".into(),
        ));
        return;
    };
    let mut ends = [0; 2];
    // SAFETY: `ends` has room for both descriptors.
    if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
        let _ = report.send(Arrived::Failed("No pipe for the answer.".into()));
        return;
    }
    let [reader, writer] = ends;
    let Some(file) = jarvis_native::fd_cap(writer) else {
        let _ = report.send(Arrived::Failed("No pipe for the answer.".into()));
        return;
    };
    let conversation = std::process::id() as u64;
    let question = question.to_owned();
    let asking = std::thread::spawn(move || {
        let reply = jarvis_native::call_endpoint_passing(
            daemon,
            [assistant::ASK, conversation, 0, 0],
            question.as_bytes(),
            file,
        );
        // SAFETY: this thread's to close now; the reader then sees the end.
        unsafe { libc::close(writer) };
        reply
    });
    // Tool lines start with the trace mark and end with a newline; the
    // rest is the answer's text.
    let mut tool: Option<Vec<u8>> = None;
    let mut chunk = [0u8; 512];
    loop {
        // SAFETY: reads into `chunk`.
        let n = unsafe { libc::read(reader, chunk.as_mut_ptr().cast(), chunk.len()) };
        if n <= 0 {
            break;
        }
        let mut text = Vec::new();
        for &byte in &chunk[..n as usize] {
            match &mut tool {
                Some(line) if byte == b'\n' => {
                    let _ = report.send(Arrived::Tool(String::from_utf8_lossy(line).into_owned()));
                    tool = None;
                }
                Some(line) => line.push(byte),
                None if byte == assistant::TRACE_MARK => tool = Some(Vec::new()),
                None => text.push(byte),
            }
        }
        if !text.is_empty() {
            let _ = report.send(Arrived::Text(String::from_utf8_lossy(&text).into_owned()));
        }
    }
    // SAFETY: ours.
    unsafe { libc::close(reader) };
    match asking.join() {
        Ok(Ok(reply)) if reply.words[0] == assistant::OK => {
            let _ = report.send(Arrived::Done);
        }
        Ok(Ok(reply)) => {
            let _ = report.send(Arrived::Failed(format!(
                "The assistant failed: {}",
                String::from_utf8_lossy(&reply.data)
            )));
        }
        _ => {
            let _ = report.send(Arrived::Failed("The assistant is not answering.".into()));
        }
    }
}

/// Elsewhere there is no daemon to ask: an answer that says so, streamed
/// like a real one, so the window can be tried out.
#[cfg(not(target_os = "redox"))]
fn ask(question: &str, report: &mpsc::Sender<Arrived>) {
    let _ = report.send(Arrived::Tool("list_programs {}".into()));
    for word in
        format!("This is not Jarvis, so nobody can answer “{question}”.").split_inclusive(' ')
    {
        std::thread::sleep(std::time::Duration::from_millis(60));
        let _ = report.send(Arrived::Text(word.into()));
    }
    let _ = report.send(Arrived::Done);
}

/// Tells the daemon to forget this window's conversation.
fn forget() {
    #[cfg(target_os = "redox")]
    if let Some(daemon) = jarvis_native::slot(jarvis_native::SLOT_ASSISTANT) {
        let _ = jarvis_native::call_endpoint(
            daemon,
            [
                jarvis_proto::assistant::RESET,
                std::process::id() as u64,
                0,
                0,
            ],
            &[],
        );
    }
}

fn main() {
    let app = Assistant {
        draft: String::new(),
        turns: Vec::new(),
        arriving: None,
    };
    if let Err(error) = ui::wayland::run(app) {
        eprintln!("assistant: {error:?}");
        std::process::exit(1);
    }
}
