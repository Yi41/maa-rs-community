<#
  maa-rs release check (definition only until run on Win11).
  Usage: powershell -ExecutionPolicy Bypass -File scripts\windows\release-check.ps1 [-Bundle] [-SkipVendor]
  Exits non-zero at the first failing step and prints the step name. Read-only checks for
  long paths / env vars: it never edits the registry or global git config.
#>
param([switch]$Bundle, [switch]$SkipVendor)
$ErrorActionPreference = 'Continue'
$root = Resolve-Path (Join-Path $PSScriptRoot '..\..')
Set-Location $root
if (-not $env:CARGO_BUILD_JOBS) { $env:CARGO_BUILD_JOBS = '4' }

function Step([string]$name, [scriptblock]$body) {
  Write-Host "==> $name"
  & $body
  if ($LASTEXITCODE -ne 0) {
    Write-Host "[release-check] FAILED: $name (exit $LASTEXITCODE)"
    exit $LASTEXITCODE
  }
}

# --- environment (warn only) ---
$lp = (Get-ItemProperty -Path 'HKLM:\SYSTEM\CurrentControlSet\Control\FileSystem' -Name LongPathsEnabled -ErrorAction SilentlyContinue).LongPathsEnabled
if ($lp -ne 1) { Write-Host "[warn] LongPathsEnabled is not 1 (see docs/release/reproducible-build.md 2)" }
$gl = (& git config --get core.longpaths) 2>$null
if ($gl -ne 'true') { Write-Host "[warn] git core.longpaths is not true" }
foreach ($v in 'LIBCLANG_PATH', 'OPENCV_INCLUDE_PATHS', 'OPENCV_LINK_PATHS', 'OPENCV_LINK_LIBS') {
  if (-not (Test-Path "env:$v")) { Write-Host "[warn] $v is not set" }
}
if ($env:ORT_LIB_LOCATION) { Write-Host "[warn] ORT_LIB_LOCATION is set; Windows must use the ort download-binaries static path" }

Step 'fmt' { cargo fmt --all -- --check }
Step 'clippy' { cargo clippy --workspace --all-targets -- -D warnings }
Step 'test' { cargo test --workspace }
Step 'schemas --check' { cargo run -q -p xtask -- schemas --check }
Step 'hash-manifest --check' { cargo run -q -p xtask -- hash-manifest --check }
Step 'replay lint (frozen fault fixture)' { cargo run -q -p xtask -- replay --trace testdata\fault_runs\startup_fail_trace.json --lint-only }
if (-not $SkipVendor) {
  Step 'validate-resource' { cargo run -q -p xtask -- validate-resource --json }
  Step 'ocr-eval' { cargo run -q -p xtask -- ocr-eval }
}
Push-Location apps\desktop\src-tauri
if ($Bundle) {
  Step 'tauri bundle' { cargo tauri build }
} else {
  Step 'desktop build' { cargo build }
}
Pop-Location
Write-Host "[release-check] all steps passed"
exit 0
