# M1-A 真机联调报告（模板 · `docs/acceptance/m1-a-report.md`）

> 状态：**A5 已完成，A6 命令/环境变量/回传清单已冻结（2026-12-19）**；复制为 `docs/acceptance/m1-a-report.md`，由用户在 Win11 侧执行并回传，助手整理结论；**不得包含 bearer token 或 `daemon-*.json` / discovery 文件内容**。

## 0. A6 冻结命令 / 环境变量 / 回传清单（2026-12-19 冻结）

### 0.1 环境变量（Win11 PowerShell 5.1+，按本机实际路径调整）

```powershell
$Root = "D:\maa-rs-m1\maa-rs"
Set-Location $Root
try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false) } catch {}
$OutputEncoding = New-Object System.Text.UTF8Encoding($false)

$env:CARGO_BUILD_JOBS = "4"      # 正常构建保留 4；遇 ort-sys DirectML error 32/5 按 checklist §1.1 处理（guard 脚本会自动处理链接；或临时改 1 重试一次）
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
$env:OPENCV_INCLUDE_PATHS = "C:\opencv\build\include"
$env:OPENCV_LINK_PATHS = "C:\opencv\build\x64\vc16\lib"
$env:OPENCV_LINK_LIBS = "opencv_world510"
$env:MAA_TEST_ADB_SERIAL = "127.0.0.1:16384"   # 替换为 adb devices 实际 serial
$env:MAA_ADB_PATH = "D:\MuMuPlayer\nx_main\adb.exe"
$env:MAA_MINITOUCH_ROOT = "$Root\vendor\MaaAssistantArknights\resource\minitouch"
$env:MAA_TEST_ADB_TOUCH_MODE = "auto"          # 可选 auto|minitouch|maatouch|adbinput
$env:MAA_LOG_LEVEL = "info"                    # 排障可设 debug
```

前置：`adb devices` 中 serial 为 `device`；模拟器横屏 1280×720；国服客户端停在“开始唤醒”界面；**不要**删除现有 `vendor`/`target`，不要重新 bootstrap vendor。

### 0.2 离线回归（每步记录退出码；失败即停并回传原始输出）

```powershell
cargo test -p maa-types --lib
cargo test -p maa-core --test core_flow -- --nocapture
cargo test -p maa-ipc -- --nocapture
cargo test -p maa-task --test a3
cargo test -p maa-vision --test template_ex
cargo test -p maa-core --test a4
cargo test -p maa-ipc --test a5
cargo test -p maa-cli
cargo run -q -p xtask -- schemas --check
powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m0.ps1
```

### 0.3 A4/A5 真机脚本（各只跑一次；失败不要反复重试）

```powershell
# A4：暂停/恢复/停止 ≤2s、空闲断开队列保留、运行中 adb disconnect ≤5s error，并自动 adb connect 恢复
powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m1-a4.ps1 `
  -AdbPath "D:\MuMuPlayer\nx_main\adb.exe" -Serial "127.0.0.1:16384"

# A5：maa CLI 全子命令 + events --follow --json + CLI pause/resume/stop + 冻结故障 trace 校验
powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m1-a5.ps1 `
  -AdbPath "D:\MuMuPlayer\nx_main\adb.exe" -Serial "127.0.0.1:16384"
```

- A4 通过判据：`artifacts\windows-m1-a4\summary.json` `result=PASS`，checks 含 `pause_applied`、`paused_no_trace`、`resume_progress`、`stop_within_2s`、`stop_trace_status`、`run_finished_stopped_event`、`idle_disconnect_state`、`queue_retained`、`midrun_adb_disconnect_within_5s`、`failure_device_error_trace`、`failure_run_finished_event`、`adb_restored_and_reconnected`；`stop_elapsed_ms<=2200`（含 IPC 开销）、`adb_disconnect_elapsed_ms<=5000`。
- A5 通过判据：`artifacts\windows-m1-a5\summary.json` `result=PASS`，checks 含 `daemon_ping/cli_discover/cli_status/cli_rpc/cli_resource_info/cli_resource_validate/cli_resource_resolve/cli_task_catalog/cli_config_get_patch/cli_log_query/cli_trace_last/cli_connect/cli_screenshot/cli_frame_get/cli_task_queue_crud/cli_task_start/cli_task_pause/cli_trace_query_while_paused/cli_task_resume/cli_task_stop/cli_trace_query/cli_trace_last_after_run/cli_log_query_after_run/cli_events_follow_json/cli_disconnect/cli_shutdown/fault_trace_fixture`（若传 `-SkipResourceValidate` 则无 validate check；默认不跳过）。
- 失败回传：`summary.json`、`verify-m1-a4.log` / `verify-m1-a5.log`、`daemon.stdout.log` / `daemon.stderr.log` 最后 50 行；**不要回传** `runtime\daemon.json` 或任何 discovery 文件（含 token）。

