//! The programs skill: finds the installed programs, opens them in a
//! window, and runs command-line programs.
//!
//! Nothing here lists programs: each one ships a description (`appinfo`),
//! installed in `/share/apps`, so a program is found once it is
//! installed. Programs without one are still named, from the `PATH`. The
//! skill sees the files through a read-only view of the root, and opens
//! programs by asking the desktop (`appinfo::desktop`), which opens only
//! described programs that open a window or run in a terminal (in a
//! terminal window). Nothing else is run in a terminal: the assistant
//! cannot type commands into one.
//!
//! Programs can declare tools of their own (`[tools.*]` in their
//! description): each becomes a tool here, named after the program and
//! the tool (`weather_forecast`), which runs the program with the
//! arguments it declares and answers with what it prints.
//!
//! Programs it runs itself get what it has, and nothing more: the
//! read-only view of the files (they can read, not change, anything),
//! the network, no terminal and no input. They are stopped after
//! [`TIME_LIMIT`], and only the start of their output is kept.

use std::time::Duration;

use std::collections::BTreeMap;

use serde_json::{Value, json};
use skills::{Made, Tool, serve_made, string_parameters};

/// How long a program may run.
const TIME_LIMIT: Duration = Duration::from_secs(30);
/// Most bytes of each output kept for the model.
const OUTPUT_MOST: usize = 6000;

fn search_path() -> String {
    std::env::var("PATH").unwrap_or_else(|_| "/bin".into())
}

fn find_programs(arguments: &Value) -> Result<String, String> {
    let query = arguments["query"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let apps = appinfo::installed();
    let fits = |app: &appinfo::App| {
        query.is_empty()
            || appinfo::pick(std::slice::from_ref(app), &query).is_ok()
            || app.description.to_lowercase().contains(&query)
    };
    let mut text = String::new();
    let windows: Vec<_> = apps.iter().filter(|app| app.opens() && fits(app)).collect();
    if !windows.is_empty() {
        text.push_str(
            "Programs that open in a window (open_program opens these, also with one of \
             their actions and its arguments):\n",
        );
        for app in &windows {
            text.push_str(&format!(
                "- {}{}: {}. Also called: {}\n",
                app.name,
                if app.terminal { " (in a terminal)" } else { "" },
                app.description,
                app.keywords.join(", ")
            ));
            for (name, action) in &app.actions {
                let parameters: Vec<String> = action
                    .parameters
                    .iter()
                    .map(|(parameter, about)| {
                        let optional = if action.optional.contains(parameter) {
                            ", may be left out"
                        } else {
                            ""
                        };
                        format!("{parameter} ({about}{optional})")
                    })
                    .collect();
                text.push_str(&format!(
                    "  - action \"{name}\": {}.{}\n",
                    action.description.trim_end_matches('.'),
                    if parameters.is_empty() {
                        String::new()
                    } else {
                        format!(" Arguments: {}", parameters.join("; "))
                    }
                ));
            }
        }
    }
    for app in apps.iter().filter(|app| fits(app)) {
        for name in app.tools.keys() {
            text.push_str(&format!(
                "{} answers through the tool {} (call it directly).\n",
                app.name,
                tool_name(app, name)
            ));
        }
    }
    let commands: Vec<_> = apps
        .iter()
        .filter(|app| !app.opens() && fits(app))
        .collect();
    if !commands.is_empty() {
        text.push_str(
            "Command-line programs (run_program runs these; the user can run them in a Terminal):\n",
        );
        for app in &commands {
            text.push_str(&format!(
                "- {} ({}): {}\n",
                app.name, app.exec, app.description
            ));
        }
    }
    // The rest have no description: only their names.
    if query.is_empty() {
        let path = search_path();
        let mut others: Vec<String> = Vec::new();
        for directory in path.split(':').filter(|d| !d.is_empty()) {
            for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !apps.iter().any(|app| app.exec == name) && !others.contains(&name) {
                    others.push(name);
                }
            }
        }
        others.sort();
        if !others.is_empty() {
            text.push_str(&format!(
                "Other command-line programs on the PATH ({path}): {}\n",
                others.join(", ")
            ));
        }
    }
    if text.is_empty() {
        text = format!("No installed program fits \"{query}\".");
    }
    Ok(text)
}

