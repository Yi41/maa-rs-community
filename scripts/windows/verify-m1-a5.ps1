#requires -Version 5.1
<#
.SYNOPSIS
  M1-A5 Win11 CLI smoke: all `maa` subcommands against an isolated daemon + real MuMu ADB,
  events --follow --json stream, CLI task pause/resume/stop, and frozen fault-trace fixture.

.DESCRIPTION
  Windows PowerShell 5.1 compatible (UTF-8 output encoding + JSON args escaped for CRT).
  Never prints or saves daemon*.json / discovery contents. Removes isolated discovery on exit.
  This script intentionally does NOT run the full StartUp-to-lobby flow three times;
  A6 owns the consecutive 3x StartUp gate. It starts StartUp once, pauses/resumes/stops it
  via CLI to prove the full CLI control surface and trace/events/frame queries.

  Example:
    powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m1-a5.ps1 `
      -AdbPath "D:\MuMuPlayer\nx_main\adb.exe" -Serial "127.0.0.1:16384"
#>
[CmdletBinding()]
param(
    [string]$AdbPath = "",
    [string]$Serial = "127.0.0.1:16384",
    [string]$TouchMode = "auto",
    [string]$Resource = "",
    [string]$StateDir = "",
    [switch]$SkipBuild,
    [switch]$SkipResourceValidate
)

$ErrorActionPreference = "Stop"
$Root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
Set-Location $Root
try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false) } catch {}
$OutputEncoding = New-Object System.Text.UTF8Encoding($false)
if (-not $Resource) { $Resource = Join-Path $Root "vendor\MaaAssistantArknights\resource" }
if (-not $StateDir) { $StateDir = Join-Path $Root "artifacts\windows-m1-a5\state" }
$Art = Join-Path $Root "artifacts\windows-m1-a5"
New-Item -ItemType Directory -Force -Path $Art | Out-Null
New-Item -ItemType Directory -Force -Path $StateDir | Out-Null
$Log = Join-Path $Art "verify-m1-a5.log"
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
function Escape-JsonArg([string]$json) {
    return ($json -replace '"', '\"')
}
function Invoke-Maa([string]$name, [string[]]$cmdArgs, [string]$saveName = "") {
    $r = Invoke-Native $Maa $cmdArgs
    $text = ($r.Lines -join "`n").Trim()
    foreach ($line in @($r.Lines)) { Add-Content -Path $Log -Value $line -Encoding UTF8 }
    if ($r.ExitCode -ne 0) { Fail "maa $name failed (exit $($r.ExitCode)): $text" }
    Assert-NoToken $text $name
    if ($saveName) {
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        [System.IO.File]::WriteAllText((Join-Path $Art $saveName), $text + "`n", $utf8NoBom)
    }
    return $text
}
function Invoke-MaaJson([string]$name, [string[]]$cmdArgs, [string]$saveName = "") {
    $text = Invoke-Maa $name $cmdArgs $saveName
    try { return ($text | ConvertFrom-Json) } catch { Fail "maa $name returned non-JSON: $text" }
}
function Get-MaaStatus([string]$saveName = "") {
    $cliArgs = @("status", "--json")
    if ($saveName) { return Invoke-MaaJson "status" $cliArgs $saveName }
    return Invoke-MaaJson "status" $cliArgs
}

if (-not (Test-Path $Resource)) { Fail "resource dir missing: $Resource" }
if (-not $AdbPath -and $env:MAA_ADB_PATH) { $AdbPath = $env:MAA_ADB_PATH }
if (-not $AdbPath) { $AdbPath = "adb" }
Log "repo root: $Root"
Log "resource:  $Resource"
Log "state dir: $StateDir"
Log "adb:       $AdbPath serial=$Serial touch=$TouchMode"

