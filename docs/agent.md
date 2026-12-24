# maa-agent：目标驱动的日常管家（MVP 框架）

> 状态：**MVP 框架已编译，离线测试、门禁与 Win11 只读真机验证通过**（ADR-007）；2026-12-22 补齐 `InfrastInspect` / `RecruitInspect` / `MallInspect` / `AwardInspect` 从已确认大厅自动只读导航到目标页（点击仅使用各自 `*:inspect` 能力，零消耗/零领取/零购买/零招募开始；真机 `run-1797957296637-01` / `run-1797957236831-01` / `run-1797957258559-01` / `run-1797957278853-01` PASS，离线 `crates/maa-ipc/tests/inspect_nav.rs` 9 tests PASS）。下列既有只读真机证据仍有效：`SanityInspect`（1-7 详情页 `117/201` 与大厅 `201/201`，零点击）、`AwardInspect`（日常 `run-1797920875660-03` `claimable=true`/`section=other`，周常 `run-1797920906648-04` `claimable=false`/`section=weekly`，大厅、过渡帧与领取弹窗 `run-1797929382399-01` 失败关闭，均零点击）、`InfrastInspect` 通知字段（有通知 `run-1797921085626-08` `notificationVisible=true`、无通知 `run-1797930301012-03` `notificationVisible=false`，均零点击）、`MailInspect` 自然红点 `mail_present` 只读与未授权 `MailClaim` 在 `ReceiveMail` 被 Ask 拒绝（零领奖点击）、`state` / `plan` 与真实 MCP stdio 冒烟、`diagnose` 分类与对比。**已验证（ADR-008 实验路径）**：2026-12-23 `maa-agent run --allow-ai-consuming` 完成一次真机固定 1-7 单局（`run-1798023537233-12`，理智 `201→195`，`fight:start` grant `grant-1798023525523471900-62` 绑定 AI lease/epoch 11、run_id 级 `count=1`、`used_count=1`、用后立即 revoke，active=0；此前唯一一次人工“开始并放弃”刷新代理指挥快照并核对理智全额返还 201/201，见 ADR-008 §8）。**未验证**：`Award` / `MailClaim` / `MallBuyCredit` / `RecruitStart` 经 AI 执行未真机；未捕获任务列表/按钮未加载完成的精确帧；未做普通低价值邮件单次授权领取；无稀有标签 `RecruitStart` 成功路径未验；自然弹窗样本待补；`Mall` 详情步骤已实现并离线测试 PASS（自然商品详情真机待验证）；`InfrastCollect`（独立 `infrast:collect` Ask，仅确认通知面板一键收取，不换班/无人机）离线测试 PASS、真机待验证；Agent 使用 `ai` 租约，默认不能复用人类租约下签发的消耗类 grant；ADR-008 显式开关的实验路径默认关闭（默认 `false` 不变），其余情况下仍维持人类主导执行。不改变 daemon 的任何行为；所有写操作仍受租约、Policy 和 kill switch 约束。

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

可用的 `kind`：`ensure_lobby`、`check_task_rewards`（只看不领）、`claim_task_rewards`、`claim_mail`、`inspect_infrast`、`check_credit_store{max_purchases}`、`check_recruit{start_one}`、`spend_sanity{max_runs}`。范围严格等于现有切片：刷图只有固定 1-7，公招只有单槽位、普通标签，商店只有单次信用点购买。

## Agent 能读到的状态