fn open_program(arguments: &Value) -> Result<String, String> {
    let wanted = arguments["program"].as_str().unwrap_or("").trim();
    if wanted.is_empty() {
        return Err("say which program to open".into());
    }
    let apps: Vec<_> = appinfo::installed()
        .into_iter()
        .filter(|app| app.opens())
        .collect();
    let app = match appinfo::pick(&apps, wanted) {
        Ok(found) => found,
        Err(several) if several.is_empty() => {
            let names: Vec<_> = apps.iter().map(|app| app.name.as_str()).collect();
            return Err(format!(
                "no program that opens in a window fits \"{wanted}\". Those that do: {}",
                names.join(", ")
            ));
        }
        Err(several) => {
            let names: Vec<_> = several.iter().map(|app| app.name.as_str()).collect();
            return Err(format!(
                "\"{wanted}\" fits several programs: {}",
                names.join(", ")
            ));
        }
    };
    let action = arguments["action"]
        .as_str()
        .map(str::trim)
        .filter(|action| !action.is_empty());
    let mut values = std::collections::BTreeMap::new();
    if let Some(given) = arguments["arguments"].as_object() {
        for (name, value) in given {
            let value = match value {
                Value::String(text) => text.clone(),
                Value::Null => continue,
                other => other.to_string(),
            };
            values.insert(name.clone(), value);
        }
    }
    if action.is_none() && !values.is_empty() {
        return Err(format!(
            "arguments need an action; {} has: {}",
            app.name,
            app.actions.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    // Checked here too, for a clear answer before the desktop is asked.
    if let Some(action) = action {
        app.arguments(action, &values)?;
    }
    let request = appinfo::desktop::Request {
        id: app.id.clone(),
        action: action.map(str::to_string),
        values,
    };
    let opened = appinfo::desktop::send(&request)
        .map_err(|why| format!("could not open {}: {why}", app.name))?;
    Ok(match action {
        Some(action) => format!("Opened {opened} in a new window ({action})."),
        None => format!("Opened {opened} in a new window."),
    })
}

/// A command for `program` with only what this skill gives programs: the
/// `PATH`, no home of their own, and the root as the working directory.
fn sandboxed(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command
        .env_clear()
        .env("PATH", search_path())
        .env("HOME", "/")
        .current_dir("/");
    command
}

/// The name the model calls a program's tool by: `weather_forecast`.
fn tool_name(app: &appinfo::App, tool: &str) -> String {
    format!("{}_{tool}", app.id).replace(['-', '.'], "_")
}

/// The tools the installed programs declare, as tools of this skill;
/// none whose name is `taken`.
fn program_tools(taken: &[String]) -> Vec<Made> {
    let mut made: Vec<Made> = Vec::new();
    for app in appinfo::installed() {
        for (name, tool) in &app.tools {
            let called = tool_name(&app, name);
            if taken.contains(&called) || made.iter().any(|m| m.name == called) {
                eprintln!(
                    "skill-programs: {called} is taken; {}'s tool is left out",
                    app.name
                );
                continue;
            }
            let properties: serde_json::Map<String, Value> = tool
                .parameters
                .iter()
                .map(|(parameter, about)| {
                    (
                        parameter.clone(),
                        json!({"type": "string", "description": about}),
                    )
                })
                .collect();
            let required: Vec<&String> = tool
                .parameters
                .keys()
                .filter(|parameter| !tool.optional.contains(parameter))
                .collect();
            let (app, name) = (app.clone(), name.clone());
            made.push(Made {
                name: called,
                description: format!("{} (from the {} program)", tool.description, app.name),
                parameters: json!({"type": "object", "properties": properties, "required": required}),
                shows: tool.show.as_ref().map(|_| app.name.clone()),
                // Changing, unless it says it does not.
                changes: tool.changes != Some(false),
                run: Box::new(move |arguments| run_tool(&app, &name, arguments)),
            });
        }
    }
    made
}

/// Runs `app` for its tool `name` with `arguments`: what it printed, or
/// why it failed.
fn run_tool(app: &appinfo::App, name: &str, arguments: &Value) -> Result<String, String> {
    let mut values = BTreeMap::new();
    if let Some(given) = arguments.as_object() {
        for (parameter, value) in given {
            let value = match value {
                Value::String(text) => text.trim().to_string(),
                Value::Null => continue,
                other => other.to_string(),
            };
            values.insert(parameter.clone(), value);
        }
    }
    let args = app.tool_arguments(name, &values)?;
    let program = app
        .program(&search_path())
        .ok_or_else(|| format!("{} ({}) is not installed", app.name, app.exec))?;
    let mut command = sandboxed(program);
    command.args(args);
    let ran = skills::run::run(&mut command, TIME_LIMIT, OUTPUT_MOST)?;
    let output = ran.stdout.trim_end();
    match (ran.timed_out, ran.code) {
        (true, _) => Err(format!(
            "{} did not answer within {} seconds",
            app.name,
            TIME_LIMIT.as_secs()
        )),
        (false, Some(0)) if output.is_empty() => Ok(format!("{} printed nothing.", app.name)),
        (false, Some(0)) => Ok(output.to_string()),
        _ => Err(format!(
            "{} failed: {}",
            app.name,
            match ran.stderr.trim() {
                "" => output,
                why => why,
            }
        )),
    }
}

fn run_program(arguments: &Value) -> Result<String, String> {
    let line = arguments["command"].as_str().unwrap_or("").trim();
    let words = skills::run::words(line)?;
    let Some((program, args)) = words.split_first() else {
        return Err("say which program to run, with its arguments".into());
    };
    let mut command = sandboxed(program);
    command.args(args);
    let ran = skills::run::run(&mut command, TIME_LIMIT, OUTPUT_MOST)?;
    let mut text = match (ran.timed_out, ran.code) {
        (true, _) => format!(
            "{program} was stopped after {} seconds.\n",
            TIME_LIMIT.as_secs()
        ),
        (false, Some(0)) => format!("{program} succeeded.\n"),
        (false, Some(code)) => format!("{program} failed with exit code {code}.\n"),
        (false, None) => format!("{program} was stopped by a signal.\n"),
    };
    let cut = |s: &str| {
        if s.len() >= OUTPUT_MOST {
            " (cut off)"
        } else {
            ""
        }
    };
    if !ran.stdout.is_empty() {
        text.push_str(&format!(
            "Output{}:\n{}\n",
            cut(&ran.stdout),
            ran.stdout.trim_end()
        ));
    }
    if !ran.stderr.is_empty() {
        text.push_str(&format!(
            "Errors{}:\n{}\n",
            cut(&ran.stderr),
            ran.stderr.trim_end()
        ));
    }
    if ran.stdout.is_empty() && ran.stderr.is_empty() {
        text.push_str("It printed nothing.\n");
    }
    Ok(text)
}

/// Fetches a web page with curl (following redirects) and gives its
/// status, where it ended up, and its text.
fn fetch_url(arguments: &Value) -> Result<String, String> {
    let mut url = arguments["url"].as_str().unwrap_or("").trim().to_string();
    if url.is_empty() {
        return Err("say which address to fetch".into());
    }
    if !url.contains("://") {
        url = format!("https://{url}");
    }
    // The body, then a line with what curl found out.
    const MARK: &str = "\n@@jarvis-fetch@@";
    let mut command = std::process::Command::new("curl");
    command
        .args(["-sSL", "--max-time", "25", "--max-redirs", "10", "-w"])
        .arg(format!(
            "{MARK} %{{http_code}} %{{url_effective}} %{{content_type}}"
        ))
        .arg(&url)
        .env_clear()
        .env("PATH", search_path())
        .env("HOME", "/");
    let ran = skills::run::run(&mut command, TIME_LIMIT, 1 << 20)?;
    let about = ran.stdout.rsplit_once(MARK).map_or("", |(_, about)| about);
    let mut about = about.trim().splitn(3, ' ');
    let status = about.next().unwrap_or("");
    let landed = about.next().unwrap_or(&url);
    let kind = about.next().unwrap_or("");
    if ran.code != Some(0) || status.is_empty() || status == "000" {
        return Err(format!("could not fetch {url}: {}", ran.stderr.trim()));
    }
    // The body as the server sent it, decoded by the charset it names:
    // Latin-1 pages are common still.
    let raw = &ran.stdout_bytes;
    let body_end = raw
        .windows(MARK.len())
        .rposition(|w| w == MARK.as_bytes())
        .unwrap_or(raw.len());
    let body_bytes = &raw[..body_end];
    let latin1 = ["iso-8859-1", "latin1", "windows-1252"]
        .iter()
        .any(|c| kind.to_lowercase().contains(c));
    let body = if latin1 {
        body_bytes.iter().map(|&b| b as char).collect()
    } else {
        String::from_utf8_lossy(body_bytes).into_owned()
    };
    let text = if kind.contains("html") || body.trim_start().starts_with('<') {
        text_of_html(&body)
    } else {
        body
    };
    let mut text = text.trim().to_string();
    let most = 3000;
    if text.len() > most {
        let mut end = most;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str(" [cut off]");
    }
    Ok(format!(
        "Fetched {landed} (asked for {url}): HTTP status {status}, {kind}.\nText:\n{text}"
    ))
}

/// The readable text of an HTML page: without scripts, styles and tags,
/// with entities for the common characters decoded and spaces collapsed.
fn text_of_html(html: &str) -> String {
    let mut out = String::new();
    let lower = html.to_lowercase();
    let mut at = 0;
    while at < html.len() {
        let Some(open) = lower[at..].find('<').map(|i| at + i) else {
            out.push_str(&html[at..]);
            break;
        };
        out.push_str(&html[at..open]);
        // Skip whole script and style elements.
        let skip_to = ["script", "style", "noscript"].iter().find_map(|tag| {
            lower[open + 1..]
                .starts_with(tag)
                .then(|| lower[open..].find(&format!("</{tag}")).map(|i| open + i))
                .flatten()
        });
        let from = skip_to.unwrap_or(open);
        match lower[from..].find('>') {
            Some(close) => {
                out.push(' ');
                at = from + close + 1;
            }
            None => break,
        }
    }
    decode_entities(&out)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `&amp;`, `&#246;`, `&#xF6;` and the other common entities, decoded.
fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest[..rest.len().min(12)].find(';');
        let decoded = end.and_then(|end| {
            let name = &rest[1..end];
            let c = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                "copy" => '©',
                "reg" => '®',
                "euro" => '€',
                "mdash" => '—',
                "ndash" => '–',
                "hellip" => '…',
                _ => {
                    let number = name.strip_prefix('#')?;
                    let value = match number.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => number.parse().ok()?,
                    };
                    char::from_u32(value)?
                }
            };
            Some((c, end + 1))
        });
        match decoded {
            Some((c, length)) => {
                out.push(c);
                rest = &rest[length..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn main() {
    let mut tools: Vec<Made> = vec![
        Tool {
            name: "find_programs",
            description: "Finds the programs installed on this computer: which ones open a \
                          window, what each does, and the command-line programs. Give a query \
                          to look for something, or none for all.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "What to look for, like \"chat\" or \"editor\"; may be left out"}
                }
            }),
            changes: false,
            run: find_programs,
        },
        Tool {
            name: "open_program",
            description: "Opens an installed program in a new window on the desktop, by its name \
                          or what it is called (find_programs lists them), e.g. \"Terminal\" \
                          for a terminal with a shell. With an action (find_programs lists \
                          each program's), it opens showing something for the user: e.g. \
                          program \"Files\", action \"search\", arguments {\"text\": \"report\"}; \
                          program \"Calculator\", action \"calculate\", arguments \
                          {\"expression\": \"12*(3+4)\"}.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "program": {"type": "string", "description": "The program's name, like \"Files\""},
                    "action": {"type": "string", "description": "One of the program's actions; may be left out"},
                    "arguments": {
                        "type": "object",
                        "description": "The action's arguments by name, as text",
                        "additionalProperties": {"type": "string"}
                    }
                },
                "required": ["program"]
            }),
            changes: false,
            run: open_program,
        },
        Tool {
            name: "fetch_url",
            description: "Fetches a web page or any URL from the internet (follows redirects) \
                          and returns its HTTP status and its text, e.g. for \"fetch google.com\" \
                          or \"what is on example.com\".",
            parameters: string_parameters(&[(
                "url",
                "The address, like \"https://example.com/\" or \"google.com\"",
            )]),
            changes: false,
            run: fetch_url,
        },
        Tool {
            name: "run_program",
            description: "Runs a command-line program on this computer and returns what it \
                          printed, e.g. \"curl -sS https://example.com/\", \"ls -l /bin\", \
                          \"cat /etc/passwd\". One program with its arguments, no shell \
                          (no pipes or redirections). It can read files and use the network, \
                          but not change files, and is stopped after 30 seconds.",
            parameters: string_parameters(&[(
                "command",
                "The program and its arguments, as on a command line",
            )]),
            changes: false,
            run: run_program,
        },
    ]
    .into_iter()
    .map(Made::from)
    .collect();
    let taken: Vec<String> = tools.iter().map(|tool| tool.name.clone()).collect();
    tools.extend(program_tools(&taken));
    serve_made(tools)
}

