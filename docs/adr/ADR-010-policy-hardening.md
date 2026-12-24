# ADR-010：Daily Tasks MVP Policy 最终防御加固（Mall / Fight per-run 唯一消耗动作）

- 状态：**已实现（离线跨层测试与工程门禁；真机未执行）**。
- 日期：2026-12-24。
- 适用分支：`fix/daily-mvp-policy-hardening`（起始提交 `32a14fb2db738d605029bfaf06ac3c7f43df088e`，即 `fix/daily-mvp-safety-closure` 审计基线）。
- 关联：ADR-008 §9/§11/§12、ADR-009、[`docs/acceptance/daily-safety-closure.md`](../acceptance/daily-safety-closure.md) §6。

## 1. 背景与威胁模型

上一轮安全闭环建立了 Policy 最终裁决、`GrantLeaseBinding`、lease/epoch、`command_id` 幂等、每局 `SanityInspect` checkpoint 与 `(grant_id, run_id)` run-scoped 预算去重。独立审计发现两个边界：

1. **Mall 同一 run 可重复购买导致账本低估**：`command_id` 去重和 `run_id` 消费去重彼此独立；同一 run 换不同 `command_id` 可能再次取得购买预留，而 commit 可能因 `run_id` 已存在而不再次累计消费，导致每日账本与实际购买金额不一致。
2. **Fight 同一 run 可再次 `phase=start`**：`(grant_id, run_id)` 只保证预算不重复扣，不天然禁止同一 run 再次开始一局；标准 `FightStart` 的 `FIGHT_MAX_RUNS=1` 是 Agent 约束，daemon Policy 不能依赖 Agent 永远只调用一次。

本轮假设 Agent 可能重复调用、并发调用、更改 `command_id`/`task_id`/`run_id` 复用、重放旧 `command_id`、在 daemon 重启后继续请求；只有可信 daemon 侧授权上下文与 Policy 持久状态可作为安全依据。Agent 传入的字段均视为不可信请求信息。

## 2. 决策

### 2.1 通用原则

- 在 daemon Policy 的最终设备写入边界强制 per-run 唯一消耗动作，不新增授权旁路，不改 RPC/schema 必选字段、OCR/视觉栈或任务范围。
- 可信去重身份为既有授权上下文中的 `grant_id` + `run_id`（Policy 内部 `RunBindingKey` / `run_lock_key`，持久化键为 `grant_id:run_id`）。不依赖 `task_id`、`command_id`、task sequence 或 Agent 本地计数。
- 现有 `command_id` 幂等规则保留；同 `command_id` 重放返回幂等终态，不重复扣费、不重复设备写。
- 只有能够明确证明前一次没有任何设备写入的失败路径才允许 rollback；预留、已提交、Unknown 或不确定状态在重启/状态损坏时一律 fail-closed，不自动释放。

### 2.2 Mall：每个购买 run 最多一次有效购买

`DailyLedger` 新增持久化状态（`policy.json` 顶层 `mall_run_states` 与 `mall_rolled_back_commands`）：

| 状态 | 含义 | 允许行为 |
| --- | --- | --- |
| `Available`（无记录） | 该 run 尚未购买 | 通过全部校验后原子创建一次 `Reserved` |
| `Reserved` | 有 pending 购买预留 | 同 `command_id` 幂等；同 run 换 `command_id`/`task_id` 拒绝（`mall_run_purchase_pending`）；设备写入未知/中断时保持占用 |
| `Committed` | 设备写入 Accepted 且已入账 | 同 `command_id` 返回终态；不同 `command_id` 拒绝（`mall_run_already_purchased`） |
| `UnknownCommitted` | 设备写入 Unknown，保守视为已购买并入账 | 同 `Committed`，且不自动重试 |
| `RolledBack` | 仅明确零写入失败后释放 | 释放 pending 与 run 占用，记录已回滚 `command_id` 永不重放；重试必须用新 `command_id` 并重新走完整详情验证与 Policy |

约束：