| 事实 | 来源任务 | 说明 |
| --- | --- | --- |
| `sanity.current` / `sanity.max` | `SanityInspect`（`sanity_inspected`） | 只认成功运行中 `SanityOcr` 节点、置信度 ≥0.80 的读数。`FightStart` 的 `currentSanity` 是开战前读数，**不会**投影。早于最近一次 `FightStart`（无论成败）的 `sanity.current` 一律视为 Stale |
| `credit.balance` / `mall.purchasable` | `MallInspect` | |
| `recruit.tags` / `recruit.manual_review_required` | `RecruitInspect` | |
| `infrast.rooms` | `InfrastInspect` | |
| `infrast.notification_visible` | `InfrastInspect` | 是否看到通知图标；不代表有东西可收 |
| `award.claimable` / `award.section` | `AwardInspect`（`award_inspected`） | 只针对当时打开的标签页。之后运行过 `Award`（无论成败）即视为 Stale |
| `mail.claimable` | `MailInspect`（`MailWithoutAward` / `mail_present`） | |
| `fight.ready` | `FightInspect`（`fight_ready`） | |

每个事实都带 `source{run_id, seq, frame_id, observed_at}`、`confidence` 和 `status`（Confirmed / Observed / Stale / Unknown）。默认 30 分钟以外的观测视为 Stale。

## 任务奖励：只看不领

> 状态：**已实现并通过离线测试、门禁与 Win11 任务页真机只读验证**。真机结果：日常页 `run-1797920875660-03`（`completed / award_inspected`，`claimable=true`、`section=other`、`pageScore=0.95097`、`buttonScore=0.97388`）、周常无奖励页 `run-1797920906648-04`（`claimable=false`、`section=weekly`、`pageScore=0.91375`、`buttonScore=0.11898`）、大厅 `run-1797920831951-01` 失败关闭（`UnknownSurface`，1 条 trace `action=null`）、150ms 过渡帧 `run-1797920973772-06` 失败关闭（`WeeklyTask 0.7131 < 0.8`，未误报 `claimable=false`）、领取弹窗打开 `run-1797929382399-01` 失败关闭（`blocked_node / UnknownSurface`、`WeeklyTask 0.41414 < 0.8`、`action=null`、`dispatch_status=not_sent`，未误判可领取、未点击），全部零点击；`maa-agent state` 投影 `award.claimable` / `award.section` 为 confirmed（带 source/confidence），`plan --goal`（`check_task_rewards`）只生成一步只读 `AwardInspect`，不生成领奖步骤。**未验证**：列表/按钮尚未加载完成时的精确帧、`Award` 真机领取。

目标 `check_task_rewards` 生成一步 `AwardInspect`：切片可从已确认大厅自动只读导航到任务页（点击 `TaskDefault`，使用 `award:inspect`，零消耗），也可在任务页已在前台时零点击读取当前标签后结束。看到可领取也**不会**增加领奖步骤；要领奖须另写 `claim_task_rewards`。

`Award` 是低风险奖励领取（非消耗型），task_engine 的 `input:tap` / `input:swipe` 保持 AutoAllow；`FightStart` / `RecruitStart` / `MallBuyCredit` 等消耗型任务仍必须 Ask，授权绑定当前 lease/epoch，不能使用 `any` / `persistent`（实验 `--allow-ai-consuming` 不改变这两条）。`AwardInspect` 的只读结果不会触发或解锁 `Award`。

**M3 Recruit 日常收口（离线 PASS，M7 安全闭环更新）**：`RecruitStart` 仅普通标签（高资/资深/稀有标签 `manualReviewRequired` fail-closed），内置普通标签优先级前 3 仅用于展示/记录，不点击标签芯片；不点击刷新/加急。每日许可预算由 daemon Policy 的 `policy.json` `daily_ledger` 持久化（同一 run 多次点击只计 1 张、每日最多 2 个不同 run、重启/重签 grant 不重置），`recruit:start` 仍为 Ask 且是消耗型能力。**M7 起**任何 `recruit:start` 设备写前，daemon task 必须用 vendor `RecruitTimerH`/`RecruitTimerM` 资源 ROI 严格 OCR 证明当前恰好 `09` 时 `00` 分（不点击时限控件、不猜坐标、不放宽阈值；缺失/OCR 失败/空或多行/非 9h 均零写），通过后才进入人类授权流程；`WriteAuthorization::RecruitNineHourVerified` 与 `PolicyRequest.recruit_time_verified` 为 `RecordingSurface` 内部 proof，AI 无 proof 被 Policy 以 `recruit_nine_hour_unverified` 拒绝；只读 `RecruitInspect` 不受影响。真机 9h 样本/自然无稀有标签成功路径未验证。

