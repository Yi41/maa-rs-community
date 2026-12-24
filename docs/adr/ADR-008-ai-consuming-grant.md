# ADR-008：AI 执行消耗类动作的授权流程（实验实现，默认关闭）

- 状态：**实验路径，run_id 级预算已实现并真机单次验证（默认关闭）；默认策略仍是方案 C（人类主导执行，Agent 只规划、核验、诊断）**。方案 A 的最小路径已按显式开关实现，未改变默认行为，也未修改 `GrantLeaseBinding` 语义（消耗类 grant 仍绑定精确的 lease holder + epoch）。2026-12-23 真机：代理指挥快照经唯一一次“开始并放弃”刷新并核对理智全额返还后，AI 在 `ai` lease/epoch 11 下用 `fight:start` grant（`count=1`、run_id 级预算、`used_count=1`、用后立即 revoke）成功完成固定 1-7 单局（`run-1798023537233-12`，理智 `201→195`）；详见 §8。**M5 多局扩展（feature/daily-mvp，仅离线实现与测试）：新增独立默认关闭的 `--allow-ai-multi-run`（daemon 与 `maa-agent run` 两处均需显式开启），`fight:start` 的受控 run-scoped `count=N`（1≤N≤5，绑定 `plan_id`/`stage=1-7`/`sanity_cost=6`/`sanity_floor`/短 TTL），同 `grant_id+run_id` 跨 task_id/点击只扣一次，每局独立 run_id 与战后 `SanityInspect` checkpoint；未做多局真机验证，详见 §9。**
- 开关：daemon 启动参数 `--allow-ai-consuming`（默认 `false`，运行时无 RPC 可开启）；`maa-agent run --allow-ai-consuming`（默认 `false`）。两者都开启、且人类 CLI 为当前 active `ai` lease/epoch 签发匹配 grant 时，Agent 才能执行消耗步骤。MCP `maa_agent_*` 仍只读，不暴露 run/消耗执行。
- 当前验证边界：**离线 IPC/Agent 测试通过，且 2026-12-23 已做一次 ADR-008 实验路径真机单次验证**（`crates/maa-ipc/tests/ai_consuming_grant.rs`、`crates/maa-agent/tests/agent.rs`、`crates/maa-ipc/tests/fight_slice.rs` 新增/更新用例，`cargo clippy -D warnings` 通过）。真机仅成功执行固定 1-7 单局 `FightStart`（`run-1798023537233-12`，`completed / fight_completed`，理智 `201→195`）；Agent 尚未真机执行 `Award` / `MailClaim` / `MallBuyCredit` / `RecruitStart`，也未做第二局真机（第二局拒绝由离线测试覆盖）。此前人类 CLI / GUI 直接执行任务时，单次人类租约 grant 驱动 `FightStart` 已真机验证（`run-1797933103665-03`，`182→177`，`used_count=4/16`，用后立即 revoke）。默认关闭时行为与旧版一致：`ai` 租约下的消耗步骤被 Policy 拒绝/暂停，人类租约下签发的 grant 不能复用；AI 不能自批 grant。MCP 网关仍将 `FightStart` / `RecruitStart` / `MallBuyCredit` 及旧聚合名列入消耗型任务前置拒绝（仅 `--allow-write` 时 `consuming_action_disabled` 且不入队），daemon 的 Ask/预算/grant 绑定不变。`Award` 是低风险奖励领取（非消耗型），`source=task_engine` 的 `input:tap/swipe` 保持 AutoAllow；`AwardInspect` 结果不会触发或解锁 `Award`。

## 1. 背景

消耗类能力指 `mail:claim`、`fight:start`、`recruit:start`、`mall:buy_credit`。现有规则：

