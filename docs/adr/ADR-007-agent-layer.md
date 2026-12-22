# ADR-007：目标驱动 Agent 层（`maa-agent`）——可行性评估与总体框架

- 状态：**框架已搭建并通过 Win11 离线测试与只读真机 `state` / `plan` 验证（真机未执行 `run`）**；对应《产品愿景与发展建议》中的"自然语言日常管家 MVP"。
- 非官方社区重写，AGPL-3.0。本 ADR 不把任何概念功能描述为现有能力。

## 1. 可行性评估

| 愿景能力 | 结论 | 依据（现有底座） | 缺口 |
| --- | --- | --- | --- |
| 自然语言日常管家（MVP） | **可行，本 ADR 落地框架** | Policy 内核（Ask、预算、TTL、撤销、kill switch）；`TASK_POLICY_METADATA` 的 `consuming/irreversible`；`*Inspect` 把识别结果写进 `NodeTrace.observation.params`，带 run/seq/帧/时间/分数；MCP 网关已能承载 LLM | **理智没有只读读取**：`FightInspect` 不读理智，只有 `FightStart` 开战前的守卫会读，且该读数只是战前值、不投影为 `sanity.current`；"保底理智"无法事前保证，`spend_sanity` 直到只读 `SanityInspect` 出现前保持 blocked（见 §4 P0-1） |
| 账号数字孪生 | **部分可行**：只覆盖已有 Inspect 能读出的少数字段 | 本 ADR 的 `AccountState` 已经带来源、时间、置信度和 Confirmed/Observed/Stale/Unknown 状态 | 干员、养成、库存、活动商店没有任何读取切片 |
| 预算 / 禁区 / 审批 | **可行** | 复用 daemon 的 `policy.grant`（AI 不能自批）；Agent 只生成授权草案 | —— |
| Trace 自动诊断与回归样例 | **可行，已有底座** | `trace.query` 的 `diagnostic/failure`、`xtask replay`、诊断包 | 自动生成回归样例尚未实现 |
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
| 3 | 状态 | 从已完成的 `*Inspect` 运行投影；失败运行忽略；超出新鲜窗口标 `Stale` 并视为未知；两次独立运行看到同值才是 `Confirmed`。`FightStart` 的 `FightSanityGuard.currentSanity` 是**开战前读数**，不投影为 `sanity.current`；`FightStart.produces_facts` 不含理智事实，只有未来只读 `SanityInspect` 可以产出 `sanity.current` / `sanity.max` | "看见了什么 / 确认了什么 / 不知道什么"分开；防止把战前读数误当作战后当前理智 |
| 4 | 未知状态 | 事前未知：步骤标 `blocked` 并写明原因；运行时未知：执行器 `Paused`，**从不猜** | 文档 §5.3 的硬要求 |
| 5 | 审批 | 消耗型、不可逆或 daemon 默认 Ask 的步骤生成 `policy.grant` 草案（`subject=ai`、`time_window`、count = 步数）；**由人类执行**，Agent 不能执行 | daemon 已禁止 AI 调用 `policy.grant` |
| 6 | 执行身份 | `owner=ai` 租约，从不带 `expected_epoch`；人类持有租约时 `lease_held` 直接停 | AI 永远不接管人类 |
| 7 | 执行门槛 | `--approve <plan_hash>`；run 时重新采集状态并重新规划，hash 不一致就拒绝（状态在预览后变了） | 防止"批准 A，执行 B" |
| 8 | 判定 | 只有运行完成**且**带有该任务自己的成功原因（如 `mall_purchased`）才算 Achieved；资源变化只有在**新的一次观测**中被看到才算已核验。`FightStart` 完成后没有新的理智观测时 `resource_verified=false`，且执行器不会自动继续下一局 `FightStart` | 不把"动作已下发"当成"目标达成"；消费后无新观测不得自动复耗 |
| 9 | 停止条件 | kill switch、依赖未满足、运行时条件未知、Policy 拒绝、失败、超时（会发 `task.stop`）、需审批的步骤未达成 | 宁可停下也不盲目继续 |

## 3. 框架

```
GoalSpec ──▶ AccountState ──▶ plan() ──▶ validate() ──▶ 人类审查 plan_hash + 授权草案
 (LLM 填写)   (trace 投影)     (确定性)    (硬检查)              │
                                                               ▼
           report ◀── verify() ◀── checkpoint 重新投影 ◀── execute()（owner=ai，逐步）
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
| **P0-1** | 只读的大厅理智 Inspect 切片（读 `currentSanity/maxSanity`，零点击） | 真机通过；接上后 `spend_sanity` 不再被阻塞。在此之前 `FightStart` 的 `currentSanity` 一律不投影，`sanity.current` 保持 Unknown/Stale、`spend_sanity` 保持 blocked |
| P0-2 | Win11 编译并跑通 `maa-agent` 测试；真机只读运行 `state` / `plan --goal examples/agent/daily-safe.json` | 离线全量测试通过；真机只读计划验证 Ask/blocked 语义（未执行 `run`） |
| P0-3 | MCP 只读工具 `maa_agent_plan`（只预览，不执行） | 模型能自己把自然语言转成 GoalSpec 并拿到计划 |
| P1 | 失败自动生成回归样例（复用 `xtask replay`） | —— |
| P1 | GoalSpec 演进为声明式工作流（条件、重复、人工确认节点） | Schema 校验 + Policy 检查 |
| P2 | 扩展数字孪生字段（每加一个字段，必须先有对应的只读 Inspect 切片） | —— |

## 5. 不做（本阶段）

完全自主的实时战斗；未经确认的源石、理智药、付费操作；承诺识别所有界面；多游戏、多设备、第三方插件；把语言模型的输出当作可信状态。
