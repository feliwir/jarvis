//! The manuals skill: finds and reads the manual pages in /share/man, as
//! `man` shows them. Pages are rendered by mandoc as Markdown, which the
//! model reads best; long pages are given a section at a time.
//!
//! It is started with a read-only view of the root: it reads the pages
//! and runs mandoc, which inherits that view.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use skills::{Tool, serve};

/// Where manual pages are: man1 ... man9 below it.
const MANUALS: &str = "/share/man";
/// Sections looked in for a page without one, in this order (as `man`).
const SECTIONS: [&str; 9] = ["1", "8", "6", "2", "3", "5", "7", "4", "9"];
/// Most of a page given at once (a tool's answer is at most a message,
/// 4096 bytes); longer ones are given by section or by what is looked
/// for.
const PAGE_MOST: usize = 3800;

/// Every page: (name, section, file).
fn pages() -> Vec<(String, String, PathBuf)> {
    let mut found = Vec::new();
    for section in SECTIONS {
        let dir = Path::new(MANUALS).join(format!("man{section}"));
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let Some(name) = path.file_stem().and_then(|n| n.to_str()) else {
                continue;
            };
            found.push((name.to_string(), section.to_string(), path.clone()));
        }
    }
    found
}

/// The one-line description of a page: `.Nd` (mdoc) or the line after
/// `.SH NAME` (man), as `whatis` shows it.
fn description(path: &Path) -> String {
    let Ok(text) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let mut after_name = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(".Nd ") {
            return rest.trim().to_string();
        }
        if after_name && !line.starts_with('.') {
            let line = line.replace("\\-", "-").replace("\\(em", "-");
            return line
                .split_once(" - ")
                .map(|(_, d)| d)
                .unwrap_or(&line)
                .trim()
                .to_string();
        }
        after_name = line.trim().eq_ignore_ascii_case(".SH NAME") || line.trim() == ".SH \"NAME\"";
    }
    String::new()
}