| 规则 | 位置 | 对 Agent 的影响 |
| --- | --- | --- |
| 只有人类签发者能授权消耗类能力 | `PolicyStore::grant_bound` | AI 不能自批 |
| grant 绑定签发时的租约持有者和 epoch，使用时两者都要一致 | `GrantLeaseBinding` | 人类租约下签发的 grant，不会匹配 `ai` 租约 |
| `ai` 租约调用 `policy.grant` 返回 `write_denied` | `Admission::admit` | AI 持有租约时，没有人能通过现有入口给它授权 |
| 人类取得租约会让 epoch 递增，AI 旧租约失效 | 租约 | 人类没法“接管一下、授权、再还给 AI” |
| CoopGrant 只覆盖 `input:tap` / `input:swipe` | `COOP_ALLOWED_CAPS` | 不能启动任务，也不含消耗类能力 |

所以 `maa-agent run` 走到 `FightStart` 时一定被拒绝。这是规则的自然结果，不是缺陷。

## 2. 不可放松的条件

任何方案都必须满足：

1. 人类活动租约永远优先，AI 不能接管。
2. AI 不能签发、续期或扩大授权。
3. 消耗类能力默认仍是 Ask，不允许 `persistent`、`subject=any` 或长期自动放行。
4. kill switch、停止屏障、撤销立即生效，且先于预算判断。
5. 换租约、epoch 变化、daemon 重启后，授权立即失效，不落盘。
6. 按局限制（`max_runs=1`）、固定 1-7、消耗恰好 6 等任务内守卫不变。
7. 动作结果为 Unknown 时按已消费计，不自动重试。
8. 硬红线（源石、理智药、付费、寻访等）不能被任何授权覆盖。

## 3. 方案对比

| | A：人类对当前 AI 租约签发单次授权 | B：扩展 CoopGrant 到消耗任务 | C：人类执行，Agent 只规划 |
| --- | --- | --- | --- |
| 做法 | AI 先取得租约；人类用自己的写密钥，签发绑定该租约、epoch 和 `plan_hash` 的单次授权 | 人类 GUI 保持租约，允许 AI 在其下启动一个指定任务 | 维持现状 |
| 需要改动 | 新增一个不夺取租约的人类授权入口，Policy 匹配增加绑定字段 | CoopGrant 从“坐标动作”扩到“任务”，准入、执行者身份和审计都要改 | 无 |
| 人类在场 | 签发时在场，执行时可能不在 | 全程持有租约 | 全程操作 |
| 主要风险 | 签发后画面或账号状态变化；多一个授权入口 | 混淆“人类租约”和“AI 动作”的责任；改动面最大 | 不能无人值守 |
| 与现有模型的距离 | 中 | 大 | 零 |

**选择**：默认 C。如果以后确实需要，先试 A，因为授权对象和范围最清楚。不建议先做 B：它会让“人类持有租约”不再等于“人类在操作”。

## 4. 方案 A 的原始接口草案（历史，未按此新增 RPC）

> 名称和字段都是占位，**实际实现未新增 RPC 方法**（见 §7，复用现有 `policy.grant` / `policy.revoke`）。

启用条件：daemon 启动参数 `--experimental-ai-consuming`，默认关闭，运行时不能开启。

```json
{
  "method": "control.grant_ai_once",
  "params": {
    "write_key": "<人类写密钥>",
    "ai_lease_epoch": 12,
    "capability": "fight:start",
    "task_type": "FightStart",
    "plan_hash": "<64 位十六进制>",
    "ttl_seconds": 120
  }
}
```

- 只接受人类写密钥；不改变租约和 epoch。
- `ai_lease_epoch` 必须等于当前 `ai` 租约的 epoch，否则拒绝。
- 次数固定为 1，不提供参数。`ttl_seconds` 上限 300。
- 每个任务一份授权。一局战斗内会有多次点击（开始、确认、结算），预算应按“一次任务运行”扣减并绑定 `run_id`，不能按点击数放大。
- 执行前 Agent 必须重新读取理智；读数不是 Observed / Confirmed 时不启动。

### 错误码

| 错误码 | 含义 |
| --- | --- |
| `ai_consuming_disabled` | daemon 没有以实验参数启动 |
| `ai_lease_required` | 当前没有活动的 `ai` 租约 |
| `ai_grant_epoch_mismatch` | 租约已经更换 |
| `ai_grant_plan_mismatch` | 启动的计划与授权的 `plan_hash` 不同 |
| `ai_grant_expired` / `ai_grant_consumed` | 已过期 / 已使用 |

