//! Workspace settings and the files for a new standalone contest.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

use toml_edit::{DocumentMut, Item, value};

use crate::error::{Result, io};
use crate::state::WorkspaceRoot;

use super::{Snapshot, declaration, invalid};

const SETTINGS: &str = "rust.toml";
const SETTINGS_DEFAULT: &str = "# Follow the verified official Rust snapshot by default.\n\
    # snapshot = \"bundled\"   # Keep the snapshot shipped with atc.\n\
    # toolchain = \"1.89.0\"   # Require a specific Rust/Cargo release.\n\
    # edition = \"2024\"      # Override the edition.\n\
    # dependencies = \"none\" # Use only the standard library (default: \"all\").\n\
    # language-list = \"https://img.atcoder.jp/file/language-update/2025-10/language-list.html\"\n";

#[derive(Default)]
pub(super) struct Settings {
    pub toolchain: Option<String>,
    pub edition: Option<String>,
    pub bundled: bool,
    pub without_dependencies: bool,
    pub language_list: Option<String>,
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

    fn parse(text: &str) -> Result<Self> {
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
                ("dependencies", Some("none")) => settings.without_dependencies = true,
                ("snapshot", Some("official")) | ("dependencies", Some("all")) => (),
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

pub(crate) struct ContestEnv {
    pub(super) snapshot: Snapshot,
    pub(super) settings: Settings,
}

pub(super) struct PackageFiles {
    pub(super) manifest: DocumentMut,
    pub(super) lock: DocumentMut,
    toolchain: String,
    cargo_config: String,
}

impl ContestEnv {
    pub(super) fn files(&self, name: &str) -> Result<PackageFiles> {
        let manifest = declaration::document(&self.snapshot.manifest, "construction manifest")?;
        let package = declaration::table(&manifest, "package")?;
        let edition = self
            .settings
            .edition
            .as_deref()
            .or_else(|| package.get("edition").and_then(Item::as_str))
            .ok_or_else(|| invalid("snapshot has no edition"))?;
        let toolchain = self
            .settings
            .toolchain
            .as_deref()
            .unwrap_or(&self.snapshot.version);
        let mut contest = DocumentMut::new();
        contest["package"]["name"] = value(name);
        contest["package"]["version"] = value("0.1.0");
        contest["package"]["edition"] = value(edition);
        contest["workspace"] = Item::Table(toml_edit::Table::new());
        let lock = if self.settings.without_dependencies {
            declaration::document(
                &format!("version = 4\n\n[[package]]\nname = \"{name}\"\nversion = \"0.1.0\"\n"),
                "standalone lockfile",
            )?
        } else {
            contest["dependencies"] = manifest["dependencies"].clone();
            let mut lock = declaration::document(&self.snapshot.lockfile, "construction lockfile")?;
            let root = lock["package"]
                .as_array_of_tables_mut()
                .and_then(|packages| packages.iter_mut().find(|p| !p.contains_key("source")))
                .ok_or_else(|| invalid("construction lockfile is missing its root package"))?;
            root["name"] = value(name);
            root["version"] = value("0.1.0");
            lock
        };
        Ok(PackageFiles {
            manifest: contest,
            lock,
            toolchain: format!("[toolchain]\nchannel = \"{toolchain}\"\nprofile = \"minimal\"\n"),
            cargo_config: format!(
                "[build]\nrustflags = [\"--cfg\", \"{}\"]\n",
                self.snapshot.cfg
            ),
        })
    }

    /// Stages the four Cargo/Rust files together before publishing a new directory.
    pub(crate) fn create(&self, dest: &Path, name: &str) -> Result<()> {
        let files = self.files(name)?;
        let parent = dest
            .parent()
            .ok_or_else(|| invalid("contest has no parent directory"))?;
        let staging = tempfile::Builder::new()
            .prefix(".atc-contest-")
            .tempdir_in(parent)
            .map_err(|e| io(parent, e))?;
        let dir = staging.path();
        let config_dir = dir.join(".cargo");
        fs::create_dir(&config_dir).map_err(|e| io(&config_dir, e))?;
        for (path, bytes) in [
            (dir.join("Cargo.toml"), files.manifest.to_string()),
            (dir.join("Cargo.lock"), files.lock.to_string()),
            (dir.join("rust-toolchain.toml"), files.toolchain),
            (config_dir.join("config.toml"), files.cargo_config),
        ] {
            fs::write(&path, bytes).map_err(|e| io(&path, e))?;
        }
        match fs::symlink_metadata(dest) {
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(io(dest, e)),
            Ok(_) => {
                return Err(invalid(
                    "contest directory appeared while staging Rust files",
                ));
            }
        }
        fs::rename(dir, dest).map_err(|e| io(dest, e))
    }
}
