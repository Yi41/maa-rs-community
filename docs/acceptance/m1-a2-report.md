# M1-A2 验收报告：Core / IPC 设备、截图、识别、任务控制、trace/frame/log/events 链路

- 日期：2026-12-18
- 状态：**云端 Linux Mock 验收完成（历史报告）；截至成文时待 Win11 真机冒烟、Windows CI 尚未运行；后续 Win11 真机与 GitHub Actions CI 均已通过，当前状态见 [`../STATUS.md`](../STATUS.md)**
- 工具链：rustc 1.100.1 / cargo 1.100.1（云端 Linux，系统 OpenCV 4.5.4，ONNX Runtime 1.31.0 动态链接）
- 关联：`docs/protocol.md`、`docs/schemas.md`、`docs/m1-kickoff.md`、`docs/acceptance/m1-a-report-template.md`

> 本报告只记录实际执行过的验证。未执行项明确列为“未验证/待 Win11”，不把 Mock 结果写成真机或 CI 结果。

## 1. 交付内容

| 范围 | 实现 |
| --- | --- |
| 类型与 Schema | `maa-types` 新增 `redact.rs`（敏感 key 递归脱敏、`Bearer`/JSON 键值文本脱敏）、`FrameInfo`、`RunSummary`、`TraceQueryResult`；`maa-schema` 生成 12 个 schema（新增 `frame-info`、`run-summary`、`trace-query-result`），`schemas/*.json` 已重生成且 `--check` 通过 |
| 任务引擎边界 | `maa-task::EngineContext.boundary: Option<&dyn Fn() -> BoundaryAction>`；`run_chain` 每轮决策前调用，`Stop` 返回 `Cancelled`（paused/stop 无 sleep 轮询） |
| 控制器接口 | `Controller` trait 新增默认 `connect()/disconnect()`；`MockController`、`AdbController` 实现；`AdbConfig.capture_timeout_ms` 默认由 15 s 降为 **4 s**（满足运行中断开 5 s 降级预算，云端真机耗时仍待 A6 实测） |
| 产物存储 | `maa-core::artifacts::ArtifactStore`：`<state_dir>/frames/<run_id>/<frame_id>.png` + `.json`、`frame.get` ROI 裁剪 `…roi-<x>-<y>-<w>-<h>.png`、`runs/<run_id>/trace.jsonl`、`run.json`；frame_id 唯一化、ROI 越界 clamp/空区拒绝 |
| Core | `CoreService` 重写：`new_with_controller` 测试注入；`state_dir` 优先级 `trace.trace_dir`（`maad --state-dir`）> `MAA_RS_STATE_DIR` > `<cwd>/artifacts/maa-state`；连接/断开/截图；视觉（模板库 + OCR 懒加载共享）；任务队列 `append/update/remove/list/start/pause/resume/stop`；D1/D2 参数守卫；后台运行线程 + Condvar 状态机；`trace.jsonl`/`node.trace`/`trace.query`/`trace.last`/`run.json`；帧与日志/事件统一脱敏；`config.patch` 白名单校验合并；`run_finish_pending` 保证 `task.stop`/`wait_for_run_finish` 返回前 `run.finished` 已发出 |
| IPC | `maa-ipc` 接入 14 个 A2 方法；`rpc.discover` 列出 27 个方法、`not_implemented=[]`、12 schemas；`events.subscribe logs:true|{level}` 级别过滤；RPC 错误 `message/data` 脱敏；`maa-daemon` 新增 `--state-dir` |
| 文档/脚本 | 更新 `docs/protocol.md`、`docs/schemas.md`、`docs/m1-kickoff.md`；新增 `scripts/windows/verify-m1-a2.ps1`（PS5.1 兼容，隔离 discovery，不打印/保留 token 文件） |

## 2. 云端自动验证（实际执行）

验证日志：`artifacts/m1-a2-verify.log`（未进入交付包）。

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | **PASS** |
| `cargo clippy --workspace --all-targets -- -D warnings` | **PASS**（0 warnings） |
| `cargo test --workspace --no-fail-fast` | **PASS：51 passed / 0 failed**（较 A1 的 41 增加 10：`core_flow` 6、`ipc_a2` 3、`redact` 1） |
| `cargo run -p xtask -- schemas --check` | **PASS：12 files** |
| `cargo run -p xtask -- startup-coverage --check` | **PASS**：aliases=99 / nodes=80 / edges=736 / unresolved=0 / unclassified_fields=0 |

