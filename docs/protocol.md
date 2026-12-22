# 控制接口协议（`maad`，M1-A5 实现）

传输：**回环 WebSocket**（`ws://127.0.0.1:<port>/rpc`，Bearer token）与 **stdio NDJSON**（`maad --stdio`，每行一个 JSON 帧）。协议版本 `protocol_version = 1`（`maa-core::PROTOCOL_VERSION`）。机器可读的方法表与 15 个 schema 以 `rpc.discover` 返回为准；`not_implemented` 在 M1-A2 已清空。

## 1. 发现文件与运行时目录

| 项 | 规则 |
| --- | --- |
| 发现文件路径 | `MAA_RS_DAEMON`（若设置）否则 `<runtime>/maa-rs/daemon.json` |
| Linux `<runtime>` | `$XDG_RUNTIME_DIR`；未设置则 `std::env::temp_dir()/maa-rs-<USER>` |
| Windows `<runtime>` | `%LOCALAPPDATA%\maa-rs` |
| 权限 | Unix 下 `0600`，写入采用 `tmp.<pid>` + `rename` 原子替换 |
| 错误记录 | `<runtime>/maa-rs/last_error.json`（成功启动时删除旧文件） |

`daemon.json` 字段：`schema_version`、`pid`、`version`、`protocol_version`、`ws_url`、`token`（64 位 hex）、`started_at`。`last_error.json` 字段：`ts`、`exit_code`、`error`、`message`、`detail?`。

### 1.1 运行产物目录（`state_dir`）

解析优先级（启动时确定，运行期不可改）：

1. `config.trace.trace_dir`（`maad --state-dir <dir>` 会写入此字段）；
2. 环境变量 `MAA_RS_STATE_DIR`；
3. `<cwd>/artifacts/maa-state`。

目录布局：

```
<state_dir>/
  frames/<run_id>/<frame_id>.png              # 1280x720 RGBA 落盘 PNG（run_id 可为 standalone）
  frames/<run_id>/<frame_id>.json             # FrameInfo 元数据（pretty JSON）
  frames/<run_id>/<frame_id>.roi-<x>-<y>-<w>-<h>.png  # frame.get 按实际像素 ROI 裁剪
  runs/<run_id>/trace.jsonl                   # 每行一条 NodeTrace（与 trace.query 一致，已脱敏）
  runs/<run_id>/run.json                      # RunSummary（status/failed_node/failed_reason_code/last_action...）
```

`<frame_id>` 每次抓帧唯一（重复 id 自动追加 `-2`、`-3`…）；`NodeTrace.frame_id` 指向该次识别实际使用的帧。

## 2. 鉴权、脱敏与安全

- 监听地址**硬编码 `127.0.0.1`**；WebSocket 握手必须带 `Authorization: Bearer <token>`，否则 HTTP 401。
- `--stdio` 无鉴权，不写发现文件。
- token 不进入日志、trace、事件、`rpc.discover`、错误 data，也不暴露给 GUI 前端。
- Core 在 `push_log` / `emit_event` / `ingest_trace` / RPC 错误消息与 data 出口统一脱敏：key 含 `token`/`authorization`/`password`/`secret` 的值替换为 `***`，字符串中的 `Bearer <...>`、`"token": "..."` 等模式替换为 `***`。发现文件 `daemon-*.json` 仍不得对外回传。

## 3. JSON-RPC 2.0 约定

- 请求 `{"jsonrpc":"2.0","id":<any>,"method":"<name>","params":{...}}`；省略 `id` 为通知（执行但不回包）；数组批量请求返回 `-32600`；`params` 非对象返回 `-32602`。
- 响应 `result` 或 `error{code,message,data}`；推送帧无 `id`：`{"jsonrpc":"2.0","method":"event","params":<EventEnvelope>}`、`{"jsonrpc":"2.0","method":"log","params":<LogRecord>}`。

| code | 含义 |
| --- | --- |
| `-32700` | Parse error |
| `-32600` | Invalid Request（非 `jsonrpc:"2.0"`、空 method、批量请求） |
| `-32601` | Method not found（`data.maa_code="NotFound"` + `hint`） |
| `-32602` | Invalid params（缺必填参数、类型错、非法 `logs.level`） |
| `-32603` | Internal error |
| `-32000` | 应用错误：`data={maa_code,category,retriable,context,detail}`，来自 `MaaError`（含 `InvalidParams`/`NotFound`/`InvalidState`/`DeviceError`/`Timeout`/`VisionError`…） |

## 4. 方法表（44 个；M2-UX 新增 `trace.runs`、`observe.screenshot`；M2-MCP 新增 `input.tap`、`input.swipe`、`control.kill_switch`；P0-A/P0-B/P1 新增 `policy.status/grant/revoke`、`diagnosis.export`、`automation.status/configure`；P0-SEC 新增 `control.coop_grant/coop_revoke/coop_status`）

