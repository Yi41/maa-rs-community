#requires -Version 5.1
<#
.SYNOPSIS
  M0 verification helper for Win11: builds, tests, checks schemas/resource/OCR, builds the
  Tauri 2 shell, and runs automated daemon lifecycle / discovery / token / restart-reattach
  checks with the real maad.exe + maa.exe binaries.

.DESCRIPTION
  Windows PowerShell 5.1 compatible: native commands are run through Invoke-Native /
  Run-ToFile, which temporarily switch $ErrorActionPreference to 'Continue' so that stderr
  progress lines from cargo/git (e.g. "Updating rsproxy-sparse index") are logged as normal
  text instead of raising a terminating NativeCommandError. Exit codes are the single source
  of truth.

  Run from anywhere (repo root is derived from $PSScriptRoot):
      powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m0.ps1
      powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m0.ps1 -SkipEval
      powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m0.ps1 -SkipDesktopBuild

  All output is appended to artifacts\windows-m0\verify-m0.log. Machine-readable outputs:
    artifacts\windows-m0\status-1.json, status-2.json, resource-info.json, daemon-1.json,
    daemon-2.json (contains token - do not share publicly), lifecycle-summary.json.

  Recommended Windows environment (verified on Win11, see docs\acceptance\windows-m0-checklist.md):
    CARGO_BUILD_JOBS=4  (full parallelism can crash rustc with 0xc0000005 during read-after-link)
    LIBCLANG_PATH, OPENCV_INCLUDE_PATHS, OPENCV_LINK_PATHS, OPENCV_LINK_LIBS, PATH (LLVM + OpenCV)
#>
[CmdletBinding()]
param(
    [string]$Resource = "",
    [switch]$SkipTests,
    [switch]$SkipEval,
    [switch]$SkipDesktopBuild
)

$ErrorActionPreference = "Stop"
$Root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
Set-Location $Root
# Decode native (UTF-8) output as UTF-8; the default ANSI code page corrupts non-ASCII output.
try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false) } catch {}
$OutputEncoding = New-Object System.Text.UTF8Encoding($false)
if (-not $Resource) { $Resource = Join-Path $Root "vendor\MaaAssistantArknights\resource" }
$Art = Join-Path $Root "artifacts\windows-m0"
New-Item -ItemType Directory -Force -Path $Art | Out-Null
$Log = Join-Path $Art "verify-m0.log"
Remove-Item $Log -ErrorAction SilentlyContinue

function Log([string]$msg) {
    $line = "[{0}] {1}" -f (Get-Date -Format "HH:mm:ss"), $msg
    Write-Host $line
    Add-Content -Path $Log -Value $line -Encoding UTF8
}
function Fail([string]$msg) {
    Log "FAIL: $msg"
    exit 1
}

# Run a native command and capture stdout+stderr without letting PS 5.1 turn stderr lines into
# terminating NativeCommandError records. Returns @{ ExitCode = <int>; Lines = <string[]> }.
function Invoke-Native([string]$exe, [string[]]$cmdArgs) {
    if (-not (Get-Command $exe -ErrorAction SilentlyContinue)) {
        return (New-Object psobject -Property @{ ExitCode = 127; Lines = @("command not found: $exe") })
    }
    $prev = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    $raw = $null
    $code = $null
    try {
        $raw = & $exe @cmdArgs 2>&1
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prev
    }
    if ($null -eq $code) { $code = 1 }
    $lines = @()
    foreach ($item in @($raw)) {
        if ($item -is [System.Management.Automation.ErrorRecord]) { $lines += $item.ToString() }
        else { $lines += [string]$item }
    }
    return (New-Object psobject -Property @{ ExitCode = [int]$code; Lines = $lines })
}

function Run([string]$name, [string]$exe, [string[]]$cmdArgs) {
    Log "==> $name :: $exe $($cmdArgs -join ' ')"
    $r = Invoke-Native $exe $cmdArgs
    foreach ($line in @($r.Lines)) { Write-Host $line; Add-Content -Path $Log -Value $line -Encoding UTF8 }
    if ($r.ExitCode -ne 0) { Fail "step '$name' exited with $($r.ExitCode)" }
}