**M4 MailClaim 日常收口（离线 PASS，M7 安全闭环更新）**：点击 `ReceiveMail`/`CloseTaskMail*` 前必须由当前帧奖励 OCR 给出明确安全证据；**M7 起 OCR 缺失/初始化失败/执行失败/超时/空结果/部分识别/歧义奖励/未知奖励全部 fail-closed**（`mail_reward_ocr_unavailable` / `mail_reward_ocr_failed` / `mail_reward_ocr_timeout` / `mail_reward_unknown` / `mail_reward_ambiguous` 等 `blocked` trace，零点击、无 `mail:claim` 审计/设备写），含“源石/合成玉/加急/加急许可”拒绝（`mail_reward_redline`），含“删除/忽略/拒收/丢弃/放弃/销毁/清空/出售/分解”拒绝（`mail_reward_unsafe_action`），无可证明安全奖励标记（龙门币/信用点/信用/作战记录/招聘许可/招募许可/家具零件/赤金/技巧概要）拒绝；普通邮件与普通活动安全奖励仅在人类明确授权后允许，活动属性不能覆盖资源红线。**生产路径已移除无 OCR 时的旧合成夹具回退**（`ctx.ocr=None` 一律拒绝，旧合成夹具只允许显式测试环境且不能解锁生产 claim）。`mail:claim` 仍 Ask、不删除不忽略不消费；真实任务路径跨层测试离线 PASS，自然普通邮件/活动邮件真机待验证。

## 理智：先读，再规划

> 状态：**已实现并通过离线测试与 Win11 1-7 详情页 / 大厅真机只读验证**：1-7 详情页 `run-1797909510422-01` 读取 `117/201`、零点击；大厅 `run-1797947120868-01` 读取 `201/201`、零点击（3 条 trace 全 `action=null`，经 `TerminalDefault` + `InfrastDefault` 双锚点确认）。`maa-agent state` 均投影 `observed`；`plan --goal examples/agent/spend-sanity.json` 解除阻塞（大厅 `plan_hash=12edc922b2803ec96801aaa6463ccd387c6ab5134248e64371da94bd76ccdbe4`）。人类 CLI 单次 grant 驱动 `FightStart` 已真机验证（`run-1797933103665-03`，理智 `182→177`）；`maa-agent run` 已在 ADR-008 实验路径完成一次真机固定 1-7 `FightStart`（`run-1798023537233-12`，理智 `201→195`，run_id 级 `fight:start` grant `used_count=1/1` 用后立即 revoke）；默认路径下 Agent 的 `ai` 租约不能复用人类 grant。

1. 人工停在 **1-7 关卡详情页或大厅**，运行一次 `SanityInspect`（空参数、零点击、`sanity:inspect` 默认 AutoAllow）。其他界面会直接失败，不会猜。
2. 30 分钟内执行 `maa-agent plan`。理智为 Observed / Confirmed 时，`spend_sanity` 解除阻塞；Unknown / Stale 仍然阻塞。
3. 一份计划最多一局 1-7（消耗 6），后面跟一次 `SanityInspect` 用来核验。`max_runs` 大于 1 时，下一局需要重新读取、重新规划、重新批准。
4. 核验允许自然回复：每 6 分钟 1 点，再加 1 点边界误差。回复量足以抵消消耗时，结果保持未核验。
5. 任何消耗理智的步骤（`FightStart`）结束后，无论 `completed` / `failed` / 超时 / 战后 kill switch，执行器都会重新采集状态；若采集失败或仍没有更新观测，`sanity.current` 降为 Stale/Unknown，旧读数不可再用，也不会自动继续下一局。
6. 核验后理智变化仍不匹配（如 `60→48` 或 `60→60`）时，`stopped_reason` 写入 `sanity_spend_mismatch: before→after`，步骤文案标“无法核验/需复核”，不推断“多扣”，CLI 以非零退出码停止；`60→55`（消耗 6 + 自然回复 1）仍视为正常。核验后的新读数会更新 state，但计划立即停止。

