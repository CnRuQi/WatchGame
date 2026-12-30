param(
    [switch]$InstallLocal
)

$ErrorActionPreference = "Stop"

$RepoRoot = Split-Path -Parent $PSScriptRoot
$TargetDir = Join-Path $env:TEMP "wg-target-release"
$DistDir = Join-Path $RepoRoot "dist"
$BuiltExe = Join-Path $TargetDir "release\WatchGame.exe"
$DistExe = Join-Path $DistDir "WatchGame.exe"

Write-Host "Building WatchGame release binary..."
Write-Host "  CARGO_TARGET_DIR = $TargetDir"

$env:CARGO_TARGET_DIR = $TargetDir
Push-Location $RepoRoot
try {
    cargo build --release
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release failed with exit code $LASTEXITCODE"
    }
}
finally {
    Pop-Location
}

if (-not (Test-Path $BuiltExe)) {
    throw "Expected binary not found: $BuiltExe"
}

New-Item -ItemType Directory -Path $DistDir -Force | Out-Null
Copy-Item -Path $BuiltExe -Destination $DistExe -Force

$Item = Get-Item $DistExe
$Hash = (Get-FileHash -Path $DistExe -Algorithm SHA256).Hash

Write-Host ""
Write-Host "Release artifact updated:"
Write-Host "  Path   : $($Item.FullName)"
Write-Host "  Size   : $($Item.Length) bytes ($([Math]::Round($Item.Length / 1MB, 2)) MB)"
Write-Host "  SHA256 : $Hash"

if ($InstallLocal) {
    $LocalDir = Join-Path $env:LOCALAPPDATA "WatchGame"
    $LocalExe = Join-Path $LocalDir "WatchGame.exe"
    New-Item -ItemType Directory -Path $LocalDir -Force | Out-Null
    Copy-Item -Path $DistExe -Destination $LocalExe -Force
    Write-Host ""
    Write-Host "Installed to Medium-IL directory:"
    Write-Host "  $LocalExe"
}
