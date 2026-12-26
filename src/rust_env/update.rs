//! Inspection and explicit updates of generated contest Rust files.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde::Serialize;
use toml_edit::{DocumentMut, Item, Table, value};

use crate::error::{AppError, Result, io};
use crate::state::{WorkspaceRoot, lock_state};
use crate::workspace::{ContestProject, ScopeKind};

use super::project::{ContestEnv, PackageFiles, Settings};
use super::{Cache, Snapshot, bundled, declaration, invalid, now, sha256};

const FILES: [&str; 4] = [
    "Cargo.lock",
    "rust-toolchain.toml",
    ".cargo/config.toml",
    "Cargo.toml",
];
const MARKER: &str = "atc-rust";
type Contents = [String; FILES.len()];

pub(super) fn stamp(files: &mut PackageFiles) -> Result<()> {
    let mut metadata = Table::new();
    metadata.set_implicit(true);
    metadata[MARKER] = Item::Table(Table::new());
    files.manifest["package"]["metadata"] = Item::Table(metadata);
    files.manifest["package"]["metadata"][MARKER]["fingerprint"] = value("");
    let rendered =
        declaration::document(&files.manifest.to_string(), "generated contest manifest")?;
    let fingerprint = fingerprint(
        &rendered,
        [&files.lockfile, &files.toolchain, &files.cargo_config],
    );
    files.manifest["package"]["metadata"][MARKER]["fingerprint"] = value(fingerprint);
    Ok(())
}

fn fingerprint(manifest: &DocumentMut, supporting: [&str; 3]) -> String {
    let mut manifest = manifest.clone();
    manifest.remove("bin");
    if let Some(package) = manifest["package"].as_table_like_mut()
        && let Some(metadata) = package
            .get_mut("metadata")
            .and_then(Item::as_table_like_mut)
    {
        metadata.remove(MARKER);
        if metadata.is_empty() {
            package.remove("metadata");
        }
    }
    let manifest = manifest.to_string();
    let [lock, toolchain, config] = supporting;
    digest(
        [lock, toolchain, config, &manifest]
            .map(|text| sha256(text.replace("\r\n", "\n").as_bytes())),
    )
}

