//! cook: builds Jarvis's packages from recipes, and system images from
//! packages.
//!
//! Recipes are in `recipes/<name>/recipe.toml`, for programs from
//! elsewhere and Jarvis's own alike (those point at their sources in
//! `apps/` and `crates/`). See `recipe.rs` for the format and the README
//! for the whole picture.
//!
//! ```text
//! cook build NAME...        build packages and what they depend on
//! cook image IMAGE.toml DIR build an image's packages and assemble it
//! cook list                 the recipes
//! cook tree NAME            a recipe's dependencies
//! ```
//!
//! Work goes to `target/cook`, packages to `target/packages`.

mod build;
mod files;
mod graph;
mod image;
mod package;
mod recipe;
mod source;

use std::collections::BTreeMap;
use std::path::PathBuf;

pub use files::run;

/// What every step needs.
pub struct Cook {
    /// The repository.
    pub root: PathBuf,
    /// `target/cook`.
    pub work: PathBuf,
    pub recipes: BTreeMap<String, recipe::Found>,
    /// Hash of relibc and the compiler wrappers.
    pub toolchain: String,
    /// The kernel's profile (`dev` or `release`) for the servers.
    pub kernel_profile: String,
    /// Building for distribution (`JARVIS_DIST=1`): this repository's
    /// programs with cargo's release profile (link-time optimised), not
    /// its dev profile.
    pub dist: bool,
    pub jobs: usize,
}

fn main() {
    if let Err(error) = cook(std::env::args().skip(1).collect()) {
        eprintln!("cook: {error}");
        std::process::exit(1);
    }
}

fn cook(args: Vec<String>) -> Result<(), String> {
    let root = match std::env::var_os("COOK_ROOT") {
        Some(root) => PathBuf::from(root),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."),
    };
    let root = root
        .canonicalize()
        .map_err(|e| format!("{}: {e}", root.display()))?;
    let recipes = recipe::find_all(&root.join("recipes"))?;
    let (command, rest) = args.split_first().ok_or_else(usage)?;
    if command == "list" {
        print!("{}", build::describe(&recipes));
        return Ok(());
    }
    if command == "tree" {
        let name = rest.first().ok_or_else(usage)?;
        print!("{}", graph::tree(&recipes, name)?);
        return Ok(());
    }
    // One cook at a time builds: two would write the same directories.
    let work = root.join("target/cook");
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let lock = std::fs::File::create(work.join("lock")).map_err(|e| e.to_string())?;
    if lock.try_lock().is_err() {
        eprintln!("cook: waiting for another cook to finish");
        lock.lock()
            .map_err(|e| format!("locking {}: {e}", work.display()))?;
    }
    // Building needs the C library (and its headers) up to date.
    run(
        std::process::Command::new(root.join("tools/build-relibc.sh"))
            .stdout(std::process::Stdio::null()),
        None,
    )?;
    let cook = Cook {
        work: root.join("target/cook"),
        toolchain: build::toolchain(&root)?,
        kernel_profile: std::env::var("JARVIS_PROFILE").unwrap_or_else(|_| "dev".into()),
        dist: std::env::var("JARVIS_DIST").is_ok_and(|v| v == "1"),
        jobs: std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4),
        recipes,
        root,
    };
    match command.as_str() {
        "build" => {
            if rest.is_empty() {
                return Err(usage());
            }
            for name in graph::build_order(&cook.recipes, rest)? {
                build::build(&cook, &name)?;
            }
            Ok(())
        }
        "image" => {
            let [image, out] = rest else {
                return Err(usage());
            };
            image::assemble(&cook, &PathBuf::from(image), &PathBuf::from(out))
        }
        _ => Err(usage()),
    }
}

fn usage() -> String {
    "usage: cook build NAME... | cook image IMAGE.toml DIR | cook list | cook tree NAME".into()
}
