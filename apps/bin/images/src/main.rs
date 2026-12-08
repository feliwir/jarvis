//! Shows pictures the right way up, and turns, mirrors and crops them
//! (see `cli` for how it is used, `save` for how edits are kept).

mod cli;
mod edit;
mod exif;
mod headless;
mod index;
mod load;
mod orient;
mod people;
mod render;
mod save;
mod search;
mod view;
mod viewer;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use clap::Parser;
use gallery::{Gallery, Thumbnails, gallery};
use gfx::palette::*;
use ui::*;

use crate::orient::Turn;
use crate::people::People;
use crate::view::PictureView;
use crate::viewer::{ASPECTS, Viewer};

#[derive(Clone, Debug)]
enum Message {
    /// The viewer changed (the view shows it again).
    Changed,
    Step(bool),
    ZoomBy(f64),
    Fit,
    Actual,
    Turn(Turn),
    Crop,
    ApplyCrop,
    CancelCrop,
    Aspect(usize),
    Upright,
    Undo,
    Redo,
    Reset,
    Save,
    SaveCopy,
    Info,
    EditPath(String),
    Open,
    /// The faces' boxes shown or not.
    Faces,
    /// Face recognition switched on or off.
    FacesOn(bool),
    ForgetFaces,
    /// A suggestion confirmed, or rejected; a name taken back.
    Confirm(i64),
    Reject(i64),
    NotThem(i64),
    /// "Who is this?": a face being named, the name typed, and chosen.
    StartNaming(i64),
    Naming(String),
    NameAs(i64, i64),
    NameNew(i64),
    CancelNaming,
    /// The photos found (a person's) as tiles, to choose from.
    Overview,
    /// The `n`th of them shown.
    Pick(usize),
}

struct App {
    viewer: Rc<RefCell<Viewer>>,
    /// The path typed when nothing is shown.
    typed: String,
    /// Who is in the picture.
    people: People,
    /// The photos found (a person's) shown as tiles, not one picture.
    overview: bool,
    thumbs: Thumbnails,
}

/// The most photos shown as tiles.
const OVERVIEW_MOST: usize = 600;

/// `path` made absolute, against the working folder.
fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |dir| dir.join(path))
    }
}

fn subtle(text: &str, message: Option<Message>) -> Element<Message> {
    button(text, message).kind(ButtonKind::Subtle).el()
}

impl App {
    fn new(viewer: Viewer, people: People) -> Self {
        App {
            viewer: Rc::new(RefCell::new(viewer)),
            typed: String::new(),
            people,
            overview: false,
            thumbs: Thumbnails::new(),
        }
    }

    /// The photos found as tiles, to choose one from.
    fn overview(&self) -> Element<Message> {
        let viewer = self.viewer.borrow();
        let Some((title, photos)) = &viewer.album else {
            return self.empty();
        };
        let tile = if ui::embedded() { 104.0 } else { 160.0 };
        let inner = Gallery::<Message>::inner(tile);
        let keys = photos
            .iter()
            .take(OVERVIEW_MOST)
            .map(|path| gallery::Key::picture(path, inner))
            .collect();
        let count = match photos.len() {
            1 => "1 photo".to_string(),
            n if n > OVERVIEW_MOST => format!("the newest {OVERVIEW_MOST} of {n} photos"),
            n => format!("{n} photos, the newest first"),
        };
        let heading = row(
            SPACE_3,
            vec![
                text_line(title.clone(), TextStyle::sans(BODY).semibold(), TEXT),
                text_line(count, TextStyle::sans(LABEL), TEXT_MUTED),
            ],
        )
        .cross(Cross::Center)
        .el();
        let tiles = gallery(&self.thumbs, keys, tile)
            .on_press(Message::Pick)
            .el();
        scroll(column(SPACE_3, vec![heading, tiles]).el().padding(SPACE_3))
            .el()
            .background(BACKGROUND)
            .el()
            .grow(1.0)
    }

