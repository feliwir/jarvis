//! The user's library: the people they know, their photos, and the faces
//! in them, in one SQLite database (`~/.local/share/library/
//! library.sqlite`), so that "photos of Anna at the beach in 2025" is one
//! query.
//!
//! Several programs use it at once (the image viewer, its indexer,
//! Contacts, the assistant's tools): SQLite's locks keep them apart, and
//! a program waits up to [`BUSY`] for another's write to finish. Nothing
//! here leaves the machine.
//!
//! - [`contacts`]: people, and vCard to exchange them.
//! - [`photos`]: what is known of each picture (where, when, a
//!   description), and searching them.
//! - [`faces`]: the faces found in photos, and who they are: suggested
//!   by likeness, confirmed by the user.
//!
//! The schema is this crate's alone: other crates use the functions here,
//! not SQL. It changes by [`MIGRATIONS`], applied in order when a database
//! is opened (SQLite's `user_version` says how many are).

pub mod contacts;
pub mod faces;
pub mod photos;
pub mod vcard;

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::Connection;

pub use rusqlite::Error;
pub type Result<T> = rusqlite::Result<T>;

/// How long to wait for another program's write.
pub const BUSY: Duration = Duration::from_secs(5);

/// The schema's changes, in order; each runs once, in a transaction.
pub const MIGRATIONS: &[&str] = &[
    // 1: contacts, photos with their descriptions searchable, faces.
    "
    CREATE TABLE contacts (
        id INTEGER PRIMARY KEY,
        uid TEXT NOT NULL UNIQUE,
        name TEXT NOT NULL,
        search_name TEXT NOT NULL,
        nickname TEXT NOT NULL DEFAULT '',
        birthday TEXT,
        note TEXT NOT NULL DEFAULT '',
        photo_face INTEGER,
        created INTEGER NOT NULL,
        updated INTEGER NOT NULL
    );
    CREATE INDEX contacts_search ON contacts (search_name);
    CREATE TABLE contact_fields (
        contact INTEGER NOT NULL REFERENCES contacts (id) ON DELETE CASCADE,
        kind TEXT NOT NULL,
        label TEXT NOT NULL DEFAULT '',
        value TEXT NOT NULL
    );
    CREATE INDEX contact_fields_contact ON contact_fields (contact);
    CREATE INDEX contact_fields_value ON contact_fields (value);

    CREATE TABLE photos (
        id INTEGER PRIMARY KEY,
        path TEXT NOT NULL UNIQUE,
        size INTEGER NOT NULL,
        mtime INTEGER NOT NULL,
        fingerprint BLOB NOT NULL,
        width INTEGER,
        height INTEGER,
        taken TEXT,
        lat REAL,
        lon REAL,
        description TEXT,
        described_by TEXT,
        faces_by TEXT
    );
    CREATE INDEX photos_fingerprint ON photos (fingerprint);
    CREATE INDEX photos_taken ON photos (taken);
    CREATE VIRTUAL TABLE photo_text USING fts5 (
        description, content = 'photos', content_rowid = 'id', tokenize = 'unicode61 remove_diacritics 2'
    );
    CREATE TRIGGER photos_text_insert AFTER INSERT ON photos BEGIN
        INSERT INTO photo_text (rowid, description) VALUES (new.id, coalesce(new.description, ''));
    END;
    CREATE TRIGGER photos_text_delete AFTER DELETE ON photos BEGIN
        INSERT INTO photo_text (photo_text, rowid, description)
            VALUES ('delete', old.id, coalesce(old.description, ''));
    END;
    CREATE TRIGGER photos_text_update AFTER UPDATE OF description ON photos BEGIN
        INSERT INTO photo_text (photo_text, rowid, description)
            VALUES ('delete', old.id, coalesce(old.description, ''));
        INSERT INTO photo_text (rowid, description) VALUES (new.id, coalesce(new.description, ''));
    END;

    CREATE TABLE faces (
        id INTEGER PRIMARY KEY,
        photo INTEGER NOT NULL REFERENCES photos (id) ON DELETE CASCADE,
        x REAL NOT NULL, y REAL NOT NULL, width REAL NOT NULL, height REAL NOT NULL,
        landmarks BLOB NOT NULL,
        embedding BLOB NOT NULL,
        score REAL NOT NULL,
        contact INTEGER REFERENCES contacts (id) ON DELETE SET NULL,
        state TEXT NOT NULL DEFAULT 'unknown'
            CHECK (state IN ('unknown', 'suggested', 'confirmed')),
        suggestion_score REAL,
        cluster INTEGER
    );
    CREATE INDEX faces_photo ON faces (photo);
    CREATE INDEX faces_contact ON faces (contact, state);
    CREATE INDEX faces_cluster ON faces (cluster);
    CREATE TABLE face_rejections (
        face INTEGER NOT NULL REFERENCES faces (id) ON DELETE CASCADE,
        contact INTEGER NOT NULL REFERENCES contacts (id) ON DELETE CASCADE,
        PRIMARY KEY (face, contact)
    );

    CREATE TABLE settings (
        name TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    ",
    // 2: a contact's picture is the face the user chose for it; until
    // they choose, the clearest of theirs is shown (`Library::portrait`).
    // The first face confirmed was taken before anyone could choose.
    "
    UPDATE contacts SET photo_face = NULL;
    ",
];

/// An open library.
pub struct Library {
    db: Connection,
}

/// Where the user's library is: `$XDG_DATA_HOME/library/library.sqlite`,
/// else under `~/.local/share`.
pub fn default_path() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()))
                .join(".local/share")
        });
    data.join("library/library.sqlite")
}

