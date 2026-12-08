//! Contacts: the people you know, kept in the library database with the
//! faces in your photos (see the `library` crate).
//!
//! A list on the left, searched as you type; the chosen person on the
//! right, to look at, change or remove; vCard files imported and
//! exported. Other programs (the image viewer naming faces, the
//! assistant) change the same database: the list is read again when it
//! changed.
//!
//! A person's picture is their face from a photo: the one the user chose
//! from their faces, else the clearest. Their card shows the newest
//! photos they are in, each opening the image viewer.

mod cli;
mod report;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::Parser;
use gallery::{Gallery, Thumbnails, gallery, thumbnail};
use gfx::TextStyle;
use gfx::palette::*;
use library::Library;
use library::contacts::{Contact, Field, Kind, NewContact};
use library::faces::Portrait;
use library::photos::{Photo, Query};
use ui::*;

/// How often to look whether another program changed the contacts.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// How many of a person's photos their card shows.
const PHOTOS: usize = 24;
/// The photos' tiles, in the window and inside another program's.
const PHOTO_TILE: f64 = 104.0;
const PHOTO_TILE_EMBEDDED: f64 = 84.0;
/// The faces' tiles, to choose a picture from.
const FACE_TILE: f64 = 76.0;

#[derive(Clone, Debug)]
enum Message {
    Query(String),
    Select(i64),
    New,
    Edit,
    Cancel,
    Save,
    Delete,
    /// Yes, delete.
    ReallyDelete,
    Name(String),
    Nickname(String),
    Birthday(String),
    Note(String),
    AddField(Kind),
    RemoveField(usize),
    FieldLabel(usize, String),
    FieldValue(usize, String),
    /// Ask for a file to import.
    StartImport,
    ImportPath(String),
    Import,
    Export,
    /// The photos the person is in, in the image viewer; also those they
    /// are only suggested in.
    ShowPhotos(bool),
    /// The card's `n`th photo, in the image viewer (with their others).
    OpenPhoto(usize),
    /// Choose the person's picture from their faces.
    ChoosePicture,
    /// This face is their picture; None: the clearest, chosen for them.
    Picture(Option<i64>),
}

/// A contact being written: new (no id) or changed.
#[derive(Clone, Debug, Default)]
struct Form {
    id: Option<i64>,
    contact: NewContact,
    problem: Option<String>,
}

struct Contacts {
    library: Result<Library, String>,
    all: Vec<Contact>,
    query: String,
    selected: Option<i64>,
    form: Option<Form>,
    deleting: bool,
    importing: Option<String>,
    notice: Option<String>,
    /// The database's change counter when last read, and when.
    seen: i64,
    looked: Instant,
    /// Each person's picture, if a face is theirs.
    portraits: HashMap<i64, Portrait>,
    /// The selected person's newest photos, and how many they are in.
    photos: Vec<Photo>,
    photo_total: usize,
    /// Their faces, while their picture is chosen.
    choosing: Option<Vec<Portrait>>,
    thumbs: Thumbnails,
}

/// "AB" for "Anna Berg".
fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    let first = |w: &str| w.chars().next().map(|c| c.to_uppercase().to_string());
    match words.as_slice() {
        [] => "?".into(),
        [one] => first(one).unwrap_or_default(),
        [one, .., last] => format!(
            "{}{}",
            first(one).unwrap_or_default(),
            first(last).unwrap_or_default()
        ),
    }
}

/// A round badge with the person's initials, its colour by their name.
fn initials_badge<M: 'static>(name: &str, size: f64) -> Element<M> {
    let colors = [BLUE[6], GREEN[6], AMBER[6], VIOLET[6], RED[6]];
    let hash = name
        .bytes()
        .fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize));
    let style = TextStyle::sans((size * 0.4) as f32).semibold();
    text_line(initials(name), style, TEXT)
        .center()
        .width(size)
        .height(size)
        .background(colors[hash % colors.len()])
        .radius(size / 2.0)
        .el()
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()))
}

impl Contacts {
    fn new(library: Result<Library, String>) -> Self {
        let mut contacts = Contacts {
            library,
            all: Vec::new(),
            query: String::new(),
            selected: None,
            form: None,
            deleting: false,
            importing: None,
            notice: None,
            seen: 0,
            looked: Instant::now(),
            portraits: HashMap::new(),
            photos: Vec::new(),
            photo_total: 0,
            choosing: None,
            thumbs: Thumbnails::new(),
        };
        contacts.reload();
        contacts
    }

