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
//!
//! When the assistant calls a program's tool that names an action to
//! show (`show` in the program's description, see `appinfo`), the answer
//! shows the program itself, live, opened with that action and the same
//! values: the window hosts it (`ui::host`). "Open in …" moves it to the
//! desktop as an ordinary window, as it is; a program that cannot move
//! is opened anew there instead.
//!
//! A tool that changes something waits for the user (`docs/behaviour.md`,
//! "The assistant"): the answer shows what it will do, and "Do it",
//! "Always for this tool" or "Don't" goes on with it. Stop, or Escape,
//! ends an answer where it is.

use std::collections::BTreeMap;
use std::os::fd::RawFd;
use std::sync::mpsc;

use ui::host::{GuestId, GuestInput, Host, Status};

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
        /// Programs shown with it.
        cards: Vec<Card>,
        /// A tool that changes something, waiting for the user's consent
        /// or given it.
        consent: Option<Consent>,
        /// The user stopped it.
        stopped: bool,
    },
    Problem(String),
}

/// A call that changes something, as the user is asked about it.
struct Consent {
    /// The program and what the tool does, in its own words.
    program: String,
    what: String,
    /// Its values, by the parameters' names.
    details: Vec<(String, String)>,
    /// What the user said, once they did: a choice of `assistant::DECIDE`'s,
    /// or none for a question asked instead.
    answer: Option<Option<u64>>,
}

/// What the asking thread reports.
enum Arrived {
    Tool(String),
    Text(String),
    /// A tool that changes something waits for consent (its trace line).
    Waiting(String),
    Done,
    #[cfg_attr(not(target_os = "redox"), allow(dead_code))]
    Failed(String),
}

/// A program shown in an answer.
struct Card {
    guest: GuestId,
    /// Its description's id and name, and how it was opened: to open it
    /// on the desktop anew if it cannot move there.
    app: String,
    name: String,
    action: String,
    values: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
enum Message {
    Edit(String),
    Send,
    New,
    /// The user did something on a shown program.
    Guest(GuestId, GuestInput),
    /// Open a shown program on the desktop.
    Open(GuestId),
    /// The user's answer to a tool waiting for consent.
    Decide(u64),
    /// End the answer where it is.
    Stop,
}

/// Most programs running in the chat at once; older ones are closed and
/// keep their last picture.
const LIVE_MOST: usize = 4;

struct Assistant {
    draft: String,
    turns: Vec<Turn>,
    arriving: Option<mpsc::Receiver<Arrived>>,
    /// Where shown programs run; none if it could not start.
    host: Option<Host>,
    /// Its files, for `wake_fds`, as of the last change.
    host_fds: Vec<RawFd>,
    /// The installed programs, for the tools that show one.
    apps: Vec<appinfo::App>,
}

impl Assistant {
    /// Every card, oldest first.
    fn cards(&self) -> impl Iterator<Item = &Card> {
        self.turns.iter().flat_map(|turn| match turn {
            Turn::Answer { cards, .. } => cards.as_slice(),
            _ => &[],
        })
    }

    /// The program and its tool that a tool call's name names.
    fn tool(&self, name: &str) -> Option<(&appinfo::App, &appinfo::Action)> {
        self.apps.iter().find_map(|app| {
            app.tools.iter().find_map(|(tool_name, tool)| {
                let called = format!("{}_{tool_name}", app.id).replace(['-', '.'], "_");
                (called == name).then_some((app, tool))
            })
        })
    }

