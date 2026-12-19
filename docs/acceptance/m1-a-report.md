# M1-A 真机联调报告

> 状态：**Win11 本地验收 PASS（2026-12-19）**。本报告不包含任何 bearer token，也不包含 `daemon*.json` / discovery 文件内容。A6 使用 `scripts\windows\verify-m1-a3.ps1` 在每次重置界面后连续执行 3 次 StartUp 并归档至 `artifacts\windows-m1-a6\run1/2/3-*`。

## 1. 环境与版本

| 项 | 值 |
| --- | --- |
| 日期 / 操作人 | 2026-12-19 / Yi41（Win11 本地） |
| 模拟器与版本（MuMu 12 / 雷电 / AVD） | MuMu 12，`D:\MuMuPlayer\nx_main\adb.exe` |
| ADB 端口/serial（`adb devices` 输出，非推测） | `127.0.0.1:16384`，状态 `device`；仅操作该 serial |
| Android 版本 / ABI（`adb shell getprop ro.product.cpu.abi`） | `x86_64` |
| 分辨率（`adb shell wm size`） | 截屏实测 `1280x720`（控制器校验通过；`wm size` 报 `Physical size: 720x1280`，SurfaceOrientation=1） |
| 国服客户端停在界面 | 开始唤醒（每轮开始前均已截图确认） |
| Rust / 工具链 / 包版本（zip 名） | rustc 1.100.1 / cargo 1.100.1；本地仓库基线 `974f619`（A4/A5 本地状态） |
| `maa` 可执行文件版本/commit | maad/maa 0.1.0；原型协议 1 |
| 环境变量（`MAA_TEST_ADB_SERIAL`/`MAA_ADB_PATH`/`MAA_MINITOUCH_ROOT` 等，**不含 token**） | `CARGO_BUILD_JOBS=4`、`LIBCLANG_PATH=C:\Program Files\LLVM\bin`、`OPENCV_INCLUDE_PATHS=C:\opencv\build\include`、`OPENCV_LINK_PATHS=C:\opencv\build\x64\vc16\lib`、`OPENCV_LINK_LIBS=opencv_world510`；脚本显式传 `-AdbPath`、`-Serial 127.0.0.1:16384` |

## 2. 前置冒烟

- `verify-m0.ps1` 末尾 PASS 行：`[13:32:21] PASS: automated checks completed. Artifacts: D:\maa-rs-m1\maa-rs\artifacts\windows-m0`；OCR：`OCR_EVAL total=95 matched=95 rate=1.0000 threshold=0.98 sha_errors=0 -> PASS`。日志：`artifacts\windows-m0\verify-m0.log`。
- 本地 A4/A5 真机 summary 已为 PASS：`artifacts\windows-m1-a4\summary.json`（20 checks）、`artifacts\windows-m1-a5\summary.json`（27 checks，method_count=27）。A3 真机 PASS 见 `artifacts\windows-m1-a3\summary.json`（15 checks）。
- 结果：**通过**。本地工具曾对 `verify-m0.ps1` 首次运行触发 600s 超时中断，随后脱离重跑完成并 PASS；属于本地工具超时，不是脚本或代码失败。

## 3. 连续 3 次 StartUp（不启动 GUI，CLI/daemon 无 GUI 路径）

> 三轮均通过 `scripts\windows\verify-m1-a3.ps1 -AdbPath "D:\MuMuPlayer\nx_main\adb.exe" -Serial "127.0.0.1:16384"` 执行；每轮前使用 adb 仅对 `127.0.0.1:16384` 重启客户端并人工/截图确认回到“开始唤醒”。三轮 `summary.json` 均 `result=PASS`（15 checks 全过），trace 中 `unsupported=0`、`decision.outcome=error` 为 0，均到达主界面大厅。

