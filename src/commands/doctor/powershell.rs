//! Windows PowerShell `ac` alias diagnostics.
//!
//! PowerShell ships a built-in `ac` alias for `Add-Content` that
//! shadows `ac.exe` in `powershell`/`pwsh`. ac cannot change the
//! parent shell, so the check only reports the fact and the
//! distribution-agnostic remedies (`ac.exe`, a profile alias).

use super::Check;
#[cfg(windows)]
use super::{PROBE_TIMEOUT, output_bounded};

/// Probes a fresh `powershell` for the `ac` alias definition and
/// maps it to a check row.
#[cfg(windows)]
pub(super) fn check() -> Check {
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
            alias_check_from_definition(if definition.is_empty() {
                None
            } else {
                Some(definition.as_str())
            })
        }
        Ok(Some(_)) => Check::warn("ps-alias", "Get-Alias probe failed".to_owned()),
        Ok(None) => Check::warn(
            "ps-alias",
            format!("probe timed out after {}s", PROBE_TIMEOUT.as_secs()),
        ),
        Err(e) => Check::warn("ps-alias", format!("powershell not found ({e})")),
    }
}

/// Maps a `Get-Alias ac` definition to a check row; `None` means no
/// alias. Split from the probe so the verdict is unit-testable.
#[cfg(any(windows, test))]
pub(super) fn alias_check_from_definition(definition: Option<&str>) -> Check {
    match definition {
        None => Check::ok("ps-alias", "no PowerShell `ac` alias".to_owned()),
        Some(def) => Check::warn(
            "ps-alias",
            format!(
                "PowerShell alias `ac` = {def} shadows `ac.exe`; \
                 invoke `ac.exe`, or add `Set-Alias ac ac.exe` to your PowerShell profile"
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alias_verdicts() {
        assert!(alias_check_from_definition(None).ok);
        let warn = alias_check_from_definition(Some("Add-Content"));
        assert!(!warn.ok && warn.warn);
        assert!(warn.detail.contains("ac.exe"));
        assert!(warn.detail.contains("profile"));
        // A user-defined alias warns the same way — it still shadows
        // `ac.exe` resolution.
        assert!(alias_check_from_definition(Some("my-ac")).warn);
    }
}