**默认限制**：消耗类 grant 绑定签发时的人类租约和 epoch，而 `maa-agent run` 使用自己的 `ai` 租约，因此默认 `FightStart` 等消耗步骤会被 daemon 拒绝，计划在该步暂停。`plan` / `validate` 可用；校验结果会给出 `consuming_grant_lease_binding` 警告。人类通过 CLI / GUI 直接执行任务并持有租约时，单次 grant 已真机验证（`FightStart` `run-1797933103665-03`）；`maa-agent run` 默认路径仍不能在真机执行消耗步骤，但已通过 ADR-008 实验路径完成一次真机固定 1-7 单局验证（见下一段）。详见 [`ADR-008`](adr/ADR-008-ai-consuming-grant.md)（实验实现，默认关闭）。

**实验路径（ADR-008，2026-12-22 实现，2026-12-23 真机单次验证，默认关闭）**：仅当 daemon 以 `--allow-ai-consuming` 启动且 `maa-agent run` 显式传入 `--allow-ai-consuming` 时，才允许 AI 租约下执行消耗步骤；默认 false 时即使 daemon 开启实验，Agent 也会在消耗步骤前零 task 写入暂停（`ai_consuming_disabled`）。流程：AI 取得 `ai` 租约 → Agent 在消耗步骤前检查 `policy.status`，没有绑定当前 AI lease/epoch 且预算可用的匹配 grant 时零写入暂停（`awaiting_ai_grant`）并保留当前 AI 租约（旧 epoch/旧 lease/未绑定/已 revoke/已过期/耗尽 grant 均视为不可用，零 `task.append`/`task.start`）→ 人类运行 `maa policy grant '<GrantRequest>'`（`subject:"ai"`、短 `ttl_seconds`、`budget.count=1`；AI lease 绑定的消耗型 grant 强制 `count=1`，语义为一次任务运行/run，不是单次点击；同一 run 内后续设备点击不重复扣，第二局因预算耗尽被拒）；CLI 在 `control.status` 报告 `owner=ai` 且 `allow_ai_consuming=true` 时用人类 write key 证明身份，daemon 将 grant 绑定到当前 AI lease/epoch，不轮换租约 → 人类重新执行同一 `--approve` hash 的 `maa-agent run --allow-ai-consuming` → 完成后立即 `maa policy revoke <grant_id>` 并确认有效 grant 为 0。人类 active lease 时 AI `acquire` 仍被拒（`lease_held`，人类优先）；AI 不能自批或撤销 grant（`policy.grant/revoke` 仍 `write_denied`）；换 epoch/租约、kill switch、daemon 重启、run 中 revoke 后 grant 失效；硬红线、按局 `max_runs=1`、固定 1-7、sanity floor/cost=6、不自动重试均不变。离线测试：`crates/maa-ipc/tests/ai_consuming_grant.rs`（默认关闭/human signed/stale epoch/revoke/kill switch/run_id 级预算与第二局拒绝）与 `crates/maa-agent/tests/agent.rs`（双开关/缺 grant 零写入保留租约/旧 epoch 与未绑定 grant 零 task 写入/过期或不匹配 grant/执行后释放）。**真机（2026-12-23，唯一一次）**：MuMu 国服 1-7 详情页“代理指挥”经唯一一次人工“开始并放弃”刷新为开启并核对理智全额返还（`201/201→201/201`，源石/合成玉/LMD/加急/许可/信用点不变）；随后隔离 daemon 开启 `--allow-ai-consuming`，AI `control.acquire` 得到 epoch 11，人类 CLI 签发 `grant-1798023525523471900-62`（`fight:start`、`subject=ai`、`count=1`、TTL 600s），`maa-agent run --approve e8849a34691eb5e50692c2b1cf7bf94df597066685c85e17f0b0ffab428850f1 --allow-ai-consuming` 完成 `StartUp`（`run-1798023533715-11`）→ `FightStart`（`run-1798023537233-12`，`completed / fight_completed`，14 条 trace，6 次 accepted 点击，理智 `201→195`）→ `SanityInspect`（`run-1798023634618-13`，`195/201`）；grant `used_count=1/1`、`remaining=0`，立即 revoke，`active_grants=0`；源石 `1192→1192`、合成玉 `33590→33590`、LMD `1901530→1901602`（+72 战斗掉落）、加急 `2→2`、招募许可 `53→53`、信用点 `91/300→91/300`。未跑第二局真机（离线测试覆盖拒绝）；普通邮件、无稀有标签 `RecruitStart` 成功路径、自然弹窗样本、`Mall` 详情自然商品真机仍待验证/待办；详见 [`ADR-008`](adr/ADR-008-ai-consuming-grant.md) §8。

