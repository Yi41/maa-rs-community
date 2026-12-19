# M1-A5 验收报告：`maa` CLI 全子命令 + AI 可读性预演

- 日期：2026-12-19
- 状态：**Win11 真机验证 PASS（2026-12-19 本地 `artifacts\\windows-m1-a5\\summary.json`，27 checks，method_count=27；见 `docs/acceptance/m1-a-report.md` §4）**
- 工具链：rustc 1.100.1 / cargo 1.100.1（云端 Linux，系统 OpenCV 4.5.4，ONNX Runtime 1.31.0 动态链接）
- 关联：`docs/protocol.md` §7、`docs/acceptance/m1-ai-trace-qa.md`、`docs/acceptance/m1-a-report-template.md` §0、`testdata/fault_runs/startup_fail_trace.json`、`scripts/windows/verify-m1-a5.ps1`

## 1. 交付内容

| 模块 | 实现 |
| --- | --- |
| `maa-ipc::client::follow_events` | 新增 WS 订阅辅助：连接 `ws://.../rpc`、发送 `events.subscribe`（id=1）、校验 ack `subscribed=true`，把 `method=event|log` 的推送交给回调；支持 `kinds`/`logs`/`since_seq` 参数、`timeout: Option<Duration>` 与 `max_messages: Option<usize>`；处理 Ping/Close/错误；不打印 token |
| `maa` CLI 重写（`crates/maa-cli/src/main.rs`） | 覆盖全子命令：`status [--json]`、`ping`、`discover`、`shutdown`、`rpc <method> [params]`、`connect`（`--adb-path/--serial/--address/--touch-mode/--minitouch-root`）、`disconnect`、`screenshot`、`resource info|validate [--root]|resolve <name>`、`task catalog|append(alias add)|list|update|remove|start|pause|resume|stop`、`frame get --frame-id [--roi x,y,w,h|JSON] [--delivery]`、`log query [--since-seq/--level/--limit]`、`trace last|query`、`events [--follow] [--json] [--since-seq/--kinds/--logs/--log-level/--max-events/--timeout-secs]`、`config get|patch --patch`；`RequestSpec` 纯解析便于单测；`events --follow --json` 输出 NDJSON；错误统一打印 RPC data，不输出 token |
| `task.catalog` | StartUp `implemented` 由 false 改为 true（A3 已实现完整闭包） |
| 冻结故障用例 | `testdata/fault_runs/startup_fail_trace.json`（`MAA_WRITE_FAULT_FIXTURE=1 cargo test -p maa-ipc --test a5` 写入；live 与 frozen 三问语义一致；断言无 token 子串）。场景：四个 StartUp 入口 + StartUpBegin 命中 ClickSelf ok → next `[MissingCheck, NextNode]` → MissingCheck 未匹配（score_below_threshold）→ NextNode 命中但第二次 ClickSelf 被 `set_fail_click_after(1)` 注入失败（action_failed，DeviceError retriable） |
| AI 三问预演 | 新增 `docs/acceptance/m1-ai-trace-qa.md`：仅凭一次 `trace.query` JSON（run_id `run-1797616431228-01`，status=failed，failed_node=NextNode，failed_attempt=1，failed_reason_code=action_failed，trace_count=6，error=DeviceError/mock click failure/retriable=true）回答三问 3/3；记录依据字段与外部 AI 复演步骤；候选依据 `MissingCheck matched=false score=0.059468…`、`NextNode matched=true score=0.99999958…`；动作 `ClickSelf ok=false error="mock click failure" point=[618,312] rect=[600,300,36,24]` |
| A6 模板冻结 | `docs/acceptance/m1-a-report-template.md` §0 冻结环境变量、离线回归命令、A4/A5 真机脚本命令、连续 3 次 StartUp CLI 流程（隔离 discovery，严禁回传）、回传清单与通过判据；`docs/m1-kickoff.md` §6 同步摘要 |
| Windows 脚本 | 新增 `scripts\\windows\\verify-m1-a5.ps1`（PS5.1 兼容：UTF8 输出编码、JSON 参数 `\\\"` 转义、guard 脚本、隔离 discovery + finally 清理、token 泄露断言）：校验冻结故障 trace；启动隔离 daemon；覆盖 `ping/discover/status(人力+JSON)/rpc/resource info+validate+resolve/task catalog/config get+patch/log query/trace last/connect/screenshot/frame get/task append+update+list+remove/start+pause+trace query while paused+resume+stop/trace query+last/log query after/events --follow --json/disconnect/shutdown`；写 `artifacts\\windows-m1-a5\\summary.json` / `verify-m1-a5.log`，token 不落盘不回传 |