| 运行 | run_id | 起始界面 | 结束界面 | 结果 | 步数/耗时 | trace 文件路径 | 首帧/主界面帧 path | 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | `run-1797670533132-01` | 开始唤醒（`reset-run1.png`） | 主界面大厅（终端/编队/干员可见） | completed / PASS | trace_count=139，unique_nodes=21，trace 耗时 35.86s（脚本墙钟 49.8s，含 build 5.15s） | `artifacts\windows-m1-a6\run1-trace-query.json` | `artifacts\windows-m1-a6\reset-run1.png` / `run1-final-frame.png`（trace 末帧 adb-19） | unsupported=0，error=0；action ClickSelf=4、ClickRect=1；`StartUpBegin` candidate-list matched index=3（4 候选） |
| 2 | `run-1797670686953-01` | 开始唤醒（`reset-run2.png`） | 主界面大厅 | completed / PASS | trace_count=122，unique_nodes=21，trace 耗时 26.00s（脚本墙钟 36.9s，含 build 4.24s） | `artifacts\windows-m1-a6\run2-trace-query.json` | `artifacts\windows-m1-a6\reset-run2.png` / `run2-final-frame.png`（trace 末帧 adb-13） | unsupported=0，error=0；action ClickSelf=1；`run2-after.png` 复核大厅 |
| 3 | `run-1797670785189-01` | 开始唤醒（`reset-run3.png`） | 主界面大厅 | completed / PASS | trace_count=122，unique_nodes=21，trace 耗时 25.00s（脚本墙钟 36.1s，含 build 4.11s） | `artifacts\windows-m1-a6\run3-trace-query.json` | `artifacts\windows-m1-a6\reset-run3.png` / `run3-final-frame.png`（trace 末帧 adb-13） | unsupported=0，error=0；action ClickSelf=1；`run3-after.png` 复核大厅 |

