//! Contract tests for `mise::ensure` / the per-file merges:
//! pin upsert in `mise.toml`, managed hook region in
//! `mise.local.toml`, preservation of unrelated content, stale
//! managed-region migration, and fail-closed conflict handling.

use super::*;
use std::fs;

fn tmpdir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ac-mise-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn toml_merge_gets_pin_only_no_hooks() {
    let out = merge_toml(MISE_TOML, "").unwrap();
    assert!(out.contains("[tools]"));
    assert!(out.contains(&format!("\"github:rebuildup/ac\" = \"{VERSION}\"")));
    assert!(!out.contains("[[hooks.enter]]"));
    assert!(!out.contains(MARK_BEGIN));
    assert!(out.ends_with('\n'));
}

#[test]
fn local_merge_gets_managed_hooks_only_no_pin() {
    let out = merge_local(MISE_LOCAL_TOML, "").unwrap();
    assert!(out.contains(MARK_BEGIN));
    assert!(out.contains(MARK_END));
    assert!(out.contains("[[hooks.enter]]"));
    assert!(out.contains("[[hooks.leave]]"));
    assert!(out.contains("shell = \"pwsh\""));
    assert!(out.contains("__AC_HOOK_OWNER"));
    assert!(!out.contains("[tools]"));
    assert!(!out.contains("github:rebuildup/ac"));
    assert!(out.ends_with('\n'));
}

#[test]
fn merges_are_idempotent() {
    let toml_once = merge_toml(MISE_TOML, "").unwrap();
    assert_eq!(merge_toml(MISE_TOML, &toml_once).unwrap(), toml_once);
    let local_once = merge_local(MISE_LOCAL_TOML, "").unwrap();
    assert_eq!(
        merge_local(MISE_LOCAL_TOML, &local_once).unwrap(),
        local_once
    );
}

#[test]
fn existing_pin_version_is_replaced_in_place() {
    let content =
        "# my config\n[tools]\n\"github:rebuildup/ac\" = \"0.0.1\" # pinned\nnode = \"22\"\n";
    let out = merge_toml(MISE_TOML, content).unwrap();
    assert!(out.contains(&format!("\"github:rebuildup/ac\" = \"{VERSION}\"")));
    assert!(!out.contains("0.0.1"));
    assert!(out.contains("node = \"22\""));
    assert!(out.contains("# my config"));
}

#[test]
fn pin_inserted_into_existing_tools_section() {
    let content = "[tools]\nnode = \"22\"\n\n[env]\nFOO = \"1\"\n";
    let out = merge_toml(MISE_TOML, content).unwrap();
    let tools_end = out.find("[env]").unwrap();
    let pin_pos = out.find("\"github:rebuildup/ac\"").unwrap();
    assert!(pin_pos < tools_end);
    assert!(out.contains("FOO = \"1\""));
}

#[test]
fn toml_unrelated_hooks_and_content_preserved() {
    let content =
        "[[hooks.enter]]\nshell = \"bash\"\nscript = 'echo hi'\n\n[tools]\npython = \"3.12\"\n";
    let out = merge_toml(MISE_TOML, content).unwrap();
    assert!(out.contains("script = 'echo hi'"));
    assert!(out.contains("python = \"3.12\""));
    assert_eq!(out.matches("[[hooks.enter]]").count(), 1);
}

#[test]
fn local_unrelated_content_preserved() {
    let content = "[env]\nFOO = \"1\"\n\n[[hooks.enter]]\nshell = \"bash\"\nscript = 'echo hi'\n";
    let out = merge_local(MISE_LOCAL_TOML, content).unwrap();
    assert!(out.contains("FOO = \"1\""));
    assert!(out.contains("script = 'echo hi'"));
    assert_eq!(out.matches("[[hooks.enter]]").count(), 2);
    assert_eq!(out.matches(MARK_BEGIN).count(), 1);
}

#[test]
fn unmarked_ac_hooks_abort_in_either_file() {
    let content = "[[hooks.enter]]\nshell = \"pwsh\"\nscript = 'Set-Alias ac ac.exe; $global:__AC_HOOK_OWNER = 1'\n";
    assert!(
        merge_toml(MISE_TOML, content)
            .unwrap_err()
            .to_string()
            .contains("unmarked ac")
    );
    assert!(
        merge_local(MISE_LOCAL_TOML, content)
            .unwrap_err()
            .to_string()
            .contains("unmarked ac")
    );
}

#[test]
fn managed_region_is_replaced_not_duplicated() {
    let once = merge_local(MISE_LOCAL_TOML, "").unwrap();
    let tampered = once.replacen("Set-Alias", "# tampered Set-Alias", 1);
    let out = merge_local(MISE_LOCAL_TOML, &tampered).unwrap();
    assert!(!out.contains("tampered"));
    assert_eq!(out.matches("[[hooks.enter]]").count(), 1);
}

#[test]
fn stale_managed_region_in_mise_toml_is_migrated_out() {
    // `ac init --mise` from #816 wrote the hook region into
    // mise.toml; the current layout owns hooks in mise.local.toml,
    // so the stale region must be stripped, not kept alongside.
    let stale = format!(
        "[tools]\nnode = \"22\"\n\n{MARK_BEGIN}\n[[hooks.enter]]\nshell = \"pwsh\"\nscript = 'x'\n{MARK_END}\n"
    );
    let out = merge_toml(MISE_TOML, &stale).unwrap();
    assert!(!out.contains("[[hooks.enter]]"));
    assert!(!out.contains(MARK_BEGIN));
    assert!(out.contains("node = \"22\""));
    assert!(out.contains(&format!("\"github:rebuildup/ac\" = \"{VERSION}\"")));
}