## 2. 云端自动验证（实际执行，2026-12-19）

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | **PASS**（exit 0） |
| `cargo clippy --workspace --all-targets -- -D warnings` | **PASS**（exit 0） |
| `cargo test --workspace --no-fail-fast` | **PASS：82 passed / 0 failed**（exit 0） |
| `cargo test -p maa-cli` | **PASS：3 passed / 0 failed**（exit 0；覆盖 device/surface 子命令、task/frame/trace/config/log、events follow 过滤与流选项解析） |
| `cargo test -p maa-ipc --test a5` | **PASS：2 passed / 0 failed**（exit 0；冻结故障 trace 三问 + WS `follow_events` max_messages=1/kinds=state.changed/ack subscribed=true） |
| `cargo test -p maa-ipc -- --nocapture` | **PASS：a5 2 + ipc 3 + ipc_a2 3 = 8 passed / 0 failed**（exit 0） |
| `cargo run -q -p xtask -- schemas --check` | **PASS：`schemas OK (12 files)`**（exit 0） |
| `cargo run -q -p xtask -- startup-coverage --check` | **PASS**（unresolved=0 / unclassified_fields=0，exit 0） |
| `cargo run -q -p xtask -- validate-resource --json` | **PASS**：errors=0 / warnings=285（exit 0） |
| `cargo run -q -p xtask -- ocr-eval` | **PASS**：OCR_EVAL total=95 matched=95 rate=1.0000 sha_errors=0（exit 0） |
| `cargo test -p maa-desktop-core` | **PASS：5 passed**（exit 0） |
| `scripts/verify-m0-ipc.sh` | **PASS**（exit 0） |
| 真实二进制 CLI 云端冒烟（非 ADB 子命令） | **PASS**：`maa ping` v0.1.0 protocol 1；`discover` methods=27 not_implemented=[]；`status` human/JSON；`resource info` node_count=4076 template_count=2918；`resource resolve StartUp` → MatchTemplate；`task catalog` StartUp implemented=True；`config get/patch` info→debug；`task add/list/update/remove`；`log query`；`events --follow --json` 收到 `state.changed` 帧；`rpc system.ping`；`shutdown` 并清理 discovery |

### 2.1 测试覆盖事实

- `crates/maa-ipc/tests/a5.rs`（2 passed）：
  - `frozen_startup_fault_trace_answers_three_questions_and_matches_engine`：live 运行与 frozen JSON 三问答案一致（Q1 NextNode/attempt1；Q2 action_failed + MissingCheck false score_below_threshold / NextNode true matched；Q3 ClickSelf ok=false error=mock click failure）；node 序列 StartAtHome/StartWithSanity/SwitchTheme@ToggleSettingsMenu/StartUpBegin/MissingCheck/NextNode；schema_version=1；frozen 文件不含 token。
  - `follow_events_streams_filtered_notifications_over_ws`：max_messages=1 停止流、kinds=state.changed 过滤、ack subscribed=true、收到 state.changed connecting。
- `maa-cli` 3 单测覆盖所有子命令映射与 events follow 选项解析。
- `docs/acceptance/m1-ai-trace-qa.md` 另记录 OCR `fullMatch` 失败与 `unsupported_feature` 已有测试矩阵（`maa-task` `full_match_requires_whole_normalized_line`、A3 `unsupported_p2_fields_are_explicit_not_silently_ignored` 等）。

## 3. Win11 本地复跑步骤（A5；待用户执行）

前置：按 `docs/acceptance/windows-m0-checklist.md` §1.1 环境变量；`adb devices` serial 为 `device`；MuMu 12 1280×720 横屏；国服停在“开始唤醒”界面；不启动 GUI。

```powershell
cd D:\\maa-rs-m1\\maa-rs
$env:CARGO_BUILD_JOBS = "4"
powershell -ExecutionPolicy Bypass -File scripts\\windows\\verify-m1-a5.ps1 `
  -AdbPath "D:\\MuMuPlayer\\nx_main\\adb.exe" -Serial "127.0.0.1:16384"
```

通过判据（`artifacts\\windows-m1-a5\\summary.json` `result=PASS`）：
- checks 含 `fault_trace_fixture`、`daemon_ping`、`cli_discover`、`cli_status`、`cli_rpc`、`cli_resource_info`、`cli_resource_validate`、`cli_resource_resolve`、`cli_task_catalog`、`cli_config_get_patch`、`cli_log_query`、`cli_trace_last`、`cli_connect`、`cli_screenshot`、`cli_frame_get`、`cli_task_queue_crud`、`cli_task_start`、`cli_task_pause`、`cli_trace_query_while_paused`、`cli_task_resume`、`cli_task_stop`、`cli_trace_query`、`cli_trace_last_after_run`、`cli_log_query_after_run`、`cli_events_follow_json`、`cli_disconnect`、`cli_shutdown`（默认含 resource validate；传 `-SkipResourceValidate` 时不含）；
- `fault_trace_status=failed`、`fault_trace_failed_node=NextNode`、`fault_trace_failed_attempt=1`、`fault_trace_reason_code=action_failed`、`fault_trace_action_ok=false`；`method_count>=27`、`resource_validate_errors=0`、`run_status=stopped`、`trace_count>=1`、`events_count>=1`；
- 不保留 discovery、不打印 token。脚本只跑一次 StartUp 的 pause/resume/stop 验证 CLI 控制面，**不在 A5 中执行连续 3 次 StartUp**（该门禁由 A6 按模板 §0.4 执行）。

失败回传：`artifacts\\windows-m1-a5\\summary.json`、`verify-m1-a5.log`、`daemon.stdout.log` / `daemon.stderr.log` 最后 50 行；**不要回传** `runtime\\daemon.json` 或任何 discovery 文件（含 token）。若 `maa task append/update` 或 `config patch` 的 JSON 参数在 Windows 上被 CRT 剥离引号，确认脚本使用 `Escape-JsonArg`（已实现）；只重试一次，仍失败即停回传原始错误。

## 4. 已知限制 / 待真机确认

- Win11 上 `verify-m1-a5.ps1` 对真实 ADB 的 CLI 全子命令、`events --follow --json` 实测与 `resource validate` 耗时需用户回传确认；脚本已接入 `ort-directml-guard.ps1`，首次运行若遇 DirectML error 32/5 按 checklist §1.1 处理。
- 外部 AI 复演目前为云端隔离阅读预演（3/3），建议 A6 时用同一冻结 JSON 在外部会话复演并记录到 `m1-a-report.md` §5。
- `trace.query` 仍仅内存环形 4096、`trace.keep_frames` 淘汰策略尚未实现；A6 再评估。
