//! The recipe format: `recipe.toml`, how to get and build one package.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// A recipe as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    pub package: Package,
    pub source: Option<Source>,
    #[serde(default)]
    pub build: Build,
    #[serde(default)]
    pub install: Install,
    /// The program's description for finding and opening it (see the
    /// `appinfo` library); written to /share/apps/<name>.toml.
    pub app: Option<toml::Table>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub version: String,
    #[serde(default)]
    pub description: String,
    pub license: Option<String>,
    /// Runtime dependencies: installed along with this package.
    #[serde(default)]
    pub dependencies: Vec<String>,
}

/// Where the source comes from: exactly one of `tar`, `file`, `git` and
/// `path` (Jarvis's own programs, in this repository). Every recipe has
/// one, except packages of dependencies only (template `none`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    /// An archive, unpacked (its single top directory removed).
    pub tar: Option<String>,
    /// A single file, kept as it is, under its name.
    pub file: Option<String>,
    /// SHA-256 of `tar` or `file`: required.
    pub sha256: Option<String>,
    pub git: Option<String>,
    /// The commit of `git`: required, so builds are reproducible.
    pub rev: Option<String>,
    /// A directory in this repository, from its root.
    pub path: Option<String>,
    /// Patches (in the recipe's directory) applied with `patch -p1`.
    #[serde(default)]
    pub patches: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    #[serde(default)]
    pub template: Template,
    /// Build dependencies: their files are in the sysroot while building.
    #[serde(default)]
    pub dependencies: Vec<String>,
    /// Arguments for the template's configure step; `${SYSROOT}` and the
    /// like are replaced (see `build::expand`).
    #[serde(default)]
    pub args: Vec<String>,
    /// The `script` template's bash script.
    pub script: Option<String>,
    /// A bash script run after the template, in the same environment
    /// (`$SOURCE`, `$STAGE`, ..., and `$CARGO_FEATURES` for cargo
    /// recipes): for what the template does not do, such as generating
    /// manual pages.
    pub post: Option<String>,
    #[serde(default)]
    pub linking: Linking,
    /// Extra environment for the build.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub cargo: Option<Cargo>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Template {
    /// Nothing to build: a package of dependencies only.
    #[default]
    None,
    /// `configure`, `make`, `make install` (autotools and alike).
    Configure,
    /// CMake with Jarvis's toolchain file.
    Cmake,
    /// `make` and `make install` with `PREFIX`/`DESTDIR`.
    Make,
    /// `cargo build`, then the binaries into /bin.
    Cargo,
    /// The recipe's own `script`.
    Script,
}

/// How programs link the C library (and others): statically by default,
/// or dynamically, loaded by the dynamic linker; see the README.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Linking {
    #[default]
    Static,
    Dynamic,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cargo {
    /// The package to build (`-p`), if the source is a workspace.
    pub package: Option<String>,
    /// The binaries to install; all the package's if empty.
    #[serde(default)]
    pub bins: Vec<String>,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default = "yes", rename = "default-features")]
    pub default_features: bool,
    /// The target triple; Jarvis's Unix programs' by default.
    #[serde(default = "redox")]
    pub target: String,
    /// Added to the target's usual flags.
    #[serde(default)]
    pub rustflags: Vec<String>,
    /// From the repository's root: for builds whose flags differ, so they
    /// do not throw out each other's work.
    #[serde(rename = "target-dir")]
    pub target_dir: Option<String>,
    /// `default`: cargo's dev profile while developing, release for
    /// distribution (`JARVIS_DIST=1`), always release for foreign
    /// sources; or `kernel`: the kernel's profile (`JARVIS_PROFILE`).
    #[serde(default)]
    pub profile: Profile,
    /// A rustup toolchain (`cargo +<toolchain>`), for sources that pin
    /// one we do not want.
    pub toolchain: Option<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    #[default]
    Default,
    Kernel,
}

fn yes() -> bool {
    true
}