#[test]
fn orphaned_end_marker_aborts() {
    let err = merge_toml(MISE_TOML, "# <<< ac mise hooks\n").unwrap_err();
    assert!(err.to_string().contains("orphaned"));
    let err = merge_local(MISE_LOCAL_TOML, "# <<< ac mise hooks\n").unwrap_err();
    assert!(err.to_string().contains("orphaned"));
}

#[test]
fn unterminated_begin_marker_aborts() {
    let content = "# >>> ac mise hooks (managed by `ac init --mise`)\n[tools]\n";
    assert!(
        merge_toml(MISE_TOML, content)
            .unwrap_err()
            .to_string()
            .contains("unterminated")
    );
    assert!(
        merge_local(MISE_LOCAL_TOML, content)
            .unwrap_err()
            .to_string()
            .contains("unterminated")
    );
}

#[test]
fn ensure_writes_both_files_and_reports_created() {
    let dir = tmpdir();
    let outcome = ensure(&dir).unwrap();
    assert!(outcome.toml_created && outcome.local_created);
    let toml = fs::read_to_string(&outcome.toml_path).unwrap();
    assert!(toml.contains(&format!("\"github:rebuildup/ac\" = \"{VERSION}\"")));
    assert!(!toml.contains("[[hooks.enter]]"));
    let local = fs::read_to_string(&outcome.local_path).unwrap();
    assert!(local.contains(MARK_BEGIN));
    assert!(local.contains("__AC_HOOK_OWNER"));
    // Second run: not created, byte-identical.
    let outcome2 = ensure(&dir).unwrap();
    assert!(!outcome2.toml_created && !outcome2.local_created);
    assert_eq!(fs::read_to_string(&outcome2.toml_path).unwrap(), toml);
    assert_eq!(fs::read_to_string(&outcome2.local_path).unwrap(), local);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ensure_refuses_symlink() {
    for name in [MISE_TOML, MISE_LOCAL_TOML] {
        let dir = tmpdir();
        let target = dir.join("real.toml");
        fs::write(&target, "[tools]\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, dir.join(name)).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&target, dir.join(name)).unwrap();
        let err = ensure(&dir).unwrap_err();
        assert!(err.to_string().contains("symlink"));
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn utf8_bom_is_preserved_and_does_not_hide_content() {
    let dir = tmpdir();
    fs::write(dir.join(MISE_TOML), "\u{feff}[tools]\nnode = \"22\"\n").unwrap();
    fs::write(dir.join(MISE_LOCAL_TOML), "\u{feff}[env]\nFOO = \"1\"\n").unwrap();
    ensure(&dir).unwrap();
    let toml = fs::read_to_string(dir.join(MISE_TOML)).unwrap();
    assert!(toml.starts_with('\u{feff}'));
    assert!(toml.contains("node = \"22\""));
    assert!(toml.contains(&format!("\"github:rebuildup/ac\" = \"{VERSION}\"")));
    let local = fs::read_to_string(dir.join(MISE_LOCAL_TOML)).unwrap();
    assert!(local.starts_with('\u{feff}'));
    assert!(local.contains("FOO = \"1\""));
    assert!(local.contains(MARK_BEGIN));
    // Idempotent with BOM present.
    ensure(&dir).unwrap();
    assert_eq!(fs::read_to_string(dir.join(MISE_TOML)).unwrap(), toml);
    assert_eq!(
        fs::read_to_string(dir.join(MISE_LOCAL_TOML)).unwrap(),
        local
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn utf8_bom_does_not_hide_unmarked_ac_hooks() {
    let content = "\u{feff}[[hooks.enter]]\nshell = \"pwsh\"\nscript = 'Set-Alias ac ac.exe; $global:__AC_HOOK_OWNER = 1'\n";
    let stripped = content.trim_start_matches('\u{feff}');
    assert!(
        merge_toml(MISE_TOML, stripped)
            .unwrap_err()
            .to_string()
            .contains("unmarked ac")
    );
    assert!(
        merge_local(MISE_LOCAL_TOML, stripped)
            .unwrap_err()
            .to_string()
            .contains("unmarked ac")
    );
}

#[test]
fn ensure_preserves_existing_content_in_both_files() {
    let dir = tmpdir();
    fs::write(
        dir.join(MISE_TOML),
        "# user header\n[tools]\nnode = \"22\"\n\n[[hooks.enter]]\nshell = \"bash\"\nscript = 'x'\n",
    )
    .unwrap();
    fs::write(
        dir.join(MISE_LOCAL_TOML),
        "# local note\n[env]\nLOCAL = \"1\"\n",
    )
    .unwrap();
    ensure(&dir).unwrap();
    let toml = fs::read_to_string(dir.join(MISE_TOML)).unwrap();
    assert!(toml.contains("# user header"));
    assert!(toml.contains("node = \"22\""));
    assert!(toml.contains("script = 'x'"));
    assert!(toml.contains(&format!("\"github:rebuildup/ac\" = \"{VERSION}\"")));
    assert!(!toml.contains("[[hooks.enter]]\nshell = \"pwsh\"\nscript = '''"));
    let local = fs::read_to_string(dir.join(MISE_LOCAL_TOML)).unwrap();
    assert!(local.contains("# local note"));
    assert!(local.contains("LOCAL = \"1\""));
    assert!(local.contains(MARK_BEGIN));
    fs::remove_dir_all(&dir).unwrap();
}