    fn toolbar(&self) -> Element<Message> {
        let viewer = self.viewer.borrow();
        let many = viewer.folder.len() > 1 && viewer.crop.is_none();
        let has = viewer.picture.is_some();
        let mut children = vec![
            subtle("Previous", many.then_some(Message::Step(false))),
            subtle("Next", many.then_some(Message::Step(true))),
        ];
        if let Some((title, _)) = &viewer.album {
            children.push(subtle("All", Some(Message::Overview)));
            children.push(text_line(
                title.clone(),
                TextStyle::sans(BODY).semibold(),
                TEXT,
            ));
        }
        if let Some((at, of)) = viewer.position() {
            children.push(text_line(
                format!("{at} of {of}"),
                TextStyle::sans(LABEL),
                TEXT_MUTED,
            ));
        }
        children.push(spacer());
        children.push(subtle("−", has.then_some(Message::ZoomBy(-1.0))));
        children.push(
            text_line(
                format!("{:.0}%", viewer.scale() * 100.0),
                TextStyle::sans(LABEL),
                TEXT_MUTED,
            )
            .width(44.0),
        );
        children.push(subtle("+", has.then_some(Message::ZoomBy(1.0))));
        children.push(subtle("Fit", has.then_some(Message::Fit)));
        children.push(subtle("100%", has.then_some(Message::Actual)));
        let faces = has && self.people.enabled && !self.people.faces.is_empty();
        children.push(
            button("Faces", faces.then_some(Message::Faces))
                .kind(if viewer.show_faces && faces {
                    ButtonKind::Regular
                } else {
                    ButtonKind::Subtle
                })
                .el(),
        );
        children.push(
            button("Details", has.then_some(Message::Info))
                .kind(if viewer.show_info {
                    ButtonKind::Regular
                } else {
                    ButtonKind::Subtle
                })
                .el(),
        );
        row(SPACE_1, children)
            .cross(Cross::Center)
            .el()
            .padding_xy(SPACE_3, SPACE_1)
    }

    /// The edits, or the crop's shapes while cropping.
    fn edit_bar(&self) -> Element<Message> {
        let viewer = self.viewer.borrow();
        let idle = viewer.saving.is_none();
        let children = if let Some(crop) = &viewer.crop {
            let mut children: Vec<Element<Message>> = ASPECTS
                .iter()
                .enumerate()
                .map(|(i, (name, aspect))| {
                    button(*name, Some(Message::Aspect(i)))
                        .kind(if crop.aspect == *aspect {
                            ButtonKind::Regular
                        } else {
                            ButtonKind::Subtle
                        })
                        .el()
                })
                .collect();
            children.push(
                button("Portrait", Some(Message::Upright))
                    .kind(if crop.upright {
                        ButtonKind::Regular
                    } else {
                        ButtonKind::Subtle
                    })
                    .el(),
            );
            children.push(spacer());
            children.push(
                button("Cancel", Some(Message::CancelCrop))
                    .kind(ButtonKind::Regular)
                    .el(),
            );
            children.push(
                button("Crop", Some(Message::ApplyCrop))
                    .kind(ButtonKind::Primary)
                    .el(),
            );
            children
        } else {
            let edits = viewer.picture.as_ref().is_some_and(|p| p.frames.is_empty()) && idle;
            let edited = !viewer.history.now().is_none();
            vec![
                subtle("Turn left", edits.then_some(Message::Turn(Turn::LEFT))),
                subtle("Turn right", edits.then_some(Message::Turn(Turn::RIGHT))),
                subtle("Mirror", edits.then_some(Message::Turn(Turn::MIRROR))),
                subtle("Flip", edits.then_some(Message::Turn(Turn::UPSIDE_DOWN))),
                subtle("Crop", edits.then_some(Message::Crop)),
                subtle(
                    "Undo",
                    (idle && viewer.history.can_undo()).then_some(Message::Undo),
                ),
                subtle(
                    "Redo",
                    (idle && viewer.history.can_redo()).then_some(Message::Redo),
                ),
                subtle("Reset", (idle && edited).then_some(Message::Reset)),
                spacer(),
                button("Save copy", (edits && edited).then_some(Message::SaveCopy))
                    .kind(ButtonKind::Regular)
                    .el(),
                button("Save", (edits && edited).then_some(Message::Save))
                    .kind(ButtonKind::Primary)
                    .el(),
            ]
        };
        row(SPACE_1, children)
            .cross(Cross::Center)
            .el()
            .padding_xy(SPACE_3, SPACE_1)
    }

