//! vCard (RFC 6350, and the 3.0 most programs still write): contacts to
//! and from other programs and phones.
//!
//! Written: UID, FN, N, NICKNAME, BDAY, EMAIL, TEL, ADR, URL, NOTE, the
//! labels as TYPE. Read: the same, from 3.0 or 4.0, folded lines
//! unfolded, groups (`item1.EMAIL`) and other properties ignored. An
//! address is kept as one line of text.

use crate::contacts::{Contact, Field, Kind, NewContact};

/// `text` with vCard's special characters escaped.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            ',' => out.push_str("\\,"),
            ';' => out.push_str("\\;"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(c) => out.push(c),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Splits a structured value at `;` not escaped, each part unescaped.
fn parts(value: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut escaped = false;
    for c in value.chars() {
        if escaped {
            parts.last_mut().unwrap().push('\\');
            parts.last_mut().unwrap().push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == ';' {
            parts.push(String::new());
        } else {
            parts.last_mut().unwrap().push(c);
        }
    }
    parts.iter().map(|p| unescape(p)).collect()
}

/// A line of at most 75 bytes, longer ones folded (cut between
/// characters, each further line starting with a space).
fn fold(line: &str, out: &mut String) {
    let mut width = 0;
    for c in line.chars() {
        if width + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(c);
        width += c.len_utf8();
    }
    out.push_str("\r\n");
}

/// The name split as vCard's N wants it: family name; given names.
fn structured_name(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    match words.split_last() {
        Some((last, given)) if !given.is_empty() => {
            format!("{};{};;;", escape(last), escape(&given.join(" ")))
        }
        _ => format!(";{};;;", escape(name.trim())),
    }
}

/// `contact` as a vCard 4.0.
pub fn write(contact: &Contact) -> String {
    let mut out = String::new();
    let mut line = |text: String| fold(&text, &mut out);
    line("BEGIN:VCARD".into());
    line("VERSION:4.0".into());
    line(format!("UID:{}", escape(&contact.uid)));
    line(format!("FN:{}", escape(&contact.name)));
    line(format!("N:{}", structured_name(&contact.name)));
    if !contact.nickname.is_empty() {
        line(format!("NICKNAME:{}", escape(&contact.nickname)));
    }
    if let Some(birthday) = &contact.birthday {
        let date = match birthday.strip_prefix("--") {
            Some(rest) => format!("--{}", rest.replace('-', "")),
            None => birthday.replace('-', ""),
        };
        line(format!("BDAY:{date}"));
    }
    for field in &contact.fields {
        let name = match field.kind {
            Kind::Email => "EMAIL",
            Kind::Phone => "TEL",
            Kind::Address => "ADR",
            Kind::Url => "URL",
        };
        let label = match field.label.as_str() {
            "" => String::new(),
            "mobile" => ";TYPE=cell".into(),
            label => format!(";TYPE={}", escape(label)),
        };
        let value = match field.kind {
            Kind::Address => format!(";;{};;;;", escape(&field.value)),
            _ => escape(&field.value),
        };
        line(format!("{name}{label}:{value}"));
    }
    if !contact.note.is_empty() {
        line(format!("NOTE:{}", escape(&contact.note)));
    }
    line("END:VCARD".into());
    out
}

/// `contacts` as one file of vCards.
pub fn write_all(contacts: &[Contact]) -> String {
    contacts.iter().map(write).collect()
}

/// A birthday as `YYYY-MM-DD` (or `--MM-DD`), from vCard's forms:
/// `19900412`, `1990-04-12`, `--0412`, `--04-12`, with a time after.
fn birthday(value: &str) -> Option<String> {
    let date = value.split('T').next()?.trim();
    let digits: String = date.chars().filter(char::is_ascii_digit).collect();
    if let Some(rest) = date.strip_prefix("--") {
        let digits: String = rest.chars().filter(char::is_ascii_digit).collect();
        return (digits.len() == 4).then(|| format!("--{}-{}", &digits[..2], &digits[2..]));
    }
    (digits.len() == 8).then(|| format!("{}-{}-{}", &digits[..4], &digits[4..6], &digits[6..]))
}

/// The contacts in `text`: one or more vCards.
pub fn read(text: &str) -> Vec<NewContact> {
    // Lines unfolded: a line starting with a space or tab continues the
    // one before.
    let mut lines: Vec<String> = Vec::new();
    for raw in text.lines() {
        if let Some(rest) = raw.strip_prefix([' ', '\t'])
            && let Some(last) = lines.last_mut()
        {
            last.push_str(rest);
        } else {
            lines.push(raw.to_string());
        }
    }
    let mut contacts = Vec::new();
    let mut current: Option<NewContact> = None;
    let mut family_given: Option<String> = None;
    for line in lines {
        let Some((head, value)) = line.split_once(':') else {
            continue;
        };
        let mut params = head.split(';');
        let name = params.next().unwrap_or("");
        // Without a group prefix (item1.EMAIL).
        let name = name.rsplit('.').next().unwrap_or(name).to_ascii_uppercase();
        let label = params
            .filter_map(|p| {
                let (key, value) = p.split_once('=').unwrap_or(("TYPE", p));
                key.eq_ignore_ascii_case("TYPE")
                    .then(|| value.to_lowercase())
            })
            .flat_map(|types| {
                types
                    .split(',')
                    .map(|t| t.trim_matches('"').to_string())
                    .collect::<Vec<_>>()
            })
            .find(|t| !matches!(t.as_str(), "internet" | "pref" | "voice" | "x400"))
            .map(|t| if t == "cell" { "mobile".to_string() } else { t })
            .unwrap_or_default();
        match name.as_str() {
            "BEGIN" if value.eq_ignore_ascii_case("VCARD") => {
                current = Some(NewContact::default());
                family_given = None;
            }
            "END" if value.eq_ignore_ascii_case("VCARD") => {
                if let Some(mut contact) = current.take() {
                    if contact.name.is_empty() {
                        contact.name = family_given.take().unwrap_or_default();
                    }
                    if !contact.name.is_empty() {
                        contacts.push(contact);
                    }
                }
            }
            _ => {
                let Some(contact) = current.as_mut() else {
                    continue;
                };
                let field = |kind| Field {
                    kind,
                    label: label.clone(),
                    value: unescape(value).trim().to_string(),
                };
                match name.as_str() {
                    "UID" => contact.uid = unescape(value),
                    "FN" => contact.name = unescape(value).trim().to_string(),
                    "N" => {
                        let p = parts(value);
                        let given = p.get(1).map_or("", |s| s.as_str());
                        let family = p.first().map_or("", |s| s.as_str());
                        let name = format!("{given} {family}").trim().to_string();
                        family_given = (!name.is_empty()).then_some(name);
                    }
                    "NICKNAME" => contact.nickname = unescape(value),
                    "BDAY" => contact.birthday = birthday(value),
                    "NOTE" => contact.note = unescape(value),
                    "EMAIL" => contact.fields.push(field(Kind::Email)),
                    "TEL" => {
                        let mut f = field(Kind::Phone);
                        f.value = f.value.trim_start_matches("tel:").to_string();
                        contact.fields.push(f);
                    }
                    "URL" => contact.fields.push(field(Kind::Url)),
                    "ADR" => {
                        let address: Vec<String> = parts(value)
                            .into_iter()
                            .map(|p| p.trim().to_string())
                            .filter(|p| !p.is_empty())
                            .collect();
                        if !address.is_empty() {
                            contact.fields.push(Field {
                                kind: Kind::Address,
                                label: label.clone(),
                                value: address.join(", "),
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    contacts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_contacts_read_back_the_same() {
        let contact = Contact {
            id: 1,
            uid: "1234-abcd".into(),
            name: "Anna Bergström".into(),
            nickname: "Annie".into(),
            birthday: Some("1990-04-12".into()),
            note: "Likes climbing; met in Berlin,\nsummer 2019. A long note that goes on for more than seventy-five bytes, so it is folded".into(),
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
                Field {
                    kind: Kind::Address,
                    label: "home".into(),
                    value: "Hauptstraße 1, 10115 Berlin".into(),
                },
            ],
            photo_face: None,
        };
        let text = write(&contact);
        assert!(text.lines().all(|l| l.len() <= 75), "{text}");
        assert!(text.contains("N:Bergström;Anna;;;"));
        assert!(text.contains("TEL;TYPE=cell:+49 170 1234567"));
        let read = read(&text);
        assert_eq!(read.len(), 1);
        let back = &read[0];
        assert_eq!(back.uid, contact.uid);
        assert_eq!(back.name, contact.name);
        assert_eq!(back.nickname, contact.nickname);
        assert_eq!(back.birthday, contact.birthday);
        assert_eq!(back.note, contact.note);
        assert_eq!(back.fields, contact.fields);
    }

    #[test]
    fn other_programs_vcards_are_read() {
        let text = "BEGIN:VCARD\r\nVERSION:3.0\r\nN:Doe;John;;;\r\n\
                    item1.EMAIL;type=INTERNET;type=pref:john@example.com\r\n\
                    TEL;TYPE=WORK,VOICE:555-1234\r\nBDAY:--0612\r\nX-SOMETHING:else\r\n\
                    NOTE:first line\r\n  continued\r\nEND:VCARD\r\n\
                    BEGIN:VCARD\nVERSION:4.0\nFN:Zoë\nTEL;VALUE=uri:tel:+1-555-0100\nEND:VCARD\n\
                    BEGIN:VCARD\nVERSION:4.0\nEND:VCARD\n";
        let contacts = read(text);
        assert_eq!(contacts.len(), 2, "one has no name");
        let john = &contacts[0];
        assert_eq!(john.name, "John Doe");
        assert_eq!(john.birthday.as_deref(), Some("--06-12"));
        assert_eq!(john.note, "first line continued");
        assert_eq!(john.fields[0].value, "john@example.com");
        assert_eq!(john.fields[0].label, "");
        assert_eq!(john.fields[1].label, "work");
        assert_eq!(contacts[1].fields[0].value, "+1-555-0100");
    }
}
