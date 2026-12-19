# M1-A4 验收报告：控制语义与降级（无 GUI）

- 日期：2026-12-19
- 状态：**Win11 真机验证 PASS（2026-12-19 本地 `artifacts\\windows-m1-a4\\summary.json`，20 checks；见 `docs/acceptance/m1-a-report.md` §4）**
- 工具链：rustc 1.100.1 / cargo 1.100.1（云端 Linux，系统 OpenCV 4.5.4，ONNX Runtime 1.31.0 动态链接）
- 关联：`docs/m1-kickoff.md` §5.2、`docs/protocol.md` §4.2/§5、`docs/acceptance/windows-m0-checklist.md`、`scripts/windows/verify-m1-a4.ps1`

## 1. 交付内容

| 模块 | 实现 |
| --- | --- |
| `maa-controller` 取消协议（`src/lib.rs`） | `Controller` trait 增加默认空实现的 `cancel_inflight()` / `clear_cancel()`（Mock 默认 no-op，不破坏现有实现）；`MockController` 增加 `fail_click` / `set_fail_click`（单次失败）与 `fail_click_after(n)` / `set_fail_click_after`（第 n+1 次 click 失败）用于故障注入测试 |
| ADB 可取消子进程（`src/adb.rs`） | `AdbConfig` 新增 `touch_timeout_ms: 4000`（默认 `capture_timeout_ms=4000`、`command_timeout_ms=10000` 仅用于 `get-state`；触控 setup/输入统一 4000 ms）；`AdbController` 增加 `CancelToken` + `ChildSlot` 记录活跃 adb 子进程，`cancel_inflight()` 置位并 kill 当前子进程并拒绝新命令，`clear_cancel()` 复位；`run_adb` 走 `run_process_cancelable`，取消/超时路径不 join 管道读线程（避免后代进程持管道阻塞），返回 `ProcError::Cancelled`/`Timeout`；新增单测 `adb_config_timeouts_fit_mid_run_disconnect_budget` 与 Unix 下 `cancel_inflight_kills_blocked_child_and_reset_allows_new_command`（临时脚本阻塞命令，取消 <800 ms，取消后拒绝新命令、reset 后可成功） |
| Core 运行控制（`maa-core/src/lib.rs`） | `RunControl` 持有共享 `cancel: Arc<AtomicBool>`；`request_stop` 置位；`stop_run_and_wait` / `request_shutdown` / `disconnect` 调用活跃控制器的 `cancel_inflight()`；`execute_run` 使用共享 cancel（不再用局部未共享的 `AtomicBool::new(false)`），运行结束后 `clear_cancel()`；`task_start` / `screenshot` 前清 cancel，保证取消后可再次运行 |
| Task 引擎取消语义（`maa-task/src/lib.rs`） | 在 capture 报错、observe 后、动作前、动作失败后检查 `ctx.cancel`；取消时返回 `Cancelled("stopped")`，避免被取消的 adb capture/click 被记成 `capture_failed`/`action_failed` 错误 trace；`run_chain` 同步补齐；pre/postDelay 分片 sleep 检查暂停/停止边界；暂停仍只在决策边界生效，不打断进行中的单步，保持 A2 的 Gated 测试语义 |
| 事件与队列语义 | 运行中 `task.stop` / `core.disconnect` 取消 in-flight，2 s 内回到 `connected` / `idle`；`run.finished(stopped)` 已发出；队列中停止任务保留为 stopped、后续 pending 保留；运行中设备失败 5 s 内 `run.finished(failed, DeviceError, retriable=true)`、`connection.changed(error, connected=false)`、`state=error`、`last_error=DeviceError`；显式空闲 `core.disconnect` 发 `connection.changed(disconnected)` + `state.changed(idle)` 并清空 `last_error`、保留队列；空闲设备意外离线（screenshot capture 失败）置 error + `connection.changed(error, false)` + `last_error=DeviceError(retriable)`，随后显式 disconnect 回 idle 且队列仍保留 |
| Windows 脚本 | 新增 `scripts\\windows\\verify-m1-a4.ps1`（PS5.1 兼容：UTF8 输出编码、JSON `\\\"` 转义、接入 `ort-directml-guard.ps1`、隔离 discovery 并在 finally 删除，不打印/保存 token）：真实设备上 `pause→paused 无 trace 增长→resume 有 trace 增长→stop ≤2s`；空闲 `core.disconnect` 队列保留并重连；START 第二个任务后执行 `adb disconnect <serial>` 并测量到 `state=error` 的耗时（≤5000 ms），断言 `DeviceError/retriable=true/failed_node` 与 `run.finished(failed)` 事件，最后 `adb connect <serial>` + `core.connect` 恢复，写 `artifacts\\windows-m1-a4\\summary.json` / `verify-m1-a4.log` |
| 文档 | `docs/protocol.md` 更新 A4 取消语义、`touch_timeout_ms=4000`、task.stop 2s 硬保证、idle/offline 语义；`docs/acceptance/windows-m0-checklist.md` 与 `docs/m1-kickoff.md` 同步 A3 结果、A4 状态与 DirectML error 5/32 稳定规避 |

