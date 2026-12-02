//! The programs skill: finds the programs installed on the `PATH` and
//! opens them in a window.
//!
//! Nothing here lists programs: each one says what it is in its own file
//! (`appinfo`), so a program copied into `/bin` can be found and opened.
//! The skill sees the files through a read-only view of the root, and
//! opens programs by asking the desktop (`appinfo::desktop`), which opens
//! only programs that say they open a window.

use serde_json::{Value, json};
use skills::{Tool, serve, string_parameters};

fn search_path() -> String {
    std::env::var("PATH").unwrap_or_else(|_| "/bin".into())
}

fn find_programs(arguments: &Value) -> Result<String, String> {
    let query = arguments["query"].as_str().unwrap_or("").trim().to_lowercase();
    let path = search_path();
    let apps = appinfo::installed(&path);
    let fits = |app: &appinfo::App, file: &str| {
        query.is_empty()
            || appinfo::pick(
                &[(std::path::PathBuf::from(file), app.clone())],
                &query,
            )
            .is_ok()
            || app.description.to_lowercase().contains(&query)
    };
    let mut text = String::new();
    let windows: Vec<_> = apps
        .iter()
        .filter(|(file, app)| app.window && fits(app, &file.to_string_lossy()))
        .collect();
    if !windows.is_empty() {
        text.push_str("Programs with a window (open_program opens these):\n");
        for (file, app) in &windows {
            text.push_str(&format!(
                "- {} ({}): {}. Also called: {}\n",
                app.name,
                file.display(),
                app.description,
                app.keywords.join(", ")
            ));
        }
    }
    let described: Vec<_> = apps
        .iter()
        .filter(|(file, app)| !app.window && fits(app, &file.to_string_lossy()))
        .collect();
    if !described.is_empty() {
        text.push_str("Command-line programs (they need a terminal, so they cannot be opened):\n");
        for (file, app) in &described {
            text.push_str(&format!("- {} ({}): {}\n", app.name, file.display(), app.description));
        }
    }
    // The rest say nothing about themselves: only their file names.
    if query.is_empty() {
        let mut others: Vec<String> = Vec::new();
        for directory in path.split(':').filter(|d| !d.is_empty()) {
            for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !apps.iter().any(|(file, _)| file.file_name() == Some(entry.file_name().as_ref()))
                    && !others.contains(&name)
                {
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
    let apps: Vec<_> = appinfo::installed(&search_path())
        .into_iter()
        .filter(|(_, app)| app.window)
        .collect();
    let names = || {
        apps.iter()
            .map(|(_, app)| app.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (file, app) = match appinfo::pick(&apps, wanted) {
        Ok(found) => found,
        Err(several) if several.is_empty() => {
            return Err(format!(
                "no program with a window fits \"{wanted}\". Programs with a window: {}",
                names()
            ));
        }
        Err(several) => {
            let names: Vec<_> = several.iter().map(|(_, app)| app.name.as_str()).collect();
            return Err(format!("\"{wanted}\" fits several programs: {}", names.join(", ")));
        }
    };
    let opened = appinfo::desktop::open(file)
        .map_err(|why| format!("could not open {}: {why}", app.name))?;
    Ok(format!("Opened {opened} ({}) in a new window.", file.display()))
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
            parameters: string_parameters(&[(
                "program",
                "The program's name, like \"Assistant\"",
            )]),
            run: open_program,
        },
    ])
}
