//! The files skill: lists and reads files on the data disk. It is started
//! with the data disk's root as its own root directory, so it cannot reach
//! any other file; paths it is given are inside the data disk.

use serde_json::Value;
use skills::{Tool, serve, string_parameters};

/// Most bytes of a file it hands to the model.
const READ_MAX: usize = 3000;

/// A path inside the data disk. The model may name it as the user sees
/// it, under /mnt/data.
fn path(arguments: &Value) -> String {
    let given = arguments["path"].as_str().unwrap_or("/");
    let inside = given
        .strip_prefix("/mnt/data")
        .unwrap_or(given)
        .trim_start_matches('/');
    format!("/{inside}")
}

fn shown(path: &str) -> String {
    format!("/mnt/data{}", if path == "/" { "" } else { path })
}

fn list_directory(arguments: &Value) -> Result<String, String> {
    let path = path(arguments);
    let mut entries: Vec<String> = std::fs::read_dir(&path)
        .map_err(|e| format!("{}: {e}", shown(&path)))?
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
        return Ok(format!("{} is empty.", shown(&path)));
    }
    Ok(format!("{}:\n{}", shown(&path), entries.join("\n")))
}

fn read_file(arguments: &Value) -> Result<String, String> {
    use std::io::Read;
    let path = path(arguments);
    let mut file = std::fs::File::open(&path).map_err(|e| format!("{}: {e}", shown(&path)))?;
    let mut bytes = vec![0u8; READ_MAX];
    let n = file.read(&mut bytes).map_err(|e| e.to_string())?;
    bytes.truncate(n);
    let size = file.metadata().map(|m| m.len()).unwrap_or(n as u64);
    match String::from_utf8(bytes) {
        Ok(text) if size as usize > n => Ok(format!(
            "{text}\n[the first {n} of {size} bytes of {}]",
            shown(&path)
        )),
        Ok(text) => Ok(text),
        Err(_) => Ok(format!("{} is not text ({size} bytes).", shown(&path))),
    }
}

fn main() {
    serve(vec![
        Tool {
            name: "list_directory",
            description: "Lists the files in a directory on the data disk, which is mounted \
                          at /mnt/data.",
            parameters: string_parameters(&[("path", "the directory, e.g. /mnt/data/models")]),
            run: list_directory,
        },
        Tool {
            name: "read_file",
            description: "Reads a text file on the data disk (/mnt/data), up to 3000 bytes.",
            parameters: string_parameters(&[("path", "the file, e.g. /mnt/data/notes.txt")]),
            run: read_file,
        },
    ])
}
