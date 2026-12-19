#requires -Version 5.1
<#
.SYNOPSIS
  M1-A4 Win11 real-device smoke (no GUI): pause/resume/stop <=2s, idle disconnect queue
  retention, and mid-run ADB disconnect -> error/run.finished(DeviceError) within 5s.

.DESCRIPTION
  Windows PowerShell 5.1 compatible (UTF-8 native output decoding, JSON args escaped for CRT).
  Uses an isolated discovery file under artifacts\windows-m1-a4\runtime\ and removes it on exit.
  Never prints or saves daemon*.json / discovery contents.

  Scenarios (one pass, no automatic retry):
    1. connect -> append 2 StartUp tasks -> start -> pause at next boundary -> no trace growth
       while paused -> resume -> trace grows -> stop <= 2s -> run.finished(stopped).
    2. idle core.disconnect -> connection.changed(disconnected), queue preserved -> reconnect.
    3. start pending task -> `adb disconnect <serial>` mid-run -> state=error and
       run.finished(failed, DeviceError, retriable=true) within 5s -> trace has failed node ->
       `adb connect <serial>` + core.connect restores connectivity.

  Example:
    powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m1-a4.ps1 `
      -AdbPath "D:\MuMuPlayer\nx_main\adb.exe" -Serial "127.0.0.1:16384"
#>
[CmdletBinding()]
param(
    [string]$AdbPath = "",
    [string]$Serial = "",
    [string]$TouchMode = "auto",
    [string]$Resource = "",
    [string]$StateDir = "",
    [int]$PauseTimeoutSec = 15,
    [switch]$SkipBuild,
    [switch]$SkipAdbDisconnect
)

$ErrorActionPreference = "Stop"
$Root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
Set-Location $Root
try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false) } catch {}
$OutputEncoding = New-Object System.Text.UTF8Encoding($false)
if (-not $Resource) { $Resource = Join-Path $Root "vendor\MaaAssistantArknights\resource" }
if (-not $StateDir) { $StateDir = Join-Path $Root "artifacts\windows-m1-a4\state" }
$Art = Join-Path $Root "artifacts\windows-m1-a4"
New-Item -ItemType Directory -Force -Path $Art | Out-Null
New-Item -ItemType Directory -Force -Path $StateDir | Out-Null
$Log = Join-Path $Art "verify-m1-a4.log"
Remove-Item $Log -ErrorAction SilentlyContinue

function Log([string]$msg) {
    $line = "[{0}] {1}" -f (Get-Date -Format "HH:mm:ss.fff"), $msg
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
    try { return ($text | ConvertFrom-Json) } catch { Fail "RPC $method returned non-JSON: $text" }
}

function Get-Events([string]$saveName = "") {
    $r = Invoke-Native $Maa @("events", "--follow", "--json", "--since-seq", "0", "--max-events", "512", "--timeout-secs", "1")
    if ($r.ExitCode -ne 0) {
        Fail "maa events --follow failed (exit $($r.ExitCode)): $($r.Lines -join ' ')"
    }
    $events = @()
    $rawLines = @()
    foreach ($line in @($r.Lines)) {
        $t = ([string]$line).Trim()
        if (-not $t) { continue }
        Assert-NoToken $t "events"
        $rawLines += $t
        try {
            $obj = $t | ConvertFrom-Json
            if ($obj.method -eq "event" -and $obj.params) { $events += $obj.params }
        } catch {}
    }
    if ($saveName) {
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        [System.IO.File]::WriteAllText((Join-Path $Art $saveName), ($rawLines -join "`n") + "`n", $utf8NoBom)
    }
    return $events
}

function Wait-Status([string[]]$states, [int]$timeoutSec, [string]$label) {
    $deadline = (Get-Date).AddSeconds($timeoutSec)
    $last = $null
    while ((Get-Date) -lt $deadline) {
        $st = Invoke-Rpc "core.status" @{}
        $last = $st
        if ($states -contains [string]$st.state) { return $st }
        if ($st.state -eq "error" -and -not ($states -contains "error")) {
            Fail "$label entered error state: $($st.last_error | ConvertTo-Json -Compress -Depth 5)"
        }
        Start-Sleep -Milliseconds 100
    }
    Fail "$label timed out waiting for state [$($states -join ',')] (last=$($last.state))"
}

function Get-RunTraceCount([string]$runId) {
    $q = Invoke-Rpc "trace.query" @{ run_id = $runId; limit = 1 }
    if ($null -eq $q.run_summary) { return 0 }
    return [int]$q.run_summary.trace_count
}

if (-not (Test-Path $Resource)) { Fail "resource dir missing: $Resource" }
if (-not $AdbPath -and $env:MAA_ADB_PATH) { $AdbPath = $env:MAA_ADB_PATH }
if (-not $AdbPath) { $AdbPath = "adb" }
if (-not $SkipAdbDisconnect -and -not $Serial) { Fail "Serial is required for mid-run ADB disconnect scenario (or pass -SkipAdbDisconnect)" }
Log "repo root: $Root"
Log "resource:  $Resource"
Log "state dir: $StateDir"
Log "adb:       $AdbPath"
Log "serial:    $Serial"
Log "touch:     $TouchMode"

$summary = [ordered]@{
    result = "FAIL"
    timestamp = (Get-Date).ToString("o")
    serial = $Serial
    touch_mode = $TouchMode
    checks = @()
    pause_trace_count = $null
    resume_trace_growth = $null
    stop_elapsed_ms = $null
    stop_result = $null
    idle_disconnect_state = $null
    queue_after_disconnect = @()
    run1_id = $null
    run1_status = $null
    run2_id = $null
    run2_status = $null
    run2_failed_node = $null
    run2_failed_reason_code = $null
    adb_disconnect_elapsed_ms = $null
    error_after_disconnect = $null
    adb_restored = $false
    error = $null
}

$failure = $null
$prevDiscovery = $env:MAA_RS_DAEMON
$proc = $null
$Maa = Join-Path $Root "target\debug\maa.exe"
$Maad = Join-Path $Root "target\debug\maad.exe"
$adbWasDisconnected = $false
$adbRestored = $false

try {
    . (Join-Path $PSScriptRoot "ort-directml-guard.ps1")
    Invoke-OrtDirectmlGuard -Root $Root -LogPath $Log | Out-Null
    if (-not $SkipBuild) {
        Run "cargo build maad+maa" "cargo" @("build", "-p", "maa-daemon", "-p", "maa-cli")
    }
    if (-not (Test-Path $Maad)) { Fail "missing $Maad" }
    if (-not (Test-Path $Maa)) { Fail "missing $Maa" }

    $RuntimeDir = Join-Path $Art "runtime"
    New-Item -ItemType Directory -Force -Path $RuntimeDir | Out-Null
    $DiscFile = Join-Path $RuntimeDir "daemon.json"
    if (Test-Path $DiscFile) { Remove-Item $DiscFile -Force }
    $env:MAA_RS_DAEMON = $DiscFile

    $daemonOut = Join-Path $Art "daemon.stdout.log"
    $daemonErr = Join-Path $Art "daemon.stderr.log"
    $quote = { param($a) if ($a -match '[\s"]') { '"' + ($a -replace '"', '\"') + '"' } else { $a } }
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
                try {
                    $ping = (($r.Lines -join "`n") | ConvertFrom-Json)
                    break
                } catch {}
            }
        }
        Start-Sleep -Milliseconds 100
    }
    if ($null -eq $ping) { Fail "daemon did not become reachable within 30s" }
    $disc = Get-Content $DiscFile -Raw | ConvertFrom-Json
    $script:Token = [string]$disc.token
    Assert-NoToken (($ping | ConvertTo-Json -Depth 8)) "system.ping"
    Log "daemon ready pid=$($disc.pid) version=$($disc.version); token omitted"
    $summary.checks += "daemon_ping"

    $connParams = @{ touch_mode = $TouchMode }
    if ($AdbPath) { $connParams.adb_path = $AdbPath }
    if ($Serial) { $connParams.serial = $Serial }
    $conn = Invoke-Rpc "core.connect" $connParams "connect.json"
    if ($conn.state -ne "connected" -or $conn.backend -ne "adb") { Fail "core.connect failed: $($conn | ConvertTo-Json -Compress -Depth 6)" }
    if ($conn.device.width -ne 1280 -or $conn.device.height -ne 720) {
        Fail "unexpected resolved device size (expected 1280x720): $($conn.device | ConvertTo-Json -Compress)"
    }
    Log "connected backend=$($conn.backend) device=$($conn.device.width)x$($conn.device.height)"
    $summary.checks += "core_connect"

    $shot = Invoke-Rpc "core.screenshot" @{} "before-run.json"
    if ($shot.width -ne 1280 -or $shot.height -ne 720) { Fail "unexpected screenshot size" }
    Log "pre-run screenshot frame_id=$($shot.frame_id) capture_ms=$($shot.capture_ms)"
    $summary.checks += "core_screenshot"

    # --- scenario 1: pause / resume / stop <= 2s ---
    $t1 = Invoke-Rpc "task.append" @{ type = "StartUp"; params = @{ start_game_enabled = $false } } "task1-append.json"
    $t2 = Invoke-Rpc "task.append" @{ type = "StartUp"; params = @{ start_game_enabled = $false } } "task2-append.json"
    Log "queued task ids=$($t1.task_id),$($t2.task_id)"
    $summary.checks += "task_append"

    $start1 = Invoke-Rpc "task.start" @{} "task1-start.json"
    $run1 = [string]$start1.run_id
    $summary.run1_id = $run1
    Log "run1 started run_id=$run1"
    $st = Wait-Status @("running") 10 "run1 start"
    $nodeDeadline = (Get-Date).AddSeconds($PauseTimeoutSec)
    $hasNode = $false
    while ((Get-Date) -lt $nodeDeadline) {
        $st = Invoke-Rpc "core.status" @{}
        if ($st.current_run -and $st.current_run.node) { $hasNode = $true; break }
        if ($st.state -eq "connected" -or $st.state -eq "error") { break }
        Start-Sleep -Milliseconds 100
    }
    if (-not $hasNode) { Fail "run1 did not produce a trace node before pause (state=$($st.state))" }
    $pause = Invoke-Rpc "task.pause" @{} "task1-pause.json"
    if ($pause.requested -ne $true) { Fail "task.pause did not accept request: $($pause | ConvertTo-Json -Compress)" }
    $st = Wait-Status @("paused") $PauseTimeoutSec "pause"
    $countPaused = Get-RunTraceCount $run1
    $summary.pause_trace_count = $countPaused
    Log "paused at boundary node=$($st.current_run.node) trace_count=$countPaused"
    $summary.checks += "pause_applied"

    Start-Sleep -Milliseconds 1300
    $countAfterWait = Get-RunTraceCount $run1
    if ($countAfterWait -ne $countPaused) {
        Fail "trace grew while paused: $countPaused -> $countAfterWait"
    }
    $stAfterPause = Invoke-Rpc "core.status" @{}
    if ($stAfterPause.state -ne "paused") { Fail "state changed while paused: $($stAfterPause.state)" }
    Log "paused stable for 1.3s trace_count=$countAfterWait state=paused"
    $summary.checks += "paused_no_trace"

    $resume = Invoke-Rpc "task.resume" @{} "task1-resume.json"
    if ($resume.state -ne "paused") { Log "task.resume returned state=$($resume.state) (boundary transition is asynchronous)" }
    $st = Wait-Status @("running", "connected") 10 "resume"
    if ($st.state -ne "running") { Fail "run1 left running before resume-progress check: state=$($st.state)" }
    $growDeadline = (Get-Date).AddSeconds(20)
    $countResumed = $countPaused
    while ((Get-Date) -lt $growDeadline) {
        $st = Invoke-Rpc "core.status" @{}
        if ($st.state -ne "running") { break }
        $countResumed = Get-RunTraceCount $run1
        if ($countResumed -gt $countPaused) { break }
        Start-Sleep -Milliseconds 150
    }
    if ($countResumed -le $countPaused) {
        Fail "no trace progress after resume (trace_count=$countResumed state=$($st.state))"
    }
    $summary.resume_trace_growth = $countResumed - $countPaused
    Log "resumed: trace_count $countPaused -> $countResumed"
    $summary.checks += "resume_progress"

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $stop = Invoke-Rpc "task.stop" @{} "task1-stop.json"
    $sw.Stop()
    $stopMs = [int]$sw.ElapsedMilliseconds
    $summary.stop_elapsed_ms = $stopMs
    $summary.stop_result = $stop
    Log "task.stop returned stopped=$($stop.stopped) state=$($stop.state) elapsed_ms=$stopMs"
    if ($stop.stopped -ne $true -or $stop.state -ne "connected") {
        Fail "task.stop did not reach connected: $($stop | ConvertTo-Json -Compress)"
    }
    if ($stopMs -gt 2200) { Fail "task.stop exceeded 2s budget (+IPC overhead 200ms): ${stopMs}ms" }
    $summary.checks += "stop_within_2s"

    Start-Sleep -Milliseconds 400
    $q1 = Invoke-Rpc "trace.query" @{ run_id = $run1; limit = 2000 } "trace1-query.json"
    if ($q1.run_summary.status -ne "stopped") {
        Fail "run1 summary status=$($q1.run_summary.status), expected stopped"
    }
    $summary.run1_status = $q1.run_summary.status
    $countAfterStop = [int]$q1.run_summary.trace_count
    Start-Sleep -Milliseconds 500
    $countAfterStop2 = Get-RunTraceCount $run1
    if ($countAfterStop2 -ne $countAfterStop) { Fail "trace grew after stop: $countAfterStop -> $countAfterStop2" }
    $events1 = Get-Events "events-after-stop.json"
    $rf = @($events1 | Where-Object { $_.kind -eq "run.finished" -and $_.data.run_id -eq $run1 -and $_.data.status -eq "stopped" })
    if ($rf.Count -lt 1) { Fail "run.finished(stopped) event not found for $run1" }
    Log "run1 stopped trace_count=$countAfterStop; run.finished(stopped) event present"
    $summary.checks += "stop_trace_status"
    $summary.checks += "run_finished_stopped_event"

    # --- scenario 2: idle disconnect queue retention ---
    $discRes = Invoke-Rpc "core.disconnect" @{} "idle-disconnect.json"
    if ($discRes.state -ne "idle") { Fail "idle core.disconnect state=$($discRes.state)" }
    $stIdle = Invoke-Rpc "core.status" @{} "status-idle.json"
    $summary.idle_disconnect_state = [string]$stIdle.state
    $pendingId = [int]$t2.task_id
    $pendingFound = $false
    foreach ($qitem in @($stIdle.queue)) {
        if ([int]$qitem.task_id -eq $pendingId -and $qitem.state -eq "pending") { $pendingFound = $true }
    }
    if ($stIdle.state -ne "idle" -or -not $pendingFound) {
        Fail "idle disconnect did not preserve queue pending task $pendingId (state=$($stIdle.state) queue=$($stIdle.queue | ConvertTo-Json -Compress))"
    }
    $summary.queue_after_disconnect = @($stIdle.queue | ForEach-Object { [ordered]@{ task_id = $_.task_id; state = $_.state } })
    $eventsIdle = Get-Events "events-after-idle-disconnect.json"
    $discEv = @($eventsIdle | Where-Object { $_.kind -eq "connection.changed" -and $_.data.connected -eq $false -and $_.data.state -eq "disconnected" })
    if ($discEv.Count -lt 1) { Fail "connection.changed(disconnected) event missing after idle disconnect" }
    Log "idle disconnect -> state=idle queue preserved task=$pendingId pending; connection.changed present"
    $summary.checks += "idle_disconnect_state"
    $summary.checks += "queue_retained"

    $conn2 = Invoke-Rpc "core.connect" $connParams "reconnect-after-idle.json"
    if ($conn2.state -ne "connected") { Fail "reconnect failed: $($conn2 | ConvertTo-Json -Compress)" }
    $stRe = Invoke-Rpc "core.status" @{} "status-reconnected.json"
    $stillPending = $false
    foreach ($qitem in @($stRe.queue)) {
        if ([int]$qitem.task_id -eq $pendingId -and $qitem.state -eq "pending") { $stillPending = $true }
    }
    if (-not $stillPending) { Fail "pending task $pendingId missing after reconnect" }
    Log "reconnected; pending task $pendingId retained and ready to start"
    $summary.checks += "reconnect_queue_retained"

    # --- scenario 3: mid-run ADB disconnect -> error + run.finished(failed, DeviceError) <=5s ---
    $start2 = Invoke-Rpc "task.start" @{} "task2-start.json"
    $run2 = [string]$start2.run_id
    $summary.run2_id = $run2
    Log "run2 started run_id=$run2 task_id=$($start2.task_id)"
    $st2 = Wait-Status @("running") 10 "run2 start"
    $nodeDeadline = (Get-Date).AddSeconds($PauseTimeoutSec)
    $hasNode2 = $false
    while ((Get-Date) -lt $nodeDeadline) {
        $st2 = Invoke-Rpc "core.status" @{}
        if ($st2.current_run -and $st2.current_run.node) { $hasNode2 = $true; break }
        if ($st2.state -ne "running") { break }
        Start-Sleep -Milliseconds 100
    }
    if (-not $hasNode2) { Fail "run2 did not reach a running trace before ADB disconnect (state=$($st2.state))" }
    $summary.checks += "midrun_run_started"

    if (-not $SkipAdbDisconnect) {
        $swAdb = [System.Diagnostics.Stopwatch]::StartNew()
        $adbWasDisconnected = $true
        Log "=> adb disconnect $Serial (mid-run)"
        $adbDisc = Invoke-Native $AdbPath @("disconnect", $Serial)
        foreach ($line in @($adbDisc.Lines)) { Log "adb disconnect: $line" }
        $errState = $null
        $deadline = (Get-Date).AddSeconds(8)
        while ((Get-Date) -lt $deadline) {
            $stD = Invoke-Rpc "core.status" @{}
            if ($stD.state -eq "error" -and $null -eq $stD.current_run) {
                $errState = $stD
                break
            }
            Start-Sleep -Milliseconds 100
        }
        $swAdb.Stop()
        $adbMs = [int]$swAdb.ElapsedMilliseconds
        $summary.adb_disconnect_elapsed_ms = $adbMs
        if ($null -eq $errState) { Fail "run did not enter error state within 8s after adb disconnect" }
        Log "state=error after ${adbMs}ms; last_error=$($errState.last_error | ConvertTo-Json -Compress -Depth 5)"
        if ($adbMs -gt 5000) { Fail "mid-run ADB disconnect failure took ${adbMs}ms > 5000ms" }
        if ($errState.connection.state -ne "error") { Fail "connection.state=$($errState.connection.state), expected error" }
        if ($errState.last_error.maa_code -ne "DeviceError" -or $errState.last_error.retriable -ne $true) {
            Fail "last_error mismatch: $($errState.last_error | ConvertTo-Json -Compress -Depth 5)"
        }
        Start-Sleep -Milliseconds 200
        $q2 = Invoke-Rpc "trace.query" @{ run_id = $run2; limit = 2000 } "trace2-query.json"
        if ($q2.run_summary.status -ne "failed") { Fail "run2 status=$($q2.run_summary.status), expected failed" }
        if ($q2.run_summary.error.maa_code -ne "DeviceError" -or $q2.run_summary.error.retriable -ne $true) {
            Fail "run2 summary error mismatch: $($q2.run_summary.error | ConvertTo-Json -Compress -Depth 5)"
        }
        $summary.run2_status = $q2.run_summary.status
        $summary.run2_failed_node = $q2.run_summary.failed_node
        $summary.run2_failed_reason_code = $q2.run_summary.failed_reason_code
        $summary.error_after_disconnect = $q2.run_summary.error
        if (-not $q2.run_summary.failed_node) { Fail "run2 summary has no failed_node" }
        $errTrace = @($q2.traces | Where-Object { $_.decision.outcome -eq "error" })
        if ($errTrace.Count -lt 1) { Fail "run2 traces contain no decision.outcome=error" }
        Log "run2 failed node=$($q2.run_summary.failed_node) attempt=$($q2.run_summary.failed_attempt) reason=$($q2.run_summary.failed_reason_code) error.$($q2.run_summary.error.maa_code)"
        $events2 = Get-Events "events-after-midrun-disconnect.json"
        $rf2 = @($events2 | Where-Object { $_.kind -eq "run.finished" -and $_.data.run_id -eq $run2 })
        if ($rf2.Count -lt 1) { Fail "run.finished event missing for $run2" }
        $rf2d = $rf2[-1].data
        if ($rf2d.status -ne "failed" -or $rf2d.error.maa_code -ne "DeviceError" -or $rf2d.error.retriable -ne $true) {
            Fail "run.finished event mismatch: $($rf2d | ConvertTo-Json -Compress -Depth 6)"
        }
        if ($rf2d.failed_node -ne $q2.run_summary.failed_node) {
            Fail "run.finished failed_node differs from summary: $($rf2d.failed_node) vs $($q2.run_summary.failed_node)"
        }
        $ce = @($events2 | Where-Object { $_.kind -eq "connection.changed" -and $_.data.state -eq "error" -and $_.data.connected -eq $false })
        if ($ce.Count -lt 1) { Fail "connection.changed(error) event missing" }
        Log "run.finished(failed, DeviceError, retriable=true) and connection.changed(error) events present"
        $summary.checks += "midrun_adb_disconnect_within_5s"
        $summary.checks += "failure_device_error_trace"
        $summary.checks += "failure_run_finished_event"
    }

    # Restore the adb connection (MuMu keeps listening on the TCP serial port).
    if ($SkipAdbDisconnect) {
        Log "skipping ADB restore (SkipAdbDisconnect)"
    } else {
        Log "=> adb connect $Serial (restore)"
        $adbConn = Invoke-Native $AdbPath @("connect", $Serial)
        foreach ($line in @($adbConn.Lines)) { Log "adb connect: $line" }
        $joined = ($adbConn.Lines -join " ").ToLowerInvariant()
        if ($adbConn.ExitCode -ne 0 -or ($joined -notmatch "connected")) {
            Fail "adb connect restore failed (exit $($adbConn.ExitCode)): $($adbConn.Lines -join ' ')"
        }
        Start-Sleep -Milliseconds 500
        $conn3 = Invoke-Rpc "core.connect" $connParams "reconnect-after-error.json"
        if ($conn3.state -ne "connected") { Fail "core.connect after restore failed: $($conn3 | ConvertTo-Json -Compress)" }
        $adbRestored = $true
        $summary.adb_restored = $true
        Log "ADB restored and core connected again"
        $summary.checks += "adb_restored_and_reconnected"
    }

    $discEnd = Invoke-Rpc "core.disconnect" @{} "final-disconnect.json"
    if ($discEnd.state -ne "idle") { Fail "final core.disconnect state=$($discEnd.state)" }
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
    if ($adbWasDisconnected -and -not $adbRestored -and -not $SkipAdbDisconnect) {
        try {
            Log "finally: attempting to restore adb connection to $Serial"
            $r = Invoke-Native $AdbPath @("connect", $Serial)
            foreach ($line in @($r.Lines)) { Log "adb restore: $line" }
        } catch {}
    }
    if ($proc -and -not $proc.HasExited) {
        try { $null = Invoke-Native $Maa @("rpc", "daemon.shutdown", "{}") } catch {}
        if (-not $proc.WaitForExit(5000)) { try { Stop-Process -Id $proc.Id -Force } catch {} }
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
