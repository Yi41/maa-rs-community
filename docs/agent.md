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
| `sanity.current` / `sanity.max` | 未来的只读 `SanityInspect` | **没有只读来源**。`FightStart` 的 `FightSanityGuard.currentSanity` 只是开战前读数，**不会**投影为 `sanity.current`（`FightStart.produces_facts` 为空）；因此即使一次 `FightStart` 已完成，`sanity.current` 仍为 Unknown/Stale，`spend_sanity` 继续 blocked，`verify.resource_verified` 在无更新观测时保持 false，执行器不会自动继续下一局（ADR-007 P0-1） |
| `credit.balance` / `mall.purchasable` | `MallInspect` | |
| `recruit.tags` / `recruit.manual_review_required` | `RecruitInspect` | |
| `infrast.rooms` | `InfrastInspect` | |
| `mail.claimable` | `MailInspect`（`MailWithoutAward` / `mail_present`） | |
| `fight.ready` | `FightInspect`（`fight_ready`） | |

每个事实都带 `source{run_id, seq, frame_id, observed_at}`、`confidence` 和 `status`（Confirmed / Observed / Stale / Unknown）。默认 30 分钟以外的观测视为 Stale。`state.rs` 仅允许任务类型为 `SanityInspect` 的 trace 产出 `sanity.current` / `sanity.max`；`FightStart` 的 `currentSanity` / `maxSanity` 参数会被忽略，避免把开战前读数误当成战后当前理智。