    /// The person's picture: their face, else their initials.
    fn avatar<M: 'static>(&self, contact: &Contact, size: f64) -> Element<M> {
        match self.portraits.get(&contact.id) {
            Some(portrait) => {
                let face = &portrait.face;
                let key = gallery::Key::face(
                    &portrait.path,
                    [face.x, face.y, face.width, face.height],
                    size,
                );
                thumbnail(&self.thumbs, &key, size)
            }
            None => initials_badge(&contact.name, size),
        }
    }

    /// Reads the selected person's photos (and their faces, while their
    /// picture is chosen) again.
    fn load_photos(&mut self) {
        self.photos.clear();
        self.photo_total = 0;
        let (Some(id), Ok(library)) = (self.selected, &self.library) else {
            self.choosing = None;
            return;
        };
        let query = Query {
            person: Some(id),
            limit: PHOTOS,
            ..Query::default()
        };
        if let Ok(found) = library.find_photos(&query) {
            self.photos = found.photos;
            self.photo_total = found.total;
        }
        if self.choosing.is_some() {
            self.choosing = library.portraits(id).ok().filter(|all| !all.is_empty());
        }
    }

    fn reload(&mut self) {
        let Ok(library) = &self.library else { return };
        match library.contacts() {
            Ok(all) => self.all = all,
            Err(e) => self.notice = Some(format!("Cannot read the contacts: {e}")),
        }
        self.portraits = self
            .all
            .iter()
            .filter_map(|c| Some((c.id, library.portrait(c.id).ok()??)))
            .collect();
        self.seen = library.data_version().unwrap_or(0);
        if self
            .selected
            .is_some_and(|id| !self.all.iter().any(|c| c.id == id))
        {
            self.selected = None;
        }
        self.load_photos();
    }

    /// The contacts the search shows.
    fn shown(&self) -> Vec<&Contact> {
        let query = self.query.trim();
        if query.is_empty() {
            return self.all.iter().collect();
        }
        let Ok(library) = &self.library else {
            return Vec::new();
        };
        let found: Vec<i64> = library
            .find_contacts(query)
            .map(|found| found.iter().map(|c| c.id).collect())
            .unwrap_or_default();
        found
            .iter()
            .filter_map(|id| self.all.iter().find(|c| c.id == *id))
            .collect()
    }

    fn selected(&self) -> Option<&Contact> {
        self.selected
            .and_then(|id| self.all.iter().find(|c| c.id == id))
    }

    fn form(&mut self) -> Option<&mut NewContact> {
        self.form.as_mut().map(|form| &mut form.contact)
    }

    fn save(&mut self) {
        let Some(form) = self.form.as_mut() else {
            return;
        };
        let Ok(library) = &mut self.library else {
            return;
        };
        let mut contact = form.contact.clone();
        contact.name = contact.name.trim().to_string();
        contact.fields.retain(|f| !f.value.trim().is_empty());
        if contact.name.is_empty() {
            form.problem = Some("A contact needs a name.".into());
            return;
        }
        if let Some(birthday) = contact.birthday.as_deref().map(str::trim) {
            let fine = birthday.is_empty() || valid_date(birthday);
            if !fine {
                form.problem =
                    Some("Write the birthday as 1990-04-12, or --04-12 without the year.".into());
                return;
            }
            contact.birthday = (!birthday.is_empty()).then(|| birthday.to_string());
        }
        let result = match form.id {
            Some(id) => library.update_contact(id, &contact).map(|()| id),
            None => library.add_contact(&contact),
        };
        match result {
            Ok(id) => {
                self.form = None;
                self.selected = Some(id);
                self.reload();
            }
            Err(e) => form.problem = Some(format!("Cannot save: {e}")),
        }
    }

    fn import(&mut self) {
        let Some(path) = self.importing.take() else {
            return;
        };
        let Ok(library) = &mut self.library else {
            return;
        };
        let path = path.trim();
        let path = if let Some(rest) = path.strip_prefix("~/") {
            home().join(rest)
        } else {
            PathBuf::from(path)
        };
        self.notice = Some(match std::fs::read_to_string(&path) {
            Ok(text) => match report::import(library, &text) {
                Ok((0, 0)) => format!("{} holds no contacts.", path.display()),
                Ok((added, updated)) => format!("Added {added}, updated {updated}."),
                Err(e) => format!("Cannot import: {e}"),
            },
            Err(e) => format!("Cannot read {}: {e}", path.display()),
        });
        self.reload();
    }

    fn export(&mut self) {
        let path = home().join("Contacts.vcf");
        let text = library::vcard::write_all(&self.all);
        self.notice = Some(match std::fs::write(&path, text) {
            Ok(()) => format!("Wrote {} contacts to {}.", self.all.len(), path.display()),
            Err(e) => format!("Cannot write {}: {e}", path.display()),
        });
    }

    fn list(&self) -> Element<Message> {
        let shown = self.shown();
        let rows: Vec<Element<Message>> = shown
            .iter()
            .map(|contact| {
                let about = contact
                    .fields
                    .first()
                    .map(|f| f.value.clone())
                    .unwrap_or_else(|| contact.nickname.clone());
                pressable(
                    row(
                        SPACE_3,
                        vec![
                            self.avatar(contact, 32.0),
                            column(
                                0.0,
                                vec![
                                    text_line(contact.name.clone(), TextStyle::sans(BODY), TEXT),
                                    text_line(about, TextStyle::sans(LABEL), TEXT_MUTED),
                                ],
                            )
                            .el()
                            .grow(1.0),
                        ],
                    )
                    .el()
                    .padding_xy(SPACE_2, SPACE_1),
                    Some(Message::Select(contact.id)),
                )
                .selected(self.selected == Some(contact.id))
                .el()
            })
            .collect();
        let heading = match (self.query.trim().is_empty(), shown.len()) {
            (true, 0) => "No contacts yet".to_string(),
            (true, n) => format!("{n} contact{}", if n == 1 { "" } else { "s" }),
            (false, 0) => format!("No one matches “{}”", self.query.trim()),
            (false, n) => format!("{n} found"),
        };
        column(
            SPACE_2,
            vec![
                row(
                    SPACE_2,
                    vec![
                        text_input(self.query.clone(), "Search", Message::Query)
                            .autofocus()
                            .el()
                            .grow(1.0),
                        button("New", Some(Message::New))
                            .kind(ButtonKind::Primary)
                            .el(),
                    ],
                )
                .el(),
                text_line(heading, TextStyle::sans(LABEL), TEXT_MUTED).padding_xy(SPACE_2, 0.0),
                scroll(column(SPACE_1, rows).el()).el().grow(1.0),
                row(
                    SPACE_2,
                    vec![
                        button("Import…", Some(Message::StartImport))
                            .kind(ButtonKind::Subtle)
                            .el(),
                        button("Export", Some(Message::Export))
                            .kind(ButtonKind::Subtle)
                            .el(),
                    ],
                )
                .el(),
            ],
        )
        .el()
        .padding(SPACE_3)
    }

    fn card(&self, contact: &Contact) -> Element<Message> {
        let fact = |name: &str, value: String| -> Element<Message> {
            column(
                0.0,
                vec![
                    text_line(name.to_string(), TextStyle::sans(LABEL), TEXT_MUTED),
                    text_styled(value, TextStyle::sans(BODY), TEXT),
                ],
            )
            .el()
        };
        // Pressing their picture chooses another, once a face is theirs.
        let has_faces = self.portraits.contains_key(&contact.id);
        let picture = if has_faces {
            pressable(self.avatar(contact, 64.0), Some(Message::ChoosePicture))
                .radius(32.0)
                .el()
        } else {
            self.avatar(contact, 64.0)
        };
        let mut header = vec![
            text_line(
                contact.name.clone(),
                TextStyle::sans(HEADLINE).semibold(),
                TEXT,
            ),
            text_line(contact.nickname.clone(), TextStyle::sans(BODY), TEXT_MUTED),
        ];
        if has_faces && self.choosing.is_none() {
            header.push(
                button("Change picture…", Some(Message::ChoosePicture))
                    .kind(ButtonKind::Subtle)
                    .el(),
            );
        }
        let mut parts = vec![
            row(
                SPACE_4,
                vec![picture, column(SPACE_1, header).el().grow(1.0)],
            )
            .el(),
        ];
        for field in &contact.fields {
            let name = if field.label.is_empty() {
                field.kind.name().to_string()
            } else {
                format!("{} ({})", field.kind.name(), field.label)
            };
            parts.push(fact(&name, field.value.clone()));
        }
        if let Some(birthday) = &contact.birthday {
            parts.push(fact("Birthday", birthday.clone()));
        }
        if !contact.note.is_empty() {
            parts.push(fact("Note", contact.note.clone()));
        }
        if let Some(faces) = &self.choosing {
            parts.push(self.chooser(faces));
        }
        if let Ok(library) = &self.library
            && let Ok((confirmed, suggested)) = library.face_counts(contact.id)
            && confirmed + suggested > 0
        {
            let text = match suggested {
                0 => format!("In {confirmed} photos"),
                s => format!("In {confirmed} photos, maybe {s} more"),
            };
            parts.push(fact("Photos", text));
            if !self.photos.is_empty() {
                let tile = if ui::embedded() {
                    PHOTO_TILE_EMBEDDED
                } else {
                    PHOTO_TILE
                };
                let inner = Gallery::<Message>::inner(tile);
                let keys = self
                    .photos
                    .iter()
                    .map(|photo| gallery::Key::picture(&photo.path, inner))
                    .collect();
                parts.push(
                    gallery(&self.thumbs, keys, tile)
                        .on_press(Message::OpenPhoto)
                        .el(),
                );
                if self.photo_total > self.photos.len() {
                    parts.push(text_line(
                        format!(
                            "The newest {} of {}; all of them in the image viewer.",
                            self.photos.len(),
                            self.photo_total
                        ),
                        TextStyle::sans(LABEL),
                        TEXT_MUTED,
                    ));
                }
            }
            let mut buttons = Vec::new();
            if confirmed > 0 {
                buttons.push(
                    button("Show photos", Some(Message::ShowPhotos(false)))
                        .kind(ButtonKind::Regular)
                        .el(),
                );
            }
            if suggested > 0 {
                buttons.push(
                    button("With the maybes", Some(Message::ShowPhotos(true)))
                        .kind(ButtonKind::Subtle)
                        .el(),
                );
            }
            parts.push(row(SPACE_2, buttons).el());
        }
        let actions = if self.deleting {
            vec![
                text_line(
                    format!("Delete {}?", contact.name),
                    TextStyle::sans(BODY),
                    TEXT,
                )
                .grow(1.0),
                button("Delete", Some(Message::ReallyDelete))
                    .kind(ButtonKind::Danger)
                    .el(),
                button("Keep", Some(Message::Cancel)).el(),
            ]
        } else {
            vec![
                button("Edit", Some(Message::Edit))
                    .kind(ButtonKind::Primary)
                    .el(),
                button("Delete", Some(Message::Delete))
                    .kind(ButtonKind::Subtle)
                    .el(),
            ]
        };
        parts.push(row(SPACE_2, actions).el());
        scroll(column(SPACE_4, parts).el().padding(SPACE_6)).el()
    }

    /// The person's faces, to choose their picture from.
    fn chooser(&self, faces: &[Portrait]) -> Element<Message> {
        let inner = Gallery::<Message>::inner(FACE_TILE);
        let keys = faces
            .iter()
            .map(|p| {
                let f = &p.face;
                gallery::Key::face(&p.path, [f.x, f.y, f.width, f.height], inner)
            })
            .collect();
        let ids: Vec<i64> = faces.iter().map(|p| p.face.id).collect();
        let chosen = faces.iter().position(|p| p.chosen);
        let automatic = chosen.is_none();
        column(
            SPACE_3,
            vec![
                text_line("Their picture", TextStyle::sans(TITLE).semibold(), TEXT),
                text_styled(
                    if automatic {
                        "Chosen for you: the clearest of their faces. Choose another:"
                    } else {
                        "Choose another of their faces:"
                    },
                    TextStyle::sans(BODY),
                    TEXT_MUTED,
                ),
                gallery(&self.thumbs, keys, FACE_TILE)
                    .on_press(move |n| Message::Picture(Some(ids[n])))
                    .selected(chosen)
                    .el(),
                row(
                    SPACE_2,
                    vec![
                        button(
                            "Choose for me",
                            (!automatic).then_some(Message::Picture(None)),
                        )
                        .kind(ButtonKind::Regular)
                        .el(),
                        button("Done", Some(Message::Cancel)).el(),
                    ],
                )
                .el(),
            ],
        )
        .el()
        .padding(SPACE_4)
        .background(SURFACE)
        .radius(RADIUS_PANEL)
        .el()
    }

    fn editor(&self, form: &Form) -> Element<Message> {
        let c = &form.contact;
        let labelled = |name: &str, input: Element<Message>| -> Element<Message> {
            column(
                SPACE_1,
                vec![
                    text_line(name.to_string(), TextStyle::sans(LABEL), TEXT_MUTED),
                    input,
                ],
            )
            .el()
        };
        let mut parts = vec![
            text_line(
                if form.id.is_some() {
                    "Edit contact"
                } else {
                    "New contact"
                },
                TextStyle::sans(TITLE).semibold(),
                TEXT,
            ),
            labelled(
                "Name",
                text_input(c.name.clone(), "Anna Berg", Message::Name)
                    .autofocus()
                    .el(),
            ),
            labelled(
                "Nickname",
                text_input(c.nickname.clone(), "", Message::Nickname).el(),
            ),
        ];
        for (i, field) in c.fields.iter().enumerate() {
            parts.push(labelled(
                field.kind.name(),
                row(
                    SPACE_2,
                    vec![
                        text_input(field.label.clone(), "home, work…", move |t| {
                            Message::FieldLabel(i, t)
                        })
                        .el()
                        .width(110.0),
                        text_input(field.value.clone(), "", move |t| Message::FieldValue(i, t))
                            .el()
                            .grow(1.0),
                        button("×", Some(Message::RemoveField(i)))
                            .kind(ButtonKind::Subtle)
                            .el(),
                    ],
                )
                .el(),
            ));
        }
        parts.push(
            row(
                SPACE_2,
                [Kind::Email, Kind::Phone, Kind::Address, Kind::Url]
                    .into_iter()
                    .map(|kind| {
                        button(format!("+ {}", kind.name()), Some(Message::AddField(kind)))
                            .kind(ButtonKind::Subtle)
                            .el()
                    })
                    .collect(),
            )
            .el(),
        );
        parts.push(labelled(
            "Birthday",
            text_input(
                c.birthday.clone().unwrap_or_default(),
                "1990-04-12",
                Message::Birthday,
            )
            .el(),
        ));
        parts.push(labelled(
            "Note",
            text_input(c.note.clone(), "", Message::Note).el(),
        ));
        if let Some(problem) = &form.problem {
            parts.push(text_styled(problem.clone(), TextStyle::sans(BODY), RED[4]));
        }
        parts.push(
            row(
                SPACE_2,
                vec![
                    button("Save", Some(Message::Save))
                        .kind(ButtonKind::Primary)
                        .el(),
                    button("Cancel", Some(Message::Cancel)).el(),
                ],
            )
            .el(),
        );
        on_keys(
            scroll(column(SPACE_4, parts).el().padding(SPACE_6)).el(),
            |event| match event {
                Event::Key(Key::Escape) => Some(Message::Cancel),
                _ => None,
            },
        )
    }

    fn right(&self) -> Element<Message> {
        if let Err(problem) = &self.library {
            return text_styled(
                format!("The contacts cannot be opened: {problem}"),
                TextStyle::sans(BODY),
                TEXT_MUTED,
            )
            .padding(SPACE_6);
        }
        if let Some(path) = &self.importing {
            return column(
                SPACE_3,
                vec![
                    text_line("Import contacts", TextStyle::sans(TITLE).semibold(), TEXT),
                    text_styled(
                        "The vCard file (.vcf) to read, from a phone or another program:",
                        TextStyle::sans(BODY),
                        TEXT_MUTED,
                    ),
                    text_input(path.clone(), "/home/you/contacts.vcf", Message::ImportPath)
                        .on_submit(Message::Import)
                        .autofocus()
                        .el(),
                    row(
                        SPACE_2,
                        vec![
                            button("Import", Some(Message::Import))
                                .kind(ButtonKind::Primary)
                                .el(),
                            button("Cancel", Some(Message::Cancel)).el(),
                        ],
                    )
                    .el(),
                ],
            )
            .el()
            .padding(SPACE_6);
        }
        if let Some(form) = &self.form {
            return self.editor(form);
        }
        match self.selected() {
            Some(contact) => self.card(contact),
            None => text_styled(
                "Choose someone on the left, or add someone new.",
                TextStyle::sans(BODY),
                TEXT_MUTED,
            )
            .center(),
        }
    }
}

