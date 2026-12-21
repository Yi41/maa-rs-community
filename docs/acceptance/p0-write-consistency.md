# P0 写一致性安全修复 + Runtime Surface 最小兼容增量 验收记录

- 状态：**离线 + Win11 真机通过**（2026-12-21）
- 仓库：`D:\maa-rs-m1\maa-rs`
- 分支：`feature/p0-write-consistency`
- 基线：`review/p2` @ `e3e2a05`
- 不变分支：`feature/pc-surface-poc` @ `9b7a545`（父 `e3e2a05`，未修改/未合并）
- 默认 Provider：ADB/MuMu（`127.0.0.1:16384`，1280×720）不变；未安装任何驱动、未接入 PC PoC、未实现 VideoSurface 或多分辨率归一化
- 非官方社区重写，AGPL-3.0；本文件与提交不包含任何 token / write_key / discovery / `daemon*.json` 内容

## 1. 审计结论与评审建议映射

| 评审建议 / 要求 | 实际位置 | 实现/结论 |
| --- | --- | --- |
| 单设备单写线性化点 | `crates/maa-core/src/write.rs` `DeviceWriteExecutor`；`crates/maa-core/src/lib.rs` `RecordingSurface` / `CoreService` | 新增单一 executor 队列：`command_id + payload_hash` ledger → kill-switch latch / stop-barrier / lease 适配 → Policy 红线 + `expected_policy_version` + 两阶段预算 reserve → `Dispatched` → `InputSink` → Accepted/Dropped/Unknown/PermissionDenied/Unsupported；Accepted/Unknown commit，明确失败 rollback；Unknown 不自动重试。直写 `input.tap/swipe` 与任务引擎动作（`RecordingSurface`）都经由 `execute_input`。 |
| 配置写收口 | `CoreService::config_patch` / `config_patch_body` | `config.patch` 先经 `Admission::admit_with_write`（lease/epoch/command_id replay/Policy authorize），再持 `operation` 锁并调用 `DeviceWriteExecutor::with_write_lock` 与设备写互斥串行化。它未进入 executor 的 input ledger/两阶段 reserve（由 admission 缓存与 Policy authorize 负责幂等/预算）。这是本轮与“所有字面写都进 ledger”的已知差异，见 §6 未验证/边界；未改坏既有 config/policy 测试。 |
| 人类 active lease 拒非人类直写 | `crates/maa-core/src/control.rs` `admit_inner`（`ERR_HUMAN_LEASE_ACTIVE`）；`crates/maa-ipc/src/jsonrpc.rs` | human owner（`gui`/`cli`）持有 lease 时，缺少精确 lease 证明的非人类直写立即返回 `-32001` + `data.reason_code`/`data.error_code = ERR_HUMAN_LEASE_ACTIVE`，不排队、不进入 executor、无 `in_flight_unknown`。AI 用自身 write_key 无法在人类持有 lease 时 `control.acquire`（`lease_held` / `ERR_LEASE_HELD`）。 |
| CoopGrant 最小版 | `crates/maa-core/src/coop.rs`、`control.rs`、`maa-types/src/policy.rs`、`maa-ipc/src/server.rs`、GUI `main.rs/index.html/main.js` | 只有人类 GUI 持有 active lease 时可 `control.coop_grant`：绑定 `grantee`（`ai`/`automation`）、`allowed_caps`（仅 `input:tap`/`input:swipe`）、`max_actions`、TTL（默认 300 s，上限 1800 s）与当前 `lease_epoch`。任何人类 takeover / 抢操作 / release / revoke / kill switch 清空并使 grant 失效。`control.coop_revoke` 无需 lease（只降权）；`control.coop_status` 只读。直写使用 GUI lease 证明 + `coop_grant` + `grantee`，先校验精确 lease 与 cache replay/conflict，再校验/消费 grant；仅结果 Ok 时 `consume` 并写 `coop_grant_used` 审计。 |
| Policy 硬红线 | `crates/maa-types/src/policy.rs` `HARD_REDLINE_CAPABILITIES` / `HARD_REDLINE_MARKERS` / `is_hard_redline_request`；`crates/maa-core/src/policy.rs` | `task:consuming`、空/未分类 capability、抽卡/碎石/商城/公招加急/账号/驱动级 marker（`gacha/pull/orundum/shatter/mall/shop/recruit/expedite/account/driver/...`）为不可 `auto_allow` 红线；即使配置 grant 也返回 `ERR_POLICY_DENY_HARD_REDLINE`，`policy.grant` 创建硬红线授权直接拒绝。`input:tap/swipe` 为非红线显式 UI 动作。 |
| `auto_allow` 约束、撤销与 `policy_version` | `crates/maa-core/src/policy.rs`、`write.rs` | `auto_allow` 仍有 TTL/单日/单次频次/预算/条件校验；grant/revoke/kill switch 递增 `policy_version`；executor 在锁内校验 `expected_policy_version`（变更返回 `ERR_POLICY_VERSION_CHANGED`）；两阶段 `reserve → commit / rollback` 防止并发超支（20 并发 / `max_budget=3` 测试只放行 3 次）。 |
| 停止屏障与 Unknown | `write.rs` `request_stop_barrier` / `in_flight_unknown`；`maa-task/src/lib.rs`；`maa-types/src/trace.rs` | `task.stop` / `request_shutdown` 推进 stop barrier。已越过 `Dispatched` 的动作在屏障后标 `Unknown`；任务动作 `dispatch_status:"unknown"` 写入 trace action/stages，并计入 `core.status.in_flight_unknown` / `task.stop.in_flight_unknown`；不伪造成功、不宣称零残留、不自动重试 Unknown。 |
| 审计字段与脱敏 | `maa-types/src/policy.rs` `PolicyAudit`、`write.rs` `WriteOutcome`、`maa-core/src/lib.rs` 直写结果/日志、`maa-ipc/src/jsonrpc.rs` | 审计/结果包含 `actor_kind`、`lease_holder`、`epoch`、`command_id`、`capability`、`policy_rule_id`、`policy_version`、`decision`、`used_count`、`remaining`、`coop_grant_id` 等；日志/审计统一脱敏，不含 token/write_key/lease 秘密。 |
| Runtime Surface 最小增量 | `maa-types/src/frame.rs`、`maa-controller/src/surface.rs` / `adb.rs`、`maa-core/src/artifacts.rs`、`maa-task/src/lib.rs` | `Frame`/`FrameInfo` 增加可选 `timebase(default monotonic)`、`media_pts_ns`、`frame_index`、`dpi_scale`、`health_flags`；`InputSink` 增加 `dispatch_tap/swipe/key -> InputDispatchResult{status: Accepted|Dropped|Unknown|PermissionDenied|Unsupported, detail}`（旧结果映射兼容）；`SurfaceCapabilities` 增加 `writable(default true)`、`supports_background_input(default false)`、`timebase`；只读 Surface 无 InputSink 时写操作显式 `Unsupported`（`surface_not_writable`），不静默丢失；坐标校验拒绝越界/非有限点（`point_out_of_bounds` / `point_not_finite` → `ERR_COORDINATE_OUT_OF_BOUNDS`）。 |
| 兼容性 | `maa-ipc/src/jsonrpc.rs/server.rs`、`schemas/`、`maa-task` 等 | JSON-RPC 方法名保持；`rpc.discover` 仅追加 `control.coop_grant/coop_revoke/coop_status` 与字段描述；旧 NodeTrace/schema 必选字段不变（新增字段均 `serde(default)`）；未改 OCR/视觉栈；固定 1280×720；AGPL 与非官方声明不变。 |