    fn status(&self) -> Element<Message> {
        let viewer = self.viewer.borrow();
        let mut left = Vec::new();
        if let Some(path) = &viewer.path {
            left.push(path.display().to_string());
        }
        if viewer.picture.is_some() {
            let (width, height) = viewer.size();
            left.push(format!("{width} × {height}"));
        }
        if let Some(picture) = &viewer.picture {
            left.push(load::size_text(picture.file_size));
        }
        let mut children = vec![text_line(
            left.join("   ·   "),
            TextStyle::sans(LABEL),
            TEXT_MUTED,
        )];
        let notice = if viewer.loading.is_some() {
            Some("Reading…".to_string())
        } else if viewer.saving.is_some() {
            Some("Saving…".to_string())
        } else {
            viewer.notice.clone()
        };
        if let Some(notice) = notice {
            children.push(text_line(notice, TextStyle::sans(LABEL), AMBER[3]));
        }
        children.push(spacer());
        row(SPACE_4, children)
            .cross(Cross::Center)
            .el()
            .padding_xy(SPACE_3, SPACE_1)
            .background(SURFACE)
            .el()
    }

    fn info(&self) -> Element<Message> {
        let viewer = self.viewer.borrow();
        let mut rows = vec![text_line(
            "Details",
            TextStyle::sans(TITLE).semibold(),
            TEXT,
        )];
        if let Some(picture) = &viewer.picture {
            let name = picture
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            rows.push(text_styled(name, TextStyle::sans(BODY), TEXT));
            rows.push(self.people_pane());
            for (key, value) in &picture.details {
                rows.push(
                    column(
                        2.0,
                        vec![
                            text_line(key.clone(), TextStyle::sans(LABEL), TEXT_MUTED),
                            text_styled(value.clone(), TextStyle::sans(BODY), TEXT),
                        ],
                    )
                    .el(),
                );
            }
        }
        scroll(column(SPACE_3, rows).el().padding(SPACE_4))
            .el()
            .width(260.0)
            .background(SURFACE)
            .el()
    }

