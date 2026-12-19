# M1-B 最小 GUI 真机验证报告

> 状态：**M1-B 最小闭环本地真机验证 PASS（方式 B：编译产物 `maa-desktop.exe` + 方式 A：`cargo tauri dev`，2026-12-19）**。完整 Suite A / Suite B 验收另行归档。本报告不包含任何 bearer token，也不包含 `daemon*.json` / discovery 文件内容。

## 1. 环境

| 项 | 值 |
| --- | --- |
| 日期 / 操作人 | 2026-12-19 / Yi41（Win11 本地） |
| daemon | `target\debug\maad.exe` pid 31672，version 0.1.0，state-dir `artifacts\windows-m2-b\state`，resource CN 4076 节点 / 2918 模板 / 285 警告 / OCR `PP-OCRv6_small_rec_infer` |
| GUI | `apps\desktop\src-tauri\target\debug\maa-desktop.exe` pid 11728，窗口标题 `MAA · Rust 控制台 (M1 最小闭环)` |
| 模拟器 | MuMu 12，`D:\MuMuPlayer\nx_main\adb.exe`，serial `127.0.0.1:16384`，1280×720，国服客户端 |
| 工具链 | rustc/cargo 1.100.1，tauri-cli 2.13.1，node v22.23.2 |

## 2. 实现范围

- 后端（`apps/desktop/src-tauri`）：`daemon_status`、`rpc_call_proxy`、`stream_drain`；后台 `stream_worker` 订阅 `events.subscribe{since_seq, logs:true}`，独立 WS + bearer，token 只从 discovery 读取、不暴露给 JS；同 daemon 断线按最大 event seq 续订补发，新 daemon 以 `core.status.seq` 为起点。
- 客户端核心（`crates/maa-desktop-core`）：新增 `follow_events_at` 事件流订阅，`tests/reconnect.rs` 6 tests PASS（含 ack/event/log 转发与 `since_seq` 回放）。
- 前端（`apps/desktop/src`）：
  1. 设备连接：ADB 路径、serial、触控模式（auto/minitouch/maatouch/adb input）、连接/断开、core 状态与错误横幅；
  2. 任务选择：`task.catalog` 展示 StartUp（已实现），添加到队列/移除，队列项参数 `start_game_enabled=false`；
  3. 运行控制：开始/暂停/恢复/停止按状态机禁用/启用，显示当前 run/node/recent event；
  4. NodeTrace 简要面板：seq/node/attempt/结果/reason_code/动作/耗时，行选中显示完整 NodeTrace JSON；
  5. 结构化事件 / 实时日志 tab（1 s 轮询 `log.query` + 300 ms drain 流，合并去重）；
  6. 顶部保持 M0 daemon/resource 状态栏与自动重连，OCR 文案省略 + tooltip。

## 3. 真机验证记录（方式 B）

| 轮次 | 操作 | 结果 | 证据 |
| --- | --- | --- | --- |
| 连接 | UIA 点击 `连接`（`btn-connect`） | `connected · 1280×720 · 127.0.0.1:16384`，事件流已连接，`已连接 · connected` | `gui-01-connected.png` |
| 队列 | 点击 `添加 StartUp 到队列` | 队列 #1 StartUp pending `{"start_game_enabled":false}`，开始按钮启用 | `gui-02-queued.png` |
| StartUp 运行 1 | 点击 `开始` | 运行中 `state=running`，trace 实时增长；随后自动完成：`state=connected`，task #1 `done`，122 条 NodeTrace，事件 `#131 state.changed connected` / `#132 run.finished completed steps=122 trace_count=122` / `#133 task.finished status=completed`；日志 129 条无乱码 | `gui-03-running.png`、`gui-05-completed.png`、`gui-06-logs.png` |
| 暂停 | 重置游戏回“开始唤醒”后添加 #2 并开始，3 s 后点击 `暂停` | `已暂停 · paused`；当前节点停在 `StartUp@BiliBiliNoMorePromptsNextTime`；事件 `#146 task.paused`、`#147 state.changed paused (previous=running)`；trace 131；按钮状态 start/pause 禁用、resume/stop 启用 | `before-gui-run2.png`、`gui-07-paused.png` |
| 恢复 | 点击 `恢复`，等 3 s | `运行中 · running`，trace 155（恢复后继续推进） | 控制台状态与事件序列 |
| 停止 | 点击 `停止`，2 s 内检查 | 任务 #2 `stopped`，`state=connected`；事件 `#175 run.finished status=stopped steps=33 trace_count=33`、`#176 task.finished task_id=2 status=stopped`；trace 155；`maa status` 显示 `state=connected queue=2` | `gui-08-stopped.png` |

| 方式 A 启动 | `cargo tauri dev`（cargo-tauri 2.13.1） | 4.23 s 编译完成并启动 `target\debug\maa-desktop.exe`（新 pid 72564，窗口标题一致）；无 discovery 时正确显示“daemon 未运行 · 等待启动 maad…”与错误横幅；日志 `tauri-dev.stderr.log` | `gui-00-tauri-dev.png`、`tauri-dev.stderr.log` |

收尾：`maa.exe shutdown` 返回 `{"ok": true}`（exit 0）；关闭 `maa-desktop.exe`；确认 `%LOCALAPPDATA%\maa-rs\daemon.json` 已删除（`discovery_exists=False`）。未外发任何 discovery / token 文件。

## 4. 测试与回归（本地执行）

| 检查 | 结果 |
| --- | --- |
| 主 workspace `cargo fmt --all -- --check` | PASS（exit 0） |
| 主 workspace `cargo clippy --workspace --all-targets -- -D warnings` | PASS（exit 0） |
| 主 workspace `cargo test --workspace -- --nocapture` | PASS（exit 0；全部测试套件通过，含 `maa-desktop-core` 6 tests、`core_flow` 6、`a4` 6、`a3` 12、`template_ex` 4、`a5` 2、`ipc` 3、`ipc_a2` 3 等） |
| GUI workspace `cargo fmt --all -- --check` | PASS（exit 0） |
| GUI workspace `cargo clippy --all-targets -- -D warnings` | PASS（exit 0） |
| GUI workspace `cargo build` | PASS（exit 0，生成 `target\debug\maa-desktop.exe`） |
| `node --check apps/desktop/src/main.js` | PASS |

## 5. 截图归档（`artifacts\windows-m2-b\`）

`before-gui-run.png`、`before-gui-run2.png`、`gui-00-tauri-dev.png`、`gui-01-connected.png`、`gui-02-queued.png`、`gui-03-running.png`、`gui-05-completed.png`、`gui-06-logs.png`、`gui-07-paused.png`、`gui-08-stopped.png`（均为本地验证产物，已被 `.gitignore` 排除）。

## 6. 未完成 / 后续

- 调用 `cargo tauri dev`（方式 A）已验证能编译并启动窗口（无 daemon 场景），但没有在方式 A 下再跑一遍完整 StartUp 链路；完整链路验证使用的是方式 B。
- M1-B 基础设置区域（`config.get/patch` 表单）未做进最小 GUI；当前通过 CLI/RPC 可用。
- Suite A / Suite B 完整验收报告与 AI 三问正式存档仍按 `docs/m1-kickoff.md` §7 后续补齐。