## 2. 新增错误码 / 字段

### 2.1 RPC `error.data.error_code`（顶层规范码，旧 `reason_code` 保留）

| 规范码 | 兼容旧 `reason_code`（示例） |
| --- | --- |
| `ERR_HUMAN_LEASE_ACTIVE` | `ERR_HUMAN_LEASE_ACTIVE`（人类 lease 下非人类直写） |
| `ERR_STALE_EPOCH` | `stale_or_missing_lease`、`stale_epoch`、`coop_grant_stale_epoch` |
| `ERR_LEASE_HELD` | `lease_held` |
| `ERR_KILL_SWITCH` | `kill_switch_engaged` |
| `ERR_DIRECT_INPUT_DISABLED` | `direct_input_disabled` |
| `ERR_WRITE_DENIED` | `write_denied` |
| `ERR_POLICY_DENY_HARD_REDLINE` | `ERR_POLICY_DENY_HARD_REDLINE` |
| `ERR_COOP_GRANT_INVALID` | `coop_grant_expired_or_missing`、`coop_grant_revoked` |
| `ERR_COOP_GRANT_DENIED` | `coop_grant_capability_denied`、`coop_grant_exhausted`、`coop_grant_grantee_mismatch`、`coop_grant_owner_required` |
| `ERR_COMMAND_ID_CONFLICT` | `command_id_conflict` |
| `ERR_STOP_BARRIER` | `stop_barrier` |
| `ERR_ACTION_OUTCOME_UNKNOWN` | `action_outcome_unknown` |
| `ERR_COORDINATE_OUT_OF_BOUNDS` | `point_out_of_bounds`、`point_not_finite` |
| `ERR_POLICY_VERSION_CHANGED` | `ERR_POLICY_VERSION_CHANGED` |

### 2.2 新增/扩展字段（全部向后兼容）

