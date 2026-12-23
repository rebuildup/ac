#requires -Version 7.0
# Mechanical verification for the README "Windows PowerShell で裸の ac を使う"
# mise enter/leave hooks. Runs on windows-latest under pwsh (PowerShell 7):
# bootstraps an isolated mise, pins github:rebuildup/ac, then drives
# `mise hook-env -s pwsh` exactly like an activated prompt would and
# asserts alias swap/restore plus pin-resolution guards.
param(
    [string]$MiseVersion = '2026.12.15',
    [string]$WorkRoot = "$env:RUNNER_TEMP\ac-hook-verify",
    [string]$AcVersion = '2.1.1',
    [string]$OtherVersion = '2.1.0',
    [string]$MissingVersion = '9.9.9'
)
$ErrorActionPreference = 'Stop'
$failures = 0
function Check($name, $cond) {
    if ($cond) { Write-Output "PASS $name" } else { Write-Output "FAIL $name"; $script:failures++ }
}
function Invoke-NativeQuiet([string]$Exe, [string[]]$ArgList) {
    $eap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { & $Exe @ArgList 2>$null } finally { $ErrorActionPreference = $eap }
}

# --- bootstrap mise (pinned release binary, isolated data dir) ---
$miseBin = Join-Path $WorkRoot 'mise-bin'
$miseExe = Join-Path $miseBin 'mise.exe'
New-Item -ItemType Directory -Force $WorkRoot, $miseBin | Out-Null
if (-not (Test-Path $miseExe)) {
    $asset = "https://github.com/jdx/mise/releases/download/v$MiseVersion/mise-v$MiseVersion-windows-x64.exe"
    Invoke-WebRequest -Uri $asset -OutFile "$WorkRoot\mise-download.exe"
    Move-Item -Force "$WorkRoot\mise-download.exe" $miseExe
}
$MiseExe = $miseExe
$env:PATH = "$miseBin;$env:PATH"
$env:MISE_DATA_DIR = Join-Path $WorkRoot 'mise-data'
$env:MISE_PWSH_CHPWD_WARNING = '0'

function Invoke-MiseQuiet([string[]]$ArgList) { Invoke-NativeQuiet $MiseExe $ArgList }
# dot-sourced so hook-env output is evaluated at script scope, like a prompt
$UpdateMiseEnv = {
    $eap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $code = & $MiseExe hook-env -s pwsh 2>$null | Out-String
        if ($code) { Invoke-Expression $code }
    } finally { $ErrorActionPreference = $eap }
}
function Ac-AliasDef { (Get-Alias -Name ac -Scope Global -ErrorAction SilentlyContinue).Definition }

# keep in sync with the README snippet in README.md
$hookToml = @'
[[hooks.enter]]
shell = "pwsh"
script = '''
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
'''

[[hooks.leave]]
shell = "pwsh"
script = '''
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
'''
'@

function New-Project($name, $version) {
    $dir = Join-Path $WorkRoot $name
    New-Item -ItemType Directory -Force $dir | Out-Null
    $toml = "[tools]`n`"github:rebuildup/ac`" = `"$version`"`n`n" + $hookToml
    Set-Content -LiteralPath (Join-Path $dir 'mise.toml') -Value $toml -Encoding utf8
    return $dir
}

# --- positive: pinned + installed project ---
$projA = New-Project 'proj-a' $AcVersion
Push-Location $projA
Invoke-MiseQuiet @('trust', 'mise.toml') | Out-Null
Invoke-MiseQuiet @('install') | Out-Null
Pop-Location

Set-Location $projA
. $UpdateMiseEnv
Check 'enter swaps alias to ac.exe' ((Ac-AliasDef) -eq 'ac.exe')
$ver = (Invoke-NativeQuiet 'ac' @('--version') | Out-String).Trim()
Check "bare ac resolves project pin ($ver)" ($ver -eq "ac $AcVersion")
$doc = (Invoke-NativeQuiet 'ac' @('doctor') | Out-String)
# proj-a is not an ac workspace, so doctor may exit non-zero; what
# matters is that it emits the ps-alias row at all
Check 'ac doctor emits ps-alias row' ($doc -match 'ps-alias')
# the published pin still ships the old ps-alias warning; this branch's
# doctor must report the project hooks instead
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$docNew = (Invoke-NativeQuiet 'cargo' @(
    'run', '--quiet', '--manifest-path', (Join-Path $repoRoot 'Cargo.toml'), '--', 'doctor'
) | Out-String)
Check 'new doctor ps-alias reports project hooks' ($docNew -match 'ps-alias' -and $docNew -match 'hooks are configured')

# --- leave restores ---
Set-Location $WorkRoot
. $UpdateMiseEnv
Check 'leave restores Add-Content' ((Ac-AliasDef) -eq 'Add-Content')
$owner = Get-Variable -Name __AC_HOOK_OWNER -Scope Global -ValueOnly -ErrorAction SilentlyContinue
Check 'hook state cleared' ($null -eq $owner)

# --- re-entry ---
Set-Location $projA
. $UpdateMiseEnv
Check 're-entry swaps again' ((Ac-AliasDef) -eq 'ac.exe')
Set-Location $WorkRoot
. $UpdateMiseEnv

# --- negative 1: pin not installed + foreign ac.exe earlier in PATH ---
$projB = New-Project 'proj-b' $MissingVersion
$fakeBin = Join-Path $WorkRoot 'fakebin'
New-Item -ItemType Directory -Force $fakeBin | Out-Null
$realAc = (Invoke-MiseQuiet @('which', 'ac') | Out-String).Trim()
if (-not $realAc) { Push-Location $projA; $realAc = (Invoke-MiseQuiet @('which', 'ac') | Out-String).Trim(); Pop-Location }
Copy-Item -LiteralPath $realAc (Join-Path $fakeBin 'ac.exe') -Force
$env:PATH = "$fakeBin;$env:PATH"
Set-Location $projB
Invoke-MiseQuiet @('trust', 'mise.toml') | Out-Null
. $UpdateMiseEnv
Check 'uninstalled pin + foreign ac.exe: alias untouched' ((Ac-AliasDef) -eq 'Add-Content')
$owner = Get-Variable -Name __AC_HOOK_OWNER -Scope Global -ValueOnly -ErrorAction SilentlyContinue
Check 'uninstalled pin: no owner state' ($null -eq $owner)
Set-Location $WorkRoot
. $UpdateMiseEnv
$env:PATH = ($env:PATH -split ';' | Where-Object { $_ -ne $fakeBin }) -join ';'

# --- pin precedence: project pin wins over foreign ac.exe on PATH ---
$projC = New-Project 'proj-c' $OtherVersion
Push-Location $projC
Invoke-MiseQuiet @('trust', 'mise.toml') | Out-Null
Invoke-MiseQuiet @('install') | Out-Null
Pop-Location
$env:PATH = "$fakeBin;$env:PATH"
Set-Location $projC
. $UpdateMiseEnv
Check 'foreign ac.exe + pinned project: alias swaps' ((Ac-AliasDef) -eq 'ac.exe')
$verC = (Invoke-NativeQuiet 'ac' @('--version') | Out-String).Trim()
Check "bare ac resolves project pin not foreign exe ($verC)" ($verC -eq "ac $OtherVersion")
Set-Location $WorkRoot
. $UpdateMiseEnv
$env:PATH = ($env:PATH -split ';' | Where-Object { $_ -ne $fakeBin }) -join ';'

Write-Output "RESULT failures=$failures"
exit $failures