### 0.4 连续 3 次 StartUp（A6 真机门禁；不启动 GUI）

每次开始前**人工把国服客户端重新停在“开始唤醒”界面并等待画面稳定**（冷启动/重启客户端不在 M1-A 自动化范围）。使用隔离 discovery（位于 `artifacts\windows-m1-a6\daemon.json`，**含 token，绝不回传**）：

```powershell
New-Item -ItemType Directory -Force artifacts\windows-m1-a6 | Out-Null
$env:MAA_RS_DAEMON = (Join-Path $Root "artifacts\windows-m1-a6\daemon.json")
$maad = Start-Process -FilePath "$Root\target\debug\maad.exe" `
  -ArgumentList @("--resource", "$Root\vendor\MaaAssistantArknights\resource", "--state-dir", "$Root\artifacts\maa-state-a6") `
  -PassThru -WindowStyle Hidden -RedirectStandardOutput "$Root\artifacts\windows-m1-a6\daemon.stdout.log" `
  -RedirectStandardError "$Root\artifacts\windows-m1-a6\daemon.stderr.log"
Start-Sleep -Seconds 2
& "$Root\target\debug\maa.exe" ping
& "$Root\target\debug\maa.exe" connect --adb-path $env:MAA_ADB_PATH --serial $env:MAA_TEST_ADB_SERIAL --touch-mode auto
```

对 `run = 1..3` 依次执行（每次把 `runN` 替换为实际序号；若 `run_summary.status` 不是 `completed` 立即停止回传）：

```powershell
$run = 1
$add = & "$Root\target\debug\maa.exe" task append --type StartUp --params '{\"start_game_enabled\":false}' | ConvertFrom-Json
$start = & "$Root\target\debug\maa.exe" task start | ConvertFrom-Json
$runId = $start.run_id
do {
  Start-Sleep -Milliseconds 500
  $st = (& "$Root\target\debug\maa.exe" status --json | ConvertFrom-Json)
} while ($st.state -eq "running" -or $st.state -eq "paused")
$tq = (& "$Root\target\debug\maa.exe" trace query --run-id $runId --limit 2000 | Out-String)
[IO.File]::WriteAllText("$Root\artifacts\windows-m1-a6\run$run-trace-query.json", $tq, (New-Object System.Text.UTF8Encoding($false)))
$shot = (& "$Root\target\debug\maa.exe" screenshot | ConvertFrom-Json)
$shot | ConvertTo-Json -Depth 6 | ForEach-Object {
  [IO.File]::WriteAllText("$Root\artifacts\windows-m1-a6\run$run-final-frame.json", $_ + "`n", (New-Object System.Text.UTF8Encoding($false)))
}
$ev = (& "$Root\target\debug\maa.exe" events --follow --json --since-seq 0 --max-events 512 --timeout-secs 1 | Out-String)
[IO.File]::WriteAllText("$Root\artifacts\windows-m1-a6\run$run-events.ndjson", $ev, (New-Object System.Text.UTF8Encoding($false)))
```

每次运行后人工把游戏界面重置回“开始唤醒”，再执行下一次；3 次后收尾（窗口 0.4 中 `$maad` 进程）：

```powershell
& "$Root\target\debug\maa.exe" disconnect
& "$Root\target\debug\maa.exe" shutdown
Remove-Item Env:MAA_RS_DAEMON -ErrorAction SilentlyContinue
# 只确认 discovery 已删除，不回传其内容：
Test-Path "$Root\artifacts\windows-m1-a6\daemon.json"
```

> 若上述 PowerShell 手工命令在 PS5.1 下因管道/引号行为异常，也可先按 A3 已验证路径运行 `scripts\windows\verify-m1-a3.ps1 -AdbPath ... -Serial ...` 三次（每次重置界面后执行），把三次 `artifacts\windows-m1-a3` 下的 `summary.json`、`verify-m1-a3.log`、`trace-query.json`、最终帧另行归档命名为 `run1/2/3-*`，并在报告中注明。A6 记录字段仍按下表填写。

### 0.5 A6 回传清单（不放 daemon/discovery 文件）

1. 离线回归每条命令退出码/通过数摘要；`verify-m0.ps1` 末尾 `PASS` 行与日志尾部；
2. A4 `artifacts\windows-m1-a4\summary.json`、`verify-m1-a4.log`、`daemon.stdout.log`、`daemon.stderr.log`（失败时最后 50 行）；A5 同理 `artifacts\windows-m1-a5\*`；
3. 连续 3 次 StartUp 的 `runN-trace-query.json`（或三次 `trace-query.json`）、`runN-final-frame.json` 与每轮最终截图 PNG、`runN-events.ndjson`、`trace.jsonl`（可按 run 目录打包，禁止含 `daemon*.json`）；
4. 关键 `frame.get` 输出与首帧/主界面帧路径；`log query` 输出（已脱敏）；
5. 填写完成的 `docs\acceptance\m1-a-report.md` 内容；
6. 明确声明未回传任何 `daemon*.json` / discovery / token 文件。

## 1. 环境与版本

| 项 | 值 |
| --- | --- |
| 日期 / 操作人 | |
| 模拟器与版本（MuMu 12 / 雷电 / AVD） | |
| ADB 端口/serial（`adb devices` 输出，非推测） | |
| Android 版本 / ABI（`adb shell getprop ro.product.cpu.abi`） | |
| 分辨率（`adb shell wm size`） | 期望 `Physical size: 1280x720` |
| 国服客户端停在界面 | 开始唤醒 |
| Rust / 工具链 / 包版本（zip 名） | |
| `maa` 可执行文件版本/commit | |
| 环境变量（`MAA_TEST_ADB_SERIAL`/`MAA_ADB_PATH`/`MAA_MINITOUCH_ROOT` 等，**不含 token**） | |

## 2. 前置冒烟

- `verify-m0.ps1` 末尾 PASS 行与 OCR 结果：待填。
- `cargo test -p maa-controller --test adb_real -- --nocapture` 输出摘要（5 帧延迟 samples_ms、metrics、touch_probe backend/ABI/fallback_reason）：待填。
- 结果（通过/失败+原因）：待填。

## 3. 连续 3 次 StartUp（不启动 GUI，CLI/daemon 无 GUI 路径）

> 使用 §0.4 冻结命令（或三次 `verify-m1-a3.ps1`，每次重置到开始唤醒界面）。每次记录：

| 运行 | run_id | 起始界面 | 结束界面 | 结果 | 步数/耗时 | trace 文件路径 | 首帧/主界面帧 path | 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | | 开始唤醒 | | | | | | |
| 2 | | 开始唤醒 | | | | | | |
| 3 | | 开始唤醒 | | | | | | |

## 4. 控制与降级场景（§5.2）

| 场景 | 操作 | 期望 | 实测（状态/耗时/事件顺序） | 证据文件 |
| --- | --- | --- | --- | --- |
| 暂停 | running 中 `task.pause`，再 `task.resume` | 下一决策边界生效；trace 连续；paused→running | | |
| 停止 | running 中 `task.stop` | ≤2 s 回 `connected`；`run.finished(stopped)` | | |
| 运行中 ADB 断开 | 运行中拔线/关模拟器 | ≤5 s `error`；`run.finished(failed, DeviceError, retriable=true)`；trace 有失败节点/动作 | | |
| 空闲断开 | `core.disconnect` | `connection.changed{connected:false}`，队列保留 | | |

## 5. AI 三问预演（仅凭一次 `trace.query` JSON）

> 使用已冻结的 `testdata/fault_runs/startup_fail_trace.json`、问题与标准答案见 `docs/acceptance/m1-ai-trace-qa.md`；外部 AI 复演时只提供一次 `trace.query` JSON，记录模型/客户端、是否提供源码（应为否）、是否提供 GUI 日志（应为否）。

| 问题 | 答案 | 正确性 | 依据字段（seq/node/attempt/reason_code/action） |
| --- | --- | --- | --- |
| 哪一步失败？ | | /3 | |
| 分支原因？ | | /3 | |
| 动作结果？ | | /3 | |

## 6. 帧引用与 ROI/裁剪

| frame_id | path / crop_path | width×height | roi | source_frame_id | 关联 trace seq |
| --- | --- | --- | --- | --- | --- |
| | | | | | |

## 7. 问题与修复记录

| # | 现象/日志摘录 | 根因 | 云端修复（commit/zip 名） | 复测结果 |
| --- | --- | --- | --- | --- |
| | | | | |

## 8. 门禁结论

- 连续 3 次 StartUp 成功：是 / 否
- A2–A5 判据全部满足：是 / 否
- 降级 4 项全部通过：是 / 否
- AI 三问 3/3：是 / 否
- 是否允许进入 M1-B 接 GUI：是 / 否
- 结论人/时间：