- `Frame` / `FrameInfo`：可选 `timebase`（默认 `monotonic`）、`media_pts_ns`、`frame_index`、`dpi_scale`、`health_flags`。
- `InputDispatchResult`：`{status, detail?}`；`SurfaceCapabilities`：`writable`、`supports_background_input`、`timebase`。
- `PolicyAudit`：可选 `actor_kind`、`lease_holder`、`epoch`、`policy_version`、`used_count`。
- `PolicyStatus`：`policy_version`；`PolicyDecision`：`used_count`。
- `CoopGrant`（`schemas/policy-status.schema.json` 内）：`grant_id/grantee/allowed_caps/max_actions/used_actions/remaining/ttl_seconds/created_at/expires_at/lease_epoch/revoked`。
- `ActionRecord` / `Stages`：可选 `dispatch_status`（`accepted`/`unknown` 等；旧 trace 无此字段可反序列化）。
- `input.tap` / `input.swipe` 结果：保留旧字段，新增 `reason_code`、`actor_kind`、`lease_holder`、`epoch`、`command_id`、`policy_rule_id`、`policy_version`、`used_count`、`remaining`、`coop_grant_id`。
- `control.status`：新增 `coop_grant`、`policy_version`、`write_executor`；`core.status`：新增 `write_executor`、`coop_grant`、`in_flight_unknown`；`task.stop`：新增 `in_flight_unknown`。
- 新 RPC 方法（追加到 `WRITES`/只读集合与 `rpc.discover`）：`control.coop_grant`（写，人类 GUI lease）、`control.coop_revoke`（无需 lease）、`control.coop_status`（只读）。

## 3. 修改文件树与 diff 摘要

```
apps/desktop/src-tauri/src/main.rs          GUI 代理白名单 + coop_revoke/coop_grant/coop_status 转发
apps/desktop/src/index.html                 authority 区新增协作授权按钮/状态
apps/desktop/src/main.js                    渲染 CoopGrant 状态并绑定授权/撤销
crates/maa-controller/src/adb.rs            ADB InputSink dispatch 返回 InputDispatchResult；Frame frame_index
crates/maa-controller/src/lib.rs            导出 Surface 增量类型
crates/maa-controller/src/surface.rs        InputDispatchResult/Status、SurfaceCapabilities 增量、只读 Surface、坐标校验、dispatch_* 方法
crates/maa-core/src/artifacts.rs            FrameInfo 可选字段落盘
crates/maa-core/src/control.rs              Admission 直写上下文/人类 lease 拒绝/CoopGrant 准入/撤销/clear 接线
crates/maa-core/src/coop.rs                 新增 CoopStore（TTL/单次/撤销/租约 epoch 绑定）
crates/maa-core/src/lib.rs                  DeviceWriteExecutor 接线、RecordingSurface 走 executor、admitted input、config 串行、run_barrier
crates/maa-core/src/policy.rs               policy_version、两阶段预算 reserve/commit/rollback、硬红线、审计字段
crates/maa-core/src/write.rs                新增 DeviceWriteExecutor（ledger/stop barrier/kill latch/Unknown/in_flight_unknown）
crates/maa-ipc/src/jsonrpc.rs               canonical_error_code 映射、error_code 提升
crates/maa-ipc/src/server.rs                WRITES/dispatch/lease ctx、coop RPC、审计字段、rpc.discover
crates/maa-task/src/lib.rs                  Click/Swipe 走 SurfaceRef::dispatch_*；Unknown 写 trace/failure
crates/maa-types/src/frame.rs               Frame/FrameInfo 可选字段（serde default）
crates/maa-types/src/policy.rs              CoopGrant、硬红线常量、PolicyAudit/PolicyDecision/PolicyStatus 增量
crates/maa-types/src/trace.rs               ActionRecord/Stages 可选 dispatch_status
schemas/*.schema.json                       由 xtask schemas 重生成（15 个；5 个文件有增量）
crates/maa-controller/tests/p0_surface.rs   新增 3 个 Surface 增量测试
crates/maa-ipc/tests/p0_write_consistency.rs 新增 7 个 P0 安全矩阵测试
docs/acceptance/p0-write-consistency.md    本验收记录
docs/adr/ADR-005-policy-diagnosis-automation.md  P0-SEC 补充
docs/adr/ADR-006-runtime-surface.md         Surface 最小兼容增量补充
docs/protocol.md / docs/mcp.md / docs/README.md  协议/工具/索引补充
docs/release/hash-manifest.json             xtask hash-manifest 重生成（22 文件）
```

`Cargo.lock`：未手工修改；`cargo build --workspace` / `cargo test --workspace --locked` 未改动锁版本（`git diff --stat` 确认无 Cargo.lock 变更）。