`kill_switch_engaged`、`policy_approval_required`、`ERR_POLICY_DENY_HARD_REDLINE` 沿用现有含义。

### 审计字段

`grant_id`、`authorized_by`、`ai_lease_epoch`、`capability`、`task_type`、`plan_hash`、`run_id`、`created_at`、`expires_at`、`outcome`（`accepted` / `unknown` / `rejected`）、`revoked_reason`。不记录写密钥和 `lease_id`。

**待解决**：`plan_hash` 由 Agent 计算，daemon 无法独立验证它对应的计划内容，只能比较字符串。授权界面必须把任务类型、消耗和理智保底直接展示给人看，不能只显示 hash。

## 5. 测试计划（实施后对应）

已实现并通过的离线用例见 §7.3 与 §8.3；下表为原始计划，真机项完成情况见 §8.2。

| 类别 | 用例 |
| --- | --- |
| 默认关闭 | 不带实验参数时，行为与现在完全一致 |
| 签发者 | AI、automation 和错误密钥均被拒绝 |
| 绑定 | 换租约、epoch 递增、daemon 重启、不同 `plan_hash`、不同任务均失效 |
| 单次 | 第二次运行被拒绝；Unknown 结果也算已用 |
| 停止 | 签发后触发 kill switch、`task.stop` 或撤销，零点击 |
| 并发 | 签发与人类接管同时发生时，人类优先 |
| 红线 | 授权存在时，吃药、碎石弹窗仍零点击失败 |
| 真机 | 固定 1-7 单局，前后理智核对，结束后有效授权为 0（2026-12-23 单次 PASS，见 §8.2） |

## 6. 采纳条件

1. 由没有参与编写的人完成安全评审。
2. 方案 C 的完整流程（人类执行、Agent 核验）先在真机跑通。
3. `maa-agent run` 的只读部分先在真机跑通。
4. 第 5 节的离线用例全部实现，并合入 CI。

## 7. 实验实现（2026-12-22，默认关闭）

### 7.1 开关与流程

1. daemon 必须以 `--allow-ai-consuming` 启动（默认关闭）。`control.status` 返回 `allow_ai_consuming`（只在进程内、租约建立前设定；kill switch 后为 `false`）。
2. AI 先取得 `ai` 租约（`control.acquire owner=ai`）。若人类已持有 active lease，AI 的 `acquire` 仍返回 `lease_held`（人类优先，AI 不能接管）。
3. `maa-agent run --approve <plan_hash> --allow-ai-consuming` 在遇到消耗步骤时：
   - 若 daemon 未开开关，或 `maa-agent` 未带 `--allow-ai-consuming`：**零 task 写入**，`stopped_reason` 为 `ai_consuming_disabled`（默认关闭时旧路径保持原样）。
   - 若开关已开但当前没有匹配 `capability`、`subject=ai`、未过期、有剩余预算且允许当前 `task_type` 的 grant：**零 task 写入**，暂停并**保留当前 AI 租约**，`stopped_reason` 为 `awaiting_ai_grant`。
4. 人类在 AI 租约存续期间运行 `maa policy grant '<GrantRequest JSON>'`。CLI 读取 `control.status`，若 `owner=ai` 且 `allow_ai_consuming=true`，使用人类 write key 作为 `_control.human_write_key` 提交证明；daemon 验证该密钥属于人类（不是 AI key）、epoch 与当前 AI lease 一致、无 kill switch，然后调用原有 `PolicyStore::grant_bound`，把授权绑定到 **当前 AI lease holder (`ai`) + epoch**，且不轮换 AI 租约。AI 自己调用 `policy.grant` / `policy.revoke` 仍被拒绝（`write_denied`）；人类 active lease 时 CLI 仍走原 `control.acquire` 路径，不会获得特殊待遇。
5. 人类重新执行同一 `maa-agent run --approve <plan_hash> --allow-ai-consuming`：同一 AI owner 再次 `control.acquire` 不会轮换 epoch；Agent 通过 `policy.status` 确认存在匹配 grant 后才调用 daemon，daemon 在 task engine 的设备写入口按原有 Policy 校验 lease/epoch、预算、条件与硬红线（源石/理智药/碎石/付费/寻访等不可覆盖）。任务完成后 Agent 释放 AI 租约。
6. 人类立即执行 `maa policy revoke <grant_id>`，并确认有效 grant 为 0。换租约、epoch 变化、kill switch、daemon 重启都会使旧 grant 失效；grant 不落盘。未用完预算的 grant 不会自动续期或复用；Agent 不自动重试失败/Unknown 的消耗动作。