### 4.1 M0 基础方法

| 方法 | 参数 | 结果 |
| --- | --- | --- |
| `system.ping` | `{}` | `{version, uptime_ms, protocol_version, started_at, state_dir}` |
| `rpc.discover` | `{}` | `{protocol_version, daemon:{name,version}, methods[44], not_implemented:[], schemas{15}}` |
| `daemon.shutdown` | `{}` | `{ok:true}`；回包后优雅退出并清理自己的发现文件 |
| `core.status` | `{}` | `StatusSnapshot`（`schemas/status.schema.json`），并附加 `policy`（`audit_limit=20` 的 `PolicyStatus`）与 `automation`（`AutomationStore::status()`） |
| `resource.info` | `{}` | `{root, client_variant, node_count, template_count, task_files, match_template_nodes, warnings, errors, validated, state_dir, ocr:{...}}` |
| `resource.validate` | `{root?}` | `ValidationReport` |
| `resource.resolve_task` | `{name}` | `{name, client_variant, node, resolved:{...}, source}`；未知节点 `-32000 NotFound` |
| `task.catalog` | `{}` | `[{type:"StartUp", display_name, implemented:true, params_schema}]`（A3 已实现完整 StartUp 闭包；A5 起 `implemented=true`） |
| `log.query` | `{since_seq?, level?, limit?}` | `[LogRecord]` 升序（环形 512 条，已脱敏） |
| `trace.last` | `{limit?}` | `[NodeTrace]` 最近 N 条（默认 50，clamp 1..500，全局递增 `seq`，环形 4096 条） |
| `config.get` | `{}` | `CoreConfig` |
| `events.subscribe` | `{since_seq?, kinds?: [string], logs?: bool\|{level?: string}}` | `{subscribed:true, replay_from, replay_count, logs, log_min_level_rank}`；随后推送补发 `event`（`seq > since_seq`，按 `kinds`） |
| `events.unsubscribe` | `{}` | `{subscribed:false}` |

`logs`：`false`/省略不订阅日志；`true` 订阅全部；`{level:"warn"}` 只推 level_rank ≥ 指定等级（trace=0, debug=1, info=2, warn=3, error=4；`warning` 归一为 warn）。非法 level 返回 `-32602`。

### 4.2 M1-A2 新增方法

