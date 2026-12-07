//! People: a name, how to reach them, and which face is theirs.

use rusqlite::{OptionalExtension, params};

use crate::{Library, Result, now, simplify};

/// One way to reach someone, or a place: an e-mail address, a phone
/// number, a postal address, a web page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub kind: Kind,
    /// "home", "work", "mobile"..., or empty.
    pub label: String,
    pub value: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Email,
    Phone,
    Address,
    Url,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Email => "email",
            Kind::Phone => "tel",
            Kind::Address => "address",
            Kind::Url => "url",
        }
    }

    fn parse(text: &str) -> Option<Kind> {
        Some(match text {
            "email" => Kind::Email,
            "tel" => Kind::Phone,
            "address" => Kind::Address,
            "url" => Kind::Url,
            _ => return None,
        })
    }

    /// For people: "E-mail".
    pub fn name(self) -> &'static str {
        match self {
            Kind::Email => "E-mail",
            Kind::Phone => "Phone",
            Kind::Address => "Address",
            Kind::Url => "Web",
        }
    }
}

/// What a contact is made of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewContact {
    /// A unique id that stays with the contact (vCard's UID); made if
    /// empty.
    pub uid: String,
    pub name: String,
    pub nickname: String,
    /// `YYYY-MM-DD`, or `--MM-DD` without the year.
    pub birthday: Option<String>,
    pub note: String,
    pub fields: Vec<Field>,
}

impl NewContact {
    pub fn named(name: &str) -> Self {
        NewContact {
            name: name.to_string(),
            ..Default::default()
        }
    }
}

/// A contact in the library.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contact {
    pub id: i64,
    pub uid: String,
    pub name: String,
    pub nickname: String,
    pub birthday: Option<String>,
    pub note: String,
    pub fields: Vec<Field>,
    /// The face shown as the contact's picture.
    pub photo_face: Option<i64>,
}