**大厅只读导航（2026-12-22）**：`InfrastInspect` / `RecruitInspect` / `MallInspect` / `AwardInspect` 从大厅双锚点确认（`TerminalDefault` + `InfrastDefault`）后，只点击已确认的安全入口（`InfrastDefault` / `RecruitDefault` / `MallDefault` / `TaskDefault`）进入目标页；`MallInspect` 在商店落地页再点击已确认的 `信用交易所` 页签（`CreditStoreOcr`）进入信用商店；`RecruitInspect` 经 `RecruitFlag` + 安全槽位 `开始招募干员` 进入标签页。每步都重新截图正向确认目标页，目标页已在前台时零点击；未知界面、低置信度或危险弹窗（如 `OfflineConfirm`）立即 `UnknownSurface` / `blocked_node` fail-closed，不点击领取/购买/招募开始/刷新/加急/活动高价值入口。点击后等待 800ms 并允许最多 10 次仅抓帧轮询（350ms/次），总导航点击最多 3 次；点击能力审计只出现对应 `*:inspect`，绝不使用 `input:*` 或消耗能力。计划仍以 `StartUp` 回大厅为前提；`SanityInspect` 仍只支持 1-7 详情页或大厅，`FightInspect` / `RecruitStart` 等其余切片保持原有人工前置界面。真机结果与离线测试见 `docs/acceptance/m2-*-slice.md` 与 `docs/STATUS.md`。

**授权边界**：`Award` 是低风险奖励领取（非消耗型）；`source=task_engine` 且 `task_type` 为 `StartUp` / `Award` 的 `input:tap` / `input:swipe` 保持 AutoAllow。消耗型任务（`FightStart` / `RecruitStart` / `MallBuyCredit` / `MailClaim` 等）必须 Ask，授权绑定当前 lease/epoch 与预算，不能使用 `any` / `persistent`；`AwardInspect` / `MailInspect` 等只读结果不会触发或解锁领取。

## 从 MCP 使用

`maa_agent_state` / `maa_agent_plan` / `maa_agent_diagnose` 提供同样的只读能力，见 [`mcp.md`](mcp.md) §5。已通过离线 mock 测试与 Win11 真实 stdio 冒烟（15 个默认工具、3 个 `maa_agent_*` 均 `readOnlyHint=true`、`plan.executed=false`，调用前后队列/租约/grant/Policy 不变）。执行仍只能由人用命令行批准。

## 诊断一次运行

```bash
cargo run -p maa-agent -- diagnose --run-id <run_id>
cargo run -p maa-agent -- diagnose --trace testdata/fault_runs/startup_fail_trace.json
```

