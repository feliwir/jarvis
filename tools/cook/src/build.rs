//! Building one recipe: its sysroot from its build dependencies, the
//! template's commands, and the staged files, packaged.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use crate::recipe::{Found, Linking, Profile, Template};
use crate::{Cook, files, graph, package, run, source};

/// The target triple of Jarvis's Unix programs: relibc keeps Redox's C
/// ABI, so Rust's `std` for Redox works.
pub const TARGET: &str = "x86_64-unknown-redox";

/// Rust's usual flags for each target (as in the workspaces' cargo
/// configuration), which `RUSTFLAGS` would otherwise replace.
fn base_rustflags(target: &str) -> &'static [&'static str] {
    match target {
        TARGET => &[
            "-C",
            "relocation-model=static",
            "-C",
            "target-feature=+crt-static",
        ],
        "x86_64-unknown-none" => &["-C", "relocation-model=static", "-C", "code-model=kernel"],
        _ => &[],
    }
}

/// Jarvis's Unix programs linked dynamically: position-independent (the
/// target's default), against libc.so.
const DYNAMIC_RUSTFLAGS: &[&str] = &["-C", "target-feature=-crt-static"];

/// A recipe's directories in `target/cook/<name>`.
pub struct Dirs {
    pub work: PathBuf,
    pub source: PathBuf,
    pub build: PathBuf,
    pub stage: PathBuf,
    pub sysroot: PathBuf,
}

impl Dirs {
    pub fn of(cook: &Cook, name: &str) -> Self {
        let work = cook.work.join("recipes").join(name);
        Dirs {
            source: work.join("source"),
            build: work.join("build"),
            stage: work.join("stage"),
            sysroot: work.join("sysroot"),
            work,
        }
    }

    /// The hash of what the recipe staged last, if it was built.
    pub fn hash(&self) -> Option<String> {
        std::fs::read_to_string(self.work.join("hash")).ok()
    }
}

/// Builds `name` unless what it is made from is unchanged. Its
/// dependencies must be built already (see `graph::build_order`).
pub fn build(cook: &Cook, name: &str) -> Result<(), String> {
    let found = cook
        .recipes
        .get(name)
        .ok_or_else(|| format!("no recipe named {name}"))?;
    let dirs = Dirs::of(cook, name);
    let sysroot_packages = graph::sysroot(&cook.recipes, name)?;
    let key = key(cook, found, &sysroot_packages)?;
    let from_repository =
        source::identity(found).is_none() && found.recipe.build.template != Template::None;
    let key_file = dirs.work.join("key");
    let up_to_date =
        std::fs::read_to_string(&key_file).is_ok_and(|old| old == key) && dirs.hash().is_some();
    // Sources in this repository are always handed to their build tool,
    // which knows best what changed.
    if up_to_date && !from_repository {
        return Ok(());
    }
    let template = found.recipe.build.template;
    // Programs of this repository go to cargo every time; they are
    // reported only if they changed (below).
    if !from_repository && template != Template::None {
        eprintln!("cook: building {name} {}", found.recipe.package.version);
    }
    std::fs::create_dir_all(&dirs.work).map_err(|e| e.to_string())?;
    let toolchain_changed =
        std::fs::read_to_string(dirs.work.join("toolchain")).is_ok_and(|old| old != cook.toolchain);

    let source = source::prepare(cook, found, &dirs.source)?;
    let _ = std::fs::remove_dir_all(&dirs.sysroot);
    std::fs::create_dir_all(&dirs.sysroot).map_err(|e| e.to_string())?;
    for dependency in &sysroot_packages {
        files::copy_tree(&Dirs::of(cook, dependency).stage, &dirs.sysroot)?;
    }
    let _ = std::fs::remove_dir_all(&dirs.stage);
    let _ = std::fs::remove_dir_all(&dirs.build);
    std::fs::create_dir_all(&dirs.stage).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&dirs.build).map_err(|e| e.to_string())?;

    let log = dirs.work.join("build.log");
    let _ = std::fs::remove_file(&log);
    let context = Context {
        cook,
        found,
        source: &source,
        dirs: &dirs,
        log: &log,
    };
    let built = match template {
        Template::None => Ok(()),
        Template::Configure => context.configure(),
        Template::Cmake => context.cmake(),
        Template::Make => context.make(),
        Template::Script => context.script(),
        Template::Cargo => context.cargo(toolchain_changed),
    }
    .and_then(|()| match &found.recipe.build.post {
        // Post scripts build with cargo too (tools for the host, say).
        Some(post) => context.again_if_rustc_crashed(|| {
            context.run(
                context
                    .command("bash")
                    .args(["-euo", "pipefail", "-c", post]),
            )
        }),
        None => Ok(()),
    });
    if let Err(error) = built {
        let tail = std::fs::read_to_string(&log)
            .map(|text| {
                let lines: Vec<&str> = text.lines().collect();
                lines[lines.len().saturating_sub(25)..].join("\n")
            })
            .unwrap_or_default();
        return Err(format!(
            "{name}: {error}\n{tail}\n(the whole log: {})",
            log.display()
        ));
    }
    finish(found, &dirs)?;

    let hash = files::hash_tree(&dirs.stage)?;
    let changed = dirs.hash().is_none_or(|old| old != hash);
    if changed && from_repository {
        eprintln!(
            "cook: built {name} {} (changed)",
            found.recipe.package.version
        );
    }
    std::fs::write(dirs.work.join("hash"), &hash).map_err(|e| e.to_string())?;
    std::fs::write(&key_file, &key).map_err(|e| e.to_string())?;
    std::fs::write(dirs.work.join("toolchain"), &cook.toolchain).map_err(|e| e.to_string())?;
    if changed || !package::exists(cook, found) {
        package::write(cook, found, &dirs.stage)?;
    }
    Ok(())
}