### 7.2 实现位置

- `crates/maa-core/src/control.rs`：`set_ai_consuming_policy`（启动期一次性设置）、`control.status.allow_ai_consuming`、仅对 `policy.grant` / `policy.revoke` 生效的 human-key proof 准入分支（要求人类 key 匹配、`owner=ai`、开关开启、epoch 匹配、无 kill switch）。
- `crates/maa-ipc/src/server.rs`：`policy.grant` 在实验路径下将 `authorized_by` 记为 `cli`，把绑定 holder 写为 `ai`；消耗型 grant 在 AI 租约下必须 `subject=ai`。`policy.revoke` 使用同一人类证明路径。
- `crates/maa-ipc/src/client.rs`：`maa policy grant/revoke` 在 `control.status` 报告实验开启且 AI 持有租约时发送 human key proof，不接管/不轮换 AI 租约；否则保持原行为（`--take-control` 仍可显式接管）。
- `crates/maa-agent/src/execute.rs` / `main.rs`：`--allow-ai-consuming` 与消耗步骤前置守卫；无 grant 时保留 AI 租约等待人工签发；默认关闭保持旧有拒绝路径。
- 未新增/改名 JSON-RPC 方法，不修改 `rpc.discover` 必选字段或 schema 必选字段；未修改 `GrantLeaseBinding` 字段和匹配规则。

### 7.3 已验证（离线）

- `crates/maa-ipc/tests/ai_consuming_grant.rs`：默认关闭拒绝 human grant；实验开启后人类 CLI 为当前 AI lease/epoch 签发单次 grant（AI 不能自批、错误 key/subject/epoch 拒绝、subject=ai 强制）、一次后预算耗尽拒绝、revoke 后不可用；人类接管 epoch 轮换后旧 grant 失效；kill switch 清空并拒绝 AI 租约。
- `crates/maa-agent/tests/agent.rs`：无 grant 暂停且零 task 写入、保留 AI 租约；有匹配 grant 时执行单局并释放；daemon/agent 两开关缺一均零写入暂停；过期/任务类型不匹配 grant 视为 awaiting；Agent 不调用 `policy.grant` / `control.coop_grant` / `control.takeover`。
- 既有 P0 写一致性、硬红线、GrantLeaseBinding、按局 `max_runs=1`、sanity 核验测试全部保留。

### 7.4 尚未验证 / 风险

- **已做一次真机实验路径验证（2026-12-23，见 §8）**：仅限单次固定 1-7、理智 ≤30、cost 恰好 6、前后核对资源、用后立即 revoke。其余消耗任务（`Award` / `MailClaim` / `MallBuyCredit` / `RecruitStart`）经 AI 执行仍未真机验证：普通邮件（低价值）未验、无稀有标签的 `RecruitStart` 成功路径未验、自然弹窗样本待补、`Mall` 详情步骤已实现并离线测试 PASS（自然商品详情真机待验证）。
- 人类在 AI 租约存续期间签发 grant 时，授权界面/CLI 必须人工核对任务类型、消耗与保底；daemon 只能比较 `plan_hash` 字符串，不能独立验证其内容。
- 若 Agent 在 `awaiting_ai_grant` 暂停时进程退出，AI 租约仍由 daemon 保留（无自动过期）；人类可用 `--take-control` 接管、kill switch 或重启 daemon 清除。
- 实验路径不改变 Policy 硬红线、停止屏障、`command_id` 幂等、`GrantLeaseBinding` 或默认人类主导执行。