## 2. 云端自动验证（实际执行，2026-12-19）

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | **PASS**（exit 0） |
| `cargo clippy --workspace --all-targets -- -D warnings` | **PASS**（exit 0；修复测试 `needless_borrows_for_generic_args` 与 CLI `redundant_closure`） |
| `cargo test --workspace --no-fail-fast` | **PASS：82 passed / 0 failed**（exit 0；含 A4 新增 6 tests、A5 新增 2 tests、CLI 3 tests、controller 新增 2 tests） |
| `cargo test -p maa-controller --lib` | **PASS：15 passed**（exit 0） |
| `cargo test -p maa-core --test a4` | **PASS：6 passed**（exit 0） |
| `cargo test -p maa-core --test core_flow` | **PASS：6 passed**（exit 0） |
| `cargo run -q -p xtask -- schemas --check` | **PASS：`schemas OK (12 files)`**（exit 0） |
| `cargo run -q -p xtask -- startup-coverage --check` | **PASS**：aliases=99 executable_nodes=74 inherited_bases=8 scanned_nodes=80 edges=736 unresolved=0 unclassified_fields=0（exit 0） |
| `cargo run -q -p xtask -- validate-resource --json` | **PASS**：errors=0 / warnings=285（exit 0） |
| `cargo run -q -p xtask -- ocr-eval` | **PASS**：total=95 matched=95 rate=1.0000 threshold=0.98 sha_errors=0（exit 0） |
| `cargo test -p maa-desktop-core` | **PASS：5 passed / 0 failed**（exit 0） |
| `scripts/verify-m0-ipc.sh` | **PASS**（exit 0；token 脱敏、restart-reattach、旧 token 拒绝、discovery 清理） |

### 2.1 A4 测试覆盖（`crates/maa-core/tests/a4.rs`，6 passed）

1. 阻塞在 capture 的控制器被 stop 取消，2 s 内返回 connected/stopped，无 error trace，`clear_cancel` 后可再次运行并 completed；
2. 阻塞在 click 的控制器被 stop 取消，2 s 内回 connected，不产生 action_failed trace、click 未落库；
3. 运行中 `core.disconnect` 2 s 内 idle，事件顺序 `run.finished(stopped) < connection.changed(disconnected) < state.changed(idle)`，队列首任务 stopped、次任务 pending 保留，重连后 pending 任务可完成；
4. 模拟捕获 250 ms 后 `DeviceError` 的运行中断开，5 s 内 failed→state=error/connection.error、`last_error=DeviceError(retriable)`、`failed_node=StartUp/attempt1/failed_reason_code=capture_failed`、队列失败项+待执行项保留、`connection.changed(error, connected=false)`；
5. 空闲显式 `core.disconnect` 发 `connection.changed(connected=false, state=disconnected)`、idle、`last_error` 清空、队列 pending 保留、重连可跑；
6. 空闲设备离线（screenshot capture 失败）置 state=error/connection=error/`last_error=DeviceError(retriable)`、队列 pending 保留、`connection.changed(error,false)`，随后 disconnect 回 idle 且队列仍保留。显式 `core.disconnect` 语义保持 A2 的 idle，意外离线走 error。

## 3. Win11 本地复跑步骤（A4；待用户执行）

前置：按 `docs/acceptance/windows-m0-checklist.md` §1.1 环境变量；`adb devices` 中 serial 为 `device`；MuMu 12 1280×720 横屏；国服停在“开始唤醒”界面；不启动 GUI。

```powershell
cd D:\\maa-rs-m1\\maa-rs
$env:CARGO_BUILD_JOBS = "4"   # 遇 DirectML error 32/5 按 checklist §1.1；guard 脚本构建前会自动检查两个 DLL
powershell -ExecutionPolicy Bypass -File scripts\\windows\\verify-m1-a4.ps1 `
  -AdbPath "D:\\MuMuPlayer\\nx_main\\adb.exe" -Serial "127.0.0.1:16384"
```

通过判据（`artifacts\\windows-m1-a4\\summary.json` `result=PASS`）：
- checks 含 `daemon_ping`、`core_connect`、`core_screenshot`、`task_append`、`pause_applied`、`paused_no_trace`、`resume_progress`、`stop_within_2s`、`stop_trace_status`、`run_finished_stopped_event`、`idle_disconnect_state`、`queue_retained`、`reconnect_queue_retained`、`midrun_run_started`、`midrun_adb_disconnect_within_5s`、`failure_device_error_trace`、`failure_run_finished_event`、`adb_restored_and_reconnected`、`core_disconnect`、`daemon_shutdown`（实际以脚本输出为准）；
- `stop_elapsed_ms <= 2200`（含 IPC 开销；daemon 内 2 s 硬上限）、`adb_disconnect_elapsed_ms <= 5000`、`run2_status=failed`、`run2_failed_node` 非空、`error_after_disconnect.maa_code=DeviceError/retriable=true`；`adb_restored=true` 且重连 `connected`；
- 不保留 discovery 文件、不打印 token；脚本 finally 在异常退出时也会尝试 `adb connect` 恢复与清理 discovery。

失败回传：`artifacts\\windows-m1-a4\\summary.json`、`verify-m1-a4.log`、`daemon.stdout.log` / `daemon.stderr.log` 最后 50 行；**不要回传** `runtime\\daemon.json` 或任何 discovery 文件（含 token）。只跑一次；若 `adb disconnect` 场景中的 `adb` 语法或恢复失败，贴原始输出即可，不反复重试、不改源码。

## 4. 已知限制 / 待真机确认

- 云端只能验证 Mock/阻塞脚本注入路径；真实 MuMu ADB 断开后 `adb disconnect` 到 `state=error` 的实测耗时、`adb connect` 恢复和 Windows 上取消阻塞子进程的耗时需由 `verify-m1-a4.ps1` 回传确认。
- `trace.query` 仍仅内存环形 4096、`trace.keep_frames` 淘汰策略尚未实现；A6 再评估。
- 显式空闲 `core.disconnect` 保持 A2 的 idle 语义（`connection.changed(disconnected)`），与“空闲设备意外离线走 error”区分；如验收要求显式 disconnect 也进入 error 需先确认，当前按 §0.1-B 与 A2 兼容性实现。
