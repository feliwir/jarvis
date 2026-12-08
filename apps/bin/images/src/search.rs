//! Finding photos in the library: of a person, with words in their
//! descriptions, in a folder, from a period. `images --find` prints them
//! (for the assistant); `images --person NAME` shows them in the window.

use std::path::PathBuf;

use library::Library;
use library::contacts::Contact;
use library::photos::{Found, Query};

/// At most this many photos are listed; the count says how many there
/// are.
pub const LISTED: usize = 30;

/// What to look for, as asked.
#[derive(Clone, Debug, Default)]
pub struct Search {
    /// A contact's name (or the start of it).
    pub person: Option<String>,
    /// A contact by id (from Contacts, which knows which one).
    pub contact: Option<i64>,
    /// Also where the person is only suggested.
    pub maybe: bool,
    pub words: Option<String>,
    pub folder: Option<PathBuf>,
    pub from: Option<String>,
    pub to: Option<String>,
}

/// The person asked for: by id, or the contact whose name fits best.
pub fn person(library: &Library, search: &Search) -> Result<Option<Contact>, String> {
    if let Some(id) = search.contact {
        return library
            .contact(id)
            .map_err(|e| e.to_string())?
            .map(Some)
            .ok_or_else(|| "That contact is gone.".to_string());
    }
    let Some(name) = search.person.as_deref().map(str::trim) else {
        return Ok(None);
    };
    let found = library.find_contacts(name).map_err(|e| e.to_string())?;
    match found.into_iter().next() {
        Some(contact) => Ok(Some(contact)),
        None => Err(format!("No contact is called “{name}”.")),
    }
}

/// The photos `search` asks for, newest first, at most `limit` of them
/// (0: all), and the person it was about.
pub fn photos(
    library: &Library,
    search: &Search,
    limit: usize,
) -> Result<(Found, Option<Contact>), String> {
    let contact = person(library, search)?;
    let query = Query {
        person: contact.as_ref().map(|c| c.id),
        include_suggested: search.maybe,
        text: search.words.clone(),
        folder: search.folder.clone(),
        from: search.from.clone(),
        to: search.to.clone(),
        limit,
    };
    let found = library.find_photos(&query).map_err(|e| e.to_string())?;
    Ok((found, contact))
}

/// `images --find`: the photos found, a line each, for people and the
/// assistant.
pub fn find(library: &Library, search: &Search) -> Result<String, String> {
    let (found, contact) = photos(library, search, LISTED)?;
    let mut out = String::new();
    let what = match &contact {
        Some(contact) => format!("Photos of {}", contact.name),
        None => "Photos".to_string(),
    };
    match found.total {
        0 => {
            out.push_str(&format!("{what}: none found.\n"));
            if let Some(contact) = &contact
                && !search.maybe
                && let Ok((_, suggested)) = library.face_counts(contact.id)
                && suggested > 0
            {
                out.push_str(&format!(
                    "{} may be in {suggested} more, not confirmed yet.\n",
                    contact.name
                ));
            }
            return Ok(out);
        }
        1 => out.push_str(&format!("{what}: 1 found.\n")),
        n => out.push_str(&format!("{what}: {n} found, the newest first.\n")),
    }
    for photo in &found.photos {
        let when = photo.taken.as_deref().unwrap_or("date unknown");
        out.push_str(&format!("{when}  {}", photo.path.display()));
        if let Some(contact) = &contact
            && search.maybe
            && !confirmed_in(library, photo.id, contact.id)
        {
            out.push_str("  (maybe: not confirmed)");
        }
        out.push('\n');
        if let Some(text) = &photo.description {
            let short: String = text.chars().take(120).collect();
            let more = if text.chars().count() > 120 {
                "…"
            } else {
                ""
            };
            out.push_str(&format!("    {short}{more}\n"));
        }
    }
    if found.total > found.photos.len() {
        out.push_str(&format!(
            "… and {} more.\n",
            found.total - found.photos.len()
        ));
    }
    Ok(out)
}

fn confirmed_in(library: &Library, photo: i64, contact: i64) -> bool {
    library.faces_in(photo).is_ok_and(|faces| {
        faces
            .iter()
            .any(|f| f.contact == Some(contact) && f.state == library::faces::State::Confirmed)
    })
}
