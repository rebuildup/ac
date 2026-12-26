//! Workspace settings and the files for a new standalone contest.

use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::process::Command;

use toml_edit::{DocumentMut, Item, Table, value};

use crate::error::{Result, io};
use crate::state::WorkspaceRoot;

use super::selection::{DependencyOverride, Selection};
use super::{Snapshot, declaration, invalid, lock};

const SETTINGS: &str = "rust.toml";
const SETTINGS_DEFAULT: &str = "# Follow the verified official Rust snapshot by default.\n\
    # snapshot = \"bundled\"   # Keep the snapshot shipped with atc.\n\
    # toolchain = \"1.89.0\"   # Require a specific Rust/Cargo release.\n\
    # edition = \"2024\"      # Override the edition.\n\
    # dependencies = [\"proconio\", \"itertools\"] # Or \"all\" (default) or \"none\".\n\
    # language-list = \"https://img.atcoder.jp/file/language-update/2025-10/language-list.html\"\n\
    # [dependency-overrides.proconio]\n\
    # version = \"0.5.0\"\n\
    # features = [\"derive\"]\n";

#[derive(Default, PartialEq)]
pub(super) struct Settings {
    pub toolchain: Option<String>,
    pub edition: Option<String>,
    pub bundled: bool,
    pub language_list: Option<String>,
    selection: Selection,
    overrides: BTreeMap<String, DependencyOverride>,
}

pub(crate) fn initialize(root: &WorkspaceRoot) -> Result<()> {
    let path = root.atc_dir.join(SETTINGS);
    root.check_state_path(&path)?;
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => file
            .write_all(SETTINGS_DEFAULT.as_bytes())
            .map_err(|e| io(&path, e)),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => check_settings_file(&path),
        Err(e) => Err(io(&path, e)),
    }
}

fn check_settings_file(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path)
        .map_err(|e| io(path, e))?
        .is_file()
    {
        return Ok(());
    }
    Err(invalid(".atc/rust.toml must be a regular file"))
}

impl Settings {
    pub(super) fn dependencies(&self, official: &Item) -> Result<Item> {
        self.selection.manifest(official, &self.overrides)
    }

    pub(super) fn read(root: &WorkspaceRoot) -> Result<Self> {
        let path = root.atc_dir.join(SETTINGS);
        crate::workspace::boundary::reject_linked_components(&root.root, &path)?;
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => (),
            Ok(_) => return Err(invalid(".atc/rust.toml must be a regular file")),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(io(&path, e)),
        }
        Self::parse(&fs::read_to_string(&path).map_err(|e| io(&path, e))?)
    }

    pub(super) fn parse(text: &str) -> Result<Self> {
        let doc = declaration::document(text, ".atc/rust.toml")?;
        let mut settings = Self::default();
        for (key, item) in doc.iter() {
            match (key, item.as_str()) {
                ("toolchain", Some(v)) if declaration::exact_version(v) => {
                    settings.toolchain = Some(v.to_owned());
                }
                ("edition", Some(v @ ("2015" | "2018" | "2021" | "2024"))) => {
                    settings.edition = Some(v.to_owned());
                }
                ("snapshot", Some("bundled")) => settings.bundled = true,
                ("snapshot", Some("official")) => (),
                ("dependencies", _) => settings.selection = Selection::parse(item)?,
                ("dependency-overrides", _) => {
                    settings.overrides = declaration::table(&doc, "dependency-overrides")?
                        .iter()
                        .map(|(name, item)| {
                            Ok((name.to_owned(), DependencyOverride::parse(name, item)?))
                        })
                        .collect::<Result<_>>()?;
                }
                ("language-list", Some(url)) => {
                    settings.language_list =
                        Some(super::official::language_url(url, "html")?.to_string());
                }
                _ => {
                    return Err(invalid(format!(
                        "unsupported setting `{key}` in .atc/rust.toml"
                    )));
                }
            }
        }
        Ok(settings)
    }
}

pub(crate) struct ContestEnv(pub(super) PackageFiles);

pub(super) struct PackageFiles {
    pub manifest: DocumentMut,
    pub lockfile: String,
    pub toolchain: String,
    pub cargo_config: String,
}

impl ContestEnv {
    pub(super) fn new(
        root: &WorkspaceRoot,
        snapshot: &Snapshot,
        settings: &Settings,
        name: &str,
    ) -> Result<Self> {
        Self::resolve(snapshot, settings, name, |files| resolve_lock(root, files))
    }