# Run a native command, writing stdout (UTF-8 no BOM) to $outFile and teeing stderr to the log.
function Run-ToFile([string]$name, [string]$exe, [string[]]$cmdArgs, [string]$outFile) {
    Log "==> $name :: $exe $($cmdArgs -join ' ')  -> $outFile"
    if (-not (Get-Command $exe -ErrorAction SilentlyContinue)) { Fail "command not found: $exe" }
    $errFile = Join-Path $Art "run-stderr.tmp.log"
    if (Test-Path $errFile) { Remove-Item $errFile -Force }
    $prev = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    $stdout = @()
    $code = $null
    try {
        $stdout = @(& $exe @cmdArgs 2> $errFile)
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prev
    }
    if ($null -eq $code) { $code = 1 }
    if (Test-Path $errFile) {
        foreach ($line in @(Get-Content $errFile)) {
            if ($line) { Write-Host $line; Add-Content -Path $Log -Value $line -Encoding UTF8 }
        }
        Remove-Item $errFile -Force -ErrorAction SilentlyContinue
    }
    if ($code -ne 0) { Fail "step '$name' exited with $code" }
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllLines($outFile, [string[]]$stdout, $utf8NoBom)
}

Log "repo root: $Root"
Log "resource:  $Resource"
Log "artifacts: $Art"
Log "windows:   $([System.Environment]::OSVersion.VersionString)"
Log "env: CARGO_BUILD_JOBS=$($env:CARGO_BUILD_JOBS) LIBCLANG_PATH=$($env:LIBCLANG_PATH) OPENCV_INCLUDE_PATHS=$($env:OPENCV_INCLUDE_PATHS) OPENCV_LINK_PATHS=$($env:OPENCV_LINK_PATHS) OPENCV_LINK_LIBS=$($env:OPENCV_LINK_LIBS)"

# ---------- 0. toolchain ----------
Run "rustc version" "rustc" @("--version")
Run "cargo version" "cargo" @("--version")
$tauri = Invoke-Native "cargo" @("tauri", "--version")
Log "cargo tauri --version (exit $($tauri.ExitCode)): $($tauri.Lines -join ' ')   [install: cargo install tauri-cli --version '^2' --locked]"

if (-not (Test-Path $Resource)) { Fail "resource dir missing: $Resource (run scripts\windows\bootstrap-vendor.ps1)" }
# Preflight: turn ort-sys DirectML symlinks into real copies (error 5/32 workaround).
. (Join-Path $PSScriptRoot "ort-directml-guard.ps1")
Invoke-OrtDirectmlGuard -Root $Root -LogPath $Log | Out-Null
if (Test-Path (Join-Path $Root ".cargo\config.toml")) {
    Log "WARNING: .cargo\config.toml exists; it is only for Ubuntu 22.04 (glibc 2.35). On Windows remove it so ort uses default static download."
}

# ---------- 1. workspace quality gates ----------
Run "cargo fmt --check" "cargo" @("fmt", "--all", "--", "--check")
Run "cargo clippy -D warnings" "cargo" @("clippy", "--workspace", "--all-targets", "--", "-D", "warnings")
Run "cargo build --workspace" "cargo" @("build", "--workspace")
if (-not $SkipTests) {
    Run "cargo test --workspace" "cargo" @("test", "--workspace")
    Run "desktop client tests (maa-desktop-core)" "cargo" @("test", "-p", "maa-desktop-core")
}
Run "xtask schemas --check" "cargo" @("run", "-q", "-p", "xtask", "--", "schemas", "--check")

$valOut = Join-Path $Art "validation-report.json"
Run-ToFile "xtask validate-resource --json" "cargo" @("run", "-q", "-p", "xtask", "--", "validate-resource", "--json") $valOut
$val = Get-Content $valOut -Raw | ConvertFrom-Json
Log ("validation: errors={0} warnings={1} nodes={2} templates={3} ocr={4}/{5} digests_checked={6}" -f $val.errors.Count, $val.warnings.Count, $val.stats.nodes, $val.stats.templates, $val.ocr.det_version, $val.ocr.rec_version, $val.ocr.digests_checked)
if ($val.errors.Count -ne 0) { Fail "resource validation reported errors" }
if ($val.stats.nodes -ne 4076 -or $val.stats.templates -ne 2918) { Fail "unexpected resource stats" }