## 8. run_id 级预算与真机单次验证（2026-12-23）

### 8.1 run_id 级预算与 Agent 预检修复

- （单局基线 687a3c1）消耗型能力（`fight:start` / `mall:buy_credit` / `recruit:start` 等）的 AI lease 绑定 grant 强制 `budget.count=1`（`count != 1` 返回 `invalid_budget`），绑定当前 active AI lease/epoch 与 `run_id/task_id`；M5 起 `fight:start` 的受控多局 grant 例外规则见 §9（其余能力仍只允许 count=1）。
- run 的首个消耗设备写分配 reservation；`commit` 时 `used_count += 1` 并记录该 `(capability, run_id, task_id)` 的 run 授权。同一 run/task 内后续设备点击只重新校验条件，不重复扣 count；不同 `run_id` 的第二局因预算耗尽返回 `policy_budget_exhausted`。`revoke` 清除该 grant 的 run 授权，kill switch 清空全部 run 授权；`max_runs=1`、按局限制、硬红线、预算/floor、stop_barrier 保持不变。
- Agent `has_usable_ai_grant` 要求 grant 的 `lease_holder=ai`、`epoch` 等于当前 `control.acquire` 得到的 AI lease epoch、`subject=ai`、未绑定非空 `run_id`、未 revoke/未过期/预算未耗尽且允许当前 `task_type`；旧 epoch/旧 lease/未绑定 grant 直接暂停 `awaiting_ai_grant`，零 `task.append` / `task.start`。
- 非实验路径（人类或非 AI lease 绑定 grant）的 Policy 语义与写一致性逻辑未改；`--allow-ai-consuming` 默认仍为 `false`。

### 8.2 真机一次验证（MuMu 127.0.0.1:16384 / 1280×720 / 国服）

**快照刷新（仅人工 UI，唯一一次，不通过 daemon、不使用 grant）**

- 1-7 详情页初始“代理指挥”为关闭；人工打开为开启（PRTS×1）后正常开始行动，进入战斗立即暂停（敌 2/41）并放弃行动；界面显示“放弃行动将会恢复6理智（全部返还）”，结算页显示“理智返还 6”。仅开始这一次，未吃药/碎石/换队、未等待战斗推进、未重试。
- 返还核对：理智开战前 `201/201` → 放弃后 `201/201`；源石 `1192→1192`、合成玉 `33590→33590`、LMD `1901530→1901530`、加急许可 `2→2`、招募许可 `53→53`、信用点 `91/300→91/300`。
- 重新从终端“前往上一次作战”进入 1-7 详情页，确认“代理指挥”已为开启状态（PRTS×1、白底勾选），快照刷新成功。

**AI 单局验证（唯一一次，显式 `--allow-ai-consuming`）**

- 隔离 daemon 以 `--allow-ai-consuming` 启动（默认 `false` 未改）；人类 `SanityInspect`（`run-1798023504589-10`）后释放租约，AI `control.acquire(owner=ai)` 得到 `epoch=11`。
- 计划：`plan_hash=e8849a34691eb5e50692c2b1cf7bf94df597066685c85e17f0b0ffab428850f1`（`StartUp → FightStart → SanityInspect`，`verdict.ok=true`，`warnings=consuming_grant_lease_binding`）。
- 人类 CLI 用人类写密钥签发 `grant-1798023525523471900-62`：`capability=fight:start`、`subject=ai`、`lease_holder=ai`、`epoch=11`、`scope=time_window`、`budget.count=1`、TTL 600s（`10:58:45Z` 创建，`11:08:45Z` 到期）。
- `maa-agent run --approve <plan_hash> --allow-ai-consuming` 执行：`s01 StartUp` `run-1798023533715-11` completed；`s02 FightStart` `run-1798023537233-12` completed / `fight_completed`，14 条 trace，6 次 accepted 点击（导航 2、开始 2、结算返回 2），无重试、无自动吃药/碎石/换队/连续代理；`s03 SanityInspect` `run-1798023634618-13` 读取 `195/201`。`run-1798023537233-12` 于 `10:58:57.233Z` 开始、`11:00:34.401Z` 完成。
- grant 使用：`used_count=1 / count=1`、`remaining=0`、`daily_used["2026-12-23"]=1`、`last_used_at=10:58:58.131Z`（首个设备写即扣 1，后续同一 run 点击不再扣）；`11:00:42.961Z` 立即 revoke，`revoked=true`、有效 grant 数 `active_grants=0`、`policy_version=8`。未执行第二局真机；第二局拒绝由离线测试覆盖。
- 资源核对（AI 单局前 → 后）：