    /// What a call (`name {arguments}`) waiting for consent will do, in
    /// words: the program, what its tool does, and the values given.
    fn consent(&self, line: &str) -> Consent {
        let (name, arguments) = line.trim().split_once(' ').unwrap_or((line.trim(), "{}"));
        let (program, what) = match self.tool(name) {
            // Its first sentence says what it does.
            Some((app, tool)) => {
                let what = match tool.description.split_once(". ") {
                    Some((first, _)) => format!("{first}."),
                    None => tool.description.clone(),
                };
                (app.name.clone(), what)
            }
            None => (name.to_string(), String::new()),
        };
        let details = serde_json::from_str::<serde_json::Value>(arguments)
            .ok()
            .and_then(|arguments| {
                Some(
                    arguments
                        .as_object()?
                        .iter()
                        .map(|(key, value)| {
                            let value = match value {
                                serde_json::Value::String(text) => text.clone(),
                                other => other.to_string(),
                            };
                            (key.clone(), value)
                        })
                        .collect(),
                )
            })
            .unwrap_or_default();
        Consent {
            program,
            what,
            details,
            answer: None,
        }
    }

    /// The consent the last answer waits for, if it does.
    fn waiting(&mut self) -> Option<&mut Consent> {
        match self.turns.last_mut() {
            Some(Turn::Answer {
                consent: Some(consent),
                ..
            }) if consent.answer.is_none() => Some(consent),
            _ => None,
        }
    }

    /// The program a tool call (`name {arguments}`) shows, started.
    fn show(&mut self, line: &str) -> Option<Card> {
        let (name, arguments) = line.trim().split_once(' ').unwrap_or((line.trim(), "{}"));
        let (app, tool) = self.tool(name)?;
        let action = tool.show.clone()?;
        let arguments: serde_json::Value = serde_json::from_str(arguments).ok()?;
        let values: BTreeMap<String, String> = arguments
            .as_object()?
            .iter()
            .filter_map(|(key, value)| match value {
                serde_json::Value::String(text) => Some((key.clone(), text.trim().to_string())),
                serde_json::Value::Null => None,
                other => Some((key.clone(), other.to_string())),
            })
            .collect();
        let args = app.arguments(&action, &values).ok()?;
        let program = app.program(&std::env::var("PATH").unwrap_or_else(|_| "/bin".into()))?;
        let mut command = std::process::Command::new(program);
        command.args(args);
        let (app_id, app_name) = (app.id.clone(), app.name.clone());
        let host = self.host.as_mut()?;
        let guest = match host.start(command) {
            Ok(guest) => guest,
            Err(why) => {
                eprintln!("assistant: {why}");
                return None;
            }
        };
        self.host_fds = host.fds();
        Some(Card {
            guest,
            app: app_id,
            name: app_name,
            action,
            values,
        })
    }

    /// Closes a card's program and takes the card away.
    fn drop_card(&mut self, guest: GuestId) {
        if let Some(host) = self.host.as_mut() {
            host.close(guest);
        }
        for turn in &mut self.turns {
            if let Turn::Answer { cards, .. } = turn {
                cards.retain(|card| card.guest != guest);
            }
        }
    }

    /// Closes the oldest programs beyond [`LIVE_MOST`].
    fn close_old(&mut self) {
        let Some(host) = &self.host else { return };
        let live: Vec<GuestId> = self
            .cards()
            .map(|card| card.guest)
            .filter(|&guest| matches!(host.status(guest), Status::Starting | Status::Shown))
            .collect();
        let extra = live.len().saturating_sub(LIVE_MOST);
        let host = self.host.as_mut().unwrap();
        for &guest in &live[..extra] {
            host.close(guest);
        }
    }

