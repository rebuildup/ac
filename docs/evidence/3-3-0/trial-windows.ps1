param(
    [Parameter(Mandatory)]
    [ValidateRange(1, [long]::MaxValue)]
    [long] $RunId,

    [Parameter(Mandatory)]
    [ValidatePattern('^[0-9a-f]{40}$')]
    [string] $Commit,

    [string] $TrialRoot = (Join-Path $PWD '.tmp/runs/atc-trial'),

    [switch] $VerifyOnly
)

$ErrorActionPreference = 'Stop'
$repo = 'rebuildup/atc'
$target = 'x86_64-pc-windows-msvc'
$download = Join-Path $TrialRoot $Commit
$archiveName = "atc-$Commit-$target.zip"

$runJson = gh run view $RunId -R $repo --json headSha,conclusion
if ($LASTEXITCODE -ne 0) { throw 'Unable to read the Actions run.' }
$run = $runJson | ConvertFrom-Json
if ($run.headSha -ne $Commit -or $run.conclusion -ne 'success') {
    throw "Expected successful build $Commit in Actions run $RunId."
}

New-Item -ItemType Directory -Force $download | Out-Null
$archive = Join-Path $download $archiveName
$checksums = Join-Path $download 'sums.txt'
if (!(Test-Path -LiteralPath $archive) -or !(Test-Path -LiteralPath $checksums)) {
    gh run download $RunId -R $repo -n "atc-candidate-$Commit-$target" -D $download
    if ($LASTEXITCODE -ne 0) { throw 'Artifact download failed.' }
}
$line = (Get-Content -LiteralPath $checksums -Raw).Trim()
$pattern = '^([0-9a-fA-F]{64})\s+\*?' + [regex]::Escape($archiveName) + '$'
$parsed = [regex]::Match($line, $pattern)
if (!$parsed.Success) { throw "Invalid checksum entry for $archiveName." }
$actual = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash
if ($actual -ne $parsed.Groups[1].Value) { throw "Checksum mismatch for $archiveName." }

$binDir = Join-Path $download 'bin'
Expand-Archive -LiteralPath $archive -DestinationPath $binDir -Force
$exe = (Get-Item -LiteralPath (Join-Path $binDir 'atc.exe')).FullName
Write-Output "Verified $Commit ($actual)"
Write-Output $exe
if ($VerifyOnly) { return }

$previousPath = $env:PATH
$env:PATH = (Split-Path -Parent $exe) + [IO.Path]::PathSeparator + $previousPath
try {
    $resolved = Get-Command atc
    if ($resolved.CommandType -ne 'Application' -or $resolved.Source -ne $exe) {
        throw "PowerShell resolves atc to $($resolved.Source). Invoke $exe explicitly."
    }
    & atc --version
    if ($LASTEXITCODE -ne 0) { throw 'The trial binary could not start.' }
} catch {
    $env:PATH = $previousPath
    throw
}