    pub(super) fn resolve(
        snapshot: &Snapshot,
        settings: &Settings,
        name: &str,
        update_lock: impl FnOnce(&PackageFiles) -> Result<String>,
    ) -> Result<Self> {
        let manifest = declaration::document(&snapshot.manifest, "construction manifest")?;
        let package = declaration::table(&manifest, "package")?;
        let edition = settings
            .edition
            .as_deref()
            .or_else(|| package.get("edition").and_then(Item::as_str))
            .ok_or_else(|| invalid("snapshot has no edition"))?;
        let toolchain = settings.toolchain.as_deref().unwrap_or(&snapshot.version);
        let mut contest = DocumentMut::new();
        contest["package"] = Item::Table(Table::new());
        contest["package"]["name"] = value(name);
        contest["package"]["version"] = value("0.1.0");
        contest["package"]["edition"] = value(edition);
        contest["workspace"] = Item::Table(Table::new());
        let dependencies = settings.dependencies(&manifest["dependencies"])?;
        let direct = declaration::dependency_versions(
            dependencies
                .as_table_like()
                .expect("selected dependencies table"),
        )?;
        let custom =
            !direct.is_empty() && dependencies.to_string() != manifest["dependencies"].to_string();
        let lockfile = if direct.is_empty() {
            let mut lock = DocumentMut::new();
            lock["version"] = value(4);
            let mut package = Table::new();
            package["name"] = value(name);
            package["version"] = value("0.1.0");
            let mut packages = toml_edit::ArrayOfTables::new();
            packages.push(package);
            lock["package"] = Item::ArrayOfTables(packages);
            lock.to_string()
        } else {
            contest["dependencies"] = dependencies;
            let mut lock = declaration::document(&snapshot.lockfile, "construction lockfile")?;
            let root = lock["package"]
                .as_array_of_tables_mut()
                .and_then(|packages| packages.iter_mut().find(|p| !p.contains_key("source")))
                .ok_or_else(|| invalid("construction lockfile is missing its root package"))?;
            root["name"] = value(name);
            root["version"] = value("0.1.0");
            lock.to_string()
        };
        let mut files = PackageFiles {
            manifest: contest,
            lockfile,
            toolchain: format!("[toolchain]\nchannel = \"{toolchain}\"\nprofile = \"minimal\"\n"),
            cargo_config: format!("[build]\nrustflags = [\"--cfg\", \"{}\"]\n", snapshot.cfg),
        };
        if custom {
            files.lockfile = update_lock(&files)?;
        }
        lock::validate(&files.lockfile, (name, "0.1.0"), &direct)?;
        super::update::stamp(&mut files)?;
        Ok(Self(files))
    }

    /// Stages the four Cargo/Rust files together before publishing a new directory.
    pub(crate) fn create(&self, dest: &Path) -> Result<()> {
        let parent = dest
            .parent()
            .ok_or_else(|| invalid("contest has no parent directory"))?;
        let staging = tempfile::Builder::new()
            .prefix(".atc-contest-")
            .tempdir_in(parent)
            .map_err(|e| io(parent, e))?;
        let dir = staging.path();
        self.0.write(dir)?;
        match fs::symlink_metadata(dest) {
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(io(dest, e)),
            Ok(meta) if meta.is_dir() => {
                // Windows cannot rename a directory over an empty one.
                fs::remove_dir(dest).map_err(|e| io(dest, e))?;
                if let Err(error) = fs::rename(dir, dest) {
                    let _ = fs::create_dir(dest);
                    return Err(io(dest, error));
                }
                return Ok(());
            }
            Ok(_) => {
                return Err(invalid(
                    "contest directory appeared while staging Rust files",
                ));
            }
        }
        fs::rename(dir, dest).map_err(|e| io(dest, e))
    }
}

impl PackageFiles {
    fn write(&self, dir: &Path) -> Result<()> {
        let config_dir = dir.join(".cargo");
        fs::create_dir(&config_dir).map_err(|e| io(&config_dir, e))?;
        let manifest = self.manifest.to_string();
        for (path, bytes) in [
            (dir.join("Cargo.toml"), manifest.as_str()),
            (dir.join("Cargo.lock"), self.lockfile.as_str()),
            (dir.join("rust-toolchain.toml"), self.toolchain.as_str()),
            (config_dir.join("config.toml"), self.cargo_config.as_str()),
        ] {
            fs::write(&path, bytes).map_err(|e| io(&path, e))?;
        }
        Ok(())
    }
}

fn resolve_lock(root: &WorkspaceRoot, files: &PackageFiles) -> Result<String> {
    root.check_state_path(&root.atc_dir)?;
    let staging = tempfile::Builder::new()
        .prefix("rust-resolution-")
        .tempdir_in(&root.atc_dir)
        .map_err(|e| io(&root.atc_dir, e))?;
    let dir = staging.path();
    files.write(dir)?;
    let src = dir.join("src");
    fs::create_dir(&src).map_err(|e| io(&src, e))?;
    let main = src.join("main.rs");
    fs::write(&main, b"fn main() {}\n").map_err(|e| io(&main, e))?;
    let output = Command::new("cargo")
        .env("RUSTUP_AUTO_INSTALL", "0")
        .args(["update", "--workspace"])
        .current_dir(dir)
        .output()
        .map_err(|e| {
            invalid(format!(
                "could not run Cargo for the dependency selection: {e}"
            ))
        })?;
    if !output.status.success() {
        return Err(invalid(format!(
            "could not resolve the dependency selection:\n{}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let lockfile = dir.join("Cargo.lock");
    fs::read_to_string(&lockfile).map_err(|e| io(&lockfile, e))
}
