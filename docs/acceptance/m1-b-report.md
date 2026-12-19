# M1-B 最小 GUI 真机验证报告

> 状态：**M1-B 最小闭环本地真机验证 PASS**（方式 B：编译产物 `maa-desktop.exe` + 方式 A：`cargo tauri dev`，2026-12-19）；基础设置面板、Suite A、Suite B 已完成并归档。本报告不包含任何 bearer token，也不包含 `daemon*.json` / discovery 文件内容。

## 1. 环境

| 项 | 值 |
| --- | --- |
| 日期 / 操作人 | 2026-12-19 / Yi41（Win11 本地） |
| 模拟器 | MuMu 12，`D:\MuMuPlayer\nx_main\adb.exe`，serial `127.0.0.1:16384`，1280×720，国服客户端 |
| daemon | `target\debug\maad.exe`（首次联调 pid 31672；Suite A/B 轮 pid 45732），version 0.1.0，state-dir `artifacts\windows-m1-b\state`，resource CN 4076 节点 / 2918 模板 / 285 警告 / OCR `PP-OCRv6_small_rec_infer` |
| GUI | `apps\desktop\src-tauri\target\debug\maa-desktop.exe`（窗口标题 `MAA · Rust 控制台 (M1 最小闭环)`） |
| 工具链 | rustc/cargo 1.100.1，tauri-cli 2.13.1，node v22.23.2 |

## 2. 实现范围

- 后端（`apps/desktop/src-tauri`）：`daemon_status`、`rpc_call_proxy`、`stream_drain`；后台 `stream_worker` 订阅 `events.subscribe{since_seq, logs:true}`，独立 WS + bearer，token 只从 discovery 读取、不暴露给 JS；同 daemon 断线按最大 event seq 续订补发，新 daemon 以 `core.status.seq` 为起点。
- 客户端核心（`crates/maa-desktop-core`）：`follow_events_at` 事件流订阅，`tests/reconnect.rs` 6 tests PASS（含 ack/event/log 转发与 `since_seq` 回放）。
- 前端（`apps/desktop/src`）：
  1. 设备连接：ADB 路径、serial、触控模式（auto/minitouch/maatouch/adb input）、连接/断开、core 状态与错误横幅；
  2. 任务选择：`task.catalog` 展示已实现任务并支持勾选，按勾选追加到队列/移除（M1-B 仅 StartUp，同时固定 `start_game_enabled=false`；M2 已扩展 Award，见 `m2-award-slice.md`）；
  3. 运行控制：开始/暂停/恢复/停止按状态机禁用/启用，显示当前 run/node/recent event；
  4. NodeTrace 简要面板：seq/node/attempt/结果/reason_code/动作/耗时，行选中显示完整 NodeTrace JSON；
  5. 结构化事件 / 实时日志 tab（1 s 轮询 `log.query` + 300 ms drain 流，合并去重）；
  6. **基础设置面板（`config.get` / `config.patch`）**：ADB 路径、serial、log_level（trace/debug/info/warn/error）、keep_frames（1..512）可编辑并真实 patch 后回读；只读展示 resource variant、资源根、节点/模板/警告计数、OCR rec/det 版本、trace 目录；错误同时显示在顶部横幅与卡片内；不读取/展示 token；
  7. 顶部保持 M0 daemon/resource 状态栏与自动重连，OCR 文案省略 + tooltip。

## 3. 真机验证记录（首轮联调，方式 B）

| 轮次 | 操作 | 结果 | 证据 |
| --- | --- | --- | --- |
| 连接 | UIA 点击 `连接`（`btn-connect`） | `connected · 1280×720 · 127.0.0.1:16384`，事件流已连接，`已连接 · connected` | `gui-01-connected.png` |
| 队列 | 点击添加任务按钮 | 队列 #1 StartUp pending `{"start_game_enabled":false}`，开始按钮启用 | `gui-02-queued.png` |
| StartUp 运行 1 | 点击 `开始` | 运行中 `state=running`，trace 实时增长；随后自动完成：`state=connected`，task #1 `done`，122 条 NodeTrace，事件 `#131 state.changed connected` / `#132 run.finished completed steps=122 trace_count=122` / `#133 task.finished status=completed`；日志 129 条无乱码 | `gui-03-running.png`、`gui-05-completed.png`、`gui-06-logs.png` |
| 暂停 | 重置游戏回“开始唤醒”后添加 #2 并开始，3 s 后点击 `暂停` | `已暂停 · paused`；当前节点停在 `StartUp@BiliBiliNoMorePromptsNextTime`；事件 `#146 task.paused`、`#147 state.changed paused (previous=running)`；trace 131；按钮状态 start/pause 禁用、resume/stop 启用 | `before-gui-run2.png`、`gui-07-paused.png` |
| 恢复 | 点击 `恢复`，等 3 s | `运行中 · running`，trace 155（恢复后继续推进） | 控制台状态与事件序列 |
| 停止 | 点击 `停止`，2 s 内检查 | 任务 #2 `stopped`，`state=connected`；事件 `#175 run.finished status=stopped steps=33 trace_count=33`、`#176 task.finished task_id=2 status=stopped`；trace 155；`maa status` 显示 `state=connected queue=2` | `gui-08-stopped.png` |

方式 A 启动：`cargo tauri dev`（cargo-tauri 2.13.1）4.23 s 编译完成并启动 `target\debug\maa-desktop.exe`（pid 72564，窗口标题一致）；无 discovery 时正确显示“daemon 未运行 · 等待启动 maad…”与错误横幅；日志 `tauri-dev.stderr.log`、`gui-00-tauri-dev.png`。

## 4. 基础设置面板验证（`config.get` / `config.patch`）