if (-not $SkipEval) {
    Run "xtask ocr-eval (PP-OCRv6)" "cargo" @("run", "-q", "-p", "xtask", "--", "ocr-eval")
}

# ---------- 2. Tauri 2 shell compile (WebView2 SDK via crates; no runtime launch) ----------
if (-not $SkipDesktopBuild) {
    Run "cargo build Tauri 2 shell (debug)" "cargo" @("build", "--manifest-path", (Join-Path $Root "apps\desktop\src-tauri\Cargo.toml"))
    $exe = Join-Path $Root "apps\desktop\src-tauri\target\debug\maa-desktop.exe"
    if (-not (Test-Path $exe)) { Fail "desktop build finished but $exe not found" }
    Log "desktop exe built: $exe"
}

# ---------- 3. automated daemon lifecycle / discovery / token / restart-reattach ----------
$Maad = Join-Path $Root "target\debug\maad.exe"
$Maa = Join-Path $Root "target\debug\maa.exe"
if (-not (Test-Path $Maad)) { Fail "missing $Maad" }
if (-not (Test-Path $Maa)) { Fail "missing $Maa" }

$Disc = Join-Path $Art "daemon.json"
if (Test-Path $Disc) { Remove-Item $Disc -Force }
$env:MAA_RS_DAEMON = $Disc
Log "MAA_RS_DAEMON=$Disc (isolated from %LOCALAPPDATA%\maa-rs)"

function Wait-Discovery($proc, [string]$tag) {
    for ($i = 0; $i -lt 120; $i++) {
        if (Test-Path $Disc) { return }
        if ($proc.HasExited) { Fail "maad($tag) exited early code=$($proc.ExitCode); see $Art\maad-$tag.err.log" }
        Start-Sleep -Milliseconds 500
    }
    Fail "timeout waiting for discovery file (tag=$tag)"
}