/// `YYYY-MM-DD` or `--MM-DD`, with a month and day that can be.
fn valid_date(text: &str) -> bool {
    let (year, rest) = match text.strip_prefix("--") {
        Some(rest) => (true, rest),
        None => match text.split_once('-') {
            Some((y, rest)) => (y.len() == 4 && y.parse::<u32>().is_ok(), rest),
            None => return false,
        },
    };
    let Some((m, d)) = rest.split_once('-') else {
        return false;
    };
    let (Ok(m), Ok(d)) = (m.parse::<u32>(), d.parse::<u32>()) else {
        return false;
    };
    year && (1..=12).contains(&m) && (1..=31).contains(&d)
}

impl App for Contacts {
    type Message = Message;

    fn title(&self) -> String {
        match self.selected() {
            Some(contact) if self.form.is_none() => format!("{} — Contacts", contact.name),
            _ => "Contacts".into(),
        }
    }

    fn size(&self) -> (u32, u32) {
        (820, 600)
    }

    fn embedded_size(&self) -> (u32, u32) {
        (460, 320)
    }

    fn update(&mut self, message: Message) {
        match message {
            Message::Query(text) => self.query = text,
            Message::Select(id) => {
                self.selected = Some(id);
                self.form = None;
                self.deleting = false;
                self.importing = None;
                self.notice = None;
                self.choosing = None;
                self.load_photos();
            }
            Message::New => {
                self.form = Some(Form::default());
                self.importing = None;
                self.deleting = false;
            }
            Message::Edit => {
                if let Some(contact) = self.selected().cloned() {
                    self.form = Some(Form {
                        id: Some(contact.id),
                        contact: NewContact {
                            uid: contact.uid,
                            name: contact.name,
                            nickname: contact.nickname,
                            birthday: contact.birthday,
                            note: contact.note,
                            fields: contact.fields,
                        },
                        problem: None,
                    });
                }
            }
            Message::Cancel => {
                self.form = None;
                self.deleting = false;
                self.importing = None;
                self.choosing = None;
            }
            Message::Save => self.save(),
            Message::Delete => self.deleting = true,
            Message::ReallyDelete => {
                if let (Some(id), Ok(library)) = (self.selected, &mut self.library) {
                    if let Err(e) = library.delete_contact(id) {
                        self.notice = Some(format!("Cannot delete: {e}"));
                    }
                    self.selected = None;
                    self.deleting = false;
                    self.reload();
                }
            }
            Message::Name(t) => {
                if let Some(c) = self.form() {
                    c.name = t;
                }
            }
            Message::Nickname(t) => {
                if let Some(c) = self.form() {
                    c.nickname = t;
                }
            }
            Message::Birthday(t) => {
                if let Some(c) = self.form() {
                    c.birthday = Some(t);
                }
            }
            Message::Note(t) => {
                if let Some(c) = self.form() {
                    c.note = t;
                }
            }
            Message::AddField(kind) => {
                if let Some(c) = self.form() {
                    c.fields.push(Field {
                        kind,
                        label: String::new(),
                        value: String::new(),
                    });
                }
            }
            Message::RemoveField(i) => {
                if let Some(c) = self.form()
                    && i < c.fields.len()
                {
                    c.fields.remove(i);
                }
            }
            Message::FieldLabel(i, t) => {
                if let Some(f) = self.form().and_then(|c| c.fields.get_mut(i)) {
                    f.label = t;
                }
            }
            Message::FieldValue(i, t) => {
                if let Some(f) = self.form().and_then(|c| c.fields.get_mut(i)) {
                    f.value = t;
                }
            }
            Message::StartImport => {
                self.importing = Some(String::new());
                self.form = None;
            }
            Message::ImportPath(t) => self.importing = Some(t),
            Message::Import => self.import(),
            Message::Export => self.export(),
            Message::ShowPhotos(maybe) => {
                if let Some(id) = self.selected {
                    let mut command = std::process::Command::new("images");
                    command.arg(format!("--contact={id}"));
                    if maybe {
                        command.arg("--maybe");
                    }
                    if let Err(e) = command.spawn() {
                        self.notice = Some(format!("Cannot open the image viewer: {e}"));
                    }
                }
            }
            Message::OpenPhoto(n) => {
                if let (Some(id), Some(photo)) = (self.selected, self.photos.get(n)) {
                    let opened = std::process::Command::new("images")
                        .arg(format!("--contact={id}"))
                        .arg("--")
                        .arg(&photo.path)
                        .spawn();
                    if let Err(e) = opened {
                        self.notice = Some(format!("Cannot open the image viewer: {e}"));
                    }
                }
            }
            Message::ChoosePicture => {
                self.choosing = Some(Vec::new());
                self.load_photos();
            }
            Message::Picture(face) => {
                if let (Some(id), Ok(library)) = (self.selected, &mut self.library) {
                    if let Err(e) = library.set_contact_face(id, face) {
                        self.notice = Some(format!("Cannot change the picture: {e}"));
                    }
                    self.reload();
                }
            }
        }
    }