    /// Who is in the picture: the names given, the suggestions to
    /// confirm, the faces to name.
    fn people_pane(&self) -> Element<Message> {
        let people = &self.people;
        let muted = |text: &str| text_styled(text.to_string(), TextStyle::sans(BODY), TEXT_MUTED);
        let mut rows = vec![text_line("People", TextStyle::sans(TITLE).semibold(), TEXT)];
        if let Err(why) = &people.library {
            rows.push(muted(&format!("The photo library cannot be opened: {why}")));
            return column(SPACE_2, rows).el();
        }
        if !people.enabled {
            rows.push(muted(
                "Face recognition is off. Switched on, the faces in your pictures are found \
                 and told apart on this computer alone, so you can name people and find \
                 their photos.",
            ));
            rows.push(
                button("Switch on", Some(Message::FacesOn(true)))
                    .kind(ButtonKind::Regular)
                    .el(),
            );
            return column(SPACE_2, rows).el();
        }
        if people.faces.is_empty() {
            rows.push(muted(if people.busy {
                "Looking for faces…"
            } else {
                "No faces found."
            }));
        }
        let small = |text: &str, message: Message| -> Element<Message> {
            button(text, Some(message)).kind(ButtonKind::Subtle).el()
        };
        for (n, face) in people.faces.iter().enumerate() {
            let naming = people
                .naming
                .as_ref()
                .filter(|naming| naming.face == face.id);
            if let Some(naming) = naming {
                let mut choices: Vec<Element<Message>> = people
                    .completions()
                    .into_iter()
                    .map(|contact| {
                        button(
                            contact.name.clone(),
                            Some(Message::NameAs(face.id, contact.id)),
                        )
                        .kind(ButtonKind::Regular)
                        .el()
                    })
                    .collect();
                let typed = naming.typed.trim();
                if !typed.is_empty() {
                    choices.push(small(
                        &format!("New contact “{typed}”"),
                        Message::NameNew(face.id),
                    ));
                }
                choices.push(small("Cancel", Message::CancelNaming));
                rows.push(
                    column(
                        SPACE_1,
                        vec![
                            text_line(
                                format!("Who is {}?", n + 1),
                                TextStyle::sans(LABEL),
                                TEXT_MUTED,
                            ),
                            text_input(naming.typed.clone(), "Name", Message::Naming)
                                .on_submit(Message::NameNew(face.id))
                                .autofocus()
                                .el(),
                            column(SPACE_1, choices).el(),
                        ],
                    )
                    .el(),
                );
                continue;
            }
            let label = people.label(face).unwrap_or_else(|| "Unknown".into());
            let mut line = vec![
                text_line(format!("{}.", n + 1), TextStyle::sans(BODY), TEXT_MUTED),
                text_line(label, TextStyle::sans(BODY), TEXT).grow(1.0),
            ];
            match face.state {
                library::faces::State::Confirmed => {
                    line.push(small("Not them", Message::NotThem(face.id)));
                }
                library::faces::State::Suggested => {
                    line.push(small("Yes", Message::Confirm(face.id)));
                    line.push(small("No", Message::Reject(face.id)));
                }
                library::faces::State::Unknown => {
                    line.push(small("Who is this?", Message::StartNaming(face.id)));
                }
            }
            rows.push(row(SPACE_1, line).cross(Cross::Center).el());
        }
        if let Some(notice) = &people.notice {
            rows.push(text_styled(
                notice.clone(),
                TextStyle::sans(LABEL),
                AMBER[3],
            ));
        }
        rows.push(
            row(
                SPACE_1,
                vec![
                    small("Switch off", Message::FacesOn(false)),
                    button(
                        if people.forgetting {
                            "Really forget all?"
                        } else {
                            "Forget all faces"
                        },
                        Some(Message::ForgetFaces),
                    )
                    .kind(if people.forgetting {
                        ButtonKind::Danger
                    } else {
                        ButtonKind::Subtle
                    })
                    .el(),
                ],
            )
            .el(),
        );
        column(SPACE_2, rows).el()
    }

    /// Nothing shown: why, and a field for a path.
    fn empty(&self) -> Element<Message> {
        let viewer = self.viewer.borrow();
        let (title, text) = match &viewer.error {
            Some(error) if viewer.album.is_some() => ("No photos", error.clone()),
            Some(error) => ("This picture cannot be shown", error.clone()),
            None if viewer.loading.is_some() => ("Reading the picture…", String::new()),
            None => (
                "No picture",
                "Open one from Files, or type its path below.".to_string(),
            ),
        };
        let mut children = vec![
            text_line(title, TextStyle::sans(HEADLINE).semibold(), TEXT),
            text_styled(text, TextStyle::sans(BODY), TEXT_MUTED).width(420.0),
        ];
        if viewer.loading.is_none() {
            children.push(
                row(
                    SPACE_2,
                    vec![
                        text_input(
                            self.typed.clone(),
                            "/home/user/photo.jpg",
                            Message::EditPath,
                        )
                        .on_submit(Message::Open)
                        .autofocus()
                        .el()
                        .grow(1.0),
                        button("Open", Some(Message::Open))
                            .kind(ButtonKind::Regular)
                            .el(),
                    ],
                )
                .cross(Cross::Center)
                .el()
                .width(420.0),
            );
        }
        column(SPACE_3, children).cross(Cross::Center).el().center()
    }
}

impl ui::App for App {
    type Message = Message;

    fn title(&self) -> String {
        let viewer = self.viewer.borrow();
        if self.overview
            && let Some((title, _)) = &viewer.album
        {
            return format!("{title} — Photos");
        }
        let name = viewer
            .path
            .as_ref()
            .and_then(|p| p.file_name())
            .map_or("Image Viewer".to_string(), |n| {
                n.to_string_lossy().into_owned()
            });
        if viewer.history.now().is_none() {
            name
        } else {
            format!("{name} •")
        }
    }

