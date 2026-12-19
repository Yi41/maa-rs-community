#requires -Version 5.1
<#
.SYNOPSIS
  M1-A3 Win11 real-device smoke (no GUI): isolated maad -> connect ADB -> resolve P2 StartUp
  fields -> run StartUp closure (candidate-list ProcessTask) -> verify completed trace with no
  unsupported_* decisions -> shutdown.

.DESCRIPTION
  Windows PowerShell 5.1 compatible. Native UTF-8 output is decoded as UTF-8 and JSON arguments
  passed to maa.exe have inner double quotes escaped (Windows CRT strips them otherwise).

  The daemon uses a temporary discovery file under artifacts\windows-m1-a3\runtime\ via
  MAA_RS_DAEMON and deletes it on shutdown. Never share daemon-*.json / discovery files.

  Prerequisites: Win11 environment from docs\acceptance\windows-m0-checklist.md,
  1280x720 emulator online in `adb devices`, game at the CN 开始唤醒 screen, start_game_enabled=false.

  Example:
    powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m1-a3.ps1 `
      -AdbPath "D:\MuMuPlayer\nx_main\adb.exe" -Serial "127.0.0.1:16384"
#>
[CmdletBinding()]
param(
    [string]$AdbPath = "",
    [string]$Serial = "",
    [string]$TouchMode = "auto",
    [string]$Resource = "",
    [string]$StateDir = "",
    [int]$RunTimeoutSec = 300,
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$Root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
Set-Location $Root
# Decode native (UTF-8) output as UTF-8; the default ANSI code page corrupts non-ASCII JSON strings.
try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false) } catch {}
$OutputEncoding = New-Object System.Text.UTF8Encoding($false)
if (-not $Resource) { $Resource = Join-Path $Root "vendor\MaaAssistantArknights\resource" }
if (-not $StateDir) { $StateDir = Join-Path $Root "artifacts\windows-m1-a3\state" }
$Art = Join-Path $Root "artifacts\windows-m1-a3"
New-Item -ItemType Directory -Force -Path $Art | Out-Null
New-Item -ItemType Directory -Force -Path $StateDir | Out-Null
$Log = Join-Path $Art "verify-m1-a3.log"
Remove-Item $Log -ErrorAction SilentlyContinue

function Log([string]$msg) {
    $line = "[{0}] {1}" -f (Get-Date -Format "HH:mm:ss"), $msg
    Write-Host $line
    Add-Content -Path $Log -Value $line -Encoding UTF8
}
function Fail([string]$msg) {
    Log "FAIL: $msg"
    throw $msg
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
Log "timeout:   $RunTimeoutSec s"

$summary = [ordered]@{
    result = "FAIL"
    timestamp = (Get-Date).ToString("o")
    adb_path = $AdbPath
    serial = $Serial
    touch_mode = $TouchMode
    state_dir = $StateDir
    run_timeout_sec = $RunTimeoutSec
    checks = @()
    run_id = $null
    run_status = $null
    steps = 0
    trace_count = 0
    nodes_visited = @()
    action_counts = [ordered]@{ click_self = 0; click_rect = 0; swipe = 0; stop = 0; other = 0 }
    unsupported_count = 0
    last_node = $null
    last_action_kind = $null
    error = $null
}

$failure = $null
$prevDiscovery = $env:MAA_RS_DAEMON
$proc = $null
$Maa = Join-Path $Root "target\debug\maa.exe"
$Maad = Join-Path $Root "target\debug\maad.exe"

try {
    . (Join-Path $PSScriptRoot "ort-directml-guard.ps1")
    Invoke-OrtDirectmlGuard -Root $Root -LogPath $Log | Out-Null
    if (-not $SkipBuild) {
        Run "cargo build maad+maa" "cargo" @("build", "-p", "maa-daemon", "-p", "maa-cli")
    }
    if (-not (Test-Path $Maad)) { Fail "missing $Maad (run without -SkipBuild)" }
    if (-not (Test-Path $Maa)) { Fail "missing $Maa (run without -SkipBuild)" }

    $RuntimeDir = Join-Path $Art "runtime"
    New-Item -ItemType Directory -Force -Path $RuntimeDir | Out-Null
    $DiscFile = Join-Path $RuntimeDir "daemon.json"
    if (Test-Path $DiscFile) { Remove-Item $DiscFile -Force }
    $env:MAA_RS_DAEMON = $DiscFile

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

    # --- A3 resolver fields (P2: fullMatch / HSVCount / colorScales / colorWithClose) ---
    $rOcr = Invoke-Rpc "resource.resolve_task" @{ name = "StartToWakeUpOCR" } "resolve-ocr.json"
    if ($rOcr.resolved.algorithm -ne "OcrDetect" -or $rOcr.resolved.full_match -ne $true) {
        Fail "StartToWakeUpOCR resolved fields unexpected: $($rOcr.resolved | ConvertTo-Json -Compress -Depth 6)"
    }
    Log "resolve StartToWakeUpOCR algorithm=OcrDetect full_match=true action=$($rOcr.resolved.action)"
    $summary.checks += "resolve_fullmatch"

    $rPrts = Invoke-Rpc "resource.resolve_task" @{ name = "PrtsStillLoading" } "resolve-prts.json"
    $prtsMethods = @($rPrts.resolved.methods)
    $prtsScales = @($rPrts.resolved.color_scales)
    if (($prtsMethods -notcontains "HSVCount") -or ($prtsScales.Count -lt 1)) {
        Fail "PrtsStillLoading missing HSVCount/color_scales: methods=$($prtsMethods -join ',') scales=$($prtsScales.Count)"
    }
    Log "resolve PrtsStillLoading methods=$($prtsMethods -join ',') color_scales=$($prtsScales.Count) methods_json=$($prtsMethods | ConvertTo-Json -Compress)"
    $summary.checks += "resolve_hsvcount"

    $rTheme = Invoke-Rpc "resource.resolve_task" @{ name = "SwitchTheme@ConfirmThemeChange" } "resolve-theme-confirm.json"
    $themeMethods = @($rTheme.resolved.methods)
    $themeScales = @($rTheme.resolved.color_scales)
    if (($themeMethods -notcontains "Ccoeff") -or ($themeMethods -notcontains "HSVCount") -or
        ($themeScales.Count -lt 1) -or ($rTheme.resolved.color_with_close -ne $false)) {
        Fail "SwitchTheme@ConfirmThemeChange resolved fields unexpected: $($rTheme.resolved | ConvertTo-Json -Compress -Depth 6)"
    }
    Log "resolve SwitchTheme@ConfirmThemeChange methods=$($themeMethods -join ',') color_with_close=false color_scales=$($themeScales.Count)"
    $summary.checks += "resolve_color_ranges"

    # --- connect device ---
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
    Log "connected backend=$($conn.backend) device=$($conn.device.width)x$($conn.device.height)"
    $summary.checks += "core_connect"

    $shot = Invoke-Rpc "core.screenshot" @{} "before-run.json"
    if ($shot.width -ne 1280 -or $shot.height -ne 720 -or -not (Test-Path $shot.path)) {
        Fail "pre-run screenshot invalid: $($shot | ConvertTo-Json -Compress -Depth 6)"
    }
    Log "pre-run screenshot frame_id=$($shot.frame_id) capture_ms=$($shot.capture_ms)"
    $summary.checks += "core_screenshot"

    # --- append/start StartUp (D1: start_game_enabled=false only) ---
    $taskParams = @{ start_game_enabled = $false }
    $append = Invoke-Rpc "task.append" @{ type = "StartUp"; params = $taskParams } "task-append.json"
    if ($append.state -ne "pending") { Fail "task.append state=$($append.state) expected pending" }
    Log "task.append id=$($append.task_id) type=$($append.task_type) state=$($append.state)"
    $summary.checks += "task_append"

    $start = Invoke-Rpc "task.start" @{} "task-start.json"
    $runId = [string]$start.run_id
    if (-not $runId) { Fail "task.start returned no run_id: $($start | ConvertTo-Json -Compress -Depth 6)" }
    $summary.run_id = $runId
    Log "task.start run_id=$runId trace_file=$($start.trace_file)"
    $summary.checks += "task_start"

    # --- wait for task finish ---
    $finished = $false
    $lastNode = ""
    $pollDeadline = (Get-Date).AddSeconds($RunTimeoutSec)
    while ((Get-Date) -lt $pollDeadline) {
        $st = Invoke-Rpc "core.status" @{}
        if ($st.current_run) {
            $node = [string]$st.current_run.node
            if ($node -ne $lastNode) {
                Log "run running node=$node paused=$($st.current_run.paused)"
                $lastNode = $node
            }
        }
        if ($null -eq $st.current_run -and ($st.state -eq "connected" -or $st.state -eq "error")) {
            $finished = $true
            break
        }
        if ($st.state -eq "error") {
            Fail "core entered error state while running: $($st.last_error | ConvertTo-Json -Compress -Depth 6)"
        }
        Start-Sleep -Milliseconds 1000
    }

    $tr = $null
    try {
        $tr = Invoke-Rpc "trace.query" @{ run_id = $runId; limit = 20000 } "trace-query.json"
    } catch {
        Log "trace.query after run failed: $_"
        if (-not $finished) { throw }
    }
    if ($null -ne $tr -and $tr.run_summary) {
        $rs = $tr.run_summary
        $summary.run_status = $rs.status
        $summary.steps = [int]$rs.steps
        $summary.trace_count = [int]$rs.trace_count
        $summary.last_node = $rs.failed_node
        if ($rs.last_action) { $summary.last_action_kind = $rs.last_action.kind }
    }
    if (-not $finished) {
        try { $null = Invoke-Rpc "task.stop" @{} "task-stop.json" } catch { Log "task.stop failed: $_" }
        Fail "StartUp run $runId did not finish within $RunTimeoutSec s (status=$($summary.run_status) trace_count=$($summary.trace_count)); see trace-query.json"
    }

    if ($null -eq $tr -or $null -eq $tr.run_summary) { Fail "trace.query returned no run_summary" }
    $rs = $tr.run_summary
    if ($rs.status -ne "completed") {
        Fail "StartUp run finished with status=$($rs.status) failed_node=$($rs.failed_node) failed_reason_code=$($rs.failed_reason_code) reason=$($rs.reason) error=$($rs.error | ConvertTo-Json -Compress -Depth 6)"
    }
    $traces = @($tr.traces)
    if ($traces.Count -eq 0) { Fail "StartUp run completed but trace list is empty" }
    $summary.checks += "startup_run_completed"

    $unsupported = @()
    $errorTraces = @()
    $nodes = New-Object System.Collections.Generic.List[string]
    $actionCounts = [ordered]@{ click_self = 0; click_rect = 0; swipe = 0; stop = 0; other = 0 }
    $candidateEntry = $null
    foreach ($t in $traces) {
        $code = [string]$t.decision.reason_code
        if ($code -like "unsupported_*") { $unsupported += $t }
        if ($t.decision.outcome -eq "error") { $errorTraces += $t }
        if (-not $nodes.Contains([string]$t.node)) { $nodes.Add([string]$t.node) }
        if ($t.action) {
            $k = [string]$t.action.kind
            if ($t.action.ok) {
                if ($k -eq "ClickSelf") { $actionCounts.click_self++ }
                elseif ($k -eq "ClickRect") { $actionCounts.click_rect++ }
                elseif ($k -eq "Swipe") { $actionCounts.swipe++ }
                elseif ($k -eq "Stop") { $actionCounts.stop++ }
                else { $actionCounts.other++ }
            }
        }
        if ($t.node -eq "StartUpBegin" -and $code -eq "matched") {
            if ($null -eq $candidateEntry -or @($t.decision.candidates).Count -gt @($candidateEntry.decision.candidates).Count) {
                $candidateEntry = $t
            }
        }
    }
    $summary.nodes_visited = @($nodes.ToArray())
    $summary.action_counts = $actionCounts
    $summary.unsupported_count = $unsupported.Count
    $summary.last_node = $traces[-1].node
    if ($traces[-1].action) { $summary.last_action_kind = $traces[-1].action.kind }
    Log "traces=$($traces.Count) unique_nodes=$($nodes.Count) actions=ClickSelf:$($actionCounts.click_self),ClickRect:$($actionCounts.click_rect),Swipe:$($actionCounts.swipe),Stop:$($actionCounts.stop) unsupported=$($unsupported.Count) error_traces=$($errorTraces.Count)"
    Log "last_trace node=$($summary.last_node) reason_code=$($traces[-1].decision.reason_code) action=$($summary.last_action_kind)"

    if ($unsupported.Count -ne 0) {
        $first = $unsupported[0]
        Fail "StartUp trace contains unsupported decision at node=$($first.node) reason_code=$($first.decision.reason_code) reason=$($first.decision.reason)"
    }
    $summary.checks += "trace_no_unsupported"
    if ($errorTraces.Count -ne 0) {
        $first = $errorTraces[0]
        Fail "StartUp trace contains error decision at node=$($first.node) reason_code=$($first.decision.reason_code) reason=$($first.decision.reason)"
    }
    $summary.checks += "trace_no_error"

    if ($null -eq $candidateEntry) {
        Fail "StartUpBegin matched trace not found; layout is not candidate-list ProcessTask? nodes=$($nodes -join ',')"
    }
    $cand = @($candidateEntry.decision.candidates)
    $candTargets = @($cand | ForEach-Object { [string]$_.target })
    if ($cand.Count -lt 4 -or ($candTargets -notcontains "StartAtHome") -or ($candTargets -notcontains "StartWithSanity") -or
        ($candTargets -notcontains "SwitchTheme@ToggleSettingsMenu") -or ($candTargets -notcontains "StartUpBegin")) {
        Fail "StartUpBegin decision.candidates missing 4-entry StartUp list: $($candTargets -join ',')"
    }
    Log "StartUpBegin candidate-list matched index=$($candidateEntry.decision.candidates[-1].index) candidates=$($cand.Count) targets=$($candTargets -join ',')"
    $summary.checks += "candidate_list_semantics"

    $actionTotal = $actionCounts.click_self + $actionCounts.click_rect + $actionCounts.swipe + $actionCounts.stop + $actionCounts.other
    if ($actionTotal -lt 1) { Fail "StartUp completed without any successful action in trace" }
    $summary.checks += "trace_actions_present"

    $discRes = Invoke-Rpc "core.disconnect" @{} "disconnect.json"
    if ($discRes.state -ne "idle") { Fail "core.disconnect did not return idle: $($discRes.state)" }
    Log "core.disconnect -> state=$($discRes.state)"
    $summary.checks += "core_disconnect"

    $shutdown = Invoke-Rpc "daemon.shutdown" @{} "shutdown.json"
    if (-not $shutdown.ok) { Fail "daemon.shutdown did not return ok" }
    Log "daemon.shutdown -> ok"
    $summary.checks += "daemon_shutdown"
    $summary.result = "PASS"
} catch {
    $failure = [string]$_
    Log "FAIL: $failure"
    $summary.error = $failure
} finally {
    if ($proc -and -not $proc.HasExited) {
        try { $null = Invoke-Native $Maa @("rpc", "daemon.shutdown", "{}") } catch {}
        if (-not $proc.WaitForExit(5000)) {
            try { Stop-Process -Id $proc.Id -Force } catch {}
        }
    }
    $RuntimeDir = Join-Path $Art "runtime"
    $DiscFile = Join-Path $RuntimeDir "daemon.json"
    if (Test-Path $DiscFile) { Remove-Item $DiscFile -Force -ErrorAction SilentlyContinue }
    if ($null -eq $prevDiscovery) { Remove-Item Env:MAA_RS_DAEMON -ErrorAction SilentlyContinue }
    else { $env:MAA_RS_DAEMON = $prevDiscovery }
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText((Join-Path $Art "summary.json"), ($summary | ConvertTo-Json -Depth 8) + "`n", $utf8NoBom)
    Log "summary: result=$($summary.result) checks=$($summary.checks -join ',')"
}
if ($failure) { exit 1 }
if ($summary.result -ne "PASS") { exit 1 }