| 方法 | 参数 | 结果与语义 |
| --- | --- | --- |
| `core.connect` | `{provider?: "adb", adb_path?, serial?\|address?, config?, touch_mode?: "auto"\|"minitouch"\|"maatouch"\|"adbinput", minitouch_root?}` | 仅 `idle/error` 可调用。`provider` 缺省 `adb`（当前唯一内建 provider；未知值在改变状态前返回 `InvalidParams` + `context.reason_code="unsupported_provider"`）。`adb_path` 回退 `config.connection` → `MAA_ADB_PATH` → `"adb"`；`serial/address` 回退 `config.connection.address`；`minitouch_root` 回退 `MAA_MINITOUCH_ROOT` → `<resource>/minitouch`。ADB 模式校验 `adb get-state=device`；失败置 `last_error`、`connection.state="error"`、`state=error` 并返回 `MaaError`。成功返回 `{ok:true, backend:"adb"\|"mock", state:"connected", device:{width:1280,height:720}, connection, surface}`；`surface`（ADR-006 新增，只读）为 `{surface_id, provider, address?, geometry:{width,height,dpi?}, capabilities:{capture,input_tap,input_swipe,input_key,supervisor}}`；旧字段不变。`backend="mock"` 仅测试注入控制器时出现。 |
| `core.disconnect` | `{}` | 若 `running/paused` 先请求停止并等待（≤2 s，取消 in-flight ADB 子进程），再断开控制器，清空 `connection/last_error`，发 `connection.changed(disconnected)` + `state.changed(idle)`，返回 `{ok:true, state:"idle"}`；**队列保留**（已停止/失败任务保留条目，pending 任务保持 pending）。显式空闲 `core.disconnect` 保持 idle 语义；意外设备离线走 error（见 §5）。 |
| `core.screenshot` | `{}` | 要求存在已连接控制器（`connection.state=="connected"`）；同步抓帧、计时并落盘，返回 `FrameInfo`（含 `frame_id/width/height/capture_ms/path/metadata_path`），同时记日志。失败映射 `MaaError` 并置 `state=error`、`connection.state="error"`。 |
| `task.append` | `{type:"StartUp", params}` | 仅 `idle/connected/error` 可调用。`params.start_game_enabled` **必须严格为 `false`**，缺失或 `true` 返回 `InvalidParams` + `context:{reason_code:"unsupported_capability", capability:"start_game_enabled", hint}`；非空 `account_name` 或 `account_switch==true` 以 `capability:"account_switch"` 拒绝；其它 task type 拒绝 `unsupported_capability`。成功入队返回 `TaskEntry{task_id, task_type, params, state:"pending"}`。 |
| `task.update` | `{task_id, params}` | 仅 `pending` 且非运行/暂停/连接中可改；同样执行上述参数校验；找不到返回 `NotFound`。 |
| `task.remove` | `{task_id}` | 仅 `pending` 可移除；返回被移除的 `TaskEntry`；找不到 `NotFound`。 |
| `task.list` | `{}` | `[TaskEntry]`（state: `pending\|running\|done\|failed\|stopped`）。 |
| `task.start` | `{}` | 要求 `state=connected`、设备已连接且有 pending。取第一个 pending 标 `running`，生成 `run_id`（`run-<UTC毫秒>-<序号>`），创建 `runs/<run_id>/trace.jsonl` 与 `run.json`，发 `state.changed(running)`、`run.started`、`task.started`，在后台线程执行；返回 `{run_id, task_id, task_type, state:"running", trace_file, summary_file}`。A2 引擎执行 `StartUp` 链（fixture/Mock 可完整验证；真实 resource 的完整闭包字段由 A3 补齐）。 |
| `task.pause` | `{}` | 仅 `running/paused`；立即返回 `{ok:true, requested:true, state}`，在**下一个决策边界**生效（当前节点 trace/动作不丢，不打断进行中的单次步骤）：置 `state=paused`，发 `task.paused{run_id,task_id,node}` + `state.changed{state:"paused",previous:"running"}`；等待用 Condvar，无 sleep 轮询。 |
| `task.resume` | `{}` | 要求 `state=paused`；唤醒边界，边界处先发 `task.resumed{run_id,task_id,node}` + `state.changed{running,previous:"paused"}` 再继续；立即返回 `{ok:true, state:"paused"}`（实际状态切换在边界完成）。 |
| `task.stop` | `{}` | 仅 `running/paused`；请求停止，**A4 起硬保证 2 s 内**事件驱动等待至 `state=connected` 且 `run.finished(stopped)` 已发出（等待上限 2 s），完成 trace 注明 `status="stopped"`，返回 `{ok:true, stopped, state}`。取消令牌（`RunControl.cancel`）置位并调用 `Controller::cancel_inflight()`，ADB 控制器 kill 活跃子进程（`touch_timeout_ms=4000`、capture timeout=4000；`command_timeout_ms=10000` 仅用于 `get-state`）；任务引擎在 capture/observe/动作前后检查取消，被取消的操作返回 `Cancelled("stopped")`，不产生 `action_failed`/`capture_failed` 假错误 trace；结束后 `clear_cancel()`，可继续下一次运行。 |
| `trace.query` | `{run_id?, task_id?, node?, since_seq?, limit?}` | `limit` 默认 200，clamp 1..2000；run 选择：显式 `run_id`（不存在 `NotFound`）→ 最新含该 `task_id` 的 run → 最新 run（无任何 run 时 `run_summary:null, traces:[]`）。返回 `TraceQueryResult{schema_version:1, query, run_summary?, traces[]}`；按 `run_id/task_id/node` 过滤并应用 `seq > since_seq` 后，按 `seq` 升序取前 `limit` 条（环形缓冲 4096 条内）。`query` 记录过滤条件；未传 `run_id` 而推断时写 `run_id` + `run_id_inferred:true`。**M2-UX**：可选 `tail: bool`（默认 false，保持旧语义）；`tail=true` 时取匹配集合的**最后** `limit` 条。`query` 额外给出 `matched_total`、`returned`、`has_more`，正向分页且 `has_more` 时给 `next_since_seq`（下一页传 `since_seq=next_since_seq`）；`tail` 非布尔返回 `-32602`。`diagnostic` 始终基于整段已保留 run 计算，与分页无关。 |
| `frame.get` | `{frame_id, roi?: [x,y,w,h], delivery?: "file"\|"base64"}` | `roi` 为**原帧实际像素**（1280×720 基线即帧像素）整数坐标；宽高必须 >0，越界自动 clamp，裁后为空返回 `InvalidParams`；`delivery` 默认 `"file"`（`base64` 时附 `bytes_base64`）。返回 `FrameInfo`：无 ROI 时 `path=original_path`；有 ROI 时写 `frames/<run>/<id>.roi-<x>-<y>-<w>-<h>.png`，`path=crop_path`、`roi=[实际x,y,w,h]`、`source_frame_id=<原 frame_id>`。未知 `frame_id` 返回 `NotFound`。 |
| `config.patch` | `{patch:{...}}` | 校验并深度合并后写回内存配置（不落盘），返回完整 `CoreConfig`。允许顶层 `log_level`、`ocr`、`vision`、`trace`、`daemon`、`connection`、`keep_artifacts`；嵌套仅允许 `ocr.{max_concurrency,intra_threads,preload}`、`vision.max_concurrency`、`trace.{keep_frames,save_all_frames}`、`daemon.keep_alive_on_gui_exit`、`connection`（对象或 null）。`log_level ∈ trace|debug|info|warn|error`；`ocr/vision.max_concurrency ∈ 1..=8`；`trace.keep_frames ∈ 1..=512`。`trace.trace_dir` 运行期不可改（改则 `InvalidParams`）；`resource_root/client_variant` 及未知 key 拒绝。 |