    fn size(&self) -> (u32, u32) {
        (960, 680)
    }

    fn embedded_size(&self) -> (u32, u32) {
        (440, 300)
    }

    fn update(&mut self, message: Message) {
        let mut viewer = self.viewer.borrow_mut();
        if !matches!(message, Message::Step(_) | Message::Changed) {
            viewer.discard = false;
        }
        match message {
            Message::Changed => {}
            Message::Step(forward) => viewer.step(forward),
            Message::ZoomBy(steps) => viewer.zoom_by(steps, None),
            Message::Fit => viewer.zoom_to(None, None),
            Message::Actual => viewer.zoom_to(Some(1.0), None),
            Message::Turn(turn) => viewer.turn(turn),
            Message::Crop => viewer.start_crop(),
            Message::ApplyCrop => viewer.apply_crop(),
            Message::CancelCrop => viewer.cancel_crop(),
            Message::Aspect(i) => {
                let upright = viewer.crop.is_some_and(|c| c.upright);
                viewer.set_aspect(ASPECTS[i].1, upright);
            }
            Message::Upright => {
                if let Some(crop) = viewer.crop {
                    viewer.set_aspect(crop.aspect, !crop.upright);
                }
            }
            Message::Undo => viewer.undo(),
            Message::Redo => viewer.redo(),
            Message::Reset => viewer.reset(),
            Message::Save => viewer.save(false),
            Message::SaveCopy => viewer.save(true),
            Message::Info => viewer.show_info = !viewer.show_info,
            Message::EditPath(path) => self.typed = path,
            Message::Open => {
                let typed = self.typed.trim();
                if !typed.is_empty() {
                    viewer.notice = None;
                    viewer.open(&absolute(Path::new(typed)));
                }
            }
            Message::Faces => viewer.show_faces = !viewer.show_faces,
            Message::FacesOn(on) => {
                self.people.switch(on);
                viewer.show_faces = on;
            }
            Message::ForgetFaces => self.people.forget_all(),
            Message::Confirm(face) => self.people.confirm(face),
            Message::Reject(face) => self.people.reject(face),
            Message::NotThem(face) => self.people.not_them(face),
            Message::StartNaming(face) => {
                self.people.naming = Some(people::Naming {
                    face,
                    typed: String::new(),
                });
                viewer.show_faces = true;
            }
            Message::Naming(text) => {
                if let Some(naming) = &mut self.people.naming {
                    naming.typed = text;
                }
            }
            Message::NameAs(face, contact) => self.people.name(face, contact),
            Message::NameNew(face) => self.people.name_new(face),
            Message::CancelNaming => self.people.naming = None,
            Message::Overview => self.overview = viewer.album.is_some(),
            Message::Pick(n) => {
                let picked = viewer
                    .album
                    .as_ref()
                    .and_then(|(_, photos)| photos.get(n).cloned());
                if let Some(path) = picked {
                    viewer.open(&path);
                    self.overview = false;
                }
            }
        }
        viewer.face_boxes = self.people.boxes();
        viewer.typing = self.people.naming.is_some();
    }

    fn view(&self) -> Element<Message> {
        if self.overview {
            if ui::embedded() {
                return self.overview();
            }
            return column(0.0, vec![title_bar(self.title()), self.overview()]).el();
        }
        let has = self.viewer.borrow().picture.is_some();
        let picture = if has {
            Element::new(PictureView::new(self.viewer.clone(), Message::Changed))
        } else {
            self.empty()
        };
        if ui::embedded() {
            let mut children = Vec::new();
            if self.viewer.borrow().album.is_some() {
                children.push(
                    row(0.0, vec![subtle("← All photos", Some(Message::Overview))])
                        .el()
                        .background(SURFACE)
                        .el(),
                );
            }
            children.push(picture.grow(1.0));
            children.push(self.status());
            return column(0.0, children).el();
        }
        let body = if self.viewer.borrow().show_info {
            row(0.0, vec![picture.grow(1.0), self.info()])
                .cross(Cross::Stretch)
                .el()
        } else {
            picture
        };
        let mut children = vec![title_bar(self.title()), self.toolbar(), body.grow(1.0)];
        if has {
            children.push(self.edit_bar());
        }
        children.push(self.status());
        keys(column(0.0, children).el(), self.viewer.clone())
    }

