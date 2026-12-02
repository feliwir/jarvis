//! A small chat window: `cargo run --example chat` on any Wayland desktop.
//! With `UI_EXIT_AFTER=seconds` it closes itself, for scripted runs.

use std::time::Instant;

use gfx::palette::*;
use ui::*;

#[derive(Clone, Debug)]
enum Message {
    Edit(String),
    Send,
}

struct Chat {
    draft: String,
    lines: Vec<String>,
    started: Instant,
    exit_after: Option<f64>,
    frames: u32,
}

impl App for Chat {
    type Message = Message;

    fn title(&self) -> String {
        "Jarvis".into()
    }

    fn update(&mut self, message: Message) {
        match message {
            Message::Edit(text) => self.draft = text,
            Message::Send => self.lines.push(std::mem::take(&mut self.draft)),
        }
    }

    fn view(&self) -> Element<Message> {
        let bubbles = self
            .lines
            .iter()
            .map(|text| {
                label(text.clone())
                    .padding_xy(SPACE_3, SPACE_2)
                    .background(BLUE[7])
                    .radius(RADIUS_PANEL)
                    .el()
                    .align(1.0, 0.0)
            })
            .collect();
        column(
            0.0,
            vec![
                title_bar(self.title()),
                scroll(column(SPACE_3, bubbles).el().padding(SPACE_4))
                    .stick_to_end()
                    .el()
                    .grow(1.0),
                row(
                    SPACE_2,
                    vec![
                        text_input(self.draft.clone(), "Ask Jarvis…", Message::Edit)
                            .on_submit(Message::Send)
                            .autofocus()
                            .el()
                            .grow(1.0),
                        button("Send", (!self.draft.is_empty()).then_some(Message::Send))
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

    fn tick(&mut self) -> bool {
        self.frames += 1;
        if let Some(limit) = self.exit_after
            && self.started.elapsed().as_secs_f64() > limit
        {
            eprintln!("chat: closing after {limit} s, {} ticks", self.frames);
            std::process::exit(0);
        }
        false
    }
}

fn main() {
    let app = Chat {
        draft: String::new(),
        lines: vec!["Hello from Jarvis's toolkit".into()],
        started: Instant::now(),
        exit_after: std::env::var("UI_EXIT_AFTER")
            .ok()
            .and_then(|s| s.parse().ok()),
        frames: 0,
    };
    if let Err(error) = ui::wayland::run(app) {
        eprintln!("chat: {error:?}");
        std::process::exit(1);
    }
}