### 4.2a M2-UX 新增只读方法（不在 `control.writes` 中，无需租约）

| 方法 | 参数 | 语义 |
| --- | --- | --- |
| `trace.runs` | `{limit?}` | 已保留 run 的 `RunSummary[]`，**新→旧**；`limit` 默认 20，clamp 1..200。用于先选 `run_id` 再 `trace.query`，不必翻 `trace.jsonl`。 |
| `observe.screenshot` | `{}` | **只读诊断抓帧**。要求设备已连接且无运行中任务；不点击、不滑动、不改队列、不连接/重连；抓帧失败**不**改 `state`/`connection.state`/`last_error`，只把错误返回给调用方（日志记 `warn`，`read_only:true`）。帧落在 `frames/observe/`，返回 `FrameInfo`。全局限流 `OBSERVE_MIN_INTERVAL = 2000 ms`（所有连接共享），超限返回 `Busy` + `context{reason_code:"observe_rate_limited", retry_after_ms, min_interval_ms}`；运行中返回 `Busy` + `reason_code:"observe_capture_owned_by_task"`（请用 trace 的 `frame_id` + `frame.get`）；未连接返回 `NotConnected` + `reason_code:"observe_not_connected"`。 |

- `core.screenshot` **仍是写操作**（失败会把 core 置 `error`，与旧行为一致），AI allowlist 不变。
- `rpc.discover.control.read_only_observe` 自描述上述约束：`{methods:["observe.screenshot"], min_interval_ms, requires, never[]}`。
- 脱敏：返回值只含 `frame_id/尺寸/路径`，不含 token / write_key / lease_id；路径位于 `state_dir` 下，与 `frame.get` 同级暴露面。

### 4.2b M2-MCP：直写与 kill switch

| 方法 | 类别 | 参数 | 语义 |
| --- | --- | --- | --- |
| `input.tap` | 写（`WRITES`） | `{x, y, _control?}`（表面像素/当前固定 1280×720） | 只有 daemon 以 `--direct-input` 启动时可用（否则返回 `ERR_DIRECT_INPUT_DISABLED`）；要求设备已连接、没有运行中的任务（`direct_input_owned_by_task`）；越界/非有限点返回 `InvalidParams` + `ERR_COORDINATE_OUT_OF_BOUNDS`。经过单写 executor：返回 `{kind, point, dispatch_status: accepted\|unknown, verification:"unknown", elapsed_ms, reason_code, actor_kind, lease_holder, epoch, command_id, policy_rule_id, policy_version, used_count, remaining, coop_grant_id?}`；人类 GUI 持有 active lease 时非人类直写直接 `ERR_HUMAN_LEASE_ACTIVE`；CoopGrant 有效时允许人类 GUI lease 下的一次 AI 直写。**不产生 NodeTrace**，只写日志（`direct_input:true`，含审计字段、脱敏）。 |
| `input.swipe` | 写（`WRITES`） | `{x1,y1,x2,y2,duration_ms?=300}` | 约束同上；`duration_ms` 限制在 50..5000。 |
| `control.kill_switch` | 控制（无需租约） | `{}` | 关闭直写；如果 owner 是 `ai`：停止运行、清空待执行任务、撤销租约；同时清除 CoopGrant、锁存 executor kill switch、撤销 AI/automation Policy 授权并递增 `policy_version`。之后 `control.acquire{owner:"ai"}` 返回 `kill_switch_engaged`（`ERR_KILL_SWITCH`），直到 daemon 重启。人类租约/运行不受影响。幂等（`already_engaged`）。 |
| `control.coop_grant` | 写（`WRITES`） | `{grantee, allowed_caps, max_actions, ttl_seconds?, _control}` | 新增（P0-SEC）。仅人类 GUI 持 active lease 时显式开启；`grantee∈{ai,automation}`、`allowed_caps⊆{input:tap,input:swipe}`、`max_actions≥1`、`ttl_seconds` 默认 300 上限 1800；绑定当前 lease/epoch。返回 `CoopGrant`。人类切回/抢操作/release/revoke/kill 立即清除/失效。 |
| `control.coop_revoke` | 控制（无需租约） | `{}` | 新增（P0-SEC）。立即撤销当前 CoopGrant（仅降权），返回 `{ok, revoked}`。 |
| `control.coop_status` | 只读 | `{}` | 新增（P0-SEC）。返回当前 `CoopGrant` 或 `null`。 |

