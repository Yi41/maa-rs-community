# ADR-005：统一 Policy / Capability Kernel、失败诊断包与默认关闭的安全自动化（P0-A / P0-B / P1）

- 状态：**采纳（离线验证通过；P0-SEC 写一致性 / CoopGrant / 审计已在 Win11 真机验证，见 §8 与 [`../acceptance/p0-write-consistency.md`](../acceptance/p0-write-consistency.md)；P1 自动化真机未验证）**
- 非官方社区重写，AGPL-3.0。
- 基线：`review/p2` @ `e8703e2`（ADR-002 / ADR-003 / ADR-004 之上增量）。

## 1. 决策

| 模块 | 结论 | 不做 / 后置 |
| --- | --- | --- |
| P0-A Policy/Capability Kernel | 新增 `maa_types::policy`（DTO、14 项 `CAPABILITIES`）与 `maa_core::policy::PolicyStore`：`deny / ask / auto_allow / auto_deny` 四态；带 `scope + budget + conditions + audit` 的有界自动授权（`once / this_run / session / time_window / persistent`）；`revoke` 立即生效；`control.kill_switch` 撤销 `ai/client/automation/any` 授权 | 不引入表达式语言/脚本化策略；不按任务内容做语义判断（只按 capability + 元数据）；AI 不能 `policy.grant/revoke` |
| P0-B 失败诊断摘要 | `trace.query` 结果新增可选 `failure: FailureReport`（`category/summary/last_successful_node/first_failed_node/evidence/roi/score/ocr_text/candidates/dispatch_status/verification/action_outcome/device_state/control_state/policy_state/suggested_action`），分类 `adb_disconnected / capture_or_resolution / permission_or_policy / action_unknown / recognition_mismatch / popup_or_unknown_surface / other / none`；按 `run_id` 过滤，跨 run 不串扰 | 不做图像理解式归因；不猜测不存在的证据（缺失字段保持 null / "not_sent"/"not_applicable"） |
| P0-B 脱敏诊断包 | `diagnosis.export`：`state_dir/diagnostics/diagnostic-<run>-<ts>/`，11 个文件（`status.json`、`trace.query.json`、`diagnostic_summary.json`、`policy_decisions.json`、`resource_hashes.json`、`schema.json`、`trace.jsonl`、`logs-summary.txt`、`roi-evidence.json`、`README.txt`、`manifest.json`（SHA-256））；逐行 `redact_text`；**不含任何截图像素**（无 png/jpg），不改源 trace 文件；GUI 顶部「一键导出脱敏诊断包」按钮 | 不打 zip；不打包 `daemon*.json` / discovery / `policy.json` / 日志原件 |
| P1 ADB 自愈 / 通知 / 定时 | `maa_types::automation` + `maa_core::automation::AutomationStore`（`state_dir/automation.json`，≤64 KiB）；**默认全部关闭**；`maa-daemon` 每 5 s 跑一次 `automation_tick()`（spawn_blocking） | 只支持显式 `StartUp`/`Award` 的 UTC `HH:MM` 定时（≤8 条，每天最多一次、不补发、不自动重试）；webhook 仅 `http://` 回环/私有字面 IP；**只读状态查询端点未实现**（`automation.status.read_only_status_endpoint = "not_implemented"`） |

## 2. Policy 模型（P0-A）

### 2.1 能力清单与默认策略

`CAPABILITIES`（14 项）：`read`、`capture`、`diagnose`、`export_bundle`、`device:reconnect`、`device:connect`、`input:tap`、`input:swipe`、`task:start`、`task:pause`、`task:resume`、`task:stop`、`task:consuming`、`config:write`。

| 模式 | 能力（`PolicyStore::defaults()`） |
| --- | --- |
| `auto_allow`（有界内建预算） | `read`、`capture`、`diagnose`、`export_bundle`、`device:connect`（人工连接有界 1000）、`task:start`、`task:pause`、`task:resume`、`task:stop` |
| `ask`（需显式授权） | `input:tap`、`input:swipe`、`task:consuming`、`config:write`、`device:reconnect` |

