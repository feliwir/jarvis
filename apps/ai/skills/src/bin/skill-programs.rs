//! The programs skill: finds the installed programs, opens them in a
//! window, and runs command-line programs.
//!
//! Nothing here lists programs: each one ships a description (`appinfo`),
//! installed in `/share/apps`, so a program is found once it is
//! installed. Programs without one are still named, from the `PATH`. The
//! skill sees the files through a read-only view of the root, and opens
//! programs by asking the desktop (`appinfo::desktop`), which opens only
//! described programs that open a window.
//!
//! Programs it runs itself get what it has, and nothing more: the
//! read-only view of the files (they can read, not change, anything),
//! the network, no terminal and no input. They are stopped after
//! [`TIME_LIMIT`], and only the start of their output is kept.

use std::time::Duration;

use serde_json::{Value, json};
use skills::{Tool, serve, string_parameters};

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
    let windows: Vec<_> = apps.iter().filter(|app| app.window && fits(app)).collect();
    if !windows.is_empty() {
        text.push_str("Programs with a window (open_program opens these):\n");
        for app in &windows {
            text.push_str(&format!(
                "- {}: {}. Also called: {}\n",
                app.name,
                app.description,
                app.keywords.join(", ")
            ));
        }
    }
    let commands: Vec<_> = apps.iter().filter(|app| !app.window && fits(app)).collect();
    if !commands.is_empty() {
        text.push_str("Command-line programs (they need a terminal, so they cannot be opened):\n");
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
        .filter(|app| app.window)
        .collect();
    let app = match appinfo::pick(&apps, wanted) {
        Ok(found) => found,
        Err(several) if several.is_empty() => {
            let names: Vec<_> = apps.iter().map(|app| app.name.as_str()).collect();
            return Err(format!(
                "no program with a window fits \"{wanted}\". Programs with a window: {}",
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
    let opened = appinfo::desktop::open(&app.id)
        .map_err(|why| format!("could not open {}: {why}", app.name))?;
    Ok(format!("Opened {opened} in a new window."))
}

fn run_program(arguments: &Value) -> Result<String, String> {
    let line = arguments["command"].as_str().unwrap_or("").trim();
    let words = skills::run::words(line)?;
    let Some((program, args)) = words.split_first() else {
        return Err("say which program to run, with its arguments".into());
    };
    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .env_clear()
        .env("PATH", search_path())
        .env("HOME", "/")
        .current_dir("/");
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

fn main() {
    serve(vec![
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
            run: find_programs,
        },
        Tool {
            name: "open_program",
            description: "Opens an installed program in a new window on the desktop, by its name \
                          or what it is called (find_programs lists them).",
            parameters: string_parameters(&[("program", "The program's name, like \"Assistant\"")]),
            run: open_program,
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
            run: run_program,
        },
    ])
}