- 单次金额 `1..=50`、货币 `CreditPoint`、白名单普通材料；每日 `committed + pending + 本次 <= 100`（日界沿用 Policy 既有 UTC 口径）。
- 每次实际 Accepted/Unknown 购买都累计到 `mall_credit_spent`，不因 `run_id` 去重而漏记；不同 run 独立计费，即使同一 grant 也各自占用 run 状态但共享每日 100 预算。
- 金额/商品/货币/授权/lease/epoch/run 校验全部在创建 reservation 前完成；reservation 写入（pending + run `Reserved` + 持久化）在 Policy 锁内原子完成，失败则撤销内存变化。
- `PolicyStore::commit_detailed_outcome(ticket, unknown)` 按 `unknown` 将 `Reserved` 转为 `UnknownCommitted`/`Committed`，移除 pending 并累计消费；重复 commit 不能重复计费。
- `rollback_detailed` 仅在 run 状态为 `Reserved` 且 `command_id` 匹配时转为 `RolledBack`；已 `Committed`/`UnknownCommitted` 的消费永不释放。
- 同 run 两个不同 `command_id` 并发申请时，Policy 锁内只允许一个预留成功，另一个得到 `mall_run_purchase_pending` 且零设备写。
- `cost_units=0`、缺失/非法价格、未知货币/商品、超 50、超每日预算等全部 fail-closed。
- 新增 reason code：`mall_run_untrusted`、`mall_run_purchase_pending`、`mall_run_already_purchased`、`mall_command_id_duplicate`、`mall_state_untrusted`。

### 2.3 Fight：每个 grant + run 最多一次 `phase=start`

Policy 新增持久化 `fight_start_runs`（顶层 `policy.json`，按 `grant_id:run_id` 索引，保存状态与历史 `command_id` 列表，设有上限 `MAX_FIGHT_START_RUNS=512`）：

| 状态 | 含义 | 允许行为 |
| --- | --- | --- |
| `Available`（无记录） | 该 run 尚未真正 start | 合法 `phase=prepare` 任意多次；首次合法 `phase=start` 原子建 `Reserved` |
| `Reserved` | start 已预留，尚未得到写结果 | 同 `command_id` 按幂等；同 run 任意新 `command_id`/`task_id` 的 start 拒绝（`fight_run_already_started`）；prepare 仍允许 |
| `Committed` | start 设备写入 Accepted | 同命令幂等；该 run 永久禁止再次 start，扣本局 1 |
| `UnknownCommitted` | start 设备写入 Unknown | 同 `Committed`，消耗本局 1，停止后续局，不自动重试 |
| `RolledBack` | 仅明确零写入失败后释放 | 释放 start reservation；旧 checkpoint 保持已用，不可通过旧 `command_id` 重放或重录旧 checkpoint 重新激活；重试须新 `command_id` 且重新取得新 `SanityInspect` checkpoint |

边界与顺序：

- `phase=prepare` 在授权范围内允许（AutoAllow 路径），不扣 run 预算、不领取/占用 checkpoint、不创建 start 状态；不得因 prepare 导航阻止真正 start。
- `phase=start` 必须通过全部既有条件：grant 有效、AI holder/当前 lease/epoch 匹配、`plan_id`/`plan_hash`、`stage=1-7`、`sanity_cost=6`、`max_runs`/`count`、daemon checkpoint 未过期且绑定 plan/lease/epoch/run、`current >= sanity_floor + 6` 且等于开战前新鲜 OCR 读数、run 未开始过、预算足够。
- 去重身份仅基于 `grant_id + run_id`；同 run 换 `command_id`、`task_id`、两者都换或重新取得 checkpoint 都不能创建第二次真正 start。
- 同 `command_id` 重放由 `fight_command_id_duplicate`/幂等终态处理；已有 `Reserved`/`Committed`/`UnknownCommitted` 的 run 新命令拒绝 `fight_run_already_started`。
- 设备写入 Accepted 后 commit 扣本局 1；Unknown 保守 commit 扣 1 并停止后续局；Accepted 后游戏内放弃返还理智不恢复 start 槽、不退预算、不允许再次 start。
- 明确零写入失败 rollback 后旧 checkpoint 的 `claimed_by` 保留（继续视为已用），重录同一 checkpoint id 不会重新武装；重试必须重新 `SanityInspect` 获取新 checkpoint。
- `count=1` 第二 run 因预算耗尽拒绝；`count=N` 各 run 分别扣 1；revoke、epoch 改变、kill switch、人类 active lease 优先均立即拒绝且零点击。
- 新增 reason code：`fight_run_untrusted`、`fight_state_untrusted`、`fight_state_capacity_exhausted`、`fight_run_already_started`、`fight_command_id_duplicate`、`fight_checkpoint_reused`。

### 2.4 持久化与崩溃恢复