- 任务引擎（`source = "task_engine"`）执行已登记为安全的 `StartUp`/`Award` 时，`input:tap|swipe` 视为 `auto_allow`，并按 run 维度计数：`tap ≤ 10000`、`swipe ≤ 1000`（耗尽后 `policy_budget_exhausted`）。
- 未登记能力 → `deny`（`policy_denied`）；`task.append` 传入未登记任务类型**不**在 Policy 层抢先拦截，交核心返回原有 `unsupported_capability` / `Mapped` 别名语义。
- 任务能力映射来自 `maa_types::task::TASK_POLICY_METADATA`（`StartUp`/`Award` → `task:start`, `consuming=false`, `irreversible=false`；`Mission` 为显式 Mapped 别名；未登记 → `task:consuming`），`task.catalog` 输出 `policy_capability/consuming/irreversible`。

### 2.2 自动授权（`GrantRequest` → `AutoGrant`）

- `effect`：`auto_allow`（在预算内放行）或 `auto_deny`（记住拒绝，授权未撤销前一律 `policy_denied`）。
- `subject`：`human | gui | cli | ai | client | automation | any`（`any` 匹配所有 actor）。
- `scope`：`once`（强制 `count = 1`）、`this_run`（绑定 `run_id`，缺省取当前 run）、`session`（本次 daemon 生命周期）、`time_window`（必须带 `ttl_seconds`，1..=604800）、`persistent`（写入 `state_dir/policy.json`，重启保留）。
- `budget`：`count`、`cost_units`、`resource_kind`、`cooldown_ms`、`daily_limit`；`grant` 校验：`count/daily_limit` 1..=100000、`cost_units` 有限且 `0 < v ≤ 1e9`、全空时 `count = 1`。
- `conditions`（空数组 = 不限制）：`min_resources`、`allowed_hours_utc`、`allowed_task_types`、`allowed_interfaces`。
- 上限：活跃授权 ≤ 64，审计环形 ≤ 256，`policy.json` ≤ 64 KiB；`authorized_by` / `reason` / `run_id` / 审计字段全部经 `redact_reason`（`redact_text` + 截断 256）。
- 判定顺序（`authorize`）：匹配授权 → 预算（`policy_budget_exhausted`）→ 冷却（`policy_cooldown`）→ 条件（`policy_condition_failed`）；`auto_deny` 直接 `policy_denied`；无匹配时按默认模式（`ask` → `policy_approval_required`）。
- 授权/撤销响应与审计：`policy.grant` 返回 `AutoGrant`；`policy.revoke {grant_id}` 立即置 `revoked=true` 并写 `grant_revoked` 审计，`persistent` 文件同步落盘（保留 `"revoked": true` 记录，不会在重启后复活）。
- 失败原因码（控制拒绝 `-32001`，`data.reason_code`）：`policy_approval_required`、`policy_budget_exhausted`、`policy_cooldown`、`policy_condition_failed`、`policy_denied`。

### 2.3 准入顺序（`Admission::admit`，`crates/maa-core/src/control.rs`）

1. `lease_id` / `epoch` 校验（`stale_or_missing_lease`）→ 2. AI kill switch（`kill_switch_engaged`）→ 3. 直写两钥匙（`direct_input_disabled`，先于 Policy）→ 4. `command_id` 缓存 replay（**不重复扣预算**，参数不同 `command_id_conflict`）→ 5. AI 原 allowlist（`write_denied`，先于 Policy）→ 6. `policy.grant/revoke` 对 AI 一律 `write_denied`（AI 不能自我提权）→ 7. Policy 检查 → 8. `closed` / 缓存容量 4096 → 9. 执行并缓存。

> 有意偏差：AI 原 allowlist 的 `write_denied` 保留在 Policy 之前，这样旧客户端在未开启写权限时仍看到原来的 `write_denied`（而不是新的 `policy_approval_required`）；两把钥匙与 Policy 的相对顺序保持"钥匙先于策略"。

### 2.4 kill switch 与 Policy

`control.kill_switch`：`ai_held = owner ∈ {ai, automation}`；关闭直写、撤销 AI/自动化租约并停止其运行、清空其待执行队列（人类租约/运行不受影响），并调用 `PolicyStore::on_kill_switch()` 撤销所有 `subject ∈ {ai, client, automation, any}` 的授权（含 persistent，落盘）；`automation_release_idle()` 清理 automation 持有的空闲租约。人类（`gui/cli`）授权与只读诊断能力不受影响。

## 3. `auto_allow` 格式与 RPC / GUI