三轮 `runN-summary.json`、`runN-verify.log` 均已归档在 `artifacts\windows-m1-a6\`；每次脚本启动均打印 `ort-directml-guard OK: real DirectML.dll copies already present`。未归档或回传任何 `daemon*.json` / discovery 文件。

## 4. 控制与降级场景（§5.2）

数据来源：本地 `artifacts\windows-m1-a4\summary.json`（2026-12-19T13:32:33+08:00，result=PASS，20 checks）。

| 场景 | 操作 | 期望 | 实测（状态/耗时/事件顺序） | 证据文件 |
| --- | --- | --- | --- | --- |
| 暂停 | running 中 `task.pause`，再 `task.resume` | 下一决策边界生效；trace 连续；paused→running | `pause_applied`、`paused_no_trace`（pause_trace_count=4）、`resume_progress`（resume_trace_growth=3）全过 | `artifacts\windows-m1-a4\summary.json`、`verify-m1-a4.log` |
| 停止 | running 中 `task.stop` | ≤2 s 回 `connected`；`run.finished(stopped)` | `stop_elapsed_ms=36`；`stop_result.state=connected, stopped=true`；`run1_status=stopped`；`run_finished_stopped_event` | 同上 |
| 运行中 ADB 断开 | 运行中 `adb disconnect 127.0.0.1:16384` | ≤5 s `error`；`run.finished(failed, DeviceError, retriable=true)`；trace 有失败节点/动作 | `adb_disconnect_elapsed_ms=1184`；`run2_status=failed`，`run2_failed_node=StartUp@BiliBiliNoMorePromptsNextTime`，`run2_failed_reason_code=capture_failed`；错误 `maa_code=DeviceError, retriable=true`；随后 `adb_restored=true` 并重连成功 | 同上 |
| 空闲断开 | `core.disconnect` | `connection.changed{connected:false}`，队列保留 | `idle_disconnect_state=idle`；`queue_after_disconnect=[task1 stopped, task2 pending]`；重连后 `reconnect_queue_retained` 通过 | 同上 |

A5 CLI 与故障用例（本地 `artifacts\windows-m1-a5\summary.json`，result=PASS，27 checks）：method_count=27，resource_validate_errors=0；冻结故障 trace：`status=failed`、`failed_node=NextNode`、`failed_attempt=1`、`reason_code=action_failed`、`action_ok=false`。

## 5. AI 三问预演（仅凭一次 `trace.query` JSON）

> 使用已冻结的 `testdata/fault_runs/startup_fail_trace.json`，问题与标准答案见 `docs/acceptance/m1-ai-trace-qa.md`；外部 AI 仅获得 trace JSON，不提供源码与 GUI 日志。

| 问题 | 答案 | 正确性 | 依据字段（seq/node/attempt/reason_code/action） |
| --- | --- | --- | --- |
| 哪一步失败？ | `NextNode`，attempt=1 | 3/3 | `run_summary.status=failed`、`failed_node=NextNode`、`failed_attempt=1` |
| 分支原因？ | `StartUpBegin` 四个入口命中后进入 `NextNode` 分支；`MissingCheck` 未匹配而 `NextNode` 命中，随后失败 | 3/3 | `StartUpBegin` 候选列表 4 项；`MissingCheck matched=false`；`NextNode matched=true`；`failed_reason_code=action_failed` |
| 动作结果？ | `ClickSelf` 执行失败（`ok=false`，mock click failure，DeviceError retriable=true） | 3/3 | `action.kind=ClickSelf`、`action.ok=false`、`decision.reason_code=action_failed`、`error.maa_code=DeviceError`、`retriable=true` |

## 6. 帧引用与 ROI/裁剪

| frame_id | path / crop_path | width×height | roi | source_frame_id | 关联 trace seq |
| --- | --- | --- | --- | --- | --- |
| reset-run1.png / reset-run2.png / reset-run3.png | `artifacts\windows-m1-a6\` | 1280×720 | 无 | 无（adb 实机截图） | 每轮开始前起点确认 |
| adb-19（run1 末帧） | `artifacts\windows-m1-a6\run1-final-frame.png` | 1280×720 | 无 | 无 | run1 seq 139（最后 trace） |
| adb-13（run2 末帧） | `artifacts\windows-m1-a6\run2-final-frame.png` | 1280×720 | 无 | 无 | run2 最后 trace |
| adb-13（run3 末帧） | `artifacts\windows-m1-a6\run3-final-frame.png` | 1280×720 | 无 | 无 | run3 最后 trace |

A2 ROI 能力已在 A2/A3 验收覆盖（ROI 裁剪成功）；本次 A6 关注 3 次完整 StartUp 轨迹与主界面到达。

## 7. 问题与修复记录

| # | 现象/日志摘录 | 根因 | 本地修复（commit/文件） | 复测结果 |
| --- | --- | --- | --- | --- |
| 1 | `verify-m1-a3.ps1` JSON 参数双引号被 Windows CRT 剥掉；UTF-8 原生输出按 GBK 解码导致中文乱码 / `ConvertFrom-Json` 失败 | PowerShell 传参与控制台编码 | 已在本地脚本对 JSON 参数做 `\"` 转义并设置 `[Console]::OutputEncoding`/`$OutputEncoding` UTF-8（基线 `974f619`） | 本次 A6 三轮脚本正常解析 JSON 并 PASS |
| 2 | ort-sys DirectML 复制/删除符号链接出现 error 32 / error 5 | 构建并发与符号链接占用/删链失败 | `scripts\windows\ort-directml-guard.ps1` 在构建前检查并预置真实 18,527,776 字节 `DirectML.dll` 副本到 `target\debug\` 与 `examples\`，不删整个 target；脚本接入 verify-m0/m1-a2/a3/a4/a5 | 本次 A6 每轮构建均 `ort-directml-guard OK`，无 error 32/5 |
| 3 | `verify-m0.ps1` 首次运行撞本地工具 600s 超时 | 本地执行工具上限，非脚本/代码失败 | 后台脱离重跑 | 后续完整 PASS，日志无 FAIL，末行 PASS |

## 8. 门禁结论

- 连续 3 次 StartUp 成功：**是**（completed 3/3，trace 无 unsupported/error，均到达主界面大厅）
- A2–A5 判据全部满足：**是**（A2/A3/A4/A5 本地 summary 均 PASS）
- 降级 4 项全部通过：**是**（暂停/停止/运行中断开 ADB/空闲断开）
- AI 三问 3/3：**是**
- 是否允许进入 M1-B 接 GUI：**是**
- 结论人/时间：Yi41 / 2026-12-19