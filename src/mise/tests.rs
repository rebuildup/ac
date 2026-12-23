//! Contract tests for `mise::ensure` / `merge`: pin upsert,
//! managed-region lifecycle, preservation of unrelated content,
//! and fail-closed conflict handling.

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
fn fresh_file_gets_pin_and_managed_hooks() {
    let out = merge("").unwrap();
    assert!(out.contains("[tools]"));
    assert!(out.contains(&format!("\"github:rebuildup/ac\" = \"{VERSION}\"")));
    assert!(out.contains(MARK_BEGIN));
    assert!(out.contains(MARK_END));
    assert!(out.contains("[[hooks.enter]]"));
    assert!(out.contains("[[hooks.leave]]"));
    assert!(out.contains("shell = \"pwsh\""));
    assert!(out.contains("__AC_HOOK_OWNER"));
    assert!(out.ends_with('\n'));
}

#[test]
fn merge_is_idempotent() {
    let once = merge("").unwrap();
    let twice = merge(&once).unwrap();
    assert_eq!(once, twice);
}

#[test]
fn existing_pin_version_is_replaced_in_place() {
    let content =
        "# my config\n[tools]\n\"github:rebuildup/ac\" = \"0.0.1\" # pinned\nnode = \"22\"\n";
    let out = merge(content).unwrap();
    assert!(out.contains(&format!("\"github:rebuildup/ac\" = \"{VERSION}\"")));
    assert!(!out.contains("0.0.1"));
    assert!(out.contains("node = \"22\""));
    assert!(out.contains("# my config"));
    assert!(out.contains(MARK_BEGIN));
}

#[test]
fn pin_inserted_into_existing_tools_section() {
    let content = "[tools]\nnode = \"22\"\n\n[env]\nFOO = \"1\"\n";
    let out = merge(content).unwrap();
    let tools_end = out.find("[env]").unwrap();
    let pin_pos = out.find("\"github:rebuildup/ac\"").unwrap();
    assert!(pin_pos < tools_end);
    assert!(out.contains("FOO = \"1\""));
}

#[test]
fn unrelated_hooks_and_content_preserved() {
    let content =
        "[[hooks.enter]]\nshell = \"bash\"\nscript = 'echo hi'\n\n[tools]\npython = \"3.12\"\n";
    let out = merge(content).unwrap();
    assert!(out.contains("script = 'echo hi'"));
    assert!(out.contains("python = \"3.12\""));
    assert_eq!(out.matches("[[hooks.enter]]").count(), 2);
}

#[test]
fn unmarked_ac_hooks_abort_without_modification() {
    let content = "[[hooks.enter]]\nshell = \"pwsh\"\nscript = 'Set-Alias ac ac.exe; $global:__AC_HOOK_OWNER = 1'\n";
    let err = merge(content).unwrap_err();
    assert!(err.to_string().contains("unmarked ac"));
}

#[test]
fn managed_region_is_replaced_not_duplicated() {
    let once = merge("").unwrap();
    let tampered = once.replacen("Set-Alias", "# tampered Set-Alias", 1);
    let out = merge(&tampered).unwrap();
    assert!(!out.contains("tampered"));
    assert_eq!(out.matches("[[hooks.enter]]").count(), 1);
}

#[test]
fn orphaned_end_marker_aborts() {
    let err = merge("# <<< ac mise hooks\n").unwrap_err();
    assert!(err.to_string().contains("orphaned"));
}

#[test]
fn unterminated_begin_marker_aborts() {
    let err = merge("# >>> ac mise hooks (managed by `ac init --mise`)\n[tools]\n").unwrap_err();
    assert!(err.to_string().contains("unterminated"));
}

#[test]
fn ensure_writes_file_and_reports_created() {
    let dir = tmpdir();
    let outcome = ensure_file(&dir).unwrap();
    assert!(outcome.created);
    let content = fs::read_to_string(&outcome.path).unwrap();
    assert!(content.contains(&format!("\"github:rebuildup/ac\" = \"{VERSION}\"")));
    assert!(content.contains(MARK_BEGIN));
    // Second run: not created, byte-identical.
    let outcome2 = ensure_file(&dir).unwrap();
    assert!(!outcome2.created);
    assert_eq!(fs::read_to_string(&outcome2.path).unwrap(), content);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ensure_refuses_symlink() {
    let dir = tmpdir();
    let target = dir.join("real.toml");
    fs::write(&target, "[tools]\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, dir.join("mise.toml")).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(&target, dir.join("mise.toml")).unwrap();
    let err = ensure_file(&dir).unwrap_err();
    assert!(err.to_string().contains("symlink"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn utf8_bom_is_preserved_and_does_not_hide_content() {
    let dir = tmpdir();
    fs::write(
        dir.join("mise.toml"),
        "\u{feff}[tools]\nnode = \"22\"\n",
    )
    .unwrap();
    ensure_file(&dir).unwrap();
    let content = fs::read_to_string(dir.join("mise.toml")).unwrap();
    assert!(content.starts_with('\u{feff}'));
    assert!(content.contains("node = \"22\""));
    assert!(content.contains(&format!("\"github:rebuildup/ac\" = \"{VERSION}\"")));
    // Idempotent with BOM present.
    ensure_file(&dir).unwrap();
    let again = fs::read_to_string(dir.join("mise.toml")).unwrap();
    assert_eq!(content, again);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn utf8_bom_does_not_hide_unmarked_ac_hooks() {
    let dir = tmpdir();
    fs::write(
        dir.join("mise.toml"),
        "\u{feff}[[hooks.enter]]\nshell = \"pwsh\"\nscript = 'Set-Alias ac ac.exe; $global:__AC_HOOK_OWNER = 1'\n",
    )
    .unwrap();
    let err = ensure_file(&dir).unwrap_err();
    assert!(err.to_string().contains("unmarked ac"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ensure_preserves_existing_mise_toml_content() {
    let dir = tmpdir();
    fs::write(
        dir.join("mise.toml"),
        "# user header\n[tools]\nnode = \"22\"\n\n[[hooks.enter]]\nshell = \"bash\"\nscript = 'x'\n",
    )
    .unwrap();
    ensure_file(&dir).unwrap();
    let content = fs::read_to_string(dir.join("mise.toml")).unwrap();
    assert!(content.contains("# user header"));
    assert!(content.contains("node = \"22\""));
    assert!(content.contains("script = 'x'"));
    assert!(content.contains(&format!("\"github:rebuildup/ac\" = \"{VERSION}\"")));
    fs::remove_dir_all(&dir).unwrap();
}