| 项 | 结果 | 证据 |
| --- | --- | --- |
| 首次回读 | 连接后自动 `config.get` 填充：ADB 路径 `D:\MuMuPlayer\nx_main\adb.exe`、serial `127.0.0.1:16384`、log_level `info`、keep_frames `32`；只读项 resource variant `CN`、节点 4076 / 模板 2918 / 警告 285、OCR `PP-OCRv6_small_rec_infer / PP-OCRv6_small_det_infer` | `gui-09-settings-initial.png` |
| 非法保存 | `keep_frames=0` 保存：顶部横幅与卡片内均显示红色 `config.patch 失败: rpc error -32000: trace.keep_frames must be in 1..=512` | `gui-10-settings-error.png` |
| 合法保存与回读 | 保存 `keep_frames=40` 与 connection 路径/serial：成功提示 `已保存并回读：log_level=info · keep_frames=40 · connection=D:\MuMuPlayer\nx_main\adb.exe @ 127.0.0.1:16384`；`maa config get` 输出确认 `connection.adb_path/address` 与 `trace.keep_frames=40` 真实生效 | `gui-11-settings-saved.png`、`config-after-save.json` |

说明：`cfg-log-level` 的 UIA 下拉选择在本次自动化中未触发 change，保存值仍为 `info`，`debug` 切换未在 GUI 中实测（CLI `config patch` 路径已由 M1-A5 验证）；表单不读取、不显示任何 token。前端 `node --check apps\desktop\src\main.js` PASS；GUI 独立 workspace `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo build` 均 PASS。

## 5. Suite A / Suite B（详细分报告）

- **Suite A（预启动不重启 daemon、GUI 不关、纯 CLI 等价路径）PASS**：详见 `m1-b-suite-a.md`。daemon pid 45732 全程未重启；GUI pid 75624 保持打开；CLI 追加 `StartUp {start_game_enabled:false}` 启动 `run-1797672860907-02`，约 20.2 s 完成，trace 122 / unique_nodes 21 / unsupported 0 / decision_errors 0，task #2 done；GUI 实时显示 CLI 触发的事件与 trace（累计 244 条）并截图 `gui-13-suite-a-cli-running.png`、`gui-14-suite-a-cli-completed.png`；终态大厅 `suite-a-final.png`。
- **Suite B（关闭 GUI 不中断任务）PASS**：详见 `m1-b-suite-b.md`。GUI 运行 StartUp 4 s 时 `state=running`/trace 7（`gui-12-running-before-close.png`）；`CloseMainWindow()` 关闭 GUI pid 75356 后 daemon pid 45732 仍存活且 `maa ping` 正常；CLI 轮询 6.07 s 后回到 connected，`run-1797672738776-01` completed，steps=122 / trace=122 / unique_nodes=21 / unsupported 0 / decision_errors 0，task #1 done；终态大厅 `suite-b-close-gui-final.png`。
- **纯 CLI 等价路径**：Suite A 记录的命令序列即纯 CLI 路径：`maa task append --type StartUp --params '{"start_game_enabled":false}'` → `maa task start` → `maa status --json` / `maa task list` / `maa trace query --run-id ...`，与 GUI 共用 daemon JSON-RPC。

## 6. 目录命名更正

`artifacts\windows-m2-b` 确认为笔误，已重命名为 `artifacts\windows-m1-b`，内容保留；`docs\m1-kickoff.md`、`docs\acceptance\m1-b-report.md`、`apps\desktop\README.md` 中引用已统一为 `windows-m1-b`（残留匹配 0）。

## 7. 测试与回归（本地执行）

| 检查 | 结果 |
| --- | --- |
| 主 workspace `cargo fmt --all -- --check` | PASS（exit 0） |
| 主 workspace `cargo clippy --workspace --all-targets -- -D warnings` | PASS（exit 0） |
| 主 workspace `cargo test --workspace -- --nocapture` | PASS（exit 0；含 `maa-desktop-core` 6 tests、`core_flow` 6、`a4` 6、`a3` 12、`template_ex` 4、`a5` 2、`ipc` 3、`ipc_a2` 3 等；M2 切片后 `core_flow` 为 7 tests，见 `m2-award-slice.md`） |
| GUI workspace `cargo fmt --all -- --check` | PASS（exit 0） |
| GUI workspace `cargo clippy --all-targets -- -D warnings` | PASS（exit 0） |
| GUI workspace `cargo build` | PASS（exit 0，生成 `target\debug\maa-desktop.exe`） |
| `node --check apps/desktop/src/main.js` | PASS |

## 8. 截图与归档（`artifacts\windows-m1-b\`，均已 `.gitignore` 排除）

`before-gui-run.png`、`before-gui-run2.png`、`gui-00-tauri-dev.png`、`gui-01-connected.png`、`gui-02-queued.png`、`gui-03-running.png`、`gui-05-completed.png`、`gui-06-logs.png`、`gui-07-paused.png`、`gui-08-stopped.png`、`gui-09-settings-initial.png`、`gui-10-settings-error.png`、`gui-11-settings-saved.png`、`config-after-save.json`、`gui-12-running-before-close.png`、`suite-b-reset.png`、`suite-b-close-gui-status.json`、`suite-b-close-gui-tasks.json`、`suite-b-close-gui-trace.json`、`suite-b-close-gui-final.png`、`suite-a-reset.png`、`gui-13-suite-a-cli-running.png`、`gui-14-suite-a-cli-completed.png`、`suite-a-status.json`、`suite-a-tasks.json`、`suite-a-trace.json`、`suite-a-final.png`。

收尾：`maa.exe shutdown` 返回 `{"ok": true}` 并删除 `%LOCALAPPDATA%\maa-rs\daemon.json`；未外发任何 discovery / token 文件。