    fn tick(&mut self) -> bool {
        let mut viewer = self.viewer.borrow_mut();
        let mut changed = viewer.tick() | self.thumbs.tick();
        if let Some(picture) = &viewer.picture
            && self.people.path.as_deref() != Some(picture.path.as_path())
        {
            self.people.show(&picture.path.clone());
            changed = true;
        }
        if self.people.tick() || changed {
            viewer.face_boxes = self.people.boxes();
            viewer.typing = self.people.naming.is_some();
            changed = true;
        }
        changed
    }
}

/// The window's keys, unless a text field has the focus.
fn keys(child: Element<Message>, viewer: Rc<RefCell<Viewer>>) -> Element<Message> {
    Element::new(Keys { child, viewer })
}

struct Keys {
    child: Element<Message>,
    viewer: Rc<RefCell<Viewer>>,
}

impl Keys {
    fn message(&self, event: &Event) -> Option<Message> {
        let viewer = self.viewer.borrow();
        let cropping = viewer.crop.is_some();
        match event {
            Event::Key(Key::Left | Key::PageUp) if !cropping => Some(Message::Step(false)),
            Event::Key(Key::Right | Key::PageDown) if !cropping => Some(Message::Step(true)),
            Event::Key(Key::Enter) if cropping => Some(Message::ApplyCrop),
            Event::Key(Key::Escape) if cropping => Some(Message::CancelCrop),
            Event::Key(Key::Escape) if viewer.show_faces => Some(Message::Faces),
            Event::Text(text) => match text.as_str() {
                "+" | "=" => Some(Message::ZoomBy(1.0)),
                "-" => Some(Message::ZoomBy(-1.0)),
                "0" => Some(Message::Fit),
                "1" => Some(Message::Actual),
                "c" | "C" if !cropping => Some(Message::Crop),
                "i" | "I" => Some(Message::Info),
                "f" | "F" if !cropping => Some(Message::Faces),
                _ => None,
            },
            Event::Chord {
                modifiers,
                character,
            } if modifiers.control && !modifiers.alt => match character.to_ascii_lowercase() {
                'r' if modifiers.shift => Some(Message::Turn(Turn::LEFT)),
                'r' => Some(Message::Turn(Turn::RIGHT)),
                'z' if modifiers.shift => Some(Message::Redo),
                'z' => Some(Message::Undo),
                'y' => Some(Message::Redo),
                's' => Some(Message::SaveCopy),
                _ => None,
            },
            _ => None,
        }
    }
}

impl Widget<Message> for Keys {
    fn layout(&mut self, cx: &mut Context<Message>, path: &ui::Path, max: Size) -> Size {
        let mut child = path.clone();
        child.push(0);
        self.child.layout(cx, &child, max)
    }

    fn place(&mut self, origin: Point) {
        self.child.place(origin);
    }

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<Message>, path: &ui::Path) {
        let mut child = path.clone();
        child.push(0);
        self.child.paint(canvas, cx, &child);
    }

    fn event(&mut self, event: &Event, cx: &mut Context<Message>, path: &ui::Path) -> bool {
        if let Event::KeyCode { code, pressed } = event {
            self.viewer.borrow_mut().modifiers.update(*code, *pressed);
        }
        let mut child = path.clone();
        child.push(0);
        // A text field (the path, with nothing shown) takes its keys.
        let typing = {
            let viewer = self.viewer.borrow();
            viewer.picture.is_none() || viewer.typing
        };
        if !typing && let Some(message) = self.message(event) {
            cx.messages.push(message);
            cx.repaint = true;
            return true;
        }
        self.child.event(event, cx, &child)
    }

    fn grow(&self) -> f64 {
        self.child.grow_factor()
    }
}