fn search_manuals(arguments: &Value) -> Result<String, String> {
    let query = arguments["query"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let mut lines = Vec::new();
    for (name, section, path) in pages() {
        let about = description(&path);
        if query.is_empty()
            || name.to_lowercase().contains(&query)
            || about.to_lowercase().contains(&query)
        {
            lines.push(format!("{name}({section}) - {about}"));
        }
    }
    if lines.is_empty() {
        return Ok(format!("No manual page is about \"{query}\"."));
    }
    lines.sort();
    let total = lines.len();
    lines.truncate(80);
    let mut text = lines.join("\n");
    if total > lines.len() {
        text.push_str(&format!(
            "\n... and {} more; ask more precisely.",
            total - lines.len()
        ));
    }
    Ok(text)
}

fn read_manual(arguments: &Value) -> Result<String, String> {
    let wanted = arguments["page"].as_str().unwrap_or("").trim();
    // "ls(1)" names the section too.
    let (name, mut section) = match wanted.split_once('(') {
        Some((name, rest)) => (name.trim(), rest.trim_end_matches(')').trim().to_string()),
        None => (wanted, String::new()),
    };
    if let Some(given) = arguments["section"].as_str().filter(|s| !s.is_empty()) {
        section = given.to_string();
    }
    let all = pages();
    let page = all
        .iter()
        .find(|(n, s, _)| n == name && (section.is_empty() || *s == section))
        .ok_or_else(|| {
            format!("there is no manual page for {wanted}; search_manuals finds pages")
        })?;
    let mut command = std::process::Command::new("mandoc");
    // As text: mandoc writes Markdown only for mdoc(7) pages, and most
    // pages (curl's, coreutils', clap's) are man(7).
    command.args(["-T", "utf8", "-O", "width=100"]).arg(&page.2);
    let ran = skills::run::run(&mut command, Duration::from_secs(20), 1 << 20)?;
    if ran.code != Some(0) && ran.stdout.is_empty() {
        return Err(format!(
            "mandoc could not show {name}: {}",
            ran.stderr.trim()
        ));
    }
    let text = markdown_of(&ran.stdout);
    let find = arguments["find"].as_str().unwrap_or("").trim();
    if !find.is_empty() {
        return Ok(find_in(&text, find, name, &page.1));
    }
    let part = arguments["part"].as_str().unwrap_or("").trim();
    let sections = split_sections(&text);
    if !part.is_empty() {
        return sections
            .iter()
            .find(|(heading, _)| heading.eq_ignore_ascii_case(part))
            .map(|(heading, body)| cut(&format!("# {heading}\n{body}")))
            .ok_or_else(|| {
                let names: Vec<_> = sections.iter().map(|(h, _)| h.as_str()).collect();
                format!(
                    "{name}({}) has no section {part}; it has: {}",
                    page.1,
                    names.join(", ")
                )
            });
    }
    if text.len() <= PAGE_MOST {
        return Ok(text);
    }
    // Long: the beginning, and what else there is.
    let mut out = String::new();
    for (heading, body) in &sections {
        if ["NAME", "SYNOPSIS", "DESCRIPTION"].contains(&heading.as_str()) {
            out.push_str(&format!("# {heading}\n{body}\n"));
        }
    }
    let mut out = cut(&out);
    let names: Vec<_> = sections.iter().map(|(h, _)| h.as_str()).collect();
    out.push_str(&format!(
        "\n\nThis page is long. Its sections: {}. Ask for one with part, e.g. part \"OPTIONS\".",
        names.join(", ")
    ));
    Ok(out)
}

/// A page as mandoc renders it for a terminal, made into Markdown the
/// model reads well: bold and underline (letters overstruck with
/// backspaces) removed, the header and footer lines dropped, section
/// headings (unindented lines) as `# HEADING`, the rest unindented by its
/// usual seven spaces.
fn markdown_of(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    for c in text.chars() {
        if c == '\u{8}' {
            plain.pop();
        } else {
            plain.push(c);
        }
    }
    let lines: Vec<&str> = plain.lines().collect();
    // The first and last lines are the header (LS(1) ... LS(1)) and footer.
    let body = match lines.len() {
        0..=2 => &lines[..],
        n => &lines[1..n - 1],
    };
    let mut out = String::new();
    for line in body {
        if !line.is_empty() && !line.starts_with(' ') {
            out.push_str("# ");
            out.push_str(line.trim());
        } else {
            out.push_str(line.strip_prefix("       ").unwrap_or(line).trim_end());
        }
        out.push('\n');
    }
    // Paragraphs are separated by one empty line.
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    out.trim().to_string()
}

/// The paragraphs of a rendered page that mention any of the words in
/// `find` (an option with its description is one paragraph), most
/// matches first.
fn find_in(text: &str, find: &str, name: &str, section: &str) -> String {
    let words: Vec<String> = find
        .split_whitespace()
        .map(|w| w.to_lowercase())
        .filter(|w| w.len() > 2 || w.starts_with('-'))
        .collect();
    let mut found: Vec<(usize, &str)> = text
        .split("\n\n")
        .filter_map(|paragraph| {
            let lower = paragraph.to_lowercase();
            let hits = words.iter().filter(|w| lower.contains(w.as_str())).count();
            (hits > 0).then_some((hits, paragraph.trim()))
        })
        .collect();
    if found.is_empty() {
        return format!("{name}({section}) does not mention {find}.");
    }
    found.sort_by_key(|(hits, _)| std::cmp::Reverse(*hits));
    let mut out = format!("From {name}({section}), the parts about {find}:\n");
    for (_, paragraph) in found {
        if out.len() + paragraph.len() + 2 > PAGE_MOST {
            out.push_str("\n[more matches left out]");
            break;
        }
        out.push('\n');
        out.push_str(paragraph);
        out.push('\n');
    }
    out
}

/// A rendered page's sections: (heading, text), from its `# HEADING`
/// lines.
fn split_sections(text: &str) -> Vec<(String, String)> {
    let mut sections: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        if let Some(heading) = line.strip_prefix("# ") {
            sections.push((heading.trim().to_string(), String::new()));
        } else if let Some((_, body)) = sections.last_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    sections
}

fn cut(text: &str) -> String {
    if text.len() <= PAGE_MOST {
        return text.to_string();
    }
    let mut end = PAGE_MOST;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[cut off]", &text[..end])
}

fn main() {
    serve(vec![
        Tool {
            name: "search_manuals",
            description: "Searches the manual pages (as `apropos`): pages whose name or \
                          one-line description contains the query, e.g. \"copy\" or \"curl\".",
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "A word to look for; empty lists all pages"}
                }
            }),
            changes: false,
            run: search_manuals,
        },
        Tool {
            name: "read_manual",
            description: "Reads a manual page (as `man`), e.g. \"ls\", \"curl\" or \"mandoc(1)\". \
                          To answer a question about a program, give find: the words to look \
                          for (e.g. \"sort time\"), and get the parts of the page about them. \
                          Long pages otherwise come as their beginning and a list of sections; \
                          ask for one section with part, e.g. \"EXAMPLES\".",
            parameters: json!({
                "type": "object",
                "properties": {
                    "page": {"type": "string", "description": "The page's name, like \"ls\" or \"curl(1)\""},
                    "section": {"type": "string", "description": "The manual section (1 for programs, 5 for files, ...); may be left out"},
                    "find": {"type": "string", "description": "Words to look for in the page, like \"sort time\"; may be left out"},
                    "part": {"type": "string", "description": "One section of the page, like \"OPTIONS\"; may be left out"}
                },
                "required": ["page"]
            }),
            changes: false,
            run: read_manual,
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::markdown_of;

    #[test]
    fn a_rendered_page_becomes_markdown() {
        let page = "LS(1)    General Commands Manual    LS(1)\n\n\
                    N\u{8}NA\u{8}AM\u{8}ME\u{8}E\n       ls - list\n\n\n\
                    O\u{8}OP\u{8}PT\u{8}TI\u{8}IO\u{8}ON\u{8}NS\u{8}S\n       \
                    -\u{8}-t\u{8}t     sort by time\n\nuutils    2026    LS(1)\n";
        assert_eq!(
            markdown_of(page),
            "# NAME\nls - list\n\n# OPTIONS\n-t     sort by time"
        );
    }
}
