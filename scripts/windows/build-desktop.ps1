<#
  Rebuild maa-desktop.exe when its embedded frontend / Rust shell is newer than the exe,
  so manual acceptance never runs a stale GUI. PS 5.1 compatible; no 2>&1 + Stop pitfalls.
  Usage:  powershell -ExecutionPolicy Bypass -File scripts\windows\build-desktop.ps1 [-Release] [-Force] [-Run]
  Status: written without a Windows host; definition only until run on Win11.
#>
param([switch]$Release, [switch]$Force, [switch]$Run)
$ErrorActionPreference = 'Continue'
$root = Resolve-Path (Join-Path $PSScriptRoot '..\..')
$tauri = Join-Path $root 'apps\desktop\src-tauri'
$buildProfile = if ($Release) { 'release' } else { 'debug' }
$exe = Join-Path $tauri "target\$buildProfile\maa-desktop.exe"

$inputs = @()
$inputs += Get-ChildItem -Recurse -File (Join-Path $root 'apps\desktop\src')
$inputs += Get-ChildItem -Recurse -File (Join-Path $tauri 'src')
$inputs += Get-Item (Join-Path $tauri 'Cargo.toml'), (Join-Path $tauri 'tauri.conf.json')
$newest = ($inputs | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1)

$stale = $Force -or -not (Test-Path $exe)
if (-not $stale) {
  $exeTime = (Get-Item $exe).LastWriteTimeUtc
  if ($newest.LastWriteTimeUtc -gt $exeTime) { $stale = $true }
}

if ($stale) {
  Write-Host "[build-desktop] rebuilding ($buildProfile): newest input $($newest.FullName) @ $($newest.LastWriteTimeUtc.ToString('o'))"
  Push-Location $tauri
  if ($Release) { & cargo build --release } else { & cargo build }
  $code = $LASTEXITCODE
  Pop-Location
  if ($code -ne 0) { Write-Host "[build-desktop] cargo build failed with exit code $code"; exit $code }
} else {
  Write-Host "[build-desktop] exe is up to date"
}

$exeItem = Get-Item $exe
$hash = (Get-FileHash -Algorithm SHA256 (Join-Path $root 'apps\desktop\src\main.js')).Hash.Substring(0, 12).ToLower()
Write-Host "[build-desktop] exe      : $($exeItem.FullName)"
Write-Host "[build-desktop] exe time : $($exeItem.LastWriteTimeUtc.ToString('o'))"
Write-Host "[build-desktop] main.js sha256 prefix: $hash"
if ($Run) { Start-Process -FilePath $exeItem.FullName }
exit 0