/// What a recipe's build is made from: the recipe's own files, its
/// source, the packages in its sysroot, and the toolchain.
fn key(cook: &Cook, found: &Found, sysroot: &[String]) -> Result<String, String> {
    let mut hasher = Sha256::new();
    // Bumped when a template changes what it builds.
    hasher.update(format!("cook templates {TEMPLATES}\n"));
    // The recipe directory, unless it is also the source (then its build
    // tool sees the changes).
    if found.recipe.source.is_some() {
        hasher.update(files::hash_tree(&found.dir)?);
    } else {
        hasher.update(std::fs::read(found.dir.join("recipe.toml")).map_err(|e| e.to_string())?);
    }
    hasher.update(format!("{:?}\n", source::identity(found)));
    for dependency in sysroot {
        let hash = Dirs::of(cook, dependency)
            .hash()
            .ok_or_else(|| format!("{dependency} is not built yet"))?;
        hasher.update(format!("{dependency} {hash}\n"));
    }
    hasher.update(&cook.toolchain);
    hasher.update(if cook.dist { "dist" } else { "dev" });
    if found
        .recipe
        .build
        .cargo
        .as_ref()
        .is_some_and(|c| c.profile == Profile::Kernel)
    {
        hasher.update(cook.kernel_profile.as_bytes());
    }
    Ok(hex::encode(hasher.finalize()))
}

struct Context<'a> {
    cook: &'a Cook,
    found: &'a Found,
    source: &'a Path,
    dirs: &'a Dirs,
    log: &'a Path,
}