- `control.status` 新增字段：`ai_write_enabled`、`direct_input`、`ai_config_patch`、`allow_ai_consuming`（实验启动开关，默认 false，kill switch 后 false）、`kill_switch`、`coop_grant`（当前 CoopGrant 或 `null`）、`policy_version`、`write_executor`（`stop_generation/kill_switch_latched/in_flight_unknown/dispatched_total/rejected_total/ledger_entries/recent[]` 审计快照，脱敏）；`core.status` 新增 `write_executor`、`coop_grant`、`in_flight_unknown`；`task.stop` 新增 `in_flight_unknown`。
- AI allowlist = 基础列表（不变）+ `--direct-input` 时的 `input.*` + `--ai-allow-config-patch` 时的 `config.patch`。这些开关只能由 daemon 启动参数设置（`set_ai_policy` 在首个租约之后调用返回 `policy_after_lease`）。
- MCP 网关见 [`docs/mcp.md`](mcp.md)。

### 4.2c P0-A / P0-B / P1：Policy、诊断与自动化

| 方法 | 类别 | 参数 | 语义 |
| --- | --- | --- | --- |
| `policy.status` | 只读 | `{audit_limit?}`（1..=256，默认 50） | `PolicyStatus`（`schemas/policy-status.schema.json`）：`capabilities`（能力→默认模式）、`grants[]`（含 `policy_version`/`revoked`/已有 `used_count`）、`remaining{grant_id→{count,cost_units}}`、`recent_audit[]`（新→旧，已脱敏；P0-SEC 增加 `actor_kind/lease_holder/epoch/policy_version/used_count`）、`policy_version`、`persistent_file`、`persistent_retained`、`max_grants=64`。不返回任何凭据 |
| `policy.grant` | 写（`WRITES`） | `GrantRequest`（`schemas/grant-request.schema.json`）：`capability, subject, scope, effect, budget{count?,cost_units?,resource_kind?,cooldown_ms?,daily_limit?}, conditions{min_resources?,allowed_hours_utc?,allowed_task_types?,allowed_interfaces?}, reason?, ttl_seconds?, run_id?` | 需要持有租约；AI 调用一律 `write_denied`（不能自我提权）。创建有界授权并返回 `AutoGrant`；`once` 强制 `count=1`；`time_window` 必填 `ttl_seconds∈1..=604800`；活跃授权上限 64；`persistent` 原子写入 `state_dir/policy.json`（≤64 KiB，仅持久授权）。**实验（ADR-008，daemon `--allow-ai-consuming`，默认关闭）**：AI 持有 active 租约时，人类 CLI 可提交 `_control: {"epoch": <当前 AI epoch>, "human_write_key": "<人类写密钥>", "command_id": ...}`（不轮换 AI 租约）签发绑定当前 AI lease/epoch 的 grant；消耗型 grant 必须 `subject=ai`；`authorized_by` 记为 `cli`；AI key、错误 epoch、kill switch 均拒绝 |
| `policy.revoke` | 写（`WRITES`） | `{grant_id}` | 需要租约且非 AI（实验开启且 AI 持租约时允许相同人类写密钥证明路径，不轮换租约）。立即置 `revoked=true` 并写 `grant_revoked` 审计（`persistent` 落盘保留 `revoked:true`，重启不复活）；未知/已撤销 id 返回 `-32000 InvalidParams`（`grant_not_found`） |
| `diagnosis.export` | 只读 + Policy `export_bundle` | `{run_id?, out?}` | 先过 Policy（`capability="export_bundle", actor="read_client", source="diagnosis_export"`，默认 `auto_allow`），再生成脱敏诊断包目录（缺省 `state_dir/diagnostics/diagnostic-<run>-<ms>/`，11 个文件，含 SHA-256 `manifest.json`，**不含截图像素与凭据**）；返回 `{schema_version, bundle_dir, run_id, file_count, redacted:true, screenshot_pixels_included:false, manifest}`；缺失 run 等错误为 `-32000` + 字符串码（如 `run_not_found`） |
| `automation.status` | 只读 | `{}` | 默认关闭配置快照：`{schema_version, config, last_result, defaults{reconnect_enabled:false, notifications_enabled:false, schedules:false}, read_only_status_endpoint:"not_implemented"}` |
| `automation.configure` | 写（`WRITES`） | `{config: AutomationConfig}`（`schemas/automation-config.schema.json`） | 需要租约；Policy 能力 `config:write`（默认 `ask`，需人类先授权）。校验 `schedules≤8`、id 合法唯一、启用项仅 `StartUp`/`Award`、UTC `HH:MM`、webhook 仅 `http://` 回环/私有字面 IP（无 `@/?/#`）。按需创建/撤销 `subject="automation"` 的 persistent 授权并落盘 `state_dir/automation.json`；返回同 `automation.status` |