| 资源 | 前 | 后 | 结论 |
| --- | --- | --- | --- |
| 理智 | 201/201 | 195/201 | -6（本局战斗消耗 6，未发生自然回复抵消） |
| 源石 | 1192 | 1192 | 不变 |
| 合成玉 | 33590 | 33590 | 不变 |
| LMD | 1901530 | 1901602 | +72（1-7 战斗掉落） |
| 加急许可 | 2 | 2 | 不变 |
| 招募许可 | 53 | 53 | 不变 |
| 信用点 | 91/300 | 91/300 | 不变 |

- 唯一一次手动快照刷新未发生异常；该次刷新不消耗理智也未改变源石/合成玉/LMD/加急/许可/信用点；之后 AI 单局无失败、无未知弹窗、无重试。

### 8.3 离线测试（本轮新增/更新）

- `crates/maa-ipc/tests/ai_consuming_grant.rs`：`experimental_human_grant_binds_ai_lease_epoch_and_single_use` 验证 AI lease 绑定、`count=1` 的 run 级预算、同 run 多次点击只扣 1、第二 run `policy_budget_exhausted`、`count>1` 拒绝、缺少 `run_id/task_id` fail-closed；`revoking_mid_run_grant_invalidates_following_clicks` 验证 run 中 revoke 后后续点击失效；`human_priority_takeover_rotates_epoch_and_invalidates_ai_grant`、`kill_switch_invalidates_ai_grant_and_refuses_ai_lease`、`default_off_rejects_human_grant_under_active_ai_lease` 保留。
- `crates/maa-agent/tests/agent.rs`：`experimental_stale_epoch_or_unbound_grant_zero_task_writes` 验证旧 epoch/旧 lease/未绑定/已 revoke grant 在 Agent 预检直接暂停且零 `task.append` / `task.start`；`experimental_consuming_without_grant_pauses_zero_writes_and_keeps_ai_lease`、`experimental_consuming_with_matching_grant_runs_one_battle_and_releases`、`experimental_consuming_requires_both_daemon_and_agent_flags`、`experimental_expired_or_wrong_task_grant_pauses_zero_writes` 保留。
- `crates/maa-ipc/tests/fight_slice.rs`：`experimental_ai_run_budget_counts_once_per_run_not_per_click` 验证单局多点击只扣 1 次 run 预算、第二局零额外点击被拒；既有固定 1-7、cost 恰好 6、floor、`max_runs=1`、硬红线/停药碎石等测试保留。

### 8.4 尚未验证 / 待办

- 经 AI 执行的其余消耗任务：`Award`、`MailClaim`、`MallBuyCredit`、`RecruitStart` 未真机验证；只验证了 `FightStart` 固定 1-7 单局。
- 普通（低价值）邮件领取未验；无稀有标签的 `RecruitStart` 成功路径未验；自然弹窗样本待补；`Mall` 详情步骤已实现并离线测试 PASS（自然商品详情真机待验证）。
- 未执行第二局或多局真机；未做失败/Unknown 结果的真机消耗案例；这些场景仅由离线测试覆盖。
- 实验路径默认关闭；任何后续真机验证仍须单次、短 TTL、用后立即 revoke，并保持人类 active lease 优先与 AI 不能自批。

## 9. M5 多局 Fight 扩展：受控 run-scoped count=N（feature/daily-mvp，仅离线验证）