/// A new unique id: random enough not to meet another library's.
fn new_uid() -> String {
    let mut seed = [0u8; 16];
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let hash = blake3::hash(
        format!("{:?} {} {:p}", time, std::process::id(), &seed as *const _).as_bytes(),
    );
    seed.copy_from_slice(&hash.as_bytes()[..16]);
    let hex: String = seed.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

impl Library {
    /// Adds `contact`; its id.
    pub fn add_contact(&mut self, contact: &NewContact) -> Result<i64> {
        let tx = self.db.transaction()?;
        let uid = if contact.uid.is_empty() {
            new_uid()
        } else {
            contact.uid.clone()
        };
        let time = now();
        tx.execute(
            "INSERT INTO contacts (uid, name, search_name, nickname, birthday, note, created, updated)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![
                uid,
                contact.name.trim(),
                search_name(contact),
                contact.nickname.trim(),
                contact.birthday,
                contact.note,
                time
            ],
        )?;
        let id = tx.last_insert_rowid();
        write_fields(&tx, id, &contact.fields)?;
        tx.commit()?;
        Ok(id)
    }

    /// Changes contact `id` to `contact` (its uid stays).
    pub fn update_contact(&mut self, id: i64, contact: &NewContact) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute(
            "UPDATE contacts SET name = ?2, search_name = ?3, nickname = ?4, birthday = ?5,
             note = ?6, updated = ?7 WHERE id = ?1",
            params![
                id,
                contact.name.trim(),
                search_name(contact),
                contact.nickname.trim(),
                contact.birthday,
                contact.note,
                now()
            ],
        )?;
        tx.execute("DELETE FROM contact_fields WHERE contact = ?1", [id])?;
        write_fields(&tx, id, &contact.fields)?;
        tx.commit()
    }

    /// Removes contact `id`; faces that were theirs become unknown again.
    pub fn delete_contact(&mut self, id: i64) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute(
            "UPDATE faces SET state = 'unknown', contact = NULL, suggestion_score = NULL
             WHERE contact = ?1",
            [id],
        )?;
        tx.execute("DELETE FROM contacts WHERE id = ?1", [id])?;
        tx.commit()
    }

    /// Makes `other` part of `keep`: its ways to reach them, its faces
    /// and what it says that `keep` does not; then removes it.
    pub fn merge_contacts(&mut self, keep: i64, other: i64) -> Result<()> {
        if keep == other {
            return Ok(());
        }
        let (Some(mut kept), Some(gone)) = (self.contact(keep)?, self.contact(other)?) else {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        };
        for field in gone.fields {
            if !kept.fields.contains(&field) {
                kept.fields.push(field);
            }
        }
        let fill = |a: &mut String, b: String| {
            if a.is_empty() {
                *a = b;
            }
        };
        fill(&mut kept.nickname, gone.nickname);
        fill(&mut kept.note, gone.note);
        kept.birthday = kept.birthday.or(gone.birthday);
        let merged = NewContact {
            uid: kept.uid.clone(),
            name: kept.name.clone(),
            nickname: kept.nickname,
            birthday: kept.birthday,
            note: kept.note,
            fields: kept.fields,
        };
        self.update_contact(keep, &merged)?;
        let tx = self.db.transaction()?;
        tx.execute(
            "UPDATE faces SET contact = ?1 WHERE contact = ?2",
            [keep, other],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO face_rejections (face, contact)
             SELECT face, ?1 FROM face_rejections WHERE contact = ?2",
            [keep, other],
        )?;
        tx.execute(
            "UPDATE contacts SET photo_face = coalesce(photo_face, ?2) WHERE id = ?1",
            params![keep, gone.photo_face],
        )?;
        tx.execute("DELETE FROM contacts WHERE id = ?1", [other])?;
        tx.commit()
    }

    /// Shows face `face` as contact `id`'s picture (or none).
    pub fn set_contact_face(&mut self, id: i64, face: Option<i64>) -> Result<()> {
        self.db.execute(
            "UPDATE contacts SET photo_face = ?2, updated = ?3 WHERE id = ?1",
            params![id, face, now()],
        )?;
        Ok(())
    }

    pub fn contact(&self, id: i64) -> Result<Option<Contact>> {
        let contact = self
            .db
            .query_row(
                "SELECT id, uid, name, nickname, birthday, note, photo_face FROM contacts WHERE id = ?1",
                [id],
                row_contact,
            )
            .optional()?;
        contact.map(|c| self.with_fields(c)).transpose()
    }

    pub fn contact_by_uid(&self, uid: &str) -> Result<Option<Contact>> {
        let contact = self
            .db
            .query_row(
                "SELECT id, uid, name, nickname, birthday, note, photo_face FROM contacts WHERE uid = ?1",
                [uid],
                row_contact,
            )
            .optional()?;
        contact.map(|c| self.with_fields(c)).transpose()
    }

    /// Every contact, by name.
    pub fn contacts(&self) -> Result<Vec<Contact>> {
        let mut statement = self.db.prepare(
            "SELECT id, uid, name, nickname, birthday, note, photo_face FROM contacts
             ORDER BY search_name, id",
        )?;
        let contacts: Vec<Contact> = statement
            .query_map([], row_contact)?
            .collect::<Result<_>>()?;
        contacts.into_iter().map(|c| self.with_fields(c)).collect()
    }

    /// The contacts `query` may mean, the likeliest first: the whole name
    /// or nickname, then a name starting so, then a word of it starting
    /// so, then anything holding it; also an e-mail address or phone
    /// number given whole. Case and accents do not matter.
    pub fn find_contacts(&self, query: &str) -> Result<Vec<Contact>> {
        let q = simplify(query.trim());
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let like = |s: &str| {
            s.replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        };
        let mut statement = self.db.prepare(
            "SELECT id, uid, name, nickname, birthday, note, photo_face,
                 CASE
                     WHEN search_name = ?1 THEN 0
                     WHEN search_name LIKE ?2 ESCAPE '\\' THEN 1
                     WHEN search_name LIKE ?3 ESCAPE '\\' THEN 2
                     ELSE 3
                 END AS rank
             FROM contacts
             WHERE search_name LIKE ?4 ESCAPE '\\'
                OR id IN (SELECT contact FROM contact_fields WHERE lower(value) = ?1)
             ORDER BY rank, search_name, id",
        )?;
        let contacts: Vec<Contact> = statement
            .query_map(
                params![
                    q,
                    format!("{}%", like(&q)),
                    format!("% {}%", like(&q)),
                    format!("%{}%", like(&q))
                ],
                row_contact,
            )?
            .collect::<Result<_>>()?;
        contacts.into_iter().map(|c| self.with_fields(c)).collect()
    }

    fn with_fields(&self, mut contact: Contact) -> Result<Contact> {
        let mut statement = self.db.prepare_cached(
            "SELECT kind, label, value FROM contact_fields WHERE contact = ?1 ORDER BY rowid",
        )?;
        contact.fields = statement
            .query_map([contact.id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .filter_map(|row| match row {
                Ok((kind, label, value)) => {
                    Kind::parse(&kind).map(|kind| Ok(Field { kind, label, value }))
                }
                Err(e) => Some(Err(e)),
            })
            .collect::<Result<_>>()?;
        Ok(contact)
    }
}

/// What a contact is found by: its name and nickname, simplified, the
/// nickname after the name (so a name match ranks first).
fn search_name(contact: &NewContact) -> String {
    let name = simplify(contact.name.trim());
    let nickname = simplify(contact.nickname.trim());
    if nickname.is_empty() {
        name
    } else {
        format!("{name} {nickname}")
    }
}

fn write_fields(tx: &rusqlite::Transaction<'_>, id: i64, fields: &[Field]) -> Result<()> {
    for field in fields {
        tx.execute(
            "INSERT INTO contact_fields (contact, kind, label, value) VALUES (?1, ?2, ?3, ?4)",
            params![id, field.kind.as_str(), field.label, field.value.trim()],
        )?;
    }
    Ok(())
}

fn row_contact(row: &rusqlite::Row<'_>) -> Result<Contact> {
    Ok(Contact {
        id: row.get(0)?,
        uid: row.get(1)?,
        name: row.get(2)?,
        nickname: row.get(3)?,
        birthday: row.get(4)?,
        note: row.get(5)?,
        photo_face: row.get(6)?,
        fields: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn anna() -> NewContact {
        NewContact {
            name: "Anna Bergström".into(),
            nickname: "Annie".into(),
            birthday: Some("1990-04-12".into()),
            fields: vec![
                Field {
                    kind: Kind::Email,
                    label: "home".into(),
                    value: "anna@example.org".into(),
                },
                Field {
                    kind: Kind::Phone,
                    label: "mobile".into(),
                    value: "+49 170 1234567".into(),
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn contacts_are_kept_changed_and_removed() {
        let mut library = Library::in_memory().unwrap();
        let id = library.add_contact(&anna()).unwrap();
        let read = library.contact(id).unwrap().unwrap();
        assert_eq!(read.name, "Anna Bergström");
        assert_eq!(read.fields.len(), 2);
        assert_eq!(read.uid.len(), 36);
        assert_eq!(library.contact_by_uid(&read.uid).unwrap().unwrap().id, id);
        let mut changed = anna();
        changed.fields.pop();
        changed.note = "Met at the climbing gym".into();
        library.update_contact(id, &changed).unwrap();
        let read = library.contact(id).unwrap().unwrap();
        assert_eq!(read.fields.len(), 1);
        assert_eq!(read.note, "Met at the climbing gym");
        library.delete_contact(id).unwrap();
        assert!(library.contact(id).unwrap().is_none());
    }

    #[test]
    fn contacts_are_found_as_people_type_them() {
        let mut library = Library::in_memory().unwrap();
        let anna = library.add_contact(&anna()).unwrap();
        let hanna = library
            .add_contact(&NewContact::named("Hanna Schulz"))
            .unwrap();
        let ben = library
            .add_contact(&NewContact::named("Ben Anderson"))
            .unwrap();
        let ids = |q: &str| -> Vec<i64> {
            library
                .find_contacts(q)
                .unwrap()
                .iter()
                .map(|c| c.id)
                .collect()
        };
        // A name's start first, a word's start next, inside a word last.
        assert_eq!(ids("anna"), [anna, hanna]);
        assert_eq!(ids("an"), [anna, ben, hanna]);
        assert_eq!(ids("bergstrom"), [anna]);
        assert_eq!(ids("ANNIE"), [anna]);
        assert_eq!(ids("anna@example.org"), [anna]);
        assert_eq!(ids("100%"), Vec::<i64>::new());
        assert!(ids("").is_empty());
    }

    #[test]
    fn merging_keeps_both_contacts_details() {
        let mut library = Library::in_memory().unwrap();
        let a = library
            .add_contact(&NewContact::named("Anna Bergström"))
            .unwrap();
        let b = library.add_contact(&anna()).unwrap();
        library.merge_contacts(a, b).unwrap();
        let merged = library.contact(a).unwrap().unwrap();
        assert_eq!(merged.fields.len(), 2);
        assert_eq!(merged.nickname, "Annie");
        assert_eq!(merged.birthday.as_deref(), Some("1990-04-12"));
        assert!(library.contact(b).unwrap().is_none());
        assert_eq!(library.contacts().unwrap().len(), 1);
    }
}