- Policy 判定模型、默认策略表、`auto_allow` 格式与准入顺序：见 [`adr/ADR-005-policy-diagnosis-automation.md`](adr/ADR-005-policy-diagnosis-automation.md) §2；P0-SEC 硬红线、单写 executor、CoopGrant 与审计见同 ADR §8。控制拒绝统一 `-32001` + `data{category:"control", reason_code, error_code, retriable}`；`error_code` 为规范码（如 `ERR_HUMAN_LEASE_ACTIVE`、`ERR_STALE_EPOCH`、`ERR_LEASE_HELD`、`ERR_KILL_SWITCH`、`ERR_POLICY_DENY_HARD_REDLINE`、`ERR_COOP_GRANT_INVALID`、`ERR_COOP_GRANT_DENIED`、`ERR_COMMAND_ID_CONFLICT`、`ERR_STOP_BARRIER`、`ERR_ACTION_OUTCOME_UNKNOWN`、`ERR_COORDINATE_OUT_OF_BOUNDS`、`ERR_POLICY_VERSION_CHANGED`），旧 `reason_code` 保留兼容（`policy_approval_required`、`policy_budget_exhausted`、`policy_cooldown`、`policy_condition_failed`、`policy_denied`、`stale_or_missing_lease`、`lease_held`、`write_denied` 等）。
- `control.kill_switch` 追加行为：撤销 `subject ∈ {ai, client, automation, any}` 的授权（含 persistent，落盘）并释放空闲的 automation 租约；人类租约/运行与只读诊断能力不受影响。
- `task.catalog` 每个条目追加 `policy_capability`、`consuming`、`irreversible`（来自 `maa_types::task::TASK_POLICY_METADATA`；未登记任务 → `task:consuming`）。
- `observe.screenshot` 先过 Policy `capture`（默认 `auto_allow`）。
- `trace.query` 响应追加可选 `failure: FailureReport`（见 §4.3），旧客户端可忽略。
- 幂等：`command_id` replay 命中缓存直接返回缓存结果，**不重复扣 Policy 预算**；同 id 不同参数 → `command_id_conflict`。
- AI 允许列表不变（见 §4.2b）；`policy.grant/revoke` 与 `automation.configure` 不对 AI 开放（实验 human-key proof 仍要求人类写密钥，AI 证明仍 `write_denied`）。MCP 网关新增只读工具 `maa_policy_status`、`maa_automation_status`、`maa_diagnosis_export`，见 [`mcp.md`](mcp.md)。

### 4.3 `TraceQueryResult` / `RunSummary` 字段（AI 自足契约）

- `RunSummary`：`run_id, task_id, task_type, chain, status("running"|"completed"|"failed"|"stopped"), started_at, finished_at?, steps, trace_count, error?: MaaErrorData, reason?, failed_node?, failed_attempt?, failed_reason_code?, last_action?, last_trace_seq?, trace_file?, summary_file?`。
- `TraceQueryResult`：`schema_version, query, run_summary?, traces[], failure?: FailureReport`。`FailureReport`（P0-B，`schemas/trace-query-result.schema.json` 内定义）：`category ∈ adb_disconnected|capture_or_resolution|permission_or_policy|action_unknown|recognition_mismatch|popup_or_unknown_surface|other|none`、`summary`、`last_successful_node?`、`first_failed_node?`、`evidence?`、`roi?`、`score?`、`ocr_text?`、`candidates[]`、`dispatch_status`、`verification`、`action_outcome{dispatch_status, verification}`、`device_state`、`control_state`、`policy_state`、`suggested_action`。`first_failed_node`/证据按 `run_id` 过滤，跨 run 不串扰；字段缺省（旧响应/旧 fixture 无 `failure`）仍可反序列化。
- `NodeTrace`：`seq, ts, run_id, task_id, task_type, chain, node, attempt, frame_id?, observation{algorithm,roi?,params,result{matched,score?,threshold?,rect?,ocr?,alternatives[],error?},elapsed_ms}, decision{outcome,reason_code,reason,next?,candidates[]}, action?{kind,params,point?,ok,error?,elapsed_ms,dispatch_status?}`。`action.dispatch_status`（`accepted`/`unknown` 等）与 `stages.dispatch_status` 为 P0-SEC 可选增量，旧 trace 缺省兼容；`unknown` 表示动作越过派发边界、效果未知且不自动重试。
- 失败时 `failed_node/failed_attempt/failed_reason_code/last_action` 取自该 run 最后一条 trace；`run_summary.error` 为 `MaaErrorData`。`run.finished` 事件携带同一组摘要字段（含 `status/reason/error/steps/trace_count/failed_*/last_action`）。
- **范围说明（A2）**：`trace.query` 从内存环形缓冲（4096 条）与 `runs` 摘要查询；daemon 重启后不自动从历史 `trace.jsonl` 回载。`trace.jsonl` 与 `run.json` 已持久化供外部工具读取。`keep_frames/save_all_frames` 当前只做校验/保存，尚未做磁盘淘汰策略。
- **Surface 增量（P0-SEC）**：`Frame`/`FrameInfo` 可选 `timebase`（默认 `monotonic`）、`media_pts_ns`、`frame_index`、`dpi_scale`、`health_flags`；`InputDispatchResult.status ∈ Accepted|Dropped|Unknown|PermissionDenied|Unsupported`；`SurfaceCapabilities` 增加 `writable`/`supports_background_input`/`timebase`，只读 Surface 写操作显式 `Unsupported`；坐标三层：1280×720 逻辑基准 ↔ 客户区物理像素 ↔ 桌面全局（当前固定 1280×720，不做归一化），越界/非有限点拒绝。详见 [`adr/ADR-006-runtime-surface.md`](adr/ADR-006-runtime-surface.md) §8。