只读，并带 `failure_class` 失败分类与最近成功运行的 `comparison` 对比。已通过离线/脱敏测试与 Win11 只读真机诊断：失败 run `run-1797920831951-01` 归为 `unknown_surface`、与 `run-1797920995636-07` 对比 `common_steps=0`；完成 run `run-1797920875660-03` 结论 `completed`、对比 `common_steps=2`。`schema`（`maa-rs/trace-diagnosis/1`）与中文斜杠提示不会被脱敏误伤；默认不写 `testdata`，`--sample-out` 的 `expected.schema` 保持完整。字段说明、脱敏范围和回归样例候选见 [`trace-diagnosis.md`](trace-diagnosis.md)。

## M5 多局 Fight 授权边界（feature/daily-mvp，仅离线验证）

- **默认关闭**：`--allow-ai-consuming=false` 与新增独立 `--allow-ai-multi-run=false` 保持默认；`maa-agent run` 也需同时显式传入两开关，否则多局计划在消耗步骤前零 task 写入暂停（`ai_consuming_disabled` / `ai_multi_run_disabled`）。
- **Planner/Validator**：`SpendSanity.max_runs` 1..=5；每局固定 1-7、理智成本 6、`sanity.current >= floor + 6` gate，`FightStart` 后必须紧跟独立 `SanityInspect` checkpoint，下一局依赖该 checkpoint；禁止碎石/吃药/换队/连续代理。每局失败、超时、Unknown、kill switch、理智不匹配/未核验、revoke、epoch 变化均立即停止，不续战。
- **多局 grant 元数据**：仅 `fight:start` 支持 `count=N`（2..=5），必须绑定当前 AI lease/epoch、`plan_id == plan_hash`、`max_runs == count`、`stage="1-7"`、`sanity_cost=6`、`sanity_floor` 与短 TTL；其他消耗能力仍只允许 count=1。AI 不能自批，人类 active lease 优先。
- **run 级预算去重**：`RunBindingKey=(grant_id, run_id)`；同一 run 内换 `task_id` 或多个设备点击只扣 1；不同 run 各扣 1；Accepted/Unknown 均扣，明确零写入失败可 rollback；已 Accepted 的消耗即使游戏内放弃返还理智也不退款；旧 epoch/revoke/kill switch 立即失效。**M8 Policy Hardening 起**，同一 `grant_id + run_id` 还最多允许一次真正被接受的 `phase=start`：第二次 start（即使更换 `command_id`/`task_id` 或重新取得 checkpoint）由 daemon Policy 直接拒绝且零设备点击；`phase=prepare` 仍允许且不占 start 槽，详见下方 M8。
- **离线验证**：`maa-core policy.rs`、`maa-ipc ai_consuming_grant.rs`、`maa-agent sanity.rs` 多局正/负向测试通过。**未验证**：多局 grant 与多局失败/Unknown 的真机场景；不得把单局 1-7 真机验证夸大为多局或全部任务通用。`Award`/`MailClaim`/`MallBuyCredit`/`RecruitStart` 经 AI 真机执行仍未验证。

## M6 Daily Orchestrator（feature/daily-mvp，仅离线验证）

- **GoalSpec**：`collect_infrast` 是独立 objective（只收安全奖励，不换班/不用无人机/不删除）；`inspect_infrast` 保持只读。`ensure_lobby` / `claim_task_rewards` / `claim_mail` / `check_recruit` / `collect_infrast` / `check_credit_store` / `spend_sanity` 由 planner 生成依赖 DAG，`StartUp` 为大厅锚点，任务首步显式依赖 lobby；任一消费步骤跳过/暂停不破坏后续依赖。`SpendSanity.max_runs` 仍限 1..=5，每局独立 `run_id` 与 `SanityInspect` checkpoint、`sanity.current >= floor + 6` gate，不碎石/吃药/换队/连续代理。
- **Grant 草案（计划输出，不是授权）**：`maa-agent plan` 的 `grant_drafts` 对 validator approvals 按 capability 逐个生成（`mail:claim` / `recruit:start` / `infrast:collect` / `mall:buy_credit` / `fight:start`），每份含独立 scope、短 TTL、风险等级、资源上限与 `plan_id == plan_hash`；不生成通配/合并权限；多局 `fight:start` 标 `multi_run_confirmation_required` 且必须人类明确批准 N。Agent 不能自批或续签，人类 CLI 签发后才可执行；草案不构成消耗授权。
- **Run Report**：`objectives`、`grant_drafts`、`initial_state` / `final_state`（Agent 事实状态，不是七资源真机快照）、每步 `grant_id`、`lease_released`、`active_grants_after`、`revoke_status`；`steps` 逐项记录 `Achieved/Skipped/Blocked/Failed/Paused/Unknown` 与原因，跳过不计成功。`NodeTrace`/schema 必填字段与 JSON-RPC 方法未改。
- **离线验证**：`crates/maa-agent/tests/daily.rs` 通过（DAG 顺序、CollectInfrast、独立 grant 草案与 plan 绑定、max_runs 越界拒绝、跳过与暂停审计、release/revoke 状态）。**真机未执行**：环境无 MuMu/ADB/隔离 daemon；M1–M6 单项与端到端日常链真机均未验证，未验证项见 `docs/STATUS.md`。不得将历史 ADR-008 §8 单局 1-7 真机记录外推为本轮 M1–M6 真机验收。

