//! Who is in the picture shown: its faces from the photo library, the
//! names the user gave them, and the library's suggestions for the user
//! to confirm or reject. Nothing is said to be someone without the user.
//!
//! A picture not in the library yet, or changed, is indexed on a thread
//! of its own (and its faces looked for, if face recognition is on), as
//! `images --index` would; the faces show once that is done.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use library::Library;
use library::contacts::{Contact, NewContact};
use library::faces::{Face, State};

use crate::index;

/// A face to draw over the picture, in its pixels the right way up.
#[derive(Clone, Debug, PartialEq)]
pub struct FaceBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// The name, with a question mark if only suggested.
    pub label: Option<String>,
    pub state: State,
}

/// A face being named.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Naming {
    pub face: i64,
    pub typed: String,
}

/// The thread that indexes pictures the viewer shows.
struct Worker {
    ask: Sender<PathBuf>,
    answers: Receiver<(PathBuf, Result<(), String>)>,
}

impl Worker {
    fn start(models: PathBuf) -> Self {
        let (ask, asked) = channel::<PathBuf>();
        let (tell, answers) = channel();
        std::thread::spawn(move || {
            let mut library = match Library::open_default() {
                Ok(library) => library,
                Err(e) => {
                    for path in asked {
                        let _ = tell.send((path, Err(e.to_string())));
                    }
                    return;
                }
            };
            let mut faces: Option<Result<index::Faces, String>> = None;
            for path in asked {
                let result = analyse(&mut library, &path, &mut faces, &models);
                if tell.send((path, result)).is_err() {
                    return;
                }
            }
        });
        Worker { ask, answers }
    }
}

/// Indexes the picture at `path`, and looks for its faces if face
/// recognition is on and they were not looked for yet. The networks are
/// loaded from `models` into `faces` when first needed.
pub fn analyse(
    library: &mut Library,
    path: &Path,
    faces: &mut Option<Result<index::Faces, String>>,
    models: &Path,
) -> Result<(), String> {
    let (id, _) = index::record(library, path)?;
    if !library.faces_enabled().map_err(|e| e.to_string())? {
        return Ok(());
    }
    let photo = library
        .photo(id)
        .map_err(|e| e.to_string())?
        .ok_or("the photo went")?;
    if photo.faces_by.is_some() {
        return Ok(());
    }
    match faces.get_or_insert_with(|| index::Faces::open(models)) {
        Ok(networks) => index::look_for_faces(library, networks, id, path).map(drop),
        Err(why) => Err(format!("no face recognition: {why}")),
    }
}

pub struct People {
    pub library: Result<Library, String>,
    /// Whether face recognition is on.
    pub enabled: bool,
    /// The picture shown, and its id in the library once known.
    pub path: Option<PathBuf>,
    pub photo: Option<i64>,
    /// Its faces, from left to right.
    pub faces: Vec<Face>,
    /// The names of the people the faces are, or may be.
    pub names: HashMap<i64, String>,
    pub naming: Option<Naming>,
    /// Being indexed.
    pub busy: bool,
    /// Asked to forget every face: once more to do it.
    pub forgetting: bool,
    pub notice: Option<String>,
    worker: Option<Worker>,
    seen: i64,
}

impl People {
    /// The user's library, its pictures indexed with the networks in
    /// `models`.
    pub fn open(models: &Path) -> Self {
        let library = Library::open_default().map_err(|e| e.to_string());
        let mut people = People::with(library);
        people.worker = Some(Worker::start(models.to_path_buf()));
        people
    }

    /// With `library`, indexing nothing by itself (for tests).
    pub fn with(library: Result<Library, String>) -> Self {
        let enabled = library
            .as_ref()
            .is_ok_and(|l| l.faces_enabled().unwrap_or(false));
        People {
            library,
            enabled,
            path: None,
            photo: None,
            faces: Vec::new(),
            names: HashMap::new(),
            naming: None,
            busy: false,
            forgetting: false,
            notice: None,
            worker: None,
            seen: 0,
        }
    }

    /// The picture at `path` is shown now.
    pub fn show(&mut self, path: &Path) {
        if self.path.as_deref() == Some(path) {
            return;
        }
        self.path = Some(path.to_path_buf());
        self.naming = None;
        self.forgetting = false;
        self.notice = None;
        self.reload();
        if let Some(worker) = &self.worker {
            self.busy = worker.ask.send(path.to_path_buf()).is_ok();
        }
    }

    /// Reads the shown picture's faces again.
    pub fn reload(&mut self) {
        self.faces.clear();
        self.photo = None;
        let Ok(library) = &self.library else { return };
        self.seen = library.data_version().unwrap_or(0);
        self.enabled = library.faces_enabled().unwrap_or(false);
        let Some(path) = &self.path else { return };
        let Ok(Some(photo)) = library.photo_by_path(path) else {
            return;
        };
        self.photo = Some(photo.id);
        if !self.enabled {
            return;
        }
        let mut faces = library.faces_in(photo.id).unwrap_or_default();
        faces.sort_by(|a, b| a.x.total_cmp(&b.x));
        for contact in faces.iter().filter_map(|f| f.contact) {
            if let Ok(Some(found)) = library.contact(contact) {
                self.names.insert(contact, found.name);
            }
        }
        self.faces = faces;
    }