function Start-Maad([string]$tag) {
    $outLog = Join-Path $Art "maad-$tag.out.log"
    $errLog = Join-Path $Art "maad-$tag.err.log"
    $p = Start-Process -FilePath $Maad -ArgumentList "--resource `"$Resource`"" -PassThru -WindowStyle Hidden -RedirectStandardOutput $outLog -RedirectStandardError $errLog
    Wait-Discovery $p $tag
    Log "maad($tag) started pid=$($p.Id) and wrote discovery"
    return $p
}

function Stop-Maad($proc, [string]$tag) {
    $r = Invoke-Native $Maa @("rpc", "daemon.shutdown")
    if ($r.ExitCode -ne 0) { Log "daemon.shutdown returned exit $($r.ExitCode): $($r.Lines -join ' | ')" }
    if (-not $proc.WaitForExit(10000)) {
        try { $proc.Kill() } catch {}
        Fail "maad($tag) did not exit within 10 s after daemon.shutdown"
    }
    for ($i = 0; $i -lt 20; $i++) {
        if (-not (Test-Path $Disc)) { break }
        Start-Sleep -Milliseconds 100
    }
    if (Test-Path $Disc) { Fail "discovery file was not removed on graceful shutdown (tag=$tag)" }
    Log "maad($tag) exited cleanly; discovery file removed"
}

# run #1
$p1 = Start-Maad "1"
Copy-Item $Disc (Join-Path $Art "daemon-1.json") -Force
Run-ToFile "maa status --json (run 1)" $Maa @("status", "--json") (Join-Path $Art "status-1.json")
Run-ToFile "maa ping (run 1)" $Maa @("ping") (Join-Path $Art "ping-1.json")
Run-ToFile "maa resource info" $Maa @("resource", "info") (Join-Path $Art "resource-info.json")
Run-ToFile "maa resource resolve StartUp" $Maa @("resource", "resolve", "StartUp") (Join-Path $Art "resolve-StartUp.json")
$d1 = Get-Content (Join-Path $Art "daemon-1.json") -Raw | ConvertFrom-Json
$st1 = Get-Content (Join-Path $Art "status-1.json") -Raw | ConvertFrom-Json
if ($st1.state -ne "idle") { Fail "status #1 state is '$($st1.state)', expected idle" }
$resInfo = Get-Content (Join-Path $Art "resource-info.json") -Raw | ConvertFrom-Json
if ($resInfo.errors -ne 0) { Fail "resource.info errors != 0" }
if ($resInfo.node_count -ne 4076 -or $resInfo.template_count -ne 2918) { Fail "resource.info counts unexpected" }
Log "run #1 connected: pid=$($d1.pid) url=$($d1.ws_url) nodes=$($resInfo.node_count) templates=$($resInfo.template_count) ocr=$($resInfo.ocr.rec_version)"

# wrong token must be rejected (maa exits non-zero)
$rWrong = Invoke-Native $Maa @("--url", $d1.ws_url, "--token", "wrong-token", "ping")
Set-Content -Path (Join-Path $Art "wrong-token.log") -Value $rWrong.Lines -Encoding UTF8
if ($rWrong.ExitCode -eq 0) { Fail "wrong token was accepted" }
Log "wrong token rejected as expected (exit $($rWrong.ExitCode))"

Stop-Maad $p1 "1"
$rAfter = Invoke-Native $Maa @("status", "--json")
Set-Content -Path (Join-Path $Art "status-after-stop.log") -Value $rAfter.Lines -Encoding UTF8
if ($rAfter.ExitCode -eq 0) { Fail "status must fail after daemon shutdown (no discovery file)" }
Log "status after shutdown fails cleanly as expected (exit $($rAfter.ExitCode))"

# run #2: restart -> new pid / port / token; CLI re-attaches through the new discovery file
$p2 = Start-Maad "2"
Copy-Item $Disc (Join-Path $Art "daemon-2.json") -Force
$d2 = Get-Content (Join-Path $Art "daemon-2.json") -Raw | ConvertFrom-Json
if ($d1.pid -eq $d2.pid) { Fail "restarted daemon reused pid" }
if ($d1.token -eq $d2.token) { Fail "restarted daemon reused token" }
if ($d1.ws_url -eq $d2.ws_url) { Fail "restarted daemon reused ws_url" }
Run-ToFile "maa status --json (run 2)" $Maa @("status", "--json") (Join-Path $Art "status-2.json")
Run-ToFile "maa ping (run 2)" $Maa @("ping") (Join-Path $Art "ping-2.json")
Log "run #2 re-attached: pid=$($d2.pid) url=$($d2.ws_url) (new token, redacted)"

$rOld = Invoke-Native $Maa @("--url", $d2.ws_url, "--token", $d1.token, "ping")
Set-Content -Path (Join-Path $Art "old-token.log") -Value $rOld.Lines -Encoding UTF8
if ($rOld.ExitCode -eq 0) { Fail "old token was accepted by restarted daemon" }
Log "old token rejected by restarted daemon as expected (exit $($rOld.ExitCode))"

Stop-Maad $p2 "2"

$summary = [ordered]@{
    result  = "PASS"
    run1    = @{ pid = $d1.pid; ws_url = $d1.ws_url }
    run2    = @{ pid = $d2.pid; ws_url = $d2.ws_url }
    checks  = @(
        "discovery_written", "status_idle", "ping", "resource_info_4076", "resolve_StartUp",
        "wrong_token_rejected", "shutdown_cleans_discovery", "status_after_shutdown_fails",
        "restart_new_pid_token_url", "reattach_status", "old_token_rejected"
    )
}
$summary | ConvertTo-Json -Depth 5 | Set-Content -Path (Join-Path $Art "lifecycle-summary.json") -Encoding UTF8

Log "PASS: automated checks completed. Artifacts: $Art"
Log "Next (GUI, manual): follow docs\acceptance\windows-m0-checklist.md section 4 to run maad + 'cargo tauri dev' (or the built maa-desktop.exe) and capture the 4 screenshots."