测试分布（全部通过）：`maa-controller` 13 单测；`maa-core` `core_flow` 6；`maa-ipc` `ipc` 3 + `ipc_a2` 3；`maa-types` `redact` 1；`maa-task` 6；`maa-resource` 1+6；`maa-vision` 1+1；`maa-desktop-core` 5；`xtask` 4；其余 harness/empty 0。

### 2.1 新增/更新测试覆盖

- `crates/maa-core/tests/core_flow.rs`（6，MockController + fixture resource，离线无真机/无 GUI）：
  1. `mock_full_chain_screenshot_vision_trace_frame_events_logs_schema`：`task.append` 拒绝 `start_game_enabled=true`/缺失/账号切换/非 StartUp；`core.connect`(mock)→队列 CRUD→`task.start` 跑 StartUp→Middle(重试)→Finish(Stop) 4 步；`trace.query` 与 `trace.jsonl` 逐行一致、`run.json` 通过 schema；`trace.last`/过滤/`since_seq`；每帧 `frame.get` 路径存在、ROI 裁剪 36×24 + base64；`core.screenshot` 两次 frame_id 唯一；事件含 `connection.changed/run.started/run.finished/task.started/task.finished/node.trace`；日志/trace/错误脱敏（64 hex 不出现）；`status`/`trace-record`/`event`/`log-record`/`frame-info`/`run-summary`/`trace-query-result` schema 全通过；`config.patch` 合法/非法 key/`trace_dir`/范围校验；`core.disconnect`/reconnect。
  2. `failure_trace_query_is_self_contained_for_ai`：模板未命中 `maxTimes=2` → `run_summary.failed_node=StartUp`、`failed_attempt=2`、`failed_reason_code=max_times_exceeded`、`last_action=null`；首条 trace 给出 `score_below_threshold` + 阈值/候选分数/retry 文案。
  3. `matched_action_failure_trace_reports_reason_and_action_result`：动作 `Swipe` 未实现 → `action_failed`，`last_action{kind:"Swipe", ok:false, error:"unsupported action…"}`，命中观察与 frame_id 保留。
  4. `capture_device_error_maps_to_state_error_and_run_finished`：Mock capture 失败 → trace `capture_failed`、`state=error`、`connection.state=error`、`run.finished{failed, error.maa_code=DeviceError, retriable=true}`。
  5. `pause_at_decision_boundary_resume_and_stop_within_2s`：用门控 Controller 保证 capture #2/#5 正在阻塞时发 `task.pause`：当前节点 trace 完成才在下一决策边界 `paused`（pause 后不再抓帧）；`resume` 续跑完成；paused 下 `task.stop` 实测 <2 s 回 `connected`、`run.finished(stopped)`、已有 trace 保留、`task.paused{node}`/`task.resumed` 事件存在。
  6. `ocr_detect_path_produces_ocr_observation_when_vendor_present`：用 vendor PP-OCRv6 真实 OCR 资产 + 空白帧跑 OcrDetect，trace `observation.result.ocr` 非空、`reason_code=max_times_exceeded` 且文案为 `no OCR line contains…`（缺 vendor OCR 时跳过并打印 skip）。
- `crates/maa-ipc/tests/ipc_a2.rs`（3）：
  - `a2_rpc_surface_end_to_end`：RPC 层走通 connect/screenshot/frame.get(roi+base64)/task.append(拒绝守卫)/update/remove/list/start→等待完成→trace.query/trace.last/frame.get/config.patch/events.subscribe(logs level)/log.query(无 secret)/rpc.discover(not_implemented=[])/disconnect。
  - `ws_a2_bearer_token_never_echoed_and_log_level_filtered`：真实 WebSocket + Bearer：warn 级别过滤掉 info、保留 warn；ping/discover/status/connect/screenshot/log.query 全帧断言不含 token；`daemon.shutdown` 停止服务。
  - `ws_rejects_unauthorized_and_bad_logs_param`：非法 `logs.level` 返回 `-32602`。
