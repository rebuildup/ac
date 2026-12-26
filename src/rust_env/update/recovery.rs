//! The manifest is committed last. Only restore supporting files while
//! the original manifest still authenticates their generated fingerprint.
use super::{
    Contents, FILES, Report, declaration, digest, fingerprint, invalid, io, marker, publish, sha256,
};
use crate::error::Result;
use std::{fs, path::Path};

const JOURNAL: &str = ".atc-rust-recovery.json";

#[derive(serde::Serialize, serde::Deserialize)]
struct Journal {
    before: Contents,
    after: [String; 4],
}

pub(super) fn apply(dir: &Path, before: &Contents, after: &Contents) -> Result<()> {
    let path = dir.join(JOURNAL);
    let record = Journal {
        before: before.clone(),
        after: after.each_ref().map(|s| sha256(s.as_bytes())),
    };
    let bytes = serde_json::to_vec(&record).expect("serialize Rust update journal");
    crate::state::atomic_write(&path, &bytes, true)?;
    publish(dir, before, after)?;
    fs::remove_file(&path).map_err(|e| io(&path, e))
}

pub(super) fn inspect(
    dir: &Path,
    files: &[Option<String>; 4],
    contest: &str,
    plan: Option<&str>,
) -> Result<Option<Report>> {
    let path = dir.join(JOURNAL);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io(&path, e)),
        Ok(meta) if meta.is_file() => (),
        _ => return Err(invalid("Rust recovery record must be a regular file")),
    }
    let data = fs::read(&path).map_err(|e| io(&path, e))?;
    let record: Journal =
        serde_json::from_slice(&data).map_err(|_| invalid("invalid Rust recovery record"))?;
    let current = files.each_ref().map(|s| s.clone().unwrap_or_default());
    if files.iter().any(Option::is_none) {
        return Err(invalid("missing Rust files during recovery"));
    }
    let hashes = current.each_ref().map(|s| sha256(s.as_bytes()));
    if current == record.before || hashes == record.after {
        fs::remove_file(&path).map_err(|e| io(&path, e))?;
        return Ok(None);
    }
    let [lock, toolchain, config, manifest] = &record.before;
    let doc = declaration::document(manifest, "recovery manifest")?;
    if current[3] != *manifest
        || marker(&doc) != Some(&fingerprint(&doc, [lock, toolchain, config]))
        || (0..3).any(|i| current[i] != record.before[i] && hashes[i] != record.after[i])
    {
        return Err(invalid(
            "Rust files changed outside the interrupted update; inspect .atc-rust-recovery.json before restoring manually",
        ));
    }
    let token = digest(("restore", dir, &current, &record));
    let mut report = Report {
        contest: contest.to_owned(),
        status: "recovery",
        plan: Some(token.clone()),
        changes: Vec::new(),
    };
    for (i, name) in FILES.iter().enumerate() {
        if current[i] != record.before[i] {
            report.changes.push(super::Change {
                setting: (*name).to_owned(),
                before: "interrupted".into(),
                after: "previous".into(),
            });
        }
    }
    if let Some(requested) = plan {
        if token != requested {
            return Err(invalid(
                "inspect the interrupted update again before restoring",
            ));
        }
        publish(dir, &current, &record.before)?;
        fs::remove_file(&path).map_err(|e| io(&path, e))?;
        report.status = "restored";
        report.plan = None;
    }
    Ok(Some(report))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interrupted_update_requires_confirmation_and_preserves_user_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut manifest=declaration::document("[package]\nname='contest'\nversion='0.1.0'\n[package.metadata.atc-rust]\nfingerprint=''\n","fixture").unwrap();
        let hash = fingerprint(&manifest, ["lock", "tool", "config"]);
        manifest["package"]["metadata"]["atc-rust"]["fingerprint"] = toml_edit::value(hash);
        let before = [
            "lock".into(),
            "tool".into(),
            "config".into(),
            manifest.to_string(),
        ];
        let mut after = before.clone();
        after[0] = "new lock".into();
        after[3] = "new manifest".into();
        let journal = Journal {
            before: before.clone(),
            after: after.each_ref().map(|s| sha256(s.as_bytes())),
        };
        fs::write(dir.join(JOURNAL), serde_json::to_vec(&journal).unwrap()).unwrap();
        let mut current = before.map(Some);
        current[0] = Some(after[0].clone());
        fs::write(dir.join(FILES[0]), &after[0]).unwrap();
        let plan = inspect(dir, &current, "contest", None)
            .unwrap()
            .unwrap()
            .plan
            .unwrap();
        assert!(inspect(dir, &current, "contest", Some("stale")).is_err());
        current[1] = Some("user edit".into());
        assert!(inspect(dir, &current, "contest", Some(&plan)).is_err());
        current[1] = Some("tool".into());
        assert_eq!(
            inspect(dir, &current, "contest", Some(&plan))
                .unwrap()
                .unwrap()
                .status,
            "restored"
        );
        assert_eq!(fs::read_to_string(dir.join(FILES[0])).unwrap(), "lock");
        assert!(!dir.join(JOURNAL).exists());
    }
}
