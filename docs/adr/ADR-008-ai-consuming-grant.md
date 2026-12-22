# ADR-008：AI 执行消耗类动作的授权流程（实验实现，默认关闭）

- 状态：**实验实现，默认关闭；默认策略仍是方案 C（人类主导执行，Agent 只规划、核验、诊断）**。方案 A 的最小路径已按显式开关实现，未改变默认行为，也未修改 `GrantLeaseBinding` 语义（消耗类 grant 仍绑定精确的 lease holder + epoch）。
- 开关：daemon 启动参数 `--allow-ai-consuming`（默认 `false`，运行时无 RPC 可开启）；`maa-agent run --allow-ai-consuming`（默认 `false`）。两者都开启、且人类 CLI 为当前 active `ai` lease/epoch 签发匹配 grant 时，Agent 才能执行消耗步骤。MCP `maa_agent_*` 仍只读，不暴露 run/消耗执行。
- 当前验证边界：**离线 IPC/Agent 测试通过**（`crates/maa-ipc/tests/ai_consuming_grant.rs`、`crates/maa-agent/tests/agent.rs` 新增用例，`cargo clippy -D warnings` 通过）。**`maa-agent run` 尚未在真机执行**，Agent 尚未执行 `FightStart` / `Award` / `MailClaim` / `MallBuyCredit` / `RecruitStart`；实验路径未真机验证前只按离线证据标注。此前人类 CLI / GUI 直接执行任务时，单次人类租约 grant 驱动 `FightStart` 已真机验证（`run-1797933103665-03`，`182→177`，`used_count=4/16`，用后立即 revoke）。默认关闭时行为与旧版一致：`ai` 租约下的消耗步骤被 Policy 拒绝/暂停，人类租约下签发的 grant 不能复用；AI 不能自批 grant。MCP 网关仍将 `FightStart` / `RecruitStart` / `MallBuyCredit` 及旧聚合名列入消耗型任务前置拒绝（仅 `--allow-write` 时 `consuming_action_disabled` 且不入队），daemon 的 Ask/预算/grant 绑定不变。`Award` 是低风险奖励领取（非消耗型），`source=task_engine` 的 `input:tap/swipe` 保持 AutoAllow；`AwardInspect` 结果不会触发或解锁 `Award`。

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

已实现并通过的离线用例见 §7；下表为原始计划，真机项仍待执行时明确标注。

| 类别 | 用例 |
| --- | --- |
| 默认关闭 | 不带实验参数时，行为与现在完全一致 |
| 签发者 | AI、automation 和错误密钥均被拒绝 |
| 绑定 | 换租约、epoch 递增、daemon 重启、不同 `plan_hash`、不同任务均失效 |
| 单次 | 第二次运行被拒绝；Unknown 结果也算已用 |
| 停止 | 签发后触发 kill switch、`task.stop` 或撤销，零点击 |
| 并发 | 签发与人类接管同时发生时，人类优先 |
| 红线 | 授权存在时，吃药、碎石弹窗仍零点击失败 |
| 真机 | 固定 1-7 单局，前后理智核对，结束后有效授权为 0 |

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

- **未做真机实验路径验证**（本轮 B 只完成离线；若后续真机使用必须限定单次固定 1-7、理智 ≤30、cost 恰好 6、前后核对资源、用后立即 revoke）。
- 人类在 AI 租约存续期间签发 grant 时，授权界面/CLI 必须人工核对任务类型、消耗与保底；daemon 只能比较 `plan_hash` 字符串，不能独立验证其内容。
- 若 Agent 在 `awaiting_ai_grant` 暂停时进程退出，AI 租约仍由 daemon 保留（无自动过期）；人类可用 `--take-control` 接管、kill switch 或重启 daemon 清除。
- 实验路径不改变 Policy 硬红线、停止屏障、`command_id` 幂等、`GrantLeaseBinding` 或默认人类主导执行。
