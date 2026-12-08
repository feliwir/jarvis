//! The faces in photos, and who they are.
//!
//! A face is described by numbers (an embedding, compared by cosine
//! similarity) from a face recognition network. Who it is goes in three
//! steps, the user always having the last word:
//!
//! - **suggested**: it is like the faces confirmed as someone's (the
//!   mean of its [`TOP`] best likenesses among theirs at least
//!   [`SUGGEST`]), not like those of anyone they rejected for it;
//! - **confirmed**: the user said so;
//! - **unknown**: like no one known. Unknown faces alike (at least
//!   [`LINK`]) form a *cluster*, probably one person, so naming one face
//!   names them all ([`Library::name_cluster`]).
//!
//! Nothing is ever confirmed without the user.

use std::collections::HashMap;
use std::path::PathBuf;

use rusqlite::{OptionalExtension, params};

use crate::{Library, Result};

/// The likeness from which a face is suggested as someone's (SFace's
/// threshold for one person).
pub const SUGGEST: f32 = 0.363;
/// The likeness from which unknown faces are taken to be one person's.
pub const LINK: f32 = 0.5;
/// How many of a person's faces a new one is compared with, at best.
pub const TOP: usize = 3;
/// The setting that says whether face recognition is on.
const FACES_SETTING: &str = "faces";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Unknown,
    Suggested,
    Confirmed,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            State::Unknown => "unknown",
            State::Suggested => "suggested",
            State::Confirmed => "confirmed",
        }
    }

    fn parse(text: &str) -> State {
        match text {
            "suggested" => State::Suggested,
            "confirmed" => State::Confirmed,
            _ => State::Unknown,
        }
    }
}

/// A face found, to be added.
#[derive(Clone, Debug, PartialEq)]
pub struct NewFace {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub landmarks: [(f32, f32); 5],
    pub embedding: Vec<f32>,
    /// How sure the detector was.
    pub score: f32,
}

/// A face in the library.
#[derive(Clone, Debug, PartialEq)]
pub struct Face {
    pub id: i64,
    pub photo: i64,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub landmarks: [(f32, f32); 5],
    pub embedding: Vec<f32>,
    pub score: f32,
    /// Who it is (confirmed), or may be (suggested).
    pub contact: Option<i64>,
    pub state: State,
    /// How alike the suggested person's faces it is.
    pub suggestion_score: Option<f32>,
    /// Its cluster, if unknown.
    pub cluster: Option<i64>,
}

/// Unknown faces probably of one person.
#[derive(Clone, Debug, PartialEq)]
pub struct Cluster {
    pub id: i64,
    /// Its faces, the surest detections first.
    pub faces: Vec<i64>,
}

/// What naming a cluster did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Named {
    /// Faces confirmed as the person's.
    pub confirmed: Vec<i64>,
    /// Faces less like the rest: suggested, for the user to look at.
    pub to_review: Vec<i64>,
}

