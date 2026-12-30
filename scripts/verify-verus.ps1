param(
    [string]$TargetFile = "crates/mi-core/src/verified.rs",
    [switch]$LargePages,
    [switch]$TightSmallBins
)

$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")

$VerusExe = $env:VERUS_BIN
if ([string]::IsNullOrWhiteSpace($VerusExe)) {
    $cmd = Get-Command verus -ErrorAction SilentlyContinue
    if ($cmd) {
        $VerusExe = $cmd.Source
    } elseif (Test-Path "C:\Dev\dungeon-rpg\tools\verus\verus.exe") {
        $VerusExe = "C:\Dev\dungeon-rpg\tools\verus\verus.exe"
    }
}

if ([string]::IsNullOrWhiteSpace($VerusExe) -or -not (Test-Path $VerusExe)) {
    Write-Error "ERROR: 'verus' no esta instalado o no se encontro en PATH ni en C:\Dev\dungeon-rpg\tools\verus\verus.exe."
    exit 1
}

Push-Location $RepoRoot
try {
    $vArgs = @(
        "--no-cheating",
        "--no-external-by-default",
        "-V", "spinoff-all",
        "--rlimit", "10",
        "-D", "warnings",
        "-V", "check-api-safety",
        "--crate-type=lib",
        $TargetFile
    )
    Write-Host "=== VERUS (STRICT): $TargetFile ===" -ForegroundColor Cyan
    if ($LargePages) { $vArgs += @("--cfg", 'feature="large-pages"') }
    if ($TightSmallBins) { $vArgs += @("--cfg", 'feature="tight-small-bins"') }
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    $out = & $VerusExe @vArgs 2>&1
    $rc = $LASTEXITCODE
    $ErrorActionPreference = $prevEap
    $out | ForEach-Object { Write-Host $_ }
    if ($rc -ne 0) {
        Write-Host "FAILED: $TargetFile (exit code $rc)" -ForegroundColor Red
        exit $rc
    }
    $joined = ($out -join "`n")
    if ($joined -notmatch 'verification results::\s+[1-9]\d*\s+verified,\s+0\s+errors') {
        Write-Host "FAILED (no verified items or non-zero errors): $TargetFile" -ForegroundColor Red
        exit 1
    }
    Write-Host "VERUS_STRICT_OK: $TargetFile" -ForegroundColor Green
    exit 0
} finally {
    Pop-Location
}
