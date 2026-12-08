//! The files skill: lists and reads files anywhere in the file tree. It is
//! started with a read-only view of the root (`jarvis_proto::file::
//! READ_ONLY`), so it can change nothing, also not if it misbehaved.

use serde_json::Value;
use skills::{Tool, serve, string_parameters};

/// Most bytes of a file it hands to the model.
const READ_MAX: usize = 3000;

/// The path the model named, from the root.
fn path(arguments: &Value) -> String {
    let given = arguments["path"].as_str().unwrap_or("/");
    format!("/{}", given.trim_start_matches('/'))
}

fn list_directory(arguments: &Value) -> Result<String, String> {
    let path = path(arguments);
    let mut entries: Vec<String> = std::fs::read_dir(&path)
        .map_err(|e| format!("{}: {e}", path))?
        .filter_map(|entry| entry.ok())
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            match entry.metadata() {
                Ok(meta) if meta.is_dir() => format!("{name}/ (directory)"),
                Ok(meta) => format!("{name} ({} bytes)", meta.len()),
                Err(_) => name,
            }
        })
        .collect();
    entries.sort();
    if entries.is_empty() {
        return Ok(format!("{} is empty.", path));
    }
    Ok(format!("{}:\n{}", path, entries.join("\n")))
}

fn read_file(arguments: &Value) -> Result<String, String> {
    use std::io::Read;
    let path = path(arguments);
    let mut file = std::fs::File::open(&path).map_err(|e| format!("{}: {e}", path))?;
    let mut bytes = vec![0u8; READ_MAX];
    let n = file.read(&mut bytes).map_err(|e| e.to_string())?;
    bytes.truncate(n);
    let size = file.metadata().map(|m| m.len()).unwrap_or(n as u64);
    match String::from_utf8(bytes) {
        Ok(text) if size as usize > n => Ok(format!(
            "{text}\n[the first {n} of {size} bytes of {}]",
            path
        )),
        Ok(text) => Ok(text),
        Err(_) => Ok(format!("{} is not text ({size} bytes).", path)),
    }
}

fn main() {
    serve(vec![
        Tool {
            name: "list_directory",
            description: "Lists the files in any directory of the file system, for reading \
                          only: / is the root, /bin holds the programs, /mnt/data is the data \
                          disk.",
            parameters: string_parameters(&[("path", "the directory, e.g. /bin or /mnt/data")]),
            changes: false,
            run: list_directory,
        },
        Tool {
            name: "read_file",
            description: "Reads a text file anywhere in the file system, up to 3000 bytes. \
                          Files cannot be changed.",
            parameters: string_parameters(&[("path", "the file, e.g. /etc/greeting")]),
            changes: false,
            run: read_file,
        },
    ])
}