- 每次 reservation/commit/rollback 状态变更随 `policy.json` 原子持久化（既有写入临时文件+替换机制）；重启加载后原样恢复 `Reserved`/`Committed`/`UnknownCommitted`/`RolledBack`、每日账本与已用 checkpoint 绑定。
- 重启后：Mall `Reserved` 仍有 pending 占用且不视为可安全重试；Mall `Committed`/`UnknownCommitted` 不消失且不可重复消费；Fight `Reserved`/`Committed`/`UnknownCommitted` 均不允许同 run 再次 start；同 `command_id` 不重新执行；已 revoke grant 不恢复有效；过期 checkpoint 不恢复有效。
- `policy.json` 存在但元数据读取/JSON 解析/`daily_ledger` 解码失败时设置 untrusted 标志（`daily_ledger_untrusted` / `fight_start_state_untrusted`），Mall 返回 `mall_state_untrusted`、AI fight start 返回 `fight_state_untrusted`，不当作全新空账本；任何不确定状态 fail-closed。

## 3. 跨层测试

新增 `crates/maa-core/src/policy_hardening_tests.rs`（18 tests），使用真实 `RecordingSurface::execute_input` → `PolicyRequest` → `PolicyStore` 预留/提交/回滚 → `DeviceWriteExecutor` + `MockController`，断言真实设备点击次数、Policy 审计 reason、账本快照、run/start 状态与 `used_count`；不直接构造伪造 `PolicyRequest`。任务→Core 正向链路由既有 `crates/maa-ipc/tests/{mall_slice,fight_safety_closure}.rs` 覆盖；本轮重复/并发/重启场景在 Core 的 `RecordingSurface` 边界复用与任务相同的写入 proof 类型（`WriteAuthorization::MallCreditPurchase` / `FightStart`）强制验证。

Mall（9）：同 run 同 `command_id` 幂等且零额外写；同 run 换 `command_id`/`task_id` 第二次拒绝；AI run-scoped 第二次购买拒绝；同 run 两个并发不同 `command_id` 只有一个预留/一次点击；不同 run 同 grant 独立且并发不超每日 100；rollback 后仅新 `command_id` 可重试且旧命令不可重放；Unknown 保守锁定并拒绝第二命令；daemon 重启保持 `Reserved`/pending/`Committed` 消费；`cost_units=0` fail-closed 零写。

Fight（8 + 1 共享持久化）：prepare 允许且不占 start 槽；同 run 第二次 start 换 `command_id`/`task_id`/新 checkpoint 均零点击拒绝；Unknown 永久锁定且不自动重试；rollback 需新 checkpoint 且新命令可重试；不同 run 独立、`count=1` 第二 run 拒绝、`count=N` 各扣 1 与重放拒绝；revoke/epoch/kill switch/人类 active lease 零点击拒绝；重启保持 `Reserved`/`Committed`/`UnknownCommitted` 锁定；`policy.json` 损坏时 Mall/Fight reserve fail-closed 无 ticket。

适配既有测试：`crates/maa-ipc/tests/ai_consuming_grant.rs` 与 `policy.rs` 单测中同 run 换 `task_id` 的旧“只扣 1、继续允许”断言更新为“第二次 `phase=start` 拒绝、`used_count` 不增、`phase=prepare` 仍允许”。

## 4. 后果与未变边界

- 正向：daemon Policy 在重复、并发、不同 `command_id`/`task_id`、重启与 Unknown 下都能准确判定某次消耗动作是否已发生及该 run 是否允许继续；Mall 不会同 run 重复消费，Fight 不会同 run 重复开战，且拒绝路径真实设备写入为零。
- 代价：Mall 同一 run 不能在失败后无新 `command_id` 重试；Fight rollback 后需重新执行 `SanityInspect` 取得新 checkpoint（符合“每局独立 checkpoint”安全语义）；`fight_start_runs` 上限 512 后新 run fail-closed 需重启清理/后续维护（本轮不新增清理接口，避免扩大范围）。
- 未变：默认 `--allow-ai-consuming=false` / `--allow-ai-multi-run=false`、`GrantLeaseBinding`、lease/epoch、stop barrier、kill switch、人类 active lease 优先、未知界面 fail-closed、Mall 100/50、Fight 1-7/6/floor、每局独立 run 与 checkpoint、冻结 JSON-RPC/schema、OCR/视觉栈与 1280×720 基准。
- 真机边界：本轮**未执行真机**，未安装驱动、修改系统、伪造 ADB、创建真实消耗 grant 或执行 Mall 购买/RecruitStart/MailClaim/FightStart；Recruit 真实游戏 9h OCR 样本仍待验证，Daily Tasks 端到端仍待验证；所有离线测试不得写成真机通过。待下一轮独立审计。