- 请求（`schemas/grant-request.schema.json`）：
  ```json
  {"capability":"input:tap","subject":"gui","scope":"session","effect":"auto_allow",
   "budget":{"count":10,"daily_limit":10,"cooldown_ms":0},
   "conditions":{"allowed_task_types":[]},
   "reason":"human remembered approval","ttl_seconds":null,"run_id":null}
  ```
- GUI「策略与自动授权」面板：能力/主体/作用域/次数/TTL 选择 + 「按范围自动允许」（`auto_allow`）/「拒绝并记住」（`auto_deny`）+ 授权列表（「立即撤销」按钮）+ 最近审计；GUI 写方法自动附加 `_control`。
- 新增写方法（进入 `control.writes`）：`policy.grant`、`policy.revoke`、`automation.configure`；只读：`policy.status`、`automation.status`、`diagnosis.export`。
- `core.status` 附加 `policy`（`audit_limit = 20`）与 `automation` 快照；`status.json`/`core.status` 不含任何凭据。

## 4. 失败诊断摘要与脱敏诊断包（P0-B）

- `FailureReport` 挂在 `TraceQueryResult.failure`（`#[serde(default)]`，旧响应/旧 fixture 无此字段仍可反序列化，`PROTOCOL_VERSION = 1` 不变）：
  - `first_failed_node`：按 `run_id` 过滤后首个失败节点；`last_successful_node`：最后一个命中节点。
  - `evidence`：失败 observation 的 `roi / score / threshold / ocr / candidates / error` 摘要；`action_outcome`：最后一条 trace 的 `stages.dispatch_status / verification`（缺省 `not_sent` / `not_applicable`）。
  - `device_state / control_state / policy_state`：导出当时的设备、租约与策略摘要（由 `trace_query_page` 回填）。
  - GUI 诊断区新增失败摘要块（`category == "none"` 时隐藏），标签映射见 `main.js::renderFailureSummary`。
- 诊断包（`diagnosis.export {run_id?, out?}`）：先过 Policy `export_bundle`（默认 `auto_allow`，`actor = read_client`），再 `CoreService::export_diagnostic_bundle`；缺省目录 `state_dir/diagnostics/`；错误码字符串（`run_not_found` 等）映射为 `-32000`；返回 `{schema_version, bundle_dir, run_id, file_count, redacted:true, screenshot_pixels_included:false, manifest}`。`trace.jsonl` 由内存 trace 逐行脱敏写出（不复制原文件），`logs-summary.txt` 取 `log_query` 500 条脱敏；`roi-evidence.json` 只记录 ROI 命中/候选证据，不含像素。

## 5. P1：默认关闭的安全自愈 / 通知 / 定时

- `AutomationConfig`（`schemas/automation-config.schema.json`）：`reconnect_enabled:false`、`pause_on_disconnect:true`、`screenshot_after_reconnect:true`、`export_on_failure:false`、`notifications_enabled:false`、`webhook_url:null`、`schedules: []`；`AutomationSchedule{id, enabled:false, time_utc:"08:00", task_type:"StartUp", last_attempt_date, last_result}`。
- `automation.configure` 走 `config:write` Policy（默认 `ask`），并要求持有租约；校验：`schedules ≤ 8`、id 合法唯一、`enabled` 项仅 `StartUp`/`Award`、`time_utc` 为 UTC `HH:MM`、webhook 仅 `http://` 且无 `@/?/#`、host 仅 `localhost` 或私有/回环字面 IP。
- 启用 `reconnect_enabled` 首次会给 `subject=automation` 建 `device:reconnect` persistent 授权（count/daily 12）；首次启用任一定时会给 `automation` 建 `task:start`(4)、`input:tap`(4096)、`input:swipe`(256) persistent 授权（`allowed_task_types=[StartUp, Award]`）；关闭时按 source 撤销。
- `automation_tick()`（daemon 每 5 s）：首次只建立基线（不补发）；已连接→非连接且开启 `reconnect_enabled` → Policy `task:pause` → `device:reconnect`（`actor=automation, source=adb_self_heal`）→ `core.connect({})` → 成功后可选 `observe_screenshot`，失败且 `export_on_failure` 导出诊断包；UTC 定时到期先把 `last_attempt_date=今日` 落盘再 `automation_start(task_type)`（仅 `StartUp`/`Award`，空闲且无他人租约时自建 `owner=automation` 租约 + epoch，参数 `{"start_game_enabled": false}`，失败回滚），**绝不自动重试**；终态 `completed/failed` 新发现时通知（`push_log` 脱敏 + Windows `msg * /TIME:15` + 可选 loopback/private HTTP POST webhook 3 s 超时校验 2xx），`failed` 且 `export_on_failure` 导出诊断包；`seen_runs` ≤ 64。
- 未实现：可选只读状态查询端点（`automation.status.read_only_status_endpoint = "not_implemented"`）。
- 不抢租约：`automation_start` 在 `admission` 锁内拒绝 kill switch / closed / 当前有 run / 队列非空 / 他人持有租约；`automation_release_idle` 仅在 `owner == automation` 且无 run 时清租约。