/// Shows the photos `search` finds (a person's), from `first` if it is
/// one of them, else the newest.
fn open_album(viewer: &mut Viewer, search: &search::Search, first: Option<&Path>) {
    let found = library::Library::open_default_read_only()
        .map_err(|e| e.to_string())
        .and_then(|library| search::photos(&library, search, 0));
    match found {
        Ok((found, contact)) => {
            let name = contact.map_or("Photos".to_string(), |c| c.name);
            let photos: Vec<PathBuf> = found.photos.into_iter().map(|p| p.path).collect();
            let start = first
                .map(absolute)
                .filter(|f| photos.contains(f))
                .or_else(|| photos.first().cloned());
            match start {
                Some(start) => {
                    viewer.album = Some((name, photos));
                    viewer.open(&start);
                }
                None => {
                    viewer.album = Some((name.clone(), Vec::new()));
                    viewer.error = Some(format!(
                        "{name} is in no photo yet: name the face in a photo first (I, then \
                         “Who is this?”)."
                    ));
                }
            }
        }
        Err(why) => viewer.error = Some(why),
    }
}

fn main() {
    let cli = cli::Cli::parse();
    let search = search::Search {
        person: cli.person.clone(),
        contact: cli.contact,
        maybe: cli.maybe,
        words: cli.words.clone(),
        folder: cli.folder.as_deref().map(|f| absolute(Path::new(f))),
        from: cli.from.clone(),
        to: cli.to.clone(),
    };
    if cli.find {
        // Read only: the assistant's tools change no file.
        let answer = library::Library::open_default_read_only()
            .map_err(|e| e.to_string())
            .and_then(|library| search::find(&library, &search));
        match answer {
            Ok(text) => print!("{text}"),
            Err(why) => {
                eprintln!("images: {why}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let (Some(size), Some(file), Some(out)) = (cli.thumbnail, &cli.file, &cli.out) {
        let path = absolute(Path::new(file));
        if let Err(why) = headless::thumbnail(&path, &absolute(Path::new(out)), size) {
            eprintln!("images: {}: {why}", path.display());
            std::process::exit(1);
        }
        return;
    }
    if let (true, Some(file)) = (cli.describe, &cli.file) {
        let path = absolute(Path::new(file));
        match headless::describe(&path, Path::new(&cli.models)) {
            Ok(text) => print!("{text}"),
            Err(why) => {
                eprintln!("images: {}: {why}", path.display());
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(folders) = cli.index {
        let folders = folders.iter().map(|f| absolute(Path::new(f))).collect();
        if let Err(why) = index::run(folders, cli.watch, Path::new(&cli.models)) {
            eprintln!("images: {why}");
            std::process::exit(1);
        }
        return;
    }
    if let Some(file) = &cli.file
        && (cli.details || cli.turn.is_some() || cli.mirror.is_some() || cli.crop.is_some())
    {
        let path = absolute(Path::new(file));
        let answer = if cli.details {
            headless::details(&path)
        } else {
            (|| {
                let change = headless::Change {
                    mirror: cli.mirror.as_deref().map(headless::mirror).transpose()?,
                    turn: cli.turn.as_deref().map(headless::turn).transpose()?,
                    crop: cli.crop.as_deref().map(headless::ratio).transpose()?,
                };
                headless::change(&path, &change).map(|(_, said)| said)
            })()
        };
        match answer {
            Ok(text) => print!("{text}"),
            Err(why) => {
                eprintln!("images: {}: {why}", path.display());
                std::process::exit(1);
            }
        }
        return;
    }
    let mut viewer = Viewer::new();
    // A person's photos: as tiles first, unless one was asked for.
    let mut overview = false;
    if search.person.is_some() || search.contact.is_some() {
        open_album(&mut viewer, &search, cli.file.as_deref().map(Path::new));
        overview = cli.file.is_none() && viewer.album.as_ref().is_some_and(|(_, p)| !p.is_empty());
    } else if let Some(file) = &cli.file {
        viewer.open(&absolute(Path::new(file)));
    }
    let people = People::open(Path::new(&cli.models));
    let mut app = App::new(viewer, people);
    app.overview = overview;
    if let Err(error) = ui::wayland::run(app) {
        eprintln!("images: {error:?}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;