impl Context<'_> {
    /// `${NAME}` in recipe arguments: the build's directories.
    fn expand(&self, text: &str) -> String {
        let s = |p: &Path| p.to_string_lossy().into_owned();
        text.replace("${SOURCE}", &s(self.source))
            .replace("${BUILD}", &s(&self.dirs.build))
            .replace("${STAGE}", &s(&self.dirs.stage))
            .replace("${SYSROOT}", &s(&self.dirs.sysroot))
            .replace("${ROOT}", &s(&self.cook.root))
    }

    fn args(&self) -> Vec<String> {
        self.found
            .recipe
            .build
            .args
            .iter()
            .map(|a| self.expand(a))
            .collect()
    }

    /// A command in the build directory with the C toolchain's
    /// environment: Jarvis's compiler, the sysroot's headers, libraries
    /// and pkg-config files.
    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let sysroot = &self.dirs.sysroot;
        let mut command = Command::new(program);
        command
            .current_dir(&self.dirs.build)
            .env("SOURCE", self.source)
            .env("BUILD", &self.dirs.build)
            .env("STAGE", &self.dirs.stage)
            .env("SYSROOT", sysroot)
            .env("ROOT", &self.cook.root)
            .env("TARGET", TARGET)
            .env("JOBS", self.cook.jobs.to_string())
            .env("CC", self.cook.root.join("tools/jarvis-cc.sh"))
            .env("CXX", self.cook.root.join("tools/jarvis-c++.sh"))
            .env(
                "JARVIS_LINK",
                match self.found.recipe.build.linking {
                    Linking::Static => "static",
                    Linking::Dynamic => "dynamic",
                },
            )
            .env("AR", "ar")
            .env("RANLIB", "ranlib")
            .env("STRIP", "strip")
            .env(
                "CPPFLAGS",
                format!("-isystem {}", sysroot.join("include").display()),
            )
            .env("LDFLAGS", format!("-L{}", sysroot.join("lib").display()))
            .env(
                "PKG_CONFIG_LIBDIR",
                format!(
                    "{}:{}",
                    sysroot.join("lib/pkgconfig").display(),
                    sysroot.join("share/pkgconfig").display()
                ),
            )
            .env("PKG_CONFIG_SYSROOT_DIR", sysroot)
            .env("PKG_CONFIG_PATH", "");
        if let Some(cargo) = &self.found.recipe.build.cargo {
            command.env("CARGO_FEATURES", cargo.features.join(","));
        }
        for (name, value) in &self.found.recipe.build.env {
            command.env(name, self.expand(value));
        }
        command
    }

    fn run(&self, command: &mut Command) -> Result<(), String> {
        run(command, Some(self.log))
    }

    /// Runs `build` again, up to twice, when it failed because rustc
    /// crashed (a segfault, a panic, a broken LLVM module); cargo then
    /// redoes only what failed.
    fn again_if_rustc_crashed<T>(
        &self,
        mut build: impl FnMut() -> Result<T, String>,
    ) -> Result<T, String> {
        let mut tries = 0;
        loop {
            match build() {
                Err(error) if tries < 2 && rustc_crashed(self.log) => {
                    tries += 1;
                    eprintln!(
                        "cook: {}: rustc crashed, building again ({error})",
                        self.found.name
                    );
                    // The log keeps the crash; later tries look for a new one.
                    let _ = std::fs::rename(
                        self.log,
                        self.log.with_extension(format!("crash{tries}.log")),
                    );
                }
                result => return result,
            }
        }
    }

    fn make(&self) -> Result<(), String> {
        // In the source's own tree: plain Makefiles rarely build elsewhere.
        files::copy_tree(self.source, &self.dirs.build)?;
        let jobs = format!("-j{}", self.cook.jobs);
        self.run(
            self.command("make")
                .arg(&jobs)
                .arg("PREFIX=/")
                .args(self.args()),
        )?;
        self.run(
            self.command("make")
                .arg("install")
                .arg("PREFIX=/")
                .arg(format!("DESTDIR={}", self.dirs.stage.display()))
                .args(self.args()),
        )
    }

    fn configure(&self) -> Result<(), String> {
        self.run(
            self.command(self.source.join("configure"))
                .arg(format!("--host={TARGET}"))
                .arg("--prefix=/")
                .args(self.args()),
        )?;
        self.run(self.command("make").arg(format!("-j{}", self.cook.jobs)))?;
        self.run(
            self.command("make")
                .arg("install")
                .arg(format!("DESTDIR={}", self.dirs.stage.display())),
        )
    }

    fn cmake(&self) -> Result<(), String> {
        let toolchain = self.cook.root.join("tools/cook/jarvis.cmake");
        self.run(
            self.command("cmake")
                .arg("-S")
                .arg(self.source)
                .arg("-B")
                .arg(&self.dirs.build)
                .arg(format!("-DCMAKE_TOOLCHAIN_FILE={}", toolchain.display()))
                .arg("-DCMAKE_INSTALL_PREFIX=/")
                // Absolute: with the prefix /, GNUInstallDirs would put
                // relative ones under usr/.
                .args([
                    "-DCMAKE_INSTALL_BINDIR=/bin",
                    "-DCMAKE_INSTALL_SBINDIR=/bin",
                    "-DCMAKE_INSTALL_LIBDIR=/lib",
                    "-DCMAKE_INSTALL_LIBEXECDIR=/libexec",
                    "-DCMAKE_INSTALL_INCLUDEDIR=/include",
                    "-DCMAKE_INSTALL_DATAROOTDIR=/share",
                    "-DCMAKE_INSTALL_SYSCONFDIR=/etc",
                ])
                .arg("-DCMAKE_BUILD_TYPE=Release")
                .arg("-DBUILD_SHARED_LIBS=OFF")
                .args(self.args()),
        )?;
        self.run(
            self.command("cmake")
                .args(["--build", "."])
                .arg(format!("-j{}", self.cook.jobs)),
        )?;
        self.run(
            self.command("cmake")
                .args(["--install", "."])
                .env("DESTDIR", &self.dirs.stage),
        )
    }

    fn script(&self) -> Result<(), String> {
        let script = self
            .found
            .recipe
            .build
            .script
            .as_deref()
            .unwrap_or_default();
        self.run(
            self.command("bash")
                .args(["-euo", "pipefail", "-c", script]),
        )
    }

    fn cargo(&self, toolchain_changed: bool) -> Result<(), String> {
        let cargo = self
            .found
            .recipe
            .build
            .cargo
            .as_ref()
            .ok_or("no [build.cargo]")?;
        // Foreign sources are built for release (they rarely change);
        // this repository's programs for development unless for
        // distribution; the servers like the kernel.
        let foreign = source::identity(self.found).is_some();
        let release = match cargo.profile {
            Profile::Default => foreign || self.cook.dist,
            Profile::Kernel => self.cook.kernel_profile == "release",
        };
        let dynamic = self.found.recipe.build.linking == Linking::Dynamic;
        let target_dir = match (&cargo.target_dir, source::identity(self.found)) {
            (Some(dir), _) => Some(self.cook.root.join(dir)),
            // Foreign sources are unpacked afresh, and programs linked
            // dynamically are built with other flags: their builds are
            // kept apart.
            (None, Some(_)) => Some(self.dirs.work.join("cargo-target")),
            (None, None) if dynamic => Some(self.dirs.work.join("cargo-target")),
            (None, None) => None,
        };
        let base = |command: &mut Command| {
            command.current_dir(self.source);
            for variable in [
                "RUSTUP_TOOLCHAIN",
                "RUSTFLAGS",
                "CARGO_TARGET_DIR",
                "CARGO_BUILD_TARGET",
            ] {
                command.env_remove(variable);
            }
            command.env(
                "CARGO_TARGET_X86_64_UNKNOWN_REDOX_LINKER",
                self.cook.root.join("tools/jarvis-ld.sh"),
            );
            if !cargo.rustflags.is_empty() || source::identity(self.found).is_some() || dynamic {
                let base = if dynamic {
                    DYNAMIC_RUSTFLAGS
                } else {
                    base_rustflags(&cargo.target)
                };
                let mut flags: Vec<String> = base.iter().map(|f| f.to_string()).collect();
                flags.extend(cargo.rustflags.iter().cloned());
                command.env("RUSTFLAGS", flags.join(" "));
            }
            for (name, value) in &self.found.recipe.build.env {
                command.env(name, self.expand(value));
            }
            if let Some(toolchain) = &cargo.toolchain {
                command.arg(format!("+{toolchain}"));
            }
        };
        let package = cargo
            .package
            .clone()
            .unwrap_or_else(|| self.found.name.clone());
        let common = |command: &mut Command| {
            command.args(["--target", &cargo.target]);
            if release {
                command.arg("--release");
            }
            if let Some(dir) = &target_dir {
                command.arg("--target-dir").arg(dir);
            }
        };
        // Cargo does not see the C library change: the package is linked
        // again by cleaning it.
        if toolchain_changed && cargo.target == TARGET {
            let mut clean = Command::new("cargo");
            base(&mut clean);
            clean.args(["clean", "--quiet", "-p", &package]);
            common(&mut clean);
            self.run(&mut clean)?;
        }
        let mut command = Command::new("cargo");
        base(&mut command);
        command.args([
            "build",
            "--message-format=json-render-diagnostics",
            "-p",
            &package,
        ]);
        common(&mut command);
        for bin in &cargo.bins {
            command.args(["--bin", bin]);
        }
        if !cargo.default_features {
            command.arg("--no-default-features");
        }
        if !cargo.features.is_empty() {
            command.args(["--features", &cargo.features.join(",")]);
        }
        let output = self.again_if_rustc_crashed(|| files::output_of(&mut command, self.log))?;
        let directory = if self.found.recipe.install.boot {
            "boot"
        } else {
            "bin"
        };
        let mut installed = 0;
        for line in output.lines() {
            let Ok(message) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            // Manual pages the package's build script wrote to
            // $OUT_DIR/man (with clap_mangen, say).
            if message["reason"] == "build-script-executed"
                && is_package(&message, &package)
                && let Some(out_dir) = message["out_dir"].as_str()
            {
                install_manuals(&Path::new(out_dir).join("man"), &self.dirs.stage)?;
            }
            let is_bin = message["target"]["kind"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|k| k == "bin"));
            let Some(executable) = message["executable"].as_str() else {
                continue;
            };
            let name = message["target"]["name"].as_str().unwrap_or_default();
            if message["reason"] != "compiler-artifact" || !is_bin {
                continue;
            }
            if !cargo.bins.is_empty() && !cargo.bins.iter().any(|b| b == name) {
                continue;
            }
            let to = self.dirs.stage.join(directory).join(name);
            std::fs::create_dir_all(to.parent().unwrap()).map_err(|e| e.to_string())?;
            std::fs::copy(executable, &to).map_err(|e| format!("{executable}: {e}"))?;
            installed += 1;
        }
        if installed == 0 {
            return Err(format!("cargo built no programs of {package}"));
        }
        Ok(())
    }
}