## 4. 离线验证（本机 Windows 11 / PowerShell）

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --workspace --all-targets -- -D warnings` | PASS |
| `cargo test --workspace --locked --no-fail-fast` | PASS（全部测试二进制 `test result: ok`；合计 170 passed；含新增 `p0_surface` 3 个、`p0_write_consistency` 7 个，0 failed） |
| `cargo run -q -p xtask -- schemas --check` | `schemas OK (15 files)` |
| `cargo run -q -p xtask -- validate-resource --resource vendor\MaaAssistantArknights\resource --variant CN` | PASS：`errors=0 warnings=285`；4076 节点 / 2918 模板；OCR 模型 `PP-OCRv6_small_det_infer` / `PP-OCRv6_small_rec_infer` 校验通过 |
| `cargo run -q -p xtask -- ocr-eval` | PASS：`total=95 matched=95 rate=1.0000 threshold=0.98 sha_errors=0` |
| `cargo run -q -p xtask -- startup-coverage --resource ... --variant CN --check` | PASS：`aliases=99 executable_nodes=74 inherited_bases=8 scanned_nodes=80 edges=736 unresolved=0 unclassified_fields=0` |
| `cargo run -q -p xtask -- m2-coverage --resource ... --variant CN --check` | PASS：6 tasks `unresolved=0 unclassified=0`（Fight/Recruit/Infrast/Mall/Mission/Award gaps=0） |
| `cargo run -q -p xtask -- hash-manifest --check` | PASS：`HASH_MANIFEST ok (22 files)` |
| GUI workspace（`apps/desktop/src-tauri`）：`cargo fmt -- --check`、`cargo check`、`cargo clippy -- -D warnings`、`cargo build` | PASS；重建 `maa-desktop.exe` |
| `node --check apps/desktop/src/main.js` | PASS |

新增离线测试覆盖（`crates/maa-ipc/tests/p0_write_consistency.rs`）：
1. 人类 GUI 持 lease 时 AI `control.acquire` 返回 `lease_held`，AI 直写立即 `ERR_HUMAN_LEASE_ACTIVE`，不排队、无点击；
2. CoopGrant 单次消费、同 `command_id` 重放缓存、不同 payload `ERR_COMMAND_ID_CONFLICT`、过期/撤销/takeover 清空、非法 TTL 拒绝；
3. 旧 epoch 重放 canonical `ERR_STALE_EPOCH`；
4. 硬红线 grant 拒绝、marker（`resource_kind=orundum`/`task_type=Recruit`）、空 capability、`task:consuming` authorize 拒绝；
5. executor barrier：越过 Dispatched 后 stop 标 Unknown、`in_flight_unknown` 计数、replay 不派发、conflict、stop_barrier Dropped、kill latch；
6. 20 并发请求 `max_budget=3`：仅 3 个 accepted、3 次 dispatch，其余 `budget_exhausted`；
7. StartUp 运行 trace.jsonl 与 trace.query 一致，action/stages `dispatch_status=accepted`。

`crates/maa-controller/tests/p0_surface.rs`：只读 Surface 写操作显式 `Unsupported`；越界/非有限点拒绝；旧 Frame JSON 与 `SurfaceCapabilities` 默认反序列化兼容。

## 5. Win11 真机回归（MuMu 12，`127.0.0.1:16384`，1280×720）

环境：真实 `maad`（`--resource vendor\MaaAssistantArknights\resource --state-dir artifacts\windows-p0\state --direct-input`，AI write key 由运行时随机生成，不落盘/不回传）+ Tauri/WebView2 `maa-desktop.exe`；MuMu 12 运行；`adb` 连接 `127.0.0.1:16384`。资源加载确认 `4076 节点 / 2918 模板`（GUI 状态栏与 resource 校验均确认）。

脚本：`artifacts\windows-p0\p0-phase.ps1`（gitignored，仅本地证据；日志/截图已脱敏扫描）。

| 真机检查 | 结果 |
| --- | --- |
| GUI 启动/接管/连接 | PASS：resource `4076/2918`；human GUI `epoch=1`，连接 `connected · 1280×720 · 127.0.0.1:16384` |
| 人类 GUI 持 lease 时 AI 直写被拒 | PASS：AI `control.acquire` → `lease_held`/`ERR_LEASE_HELD`；AI `input.tap`（非匹配 lease）→ `ERR_HUMAN_LEASE_ACTIVE`，`core.status.current_run=null`、`in_flight_unknown=0`，无队列残留 |
| GUI CoopGrant 控件 | PASS：GUI 按钮 `control.coop_grant` 创建 `ttl=300/max=1`；界面显示 `AI 协作授权：ai 剩余 1/1 次`；GUI 撤销按钮后 `control.coop_status=null` |
| CoopGrant 短 TTL + 安全空白区真实直写 1 次 | PASS：RPC `control.coop_grant {grantee:"ai", allowed_caps:["input:tap"], max_actions:1, ttl_seconds:30}`；在标题画面空白区 `(100,200)` 直写 1 次：`dispatch_status=accepted`、`verification=unknown`、`actor_kind=ai`、`lease_holder=gui`、`epoch=1`、`policy_rule_id` 命中 AI `input:tap` grant、`used_count=1`、`remaining.count=0`、`coop_grant_id` 命中；真实桌面鼠标位置 `1161,130` 前后完全一致；无消耗/不可逆界面点击 |
| 直写前后帧 | PASS：`observe.screenshot` 前后均 1280×720、非黑帧；前后截图 SHA-256 不同（标题画面环境粒子动画），目视均为同一登录标题画面，未出现退出确认/消耗界面；`dispatch_logs=1`（同 `command_id` 重放缓存未再次下发） |
| 幂等 / 冲突 / coop 消费后 | PASS：同 `command_id`+同 payload 重放返回缓存 accepted（不二次派发）；不同 payload → `ERR_COMMAND_ID_CONFLICT`；grant 消费后新 command → `ERR_COOP_GRANT_INVALID`；日志仅 1 条 accepted |
| 审计与策略撤销 | PASS：`policy.status` 审计含 `actor_kind=ai, lease_holder=gui, epoch=1, command_id=p0-coop-safe-tap-1, capability=input:tap, policy_rule_id, decision=allowed, used_count=1, policy_version=1`；撤销后 grant `revoked=true`、`policy_version 0→1→2` |
| 旧 epoch / 旧 lease | PASS：旧 epoch `task.append` → `reason_code=stale_or_missing_lease` / `error_code=ERR_STALE_EPOCH`；旧 `expected_epoch` `control.acquire` → `ERR_STALE_EPOCH` |
| 暂停/恢复/停止屏障 | PASS：StartUp 启动后 `paused`→`resumed`；`task.stop` 11 ms（≤2000 ms）回到 connected，`task.stop.in_flight_unknown=0`，trace status `stopped` |
| 关闭 GUI 继续任务 / 重开接租约 | PASS：运行中强杀 GUI，1.5 s 后 core 仍 `state=running`、`current_run` 同一 run，`owner=gui/epoch=1` 保留；重开 GUI 显示「已有 GUI 租约」/「接回 GUI 租约」，点击后 `owner=gui/epoch=1`；运行至 `completed`，123 条 trace |
| trace.jsonl 与 trace.query 一致 / 按 run 过滤 | PASS：磁盘 123 行 == query 123 行，逐行 `seq/node/attempt/run_id` 一致；`trace.runs` 含该 run，按 run 过滤无跨 run 串扰 |
| ADB 断线 / 重连 | PASS：断开 ADB 后运行 StartUp → `state=error`、`failure.category=adb_disconnected`、failure summary/suggested_action 存在，GUI 显示「失败结论：ADB 断开」；`adb connect` + GUI `btn-connect` 后 `state=connected`、`last_error=null`，human lease `gui/epoch=1` 保留 |
| kill switch | PASS：GUI 两击 kill switch，flag 186 ms / stop 189 ms；AI lease 撤销、AI run `stopped`、`owner=''`、`direct_input=false`、`ai_write_enabled=false`、活跃 Policy grant 0（含 `input:swipe` probe grant revoked）、`policy_version 3→4`；AI 再 acquire → `kill_switch_engaged`/`ERR_KILL_SWITCH`；GUI 显示 kill switch 触发、直写横幅隐藏 |
| kill switch 不影响人类 | PASS：human 接管（`epoch=3`）+ acquire + append/start StartUp 成功，可正常 stop；`kill_switch` 仍 true、`direct_input` 仍 false |
| 脱敏扫描 | PASS：`policy.status`、GUI UI 快照、daemon 日志、结果文本均不含随机 AI write key / human write_key；无 token/discovery/`daemon*.json` 写入或回传；`daemon.shutdown` 优雅退出，进程残留 0 |

### 5.1 截图与证据路径（`artifacts/windows-p0/`，gitignored）

- 关键截图：`p0-01-gui-direct-banner.png`（直写横幅）、`p0-02-gui-connected-human-lease.png`、`p0-03-gui-coop-granted.png`、`p0-04-gui-coop-revoked.png`、`p0-05-gui-coop-short-ttl.png`、`p0-06-before-safe-tap.png`、`p0-07-after-safe-tap.png`、`p0-12-gui-reopened-existing-lease.png`、`p0-13-gui-lease-reattached.png`、`p0-14-gui-run-completed.png`、`p0-21-gui-adb-failure.png`、`p0-22-gui-adb-reconnected.png`、`p0-30-gui-ai-running-before-kill.png`、`p0-31-gui-kill-switch-engaged.png`、`p0-32-gui-human-run-after-kill.png`。
- 结果/日志：`p0-results.txt`、`p0-coop-tap-result.json`、`p0-20-adb-failure-trace.json`、`p0-40-final-policy-status.json`、`p0-41-gui-ui.txt`、`p0-test.log`、`p0-clippy.log`、`xtask-*.log`。
- 说明：`artifacts/` 按仓库 `.gitignore` 不进入提交；所有真机证据仅本机留存，回传中不包含任何凭据、`daemon*.json`、`daemon.write.json`、discovery 或 write_key。

## 6. 未验证项 / 已知边界 / 风险

- **PC Window Surface PoC 未接入**：`feature/pc-surface-poc @ 9b7a545` 原样保留；本轮未安装/未使用虚拟 HID、IDD/虚拟显示器、Interception 驱动，未使用 SendInput，未进入 PC Provider 正式接入。
- **未做 VideoSurface / 视频逆向 / 多分辨率归一化 / 新任务**：固定 1280×720；`Fight/Recruit/Mall/Infrast`、肉鸽/Copilot/SSS 未实现；没有消耗性/不可逆界面点击。
- **`config.patch` 与 executor ledger 的字面差异**：见 §1 映射行；`config.patch` 走 admission（lease/epoch/command_id 缓存/Policy authorize）并由 `DeviceWriteExecutor::with_write_lock` 串行化，但不在 input ledger 内做两阶段 Policy reserve；优先级低于设备直写/任务动作，后续如要求所有写共享同一 ledger 可在不影响兼容的前提下统一。
- **真实设备 in-flight Unknown**：本轮离线 mock 测试覆盖了越过 Dispatched 后的 stop 屏障 → Unknown / `in_flight_unknown`；真机 `task.stop` 在决策边界 11 ms 完成（`in_flight_unknown=0`），未强行制造真机 in-flight Unknown 场景。
- **并发 20 请求预算防超支**：由 `p0_write_consistency` 的 executor 并发测试覆盖；真机脚本未并发压测。
- **平台范围**：真机只在 Win11 + MuMu 12 + `127.0.0.1:16384` 验证；未验证其他模拟器/设备/分辨率；不改 hosts/代理/凭据；不改 Cargo.lock 锁版本。
- **未验证项结论**：不伪造成功；若后续要正式接 PC Provider，需先完成登录后资源兼容与前台安全点击验证，并单独评审驱动/权限需求。

## 7. 回滚方式

- 本轮为 `e3e2a05` 之上的单独 commit（未 amend 已有提交、未修改 `feature/pc-surface-poc` 的 `9b7a545`）；可按提交 `git revert <commit>` 回滚，或从 `e3e2a05` 重新切分支。
- 无持久化数据格式迁移（新增字段均有默认值；旧 trace / NodeTrace / schema 仍可反序列化）；无新数据库/外部依赖/驱动安装；回滚后 ADB 默认 Provider 与现有 StartUp/Award/Policy/租约/幂等/kill switch/诊断/自动化行为回到基线。
- 回滚后建议重新运行 `cargo fmt/clippy/test`、`xtask schemas --check` 与本地真机回归脚本，确认 `artifacts/windows-p0/` 仅作为本地证据保留。

## 8. 结论与后续

P0 写一致性安全修复 + Runtime Surface 最小兼容增量已实现并通过离线全量测试与 Win11 真机回归；ADB 仍为默认 Provider，未触碰 PC PoC 分支。**建议在用户确认本验收后，再单独进入阶段 3（PC Window Surface 正式接入/资源兼容与安全点击验证）**，本轮不继续 PC PoC 接入。

## 9. 外部复核修复（`60e8b76` 之后补充 commit，2026-12-21）

外部只读复核 `60e8b76` 后，在 `feature/p0-write-consistency` 上补一个修复 commit（不 amend、不触碰 `feature/pc-surface-poc @ 9b7a545`、不改 OCR/视觉栈/JSON-RPC 方法名/`rpc.discover`/NodeTrace 必选字段/1280×720 基准）。

### 9.1 逐条核实与修法

| 项 | 核实结论 | 修法 |
| --- | --- | --- |
| P0-1 builtin 配额泄漏 | 属实：`commit()` builtin 分支只 `used += 1`，未递减 `builtin_reserved`，返回硬编码 `count: Some(0)` | `Reservation` 记录 `builtin_limit`；commit 递减并在 0 时移除 `builtin_reserved`，返回真实剩余 `limit - used`；新增“限额 4 连续 4 次 reserve→commit 成功、第 5 次拒绝”单测 |
| P0-2 ADB 失败一律 Dropped | 属实：`AdbInputSink::dispatch_*` 经 `from_legacy` 把超时/取消/写后中断都降为 `Dropped` | `AdbController::dispatch_tap/swipe` 直接返回结构化结果：启动前失败/明确未写出=`Dropped`，权限错误=`PermissionDenied`，启动后超时/取消/等待失败/写出中断=`Unknown`；`from_legacy`/`into_legacy_result` 保留 `Unknown/PermissionDenied/Unsupported`；补分类与预算保守 commit 测试 |
| P0-3 minitouch 写失败回退 | 属实：`session.tap/swipe` 任何错误都会清 session 并回退 `adb shell input` | 区分 `MinitouchWriteError::{BeforeWrite,AfterWrite}`：仅进程写出前退出允许回退；进入写入/flush 阶段失败直接 `Unknown` 且禁止回退。stdin 改为可注入 `Box<dyn Write + Send>`，补 BeforeWrite/AfterWrite 故障注入单测 |
| P0-4 commit 未持久化 / 并发 persist | 属实：grant commit 不落盘；tmp 文件固定为 `policy.json.tmp` 且无串行锁 | persistent grant commit 后落盘 `used_count/daily_used/used_cost_units/last_used_at`；新增 `persist_lock` 串行化“快照+唯一临时文件+原子 rename”、单调 `persist_revision`；补重启恢复和 20 线程并发 persist 测试 |
| P1-5 AutoDeny 优先级 | 属实：取 `matching.last()`，后添加的 AutoAllow 会覆盖 AutoDeny | 匹配集合中只要存在 AutoDeny（取最新一条）即优先拒绝；补单测 |
| P1-6 硬红线顺序 / used_count | 属实：硬红线在预算/条件之后；`used_count_hint` 对 grant 是 `used+reserved`，对 builtin 是剩余配额而非已用次数 | 硬红线判定提前到 grant/预算/条件之前；`used_count_hint` 返回真实已提交次数（grant=`used_count`，builtin=`builtin_usage[key]`）；`commit_detailed`/`rollback_detailed` 返回 `(真实 used_count, remaining)`，`WriteOutcome`/RPC 结果使用 commit 后真实值 |
| P1-7 测试盲区 | 属实：只读 `dispatch_swipe/dispatch_key`、`UnsupportedInputSink`、`f64::INFINITY`、CoopGrant 在 Dropped/Unknown 的消费时机缺测试 | 补齐：只读 Surface tap/swipe/key 均 `Unsupported(surface_not_writable)`；`UnsupportedInputSink` 单测；`INFINITY/NEG_INFINITY` 在 Surface 校验与 ADB dispatch 均 `Dropped(point_not_finite)`；CoopGrant 在 Dropped 不消费、在 Unknown 保守消费 |
| P1-8 五处复核 | 已核对：`input_tap_admitted/input_swipe_admitted` 均经 `admit_with_write`→surface dispatch→`DeviceWriteExecutor`，无旁路；`task_stop` 已返回 `in_flight_unknown`；`admit_with_write`/`kill_switch` 锁顺序无反转（admission→inner，executor 不在 admission 内反向获取）；automation tick 先落盘尝试日期并跳过 kill/closed/run/queue/外租约，不自动重试；`RecordingSurface`/`diagnosis.export` 已走脱敏 | 增强 `redact_text`/`redact_value` 覆盖 `write_key`/`lease_id` 片段并补测试；ADR-005 §8 明确“幂等重放只回读历史结果、不触达 InputSink”，保留现有检查顺序 |

关于 `used_count` 语义：`PolicyAudit`/reserve 记录动作前真实已提交次数（首次为 `0`），Accepted/Unknown commit 后 `WriteOutcome`/RPC 结果更新为提交后的真实值（首次为 `1`）；持久 grant 的 `policy.status.grants[].used_count` 同步为 `1`。本轮同步更新了本机真机脚本断言（`audit_used_count:0`、`outcome_used_count:1`），未放宽测试。

### 9.2 修改文件与 diff 摘要

```
crates/maa-core/src/policy.rs          builtin_reserved 释放/真实剩余；commit_detailed/rollback_detailed；
                                       persist_lock + persist_revision + 唯一 tmp + 原子 rename；grant commit 持久化；
                                       硬红线前置、AutoDeny 优先、used_count_hint 真实已用；新增 6 个单测