## 5. 状态机、事件与降级（M1-A2）

`CoreState = idle | connecting | connected | running | paused | error`。

| 迁移 | 触发 | 事件顺序（关键项） |
| --- | --- | --- |
| `idle→connecting→connected` | `core.connect` 成功 | `connection.changed(connecting)` → `state.changed(connecting)` → `connection.changed(connected)` → `state.changed(connected)` |
| `idle/error→connecting→error` | `core.connect` 失败 | `connection.changed(connecting)` → `state.changed(connecting)` → `connection.changed(error)` → `state.changed(error)`；`last_error` 记录 `MaaErrorData` |
| `connected→running` | `task.start` | `state.changed(running,prev=connected)` → `run.started` → `task.started` |
| `running/paused→paused` | `task.pause` 在下一决策边界 | `task.paused{run_id,task_id,node}` → `state.changed(paused,prev=running)` |
| `paused→running` | `task.resume` 在边界 | `task.resumed{run_id,task_id,node}` → `state.changed(running,prev=paused)` |
| 运行结束（成功/停止） | 链完成 / `task.stop` | `state.changed(connected,prev=...)` → `run.finished{status:"completed"\|"stopped",...}` → `task.finished` → `run.json` 写入；`task.stop` 取消 in-flight adb 子进程，2 s 内完成且不产生假错误 trace |
| 运行失败（设备/超时等） | 节点/动作失败（含运行中 ADB 断开） | `run.finished{status:"failed",error,steps,trace_count,failed_node,failed_attempt,failed_reason_code,last_action}` → `task.finished` → `connection.changed(error,connected=false)` → `state.changed(error)`；trace 保留失败节点/动作结果/`reason_code`（如 `capture_failed`/`action_failed`）；队列中失败项保留、待执行项保持 pending；A4 起运行中 ADB 断开实测/测试路径 ≤5 s（capture/touch 单次超时 4 s） |
| 任意→idle（显式断开） | `core.disconnect` | 运行中先走停止 → `connection.changed(disconnected)` → `state.changed(idle)`；清空 `last_error`；队列保留 |
| 空闲设备意外离线 | 非运行状态 capture 失败 / 设备不可用 | `connection.changed(error,connected=false)` → `state.changed(error)`；`last_error=DeviceError(retriable=true)`；队列保留；之后显式 `core.disconnect` 回 idle 且队列仍保留（M1 不做自动重连） |

