//! Windows PowerShell `ac` alias diagnostics.
//!
//! PowerShell ships a built-in `ac` alias for `Add-Content` that
//! shadows `ac.exe` in `powershell`/`pwsh`. The probe always sees a
//! fresh shell, so when the project mise config (`mise.toml` or
//! `mise.local.toml`) carries the ac hooks the parent shell may
//! already resolve bare `ac` correctly — report that instead of
//! warning.

use std::path::Path;

use super::Check;
#[cfg(windows)]
use super::{PROBE_TIMEOUT, output_bounded};

/// Probes a fresh `powershell` for the `ac` alias definition and maps
/// it to a check row, factoring in project-local mise hooks.
#[cfg(windows)]
pub(super) fn check() -> Check {
    let hooks = std::env::current_dir().is_ok_and(|cwd| ac_hooks_in_project(&cwd));
    let output = output_bounded(
        std::process::Command::new("powershell").args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "(Get-Alias -Name ac -ErrorAction SilentlyContinue).Definition",
        ]),
        PROBE_TIMEOUT,
    );
    match output {
        Ok(Some(out)) if out.status.success() => {
            let definition = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            alias_check_from_definition(
                if definition.is_empty() {
                    None
                } else {
                    Some(definition.as_str())
                },
                hooks,
            )
        }
        Ok(Some(_)) => Check::warn("ps-alias", "Get-Alias probe failed".to_owned()),
        Ok(None) => Check::warn(
            "ps-alias",
            format!("probe timed out after {}s", PROBE_TIMEOUT.as_secs()),
        ),
        Err(e) => Check::warn("ps-alias", format!("powershell not found ({e})")),
    }
}

/// True when `dir` or an ancestor holds a `mise.toml` or
/// `mise.local.toml` defining the ac enter/leave hooks. Heuristic:
/// the generated hooks always mention `hooks.enter` and `ac.exe`
/// on non-comment lines.
#[cfg(any(windows, test))]
pub(super) fn ac_hooks_in_project(dir: &Path) -> bool {
    dir.ancestors().any(|ancestor| {
        ["mise.toml", "mise.local.toml"].iter().any(|name| {
            std::fs::read_to_string(ancestor.join(name)).is_ok_and(|content| {
                let mut enter = false;
                let mut ac_exe = false;
                for line in content.lines() {
                    let line = line.trim_start();
                    if line.starts_with('#') {
                        continue;
                    }
                    enter |= line.contains("hooks.enter");
                    ac_exe |= line.contains("ac.exe");
                }
                enter && ac_exe
            })
        })
    })
}

/// Maps a `Get-Alias ac` definition to a check row; `None` means no
/// alias. `hooks_present` marks that an ancestor mise config defines
/// the project-local hooks, so the fresh-shell default is mitigated.
/// Split from the probe so the verdict is unit-testable.
#[cfg(any(windows, test))]
pub(super) fn alias_check_from_definition(definition: Option<&str>, hooks_present: bool) -> Check {
    match definition {
        None => Check::ok("ps-alias", "no PowerShell `ac` alias".to_owned()),
        Some("Add-Content") if hooks_present => Check::ok(
            "ps-alias",
            "fresh shells map `ac` to Add-Content; project mise ac hooks are configured".to_owned(),
        ),
        Some(def) => Check::warn(
            "ps-alias",
            format!(
                "new PowerShell sessions map `ac` to {def}, shadowing `ac.exe`; \
                 in a project add the mise hooks from README, or invoke `ac.exe`"
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alias_verdicts() {
        assert!(alias_check_from_definition(None, false).ok);
        assert!(alias_check_from_definition(None, true).ok);
        let warn = alias_check_from_definition(Some("Add-Content"), false);
        assert!(!warn.ok && warn.warn);
        assert!(warn.detail.contains("ac.exe"));
        assert!(warn.detail.contains("mise hooks"));
        // Project hooks mitigate the fresh-shell default: no warning.
        let mitigated = alias_check_from_definition(Some("Add-Content"), true);
        assert!(mitigated.ok && !mitigated.warn);
        assert!(mitigated.detail.contains("hooks"));
        // A non-default alias still warns even with hooks configured.
        assert!(alias_check_from_definition(Some("my-ac"), true).warn);
    }

    #[test]
    fn ac_hooks_detected_in_ancestor_mise_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let nested = dir.path().join("a/b");
        std::fs::create_dir_all(&nested).expect("mkdir");
        assert!(!ac_hooks_in_project(&nested));
        for name in ["mise.toml", "mise.local.toml"] {
            std::fs::write(
                dir.path().join(name),
                "[tools]\n\"github:rebuildup/ac\" = \"2.1.1\"\n",
            )
            .expect("write plain toml");
            assert!(!ac_hooks_in_project(&nested), "{name} pin only");
            std::fs::write(
                dir.path().join(name),
                "[[hooks.enter]]\nshell = \"pwsh\"\nscript = 'Set-Alias ac ac.exe'\n",
            )
            .expect("write hook toml");
            assert!(ac_hooks_in_project(&nested), "{name} hooks");
            // Commented-out hooks must not count as configured.
            std::fs::write(
                dir.path().join(name),
                "# [[hooks.enter]]\n# script = 'Set-Alias ac ac.exe'\n",
            )
            .expect("write commented toml");
            assert!(!ac_hooks_in_project(&nested), "{name} commented");
            std::fs::remove_file(dir.path().join(name)).expect("cleanup");
        }
    }
}