## M7 Daily Tasks MVP 安全闭环（fix/daily-mvp-safety-closure，仅离线验证）

- **Mall**：`MallBuyCredit` 只把已验证详情（普通材料白名单、整数 CreditPoint 价格 1..=50）绑定为 daemon task 内部 `WriteAuthorization::MallCreditPurchase { product, price }`；`RecordingSurface::execute_input` 校验后写入 `PolicyRequest.cost_units=price`、`mall_product`、`mall_currency=CreditPoint`、`command_id`。Policy `mall_proof_denial` 拒绝零/缺失/非法价格、未知货币/商品、超出白名单/50、重复 `command_id`；每日账本按 `committed + pending + 本次 <= 100` 预留并持久化（`policy.json`），Accepted 提交、Unknown 保守提交且不重试、明确零写入失败 rollback，daemon/Agent 重启保持，日键沿用 Policy 既有 UTC 日界。导航/观察/Inspect 不携带授权、不产生购买消费。
- **Fight**：人类 grant 保存 `plan_id`/`plan_hash`/`stage=1-7`/`sanity_cost=6`/`sanity_floor`/`max_runs`/`count`；Agent 任务参数中的 plan 元数据仅作为不可信候选值传入 `PolicyRequest`，`validate_ai_fight_request` 要求逐项等于 grant 记录，并核对 AI lease/epoch、多局开关（`--allow-ai-consuming=true` 且 `--allow-ai-multi-run=true`）、`1<=N<=5`、`max_runs==count`。每局 `SanityInspect` 完成时由 `RecordingSurface` 从真实 `SanityOcr` trace 向 Policy 记录 daemon checkpoint（TTL 120s，绑定 plan_id/plan_hash/lease_holder/epoch/run_id）；`FightStart(phase=start)` 必须引用未过期、同 plan/lease/epoch 的 checkpoint 且 `current >= floor + 6`，并等于开战前新鲜 OCR 读数；上一局 checkpoint 复用被拒，缺失/不匹配/过期均零点击。预算键 `(grant_id, run_id)` 每局一次，同 run 换 `task_id`/多次点击不重复扣；Accepted/Unknown 扣 1，Unknown 立即停止后续局，明确零写入失败才 rollback，Accepted 后游戏内放弃返还理智不退款；revoke/epoch/kill switch 失效且不自动续签。Agent 预检仅为第一道提示，最终强制在 daemon 边界，不能把 Agent 预检写成 daemon 强制。
- **Mail**：见上方 M4 更新；`mail_classify_reward_lines` 与 `mail_reward_ocr_guard` 统一处理 OCR `None`/`Err`/超时/空/部分/未知/歧义/红线/危险按钮，任何失败都在 claim 动作前返回 `RunStatus::Failed` 并零设备写。
- **Recruit**：见上方 M3 更新；`recruit_verify_nine_hour_timer` 在任何 `recruit:start` 点击前执行，仅 `09`/`00` 严格匹配通过；`recruit_time_denial` 使 AI 上下文的 `recruit:start` 无 `recruit_time_verified=Some(true)` 时直接拒绝。当前仅有离线 vendor ROI OCR 证据，**真机 9h 样本未验证**；`RecruitInspect` 仍只读可用。
- **未改边界**：未新增业务模块；未改 JSON-RPC 方法名/协议契约、`rpc.discover`、`NodeTrace` 必填字段、OCR/视觉栈、1280×720 基准、AGPL/NOTICE、驱动/系统环境及冻结分支；默认关闭开关不变。详见 [`ADR-009`](adr/ADR-009-daily-safety-closure.md) 与 [`acceptance/daily-safety-closure.md`](acceptance/daily-safety-closure.md)。