crates/maa-core/src/write.rs           commit/rollback 使用 detailed 返回值更新 outcome.used_count/remaining
crates/maa-controller/src/adb.rs       dispatch_tap/swipe 阶段化结果、minitouch BeforeWrite/AfterWrite、
                                       run_adb_raw、注入式 stdin + 4 个新单测
crates/maa-controller/src/surface.rs   只读 Surface 先拒写；from_legacy/into_legacy_result 保留 Unknown/PermissionDenied；
                                       新增 UnsupportedInputSink 单测
crates/maa-controller/src/lib.rs       MockController 测试用 fail_click_reason_code 注入
crates/maa-controller/tests/p0_surface.rs          swipe/key 拒写、INFINITY/NEG_INFINITY 校验断言
crates/maa-types/src/redact.rs         脱敏覆盖 write_key/lease_id 文本与 JSON 字段 + 测试
crates/maa-ipc/tests/p0_write_consistency.rs       Unknown 保守 commit、Dropped rollback、CoopGrant Dropped/Unknown 消费时机（7→10 项）
docs/adr/ADR-005-policy-diagnosis-automation.md   §8 幂等重放语义、§8.1 复核修复
docs/acceptance/p0-write-consistency.md           本节
```

新增字段/接口（无 RPC schema 破坏）：`PolicyStore::commit_detailed/rollback_detailed`；`policy.json` 追加可选 `persist_revision`（旧文件缺省 0 兼容）；`MinitouchWriteError` 内部枚举。未新增 RPC 方法名/错误码；`Cargo.lock` 无变更。

### 9.3 离线验证（本机 Windows 11 / PowerShell）

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --workspace --all-targets -- -D warnings` | PASS |
| `cargo test --workspace --locked --no-fail-fast` | PASS：47 个 test result 行全部 ok，合计 **184 passed / 0 failed**（policy 14、controller 24 + p0_surface 3、p0_write_consistency 10 等；新增 14 项） |
| `cargo run -q -p xtask -- schemas --check` | `schemas OK (15 files)` |
| `cargo run -q -p xtask -- hash-manifest --check` | `HASH_MANIFEST ok (22 files)` |
| `cargo run -q -p xtask -- validate-resource --resource vendor\MaaAssistantArknights\resource --variant CN` | PASS：`files=91 nodes=4076 templates=2918 errors=0 warnings=285` |
| `cargo run -q -p xtask -- ocr-eval` | PASS：`total=95 matched=95 rate=1.0000 sha_errors=0`（已还原生成的 `testdata/ocr_eval_report.json`） |
| `cargo run -q -p xtask -- startup-coverage ... --check` | PASS：`aliases=99 executable_nodes=74 scanned_nodes=80 edges=736 unresolved=0 unclassified_fields=0` |
| `cargo run -q -p xtask -- m2-coverage ... --check` | PASS：unresolved=0 unclassified=0（Fight/Recruit/Infrast/Mall/Mission/Award gaps=0） |
| GUI workspace：`cargo fmt -- --check` / `check` / `clippy -- -D warnings` / `build` | PASS（GUI 未改，仍重建并通过） |
| `node --check apps/desktop/src/main.js` | PASS |

