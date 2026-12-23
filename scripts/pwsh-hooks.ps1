#requires -Version 7.0
# Mechanical verification for `ac init --mise`: it must write the
# ac pin into mise.toml and the managed PowerShell enter/leave hooks
# into mise.local.toml, and a standard `mise trust` + `mise install`
# must then deliver a working bare `ac`. Runs on windows-latest under
# pwsh (PowerShell 7): builds the candidate ac, bootstraps an isolated
# mise, then drives `mise hook-env -s pwsh` exactly like an activated
# prompt would and asserts alias swap/restore plus pin-resolution
# guards.
param(
    [string]$MiseVersion = '2026.12.15',
    [string]$WorkRoot = "$env:RUNNER_TEMP\ac-hook-verify",
    [string]$AcBin = '',
    [string]$AcVersion = '2.1.1',
    [string]$OtherVersion = '2.1.0',
    [string]$MissingVersion = '9.9.9'
)
$ErrorActionPreference = 'Stop'
$failures = 0
function Check($name, $cond) {
    # Write-Host keeps the success stream clean so functions like
    # New-Project can return values without capturing check output.
    if ($cond) { Write-Host "PASS $name" } else { Write-Host "FAIL $name"; $script:failures++ }
}
function Invoke-NativeQuiet([string]$Exe, [string[]]$ArgList) {
    $eap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { & $Exe @ArgList 2>$null } finally { $ErrorActionPreference = $eap }
}

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $AcBin) { $AcBin = Join-Path $repoRoot 'target\debug\ac.exe' }
if (-not (Test-Path $AcBin)) {
    Push-Location $repoRoot
    try { cargo build --quiet } finally { Pop-Location }
}
$binVersion = ((Invoke-NativeQuiet $AcBin @('--version')) | Out-String).Trim() -replace '^ac ', ''
Check "candidate ac reports version ($binVersion)" ($binVersion -match '^\d+\.\d+\.\d+')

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

# New-Project runs the real `ac init --mise` to produce mise.toml +
# mise.local.toml, asserts the generated contract, then re-pins to a
# published (or deliberately missing) version by editing the pin line
# in mise.toml — the same byte-level result `mise use` produces — so
# hook behavior is verified against released ac builds regardless of
# the candidate's own version.
function New-Project($name, $pinVersion) {
    $dir = Join-Path $WorkRoot $name
    New-Item -ItemType Directory -Force $dir | Out-Null
    Invoke-NativeQuiet $AcBin (@('init', '--mise', $dir)) | Out-Null
    $tomlPath = Join-Path $dir 'mise.toml'
    $localPath = Join-Path $dir 'mise.local.toml'
    Check "$name : mise.toml generated" (Test-Path $tomlPath)
    Check "$name : mise.local.toml generated" (Test-Path $localPath)
    $toml = Get-Content -LiteralPath $tomlPath -Raw
    Check "$name : generated pin is candidate version" ($toml -match [regex]::Escape("`"github:rebuildup/ac`" = `"$binVersion`""))
    Check "$name : mise.toml carries no hook region" ($toml -notmatch '>>> ac mise hooks' -and $toml -notmatch '\[\[hooks\.enter\]\]')
    $local = Get-Content -LiteralPath $localPath -Raw
    Check "$name : generated managed hook region" ($local -match '>>> ac mise hooks' -and $local -match '\[\[hooks\.enter\]\]' -and $local -match '\[\[hooks\.leave\]\]')
    $genPin = "`"github:rebuildup/ac`" = `"$binVersion`""
    $newPin = "`"github:rebuildup/ac`" = `"$pinVersion`""
    $toml = $toml.Replace($genPin, $newPin)
    Set-Content -LiteralPath $tomlPath -Value $toml -Encoding utf8 -NoNewline
    $toml = Get-Content -LiteralPath $tomlPath -Raw
    Check "$name : requested pin written" ($toml -match [regex]::Escape($newPin))
    $local = Get-Content -LiteralPath $localPath -Raw
    Check "$name : managed hooks survive re-pin" ($local -match '>>> ac mise hooks' -and $local -match '\[\[hooks\.enter\]\]')
    return $dir
}

# --- positive: pinned + installed project ---
$projA = New-Project 'proj-a' $AcVersion
# `mise use` must keep working on the pin in mise.toml while the
# managed hooks stay untouched in mise.local.toml
Push-Location $projA
Invoke-MiseQuiet @('use', "github:rebuildup/ac@$OtherVersion") | Out-Null
$tomlA = Get-Content -LiteralPath (Join-Path $projA 'mise.toml') -Raw
Check 'proj-a : mise use rewrote pin' ($tomlA -match [regex]::Escape("`"github:rebuildup/ac`" = `"$OtherVersion`""))
$localA = Get-Content -LiteralPath (Join-Path $projA 'mise.local.toml') -Raw
Check 'proj-a : mise use left local hooks alone' ($localA -match '>>> ac mise hooks' -and $localA -match '\[\[hooks\.enter\]\]')
Invoke-MiseQuiet @('use', "github:rebuildup/ac@$AcVersion") | Out-Null
Pop-Location
$tomlA = Get-Content -LiteralPath (Join-Path $projA 'mise.toml') -Raw
Check 'proj-a : pin restored after mise use' ($tomlA -match [regex]::Escape("`"github:rebuildup/ac`" = `"$AcVersion`""))
$localA = Get-Content -LiteralPath (Join-Path $projA 'mise.local.toml') -Raw
Check 'proj-a : hooks still present after restore' ($localA -match '>>> ac mise hooks')
Push-Location $projA
Invoke-MiseQuiet @('trust') | Out-Null
Invoke-MiseQuiet @('install') | Out-Null
Pop-Location

Set-Location $projA
# Regression guard: hook locals must not collide with session
# variables (a typed `$acExe` used to get overwritten and coerced,
# silently disabling the swap).
$acExe = 'sentinel'
$acItem = 'sentinel'
. $UpdateMiseEnv
Check 'enter swaps alias to ac.exe' ((Ac-AliasDef) -eq 'ac.exe')
Check 'hook leaves colliding session vars untouched' ($acExe -eq 'sentinel' -and $acItem -eq 'sentinel')
$ver = (Invoke-NativeQuiet 'ac' @('--version') | Out-String).Trim()
Check "bare ac resolves project pin ($ver)" ($ver -eq "ac $AcVersion")
$doc = (Invoke-NativeQuiet 'ac' @('doctor') | Out-String)
# proj-a is not an ac workspace, so doctor may exit non-zero; what
# matters is that it emits the ps-alias row at all
Check 'ac doctor emits ps-alias row' ($doc -match 'ps-alias')
# the published pin still ships the old ps-alias warning; this branch's
# doctor must report the project hooks instead
$docNew = (Invoke-NativeQuiet $AcBin @('doctor') | Out-String)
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
Invoke-MiseQuiet @('trust') | Out-Null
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
Invoke-MiseQuiet @('trust') | Out-Null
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