## M8 Policy 最终防御加固（fix/daily-mvp-policy-hardening，仅离线验证）

- **Agent 不是授权主体**：Agent 传入的 `command_id`、`task_id`、`run_id` 和任务参数仅作为请求/审计信息，不能单独作为安全授权证明；是否允许某次消耗动作、同一个 run 是否已购买/已开战，最终由 daemon Policy 在设备写入边界强制。Agent/planner 侧计数或去重只是前置提示，不能替代 daemon 状态机。
- **Mall**：同一有效购买 run（可信 `grant_id:run_id`）最多一个 `Accepted`/`Unknown` 购买。同 run 换 `command_id` 或 `task_id` 第二次购买被 Policy 拒绝（`mall_run_purchase_pending` / `mall_run_already_purchased`），零设备写；同 `command_id` 保持幂等、不重复扣账/不重复写设备；不同 run 独立计算每日预算。仅明确零写入失败的 rollback 可以清除 pending 并释放 run 占用，旧 `command_id` 终态保留不可重放，重试必须使用新 `command_id` 并重新经过完整详情验证与 Policy；`Reserved`/`Committed`/`UnknownCommitted` 状态与消费金额跨 daemon 重启保持，不确定时 fail-closed。
- **Fight**：同一 `grant_id + run_id` 最多一次真正被接受的 `phase=start`（可信身份不依赖 `task_id`/`command_id`）。`phase=prepare` 在授权范围内允许，不扣 run 预算、不占 start 槽、不领取 checkpoint；`phase=start` 通过全部既有校验后由 Policy 原子预留 start，设备写入 Accepted 后标记 `committed` 并扣本局 1，Unknown 保守标记 `unknown_committed` 且停止后续局，两者都永久禁止该 run 再次 start（`fight_run_already_started`；同 `command_id` 重放按 `fight_command_id_duplicate` 等既有幂等规则）。仅明确零写入失败 rollback 可以释放 start 预留；rollback 后旧 checkpoint 仍保持已用/不可重录生效，重试前必须重新获取新的有效 `SanityInspect` checkpoint。Accepted 后游戏内放弃返还理智不恢复 start 槽、不退预算。revoke、epoch 改变、kill switch、人类 active lease 优先均立即生效；重启保持。
- **离线验证范围**：`crates/maa-core/src/policy_hardening_tests.rs` 跨层测试真实经过 `RecordingSurface` → `PolicyRequest` → Policy 预留/提交/回滚 → `DeviceWriteExecutor`（`MockController` 统计真实设备点击次数），并断言账本、run 状态、`used_count`、reason code 与零写入；`crates/maa-ipc/tests/ai_consuming_grant.rs` 适配同 run 第二次 start 拒绝语义。**真机未执行**：本轮未安装驱动/改系统/伪造 ADB/创建真实消耗 grant/执行 Mall 购买、RecruitStart、MailClaim、FightStart；Recruit 真实游戏 9h OCR 样本仍待验证；Daily Tasks 端到端仍待验证；所有离线测试不得写成真机通过。详见 [`ADR-010`](adr/ADR-010-policy-hardening.md)。