### 9.4 Win11 + MuMu 真机回归（`127.0.0.1:16384`，1280×720，真实 `maad --direct-input` + GUI）

重建 `target\debug\maad.exe` 后重跑本地脱敏脚本 `artifacts\windows-p0\p0-phase.ps1`（gitignored），结果全 PASS（`artifacts/windows-p0/p0-results.txt`）：

- 资源 `4076 节点 / 2918 模板`；human GUI lease `epoch=1`，连接 `connected · 1280×720 · 127.0.0.1:16384`。
- 人类 GUI 持 lease：AI `control.acquire` → `lease_held/ERR_LEASE_HELD`；AI 直写 → `ERR_HUMAN_LEASE_ACTIVE`，不排队、`in_flight_unknown=0`。
- GUI CoopGrant 控件创建/撤销 PASS；RPC 短 TTL (`30s/max=1`) + 标题画面空白区 `(100,200)` 真实直写 1 次：`dispatch_status=accepted`、`verification=unknown`、`actor_kind=ai`、`lease_holder=gui`、`epoch=1`、`coop_grant_id` 命中、`used_count=1`、`remaining.count=0`；真实鼠标位置 `584,853` 前后一致（未移动）；无消耗性/不可逆点击。
- 前后帧均 `1280×720` 非黑帧（SHA-256 不同，标题画面动画）；`dispatch_logs=1`。
- 同 `command_id` 重放缓存 accepted；不同 payload `ERR_COMMAND_ID_CONFLICT`；grant 消费后新 command `ERR_COOP_GRANT_INVALID`。
- 审计 `actor_kind=ai lease_holder=gui epoch=1 command_id=p0-coop-safe-tap-1 capability=input:tap policy_rule_id 命中 decision=allowed audit_used_count=0 outcome_used_count=1`；撤销后 `policy_version 0→1→2`、grant `used_count=1`、`revoked=true`。
- 旧 epoch/旧 lease：`ERR_STALE_EPOCH`；暂停/恢复/停止屏障：`stop 15ms`、`in_flight_unknown=0`、trace `stopped`。
- 暂停运行中强杀 GUI → core 保持 running / owner=gui / epoch=1；重开 GUI 接回原租约，运行至 `completed`，`209` 条 trace，`trace.jsonl == trace.query`，按 run 过滤无串扰。
- ADB 断线 → `failure.category=adb_disconnected`，重连后 `state=connected, last_error=null`，人类租约保留。
- kill switch：GUI 两击后 `flag 161ms / stop 164ms`，AI 租约撤销、运行停止、`policy_version 3→4`、活跃 AI grant 0、AI 再 acquire `ERR_KILL_SWITCH`；human 接管 epoch3 后仍可运行/停止。
- 脱敏扫描：`policy.status`/GUI UI 快照/daemon 日志/results 均不含随机 AI key 与 human write_key；无 token/discovery/`daemon*.json` 写入或回传；`daemon.shutdown` 后残留进程 0。
- 截图/证据路径（`artifacts/windows-p0/`，gitignored，已覆盖为本次修复后证据）：`p0-01-gui-direct-banner.png`、`p0-02-gui-connected-human-lease.png`、`p0-03-gui-coop-granted.png`、`p0-04-gui-coop-revoked.png`、`p0-05-gui-coop-short-ttl.png`、`p0-06-before-safe-tap.png`、`p0-07-after-safe-tap.png`、`p0-10-gui-run-started.png`、`p0-12-gui-reopened-existing-lease.png`、`p0-13-gui-lease-reattached.png`、`p0-14-gui-run-completed.png`、`p0-21-gui-adb-failure.png`、`p0-22-gui-adb-reconnected.png`、`p0-30-gui-ai-running-before-kill.png`、`p0-31-gui-kill-switch-engaged.png`、`p0-32-gui-human-run-after-kill.png`；结果 `p0-results.txt`、`p0-coop-tap-result.json`、`p0-phase-fix.console.log`。

### 9.5 未验证项 / 风险 / 回滚

- ADB Timeout/Cancelled/PermissionDenied 与 minitouch 写失败未在真机强行制造（真机验证的是正常 accepted 路径与 ADB 断线/重连回归）；阶段映射与预算保守 commit 由离线分类/故障注入/Mock/executor 测试覆盖，不宣称真机实际触发过 Unknown。
- 未安装任何驱动、未改 hosts/代理/凭据、未动 `feature/pc-surface-poc @ 9b7a545`、未进入阶段 3；真机 `Stop 15ms` 未制造 in-flight Unknown；并发 20 请求预算防超支为离线测试覆盖。
- 回滚：本轮为 `60e8b76` 之上的单独 commit，可 `git revert <新 commit>` 回滚；`policy.json` 新增 `persist_revision` 对旧版本缺省兼容，无数据迁移；回滚后重跑 fmt/clippy/test 与 xtask check 即可回到 `60e8b76` 行为。
