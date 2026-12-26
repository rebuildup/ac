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

#[test]
fn an_editor_save_during_publish_is_preserved() {
    let dir = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir_in(dir.path()).unwrap();
    let entries = ["lock", "manifest"].map(|name| {
        let dest = dir.path().join(name);
        let old = staging.path().join(format!("{name}.before"));
        let new = staging.path().join(format!("{name}.after"));
        fs::write(&dest, "old").unwrap();
        fs::write(&old, "old").unwrap();
        fs::write(&new, "new").unwrap();
        (dest, old, new)
    });
    let result = replace(staging, &entries, |from, to| {
        fs::rename(from, to)?;
        if from.ends_with("lock.after") {
            fs::write(&entries[1].0, "external edit")?;
        }
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(&entries[0].0).unwrap(), "old");
    assert_eq!(fs::read_to_string(&entries[1].0).unwrap(), "external edit");
}