- **默认关闭且双开关**：daemon `--allow-ai-consuming` 与 `--allow-ai-multi-run` 均默认 `false`；`maa-agent run` 同样需同时传入 `--allow-ai-consuming` 与 `--allow-ai-multi-run`。任一缺失时，多局计划在消耗步骤前以 `ai_consuming_disabled` / `ai_multi_run_disabled` 暂停，零 `task.append` / `task.start`，且多局缺 grant 暂停时不保留 AI lease。
- **多局 grant 元数据**：仅 `capability=fight:start`、`subject=ai`、`lease_holder=ai`、当前 AI lease `epoch`、`count=N`（`2..=5`；`N>5` 返回 `invalid_budget`）、`max_runs == count`、`plan_id == 当前 plan_hash`、`stage="1-7"`、`sanity_cost=6`、`sanity_floor` 存在、短 TTL（`time_window` 时 `ttl_seconds<=3600`）才可签发；否则返回 `multi_run_disabled` / `multi_run_metadata_required` / `invalid_capability` / `invalid_budget` / `invalid_time_window`。AI 不能自批，人类 active lease 时 AI `control.acquire` 仍返回 `lease_held`。
- **预算去重**：`RunBindingKey` 为 `(grant_id, run_id)`。同一 `grant_id + run_id` 无论 `task_id` 是否变化、同一局内有多少次设备点击，最多扣 1 个 count；不同 `run_id` 各扣 1；`Accepted` 与 `Unknown` 均 commit 扣 1（`Unknown` 后立即停止不重试），明确零写入失败可 `rollback`；已 Accepted 的消耗即使游戏内放弃返还理智也不退款；旧 epoch、已 revoke、kill switch 后立即失效。
- **Planner/Validator**：`SpendSanity.max_runs` 限制 `1..=5`；每局 `FightStart` 后必须紧跟独立的 `SanityInspect` checkpoint，下一局依赖该 checkpoint 且每局都带 `sanity.current >= floor + 6` gate；固定 1-7、每局 6 理智，禁止碎石/吃药/换队/连续代理。每局失败/超时/Unknown/kill switch/理智不匹配均立即停止，不续战。
- **离线测试**：`crates/maa-core/src/policy.rs::multi_run_fight_grant_requires_flag_metadata_and_dedupes_by_grant_run`（默认关闭、元数据缺失、N>5、非 fight、AI 自批、同 run 换 task_id 不重复扣、rollback、不同 run 扣减、耗尽、旧 epoch、revoke、kill switch）；`crates/maa-ipc/tests/ai_consuming_grant.rs::multi_run_grant_rpc_requires_independent_flag_metadata_and_bounds_runs`（RPC 签发/边界/同 run 去重/revoke）；`crates/maa-agent/tests/sanity.rs`（多局 planner/validator、双开关缺失零写、旧 epoch/不同 plan/count 不足 grant 零 task 写入、两局各自独立 run_id 与战后 checkpoint 核验、第二局失败立即停止）。
- **未验证**：多局 grant 与多局失败/Unknown 的真实设备场景尚未真机验证；仅完成离线测试。真机仍须人类显式批准 N、每局前重读理智、记录每局 run_id/trace/grant used_count 与资源快照，用后立即 revoke。

## 10. Daily Orchestrator（feature/daily-mvp M6，仅离线）

- `GoalSpec` 新增 `collect_infrast` objective；`InfrastInspect` 保持只读，`CollectInfrast` 使用独立 `infrast:collect`（Ask）。Planner 生成 `StartUp` 锚定的日常 DAG，各任务首步依赖 lobby；`plan` 输出 `objectives` 与按 capability 独立的 `grant_drafts`，每份草案带独立 `plan_id == plan_hash`、scope、短 TTL、风险与资源上限；多局 `fight:start` 仍需人类明确批准 N，且受 `--allow-ai-consuming` + `--allow-ai-multi-run` 双开关约束。草案不是授权，AI 不能自批/续签；`grant_drafts` 不会生通配或合并 capability。
- 单局 run-scoped 授权 `plan_id` 如存在则必须匹配当前 plan（防止跨 plan 借用）；`(grant_id, run_id)` 去重、Unknown 扣预算后停止、rollback、revoke/kill/epoch 语义与 §9 相同。
- `maa-agent run` Report 增加可审计字段：`objectives`、`grant_drafts`、`initial_state`/`final_state`（仅 Agent facts，不是真机七资源快照）、每步 `grant_id`、`lease_released`、`active_grants_after`、`revoke_status`；跳过/暂停/失败不计成功。`NodeTrace`/schema 必填字段与 JSON-RPC 方法未改。
- 离线测试：`crates/maa-agent/tests/daily.rs`。**真机未执行**：M1–M6 单项与端到端日常链均无本轮真机证据；历史 §8 单局 1-7 记录不适用于多局或全部任务。