    /// Opens a shown program on the desktop: moves it there, or opens it
    /// anew if it cannot move.
    fn open(&mut self, guest: GuestId) {
        let Some(card) = self.cards().find(|card| card.guest == guest) else {
            return;
        };
        let request = appinfo::desktop::Request {
            id: card.app.clone(),
            action: Some(card.action.clone()),
            values: card.values.clone(),
        };
        let name = card.name.clone();
        let Some(host) = self.host.as_mut() else {
            return;
        };
        let desktop = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".into());
        if host.status(guest) == Status::Shown && host.move_out(guest, &desktop) {
            return;
        }
        if let Err(why) = appinfo::desktop::send(&request) {
            eprintln!("assistant: could not open {name}: {why}");
        }
    }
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
                // Asking instead of answering: what waited is not done.
                if let Some(consent) = self.waiting() {
                    consent.answer = Some(None);
                }
                self.turns.push(Turn::Question(question.clone()));
                self.turns.push(Turn::Answer {
                    tools: Vec::new(),
                    text: String::new(),
                    done: false,
                    cards: Vec::new(),
                    consent: None,
                    stopped: false,
                });
                let (sender, receiver) = mpsc::channel();
                std::thread::spawn(move || ask(Asked::Question(question), &sender));
                self.arriving = Some(receiver);
            }
            Message::Decide(choice) => {
                let Some(consent) = self.waiting() else {
                    return;
                };
                consent.answer = Some(Some(choice));
                if let Some(Turn::Answer { done, .. }) = self.turns.last_mut() {
                    *done = false;
                }
                let (sender, receiver) = mpsc::channel();
                std::thread::spawn(move || ask(Asked::Decision(choice), &sender));
                self.arriving = Some(receiver);
            }
            Message::Stop => {
                // The thread reading the answer notices nobody listens,
                // and lets the daemon know by closing the stream.
                if self.arriving.take().is_some()
                    && let Some(Turn::Answer { done, stopped, .. }) = self.turns.last_mut()
                {
                    *done = true;
                    *stopped = true;
                }
            }
            Message::New => {
                if self.arriving.is_none() && self.waiting().is_none() {
                    forget();
                    let shown: Vec<GuestId> = self.cards().map(|card| card.guest).collect();
                    if let Some(host) = self.host.as_mut() {
                        for guest in shown {
                            host.close(guest);
                        }
                    }
                    self.turns.clear();
                }
            }
            Message::Guest(guest, input) => {
                if let Some(host) = self.host.as_mut() {
                    host.input(guest, input);
                }
            }
            Message::Open(guest) => self.open(guest),
        }
    }

    fn tick(&mut self) -> bool {
        let mut changed = false;
        if let Some(host) = self.host.as_mut() {
            changed |= host.poll();
            self.host_fds = host.fds();
        }
        let Some(receiver) = &self.arriving else {
            return changed;
        };
        let mut shown = Vec::new();
        while let Ok(arrived) = receiver.try_recv() {
            changed = true;
            let last = self.turns.last_mut();
            match (arrived, last) {
                (Arrived::Tool(line), Some(Turn::Answer { tools, .. })) => {
                    shown.push(line.clone());
                    match line.strip_prefix(jarvis_proto::assistant::FAILED_MARK) {
                        // The call before failed.
                        Some(_) => {
                            if let Some(call) = tools.last_mut() {
                                call.push_str(" (failed)");
                            }
                        }
                        None => tools.push(line),
                    }
                }
                (Arrived::Text(more), Some(Turn::Answer { text, .. })) => text.push_str(&more),
                (Arrived::Waiting(line), Some(Turn::Answer { .. })) => {
                    let asked = self.consent(&line);
                    if let Some(Turn::Answer { consent, done, .. }) = self.turns.last_mut() {
                        *consent = Some(asked);
                        *done = true;
                    }
                    self.arriving = None;
                    break;
                }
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
        // The program the last call started, until a line says it failed:
        // then it shows nothing.
        let mut started = None;
        for line in shown {
            if line.starts_with(jarvis_proto::assistant::FAILED_MARK) {
                if let Some(guest) = started.take() {
                    self.drop_card(guest);
                }
                continue;
            }
            started = None;
            if let Some(card) = self.show(&line)
                && let Some(Turn::Answer { cards, .. }) = self
                    .turns
                    .iter_mut()
                    .rev()
                    .find(|turn| matches!(turn, Turn::Answer { .. }))
            {
                started = Some(card.guest);
                cards.push(card);
            }
        }
        self.close_old();
        changed
    }

    fn wake_fds(&self) -> Vec<RawFd> {
        self.host_fds.clone()
    }

    fn view(&self) -> Element<Message> {
        let mut items: Vec<Element<Message>> = self
            .turns
            .iter()
            .map(|t| turn(t, self.host.as_ref()))
            .collect();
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
        let waiting = matches!(
            self.turns.last(),
            Some(Turn::Answer { consent: Some(consent), .. }) if consent.answer.is_none()
        );
        let ask = if busy {
            button("Stop", Some(Message::Stop))
                .kind(ButtonKind::Regular)
                .el()
        } else {
            button(
                "Ask",
                (!self.draft.trim().is_empty()).then_some(Message::Send),
            )
            .kind(ButtonKind::Primary)
            .el()
        };
        let window = column(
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
                            (!busy && !waiting && !self.turns.is_empty()).then_some(Message::New),
                        )
                        .kind(ButtonKind::Subtle)
                        .el(),
                        text_input(self.draft.clone(), "Ask Jarvis…", Message::Edit)
                            .on_submit(Message::Send)
                            .on_escape(Message::Stop)
                            .autofocus()
                            .el()
                            .grow(1.0),
                        ask,
                    ],
                )
                .el()
                .padding(SPACE_4),
            ],
        )
        .el();
        on_keys(window, |event| match event {
            Event::Key(Key::Escape) => Some(Message::Stop),
            // A new conversation.
            Event::Chord {
                modifiers,
                character,
            } if modifiers.control && matches!(character, 'n' | 'N') => Some(Message::New),
            _ => None,
        })
    }
}

