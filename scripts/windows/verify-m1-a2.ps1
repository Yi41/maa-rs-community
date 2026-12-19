#requires -Version 5.1
<#
.SYNOPSIS
  M1-A2 Win11 real-device smoke (no GUI): start an isolated maad, connect ADB, screenshot,
  frame.get ROI crop, verify status/logs/token non-disclosure, then shutdown.

.DESCRIPTION
  Windows PowerShell 5.1 compatible (native commands run via Invoke-Native with
  ErrorActionPreference=Continue so cargo/git stderr progress lines are harmless).
  The daemon uses a temporary discovery file via MAA_RS_DAEMON inside artifacts\windows-m1-a2\
  and it is deleted on shutdown; daemon-*.json must never be shared.

  Prerequisites: Win11 environment from docs\acceptance\windows-m0-checklist.md,
  1280x720 emulator online in `adb devices`, `MAA_ADB_PATH`/`-AdbPath` set if adb is not in PATH.

  Example:
    powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m1-a2.ps1 `
      -AdbPath "D:\MuMuPlayer\nx_main\adb.exe" -Serial "127.0.0.1:16384"
#>
[CmdletBinding()]
param(
    [string]$AdbPath = "",
    [string]$Serial = "",
    [string]$TouchMode = "auto",
    [string]$Resource = "",
    [string]$StateDir = "",
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$Root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
Set-Location $Root
# Decode native (UTF-8) output as UTF-8; the default ANSI code page corrupts non-ASCII JSON strings.
try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false) } catch {}
$OutputEncoding = New-Object System.Text.UTF8Encoding($false)
if (-not $Resource) { $Resource = Join-Path $Root "vendor\MaaAssistantArknights\resource" }
if (-not $StateDir) { $StateDir = Join-Path $Root "artifacts\windows-m1-a2\state" }
$Art = Join-Path $Root "artifacts\windows-m1-a2"
New-Item -ItemType Directory -Force -Path $Art | Out-Null
New-Item -ItemType Directory -Force -Path $StateDir | Out-Null
$Log = Join-Path $Art "verify-m1-a2.log"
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

$script:Token = ""
function Assert-NoToken([string]$text, [string]$where) {
    if ($script:Token -and $text.Contains($script:Token)) {
        Fail "discovery bearer token leaked in $where output"
    }
}

function Invoke-Rpc([string]$method, [hashtable]$params, [string]$saveName = "") {
    $json = $params | ConvertTo-Json -Compress -Depth 8
    # Windows CRT strips inner double quotes when passing args to a native exe, so escape them.
    $jsonArg = $json -replace '"', '\"'
    $r = Invoke-Native $Maa @("rpc", $method, $jsonArg)
    $text = ($r.Lines -join "`n").Trim()
    if ($r.ExitCode -ne 0) {
        foreach ($line in @($r.Lines)) { Add-Content -Path $Log -Value $line -Encoding UTF8 }
        Fail "RPC $method failed (exit $($r.ExitCode)): $text"
    }
    Assert-NoToken $text $method
    if ($saveName) {
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        [System.IO.File]::WriteAllText((Join-Path $Art $saveName), $text + "`n", $utf8NoBom)
    }
    try {
        return ($text | ConvertFrom-Json)
    } catch {
        Fail "RPC $method returned non-JSON: $text"
    }
}

if (-not (Test-Path $Resource)) { Fail "resource dir missing: $Resource (run scripts\windows\bootstrap-vendor.ps1)" }
if (-not $AdbPath -and $env:MAA_ADB_PATH) { $AdbPath = $env:MAA_ADB_PATH }
if (-not $AdbPath) { $AdbPath = "adb" }
Log "repo root: $Root"
Log "resource:  $Resource"
Log "state dir: $StateDir"
Log "adb:       $AdbPath"
Log "serial:    $Serial"
Log "touch:     $TouchMode"

. (Join-Path $PSScriptRoot "ort-directml-guard.ps1")
Invoke-OrtDirectmlGuard -Root $Root -LogPath $Log | Out-Null