    fn tick(&mut self) -> bool {
        let made = self.thumbs.tick();
        if self.looked.elapsed() < LOOK_AGAIN {
            return made;
        }
        self.looked = Instant::now();
        let changed = match &self.library {
            Ok(library) => library.data_version().is_ok_and(|v| v != self.seen),
            Err(_) => false,
        };
        if changed && self.form.is_none() {
            self.reload();
        }
        changed || made
    }

    fn view(&self) -> Element<Message> {
        if ui::embedded() {
            return match self.selected() {
                Some(contact) => self.card(contact),
                None => self.list(),
            };
        }
        let mut left = vec![self.list().grow(1.0)];
        if let Some(notice) = &self.notice {
            left.push(
                text_styled(notice.clone(), TextStyle::sans(LABEL), TEXT_MUTED)
                    .padding_xy(SPACE_3, SPACE_2),
            );
        }
        column(
            0.0,
            vec![
                title_bar(self.title()),
                row(
                    0.0,
                    vec![column(0.0, left).el().width(300.0), self.right().grow(1.0)],
                )
                .el()
                .grow(1.0),
            ],
        )
        .el()
    }
}

fn main() {
    let cli = cli::Cli::parse();
    // Looking up and exporting only read: the assistant's tools run
    // where no file may be changed.
    let reading = || Library::open_default_read_only().map_err(|e| e.to_string());
    let opened = || Library::open_default().map_err(|e| e.to_string());
    let text = |result: Result<String, String>| match result {
        Ok(text) => print!("{text}"),
        Err(why) => {
            eprintln!("contacts: {why}");
            std::process::exit(1);
        }
    };
    if let Some(name) = &cli.find {
        text(reading().and_then(|l| report::find(&l, name)));
        return;
    }
    if cli.list {
        text(reading().and_then(|l| report::list(&l)));
        return;
    }
    if let Some(file) = &cli.import {
        text(opened().and_then(|mut l| {
            let content = std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
            let (added, updated) = report::import(&mut l, &content)?;
            Ok(format!("Added {added}, updated {updated}.\n"))
        }));
        return;
    }
    if let Some(file) = &cli.export {
        text(reading().and_then(|l| {
            let all = l.contacts().map_err(|e| e.to_string())?;
            std::fs::write(file, library::vcard::write_all(&all))
                .map_err(|e| format!("{file}: {e}"))?;
            Ok(format!("Wrote {} contacts to {file}.\n", all.len()))
        }));
        return;
    }
    let mut app = Contacts::new(opened());
    if let Some(name) = &cli.name
        && let Ok(library) = &app.library
    {
        app.selected = library
            .find_contacts(name)
            .ok()
            .and_then(|found| found.first().map(|c| c.id));
        if app.selected.is_none() {
            app.query = name.clone();
        }
    }
    if let Err(error) = ui::wayland::run(app) {
        eprintln!("contacts: {error:?}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw(app: &Contacts, name: &str) {
        let (width, height) = app.size();
        let pixels = render(
            app,
            Size::new(width as f64, height as f64),
            &mut Fonts::new(),
            &mut State::default(),
        );
        assert_eq!(pixels.len(), (width * height * 4) as usize);
        if let Ok(dir) = std::env::var("UI_PNG_DIR") {
            let file = std::fs::File::create(format!("{dir}/{name}.png")).unwrap();
            let mut encoder = png::Encoder::new(file, width, height);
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
    fn people_are_added_found_changed_and_removed() {
        let mut app = Contacts::new(Library::in_memory().map_err(|e| e.to_string()));
        draw(&app, "contacts-empty");
        app.update(Message::New);
        app.update(Message::Save);
        assert!(
            app.form.as_ref().unwrap().problem.is_some(),
            "a name is needed"
        );
        app.update(Message::Name("Anna Berg".into()));
        app.update(Message::AddField(Kind::Email));
        app.update(Message::FieldValue(0, "anna@example.org".into()));
        app.update(Message::FieldLabel(0, "home".into()));
        app.update(Message::AddField(Kind::Phone));
        app.update(Message::Birthday("1990-13-01".into()));
        app.update(Message::Save);
        assert!(
            app.form.as_ref().unwrap().problem.is_some(),
            "no 13th month"
        );
        app.update(Message::Birthday("1990-04-12".into()));
        app.update(Message::Save);
        assert!(app.form.is_none());
        let anna = app.selected().unwrap().clone();
        assert_eq!(anna.fields.len(), 1, "the empty phone is dropped");
        assert_eq!(app.title(), "Anna Berg — Contacts");
        draw(&app, "contacts-card");
        app.update(Message::New);
        app.update(Message::Name("Ben Ode".into()));
        app.update(Message::Save);
        app.update(Message::Query("ann".into()));
        assert_eq!(app.shown().len(), 1);
        app.update(Message::Select(anna.id));
        app.update(Message::Edit);
        app.update(Message::Nickname("Annie".into()));
        draw(&app, "contacts-edit");
        app.update(Message::Save);
        assert_eq!(app.selected().unwrap().nickname, "Annie");
        app.update(Message::Delete);
        app.update(Message::ReallyDelete);
        assert!(app.selected.is_none());
        assert_eq!(app.all.len(), 1);
        app.update(Message::Query(String::new()));
        draw(&app, "contacts-list");
    }

    /// A picture `width` by `height` of one colour, at `path`.
    fn picture(path: &std::path::Path, width: u32, height: u32, rgb: [u8; 3]) {
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(file, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let pixels: Vec<u8> = (0..width * height).flat_map(|_| rgb).collect();
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();
    }

    #[test]
    fn a_persons_card_shows_their_photos_and_their_face_as_their_picture() {
        use library::faces::NewFace;
        use library::photos::FileState;
        let dir = std::env::temp_dir().join(format!("contacts-photos-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut library = Library::in_memory().unwrap();
        let anna = library
            .add_contact(&NewContact::named("Anna Berg"))
            .unwrap();
        library.add_contact(&NewContact::named("Ben Ode")).unwrap();
        // Anna in three photos: a small face, a large one, a middling one.
        let mut faces = Vec::new();
        for (n, (side, rgb)) in [
            (20.0, [200, 60, 60]),
            (90.0, [60, 160, 60]),
            (50.0, [60, 90, 200]),
        ]
        .into_iter()
        .enumerate()
        {
            let path = dir.join(format!("{n}.png"));
            picture(&path, 240, 160, rgb);
            let (photo, _) = library.record_file(&FileState::of(&path).unwrap()).unwrap();
            let face = NewFace {
                x: 60.0,
                y: 40.0,
                width: side,
                height: side,
                landmarks: [(0.0, 0.0); 5],
                embedding: vec![1.0; 128],
                score: 0.95,
            };
            let id = library.set_faces(photo, &[face], "test").unwrap()[0];
            library.confirm_face(id, anna).unwrap();
            faces.push(id);
        }
        let mut app = Contacts::new(Ok(library));
        app.thumbs = Thumbnails::with_cache(None);
        // Her picture: the largest face, chosen for her; Ben's: initials.
        assert_eq!(app.portraits[&anna].face.id, faces[1]);
        assert!(!app.portraits[&anna].chosen);
        assert_eq!(app.portraits.len(), 1);
        app.update(Message::Select(anna));
        assert_eq!((app.photos.len(), app.photo_total), (3, 3));
        let render_all = |app: &Contacts, name: &str| {
            draw(app, name);
            app.thumbs.settle(Duration::from_secs(10));
            draw(app, name);
        };
        render_all(&app, "contacts-photos");
        // Choosing another: her faces, none marked chosen.
        app.update(Message::ChoosePicture);
        let choosing = app.choosing.clone().unwrap();
        assert_eq!(choosing.len(), 3);
        assert!(choosing.iter().all(|p| !p.chosen));
        app.update(Message::Picture(Some(faces[0])));
        assert_eq!(app.portraits[&anna].face.id, faces[0]);
        assert!(app.portraits[&anna].chosen);
        let marked: Vec<i64> = app
            .choosing
            .as_ref()
            .unwrap()
            .iter()
            .filter(|p| p.chosen)
            .map(|p| p.face.id)
            .collect();
        assert_eq!(marked, [faces[0]]);
        render_all(&app, "contacts-choose-picture");
        // Chosen for her again; done.
        app.update(Message::Picture(None));
        assert_eq!(app.portraits[&anna].face.id, faces[1]);
        app.update(Message::Cancel);
        assert!(app.choosing.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn initials_and_dates() {
        assert_eq!(initials("Anna Maria Berg"), "AB");
        assert_eq!(initials("cleo"), "C");
        assert_eq!(initials(""), "?");
        assert!(valid_date("1990-04-12") && valid_date("--12-31"));
        assert!(!valid_date("1990-4") && !valid_date("90-04-12") && !valid_date("--13-01"));
    }
}