$summary = [ordered]@{
    result = "FAIL"
    timestamp = (Get-Date).ToString("o")
    version = $null
    checks = @()
    method_count = $null
    resource_validate_errors = $null
    cli_task_id = $null
    run_id = $null
    run_status = $null
    trace_count = $null
    events_count = $null
    last_node = $null
    fault_trace_status = $null
    fault_trace_failed_node = $null
    fault_trace_failed_attempt = $null
    fault_trace_reason_code = $null
    fault_trace_action_ok = $null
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
    if (-not (Test-Path $Maad)) { Fail "missing $Maad" }
    if (-not (Test-Path $Maa)) { Fail "missing $Maa" }

    # --- offline frozen fault trace fixture (AI Q&A input) ---
    $faultPath = Join-Path $Root "testdata\fault_runs\startup_fail_trace.json"
    if (-not (Test-Path $faultPath)) { Fail "missing frozen fault trace fixture: $faultPath" }
    $faultRaw = Get-Content $faultPath -Raw -Encoding UTF8
    $fault = $faultRaw | ConvertFrom-Json
    $fs = $fault.run_summary
    $failedTrace = @($fault.traces | Where-Object { $_.decision.outcome -eq "error" })[-1]
    if ($fs.status -ne "failed" -or $fs.failed_node -ne "NextNode" -or [int]$fs.failed_attempt -ne 1 -or
        $fs.failed_reason_code -ne "action_failed" -or $failedTrace.action.ok -ne $false -or
        $failedTrace.action.kind -ne "ClickSelf") {
        Fail "fault trace fixture answers unexpected: node=$($fs.failed_node) attempt=$($fs.failed_attempt) reason=$($fs.failed_reason_code) action=$($failedTrace.action | ConvertTo-Json -Compress)"
    }
    $cands = @($failedTrace.decision.candidates)
    if (-not (@($cands | Where-Object { $_.target -eq "MissingCheck" -and $_.matched -eq $false }).Count -ge 1) -or
        -not (@($cands | Where-Object { $_.target -eq "NextNode" -and $_.matched -eq $true }).Count -ge 1)) {
        Fail "fault trace candidate basis missing"
    }
    $summary.fault_trace_status = $fs.status
    $summary.fault_trace_failed_node = $fs.failed_node
    $summary.fault_trace_failed_attempt = [int]$fs.failed_attempt
    $summary.fault_trace_reason_code = $fs.failed_reason_code
    $summary.fault_trace_action_ok = $failedTrace.action.ok
    Log "frozen fault trace verified: NextNode attempt=1 reason=action_failed action=ClickSelf ok=false (candidates MissingCheck=false, NextNode=true)"
    $summary.checks += "fault_trace_fixture"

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
    $summary.version = [string]$ping.version
    Log "daemon ready pid=$($disc.pid) version=$($disc.version); token omitted"
    $summary.checks += "daemon_ping"

    # --- read-only CLI surface ---
    $discov = Invoke-MaaJson "discover" @("discover") "discover.json"
    $methods = @($discov.methods)
    $summary.method_count = $methods.Count
    if ($methods.Count -lt 27 -or @($discov.not_implemented).Count -ne 0) {
        Fail "rpc.discover methods=$($methods.Count) not_implemented=$(@($discov.not_implemented).Count)"
    }
    Log "maa discover methods=$($methods.Count) not_implemented=0"
    $summary.checks += "cli_discover"

    $statusIdle = Get-MaaStatus "status-idle.json"
    if ($statusIdle.state -ne "idle") { Fail "expected idle, got $($statusIdle.state)" }
    $statusHuman = Invoke-Maa "status human" @("status")
    if (-not $statusHuman.StartsWith("state=idle")) { Fail "maa status human output unexpected: $statusHuman" }
    Log "maa status (human) => $($statusHuman.Split("`n")[0])"
    $summary.checks += "cli_status"

    $rpcPing = Invoke-MaaJson "rpc" @("rpc", "system.ping", "{}") "rpc-ping.json"
    if (-not $rpcPing.version) { Fail "maa rpc system.ping missing version" }
    Log "maa rpc system.ping version=$($rpcPing.version)"
    $summary.checks += "cli_rpc"

    $rInfo = Invoke-MaaJson "resource info" @("resource", "info") "resource-info.json"
    if ($null -eq $rInfo) { Fail "resource.info returned null" }
    Log "maa resource info ok"
    $summary.checks += "cli_resource_info"

    if (-not $SkipResourceValidate) {
        $rVal = Invoke-MaaJson "resource validate" @("resource", "validate", "--root", $Resource) "resource-validate.json"
        $errCount = @($rVal.errors).Count
        $summary.resource_validate_errors = $errCount
        if ($errCount -ne 0) { Fail "resource.validate errors=$errCount" }
        Log "maa resource validate errors=0 warnings=$(@($rVal.warnings).Count) nodes=$($rVal.node_count)"
        $summary.checks += "cli_resource_validate"
    }

    $rRes = Invoke-MaaJson "resource resolve" @("resource", "resolve", "StartUp") "resource-resolve.json"
    if ($rRes.name -ne "StartUp" -or -not $rRes.resolved) { Fail "resource.resolve StartUp unexpected" }
    Log "maa resource resolve StartUp algorithm=$($rRes.resolved.algorithm)"
    $summary.checks += "cli_resource_resolve"

    $cat = Invoke-Maa "task catalog" @("task", "catalog") "task-catalog.json"
    if ($cat -notmatch "StartUp") { Fail "task catalog missing StartUp" }
    Log "maa task catalog contains StartUp"
    $summary.checks += "cli_task_catalog"

    $cfg = Invoke-MaaJson "config get" @("config", "get") "config-get.json"
    if (-not $cfg.log_level) { Fail "config.get missing log_level" }
    $origLevel = [string]$cfg.log_level
    $patchJson = Escape-JsonArg '{"log_level":"debug"}'
    $cfgPatched = Invoke-MaaJson "config patch" @("config", "patch", "--patch", $patchJson) "config-patch.json"
    if ($cfgPatched.log_level -ne "debug") { Fail "config.patch did not apply log_level=debug" }
    $restoreJson = Escape-JsonArg ("{`"log_level`":`"$origLevel`"}")
    $null = Invoke-MaaJson "config restore" @("config", "patch", "--patch", $restoreJson) "config-restore.json"
    Log "maa config get/patch ok (debug applied and restored to $origLevel)"
    $summary.checks += "cli_config_get_patch"

    $logs = Invoke-MaaJson "log query" @("log", "query", "--limit", "20") "log-query.json"
    if (@($logs).Count -lt 1) { Fail "log.query returned empty list" }
    Log "maa log query returned $($logs.Count) entries"
    $summary.checks += "cli_log_query"

    $null = Invoke-Maa "trace last" @("trace", "last", "--limit", "5") "trace-last-before.json"
    Log "maa trace.last exit=0 before run"
    $summary.checks += "cli_trace_last"

    # --- connect / screenshot / frame get ---
    $conn = Invoke-MaaJson "connect" @("connect", "--adb-path", $AdbPath, "--serial", $Serial, "--touch-mode", $TouchMode) "connect.json"
    if ($conn.state -ne "connected" -or $conn.backend -ne "adb") { Fail "maa connect failed: $($conn | ConvertTo-Json -Compress -Depth 6)" }
    if ($conn.device.width -ne 1280 -or $conn.device.height -ne 720) {
        Fail "unexpected resolved device size (expected 1280x720): $($conn.device | ConvertTo-Json -Compress)"
    }
    Log "maa connect backend=$($conn.backend) device=$($conn.device.width)x$($conn.device.height)"
    $summary.checks += "cli_connect"

    $shot = Invoke-MaaJson "screenshot" @("screenshot") "screenshot.json"
    if ($shot.width -ne 1280 -or $shot.height -ne 720 -or -not (Test-Path $shot.path)) {
        Fail "maa screenshot invalid: $($shot | ConvertTo-Json -Compress -Depth 5)"
    }
    Log "maa screenshot frame_id=$($shot.frame_id) capture_ms=$($shot.capture_ms)"
    $summary.checks += "cli_screenshot"

    $frame = Invoke-MaaJson "frame get" @("frame", "get", "--frame-id", [string]$shot.frame_id, "--roi", "0,0,64,64", "--delivery", "file") "frame-get.json"
    if ($null -eq $frame.crop_path -or -not (Test-Path $frame.crop_path)) {
        Fail "maa frame get crop missing: $($frame | ConvertTo-Json -Compress -Depth 5)"
    }
    Log "maa frame get frame_id=$($frame.frame_id) roi=$(@($frame.roi) -join ',') crop=$($frame.crop_path)"
    $summary.checks += "cli_frame_get"

    # --- task append / update / list / remove ---
    $taskJson = Escape-JsonArg '{"start_game_enabled":false}'
    $appended = Invoke-MaaJson "task append" @("task", "append", "--type", "StartUp", "--params", $taskJson) "task-append.json"
    $tempId = [int]$appended.task_id
    if ($appended.state -ne "pending") { Fail "task.append state=$($appended.state)" }
    $updated = Invoke-MaaJson "task update" @("task", "update", "--task-id", "$tempId", "--params", $taskJson) "task-update.json"
    if ([int]$updated.task_id -ne $tempId) { Fail "task.update returned id $($updated.task_id) expected $tempId" }
    $list1 = Invoke-MaaJson "task list" @("task", "list") "task-list-1.json"
    if (-not (@($list1 | Where-Object { [int]$_.task_id -eq $tempId }).Count -ge 1)) { Fail "task.list missing task $tempId" }
    $removed = Invoke-MaaJson "task remove" @("task", "remove", "--task-id", "$tempId") "task-remove.json"
    if ([int]$removed.task_id -ne $tempId) { Fail "task.remove returned unexpected: $($removed | ConvertTo-Json -Compress)" }
    $list2 = Invoke-MaaJson "task list" @("task", "list") "task-list-2.json"
    if (@($list2 | Where-Object { [int]$_.task_id -eq $tempId }).Count -ne 0) { Fail "task $tempId still in queue after remove" }
    Log "maa task list/update/remove ok task_id=$tempId"
    $summary.checks += "cli_task_queue_crud"

    $appended2 = Invoke-MaaJson "task append run" @("task", "append", "--type", "StartUp", "--params", $taskJson) "task-run-append.json"
    $runTaskId = [int]$appended2.task_id
    $summary.cli_task_id = $runTaskId
    $startRes = Invoke-MaaJson "task start" @("task", "start") "task-start.json"
    $runId = [string]$startRes.run_id
    if (-not $runId) { Fail "task.start returned no run_id" }
    $summary.run_id = $runId
    Log "maa task start run_id=$runId trace_file=$($startRes.trace_file)"
    $summary.checks += "cli_task_start"

    # wait running + first trace node
    $deadline = (Get-Date).AddSeconds(15)
    $runningOk = $false
    while ((Get-Date) -lt $deadline) {
        $st = Get-MaaStatus
        if ($st.state -eq "error") { Fail "error while waiting run start: $($st.last_error | ConvertTo-Json -Compress)" }
        if ($st.current_run -and $st.current_run.node -and -not $st.current_run.paused) {
            $runningOk = $true
            $summary.last_node = [string]$st.current_run.node
            break
        }
        Start-Sleep -Milliseconds 100
    }
    if (-not $runningOk) { Fail "run did not reach running+trace within 15s" }
    Log "run running first_node=$($summary.last_node)"

    $pauseRes = Invoke-MaaJson "task pause" @("task", "pause") "task-pause.json"
    if ($pauseRes.requested -ne $true) { Fail "task.pause did not accept request" }
    $deadline = (Get-Date).AddSeconds(15)
    $pausedOk = $false
    while ((Get-Date) -lt $deadline) {
        $st = Get-MaaStatus
        if ($st.state -eq "paused") { $pausedOk = $true; break }
        if ($st.state -eq "error") { Fail "error while pausing" }
        if ($st.state -eq "connected" -and -not $st.current_run) { Fail "run completed before pause took effect" }
        Start-Sleep -Milliseconds 100
    }
    if (-not $pausedOk) { Fail "run did not enter paused within 15s" }
    Log "maa task pause -> state=paused node=$($st.current_run.node)"
    $summary.checks += "cli_task_pause"

    $tracePaused = Invoke-MaaJson "trace query paused" @("trace", "query", "--run-id", $runId, "--limit", "1") "trace-query-paused.json"
    $countPaused = [int]$tracePaused.run_summary.trace_count
    Start-Sleep -Milliseconds 1000
    $tracePaused2 = Invoke-MaaJson "trace query paused 2" @("trace", "query", "--run-id", $runId, "--limit", "1")
    if ([int]$tracePaused2.run_summary.trace_count -ne $countPaused) { Fail "trace grew while paused via CLI" }
    Log "paused trace_count stable at $countPaused"
    $summary.checks += "cli_trace_query_while_paused"

    $resumeRes = Invoke-MaaJson "task resume" @("task", "resume") "task-resume.json"
    if ($null -eq $resumeRes) { Fail "task.resume returned null" }
    $deadline = (Get-Date).AddSeconds(15)
    $resumedOk = $false
    while ((Get-Date) -lt $deadline) {
        $st = Get-MaaStatus
        if ($st.state -eq "running" -and $st.current_run -and -not $st.current_run.paused) { $resumedOk = $true; break }
        if ($st.state -eq "connected" -and -not $st.current_run) { Fail "run completed unexpectedly after resume before stop" }
        Start-Sleep -Milliseconds 100
    }
    if (-not $resumedOk) { Fail "run did not resume within 15s" }
    Log "maa task resume -> state=running"
    $summary.checks += "cli_task_resume"

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $stopRes = Invoke-MaaJson "task stop" @("task", "stop") "task-stop.json"
    $sw.Stop()
    if ($stopRes.stopped -ne $true -or $stopRes.state -ne "connected") {
        Fail "task.stop unexpected: $($stopRes | ConvertTo-Json -Compress)"
    }
    Log "maa task stop -> state=$($stopRes.state) stopped=$($stopRes.stopped) elapsed_ms=$($sw.ElapsedMilliseconds)"
    $summary.checks += "cli_task_stop"

    # --- trace query / last / log query after stop ---
    $traceQuery = Invoke-MaaJson "trace query" @("trace", "query", "--run-id", $runId, "--limit", "2000") "trace-query.json"
    if ($traceQuery.run_summary.status -ne "stopped") { Fail "trace.query summary status=$($traceQuery.run_summary.status)" }
    $summary.run_status = [string]$traceQuery.run_summary.status
    $summary.trace_count = [int]$traceQuery.run_summary.trace_count
    if ($summary.trace_count -lt 1) { Fail "trace.query empty after stopped run" }
    Log "maa trace query run_id=$runId status=stopped traces=$($summary.trace_count)"
    $summary.checks += "cli_trace_query"

    $lastAfter = Invoke-MaaJson "trace last after" @("trace", "last", "--limit", "10") "trace-last.json"
    if (@($lastAfter).Count -lt 1) { Fail "trace.last empty after run" }
    Log "maa trace last returned $(@($lastAfter).Count) traces"
    $summary.checks += "cli_trace_last_after_run"

    $logs2 = Invoke-MaaJson "log query after run" @("log", "query", "--level", "info", "--limit", "50") "log-query-after.json"
    if (@($logs2).Count -lt 1) { Fail "log.query empty after run" }
    Log "maa log query after run returned $(@($logs2).Count) entries"
    $summary.checks += "cli_log_query_after_run"

    # --- events --follow --json (replay via isolated daemon) ---
    $evRun = Invoke-Native $Maa @("events", "--follow", "--json", "--since-seq", "0", "--max-events", "512", "--timeout-secs", "1")
    if ($evRun.ExitCode -ne 0) { Fail "maa events --follow --json failed (exit $($evRun.ExitCode)): $($evRun.Lines -join ' ')" }
    $eventFrames = @()
    $eventKinds = @()
    foreach ($line in @($evRun.Lines)) {
        $t = ([string]$line).Trim()
        if (-not $t) { continue }
        Assert-NoToken $t "events --follow"
        if (-not $t.StartsWith("{")) { Fail "events --follow --json emitted non-JSON line: $t" }
        $obj = $t | ConvertFrom-Json
        if ($obj.method -ne "event" -and $obj.method -ne "log") { Fail "unexpected stream frame: $t" }
        $eventFrames += $t
        if ($obj.method -eq "event") { $eventKinds += [string]$obj.params.kind }
    }
    $summary.events_count = $eventFrames.Count
    if ($eventFrames.Count -lt 1) { Fail "events --follow --json produced no frames" }
    if (-not ($eventKinds -contains "run.finished")) { Fail "events stream missing run.finished" }
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText((Join-Path $Art "events-follow.ndjson"), ($eventFrames -join "`n") + "`n", $utf8NoBom)
    Log "maa events --follow --json frames=$($eventFrames.Count) kinds_include=run.finished"
    $summary.checks += "cli_events_follow_json"

    $disconnect = Invoke-MaaJson "disconnect" @("disconnect") "disconnect.json"
    if ($disconnect.state -ne "idle") { Fail "maa disconnect state=$($disconnect.state)" }
    Log "maa disconnect -> idle"
    $summary.checks += "cli_disconnect"

    $shutdown = Invoke-MaaJson "shutdown" @("shutdown") "shutdown.json"
    if ($shutdown.ok -ne $true) { Fail "maa shutdown did not return ok" }
    Log "maa shutdown -> ok"
    $summary.checks += "cli_shutdown"
    $summary.result = "PASS"
} catch {
    $failure = [string]$_
    Log "FAIL: $failure"
    $summary.error = $failure
} finally {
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