    /// Looks at the indexing thread, and at other programs' changes;
    /// whether anything changed.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        let answers: Vec<_> = self
            .worker
            .as_ref()
            .map(|worker| worker.answers.try_iter().collect())
            .unwrap_or_default();
        {
            for (path, result) in answers {
                if self.path.as_deref() == Some(&path) {
                    self.busy = false;
                    if let Err(why) = result {
                        self.notice = Some(why);
                    }
                    self.reload();
                    changed = true;
                }
            }
        }
        let version = match &self.library {
            Ok(library) => library.data_version().unwrap_or(0),
            Err(_) => return changed,
        };
        if version != self.seen && self.naming.is_none() {
            self.reload();
            changed = true;
        }
        changed
    }

    /// What to draw over the picture.
    pub fn boxes(&self) -> Vec<FaceBox> {
        self.faces
            .iter()
            .map(|face| FaceBox {
                x: face.x,
                y: face.y,
                width: face.width,
                height: face.height,
                label: self.label(face),
                state: face.state,
            })
            .collect()
    }

    /// "Anna", "Anna?", or nothing for a face no one is named for.
    pub fn label(&self, face: &Face) -> Option<String> {
        let name = self.names.get(&face.contact?)?;
        Some(match face.state {
            State::Suggested => format!("{name}?"),
            _ => name.clone(),
        })
    }

    /// Contacts whose name starts like what is typed, for naming.
    pub fn completions(&self) -> Vec<Contact> {
        let (Some(naming), Ok(library)) = (&self.naming, &self.library) else {
            return Vec::new();
        };
        if naming.typed.trim().is_empty() {
            return Vec::new();
        }
        let mut found = library
            .find_contacts(naming.typed.trim())
            .unwrap_or_default();
        found.truncate(4);
        found
    }

    fn act(&mut self, what: impl FnOnce(&mut Library) -> library::Result<()>) {
        if let Ok(library) = &mut self.library
            && let Err(e) = what(library)
        {
            self.notice = Some(e.to_string());
        }
        self.reload();
    }

    pub fn switch(&mut self, on: bool) {
        self.act(|library| library.set_faces_enabled(on));
        // Switched on: the faces of the picture shown are looked for.
        if on && let (Some(worker), Some(path)) = (&self.worker, &self.path) {
            self.busy = worker.ask.send(path.clone()).is_ok();
        }
    }

    pub fn forget_all(&mut self) {
        if !self.forgetting {
            self.forgetting = true;
            return;
        }
        self.forgetting = false;
        self.act(|library| {
            library.forget_all_faces()?;
            library.set_faces_enabled(false)
        });
        self.notice = Some("Every face is forgotten, and face recognition is off.".into());
    }

    pub fn confirm(&mut self, face: i64) {
        let Some(contact) = self.face(face).and_then(|f| f.contact) else {
            return;
        };
        self.act(|library| library.confirm_face(face, contact));
    }

    pub fn reject(&mut self, face: i64) {
        let Some(contact) = self.face(face).and_then(|f| f.contact) else {
            return;
        };
        self.act(|library| library.reject_face(face, contact));
    }

    pub fn not_them(&mut self, face: i64) {
        self.act(|library| library.unassign_face(face));
    }

    /// Face `face` is contact `contact`; if it was unknown, so are the
    /// faces like it (its cluster).
    pub fn name(&mut self, face: i64, contact: i64) {
        self.naming = None;
        let cluster = self
            .face(face)
            .filter(|f| f.state == State::Unknown)
            .and_then(|f| f.cluster);
        let mut more = 0;
        self.act(|library| {
            match cluster {
                Some(cluster) => {
                    let named = library.name_cluster(cluster, contact)?;
                    more = named.confirmed.len() + named.to_review.len();
                    // The face named is theirs, however unlike the rest.
                    if !named.confirmed.contains(&face) {
                        library.confirm_face(face, contact)?;
                    }
                }
                None => library.confirm_face(face, contact)?,
            }
            Ok(())
        });
        if more > 1 {
            self.notice = Some(format!(
                "Named in {} other photos too; see their suggestions there.",
                more - 1
            ));
        }
    }

    /// Face `face` is someone new, named as typed.
    pub fn name_new(&mut self, face: i64) {
        let Some(typed) = self.naming.as_ref().map(|n| n.typed.trim().to_string()) else {
            return;
        };
        if typed.is_empty() {
            return;
        }
        let added = match &mut self.library {
            Ok(library) => library.add_contact(&NewContact::named(&typed)),
            Err(_) => return,
        };
        match added {
            Ok(contact) => self.name(face, contact),
            Err(e) => self.notice = Some(e.to_string()),
        }
    }

    fn face(&self, id: i64) -> Option<&Face> {
        self.faces.iter().find(|f| f.id == id)
    }
}
