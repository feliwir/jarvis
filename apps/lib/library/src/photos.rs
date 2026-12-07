//! What is known of each picture: where it is, when and where it was
//! taken, what it shows; and finding pictures by those and by who is in
//! them.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, params};

use crate::{Library, Result};

/// A picture in the library.
#[derive(Clone, Debug, PartialEq)]
pub struct Photo {
    pub id: i64,
    pub path: PathBuf,
    pub size: u64,
    /// When the file was last changed, in seconds since 1970.
    pub mtime: i64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// When it was taken, `YYYY-MM-DD HH:MM:SS`, from its EXIF.
    pub taken: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub description: Option<String>,
    /// The model that described it.
    pub described_by: Option<String>,
    /// The models that found its faces, if they were looked for.
    pub faces_by: Option<String>,
}

/// A file as it is now: enough to know whether it changed, and to know
/// it again when moved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileState {
    pub path: PathBuf,
    pub size: u64,
    pub mtime: i64,
    /// BLAKE3 of its size, first and last 64 KiB.
    pub fingerprint: [u8; 32],
}

/// How much of each end of a file its fingerprint reads.
const ENDS: u64 = 64 * 1024;

impl FileState {
    pub fn of(path: &Path) -> std::io::Result<Self> {
        let mut file = std::fs::File::open(path)?;
        let metadata = file.metadata()?;
        let size = metadata.len();
        let mtime = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs() as i64);
        let mut hasher = blake3::Hasher::new();
        hasher.update(&size.to_le_bytes());
        let mut buffer = vec![0u8; ENDS as usize];
        let n = (&mut file).take(ENDS).read(&mut buffer)?;
        hasher.update(&buffer[..n]);
        if size > ENDS {
            file.seek(SeekFrom::Start(size.saturating_sub(ENDS).max(ENDS)))?;
            let n = file.read(&mut buffer)?;
            hasher.update(&buffer[..n]);
        }
        Ok(FileState {
            path: path.to_path_buf(),
            size,
            mtime,
            fingerprint: *hasher.finalize().as_bytes(),
        })
    }
}

/// What [`Library::record_file`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recorded {
    /// Known, unchanged.
    Same,
    /// New to the library.
    New,
    /// Known under another path whose file is gone: moved, what is known
    /// of it kept.
    Moved,
    /// Known, but its content changed: what was known of it is forgotten.
    Changed,
}

/// What to look for.
#[derive(Clone, Debug, Default)]
pub struct Query {
    /// Pictures this contact is in.
    pub person: Option<i64>,
    /// Also those where they are only suggested, not confirmed.
    pub include_suggested: bool,
    /// Words its description holds (all of them).
    pub text: Option<String>,
    /// Pictures in this folder or below.
    pub folder: Option<PathBuf>,
    /// Taken on or after (`YYYY`, `YYYY-MM`, `YYYY-MM-DD`...).
    pub from: Option<String>,
    /// Taken before the end of (same forms).
    pub to: Option<String>,
    /// At most this many (0: no limit).
    pub limit: usize,
}

/// Pictures found: the first ones, and how many there are.
#[derive(Clone, Debug, Default)]
pub struct Found {
    pub photos: Vec<Photo>,
    pub total: usize,
}

const COLUMNS: &str = "p.id, p.path, p.size, p.mtime, p.width, p.height, p.taken, p.lat, p.lon,
     p.description, p.described_by, p.faces_by";

fn row_photo(row: &rusqlite::Row<'_>) -> Result<Photo> {
    Ok(Photo {
        id: row.get(0)?,
        path: PathBuf::from(row.get::<_, String>(1)?),
        size: row.get::<_, i64>(2)? as u64,
        mtime: row.get(3)?,
        width: row.get(4)?,
        height: row.get(5)?,
        taken: row.get(6)?,
        lat: row.get(7)?,
        lon: row.get(8)?,
        description: row.get(9)?,
        described_by: row.get(10)?,
        faces_by: row.get(11)?,
    })
}