/// Seconds since 1970, now.
pub(crate) fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

impl Library {
    /// The user's library, made if there is none.
    pub fn open_default() -> Result<Self> {
        let path = default_path();
        if let Some(folder) = path.parent() {
            let _ = std::fs::create_dir_all(folder);
        }
        Self::open(&path)
    }

    /// The user's library, to read only, as the assistant's tools do
    /// (they see the files but change none). With no library yet, an
    /// empty one.
    pub fn open_default_read_only() -> Result<Self> {
        let path = default_path();
        if !path.exists() {
            return Self::in_memory();
        }
        Self::open_read_only(&path)
    }

    /// The library at `path`, to read only. It must have every migration:
    /// one only a program that may write can apply.
    pub fn open_read_only(path: &Path) -> Result<Self> {
        let db = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(BUSY)?;
        let library = Library { db };
        if library.version()? < MIGRATIONS.len() {
            return Err(Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
                Some(
                    "the library is from an older version: open Contacts or the image viewer once"
                        .into(),
                ),
            ));
        }
        Ok(library)
    }

    pub fn open(path: &Path) -> Result<Self> {
        Self::with(Connection::open(path)?)
    }

    /// A library in memory, for tests.
    pub fn in_memory() -> Result<Self> {
        Self::with(Connection::open_in_memory()?)
    }

    fn with(db: Connection) -> Result<Self> {
        db.busy_timeout(BUSY)?;
        db.execute_batch("PRAGMA foreign_keys = ON;")?;
        let mut library = Library { db };
        library.migrate()?;
        Ok(library)
    }

    /// Applies the migrations not applied yet.
    fn migrate(&mut self) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let done: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let done = done.max(0) as usize;
        for (n, migration) in MIGRATIONS.iter().enumerate().skip(done) {
            tx.execute_batch(migration)?;
            tx.execute_batch(&format!("PRAGMA user_version = {}", n + 1))?;
        }
        tx.commit()
    }

    /// The schema's version: how many migrations are applied.
    pub fn version(&self) -> Result<usize> {
        let version: i64 = self
            .db
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        Ok(version.max(0) as usize)
    }

    /// The setting `name`, if set.
    pub fn setting(&self, name: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        self.db
            .query_row(
                "SELECT value FROM settings WHERE name = ?1",
                [name],
                |row| row.get(0),
            )
            .optional()
    }

    pub fn set_setting(&mut self, name: &str, value: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO settings (name, value) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            [name, value],
        )?;
        Ok(())
    }

    /// A number that changes when another connection changes the
    /// database (SQLite's `data_version`), to know when what was read
    /// may be stale.
    pub fn data_version(&self) -> Result<i64> {
        self.db
            .query_row("PRAGMA data_version", [], |row| row.get(0))
    }
}

/// `text` lower case and without accents, for finding names as typed.
pub fn simplify(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'ď' | 'đ' => 'd',
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => 'e',
            'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' | 'ı' => 'i',
            'ñ' | 'ń' | 'ň' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => 'o',
            'ś' | 'š' | 'ş' => 's',
            'ť' | 'ţ' => 't',
            'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' => 'u',
            'ý' | 'ÿ' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
            'ł' => 'l',
            'ß' => 's',
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_library_has_every_migration() {
        let library = Library::in_memory().unwrap();
        assert_eq!(library.version().unwrap(), MIGRATIONS.len());
        assert_eq!(simplify("Zoë Ångström"), "zoe angstrom");
        let mut library = library;
        assert_eq!(library.setting("faces").unwrap(), None);
        library.set_setting("faces", "on").unwrap();
        library.set_setting("faces", "off").unwrap();
        assert_eq!(library.setting("faces").unwrap().as_deref(), Some("off"));
    }

    #[test]
    fn opening_again_keeps_what_is_there() {
        let folder = std::env::temp_dir().join(format!("library-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("library.sqlite");
        let mut library = Library::open(&path).unwrap();
        let anna = library
            .add_contact(&contacts::NewContact::named("Anna Berg"))
            .unwrap();
        drop(library);
        let library = Library::open(&path).unwrap();
        assert_eq!(library.version().unwrap(), MIGRATIONS.len());
        assert_eq!(library.contact(anna).unwrap().unwrap().name, "Anna Berg");
        drop(library);
        let mut reading = Library::open_read_only(&path).unwrap();
        assert_eq!(reading.contacts().unwrap().len(), 1);
        assert!(reading.set_setting("faces", "on").is_err(), "read only");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