fn redox() -> String {
    crate::build::TARGET.to_string()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Install {
    /// Binaries go to /boot: modules the kernel loads with itself (the
    /// servers and drivers), not files in /bin.
    #[serde(default)]
    pub boot: bool,
    /// Strip the installed programs (default: yes).
    #[serde(default = "yes")]
    pub strip: bool,
    /// For a multi-call binary: one link in its directory per enabled
    /// cargo feature, to the binary (coreutils).
    #[serde(rename = "links-per-feature")]
    pub links_per_feature: Option<String>,
}

/// Without an `[install]` section: programs stripped, nothing else.
impl Default for Install {
    fn default() -> Self {
        Install {
            boot: false,
            strip: true,
            links_per_feature: None,
        }
    }
}

/// A recipe and where it is.
#[derive(Debug)]
pub struct Found {
    pub name: String,
    pub dir: PathBuf,
    pub recipe: Recipe,
}

impl Recipe {
    pub fn parse(text: &str) -> Result<Self, String> {
        let recipe: Recipe = toml::from_str(text).map_err(|e| e.to_string())?;
        recipe.check()?;
        Ok(recipe)
    }

    fn check(&self) -> Result<(), String> {
        if let Some(source) = &self.source {
            let kinds = [&source.tar, &source.file, &source.git, &source.path]
                .iter()
                .filter(|k| k.is_some())
                .count();
            if kinds != 1 {
                return Err("[source] needs exactly one of tar, file, git and path".into());
            }
            if (source.tar.is_some() || source.file.is_some()) && source.sha256.is_none() {
                return Err("[source] tar and file need a sha256".into());
            }
            if source.git.is_some() && source.rev.is_none() {
                return Err("[source] git needs a rev (a commit)".into());
            }
        }
        match self.build.template {
            Template::Script if self.build.script.is_none() => {
                return Err("the script template needs a script".into());
            }
            Template::Cargo if self.build.cargo.is_none() => {
                return Err("the cargo template needs a [build.cargo] section".into());
            }
            Template::None if self.source.is_some() => {
                return Err("a package without a build template has no source".into());
            }
            Template::None => {}
            _ if self.source.is_none() => {
                return Err("a recipe that builds something needs a [source]".into());
            }
            _ => {}
        }
        if self.build.linking == Linking::Dynamic
            && let Some(cargo) = &self.build.cargo
            && cargo.target != crate::build::TARGET
        {
            return Err(format!(
                "only Unix programs ({}) link dynamically",
                crate::build::TARGET
            ));
        }
        if let Some(app) = &self.app {
            // The same rules the system applies when it reads them.
            let text = toml::to_string(app).map_err(|e| e.to_string())?;
            check_app(&text)?;
        }
        Ok(())
    }
}

/// An `[app]` section must be a valid program description.
fn check_app(text: &str) -> Result<(), String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct App {
        name: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        keywords: Vec<String>,
        exec: String,
        #[serde(default)]
        window: bool,
        #[serde(default)]
        terminal: bool,
    }
    let app = toml::from_str::<App>(text).map_err(|e| format!("[app]: {e}"))?;
    if app.window && app.terminal {
        return Err("[app]: a program opens a window or runs in a terminal, not both".into());
    }
    Ok(())
}

/// Every recipe in `dir`: one directory per recipe, named after it,
/// holding its `recipe.toml` (and patches, if any).
pub fn find_all(dir: &Path) -> Result<BTreeMap<String, Found>, String> {
    let mut found = BTreeMap::new();
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let file = dir.join("recipe.toml");
        if !file.is_file() {
            return Err(format!(
                "{}: a recipe directory without a recipe.toml",
                dir.display()
            ));
        }
        let name = name_of(&dir)?;
        let text =
            std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let recipe = Recipe::parse(&text).map_err(|e| format!("{}: {e}", file.display()))?;
        found.insert(name.clone(), Found { name, dir, recipe });
    }
    Ok(found)
}

fn name_of(dir: &Path) -> Result<String, String> {
    let name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("{}: not a usable recipe name", dir.display()))?;
    let fine = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !fine {
        return Err(format!(
            "{name}: recipe names are lowercase letters, digits and dashes"
        ));
    }
    Ok(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_stripped_unless_said_otherwise() {
        let recipe = Recipe::parse("[package]\nversion = \"1\"").unwrap();
        assert!(recipe.install.strip);
        let recipe = Recipe::parse("[package]\nversion = \"1\"\n[install]\nboot = true").unwrap();
        assert!(recipe.install.strip);
    }

    #[test]
    fn a_recipe_is_read_and_checked() {
        let recipe = Recipe::parse(
            "[package]\nversion = \"1\"\n[source]\ntar = \"https://x/y.tar.gz\"\nsha256 = \"00\"\n\
             [build]\ntemplate = \"configure\"\ndependencies = [\"openssl\"]\n",
        )
        .unwrap();
        assert_eq!(recipe.build.template, Template::Configure);
        assert_eq!(recipe.build.dependencies, ["openssl"]);
        let fails = |text: &str| Recipe::parse(text).unwrap_err();
        assert!(fails("[package]\nversion = \"1\"\nversoin = 2").contains("unknown field"));
        assert!(
            fails("[package]\nversion=\"1\"\n[source]\ntar=\"x\"\n[build]\ntemplate=\"make\"")
                .contains("sha256")
        );
        assert!(
            fails("[package]\nversion=\"1\"\n[source]\ngit=\"x\"\n[build]\ntemplate=\"make\"")
                .contains("rev")
        );
        assert!(
            fails("[package]\nversion=\"1\"\n[source]\npath=\"a\"\ngit=\"b\"\nrev=\"c\"")
                .contains("exactly one")
        );
        assert!(
            fails("[package]\nversion=\"1\"\n[build]\ntemplate=\"cargo\"").contains("build.cargo")
        );
        assert!(fails("[package]\nversion=\"1\"\n[app]\nname=\"A\"").contains("exec"));
        assert!(
            fails("[package]\nversion=\"1\"\n[app]\nname=\"A\"\nexec=\"a\"\nwindow=true\nterminal=true")
                .contains("not both")
        );
    }
}