/// One turn, as a bubble.
fn turn(turn: &Turn, host: Option<&Host>) -> Element<Message> {
    match turn {
        Turn::Question(text) => label(text.clone())
            .padding_xy(SPACE_3, SPACE_2)
            .background(BLUE[7])
            .radius(RADIUS_PANEL)
            .el()
            .align(1.0, 0.0),
        Turn::Answer {
            tools,
            text,
            done,
            cards,
            consent,
            stopped,
        } => {
            let mut parts: Vec<Element<Message>> = tools
                .iter()
                .map(|tool| text_styled(format!("· {tool}"), TextStyle::mono(LABEL), TEXT_MUTED))
                .collect();
            let shown = if text.is_empty() && !done {
                "…".to_string()
            } else {
                text.trim().to_string()
            };
            if !shown.is_empty() {
                parts.push(label(shown));
            }
            if *stopped {
                parts.push(text_styled("Stopped.", TextStyle::sans(LABEL), TEXT_MUTED));
            }
            if let Some(consent) = consent {
                parts.push(consent_card(consent));
            }
            if let Some(host) = host {
                parts.extend(cards.iter().map(|c| card(c, host)));
            }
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

/// A tool that changes something, as the user is asked about it: the
/// program, what the tool does, the values it was given, and the three
/// answers; once answered, what the answer was.
fn consent_card(consent: &Consent) -> Element<Message> {
    use jarvis_proto::assistant::{ALWAYS, DO_IT, DONT};
    let mut parts = vec![text_styled(
        format!("{} will change something", consent.program),
        TextStyle::sans(BODY).semibold(),
        TEXT,
    )];
    if !consent.what.is_empty() {
        parts.push(label(consent.what.clone()));
    }
    for (name, value) in &consent.details {
        parts.push(
            row(
                SPACE_2,
                vec![
                    text_styled(name.clone(), TextStyle::sans(LABEL), TEXT_MUTED).width(72.0),
                    text_styled(value.clone(), TextStyle::sans(LABEL), TEXT).grow(1.0),
                ],
            )
            .el(),
        );
    }
    parts.push(match consent.answer {
        None => row(
            SPACE_2,
            vec![
                spacer(),
                button("Don't", Some(Message::Decide(DONT)))
                    .kind(ButtonKind::Regular)
                    .el(),
                button("Always for this tool", Some(Message::Decide(ALWAYS)))
                    .kind(ButtonKind::Regular)
                    .el(),
                button("Do it", Some(Message::Decide(DO_IT)))
                    .kind(ButtonKind::Primary)
                    .el(),
            ],
        )
        .el(),
        Some(answer) => text_styled(
            match answer {
                Some(DO_IT) => "You let it, this once.",
                Some(ALWAYS) => "You let it, and this tool from now on.",
                Some(_) => "Not done: you said no.",
                None => "Not done: you asked something else.",
            },
            TextStyle::sans(LABEL),
            TEXT_MUTED,
        ),
    });
    column(SPACE_2, parts)
        .el()
        .padding(SPACE_3)
        .background(BACKGROUND)
        .radius(RADIUS_SMALL)
        .border(BORDER)
        .el()
}

/// A program shown in an answer: its name, a way to open it on the
/// desktop, and the program itself.
fn card(card: &Card, host: &Host) -> Element<Message> {
    let status = host.status(card.guest);
    let header = match status {
        Status::Moving | Status::Moved => row(
            SPACE_2,
            vec![text_styled(
                format!("Opened in {}", card.name),
                TextStyle::sans(LABEL),
                TEXT_MUTED,
            )],
        ),
        _ => row(
            SPACE_2,
            vec![
                text_styled(card.name.clone(), TextStyle::sans(LABEL).semibold(), TEXT),
                spacer(),
                button(
                    format!("Open in {}", card.name),
                    Some(Message::Open(card.guest)),
                )
                .kind(ButtonKind::Subtle)
                .el(),
            ],
        ),
    };
    let guest = card.guest;
    // The program's size in units (its picture has more pixels than that
    // on a finer screen); until it has one, the usual compact view's.
    let size = host.size(guest).unwrap_or(Size::new(
        ui::wayland::EMBEDDED_SIZE.0 as f64,
        ui::wayland::EMBEDDED_SIZE.1 as f64,
    ));
    // The header spans the program's picture, not the answer.
    let width = size.width + 2.0;
    let picture = ui::host::embed(host.image(guest), size, move |input| {
        Message::Guest(guest, input)
    });
    // Framed, so it reads as the program, apart from the answer.
    let picture = picture.padding(1.0).background(SURFACE).border(BORDER).el();
    column(SPACE_1, vec![header.el(), picture])
        .el()
        .width(width)
        .padding_xy(0.0, SPACE_2)
}

/// What the window says to the daemon: a question, or the user's answer
/// about a tool waiting for consent.
enum Asked {
    Question(String),
    Decision(u64),
}

/// Asks the daemon and reports what arrives, until nobody listens (the
/// user stopped the answer): then it closes the stream, and the daemon
/// stops.
#[cfg(target_os = "redox")]
fn ask(asked: Asked, report: &mpsc::Sender<Arrived>) {
    use jarvis_proto::assistant;
    let Some(daemon) = jarvis_native::slot(jarvis_native::SLOT_ASSISTANT) else {
        let _ = report.send(Arrived::Failed(
            "No assistant is running: its model is not on the data disk.".into(),
        ));
        return;
    };
    let mut ends = [0; 2];
    // Close-on-exec: a card's program, started while the answer comes,
    // would otherwise keep the writing end open, and the answer would
    // never end (the window stays "Thinking…" until that program does).
    // SAFETY: `ends` has room for both descriptors.
    if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        let _ = report.send(Arrived::Failed("No pipe for the answer.".into()));
        return;
    }
    let [reader, writer] = ends;
    let Some(file) = jarvis_native::fd_cap(writer) else {
        let _ = report.send(Arrived::Failed("No pipe for the answer.".into()));
        return;
    };
    let conversation = std::process::id() as u64;
    // It shows the programs tools name, with the answer, and asks the
    // user before a tool that changes something.
    let (words, data) = match asked {
        Asked::Question(question) => (
            [
                assistant::ASK,
                conversation,
                assistant::SHOWS_PROGRAMS | assistant::ASKS_FIRST,
                0,
            ],
            question.into_bytes(),
        ),
        Asked::Decision(choice) => ([assistant::DECIDE, conversation, choice, 0], Vec::new()),
    };
    let asking = std::thread::spawn(move || {
        let reply = jarvis_native::call_endpoint_passing(daemon, words, &data, file);
        // SAFETY: this thread's to close now; the reader then sees the end.
        unsafe { libc::close(writer) };
        reply
    });
    // Tool lines start with the trace mark and end with a newline; the
    // rest is the answer's text.
    let mut tool: Option<Vec<u8>> = None;
    let mut chunk = [0u8; 512];
    let mut listened = true;
    while listened {
        // SAFETY: reads into `chunk`.
        let n = unsafe { libc::read(reader, chunk.as_mut_ptr().cast(), chunk.len()) };
        if n <= 0 {
            break;
        }
        let mut text = Vec::new();
        for &byte in &chunk[..n as usize] {
            match &mut tool {
                Some(line) if byte == b'\n' => {
                    let line = String::from_utf8_lossy(line).into_owned();
                    listened &= report.send(Arrived::Tool(line)).is_ok();
                    tool = None;
                }
                Some(line) => line.push(byte),
                None if byte == assistant::TRACE_MARK => tool = Some(Vec::new()),
                None => text.push(byte),
            }
        }
        if !text.is_empty() {
            let text = String::from_utf8_lossy(&text).into_owned();
            listened &= report.send(Arrived::Text(text)).is_ok();
        }
    }
    // SAFETY: ours.
    unsafe { libc::close(reader) };
    match asking.join() {
        Ok(Ok(reply)) if reply.words[0] == assistant::OK => {
            let _ = report.send(Arrived::Done);
        }
        Ok(Ok(reply)) if reply.words[0] == assistant::WAITING => {
            let call = String::from_utf8_lossy(&reply.data).into_owned();
            let _ = report.send(Arrived::Waiting(call));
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
fn ask(asked: Asked, report: &mpsc::Sender<Arrived>) {
    let question = match asked {
        // A question about turning a picture waits for consent, as the
        // real one would.
        Asked::Question(question) if question.to_lowercase().contains("turn") => {
            let _ = report.send(Arrived::Text("I'll turn it.\n".into()));
            let _ = report.send(Arrived::Waiting(
                "images_edit {\"picture\":\"/root/Pictures/holiday.jpg\",\"turn\":\"right\"}"
                    .into(),
            ));
            return;
        }
        Asked::Question(question) => question,
        Asked::Decision(choice) => {
            if choice != jarvis_proto::assistant::DONT {
                let _ = report.send(Arrived::Tool(
                    "images_edit {\"picture\":\"/root/Pictures/holiday.jpg\",\"turn\":\"right\"}"
                        .into(),
                ));
            }
            "turning a picture".into()
        }
    };
    let _ = report.send(Arrived::Tool(
        if question.to_lowercase().contains("weather") {
            "weather_forecast {\"place\":\"Wiesloch\"}".into()
        } else {
            "list_programs {}".into()
        },
    ));
    for word in
        format!("This is not Jarvis, so nobody can answer “{question}”.").split_inclusive(' ')
    {
        std::thread::sleep(std::time::Duration::from_millis(60));
        if report.send(Arrived::Text(word.into())).is_err() {
            return;
        }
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
    let mut host = match Host::new() {
        Ok(host) => Some(host),
        Err(why) => {
            eprintln!("assistant: programs cannot be shown in the chat: {why}");
            None
        }
    };
    let host_fds = host.as_mut().map(Host::fds).unwrap_or_default();
    let app = Assistant {
        draft: String::new(),
        turns: Vec::new(),
        arriving: None,
        host,
        host_fds,
        apps: appinfo::installed(),
    };
    let mut app = app;
    // ASSISTANT_ASK: a question asked at once, for checks and screenshots.
    if let Ok(question) = std::env::var("ASSISTANT_ASK") {
        app.update(Message::Edit(question));
        app.update(Message::Send);
    }
    if let Err(error) = ui::wayland::run(app) {
        eprintln!("assistant: {error:?}");
        std::process::exit(1);
    }
}
