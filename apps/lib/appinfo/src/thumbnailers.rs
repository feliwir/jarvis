//! Programs that make thumbnails of files: the small pictures a file
//! browser shows for them.
//!
//! A program says in its description which kinds of files it makes them
//! of, and how it is run: with `{file}` where the file's full path goes,
//! `{out}` where the PNG picture it writes goes, and `{size}` for the
//! most pixels it may be wide or high. It is run without a terminal or
//! input, and has done well if it ends successfully having written the
//! picture, the file's look the right way up, at most `{size}` on its
//! longer side:
//!
//! ```toml
//! [thumbnailer]
//! types = ["image/x-exr", "image/vnd.radiance"]
//! args = ["--thumbnail={size}", "--", "{file}", "{out}"]
//! ```
//!
//! Like an action, it may name endings of file names too (`files`); the
//! best fitting program is asked first ([`thumbnailers`]).

use std::path::Path;

use serde::Deserialize;

use crate::{App, is_ending, kinds, pieces};

/// How a program makes thumbnails (see the module's documentation).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Thumbnailer {
    /// The program's arguments, with `{file}`, `{out}` and `{size}`.
    pub args: Vec<String>,
    /// The kinds of files, by MIME type (`image/x-exr`, `image/*`).
    #[serde(default)]
    pub types: Vec<String>,
    /// Endings of the files' names (`exr`).
    #[serde(default)]
    pub files: Vec<String>,
}

/// The values a thumbnailer's arguments take.
const VALUES: [&str; 3] = ["file", "out", "size"];

/// How well `types` and `files` (endings) fit the file named `name` of
/// kind `kind`, if at all: its very kind, or an ending of its name (the
/// longer the better) best, a kind it is a kind of next, its family
/// after, and `*` least.
pub(crate) fn fits(
    types: &[String],
    files: &[String],
    name: &str,
    kind: &'static kinds::Kind,
) -> Option<u32> {
    let name = name.to_lowercase();
    let by_type = types.iter().filter_map(|t| kinds::fits(t, kind));
    let by_ending = files.iter().filter_map(|ending| {
        if ending == "*" {
            return Some(0);
        }
        (name.len() > ending.len() + 1
            && name.ends_with(ending.as_str())
            && name.as_bytes()[name.len() - ending.len() - 1] == b'.')
            .then_some(300 + ending.len() as u32)
    });
    by_type.chain(by_ending).max()
}

impl Thumbnailer {
    pub(crate) fn check(&self) -> Result<(), String> {
        let mut used = Vec::new();
        for arg in &self.args {
            for (value, name) in pieces(arg)? {
                if value {
                    if !VALUES.contains(&name) {
                        return Err(format!(
                            "{arg:?} uses {{{name}}}: a thumbnailer's are {{file}}, {{out}} and {{size}}"
                        ));
                    }
                    used.push(name);
                }
            }
        }
        if let Some(missing) = ["file", "out"].iter().find(|v| !used.contains(v)) {
            return Err(format!("its args need {{{missing}}}"));
        }
        if self.types.is_empty() && self.files.is_empty() {
            return Err("needs the types or files it makes thumbnails of".into());
        }
        if let Some(ending) = self.files.iter().find(|ending| !is_ending(ending)) {
            return Err(format!("{ending:?} is not a file name's ending"));
        }
        if let Some(pattern) = self.types.iter().find(|t| !kinds::is_pattern(t)) {
            return Err(format!("{pattern:?} is not a MIME type"));
        }
        Ok(())
    }

    /// Its arguments to make a thumbnail of `file` into `out`, at most
    /// `size` pixels on a side.
    pub fn arguments(&self, file: &Path, out: &Path, size: u32) -> Vec<String> {
        self.args
            .iter()
            .map(|arg| {
                pieces(arg)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(value, piece)| match (value, piece) {
                        (true, "file") => file.display().to_string(),
                        (true, "out") => out.display().to_string(),
                        (true, "size") => size.to_string(),
                        _ => piece.to_string(),
                    })
                    .collect()
            })
            .collect()
    }
}

/// The programs that make thumbnails of the file at `path`, of kind
/// `kind`: the best fitting first, then by name.
pub fn thumbnailers<'a>(apps: &'a [App], path: &Path, kind: &'static kinds::Kind) -> Vec<&'a App> {
    let Some(name) = path.file_name().map(|name| name.to_string_lossy()) else {
        return Vec::new();
    };
    let mut found: Vec<(u32, &App)> = apps
        .iter()
        .filter_map(|app| {
            let thumbnailer = app.thumbnailer.as_ref()?;
            let fit = fits(&thumbnailer.types, &thumbnailer.files, &name, kind)?;
            Some((fit, app))
        })
        .collect();
    found.sort_by(|(a_fit, a), (b_fit, b)| {
        b_fit
            .cmp(a_fit)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    found.into_iter().map(|(_, app)| app).collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn app(id: &str, text: &str) -> Result<App, String> {
        App::parse(id, &format!("name = \"{id}\"\nexec = \"{id}\"\n{text}"))
    }

    #[test]
    fn programs_say_what_they_make_thumbnails_of() {
        let images = app(
            "images",
            "[thumbnailer]\ntypes = [\"image/*\"]\nargs = [\"--thumbnail={size}\", \"--\", \"{file}\", \"{out}\"]\n",
        )
        .unwrap();
        let exr = app(
            "exr",
            "[thumbnailer]\nfiles = [\"exr\"]\nargs = [\"{file}\", \"{out}\"]\n",
        )
        .unwrap();
        let plain = app("plain", "").unwrap();
        assert_eq!(plain.thumbnailer, None);
        let apps = [plain, images, exr];
        let pick = |name: &str| -> Vec<String> {
            let path = PathBuf::from(format!("/home/me/{name}"));
            let kind =
                kinds::by_name(name).unwrap_or(kinds::by_mime("application/octet-stream").unwrap());
            thumbnailers(&apps, &path, kind)
                .iter()
                .map(|a| a.id.clone())
                .collect()
        };
        // Its ending fits better than the family.
        assert_eq!(pick("sky.exr"), ["exr", "images"]);
        assert_eq!(pick("cat.png"), ["images"]);
        assert!(pick("notes.txt").is_empty());
        let made = apps[1].thumbnailer.as_ref().unwrap().arguments(
            Path::new("/a b/cat.png"),
            Path::new("/tmp/t.png"),
            256,
        );
        assert_eq!(
            made,
            ["--thumbnail=256", "--", "/a b/cat.png", "/tmp/t.png"]
        );
        // Wrong: no {out}, an unknown value, nothing named.
        for wrong in [
            "[thumbnailer]\ntypes = [\"image/*\"]\nargs = [\"{file}\"]\n",
            "[thumbnailer]\ntypes = [\"image/*\"]\nargs = [\"{file}\", \"{out}\", \"{colour}\"]\n",
            "[thumbnailer]\nargs = [\"{file}\", \"{out}\"]\n",
        ] {
            assert!(app("wrong", wrong).is_err(), "{wrong}");
        }
    }
}