- `crates/maa-ipc/tests/ipc.rs`（3，原 M0 测试更新）：未知方法改用 `no.such.method`；`rpc.discover` 断言 14 个 A2 方法 + 4 个新 schema + `not_implemented=[]`；测试改用注入 MockController + temp state_dir，避免写仓库 `artifacts/maa-state` 或访问真 adb。
- `maa-types::redact` 单测：`Authorization: Bearer <64hex> failed` → `Authorization: Bearer *** failed`；JSON `"token"` 与 `nested.authorization` 递归脱敏；文本内 JSON 片段 `{"token": "<64hex>"}` 脱敏。

## 3. 用户约束逐条对照

| 约束 | A2 结果 |
| --- | --- |
| trace.jsonl / trace.query / frame.get 外部 AI 一次 JSON 三问自足 | **已实现并 Mock 验证**：`TraceQueryResult{query,run_summary,traces}` 含失败节点/attempt/失败 reason_code、每条 trace 的 observation/decision/action；`trace.jsonl` 与查询结果一致；`run.finished` 同字段。真实故障冻结样例与三问 QA 在 A5 |
| 帧引用与 ROI/裁剪路径明确 | **已实现并验证**：`frame_id` 指向 `frames/<run>/<id>.png` + `.json`；`frame.get` 返回绝对 `path/original_path/crop_path/source_frame_id/roi`（实际像素，越界 clamp），`delivery=base64` 可选；无缓存不透明引用 |
| 日志/回传不暴露 bearer token | **单测覆盖**：Core 出口对日志/事件/trace/错误脱敏，修掉 quoted JSON `"token"` 漏脱敏问题；WS 测试对全部响应帧断言不含测试 token；脱敏不依赖 discovery token 明文 |
| D1/D2 守卫 | `task.append/update` 拒绝 `start_game_enabled` 非严格 false（含缺失）、`account_name` 非空、`account_switch=true`，返回 `InvalidParams` + `context.reason_code=unsupported_capability` + `capability`；其它任务类型同样拒绝；不新增 Fight |
| 暂停在决策边界生效 | **已实现并测试**：`boundary_check` 用 `Mutex+Condvar`；in-flight 节点完成并产出 trace 后，下一轮循环顶部暂停；不打断当前抓帧/动作、暂停期间不抓帧 |
| 停止 2 s 内回 connected（A4 项，A2 部分覆盖） | **决策边界/暂停态已实现并测试**：`task.stop` 事件驱动等待 `current_run=None && !run_finish_pending`（`run.finished` 已发出）；paused 场景实测 <2 s；运行中正常短 capture 亦可。**未完成**：正在阻塞的 ADB 子进程尚未支持取消（capture 超时 4 s，其它 touch 命令 10 s），此类场景可能超过 2 s 并返回 `stopped=false`；完整 2 s 硬保证归 A4（取消令牌/子进程 kill），本报告不声称全场景通过 |
| 运行中 ADB 断开 5 s 内 error + run.finished(failed, DeviceError)（A4/A6 项，A2 已接链路） | **capture 失败链路已实现并 Mock 验证**：capture 错误立即 `capture_failed` trace → `connection.changed(error)` → `state.changed(error)` → `run.finished(failed, DeviceError, retriable=true)`；ADB 单次抓帧超时 4 s；**未验证**：真实拔线耗时、click/swipe 阻塞时的 5 s 上限与取消（归 A4/A6） |
| 不能靠 sleep 硬等 | Core 状态迁移/暂停/停止/等待完成全部 `Condvar` 事件驱动；ADB 子进程 5 ms `try_wait` 仅用于子进程退出/超时检测，不是状态机轮询 |

## 4. Win11 本地复跑步骤（A2 冒烟；不启动 GUI）

解压新包到如 `D:\maa-rs-m1\maa-rs-a2`（以实际为准），PowerShell 中确保与 M0 相同的环境（`CARGO_BUILD_JOBS=4`、LLVM/OpenCV、`PATH` 含 cargo）。

```powershell
cd D:\maa-rs-m1\maa-rs-a2
# 1) 离线 Mock 测试（无需模拟器/网络）
cargo test -p maa-types --lib
cargo test -p maa-core --test core_flow -- --nocapture
cargo test -p maa-ipc -- --nocapture
cargo run -q -p xtask -- schemas --check

# 2) M0 回归（可选但建议）
powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m0.ps1

# 3) A2 真机冒烟（需要 MuMu/模拟器在线，adb devices 状态 device，1280x720）
$env:MAA_ADB_PATH = "D:\MuMuPlayer\nx_main\adb.exe"   # 换成你的 adb.exe
powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m1-a2.ps1 `
  -AdbPath $env:MAA_ADB_PATH -Serial "127.0.0.1:16384"
