# ADR-008：AI 执行消耗类动作的授权流程（草案）

- 状态：**设计草案，未实现，未采纳**。本文只供评审；`policy.rs`、`control.rs`、`write.rs`、`coop.rs` 均未改动安全语义。
- 建议：**默认维持方案 C**（人类主导执行，Agent 只规划、核验、诊断），消耗型任务保持 Ask 并绑定 lease/epoch。A、B 只作为需要显式开启的实验方案。
- 当前验证边界：离线测试、门禁、CI 与 Win11 真机只读验证通过，包含 1-7 详情页 / 大厅 `SanityInspect`、`AwardInspect`（含领取弹窗 fail-closed）、`InfrastInspect` 通知/无通知、`MailInspect` 自然红点与未授权 `MailClaim` Ask 拒绝。人类 CLI / GUI 直接执行任务时，单次人类租约 grant 驱动 `FightStart` 已真机验证（`run-1797933103665-03`，`182→177`，`used_count=4/16`，用后立即 revoke）；**`maa-agent run` 未在真机执行，Agent 未执行 `FightStart` / `Award` / `MailClaim` / `MallBuyCredit` / `RecruitStart`**，Agent 的 `ai` 租约不能复用人类租约下签发的消耗类 grant；普通低价值邮件单次授权领取未验证。MCP 网关已将 `FightStart` / `RecruitStart` / `MallBuyCredit` 及旧聚合名列入消耗型任务前置拒绝（仅 `--allow-write` 时 `consuming_action_disabled` 且不入队），但 daemon 的 Ask/预算/grant 绑定不变。`Award` 是低风险奖励领取（非消耗型），`source=task_engine` 的 `input:tap/swipe` 保持 AutoAllow；`AwardInspect` 结果不会触发或解锁 `Award`。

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

## 4. 方案 A 的接口草案

> 名称和字段都是占位，评审通过前不加入 `rpc.discover`。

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

## 5. 测试计划（实施时）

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
