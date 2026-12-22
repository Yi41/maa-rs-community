# maa-agent：目标驱动的日常管家（MVP 框架）

> 状态：**MVP 框架已编译并通过 Win11 离线测试与只读真机 `state` / `plan` 验证**（ADR-007；真机未执行 `run`）。不改变 daemon 的任何行为；所有写操作仍受租约、Policy 和 kill switch 约束。

## 用法

```bash
# 1. 把目标 Schema 交给 LLM，让它把自然语言转成 GoalSpec
cargo run -p maa-agent -- schema > goal.schema.json

# 2. 看看 Agent 现在"知道"什么（只读）
cargo run -p maa-agent -- state

# 3. 预览：计划、校验结论、需要人工执行的授权草案（只读）
cargo run -p maa-agent -- plan --goal examples/agent/daily-safe.json

# 4. 人工审查后：先执行打印出来的 `maa policy grant '…'`（如有），再按 hash 执行
export MAA_RS_AI_WRITE_KEY=...        # daemon 侧也要配置同一个 AI 写密钥
cargo run -p maa-agent -- run --goal examples/agent/daily-safe.json --approve <plan_hash>
```

`run` 会重新采集状态、重新规划；只要 hash 和你批准的不一致（比如预览之后状态变了），就拒绝执行，要求重新预览。

## 目标示例

```json
{
  "schema": "maa-rs/agent-goal/1",
  "objectives": [
    { "kind": "claim_task_rewards" },
    { "kind": "claim_mail" },
    { "kind": "check_credit_store", "max_purchases": 1 },
    { "kind": "spend_sanity", "max_runs": 3 }
  ],
  "constraints": { "sanity_floor": 20, "forbid": ["originium", "sanity_potion", "paid"] }
}
```

可用的 `kind`：`ensure_lobby`、`claim_task_rewards`、`claim_mail`、`inspect_infrast`、`check_credit_store{max_purchases}`、`check_recruit{start_one}`、`spend_sanity{max_runs}`。范围严格等于现有切片：刷图只有固定 1-7，公招只有单槽位、普通标签，商店只有单次信用点购买。

## Agent 能读到的状态

| 事实 | 来源任务 | 说明 |
| --- | --- | --- |
| `sanity.current` / `sanity.max` | `SanityInspect`（`sanity_inspected`） | 只认成功运行中 `SanityOcr` 节点、置信度 ≥0.80 的读数。`FightStart` 的 `currentSanity` 是开战前读数，**不会**投影。早于最近一次 `FightStart`（无论成败）的 `sanity.current` 一律视为 Stale |
| `credit.balance` / `mall.purchasable` | `MallInspect` | |
| `recruit.tags` / `recruit.manual_review_required` | `RecruitInspect` | |
| `infrast.rooms` | `InfrastInspect` | |
| `mail.claimable` | `MailInspect`（`MailWithoutAward` / `mail_present`） | |
| `fight.ready` | `FightInspect`（`fight_ready`） | |

每个事实都带 `source{run_id, seq, frame_id, observed_at}`、`confidence` 和 `status`（Confirmed / Observed / Stale / Unknown）。默认 30 分钟以外的观测视为 Stale。

## 理智：先读，再规划

> 状态：源码与离线测试骨架，**待 Win11 编译和真机只读验证**。

1. 人工停在 **1-7 关卡详情页**，运行一次 `SanityInspect`（空参数、零点击、`sanity:inspect` 默认 AutoAllow）。大厅没有实测过的理智坐标，在大厅或其他界面运行会直接失败，不会猜。
2. 30 分钟内执行 `maa-agent plan`。理智为 Observed / Confirmed 时，`spend_sanity` 解除阻塞；Unknown / Stale 仍然阻塞。
3. 一份计划最多一局 1-7（消耗 6），后面跟一次 `SanityInspect` 用来核验。`max_runs` 大于 1 时，下一局需要重新读取、重新规划、重新批准。
4. 核验允许自然回复：每 6 分钟 1 点，再加 1 点边界误差。回复量足以抵消消耗时，结果保持未核验。

**已知限制**：消耗类 grant 绑定签发它的人类租约和 epoch，而 `maa-agent run` 使用自己的 `ai` 租约，因此 `FightStart` 会被 daemon 拒绝，计划在该步暂停。`plan` / `validate` 可用；校验结果会给出 `consuming_grant_lease_binding` 警告。放开它需要改授权模型，见 ADR-007 §6。

## 诊断一次运行

```bash
cargo run -p maa-agent -- diagnose --run-id <run_id>
cargo run -p maa-agent -- diagnose --trace testdata/fault_runs/startup_fail_trace.json
```

只读。字段说明、脱敏范围和回归样例候选见 [`trace-diagnosis.md`](trace-diagnosis.md)。
