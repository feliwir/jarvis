//! A small application, drawn without a window; with `UI_PNG=path` set the
//! frame is written there to look at.

use gfx::palette::*;
use ui::*;

#[derive(Clone, Debug, PartialEq)]
enum Message {
    Edit(String),
    Send,
}

struct Chat {
    draft: String,
    lines: Vec<(bool, String)>,
}

impl App for Chat {
    type Message = Message;

    fn title(&self) -> String {
        "Jarvis".into()
    }

    fn update(&mut self, message: Message) {
        match message {
            Message::Edit(text) => self.draft = text,
            Message::Send => {
                let text = std::mem::take(&mut self.draft);
                self.lines.push((true, text));
            }
        }
    }

    fn view(&self) -> Element<Message> {
        let bubbles = self
            .lines
            .iter()
            .map(|(mine, text)| {
                let bubble = label(text.clone())
                    .padding_xy(SPACE_3, SPACE_2)
                    .background(if *mine { BLUE[7] } else { SURFACE })
                    .radius(RADIUS_PANEL)
                    .el();
                if *mine {
                    bubble.align(1.0, 0.0)
                } else {
                    bubble.align(0.0, 0.0)
                }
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
}

fn chat() -> Chat {
    Chat {
        draft: "What runs right now?".into(),
        lines: vec![
            (true, "What files are in /bin?".into()),
            (false, "/bin has 61 programs: the coreutils (ls, cat, cp, …), jsh, login, passwd, fetch, and Jarvis's own tools.".into()),
        ],
    }
}

#[test]
fn a_chat_window() {
    let app = chat();
    let mut fonts = Fonts::new();
    let mut state = State::default();
    let (width, height) = (420.0, 320.0);
    let pixels = render(&app, Size::new(width, height), &mut fonts, &mut state);
    let at = |x: usize, y: usize| {
        let i = (y * width as usize + x) * 4;
        [pixels[i], pixels[i + 1], pixels[i + 2]]
    };
    // The send button, bottom right, is the accent colour.
    let blue = (250..318).any(|y| (340..410).any(|x| at(x, y) == [0x3b, 0x82, 0xf6]));
    assert!(blue, "the primary button is drawn");
    if let Ok(path) = std::env::var("UI_PNG") {
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(file, width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();
    }
}

#[test]
fn clicking_the_button_sends() {
    let app = chat();
    let mut fonts = Fonts::new();
    let mut state = State::default();
    let mut messages = Vec::new();
    let mut requests = Vec::new();
    let mut cx = Context {
        fonts: &mut fonts,
        state: &mut state,
        messages: &mut messages,
        repaint: false,
        requests: &mut requests,
    };
    let mut frame = Frame::new(app.view(), Size::new(420.0, 320.0), &mut cx);
    // Find the button by pressing along the bottom right.
    let mut sent = false;
    'search: for y in (250..318).step_by(4) {
        for x in (330..412).step_by(4) {
            let at = Point::new(x as f64, y as f64);
            frame.event(&Event::PointerDown(at), &mut cx);
            frame.event(&Event::PointerUp(at), &mut cx);
            if cx.messages.contains(&Message::Send) {
                sent = true;
                break 'search;
            }
        }
    }
    assert!(sent, "a click on Send sends");
    // Typing goes to the focused input.
    cx.messages.clear();
    frame.event(&Event::PointerDown(Point::new(40.0, 290.0)), &mut cx);
    frame.event(&Event::Text("!".into()), &mut cx);
    assert_eq!(
        cx.messages.last(),
        Some(&Message::Edit("What runs right now?!".into()))
    );
    // Pasted text goes in at the caret, on one line; cutting takes the
    // field, onto the clipboard.
    frame.event(&Event::Paste("\nand why\n".into()), &mut cx);
    assert_eq!(
        cx.messages.last(),
        Some(&Message::Edit("What runs right now? and why".into()))
    );
    let control = ui::keys::Modifiers {
        control: true,
        ..Default::default()
    };
    frame.event(
        &Event::Chord {
            modifiers: control,
            character: 'x',
        },
        &mut cx,
    );
    assert_eq!(cx.messages.last(), Some(&Message::Edit(String::new())));
}

/// A window's width and height have classes, and a view reads them.
#[test]
fn a_window_has_a_size_class() {
    use ui::{HeightClass, WidthClass};
    assert_eq!(WidthClass::of(360.0), WidthClass::Compact);
    assert_eq!(WidthClass::of(599.0), WidthClass::Compact);
    assert_eq!(WidthClass::of(600.0), WidthClass::Medium);
    assert_eq!(WidthClass::of(839.0), WidthClass::Medium);
    assert_eq!(WidthClass::of(840.0), WidthClass::Expanded);
    assert_eq!(HeightClass::of(479.0), HeightClass::Short);
    assert_eq!(HeightClass::of(480.0), HeightClass::Regular);
    assert!(WidthClass::Compact < WidthClass::Expanded);
}