```

预期：
- 离线测试：`core_flow` 6 passed、`maa-ipc` 6 passed（`ipc` 3 + `ipc_a2` 3）、`redact` 1 passed；
- 真机冒烟：`artifacts\windows-m1-a2\summary.json` 中 `result=PASS`，`checks=[daemon_ping, core_connect, core_status, core_screenshot, frame_get_roi, log_query_redacted, rpc_discover, core_disconnect]`；
- `connect.json`：`backend="adb"`、`state="connected"`、`device={width:1280,height:720}`、`connection.state="connected"`；
- `screenshot.json`：`width=1280,height=720`，`path`/`metadata_path` 对应文件存在；`frame-roi.json`：`roi=[600,300,80,60]`、`source_frame_id` 等于截图 `frame_id`、`crop_path` 存在；
- 脚本用 `MAA_RS_DAEMON` 指向 `artifacts\windows-m1-a2\runtime\daemon.json` 的隔离发现文件，退出时删除；**不要回传任何 `daemon*.json`**；脚本已对 ping/log.query 输出断言不含 token。

回传清单（A2）：`artifacts\windows-m1-a2\verify-m1-a2.log`、`summary.json`、`connect.json`、`status-after-connect.json`、`screenshot.json`、`frame-roi.json`、`logs.json`、`discover.json`、`disconnect.json`、`shutdown.json`，以及截图 PNG 与 ROI 裁剪 PNG（可附 `*.json` 元数据）；失败时附 `daemon.stderr.log` 与 `daemon.stdout.log` 末 50 行。**不回传 `daemon-*.json` / `runtime\daemon.json`。**

> 说明：`verify-m1-a2.ps1` 在云端 Linux 无 PowerShell，未实际执行语法/运行验证；其逻辑沿用已验证的 `verify-m0.ps1` 的 PS5.1 原生命令封装方式。若脚本本身在 Win11 报错，请回传终端输出，我修脚本。

## 5. 明确未完成 / 边界（不得误读为已通过）

| 项 | 状态 |
| --- | --- |
| Win11 真机 A2 冒烟（`core.connect` ADB 截图/裁剪/token/日志） | **成文时待用户 Win11 执行（历史状态）**；后续 A2 真机已 PASS，见 [`../STATUS.md`](../STATUS.md) |
| Windows CI（`windows-latest` build/test/clippy） | **成文时尚未在 GitHub Actions 触发（历史状态）**；当前已实际通过，见 [`../STATUS.md`](../STATUS.md)；本机 Win11 `verify-m0.ps1` 已 PASS 为既有证据 |
| 真实拔 ADB 断开 ≤5 s 计时 | **待 A6**；A2 将 ADB capture 超时降为 4 s 并完成 Mock DeviceError 链路验证 |
| StartUp 完整真实 resource 闭包 | **A3 未开始**：baseTask/fullMatch/maskRange/reduceOtherTimes/#next 表达式、Swipe/rectMove、HSVCount/RGBCount 等尚未实现；A2 的 StartUp 链仅用 fixture/Mock 与简化 M0 引擎，`task.catalog.implemented` 仍 false |
| `trace.query` 历史跨重启 | 仅内存环形 4096 条 + runs 摘要；daemon 重启后不从历史 `trace.jsonl` 自动回载（文件已持久化可外部读取） |
| `trace.keep_frames` / `keep_artifacts` 磁盘淘汰 | 仅配置校验/保存，尚未按数量清理旧 frames |
| 停止/断开时阻塞中 ADB 子进程取消 | 未实现；A2 仅设置 capture 4 s 超时，touch 命令仍为 10 s；A4 用取消令牌/子进程 kill 完成 2 s/5 s 全场景硬保证 |
| 空闲时设备离线检测 / 自动重连 | 未实现轮询；`core.disconnect` 显式断开事件已实现；M1 不做自动重连 |
| GUI / Tauri 外壳 | A2 未改动 GUI；等 M1-A 门禁通过后 M1-B 再接 |
| OCR 首次加载延迟 | 懒加载 PP-OCRv6，首个含 OCR 的运行会多秒级加载时延（测试已覆盖 OCR 路径；性能基线待 A6 记录） |