fn digest(value: impl Serialize) -> String {
    sha256(&serde_json::to_vec(&value).expect("serializable update inputs"))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Report {
    pub contest: String,
    status: &'static str,
    pub plan: Option<String>,
    changes: Vec<Change>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct Change {
    setting: String,
    before: String,
    after: String,
}

impl Report {
    pub(crate) fn lines(&self) -> Vec<String> {
        let message = match self.status {
            "unmanaged" => "no atc management record",
            "modified" => "Rust files differ from the generated environment",
            "pending" => "Rust environment update available",
            "applied" => "Rust environment updated",
            _ => "Rust environment is up to date",
        };
        let mut lines = vec![format!("{}: {message}", self.contest)];
        lines.extend(
            self.changes
                .iter()
                .map(|change| format!("{}: {} → {}", change.setting, change.before, change.after)),
        );
        lines
    }
}

pub(crate) fn run_cli(contest: Option<&str>, plan: Option<&str>, json: bool) -> Result<()> {
    let root = crate::workspace::require_root()?;
    let report = if let Some(contest) = contest {
        run_for_contest(&root, contest, plan)?
    } else {
        let scope = crate::workspace::scope_here(&root)?;
        let (ScopeKind::Contest(project)
        | ScopeKind::Problem {
            contest: project, ..
        }) = scope.kind
        else {
            return Err(AppError::usage("specify --rust-contest from a collection"));
        };
        let contest = project.official_contest()?;
        update(&root, &project, &contest, plan)?
    };
    let value = serde_json::to_value(&report).expect("serializable Rust update report");
    crate::commands::emit(json, &value, || {
        for line in report.lines() {
            println!("{line}");
        }
        if let Some(plan) = &report.plan {
            println!(
                "atc doctor --rust-contest {} --apply-rust {plan}",
                report.contest
            );
        }
    });
    Ok(())
}

pub(crate) fn run_for_contest(
    root: &WorkspaceRoot,
    contest: &str,
    plan: Option<&str>,
) -> Result<Report> {
    if !crate::workspace::is_safe_component(contest) {
        return Err(AppError::usage("invalid contest id"));
    }
    let mut matches = Vec::new();
    for project in crate::workspace::list_contests(root) {
        root.check_state_path(&project.dir)?;
        if project.official_contest()? == contest {
            matches.push(project);
        }
    }
    let [project] = matches.as_slice() else {
        return Err(AppError::usage(format!(
            "expected one joined package for `{contest}`"
        )));
    };
    update(root, project, contest, plan)
}

fn update(
    root: &WorkspaceRoot,
    project: &ContestProject,
    contest: &str,
    plan: Option<&str>,
) -> Result<Report> {
    let dir = project.dir.as_path();
    let mut report = Report {
        contest: contest.to_owned(),
        status: "unmanaged",
        plan: None,
        changes: Vec::new(),
    };
    let before = read(root, dir)?;
    let [lock, toolchain, config, manifest] = &before;
    let manifest =
        declaration::document(manifest.as_deref().unwrap_or_default(), "contest manifest")?;
    let Some(recorded) = marker(&manifest) else {
        return blocked(plan, report);
    };
    report.status = "modified";
    let (Some(lock), Some(toolchain), Some(config)) =
        (lock.as_deref(), toolchain.as_deref(), config.as_deref())
    else {
        return blocked(plan, report);
    };
    if alternate_config(root, dir)? || fingerprint(&manifest, [lock, toolchain, config]) != recorded
    {
        return blocked(plan, report);
    }

    let (snapshot, settings) = inputs(root)?;
    let name = manifest["package"]["name"]
        .as_str()
        .ok_or_else(|| invalid("missing contest package name"))?;
    let ContestEnv(mut desired) = ContestEnv::new(root, &snapshot, &settings, name)?;
    if let Some(bins) = manifest.get("bin") {
        desired.manifest["bin"] = bins.clone();
    }
    report.changes = changes(&manifest, [lock, toolchain, config], &desired);
    report.status = "current";
    if report.changes.is_empty() {
        return blocked(plan, report);
    }
    let after = [
        desired.lockfile,
        desired.toolchain,
        desired.cargo_config,
        desired.manifest.to_string(),
    ];
    let token = digest((dir, &before, &after));
    report.status = "pending";
    if let Some(plan) = plan {
        if plan != token {
            return Err(invalid(
                "update plan changed; inspect again before applying",
            ));
        }
        let _lock = lock_state(root)?;
        if read(root, dir)? != before
            || alternate_config(root, dir)?
            || inputs(root)? != (snapshot, settings)
        {
            return Err(invalid(
                "update inputs changed; inspect again before applying",
            ));
        }
        let before = before.map(|text| text.expect("all managed files were read"));
        publish(dir, &before, &after)?;
        report.status = "applied";
    } else {
        report.plan = Some(token);
    }
    Ok(report)
}

fn blocked(plan: Option<&str>, report: Report) -> Result<Report> {
    if plan.is_some() {
        return Err(invalid(&report.lines()[0]));
    }
    Ok(report)
}

fn marker(manifest: &DocumentMut) -> Option<&str> {
    manifest
        .get("package")?
        .get("metadata")?
        .get(MARKER)?
        .get("fingerprint")?
        .as_str()
}

fn inputs(root: &WorkspaceRoot) -> Result<(Snapshot, Settings)> {
    let settings = Settings::read(root)?;
    let snapshot = if settings.bundled {
        bundled()
    } else {
        let cache = Cache::read(root)?;
        cache
            .fresh(now()?)
            .ok_or_else(|| {
                invalid("revalidate the official snapshot with atc doctor --sync-rust first")
            })?
            .snapshot
            .clone()
    };
    snapshot.validate()?;
    Ok((snapshot, settings))
}

fn read(root: &WorkspaceRoot, dir: &Path) -> Result<[Option<String>; FILES.len()]> {
    let mut contents = std::array::from_fn(|_| None);
    for (slot, path) in contents.iter_mut().zip(FILES.map(|name| dir.join(name))) {
        root.check_state_path(&path)?;
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => {
                *slot = Some(fs::read_to_string(&path).map_err(|e| io(&path, e))?);
            }
            Ok(_) => {
                return Err(invalid(format!(
                    "{} must be a regular file",
                    path.display()
                )));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(io(&path, e)),
        }
    }
    Ok(contents)
}

fn alternate_config(root: &WorkspaceRoot, dir: &Path) -> Result<bool> {
    for name in ["rust-toolchain", ".cargo/config"] {
        let path = dir.join(name);
        root.check_state_path(&path)?;
        match fs::symlink_metadata(&path) {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(io(&path, e)),
        }
    }
    Ok(false)
}

fn changes(manifest: &DocumentMut, supporting: [&str; 3], desired: &PackageFiles) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut add = |setting: &str, before: &str, after: &str| {
        if before != after {
            changes.push(Change {
                setting: setting.to_owned(),
                before: before.to_owned(),
                after: after.to_owned(),
            });
        }
    };
    add(
        "edition",
        manifest["package"]["edition"].as_str().unwrap_or_default(),
        desired.manifest["package"]["edition"]
            .as_str()
            .unwrap_or_default(),
    );
    let old_deps = manifest.get("dependencies").and_then(Item::as_table_like);
    let new_deps = desired
        .manifest
        .get("dependencies")
        .and_then(Item::as_table_like);
    let names: BTreeSet<_> = [old_deps, new_deps]
        .into_iter()
        .flatten()
        .flat_map(|table| table.iter().map(|(name, _)| name))
        .collect();
    for name in names {
        let display = |table: Option<&dyn toml_edit::TableLike>| {
            table.and_then(|table| table.get(name)).map_or_else(
                || "absent".to_owned(),
                |item| item.to_string().trim().to_owned(),
            )
        };
        add(name, &display(old_deps), &display(new_deps));
    }
    let [lock, toolchain, config] = supporting;
    let normalized_lock = lock.replace("\r\n", "\n");
    add(
        "Cargo.lock SHA-256",
        &sha256(normalized_lock.as_bytes()),
        &sha256(desired.lockfile.as_bytes()),
    );
    add(
        "rust-toolchain.toml",
        toolchain.replace("\r\n", "\n").trim(),
        desired.toolchain.trim(),
    );
    add(
        ".cargo/config.toml",
        config.replace("\r\n", "\n").trim(),
        desired.cargo_config.trim(),
    );
    changes
}

fn publish(dir: &Path, before: &Contents, after: &Contents) -> Result<()> {
    let staging = tempfile::Builder::new()
        .prefix(".atc-rust-update-")
        .tempdir_in(dir)
        .map_err(|e| io(dir, e))?;
    let mut entries = Vec::new();
    for (index, name) in FILES.into_iter().enumerate() {
        if before[index] == after[index] {
            continue;
        }
        let dest = dir.join(name);
        let metadata = fs::metadata(&dest).map_err(|e| io(&dest, e))?;
        let old = staging.path().join(format!("{index}.before"));
        let new = staging.path().join(format!("{index}.after"));
        for (path, text) in [(&old, &before[index]), (&new, &after[index])] {
            fs::write(path, text).map_err(|e| io(path, e))?;
            fs::set_permissions(path, metadata.permissions()).map_err(|e| io(path, e))?;
        }
        entries.push((dest, old, new));
    }
    replace(staging, &entries, |from, to| fs::rename(from, to))
}

fn replace(
    staging: tempfile::TempDir,
    entries: &[(std::path::PathBuf, std::path::PathBuf, std::path::PathBuf)],
    rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<()> {
    for (index, (dest, _, new)) in entries.iter().enumerate() {
        if let Err(error) = rename(new, dest) {
            let mut rollback_failure = None;
            for (dest, old, _) in entries[..index].iter().rev() {
                if let Err(error) = rename(old, dest) {
                    rollback_failure = Some(io(dest, error));
                }
            }
            if let Some(rollback) = rollback_failure {
                let backup = staging.keep();
                return Err(invalid(format!(
                    "{}; rollback failed: {rollback}; backups: {}",
                    io(dest, error),
                    backup.display()
                )));
            }
            return Err(io(dest, error));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_official_refresh_blocks_a_previously_inspected_update() {
        let dir = tempfile::tempdir().unwrap();
        let root = WorkspaceRoot {
            root: dir.path().to_owned(),
            atc_dir: dir.path().join(".atc"),
        };
        fs::create_dir_all(root.atc_dir.join("cache")).unwrap();
        let snapshot = bundled();
        let project = ContestProject {
            dir: root.root.join("abc490"),
            name: "abc490".to_owned(),
        };
        ContestEnv::new(&root, &snapshot, &Settings::default(), "abc490")
            .unwrap()
            .create(&project.dir)
            .unwrap();
        let before = read(&root, &project.dir).unwrap();
        let mut upstream = snapshot;
        upstream.version = "1.90.0".to_owned();
        super::super::refresh(&root, Some("abc490"), || Ok(upstream.clone())).unwrap();
        let preview = update(&root, &project, "abc490", None).unwrap();
        assert!(preview.lines().iter().any(|line| line.contains("1.90.0")));
        let plan = preview.plan.unwrap();

        super::super::refresh(&root, Some("abc490"), || {
            Err(invalid("fixture unavailable"))
        })
        .unwrap();
        assert!(update(&root, &project, "abc490", Some(&plan)).is_err());
        assert_eq!(read(&root, &project.dir).unwrap(), before);

        super::super::refresh(&root, Some("abc490"), || Ok(upstream)).unwrap();
        update(&root, &project, "abc490", Some(&plan)).unwrap();
        assert!(
            fs::read_to_string(project.dir.join("rust-toolchain.toml"))
                .unwrap()
                .contains("1.90.0")
        );
    }

    #[test]
    fn a_failed_replacement_restores_earlier_files() {
        let dir = tempfile::tempdir().unwrap();
        let staging = tempfile::tempdir_in(dir.path()).unwrap();
        let entries = ["first", "second"].map(|name| {
            let dest = dir.path().join(name);
            let before = staging.path().join(format!("{name}.before"));
            let after = staging.path().join(format!("{name}.after"));
            fs::write(&dest, "before").unwrap();
            fs::write(&before, "before").unwrap();
            fs::write(&after, "after").unwrap();
            (dest, before, after)
        });
        let result = replace(staging, &entries, |from, to| {
            if from.ends_with("second.after") {
                assert_eq!(fs::read_to_string(&entries[0].0).unwrap(), "after");
                return Err(std::io::Error::other("fixture rename failure"));
            }
            fs::rename(from, to)
        });
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("fixture rename failure")
        );
        for (path, _, _) in &entries {
            assert_eq!(fs::read_to_string(path).unwrap(), "before");
        }
    }
}
