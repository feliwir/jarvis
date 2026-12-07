//! Without a window: what is known of people, as text, for the assistant
//! and the shell.

use library::Library;
use library::contacts::Contact;

/// One contact, line by line.
pub fn describe(library: &Library, contact: &Contact) -> String {
    let mut out = format!("{}\n", contact.name);
    if !contact.nickname.is_empty() {
        out.push_str(&format!("Nickname: {}\n", contact.nickname));
    }
    if let Some(birthday) = &contact.birthday {
        out.push_str(&format!("Birthday: {birthday}\n"));
    }
    for field in &contact.fields {
        let label = if field.label.is_empty() {
            String::new()
        } else {
            format!(" ({})", field.label)
        };
        out.push_str(&format!("{}{label}: {}\n", field.kind.name(), field.value));
    }
    if !contact.note.is_empty() {
        out.push_str(&format!("Note: {}\n", contact.note.replace('\n', " ")));
    }
    if let Ok((confirmed, suggested)) = library.face_counts(contact.id) {
        let photos = match (confirmed, suggested) {
            (0, 0) => "in no photos known".to_string(),
            (c, 0) => format!("in {c} photo{}", plural(c)),
            (c, s) => format!(
                "in {c} photo{} for certain, maybe in {s} more (not confirmed)",
                plural(c)
            ),
        };
        out.push_str(&format!("Photos: {photos}\n"));
    }
    out
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// The people `name` may mean.
pub fn find(library: &Library, name: &str) -> Result<String, String> {
    let found = library.find_contacts(name).map_err(|e| e.to_string())?;
    if found.is_empty() {
        return Ok(format!("No contact matches “{name}”.\n"));
    }
    let mut out = String::new();
    if found.len() > 1 {
        out.push_str(&format!("{} contacts match “{name}”:\n\n", found.len()));
    }
    for contact in found.iter().take(10) {
        out.push_str(&describe(library, contact));
        out.push('\n');
    }
    if found.len() > 10 {
        out.push_str(&format!("And {} more.\n", found.len() - 10));
    }
    Ok(out)
}

/// Everyone, a line each.
pub fn list(library: &Library) -> Result<String, String> {
    let all = library.contacts().map_err(|e| e.to_string())?;
    if all.is_empty() {
        return Ok("There are no contacts yet.\n".into());
    }
    let mut out = format!("{} contact{}:\n", all.len(), plural(all.len()));
    for contact in &all {
        let reach = contact
            .fields
            .first()
            .map(|f| format!(" — {}", f.value))
            .unwrap_or_default();
        out.push_str(&format!("{}{reach}\n", contact.name));
    }
    Ok(out)
}

/// Adds or updates the people in vCard text; how many of each.
pub fn import(library: &mut Library, text: &str) -> Result<(usize, usize), String> {
    let (mut added, mut updated) = (0, 0);
    for mut contact in library::vcard::read(text) {
        // Known by its UID; without one (many programs write none), by
        // its name, if one contact alone has it.
        let known = if contact.uid.is_empty() {
            let all = library.contacts().map_err(|e| e.to_string())?;
            let mut named = all.into_iter().filter(|c| c.name == contact.name);
            match (named.next(), named.next()) {
                (Some(only), None) => Some(only),
                _ => None,
            }
        } else {
            library
                .contact_by_uid(&contact.uid)
                .map_err(|e| e.to_string())?
        };
        match known {
            Some(known) => {
                contact.uid = known.uid;
                library
                    .update_contact(known.id, &contact)
                    .map_err(|e| e.to_string())?;
                updated += 1;
            }
            None => {
                library.add_contact(&contact).map_err(|e| e.to_string())?;
                added += 1;
            }
        }
    }
    Ok((added, updated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use library::contacts::{Field, Kind, NewContact};

    #[test]
    fn people_are_described_found_and_imported() {
        let mut library = Library::in_memory().unwrap();
        assert_eq!(list(&library).unwrap(), "There are no contacts yet.\n");
        let text = "BEGIN:VCARD\nVERSION:4.0\nUID:u1\nFN:Anna Berg\nEMAIL:anna@example.org\nEND:VCARD\n\
                    BEGIN:VCARD\nVERSION:4.0\nFN:Ben Ode\nEND:VCARD\n";
        assert_eq!(import(&mut library, text).unwrap(), (2, 0));
        // Again: Anna is known by her UID, Ben by his name.
        assert_eq!(import(&mut library, text).unwrap(), (0, 2));
        assert_eq!(library.contacts().unwrap().len(), 2);
        let said = find(&library, "anna").unwrap();
        assert!(said.starts_with("Anna Berg\n"), "{said}");
        assert!(said.contains("E-mail: anna@example.org"), "{said}");
        assert!(said.contains("Photos: in no photos known"), "{said}");
        assert!(find(&library, "ben").unwrap().starts_with("Ben Ode\n"));
        // Two Bens: a third card without a UID is neither of them.
        library.add_contact(&NewContact::named("Ben Ode")).unwrap();
        assert_eq!(import(&mut library, text).unwrap(), (1, 1));
        assert!(
            find(&library, "ben")
                .unwrap()
                .starts_with("3 contacts match")
        );
        assert!(
            find(&library, "zed")
                .unwrap()
                .starts_with("No contact matches")
        );
        let id = library
            .add_contact(&NewContact {
                name: "Cleo".into(),
                fields: vec![Field {
                    kind: Kind::Phone,
                    label: "mobile".into(),
                    value: "555".into(),
                }],
                ..Default::default()
            })
            .unwrap();
        let cleo = library.contact(id).unwrap().unwrap();
        assert!(describe(&library, &cleo).contains("Phone (mobile): 555"));
        assert!(list(&library).unwrap().contains("Cleo — 555"));
    }
}