## 6. 验证状态

### 6.1 离线（通过）

- `cargo test -p maa-core --lib policy::` 8/8（默认策略、grant 校验、预算/冷却/条件、auto_deny、revoke、kill switch、持久化脱敏、time_window 等）；`failure::tests` 2/2（旧 fixture 兼容、分类 `action_unknown`、`first_failed_node`、跨 run 不串扰、`permission_or_policy`）；`automation::tests` 2/2。
- `cargo test -p maa-ipc --test policy_diag` 5/5（默认 ask / GUI grant + 预算 + 撤销 / auto_deny；同 `command_id` 重放不重复扣预算；AI 不能 grant，kill switch 撤销 AI 授权且无点击；automation 默认关闭、不抢租约、Fight 与公网 webhook 被拒、kill switch 撤销 automation 授权；失败摘要 `recognition_mismatch` + 诊断包 11 文件 / 无 png / 无 secret / 源 trace 字节不变 / `run_not_found`）。
- `maa-ipc` 既有集成测试（`ipc_a2`、`observe_ux` 18/18 等）、`maa-mcp` 14/14、`maa-core` 其它测试全部通过（断言保留，仅按新的默认 `ask` 语义为测试显式补充人工授权路径）。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --locked --no-fail-fast` 全绿；`xtask schemas --check`（15 文件）、`xtask hash-manifest --check`（22 文件）、`validate-resource`（4076 节点 / 2918 模板, errors=0）、`startup-coverage --check`、`m2-coverage --check`、`ocr-eval` 95/95、`replay --lint-only` errors=0。
- GUI：`cargo fmt --check` / `clippy` / `build`（`maa-desktop.exe` 已重建）与 `node --check apps/desktop/src/main.js` 通过。

### 6.2 Win11 真机（MuMu `127.0.0.1:16384`）

> **后续进展（2026-12-21）**：P0-SEC 修复后已在 Win11 真机完成人类 lease 拒直写、CoopGrant、硬红线、预算、审计、停止屏障、kill switch 与 ADB 断线重连回归，见 §8 与 [`../acceptance/p0-write-consistency.md`](../acceptance/p0-write-consistency.md)；P1 自动化定时仍仅离线验证。以下保留当时的环境阻塞与待办记录，不改历史数据。

- 未完成（当时环境阻塞）：本轮真机脚本首次运行已验证默认安全态（默认模式、automation 默认关闭、`read_only_status_endpoint = not_implemented`、无授权/审计为空、GUI 人工租约 epoch 1 与设备已连接、`config.patch` 默认 `policy_approval_required`、状态栏 `resource CN · 4076 节点 / 2918 模板`）并产出截图 `artifacts/windows-policy/r00-reset-wake.png`、`r01-gui-default-readonly.png`、`r02-gui-connected-human-lease.png`；随后新建 loopback 连接随机失败（`WSAEADDRINUSE 10048`）。
- 根因（已定位，与代码无关）：本机第三方进程 `GHAccelUnified.exe`（`%LOCALAPPDATA%\GHAccel2\`，PID 3804）异常持有约 3.9 万个 loopback 套接字（26,056 ESTABLISHED + 13,049 BOUND，其中 13,006 条 `127.0.0.1:<p> → 127.0.0.1:443`），占满 Windows 动态端口段 1024–15000（13,977 个）；实测 12 次新建 WS 连接 2 成功 / 10 失败。单 daemon（无 GUI）连续 25 s 探测全部成功，确认 daemon 无锁死/accept 停摆。
- 待用户允许结束该进程（或自行重启加速器）后补完的真机项：GUI 授权/撤销按钮、auto_allow 预算/撤销/审计脱敏、`policy.json` 无凭据、两钥匙先于 Policy、AI 不能自授权、kill switch 撤销 AI/automation 授权且人类租约不受影响、旧 epoch/幂等/停止屏障回归、真实 `StartUp` 后 `failure.category == "none"`、ADB 断开 → 失败摘要 GUI 可见 → `adb connect` 恢复、GUI 一键导出诊断包（11 文件、无 png/secret）、P1 默认关闭与开启后受 Policy 约束、可选第二阶段 `--direct-input` 下 auto_allow 真实点击/预算耗尽/撤销。

## 7. 协议与 schema 兼容性

- `PROTOCOL_VERSION = 1`；`TraceQueryResult.schema_version = 1`。`schemas/` 12 → 15：新增 `policy-status.schema.json`、`grant-request.schema.json`、`automation-config.schema.json`；`trace-query-result.schema.json` 增补 `FailureReport` 定义与可选 `failure` 字段（旧客户端忽略新字段，新客户端兼容旧响应）。
- `docs/release/hash-manifest.json` 已由 `xtask hash-manifest` 重生成（22 个文件）。
- `maa-mcp` 新增 3 个只读工具：`maa_policy_status`、`maa_automation_status`、`maa_diagnosis_export`（均 `ToolClass::Read`，不向 AI 暴露 grant/revoke/configure）。
- `maa` CLI 新增：`maa policy status`、`maa policy grant <json>`（位置参数，JSON `GrantRequest`，缺省 `{}`）、`maa policy revoke <grant_id>`、`maa automation status`、`maa automation configure <json>`（位置参数，JSON `AutomationConfig`）、`maa diagnosis export [run_id] [--out <dir>]`。
- Tauri 代理 allowlist 新增只读 `policy.status` / `automation.status` / `diagnosis.export` 与写 `policy.grant` / `policy.revoke` / `automation.configure`（写方法由宿主进程附加 `_control`）。
## 8. P0-SEC：单写线性化点、CoopGrant、硬红线与写审计（2026-12-21）

外部融合评审后的 P0 安全修复补充，验收实测见 [`../acceptance/p0-write-consistency.md`](../acceptance/p0-write-consistency.md)。

- **单设备写线性化点**：`maa-core/src/write.rs::DeviceWriteExecutor`。直写 `input.tap/swipe` 与任务引擎 `RecordingSurface` 动作都经 `execute_input`：`command_id + payload_hash` ledger → kill-switch latch / stop-barrier / 人类 lease 适配 → Policy 硬红线 + `expected_policy_version` + 两阶段预算 reserve → `Dispatched` → `InputSink` → `Accepted/Dropped/Unknown/PermissionDenied/Unsupported`；Accepted/Unknown commit（Unknown 不自动重试），明确失败 rollback。`config.patch` 经 admission 后通过 `DeviceWriteExecutor::with_write_lock` 串行化（未进入 input ledger/两阶段 reserve，见验收记录 §6 边界说明）。
- **人类 active lease**：`gui`/`cli` 持 lease 时，缺少精确 lease 证明的非人类直写直接返回 `ERR_HUMAN_LEASE_ACTIVE`，不挂起排队、不进入 executor。
- **CoopGrant 最小版**（`maa-core/src/coop.rs`）：只能人类 GUI 持 active lease 时显式开启（`control.coop_grant`），绑定 `grantee`、`allowed_caps`（`input:tap`/`input:swipe`）、`max_actions`、短 TTL（默认 300 s，上限 1800 s）与当前 `lease_epoch`；人类切回/抢操作/release/revoke/kill switch 立即清除/失效并写审计。`control.coop_revoke` 无需 lease，`control.coop_status` 只读。
- **Policy 硬红线**：抽卡、碎石、商城消费、公招加急、账号/驱动级操作、未分类直写 = 不可 `auto_allow`；即使配置授权也拒绝（`ERR_POLICY_DENY_HARD_REDLINE`）。`auto_allow` 仍强制 TTL、单次/单日频次、预算与条件；grant/revoke/kill switch 递增 `policy_version`，executor 在线性化点校验 `expected_policy_version`；并发预算采用 reserve → commit/rollback 两阶段防超支。
- **停止屏障 / Unknown**：`task.stop` / shutdown 推进 stop barrier；越过 `Dispatched` 的动作停止后标 `Unknown`，不伪造成功或宣称零残留；`core.status.write_executor.in_flight_unknown` 与 `task.stop.in_flight_unknown` 可查询。任务动作 `dispatch_status = "unknown"` 写入 `ActionRecord`/`Stages` 与失败摘要。
- **审计字段**：`WriteOutcome` / 直写返回 / `PolicyAudit` 新增 `actor_kind`、`lease_holder`、`epoch`、`command_id`、`capability`、`policy_rule_id`、`policy_version`、`decision`、`used_count`、`remaining`、`coop_grant_id` 等；脱敏输出（`redact_text`/`redact_value` 也覆盖 `write_key`/`lease_id` 片段），不含 token/write_key。
- **幂等重放语义**：`command_id` 幂等检查（控制层缓存与 `DeviceWriteExecutor` ledger）位于部分鉴权之前时，重放**只回读历史缓存结果**（`replayed=true`），不触达 `InputSink`、不再次 reserve/扣预算、不消耗 CoopGrant，也不改变租约/策略状态；未命中缓存的新 command_id 仍在线性化点接受 kill-switch/停止屏障/lease-epoch/Policy 鉴权。`used_count` 为真实已提交次数：`reserve`/审计记录动作前已提交数（首次为 0），Accepted/Unknown commit 后 `WriteOutcome`/RPC 结果更新为提交后的值（首次为 1）。
- **RPC 错误码**：`error.data.error_code` 增加规范码（`ERR_HUMAN_LEASE_ACTIVE`、`ERR_STALE_EPOCH`、`ERR_LEASE_HELD`、`ERR_KILL_SWITCH`、`ERR_POLICY_DENY_HARD_REDLINE`、`ERR_COOP_GRANT_INVALID`、`ERR_COOP_GRANT_DENIED`、`ERR_COMMAND_ID_CONFLICT`、`ERR_STOP_BARRIER`、`ERR_ACTION_OUTCOME_UNKNOWN`、`ERR_COORDINATE_OUT_OF_BOUNDS`、`ERR_POLICY_VERSION_CHANGED` 等），旧 `reason_code` 保持兼容。
- **RPC 追加**：`control.coop_grant`（写）、`control.coop_revoke`、`control.coop_status`（只读）；`control.status`/`core.status`/`task.stop` 追加只读字段；`rpc.discover` 与方法名保持兼容。
- **离线 / 真机**：新增 `p0_write_consistency` 7 项、`p0_surface` 3 项，全 workspace 170 项通过；Win11 + MuMu 真机验证人类 lease 拒直写、GUI CoopGrant 控件 + 短 TTL 单次安全空白区 `(100,200)` 真机直写（真实鼠标不动）、幂等/冲突、Policy 审计/撤销、旧 epoch/lease、停止屏障、关闭 GUI 继续/重开接租约、ADB 断线重连、kill switch 与人类不受影响；证据路径与未验证项见验收记录。

### 8.1 外部复核修复（2026-12-21）

外部只读复核 `60e8b76` 后补充的修复 commit（不 amend，保留 `60e8b76` 为历史节点）：

- `PolicyStore::commit` 对 builtin 配额同时递减/清理 `builtin_reserved` 并返回真实剩余配额；`commit_detailed`/`rollback_detailed` 返回 `(真实已提交 used_count, remaining)`，持久 grant 的 `used_count/daily_used/used_cost_units/last_used_at` 在 commit 后落盘。
- `persist()` 使用独立 `persist_lock` 串行化“快照+写唯一临时文件+原子 rename”，文件 schema 追加单调 `persist_revision`（旧文件缺省 0 兼容）。
- 硬红线判定提前到 grant/预算/条件之前；匹配集合含 `AutoDeny` 时优先拒绝；`used_count_hint` 返回真实已提交次数。
- ADB 输入失败按阶段映射：进程启动前/明确未写出 = `Dropped`，权限错误 = `PermissionDenied`，启动后超时/取消/等待失败/写出中断 = `Unknown`（预算保守 commit）；minitouch 进入写出阶段失败直接 `Unknown` 且禁止回退 `adb shell input`，仅写出前失败允许回退。
- 只读 Surface 的 tap/swipe/key 均先因 `surface_not_writable` 返回 `Unsupported`；旧 `Result` 映射保留 `Unknown/PermissionDenied/Unsupported`。