if (-not $SkipBuild) {
    Run "cargo build maad+maa" "cargo" @("build", "-p", "maa-daemon", "-p", "maa-cli")
}
$Maad = Join-Path $Root "target\debug\maad.exe"
$Maa = Join-Path $Root "target\debug\maa.exe"
if (-not (Test-Path $Maad)) { Fail "missing $Maad (run without -SkipBuild)" }
if (-not (Test-Path $Maa)) { Fail "missing $Maa (run without -SkipBuild)" }

$RuntimeDir = Join-Path $Art "runtime"
New-Item -ItemType Directory -Force -Path $RuntimeDir | Out-Null
$DiscFile = Join-Path $RuntimeDir "daemon.json"
if (Test-Path $DiscFile) { Remove-Item $DiscFile -Force }
$prevDiscovery = $env:MAA_RS_DAEMON
$env:MAA_RS_DAEMON = $DiscFile
$proc = $null
$summary = [ordered]@{
    result = "FAIL"
    timestamp = (Get-Date).ToString("o")
    adb_path = $AdbPath
    serial = $Serial
    touch_mode = $TouchMode
    state_dir = $StateDir
    checks = @()
}

try {
    # Build an isolated daemon launch (MAA_RS_DAEMON keeps discovery out of %LOCALAPPDATA%).
    $daemonOut = Join-Path $Art "daemon.stdout.log"
    $daemonErr = Join-Path $Art "daemon.stderr.log"
    $quote = {
        param($a)
        if ($a -match '[\s"]') { '"' + ($a -replace '"', '\"') + '"' } else { $a }
    }
    $daemonArgList = @("--resource", $Resource, "--state-dir", $StateDir)
    $daemonArgStr = ($daemonArgList | ForEach-Object { & $quote $_ }) -join " "
    Log "starting isolated maad: $Maad $daemonArgStr"
    $proc = Start-Process -FilePath $Maad -ArgumentList $daemonArgStr -PassThru -NoNewWindow `
        -RedirectStandardOutput $daemonOut -RedirectStandardError $daemonErr

    $ping = $null
    $deadline = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $deadline) {
        if ($proc.HasExited) {
            $errTail = ""
            if (Test-Path $daemonErr) { $errTail = (Get-Content $daemonErr -Tail 20) -join "`n" }
            Fail "maad exited early with code $($proc.ExitCode): $errTail"
        }
        if (Test-Path $DiscFile) {
            $r = Invoke-Native $Maa @("ping")
            if ($r.ExitCode -eq 0) {
                $txt = ($r.Lines -join "`n")
                try {
                    $ping = $txt | ConvertFrom-Json
                    break
                } catch {}
            }
        }
        Start-Sleep -Milliseconds 100
    }
    if ($null -eq $ping) { Fail "daemon did not become reachable within 30s (see $daemonErr)" }
    $disc = Get-Content $DiscFile -Raw | ConvertFrom-Json
    $script:Token = [string]$disc.token
    Assert-NoToken (($ping | ConvertTo-Json -Depth 8)) "system.ping"
    Log "daemon ready pid=$($disc.pid) version=$($disc.version) and token is not in ping output"
    $summary.checks += "daemon_ping"

    $connParams = @{ touch_mode = $TouchMode }
    if ($AdbPath) { $connParams.adb_path = $AdbPath }
    if ($Serial) { $connParams.serial = $Serial }
    $conn = Invoke-Rpc "core.connect" $connParams "connect.json"
    if ($conn.state -ne "connected" -or $conn.backend -ne "adb") {
        Fail "core.connect returned unexpected result: $($conn | ConvertTo-Json -Compress -Depth 8)"
    }
    if ($conn.device.width -ne 1280 -or $conn.device.height -ne 720) {
        Fail "unexpected resolved device size (expected 1280x720): $($conn.device | ConvertTo-Json -Compress)"
    }
    Log "connected backend=$($conn.backend) device=$($conn.device.width)x$($conn.device.height) connection.state=$($conn.connection.state)"
    $summary.checks += "core_connect"

    $st = Invoke-Rpc "core.status" @{} "status-after-connect.json"
    if ($st.state -ne "connected" -or $st.connection.state -ne "connected") {
        Fail "core.status not connected after connect"
    }
    Log "status state=$($st.state) connection.address=$($st.connection.address) device=$($st.connection.device.width)x$($st.connection.device.height)"
    $summary.checks += "core_status"

    $shot = Invoke-Rpc "core.screenshot" @{} "screenshot.json"
    if ($shot.width -ne 1280 -or $shot.height -ne 720) { Fail "screenshot size $($shot.width)x$($shot.height) != 1280x720" }
    if (-not (Test-Path $shot.path)) { Fail "screenshot file missing: $($shot.path)" }
    if (-not (Test-Path $shot.metadata_path)) { Fail "screenshot metadata missing: $($shot.metadata_path)" }
    Log "screenshot frame_id=$($shot.frame_id) capture_ms=$($shot.capture_ms) path=$($shot.path)"
    $summary.checks += "core_screenshot"

    $roiParams = @{ frame_id = $shot.frame_id; roi = @(600, 300, 80, 60); delivery = "file" }
    $crop = Invoke-Rpc "frame.get" $roiParams "frame-roi.json"
    if (-not $crop.crop_path) { Fail "frame.get ROI did not return crop_path" }
    if (-not (Test-Path $crop.crop_path)) { Fail "cropped frame missing: $($crop.crop_path)" }
    if ($crop.source_frame_id -ne $shot.frame_id) { Fail "source_frame_id mismatch" }
    if (($crop.roi -join ",") -ne "600,300,80,60") { Fail "roi mismatch: $($crop.roi -join ',')" }
    Log "frame.get roi=[600,300,80,60] crop_path=$($crop.crop_path) source=$($crop.source_frame_id)"
    $summary.checks += "frame_get_roi"

    $logs = Invoke-Rpc "log.query" @{ limit = 200 } "logs.json"
    $logText = ($logs | ConvertTo-Json -Compress -Depth 8)
    Assert-NoToken $logText "log.query"
    Log "log.query records=$($logs.Count) (token absent)"
    $summary.checks += "log_query_redacted"

    $discRes = Invoke-Rpc "rpc.discover" @{} "discover.json"
    if ($discRes.not_implemented.Count -ne 0) { Fail "rpc.discover not_implemented is not empty" }
    Log "rpc.discover methods=$($discRes.methods.Count) schemas=$($discRes.schemas.PSObject.Properties.Count) not_implemented=0"
    $summary.checks += "rpc_discover"

    $discRes2 = Invoke-Rpc "core.disconnect" @{} "disconnect.json"
    if ($discRes2.state -ne "idle") { Fail "core.disconnect did not return idle: $($discRes2.state)" }
    Log "core.disconnect -> state=$($discRes2.state)"
    $summary.checks += "core_disconnect"

    $shutdown = Invoke-Rpc "daemon.shutdown" @{} "shutdown.json"
    if (-not $shutdown.ok) { Fail "daemon.shutdown did not return ok" }
    $summary.result = "PASS"
} catch {
    Fail "unexpected error: $_"
} finally {
    if ($proc -and -not $proc.HasExited) {
        try { $null = Invoke-Native $Maa @("rpc", "daemon.shutdown", "{}") } catch {}
        if (-not $proc.WaitForExit(5000)) {
            try { Stop-Process -Id $proc.Id -Force } catch {}
        }
    }
    if (Test-Path $DiscFile) { Remove-Item $DiscFile -Force -ErrorAction SilentlyContinue }
    if ($null -eq $prevDiscovery) { Remove-Item Env:MAA_RS_DAEMON -ErrorAction SilentlyContinue }
    else { $env:MAA_RS_DAEMON = $prevDiscovery }
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText((Join-Path $Art "summary.json"), ($summary | ConvertTo-Json -Depth 6) + "`n", $utf8NoBom)
    Log "summary: result=$($summary.result) checks=$($summary.checks -join ',')"
}
if ($summary.result -ne "PASS") { exit 1 }
exit 0