/// Words as an FTS5 query: each a quoted string (so no word is taken for
/// an operator), all of them wanted.
fn words(text: &str) -> Option<String> {
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

/// The first moment after the period `date` names (`2025` → `2026`,
/// `2025-03` → `2025-04`, a day → the next), as text that sorts with
/// `taken`.
fn after(date: &str) -> String {
    let parts: Vec<&str> = date.trim().split('-').collect();
    match parts.as_slice() {
        [y] => y
            .parse::<u32>()
            .map_or(date.into(), |y| format!("{}", y + 1)),
        [y, m] => match (y.parse::<u32>(), m.parse::<u32>()) {
            (Ok(y), Ok(12)) => format!("{}-01", y + 1),
            (Ok(y), Ok(m)) => format!("{y}-{:02}", m + 1),
            _ => date.into(),
        },
        // A day or a time: everything on that day sorts before day + "~".
        _ => format!("{}~", date.trim()),
    }
}

impl Library {
    pub fn photo(&self, id: i64) -> Result<Option<Photo>> {
        self.db
            .query_row(
                &format!("SELECT {COLUMNS} FROM photos p WHERE p.id = ?1"),
                [id],
                row_photo,
            )
            .optional()
    }

    pub fn photo_by_path(&self, path: &Path) -> Result<Option<Photo>> {
        self.db
            .query_row(
                &format!("SELECT {COLUMNS} FROM photos p WHERE p.path = ?1"),
                [path.to_string_lossy()],
                row_photo,
            )
            .optional()
    }

    /// Records the file `state` describes; its id, and what changed.
    pub fn record_file(&mut self, state: &FileState) -> Result<(i64, Recorded)> {
        let path = state.path.to_string_lossy();
        let tx = self.db.transaction()?;
        let known: Option<(i64, i64, i64, Vec<u8>)> = tx
            .query_row(
                "SELECT id, size, mtime, fingerprint FROM photos WHERE path = ?1",
                [&path],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let result = match known {
            Some((id, size, mtime, fingerprint)) => {
                if size as u64 == state.size
                    && mtime == state.mtime
                    && fingerprint == state.fingerprint
                {
                    (id, Recorded::Same)
                } else if fingerprint == state.fingerprint {
                    // Touched, not changed.
                    tx.execute(
                        "UPDATE photos SET size = ?2, mtime = ?3 WHERE id = ?1",
                        params![id, state.size as i64, state.mtime],
                    )?;
                    (id, Recorded::Same)
                } else {
                    tx.execute("DELETE FROM faces WHERE photo = ?1", [id])?;
                    tx.execute(
                        "UPDATE photos SET size = ?2, mtime = ?3, fingerprint = ?4, width = NULL,
                         height = NULL, taken = NULL, lat = NULL, lon = NULL, description = NULL,
                         described_by = NULL, faces_by = NULL WHERE id = ?1",
                        params![id, state.size as i64, state.mtime, &state.fingerprint[..]],
                    )?;
                    (id, Recorded::Changed)
                }
            }
            None => {
                // The same content elsewhere, its file gone: moved.
                let mut moved = None;
                {
                    let mut statement =
                        tx.prepare("SELECT id, path FROM photos WHERE fingerprint = ?1")?;
                    let rows = statement.query_map([&state.fingerprint[..]], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                    })?;
                    for row in rows {
                        let (id, old) = row?;
                        if !Path::new(&old).exists() {
                            moved = Some(id);
                            break;
                        }
                    }
                }
                match moved {
                    Some(id) => {
                        tx.execute(
                            "UPDATE photos SET path = ?2, size = ?3, mtime = ?4 WHERE id = ?1",
                            params![id, path, state.size as i64, state.mtime],
                        )?;
                        (id, Recorded::Moved)
                    }
                    None => {
                        tx.execute(
                            "INSERT INTO photos (path, size, mtime, fingerprint) VALUES (?1, ?2, ?3, ?4)",
                            params![path, state.size as i64, state.mtime, &state.fingerprint[..]],
                        )?;
                        (tx.last_insert_rowid(), Recorded::New)
                    }
                }
            }
        };
        tx.commit()?;
        Ok(result)
    }

    /// Forgets photo `id`, with its faces.
    pub fn forget_photo(&mut self, id: i64) -> Result<()> {
        self.db.execute("DELETE FROM photos WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Forgets the photos in `folder` or below whose files are gone; how
    /// many.
    pub fn forget_missing(&mut self, folder: &Path) -> Result<usize> {
        let gone: Vec<i64> = {
            let mut statement = self
                .db
                .prepare("SELECT id, path FROM photos WHERE path LIKE ?1 ESCAPE '\\'")?;
            let rows = statement.query_map([below(folder)], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut gone = Vec::new();
            for row in rows {
                let (id, path) = row?;
                if !Path::new(&path).exists() {
                    gone.push(id);
                }
            }
            gone
        };
        for &id in &gone {
            self.forget_photo(id)?;
        }
        Ok(gone.len())
    }

    /// Sets what the picture's header says.
    pub fn set_photo_details(
        &mut self,
        id: i64,
        size: Option<(u32, u32)>,
        taken: Option<&str>,
        place: Option<(f64, f64)>,
    ) -> Result<()> {
        self.db.execute(
            "UPDATE photos SET width = ?2, height = ?3, taken = ?4, lat = ?5, lon = ?6 WHERE id = ?1",
            params![
                id,
                size.map(|s| s.0),
                size.map(|s| s.1),
                taken,
                place.map(|p| p.0),
                place.map(|p| p.1)
            ],
        )?;
        Ok(())
    }

    /// Sets the picture's description, written by `model`.
    pub fn set_description(&mut self, id: i64, text: &str, model: &str) -> Result<()> {
        self.db.execute(
            "UPDATE photos SET description = ?2, described_by = ?3 WHERE id = ?1",
            params![id, text, model],
        )?;
        Ok(())
    }

    /// The photos not described yet (or `limit` of them), the newest
    /// first.
    pub fn undescribed(&self, limit: usize) -> Result<Vec<Photo>> {
        self.photos_where("p.described_by IS NULL", limit)
    }

    /// The photos whose faces were not looked for yet, the newest first.
    pub fn faces_not_looked_for(&self, limit: usize) -> Result<Vec<Photo>> {
        self.photos_where("p.faces_by IS NULL", limit)
    }

    fn photos_where(&self, condition: &str, limit: usize) -> Result<Vec<Photo>> {
        let mut statement = self.db.prepare(&format!(
            "SELECT {COLUMNS} FROM photos p WHERE {condition}
             ORDER BY coalesce(p.taken, datetime(p.mtime, 'unixepoch')) DESC, p.id DESC LIMIT ?1"
        ))?;
        let limit = if limit == 0 { -1 } else { limit as i64 };
        statement.query_map([limit], row_photo)?.collect()
    }

    /// The photos `query` asks for, the newest first.
    pub fn find_photos(&self, query: &Query) -> Result<Found> {
        let mut conditions = Vec::new();
        let mut values: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        let mut from = "photos p".to_string();
        if let Some(text) = query.text.as_deref().and_then(words) {
            from = "photos p JOIN photo_text t ON t.rowid = p.id".into();
            values.push(Box::new(text));
            conditions.push(format!("photo_text MATCH ?{}", values.len()));
        }
        if let Some(person) = query.person {
            values.push(Box::new(person));
            let states = if query.include_suggested {
                "('confirmed', 'suggested')"
            } else {
                "('confirmed')"
            };
            conditions.push(format!(
                "EXISTS (SELECT 1 FROM faces f WHERE f.photo = p.id AND f.contact = ?{} AND f.state IN {states})",
                values.len()
            ));
        }
        if let Some(folder) = &query.folder {
            values.push(Box::new(below(folder)));
            conditions.push(format!("p.path LIKE ?{} ESCAPE '\\'", values.len()));
        }
        let when = "coalesce(p.taken, datetime(p.mtime, 'unixepoch'))";
        if let Some(start) = &query.from {
            values.push(Box::new(start.trim().to_string()));
            conditions.push(format!("{when} >= ?{}", values.len()));
        }
        if let Some(end) = &query.to {
            values.push(Box::new(after(end)));
            conditions.push(format!("{when} < ?{}", values.len()));
        }
        let filter = if conditions.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", conditions.join(" AND "))
        };
        let parameters: Vec<&dyn rusqlite::ToSql> = values.iter().map(|v| v.as_ref()).collect();
        let total: i64 = self.db.query_row(
            &format!("SELECT count(*) FROM {from} {filter}"),
            parameters.as_slice(),
            |row| row.get(0),
        )?;
        let limit = if query.limit == 0 {
            -1
        } else {
            query.limit as i64
        };
        let mut statement = self.db.prepare(&format!(
            "SELECT {COLUMNS} FROM {from} {filter} ORDER BY {when} DESC, p.id DESC LIMIT {limit}"
        ))?;
        let photos = statement
            .query_map(parameters.as_slice(), row_photo)?
            .collect::<Result<_>>()?;
        Ok(Found {
            photos,
            total: total as usize,
        })
    }
}

/// A LIKE pattern for the paths in `folder` or below.
fn below(folder: &Path) -> String {
    let folder = folder.to_string_lossy();
    let folder = folder.trim_end_matches('/');
    let escaped = folder
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("{escaped}/%")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(path: &str, fingerprint: u8) -> FileState {
        FileState {
            path: PathBuf::from(path),
            size: 100,
            mtime: 1_700_000_000,
            fingerprint: [fingerprint; 32],
        }
    }

    #[test]
    fn files_are_known_again_changed_or_moved() {
        let mut library = Library::in_memory().unwrap();
        let (id, how) = library.record_file(&state("/nowhere/a.jpg", 1)).unwrap();
        assert_eq!(how, Recorded::New);
        library.set_description(id, "a cat", "test").unwrap();
        assert_eq!(
            library.record_file(&state("/nowhere/a.jpg", 1)).unwrap(),
            (id, Recorded::Same)
        );
        // The same content elsewhere, the old file gone: moved.
        assert_eq!(
            library.record_file(&state("/nowhere/b.jpg", 1)).unwrap(),
            (id, Recorded::Moved)
        );
        let photo = library.photo(id).unwrap().unwrap();
        assert_eq!(photo.path, PathBuf::from("/nowhere/b.jpg"));
        assert_eq!(photo.description.as_deref(), Some("a cat"));
        // Its content changed: what was known is gone.
        assert_eq!(
            library.record_file(&state("/nowhere/b.jpg", 2)).unwrap(),
            (id, Recorded::Changed)
        );
        assert!(library.photo(id).unwrap().unwrap().description.is_none());
        assert_eq!(library.forget_missing(Path::new("/nowhere")).unwrap(), 1);
        assert!(library.photo(id).unwrap().is_none());
    }

    #[test]
    fn photos_are_found_by_words_folder_and_time() {
        let mut library = Library::in_memory().unwrap();
        let mut add = |path: &str, n: u8, taken: &str, text: &str| {
            let (id, _) = library.record_file(&state(path, n)).unwrap();
            library
                .set_photo_details(id, Some((10, 10)), Some(taken), None)
                .unwrap();
            library.set_description(id, text, "test").unwrap();
            id
        };
        let beach = add(
            "/p/2025/beach.jpg",
            1,
            "2025-07-14 18:00:00",
            "A dog runs on a beach at sunset.",
        );
        let city = add(
            "/p/2024/city.jpg",
            2,
            "2024-12-31 23:59:59",
            "Fireworks over a city.",
        );
        let dogs = add(
            "/p/2025_x/dogs.jpg",
            3,
            "2025-01-02 10:00:00",
            "Two dogs in the snow.",
        );
        let ids = |q: Query| -> Vec<i64> {
            library
                .find_photos(&q)
                .unwrap()
                .photos
                .iter()
                .map(|p| p.id)
                .collect()
        };
        assert_eq!(ids(Query::default()), [beach, dogs, city]);
        let text = |t: &str| Query {
            text: Some(t.into()),
            ..Default::default()
        };
        // Words, as prefixes, all of them; quotes and operators are words.
        assert_eq!(ids(text("dog")), [beach, dogs]);
        assert_eq!(ids(text("dog beach")), [beach]);
        assert_eq!(ids(text("\"OR\" NEAR(")), Vec::<i64>::new());
        let folder = Query {
            folder: Some("/p/2025/".into()),
            ..Default::default()
        };
        assert_eq!(ids(folder), [beach], "not /p/2025_x");
        let year = Query {
            from: Some("2025".into()),
            to: Some("2025".into()),
            ..Default::default()
        };
        assert_eq!(ids(year), [beach, dogs]);
        let month = Query {
            from: Some("2024-12".into()),
            to: Some("2024-12".into()),
            ..Default::default()
        };
        assert_eq!(ids(month), [city]);
        let few = Query {
            limit: 1,
            ..Default::default()
        };
        let found = library.find_photos(&few).unwrap();
        assert_eq!((found.photos.len(), found.total), (1, 3));
        assert_eq!(library.undescribed(0).unwrap().len(), 0);
        assert_eq!(library.faces_not_looked_for(2).unwrap().len(), 2);
    }

    #[test]
    fn fingerprints_read_both_ends() {
        let folder = std::env::temp_dir().join(format!("library-fp-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("big.bin");
        let mut bytes = vec![7u8; 300_000];
        std::fs::write(&path, &bytes).unwrap();
        let a = FileState::of(&path).unwrap();
        bytes[299_999] = 8;
        std::fs::write(&path, &bytes).unwrap();
        let b = FileState::of(&path).unwrap();
        assert_ne!(a.fingerprint, b.fingerprint, "the end counts");
        assert_eq!(a.size, 300_000);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
