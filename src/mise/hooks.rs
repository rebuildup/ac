//! PowerShell hook bodies embedded by `ac init --mise`.
//!
//! These are the single machine-verified source of truth for the
//! project-local bare-`ac` integration; README and CI consume the
//! generated `mise.local.toml`, never a hand-copied variant.
//!
//! Locals are `__acHook*`-prefixed: hooks run in the user's session
//! scope, so generic names like `$acExe` could collide with (and be
//! type-coerced by) unrelated session variables.

/// `hooks.enter` script: swap the built-in `ac` → `Add-Content`
/// alias to `ac.exe` only when the pin resolves and `ac.exe` points
/// at the project pin (or the mise shim). Records ownership only
/// after the swap is confirmed.
pub const ENTER_SCRIPT: &str = r#"
$__acHookItem = Get-Alias -Name ac -Scope Global -ErrorAction SilentlyContinue
$__acHookOwner = Get-Variable -Name __AC_HOOK_OWNER -Scope Global -ValueOnly -ErrorAction SilentlyContinue
if ($null -ne $__acHookItem -and $__acHookItem.Definition -eq 'Add-Content' -and
    ($__acHookItem.Options -band [System.Management.Automation.ScopedItemOptions]::Constant) -eq 0 -and
    $null -eq $__acHookOwner) {
    $__acHookExe = Get-Command ac.exe -ErrorAction SilentlyContinue
    $__acHookDataDir = $env:MISE_DATA_DIR
    if (-not $__acHookDataDir -and $env:LOCALAPPDATA) { $__acHookDataDir = Join-Path $env:LOCALAPPDATA 'mise' }
    $__acHookShimPath = if ($__acHookDataDir) { Join-Path $__acHookDataDir 'shims\ac.exe' }
    $__acEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { $__acHookResolved = & mise which ac 2>$null | Select-Object -Last 1 } catch { $__acHookResolved = $null }
    $ErrorActionPreference = $__acEap
    if ($null -ne $__acHookExe -and $null -ne $__acHookResolved -and "$__acHookResolved" -match 'ac\.exe$' -and
        ($__acHookExe.Source -eq $__acHookResolved -or $__acHookExe.Source -eq $__acHookShimPath)) {
        $__acHookPrevDef = $__acHookItem.Definition
        $__acHookPrevOpts = $__acHookItem.Options
        Set-Alias -Name ac -Value 'ac.exe' -Option $__acHookPrevOpts -Force -Scope Global -ErrorAction SilentlyContinue
        if ((Get-Alias -Name ac -Scope Global -ErrorAction SilentlyContinue).Definition -eq 'ac.exe') {
            $global:__AC_HOOK_PREV_DEF = $__acHookPrevDef
            $global:__AC_HOOK_PREV_OPTS = $__acHookPrevOpts
            $global:__AC_HOOK_OWNER = $env:MISE_PROJECT_ROOT
        }
    }
}
"#;

/// `hooks.leave` script: restore the saved alias definition/options
/// when leaving the owning project; always clears hook state.
pub const LEAVE_SCRIPT: &str = r"
$__acHookOwner = Get-Variable -Name __AC_HOOK_OWNER -Scope Global -ValueOnly -ErrorAction SilentlyContinue
if ($__acHookOwner -eq $env:MISE_PROJECT_ROOT) {
    $__acHookCur = Get-Alias -Name ac -Scope Global -ErrorAction SilentlyContinue
    $__acHookPrevDef = Get-Variable -Name __AC_HOOK_PREV_DEF -Scope Global -ValueOnly -ErrorAction SilentlyContinue
    $__acHookPrevOpts = Get-Variable -Name __AC_HOOK_PREV_OPTS -Scope Global -ValueOnly -ErrorAction SilentlyContinue
    if ($null -ne $__acHookCur -and $null -ne $__acHookPrevDef -and
        $__acHookCur.Definition -eq 'ac.exe' -and $__acHookCur.Options -eq $__acHookPrevOpts) {
        Set-Alias -Name ac -Value $__acHookPrevDef -Option $__acHookPrevOpts -Force -Scope Global
    }
    Remove-Variable -Name __AC_HOOK_OWNER, __AC_HOOK_PREV_DEF, __AC_HOOK_PREV_OPTS -Scope Global -Force -ErrorAction SilentlyContinue
}
";
