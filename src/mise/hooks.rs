//! PowerShell hook bodies embedded by `ac init --mise`.
//!
//! These are the single machine-verified source of truth for the
//! project-local bare-`ac` integration; README and CI consume the
//! generated `mise.toml`, never a hand-copied variant.

/// `hooks.enter` script: swap the built-in `ac` → `Add-Content`
/// alias to `ac.exe` only when the pin resolves and `ac.exe` points
/// at the project pin (or the mise shim). Records ownership only
/// after the swap is confirmed.
pub const ENTER_SCRIPT: &str = r#"
$acItem = Get-Alias -Name ac -Scope Global -ErrorAction SilentlyContinue
$owner = Get-Variable -Name __AC_HOOK_OWNER -Scope Global -ValueOnly -ErrorAction SilentlyContinue
if ($null -ne $acItem -and $acItem.Definition -eq 'Add-Content' -and
    ($acItem.Options -band [System.Management.Automation.ScopedItemOptions]::Constant) -eq 0 -and
    $null -eq $owner) {
    $acExe = Get-Command ac.exe -ErrorAction SilentlyContinue
    $dataDir = $env:MISE_DATA_DIR
    if (-not $dataDir -and $env:LOCALAPPDATA) { $dataDir = Join-Path $env:LOCALAPPDATA 'mise' }
    $shimPath = if ($dataDir) { Join-Path $dataDir 'shims\ac.exe' }
    $__acEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { $resolved = & mise which ac 2>$null | Select-Object -Last 1 } catch { $resolved = $null }
    $ErrorActionPreference = $__acEap
    if ($null -ne $acExe -and $null -ne $resolved -and "$resolved" -match 'ac\.exe$' -and
        ($acExe.Source -eq $resolved -or $acExe.Source -eq $shimPath)) {
        $prevDef = $acItem.Definition
        $prevOpts = $acItem.Options
        Set-Alias -Name ac -Value 'ac.exe' -Option $prevOpts -Force -Scope Global -ErrorAction SilentlyContinue
        if ((Get-Alias -Name ac -Scope Global -ErrorAction SilentlyContinue).Definition -eq 'ac.exe') {
            $global:__AC_HOOK_PREV_DEF = $prevDef
            $global:__AC_HOOK_PREV_OPTS = $prevOpts
            $global:__AC_HOOK_OWNER = $env:MISE_PROJECT_ROOT
        }
    }
}
"#;

/// `hooks.leave` script: restore the saved alias definition/options
/// when leaving the owning project; always clears hook state.
pub const LEAVE_SCRIPT: &str = r"
$owner = Get-Variable -Name __AC_HOOK_OWNER -Scope Global -ValueOnly -ErrorAction SilentlyContinue
if ($owner -eq $env:MISE_PROJECT_ROOT) {
    $cur = Get-Alias -Name ac -Scope Global -ErrorAction SilentlyContinue
    $prevDef = Get-Variable -Name __AC_HOOK_PREV_DEF -Scope Global -ValueOnly -ErrorAction SilentlyContinue
    $prevOpts = Get-Variable -Name __AC_HOOK_PREV_OPTS -Scope Global -ValueOnly -ErrorAction SilentlyContinue
    if ($null -ne $cur -and $null -ne $prevDef -and
        $cur.Definition -eq 'ac.exe' -and $cur.Options -eq $prevOpts) {
        Set-Alias -Name ac -Value $prevDef -Option $prevOpts -Force -Scope Global
    }
    Remove-Variable -Name __AC_HOOK_OWNER, __AC_HOOK_PREV_DEF, __AC_HOOK_PREV_OPTS -Scope Global -Force -ErrorAction SilentlyContinue
}
";