/// Whether a cargo message is about `package`. Package ids end in
/// `#name@version`, or `#version` when the directory is named after it.
fn is_package(message: &serde_json::Value, package: &str) -> bool {
    let id = message["package_id"].as_str().unwrap_or_default();
    let (path, after) = id.rsplit_once('#').unwrap_or((id, ""));
    match after.split_once('@') {
        Some((name, _)) => name == package,
        None => path.ends_with(&format!("/{package}")),
    }
}

/// Copies manual pages (`name.N`) from `dir` to `share/man/manN` in
/// the stage.
fn install_manuals(dir: &Path, stage: &Path) -> Result<(), String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let section = path
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| e.len() == 1 && e.chars().all(|c| c.is_ascii_digit()));
        let Some(section) = section else { continue };
        let to = stage
            .join(format!("share/man/man{section}"))
            .join(entry.file_name());
        std::fs::create_dir_all(to.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::copy(&path, &to).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

/// What every package gets after its build: programs stripped, links for
/// multi-call programs, the program description.
fn finish(found: &Found, dirs: &Dirs) -> Result<(), String> {
    let install = &found.recipe.install;
    // Jarvis's layout: anything else is a build that went astray (a
    // usr/ prefix, a lib64).
    for entry in std::fs::read_dir(&dirs.stage)
        .map_err(|e| e.to_string())?
        .flatten()
    {
        let top = entry.file_name().to_string_lossy().into_owned();
        if !LAYOUT.contains(&top.as_str()) {
            return Err(format!(
                "{}: the build installed into /{top}; packages use only /{}",
                found.name,
                LAYOUT.join(", /")
            ));
        }
    }
    if install.strip {
        for directory in ["bin", "boot"] {
            for file in files::regular_files(&dirs.stage.join(directory))? {
                if files::is_elf(&file) {
                    // Some builds install programs read-only (mandoc's
                    // 0555); strip rewrites the file.
                    use std::os::unix::fs::PermissionsExt;
                    let mode = std::fs::metadata(&file)
                        .map_err(|e| format!("{}: {e}", file.display()))?
                        .permissions()
                        .mode();
                    if mode & 0o200 == 0 {
                        std::fs::set_permissions(
                            &file,
                            std::fs::Permissions::from_mode(mode | 0o200),
                        )
                        .map_err(|e| format!("{}: {e}", file.display()))?;
                    }
                    run(
                        Command::new("strip").arg("--strip-unneeded").arg(&file),
                        None,
                    )
                    .map_err(|e| format!("strip {}: {e}", file.display()))?;
                }
            }
        }
    }
    if let Some(target) = &install.links_per_feature {
        let target_path = Path::new(target);
        let directory = target_path
            .parent()
            .ok_or("links-per-feature: no directory")?;
        let features = found
            .recipe
            .build
            .cargo
            .as_ref()
            .map(|c| c.features.clone())
            .unwrap_or_default();
        for feature in features {
            let link = dirs.stage.join(directory).join(&feature);
            if link.exists() {
                continue;
            }
            std::os::unix::fs::symlink(target_path.file_name().unwrap(), &link)
                .map_err(|e| format!("{}: {e}", link.display()))?;
        }
    }
    if let Some(app) = &found.recipe.app {
        let to = dirs
            .stage
            .join("share/apps")
            .join(format!("{}.toml", found.name));
        std::fs::create_dir_all(to.parent().unwrap()).map_err(|e| e.to_string())?;
        let text = format!(
            "# {} {}, from its recipe.\n{}",
            found.name,
            found.recipe.package.version,
            toml::to_string(app).map_err(|e| e.to_string())?
        );
        std::fs::write(&to, text).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The version of the templates, part of every key: raising it builds
/// every recipe again.
const TEMPLATES: u32 = 2;

/// The top directories a package may install into.
const LAYOUT: [&str; 7] = ["bin", "boot", "etc", "include", "lib", "libexec", "share"];

/// Hashes of the toolchain every build depends on: relibc and the
/// compiler and linker wrappers.
pub fn toolchain(root: &Path) -> Result<String, String> {
    let mut hasher = Sha256::new();
    for file in [
        "target/sysroot/lib/libc.a",
        "target/sysroot/lib/libc.so",
        "target/sysroot/lib/crt0.o",
        "target/sysroot/lib/crti.o",
        "target/sysroot/lib/crtn.o",
        "target/sysroot/lib/dso_handle.o",
        "tools/jarvis-cc.sh",
        "tools/jarvis-c++.sh",
        "tools/jarvis-ld.sh",
        "tools/cook/jarvis.cmake",
        "tools/cook/cmake/Platform/Jarvis.cmake",
    ] {
        hasher.update(source::sha256_file(&root.join(file))?);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// For `cook list`: name, version and what each recipe is.
pub fn describe(all: &BTreeMap<String, Found>) -> String {
    let mut out = String::new();
    for (name, found) in all {
        out.push_str(&format!(
            "{name:<16} {:<10} {}\n",
            found.recipe.package.version, found.recipe.package.description
        ));
    }
    out
}

/// Whether the build in `log` failed because rustc crashed: cargo says
/// so in its own words, or names the signal that ended rustc.
fn rustc_crashed(log: &Path) -> bool {
    let Ok(log) = std::fs::read_to_string(log) else {
        return false;
    };
    log.lines().any(|line| {
        [
            "rustc interrupted by SIG",
            "compiler unexpectedly panicked",
            "LLVM ERROR",
        ]
        .iter()
        .any(|sign| line.contains(sign))
            || (line.contains("rustc") && line.contains("(signal: "))
    })
}