#[cfg(test)]
mod tests {
    use super::{program_tools, text_of_html};
    use serde_json::json;

    #[test]
    fn programs_tools_run_them() {
        let dir = std::env::temp_dir().join(format!("skill-programs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("say-it.toml"),
            "name = \"Say\"\nexec = \"echo\"\n[tools.aloud]\ndescription = \"Says it\"\n\
             args = [\"--\", \"{text}\", \"{more}\"]\nparameters = { text = \"What\", more = \"More\" }\n\
             optional = [\"more\"]\n",
        )
        .unwrap();
        // Only this test reads them.
        unsafe { std::env::set_var("APPS_PATH", &dir) };
        let tools = program_tools(&[]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(tools.len(), 1);
        let tool = &tools[0];
        assert_eq!(tool.name, "say_it_aloud");
        assert!(
            tool.description
                .starts_with("Says it (from the Say program)")
        );
        assert_eq!(tool.parameters["required"], json!(["text"]));
        assert_eq!(
            (tool.run)(&json!({"text": "a b; c"})),
            Ok("-- a b; c".into())
        );
        assert!((tool.run)(&json!({})).unwrap_err().contains("needs text"));
    }

    #[test]
    fn html_becomes_its_text() {
        let html = "<html><head><style>p{}</style><script>var x = '<b>';</script></head>\
                    <body><h1>Example&nbsp;Domain</h1><p>For <a href=\"x\">use</a> &amp; more.</p></body></html>";
        assert_eq!(text_of_html(html), "Example Domain For use & more.");
        assert_eq!(
            text_of_html("&Uuml;ber &#246;l &#xE4; &copy; R&D &amp"),
            "&Uuml;ber öl ä © R&D &amp"
        );
    }
}
