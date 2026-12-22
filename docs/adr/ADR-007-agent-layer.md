# ADR-007：目标驱动 Agent 层（`maa-agent`）——可行性评估与总体框架

- 状态：**框架与只读切片已编译，通过离线测试、全量门禁、CI（[`51079866733`](https://github.com/Yi41/maa-rs-community/actions/runs/51079866733)）与 Win11 只读真机验证**：`SanityInspect`（1-7 详情页 `117/201` 与大厅 `201/201`，零点击）、`AwardInspect`（日常有奖励 / 周常无奖励 / 大厅 / 150ms 过渡帧 / 领取弹窗 `run-1797929382399-01` 失败关闭，零点击）、`InfrastInspect` 通知字段（有通知 `true` / 无通知 `false`，零点击）、`MailInspect` 自然红点 `mail_present` 只读、未授权 `MailClaim` 在 `ReceiveMail` 被 Ask 拒绝（零领奖点击）、`state` / `plan`、MCP 只读 `maa_agent_*` 真实 stdio 冒烟、`diagnose` 分类与成功对比。**未验证**：`maa-agent run` 未在真机执行，Agent 未执行 `FightStart` / `Award` / `MailClaim` / `MallBuyCredit` / `RecruitStart`；未捕获任务列表/按钮未加载完成的精确帧；未做普通低价值邮件单次授权领取；Agent 的 `ai` 租约不能复用人类租约下签发的消耗类 grant（ADR-008 草案，默认人类主导执行）；对应《产品愿景与发展建议》中的"自然语言日常管家 MVP"。
- 非官方社区重写，AGPL-3.0。本 ADR 不把任何概念功能描述为现有能力。

## 1. 可行性评估

| 愿景能力 | 结论 | 依据（现有底座） | 缺口 |
| --- | --- | --- | --- |
| 自然语言日常管家（MVP） | **可行，本 ADR 落地框架** | Policy 内核（Ask、预算、TTL、撤销、kill switch）；`TASK_POLICY_METADATA` 的 `consuming/irreversible`；`*Inspect` 把识别结果写进 `NodeTrace.observation.params`，带 run/seq/帧/时间/分数；MCP 网关已能承载 LLM | 理智只读读取（`SanityInspect`）已通过 Win11 1-7 详情页与大厅真机只读（`run-1797909510422-01` `117/201`、`run-1797947120868-01` `201/201`，零点击）与 CI；`maa-agent run` 未在真机执行，Agent 未执行 `FightStart`，人类 CLI 单次 grant 已真机验证。消耗类步骤还受 §6 的授权绑定限制 |
| 账号数字孪生 | **部分可行**：只覆盖已有 Inspect 能读出的少数字段 | 本 ADR 的 `AccountState` 已经带来源、时间、置信度和 Confirmed/Observed/Stale/Unknown 状态 | 干员、养成、库存、活动商店没有任何读取切片 |
| 预算 / 禁区 / 审批 | **可行** | 复用 daemon 的 `policy.grant`（AI 不能自批）；Agent 只生成授权草案 | —— |
| Trace 自动诊断与回归样例 | **可行，只读工具已实现** | `trace.query` 的 `failure`、`Stages`、`xtask replay`、诊断包 | `maa-agent diagnose` 已编译并通过离线/脱敏测试、门禁与 CI；已用真机只读 run 完成失败分类与成功对比（`run-1797920831951-01` → `unknown_surface`；`run-1797920875660-03` → `completed`、`common_steps=2`）；样例只生成候选，由人工审查后入库，`schema` / `expected.schema` 不被破坏（见 [`../trace-diagnosis.md`](../trace-diagnosis.md)） |
| 声明式工作流 DSL | 可行，但建议在 MVP 之后 | `GoalSpec` 可以演进为 DSL 的"目标层" | 条件、循环、分享包的校验和沙箱 |
| 自愈视觉 | **暂不可行** | —— | 需要成规模的黄金样例集和人工确认闭环；当前视觉栈冻结 |
| 实时作战副官 | **暂不可行** | —— | 没有战场状态识别（部署、费用、路线） |
| 多设备 Hub / 通用 Runtime | **暂不可行，且与现有"不做"清单冲突** | —— | 单设备串行执行器是当前的安全前提 |

结论：先做 MVP，而且放在 **daemon 之外** 的独立 crate 中，不改动执行引擎、租约和 Policy。

## 2. 决策

| # | 议题 | 结论 | 理由 |
| --- | --- | --- | --- |
| 1 | LLM 放在哪里 | 只负责把自然语言翻译成 `GoalSpec`（`maa-rs/agent-goal/1`），通过 MCP 客户端或任意 LLM 完成；**不进入**规划和执行路径 | 符合"LLM 规划、确定性执行、独立验证"；GoalSpec 里没有坐标和节点名，从结构上杜绝"猜坐标" |
| 2 | 规划器 | 确定性规则：目标先规范化（排序、去重），同目标加同状态得到同步骤、同 `plan_hash` | 计划可复现、可审查，审批绑定 hash |
| 3 | 状态 | 从已完成的 `*Inspect` 运行投影；失败运行忽略；超出新鲜窗口标 `Stale` 并视为未知；两次独立运行看到同值才是 `Confirmed`。理智只认成功的 `SanityInspect`；`FightStart` 的 `FightSanityGuard.currentSanity` 是**开战前读数**，不投影；早于最近一次 `FightStart` 的理智读数视为 `Stale`。任何消耗理智的步骤结束后（无论完成、失败、超时或战后 kill switch）都无条件重新采集；采集失败时 `sanity.current` 降为 Stale/Unknown，绝不复用旧读数 | "看见了什么 / 确认了什么 / 不知道什么"分开；防止把战前读数误当作战后当前理智 |
| 4 | 未知状态 | 事前未知：步骤标 `blocked` 并写明原因；运行时未知：执行器 `Paused`，**从不猜** | 文档 §5.3 的硬要求 |
| 5 | 审批 | 消耗型、不可逆或 daemon 默认 Ask 的步骤生成 `policy.grant` 草案（`subject=ai`、`time_window`、count = 步数）；**由人类执行**，Agent 不能执行 | daemon 已禁止 AI 调用 `policy.grant` |
| 6 | 执行身份 | `owner=ai` 租约，从不带 `expected_epoch`；人类持有租约时 `lease_held` 直接停 | AI 永远不接管人类 |
| 7 | 执行门槛 | `--approve <plan_hash>`；run 时重新采集状态并重新规划，hash 不一致就拒绝（状态在预览后变了） | 防止"批准 A，执行 B" |
| 8 | 判定 | 只有运行完成**且**带有该任务自己的成功原因（如 `mall_purchased`）才算 Achieved；资源变化只有在**新的一次观测**中被看到才算已核验。`FightStart` 之后由独立的 `SanityInspect` 核验，允许自然回复造成的差值；没有新观测时 `resource_verified=false`。核验后变化仍不匹配（如 `60→48`、`60→60`）时停止并写入 `stopped_reason = sanity_spend_mismatch: before→after`，文案标“无法核验/需复核”且不推断多扣，CLI 以非零退出码退出；`60→55`（消耗 6 + 自然回复 1）保持正常。一份计划最多一局，不自动续战 | 不把"动作已下发"当成"目标达成"；消费后无新观测或无法核验时不得自动复耗 |
| 9 | 停止条件 | kill switch、依赖未满足、运行时条件未知、Policy 拒绝、失败、超时（会发 `task.stop`）、需审批的步骤未达成、理智消耗核验不匹配 | 宁可停下也不盲目继续 |

## 3. 框架

```
GoalSpec ──▶ AccountState ──▶ plan() ──▶ validate() ──▶ 人类审查 plan_hash + 授权草案
 (LLM 填写)   (trace 投影)     (确定性)    (硬检查)              │
                                                               ▼
           report ◀── verify() ◀── 消耗/检查点重新投影 ◀── execute()（owner=ai，逐步）
```

| 模块 | 文件 | 职责 |
| --- | --- | --- |
| 目标 | `crates/maa-agent/src/goal.rs` | `GoalSpec`、硬红线（源石 / 理智药 / 付费 / 合成玉 / 抽卡永远禁止） |
| 目录 | `catalog.rs` | 每个任务的能力、风险、花费、所需与产出的事实、动作和时间上限；测试保证与 `TASK_POLICY_METADATA` 一致 |
| 状态 | `state.rs` | `AccountState` 投影，附来源、置信度、新鲜度 |
| 规划 | `plan.rs` | 步骤 DAG、运行时条件、检查点、阻塞原因、预算、`plan_hash` |
| 校验 | `validate.rs` | 禁区、未知状态、理智下限、动作和时间预算、审批草案 |
| 执行 | `execute.rs` | 审批门槛、租约、逐步执行、条件求值、确定性 `command_id` |
| 核验 | `verify.rs` | Achieved / NotAchieved / Uncertain / Failed / Skipped / Paused |
| CLI | `main.rs` | `maa-agent schema / state / plan / run` |

## 4. 路线（按依赖排序）

| 优先级 | 项 | 进入下一步的门槛 |
| --- | --- | --- |
| **P0-1** | 只读理智切片 `SanityInspect`（零点击，读 `currentSanity/maxSanity`） | **已通过**：离线测试、门禁与 CI（[`51079866733`](https://github.com/Yi41/maa-rs-community/actions/runs/51079866733)）通过；Win11 1-7 详情页真机只读 `run-1797909510422-01` 读取 `117/201`、大厅 `run-1797947120868-01` 读取 `201/201`，均零点击，`maa-agent state` 投影 `observed`，`plan --goal examples/agent/spend-sanity.json` 解除 `spend_sanity` 阻塞（仍只规划一局并生成人工 grant 草案）。人类 CLI 单次 grant 驱动 `FightStart` 已真机验证（`run-1797933103665-03`，`182→177`）；`maa-agent run` 未在真机执行，Agent 未执行 `FightStart` |
| P0-2 | 编译并跑通 `maa-agent` 测试；真机只读运行 `state` / `plan --goal examples/agent/daily-safe.json` | **已通过**：离线全量测试与门禁通过；Win11 真机只读 `state` / `plan` 验证 Ask/blocked 语义（`maa-agent run` 未在真机执行） |
| P0-3 | MCP 只读工具 `maa_agent_state` / `maa_agent_plan` / `maa_agent_diagnose`（只预览，不执行） | **已通过**：离线 mock 测试与 Windows 真实 stdio 冒烟通过；`tools/list` 15 个工具含 3 个 `maa_agent_*`（`readOnlyHint=true`、`destructiveHint=false`，无 `maa_agent_run`），三工具调用成功、`plan.executed=false`，调用前后队列/租约/grant/Policy 无变化。自然语言到 GoalSpec 的转换由客户端模型完成 |
| P0-4 | 让 `InfrastInspect` / `RecruitInspect` / `MallInspect` 能从大厅安全到达各自页面 | 未开始。现状：计划先以 `StartUp` 回大厅，这三个 Inspect 不自行导航，真机 `run` 预计停在该步 |
| P1 | 失败诊断与回归样例候选（`maa-agent diagnose`） | **已通过离线/脱敏测试、门禁、CI 与 Win11 真机只读诊断**：失败 run 分类 `unknown_surface` 并与成功基线对比 `common_steps=0`，完成 run 结论 `completed`、`common_steps=2`；`schema` / 中文斜杠提示不被误伤，`--sample-out` 的 `expected.schema` 完整；样例仍只生成候选，由人工审查后入库 |
| P1 | 任务奖励只读切片 `AwardInspect` 与基建通知字段 | **已通过离线/门禁/CI 与 Win11 任务页/基建页真机只读**：日常 `claimable=true/section=other`、周常 `claimable=false/section=weekly`、大厅 / 150ms 过渡帧 / 领取弹窗打开 `run-1797929382399-01` 均失败关闭，零点击；基建通知字段有图标 `true` / 无图标 `false`，均零点击。未真机 `Award` 领取、未捕获列表未加载完成帧 |
| P1 | GoalSpec 演进为声明式工作流（条件、重复、人工确认节点） | Schema 校验 + Policy 检查 |
| P2 | 扩展数字孪生字段（每加一个字段，必须先有对应的只读 Inspect 切片） | —— |

## 5. 不做（本阶段）

完全自主的实时战斗；未经确认的源石、理智药、付费操作；承诺识别所有界面；多游戏、多设备、第三方插件；把语言模型的输出当作可信状态。

## 6. 待决定：消耗类授权与 AI 租约

`policy.grant` 对消耗类能力只接受人类签发，并把 grant 绑定到签发时的租约持有者和 epoch；匹配时要求执行方的持有者和 epoch 完全相同。Agent 以 `ai` 身份取得租约，epoch 也不同，所以**按现有规则，人类签发的 `fight:start` 等授权不会对 Agent 生效**。

本次增量不改这条规则，只在校验结果中提示。方案对比、接口草案和测试计划见 [`ADR-008`](ADR-008-ai-consuming-grant.md)（草案，未实现）。可选方向：

- 维持现状：Agent 负责读取、规划和核验，消耗步骤由人类在 GUI / CLI 中执行。
- 新增一种由人类签发、显式绑定 `ai` 租约与 `plan_hash` 的一次性授权。这会改变安全模型，需要单独评审。
