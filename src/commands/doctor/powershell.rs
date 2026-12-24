//! Windows PowerShell `ac` alias diagnostics.
//!
//! PowerShell ships a built-in `ac` alias for `Add-Content` that
//! shadows `ac.exe` in `powershell`/`pwsh`. The check probes a fresh
//! `-NoProfile` process only: it reports what a new session would
//! resolve, not the state of the session ac was launched from, which
//! ac cannot inspect. ac never modifies the parent shell, so the
//! check only reports the fact and names provisional workarounds
//! (`ac.exe`, a user-owned profile alias).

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
/// alias. The verdict always states the probe is a fresh `-NoProfile`
/// session and that the parent session was not inspected. Split from
/// the probe so the verdict is unit-testable.
#[cfg(any(windows, test))]
pub(super) fn alias_check_from_definition(definition: Option<&str>) -> Check {
    const SCOPE: &str = "fresh PowerShell (-NoProfile) probe; the session ac runs in is unchecked";
    match definition {
        None => Check::ok("ps-alias", format!("no `ac` alias in a {SCOPE}")),
        Some(def) => Check::warn(
            "ps-alias",
            format!(
                "fresh PowerShell maps `ac` to {def}, shadowing `ac.exe` \
                 ({SCOPE}); invoke `ac.exe`, or set a profile alias yourself"
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alias_verdicts() {
        let ok = alias_check_from_definition(None);
        assert!(ok.ok);
        assert!(ok.detail.contains("fresh PowerShell"));
        assert!(ok.detail.contains("unchecked"));
        let warn = alias_check_from_definition(Some("Add-Content"));
        assert!(!warn.ok && warn.warn);
        assert!(warn.detail.contains("Add-Content"));
        assert!(warn.detail.contains("ac.exe"));
        assert!(warn.detail.contains("unchecked"));
        // A user-defined alias warns the same way — it still shadows
        // `ac.exe` resolution.
        assert!(alias_check_from_definition(Some("my-ac")).warn);
    }
}