fn to_blob(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn from_blob(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect()
}

/// The cosine of two embeddings.
pub fn similarity(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na = a.iter().map(|v| v * v).sum::<f32>().sqrt();
    let nb = b.iter().map(|v| v * v).sum::<f32>().sqrt();
    if na > 0.0 && nb > 0.0 {
        dot / (na * nb)
    } else {
        0.0
    }
}

const COLUMNS: &str = "id, photo, x, y, width, height, landmarks, embedding, score, contact, state,
     suggestion_score, cluster";

/// [`COLUMNS`] of the table called `f`.
fn f_columns() -> String {
    COLUMNS
        .split(", ")
        .map(|c| format!("f.{}", c.trim()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A face shown as a person's picture, and the photo it is in.
#[derive(Clone, Debug, PartialEq)]
pub struct Portrait {
    pub face: Face,
    pub path: PathBuf,
    /// The user chose it (rather than it being picked for them).
    pub chosen: bool,
}

fn row_face(row: &rusqlite::Row<'_>) -> Result<Face> {
    let landmarks = from_blob(&row.get::<_, Vec<u8>>(6)?);
    let mut points = [(0.0, 0.0); 5];
    for (i, point) in points.iter_mut().enumerate() {
        if let (Some(&x), Some(&y)) = (landmarks.get(2 * i), landmarks.get(2 * i + 1)) {
            *point = (x, y);
        }
    }
    Ok(Face {
        id: row.get(0)?,
        photo: row.get(1)?,
        x: row.get(2)?,
        y: row.get(3)?,
        width: row.get(4)?,
        height: row.get(5)?,
        landmarks: points,
        embedding: from_blob(&row.get::<_, Vec<u8>>(7)?),
        score: row.get(8)?,
        contact: row.get(9)?,
        state: State::parse(&row.get::<_, String>(10)?),
        suggestion_score: row.get(11)?,
        cluster: row.get(12)?,
    })
}

/// The people's confirmed faces' embeddings, by contact.
type Known = HashMap<i64, Vec<Vec<f32>>>;

/// The likeliest person for `embedding`, not one of `rejected`, and how
/// alike: the mean of its best [`TOP`] likenesses among theirs.
fn likeliest(known: &Known, embedding: &[f32], rejected: &[i64]) -> Option<(i64, f32)> {
    known
        .iter()
        .filter(|(contact, _)| !rejected.contains(contact))
        .map(|(&contact, faces)| {
            let mut likenesses: Vec<f32> = faces.iter().map(|f| similarity(f, embedding)).collect();
            likenesses.sort_by(|a, b| b.total_cmp(a));
            let best = &likenesses[..likenesses.len().min(TOP)];
            (contact, best.iter().sum::<f32>() / best.len().max(1) as f32)
        })
        .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)))
}

impl Library {
    /// The faces in photo `photo`, left to right.
    pub fn faces_in(&self, photo: i64) -> Result<Vec<Face>> {
        let mut statement = self.db.prepare(&format!(
            "SELECT {COLUMNS} FROM faces WHERE photo = ?1 ORDER BY x, id"
        ))?;
        statement.query_map([photo], row_face)?.collect()
    }

    pub fn face(&self, id: i64) -> Result<Option<Face>> {
        self.db
            .query_row(
                &format!("SELECT {COLUMNS} FROM faces WHERE id = ?1"),
                [id],
                row_face,
            )
            .optional()
    }

    /// The faces of contact `contact` in `state`, the newest photos first.
    pub fn faces_of(&self, contact: i64, state: State) -> Result<Vec<Face>> {
        let mut statement = self.db.prepare(&format!(
            "SELECT {} FROM faces f JOIN photos p ON p.id = f.photo
             WHERE f.contact = ?1 AND f.state = ?2
             ORDER BY coalesce(p.taken, datetime(p.mtime, 'unixepoch')) DESC, f.id",
            f_columns()
        ))?;
        statement
            .query_map(params![contact, state.as_str()], row_face)?
            .collect()
    }

    /// Replaces photo `photo`'s faces by `faces`, found by `model`, and
    /// says who they may be. Their ids, in order.
    pub fn set_faces(&mut self, photo: i64, faces: &[NewFace], model: &str) -> Result<Vec<i64>> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM faces WHERE photo = ?1", [photo])?;
        let mut ids = Vec::with_capacity(faces.len());
        for face in faces {
            let landmarks: Vec<f32> = face.landmarks.iter().flat_map(|&(x, y)| [x, y]).collect();
            tx.execute(
                "INSERT INTO faces (photo, x, y, width, height, landmarks, embedding, score)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    photo,
                    face.x,
                    face.y,
                    face.width,
                    face.height,
                    to_blob(&landmarks),
                    to_blob(&face.embedding),
                    face.score
                ],
            )?;
            ids.push(tx.last_insert_rowid());
        }
        tx.execute(
            "UPDATE photos SET faces_by = ?2 WHERE id = ?1",
            params![photo, model],
        )?;
        tx.commit()?;
        self.suggest(&ids)?;
        Ok(ids)
    }

    fn known(&self) -> Result<Known> {
        let mut known = Known::new();
        let mut statement = self
            .db
            .prepare("SELECT contact, embedding FROM faces WHERE state = 'confirmed' AND contact IS NOT NULL")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        for row in rows {
            let (contact, embedding) = row?;
            known
                .entry(contact)
                .or_default()
                .push(from_blob(&embedding));
        }
        Ok(known)
    }

    fn rejected(&self, face: i64) -> Result<Vec<i64>> {
        let mut statement = self
            .db
            .prepare_cached("SELECT contact FROM face_rejections WHERE face = ?1")?;
        statement.query_map([face], |row| row.get(0))?.collect()
    }

    /// Says who faces `ids` (not confirmed) may be; those like no one go
    /// to the cluster of unknown faces like them, or start one.
    fn suggest(&mut self, ids: &[i64]) -> Result<()> {
        let known = self.known()?;
        let unknown: Vec<Face> = {
            let mut statement = self.db.prepare(&format!(
                "SELECT {COLUMNS} FROM faces WHERE state = 'unknown' AND cluster IS NOT NULL"
            ))?;
            statement.query_map([], row_face)?.collect::<Result<_>>()?
        };
        let mut clustered: Vec<(i64, Vec<f32>, i64)> = unknown
            .into_iter()
            .map(|f| (f.id, f.embedding, f.cluster.unwrap_or(f.id)))
            .collect();
        let tx = self.db.transaction()?;
        for &id in ids {
            let Some(face) = tx
                .query_row(
                    &format!("SELECT {COLUMNS} FROM faces WHERE id = ?1"),
                    [id],
                    row_face,
                )
                .optional()?
            else {
                continue;
            };
            if face.state == State::Confirmed {
                continue;
            }
            let rejected: Vec<i64> = {
                let mut statement =
                    tx.prepare_cached("SELECT contact FROM face_rejections WHERE face = ?1")?;
                statement
                    .query_map([id], |row| row.get(0))?
                    .collect::<Result<_>>()?
            };
            match likeliest(&known, &face.embedding, &rejected) {
                Some((contact, score)) if score >= SUGGEST => {
                    tx.execute(
                        "UPDATE faces SET state = 'suggested', contact = ?2, suggestion_score = ?3,
                         cluster = NULL WHERE id = ?1",
                        params![id, contact, score],
                    )?;
                    clustered.retain(|(other, _, _)| *other != id);
                }
                _ => {
                    // The clusters it is like become one, under the
                    // smallest id.
                    clustered.retain(|(other, _, _)| *other != id);
                    let like: Vec<i64> = clustered
                        .iter()
                        .filter(|(_, e, _)| similarity(e, &face.embedding) >= LINK)
                        .map(|(_, _, c)| *c)
                        .collect();
                    let cluster = like.iter().copied().min().unwrap_or(id).min(id);
                    for &old in &like {
                        if old != cluster {
                            tx.execute(
                                "UPDATE faces SET cluster = ?2 WHERE cluster = ?1",
                                [old, cluster],
                            )?;
                            for entry in &mut clustered {
                                if entry.2 == old {
                                    entry.2 = cluster;
                                }
                            }
                        }
                    }
                    tx.execute(
                        "UPDATE faces SET state = 'unknown', contact = NULL, suggestion_score = NULL,
                         cluster = ?2 WHERE id = ?1",
                        [id, cluster],
                    )?;
                    clustered.push((id, face.embedding, cluster));
                }
            }
        }
        tx.commit()
    }

    /// Says again who every face not confirmed may be (after the user
    /// confirmed or rejected some), clusters made anew.
    pub fn reassign(&mut self) -> Result<()> {
        let ids: Vec<i64> = {
            let mut statement = self
                .db
                .prepare("SELECT id FROM faces WHERE state != 'confirmed' ORDER BY id")?;
            statement
                .query_map([], |row| row.get(0))?
                .collect::<Result<_>>()?
        };
        self.db.execute(
            "UPDATE faces SET cluster = NULL WHERE state != 'confirmed'",
            [],
        )?;
        self.suggest(&ids)
    }

    /// The user says face `face` is contact `contact`.
    pub fn confirm_face(&mut self, face: i64, contact: i64) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute(
            "UPDATE faces SET state = 'confirmed', contact = ?2, suggestion_score = NULL, cluster = NULL
             WHERE id = ?1",
            [face, contact],
        )?;
        tx.execute(
            "DELETE FROM face_rejections WHERE face = ?1 AND contact = ?2",
            [face, contact],
        )?;
        tx.commit()?;
        self.reassign()
    }

    /// The user says face `face` is not contact `contact`.
    pub fn reject_face(&mut self, face: i64, contact: i64) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO face_rejections (face, contact) VALUES (?1, ?2)",
            [face, contact],
        )?;
        tx.execute(
            "UPDATE faces SET state = 'unknown', contact = NULL, suggestion_score = NULL
             WHERE id = ?1 AND contact = ?2",
            [face, contact],
        )?;
        tx.execute(
            "UPDATE contacts SET photo_face = NULL WHERE id = ?2 AND photo_face = ?1",
            [face, contact],
        )?;
        tx.commit()?;
        self.reassign()
    }

    /// The user no longer says who face `face` is.
    pub fn unassign_face(&mut self, face: i64) -> Result<()> {
        self.db.execute(
            "UPDATE faces SET state = 'unknown', contact = NULL, suggestion_score = NULL WHERE id = ?1",
            [face],
        )?;
        self.db.execute(
            "UPDATE contacts SET photo_face = NULL WHERE photo_face = ?1",
            [face],
        )?;
        self.reassign()
    }

    /// The clusters of unknown faces, the largest first.
    pub fn clusters(&self) -> Result<Vec<Cluster>> {
        let mut statement = self.db.prepare(
            "SELECT cluster, id FROM faces WHERE state = 'unknown' AND cluster IS NOT NULL
             ORDER BY cluster, score DESC, id",
        )?;
        let rows =
            statement.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))?;
        let mut clusters: Vec<Cluster> = Vec::new();
        for row in rows {
            let (cluster, face) = row?;
            match clusters.last_mut() {
                Some(last) if last.id == cluster => last.faces.push(face),
                _ => clusters.push(Cluster {
                    id: cluster,
                    faces: vec![face],
                }),
            }
        }
        clusters.sort_by(|a, b| b.faces.len().cmp(&a.faces.len()).then(a.id.cmp(&b.id)));
        Ok(clusters)
    }

    /// The user says the faces of cluster `cluster` are contact
    /// `contact`'s: those like the cluster as a whole (at least [`LINK`]
    /// to their mean) are confirmed, the others suggested, to be looked
    /// at.
    pub fn name_cluster(&mut self, cluster: i64, contact: i64) -> Result<Named> {
        let faces: Vec<Face> = {
            let mut statement = self.db.prepare(&format!(
                "SELECT {COLUMNS} FROM faces WHERE state = 'unknown' AND cluster = ?1"
            ))?;
            statement
                .query_map([cluster], row_face)?
                .collect::<Result<_>>()?
        };
        let mut named = Named::default();
        if faces.is_empty() {
            return Ok(named);
        }
        let dims = faces[0].embedding.len();
        let mut mean = vec![0f32; dims];
        for face in &faces {
            for (m, v) in mean.iter_mut().zip(&face.embedding) {
                *m += v;
            }
        }
        let tx = self.db.transaction()?;
        for face in &faces {
            let likeness = similarity(&face.embedding, &mean);
            if faces.len() <= 2 || likeness >= LINK {
                tx.execute(
                    "UPDATE faces SET state = 'confirmed', contact = ?2, suggestion_score = NULL,
                     cluster = NULL WHERE id = ?1",
                    [face.id, contact],
                )?;
                named.confirmed.push(face.id);
            } else {
                tx.execute(
                    "UPDATE faces SET state = 'suggested', contact = ?2, suggestion_score = ?3,
                     cluster = NULL WHERE id = ?1",
                    params![face.id, contact, likeness],
                )?;
                named.to_review.push(face.id);
            }
        }
        tx.commit()?;
        self.reassign()?;
        Ok(named)
    }

    /// The face to show as contact `contact`'s picture: the one the user
    /// chose while it is still confirmed as theirs, else their clearest
    /// (the detector surest of, then the largest). None before a face is
    /// confirmed as theirs.
    pub fn portrait(&self, contact: i64) -> Result<Option<Portrait>> {
        let read = |row: &rusqlite::Row<'_>| {
            Ok((row_face(row)?, PathBuf::from(row.get::<_, String>(13)?)))
        };
        let chosen = self
            .db
            .query_row(
                &format!(
                    "SELECT {}, p.path FROM faces f JOIN photos p ON p.id = f.photo
                     WHERE f.id = (SELECT photo_face FROM contacts WHERE id = ?1)
                       AND f.contact = ?1 AND f.state = 'confirmed'",
                    f_columns()
                ),
                [contact],
                read,
            )
            .optional()?;
        if let Some((face, path)) = chosen {
            return Ok(Some(Portrait {
                face,
                path,
                chosen: true,
            }));
        }
        let clearest = self
            .db
            .query_row(
                &format!(
                    "SELECT {}, p.path FROM faces f JOIN photos p ON p.id = f.photo
                     WHERE f.contact = ?1 AND f.state = 'confirmed'
                     ORDER BY f.score >= 0.8 DESC, f.width * f.height DESC, f.id
                     LIMIT 1",
                    f_columns()
                ),
                [contact],
                read,
            )
            .optional()?;
        Ok(clearest.map(|(face, path)| Portrait {
            face,
            path,
            chosen: false,
        }))
    }

    /// Contact `contact`'s confirmed faces, to choose their picture from:
    /// the newest photos first, the one chosen marked.
    pub fn portraits(&self, contact: i64) -> Result<Vec<Portrait>> {
        let chosen: Option<i64> = self
            .db
            .query_row(
                "SELECT photo_face FROM contacts WHERE id = ?1",
                [contact],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let mut statement = self.db.prepare(&format!(
            "SELECT {}, p.path FROM faces f JOIN photos p ON p.id = f.photo
             WHERE f.contact = ?1 AND f.state = 'confirmed'
             ORDER BY coalesce(p.taken, datetime(p.mtime, 'unixepoch')) DESC, f.id",
            f_columns()
        ))?;
        statement
            .query_map([contact], |row| {
                let face = row_face(row)?;
                Ok(Portrait {
                    chosen: Some(face.id) == chosen,
                    path: PathBuf::from(row.get::<_, String>(13)?),
                    face,
                })
            })?
            .collect()
    }

    /// How many faces are confirmed and suggested as contact `contact`'s.
    pub fn face_counts(&self, contact: i64) -> Result<(usize, usize)> {
        self.db.query_row(
            "SELECT count(*) FILTER (WHERE state = 'confirmed'), count(*) FILTER (WHERE state = 'suggested')
             FROM faces WHERE contact = ?1",
            [contact],
            |row| Ok((row.get::<_, i64>(0)? as usize, row.get::<_, i64>(1)? as usize)),
        )
    }

    /// Whether the user switched face recognition on: it is off until
    /// they do.
    pub fn faces_enabled(&self) -> Result<bool> {
        Ok(self.setting(FACES_SETTING)?.as_deref() == Some("on"))
    }

    /// Switches face recognition on or off. Off forgets no faces: that
    /// is [`Library::forget_all_faces`].
    pub fn set_faces_enabled(&mut self, on: bool) -> Result<()> {
        self.set_setting(FACES_SETTING, if on { "on" } else { "off" })
    }

    /// Forgets every face and who they were: the descriptions of faces
    /// are the user's biometric data. Photos stay, to be looked at again.
    pub fn forget_all_faces(&mut self) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM faces", [])?;
        tx.execute("UPDATE photos SET faces_by = NULL", [])?;
        tx.execute("UPDATE contacts SET photo_face = NULL", [])?;
        tx.commit()?;
        self.db.execute_batch("VACUUM")
    }

    /// Like [`Library::rejected`], for callers outside.
    pub fn rejected_for(&self, face: i64) -> Result<Vec<i64>> {
        self.rejected(face)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contacts::NewContact;
    use crate::photos::FileState;

    /// An embedding near direction `person`, a little turned by `noise`.
    fn embedding(person: usize, noise: usize) -> Vec<f32> {
        let mut v = vec![0f32; 128];
        v[person] = 1.0;
        // Each noise step turns it a little toward another axis.
        v[64 + noise % 64] = 0.35 * (1 + noise / 64) as f32;
        v
    }

    fn face(person: usize, noise: usize) -> NewFace {
        NewFace {
            x: noise as f32,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            landmarks: [(1.0, 2.0); 5],
            embedding: embedding(person, noise),
            score: 0.9,
        }
    }

    fn photo(library: &mut Library, n: u8) -> i64 {
        library
            .record_file(&FileState {
                path: format!("/p/{n}.jpg").into(),
                size: 1,
                mtime: n as i64,
                fingerprint: [n; 32],
            })
            .unwrap()
            .0
    }

    #[test]
    fn unknown_faces_cluster_and_naming_them_suggests_the_rest() {
        let mut library = Library::in_memory().unwrap();
        // Anna (person 0) in three photos, Ben (1) in two, alone.
        let mut anna = Vec::new();
        for n in 0..3 {
            let p = photo(&mut library, n);
            anna.extend(
                library
                    .set_faces(p, &[face(0, n as usize)], "test")
                    .unwrap(),
            );
        }
        let p = photo(&mut library, 10);
        let ben = library
            .set_faces(p, &[face(1, 10), face(0, 9)], "test")
            .unwrap();
        anna.push(ben[1]);
        let stored = library.face(anna[0]).unwrap().unwrap();
        assert_eq!(stored.landmarks, [(1.0, 2.0); 5]);
        assert_eq!(stored.embedding, embedding(0, 0));
        // Unknown: Anna's four faces are one cluster, Ben's another.
        let clusters = library.clusters().unwrap();
        assert_eq!(clusters.len(), 2, "{clusters:?}");
        assert_eq!(clusters[0].faces.len(), 4);
        assert_eq!(clusters[1].faces, [ben[0]]);
        // Naming the cluster names her four faces.
        let id = library.add_contact(&NewContact::named("Anna")).unwrap();
        let named = library.name_cluster(clusters[0].id, id).unwrap();
        assert_eq!(named.confirmed.len() + named.to_review.len(), 4);
        // Her picture: the clearest of them, until one is chosen.
        let portrait = library.portrait(id).unwrap().unwrap();
        assert!(!portrait.chosen);
        assert!(named.confirmed.contains(&portrait.face.id));
        assert_eq!(library.contact(id).unwrap().unwrap().photo_face, None);
        // A new photo of her is suggested as hers, not confirmed.
        let p = photo(&mut library, 20);
        let new = library.set_faces(p, &[face(0, 30)], "test").unwrap()[0];
        let suggested = library.face(new).unwrap().unwrap();
        assert_eq!(suggested.state, State::Suggested);
        assert_eq!(suggested.contact, Some(id));
        assert!(suggested.suggestion_score.unwrap() >= SUGGEST);
        // Rejected, it is not suggested again; Ben is still unknown.
        library.reject_face(new, id).unwrap();
        let rejected = library.face(new).unwrap().unwrap();
        assert_eq!((rejected.state, rejected.contact), (State::Unknown, None));
        assert_eq!(library.rejected_for(new).unwrap(), [id]);
        assert_eq!(library.face(ben[0]).unwrap().unwrap().state, State::Unknown);
        // Confirmed after all.
        library.confirm_face(new, id).unwrap();
        assert_eq!(library.face(new).unwrap().unwrap().state, State::Confirmed);
        let (confirmed, suggested) = library.face_counts(id).unwrap();
        assert_eq!(confirmed + suggested, 5);
        assert_eq!(
            library.faces_of(id, State::Confirmed).unwrap().len(),
            confirmed
        );
        // Deleting the contact makes the faces unknown again.
        library.delete_contact(id).unwrap();
        assert_eq!(library.face(new).unwrap().unwrap().state, State::Unknown);
        library.forget_all_faces().unwrap();
        assert!(library.faces_in(p).unwrap().is_empty());
        assert!(library.photo(p).unwrap().unwrap().faces_by.is_none());
    }

    #[test]
    fn a_persons_picture_is_their_clearest_face_until_one_is_chosen() {
        let mut library = Library::in_memory().unwrap();
        let id = library.add_contact(&NewContact::named("Anna")).unwrap();
        assert_eq!(library.portrait(id).unwrap(), None);
        // A small face, a large one, and a large one the detector doubts.
        let sizes = [(10.0, 0.9), (40.0, 0.9), (80.0, 0.5)];
        let mut faces = Vec::new();
        for (n, (side, score)) in sizes.into_iter().enumerate() {
            let p = photo(&mut library, n as u8);
            let mut new = face(0, n);
            (new.width, new.height, new.score) = (side, side, score);
            let found = library.set_faces(p, &[new], "test").unwrap()[0];
            library.confirm_face(found, id).unwrap();
            faces.push(found);
        }
        let portrait = library.portrait(id).unwrap().unwrap();
        assert_eq!((portrait.face.id, portrait.chosen), (faces[1], false));
        assert_eq!(portrait.path, PathBuf::from("/p/1.jpg"));
        // Chosen: that one, marked among the rest (the newest first).
        library.set_contact_face(id, Some(faces[0])).unwrap();
        let portrait = library.portrait(id).unwrap().unwrap();
        assert_eq!((portrait.face.id, portrait.chosen), (faces[0], true));
        let all = library.portraits(id).unwrap();
        let ids: Vec<i64> = all.iter().map(|p| p.face.id).collect();
        assert_eq!(ids, [faces[2], faces[1], faces[0]]);
        assert_eq!(all.iter().filter(|p| p.chosen).count(), 1);
        assert!(all[2].chosen);
        // Not hers after all: the clearest again.
        library.reject_face(faces[0], id).unwrap();
        let portrait = library.portrait(id).unwrap().unwrap();
        assert_eq!((portrait.face.id, portrait.chosen), (faces[1], false));
    }

    #[test]
    fn a_face_new_to_two_clusters_joins_them() {
        let mut library = Library::in_memory().unwrap();
        let p = photo(&mut library, 1);
        // Two faces not alike enough to be linked, then one between them.
        let mut a = vec![0f32; 128];
        a[0] = 1.0;
        let mut b = vec![0f32; 128];
        b[0] = 0.4;
        b[1] = 1.0;
        let mut between = vec![0f32; 128];
        between[0] = 1.0;
        between[1] = 0.7;
        let new = |embedding: Vec<f32>| NewFace {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
            landmarks: [(0.0, 0.0); 5],
            embedding,
            score: 1.0,
        };
        assert!(similarity(&a, &b) < LINK);
        assert!(similarity(&a, &between) >= LINK && similarity(&b, &between) >= LINK);
        library.set_faces(p, &[new(a), new(b)], "test").unwrap();
        assert_eq!(library.clusters().unwrap().len(), 2);
        let q = photo(&mut library, 2);
        library.set_faces(q, &[new(between)], "test").unwrap();
        let clusters = library.clusters().unwrap();
        assert_eq!(clusters.len(), 1, "{clusters:?}");
        assert_eq!(clusters[0].faces.len(), 3);
    }
}