## 11. 后续安全闭环修订（fix/daily-mvp-safety-closure，审计基线 1bc5223）

- 本节为审计后补充：§9/§10 的 `plan_id`/`plan_hash`/`stage`/`sanity_cost`/`sanity_floor`/`max_runs`、每局 `SanityInspect` checkpoint 与 `current >= floor + 6` 原先主要依赖 Agent/planner 预检；现已在 daemon 最终设备写入边界由 `RecordingSurface` + `PolicyRequest` + `Policy` 强制（plan 元数据仅接受与人类 grant 记录逐项相等；checkpoint 由 daemon 在 `SanityInspect` 完成时记录并绑定 plan/lease/epoch/run，TTL 120s；缺失/不匹配/过期/复用/非 AI proof 均拒绝）。
- `MallBuyCredit` 的真实商品详情价格通过 `WriteAuthorization::MallCreditPurchase { product, price }` 进入 `PolicyRequest.cost_units`，Policy 预留/提交/回滚并持久化每日账本（单件 1..=50、每日累计 ≤100、`command_id` 幂等、Accepted/Unknown 提交、明确零写入失败回滚）。
- `MailClaim` 奖励 OCR 缺失/失败/超时/空/部分/未知/歧义/红线/危险按钮全部 fail-closed 并零设备写，生产路径无 OCR 合成夹具 fallback 已移除。
- `RecruitStart` 在任何 `recruit:start` 写入前要求 vendor `RecruitTimerH`/`RecruitTimerM` ROI 严格 OCR 证据 `09`/`00`，证据不足零写；AI policy 额外要求 daemon proof `recruit_time_verified=Some(true)`；`RecruitInspect` 只读保持可用。
- 详见 [`ADR-009-daily-safety-closure.md`](ADR-009-daily-safety-closure.md)。§8 的历史单局真机证据、§9/§10 的“仅离线”声明与所有未验证项不变；审计通过前不合 main。

## 12. Policy 最终防御加固（fix/daily-mvp-policy-hardening，仅离线）

- 在 §9 run-scoped 预算去重之上进一步禁止同一 run 重复消耗动作：`RunBindingKey=(grant_id, run_id)` 的预算去重不等于允许重复执行。Mall 同一购买 run 最多一个 `Accepted`/`Unknown` 有效购买（`mall_run_purchase_pending` / `mall_run_already_purchased`）；Fight 同一 `grant_id + run_id` 最多一次 `Accepted`/`Unknown` `phase=start`（`fight_run_already_started` / `fight_command_id_duplicate`），`phase=prepare` 允许且不占 start 槽。
- 去重/锁定身份基于可信授权上下文与 `run_id`，不以 `task_id`、`command_id` 变化或 Agent 本地计数为授权证明；`command_id` 幂等语义保持。明确零写入 rollback 才可释放预留/start 槽；Fight rollback 后必须重新取得新 `SanityInspect` checkpoint。状态机与持久化、跨层测试和真机边界见 [`ADR-010-policy-hardening.md`](ADR-010-policy-hardening.md)。
- 默认开关（`--allow-ai-consuming=false`、`--allow-ai-multi-run=false`）、`GrantLeaseBinding`、lease/epoch、人类 active lease 优先、硬红线、stop barrier、kill switch 及 §8 真机单局证据边界均不变；本轮真机未执行，§8.4 未验证项继续有效。