- 每条 trace 产生时立即追加 `runs/<run_id>/trace.jsonl`（flush）、发 `node.trace` 事件（data 即完整 `NodeTrace`）并入日志/内存；`trace.jsonl` 与 `trace.query` 返回的 trace 内容一致。
- 运行中 ADB capture/action 返回 `DeviceError`：A4 起 ADB 触控 `touch_timeout_ms=4000`、capture 超时 4000 ms（`command_timeout_ms=10000` 仅用于 `get-state`）；`cancel_inflight()` kill 活跃 adb 子进程并在取消/超时路径不 join 管道读线程，错误立即进 trace（`reason_code:"capture_failed"`/`action_failed`）并触发 `run.finished(failed, DeviceError, retriable=true)`、`connection.changed(error,connected=false)`、`state=error`；A4 以阻塞/失败注入测试验证 2 s stop 与 5 s 断线预算，真实拔线耗时由 Win11 `verify-m1-a4.ps1` / A6 记录。
- 空闲断开语义（A4 固定）：显式 `core.disconnect` → idle + `connection.changed(disconnected)`，队列保留；空闲设备意外离线（screenshot capture 失败）→ state/connection=error + `last_error=DeviceError(retriable)` + `connection.changed(error,false)`，队列保留，随后显式 disconnect 回 idle。M1 不做自动重连。
- 事件环形 512、日志 512、trace 4096；事件/日志独立 `seq` 从 1 递增。慢消费者 lag 发 `{"method":"event","params":{"kind":"lagged","missed":N}}`。

## 6. `maad` CLI 参数

`maad [--stdio] [--resource <dir>] [--variant CN|YoStarEN|YoStarJP|YoStarKR|txwy] [--ws-port <u16>] [--replace] [--config <json>] [--state-dir <dir>]`

- resource 根优先级：`--resource` > `$MAA_RS_RESOURCE` > config `resource_root` > `./vendor/MaaAssistantArknights/resource`。
- `--state-dir` 覆盖 `config.trace.trace_dir`（见 §1.1）。
- 退出码、发现文件生命周期与 `--replace` 语义保持 M0：`0` 正常；`2 ValidationFailed`；`3 AlreadyRunning`；`4 Internal`；失败 stderr 单行 JSON 并写 `last_error.json`。
- M0 已验证：发现文件缺失/存活/过期/不可解析、`--replace`、`daemon.shutdown` 清理、token 401、GUI 自动重连。M1-B 仍需验证 GUI 侧 discovery 等待/错误页与 `keep_alive_on_gui_exit`。

## 7. `maa` CLI（M1-A5 全子命令）

全局参数：`--url <ws>` + `--token <token>`，否则读取 `--daemon-file` 或 `MAA_RS_DAEMON` / 默认 discovery；输出不打印 token。除 `status` 人类可读模式外均输出 JSON；错误打印 RPC message + data 并以非 0 退出。

| 子命令 | 对应 RPC / 说明 |
| --- | --- |
| `maa status [--json]` | `core.status`（默认单行 `state=... version=... seq=... queue=...`） |
| `maa ping` / `maa discover` / `maa shutdown` | `system.ping` / `rpc.discover` / `daemon.shutdown` |
| `maa rpc <method> [params-json]` | 任意 JSON-RPC 调用（Windows 原生传参时 JSON 内 `"` 需转义为 `\"`） |
| `maa connect --adb-path ... --serial ... --touch-mode ...` / `maa disconnect` / `maa screenshot` | `core.connect` / `core.disconnect` / `core.screenshot` |
| `maa resource info` / `validate [--root ...]` / `resolve <name>` | `resource.info` / `resource.validate` / `resource.resolve_task` |
| `maa task catalog` / `append`（别名 `add`）/ `list` / `update` / `remove` / `start` / `pause` / `resume` / `stop` | `task.*`（`append/update --params` 为 JSON；Windows 同样转义 `"`） |
| `maa frame get --frame-id <id> [--roi x,y,w,h\|[x,y,w,h]] [--delivery file\|base64]` | `frame.get` |
| `maa log query [--since-seq] [--level] [--limit]` | `log.query` |
| `maa trace last [--limit]` / `trace query [--run-id] [--task-id] [--node] [--since-seq] [--limit]` | `trace.last` / `trace.query` |
| `maa events [--follow] [--json] [--since-seq] [--kinds a,b] [--logs] [--log-level] [--max-events] [--timeout-secs]` | `events.subscribe`；`--follow` 通过 WebSocket 订阅并输出 NDJSON（`event`/`log` 推送帧），`--max-events` / `--timeout-secs` 到限退出，ack 校验 `subscribed=true` |
| `maa config get` / `config patch --patch <json>` | `config.get` / `config.patch` |
| `maa policy status` / `policy grant <json>` / `policy revoke <grant_id>` | `policy.status` / `policy.grant`（位置参数为 JSON `GrantRequest`，缺省 `{}`）/ `policy.revoke` |
| `maa automation status` / `automation configure <json>` | `automation.status` / `automation.configure`（位置参数为 JSON `AutomationConfig`，缺省 `{}`） |
| `maa diagnosis export [run_id] [--out <dir>]` | `diagnosis.export`（输出脱敏诊断包目录，不含像素与凭据） |

`maa-ipc::client::follow_events(url, token, params, timeout, max_messages, on_message)` 是 `events --follow --json` 的库实现，A5 测试覆盖 ack、kinds 过滤、max_messages 与错误关闭。
