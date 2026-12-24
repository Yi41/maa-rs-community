# ADR-009: Daily Tasks MVP 安全闭环（Mall 价格 / Fight plan 与理智 floor / Mail OCR / Recruit 9h）

- 日期：2026-12-24
- 状态：**离线修复与跨层测试通过；真机未执行；待独立外部审计**。仅存在于 `fix/daily-mvp-safety-closure`，审计通过前不合 `main`，不将 Daily Tasks MVP 宣称为正式稳定版。
- 审计基线：`1bc52233e8efdfd7026a8fb515d33f15b8b125dd`（`feature/daily-mvp` 原始交付提交，保持可审计不变）。
- 关联：`ADR-008`（AI consuming grant 实验路径）、`docs/STATUS.md`、`docs/ROADMAP.md`、`docs/agent.md`、`docs/acceptance/daily-safety-closure.md`。

## 1. 背景

外部审计发现四项安全边界只存在于 Agent/planner 的善意行为或单元测试假设中，未由 daemon 的最终设备写入执行链强制：

1. `RecordingSurface::execute_input()` 构造 `PolicyRequest` 时 `cost_units: 0.0`；Mall 真实购买以零成本进入 Policy，`daily_budget_denial` / `commit_detailed` 因零成本跳过，每日 ≤100 信用点无法在真实写入链证明。
2. Fight 多局 grant 虽保存 `plan_id`/`sanity_floor` 等字段，但最终 `PolicyRequest` 未携带完整 plan/floor 元数据，`Policy` 最终裁决未绑定当前执行计划与 `SanityInspect` checkpoint；`sanity.current >= cost` 不能替代 `sanity.current >= floor + cost`，floor 主要靠 Agent/planner 执行。
3. `MailClaim` 在 `self.ctx.ocr` 为 `None` 时可能沿旧合成夹具路径继续领取，奖励守卫不完整。
4. `RecruitStart` 未读取/证明 9 小时控件状态，可能依赖游戏默认时长。

本轮不新增业务模块、不扩展功能范围、不重构视觉系统；只把既有安全设计贯彻到最终设备写入边界，并以真实跨层测试证明。

## 2. 决策

### 2.1 Mall：已验证详情价格经内部 proof 进入 Policy 与每日账本

- **可信价格来源**：`MallBuyCredit` 详情验证（普通材料白名单、商品名/现价、CreditPoint 货币图标、BuyIt/售罄/余额复核）完成后，daemon task 仅在 `CreditShop-BuyIt` 设备写时构造 `WriteAuthorization::MallCreditPurchase { product, price }`；导航/观察/Inspect/状态复读不携带该授权，不产生购买消费。该枚举是 daemon task 内部调用参数，不能从 Agent JSON/RPC 传入，Agent 不能自行声明价格。
- **最终设备写校验**：`RecordingSurface::execute_input` 对 `mall:buy_credit` 只接受上述授权，校验 `product` 非空且属于共享 `maa_types::policy::MALL_CREDIT_WHITELIST_PRODUCTS`（13 项普通材料）、`price` 为整数且 `1..=50`；否则 `permission_denied`，不进入设备写。通过后设置 `cost_units = price`、`resource_kind = "credit_points"`、`mall_product`、`mall_currency = "CreditPoint"`、`command_id = task:{run_id}:{task_id}:{seq}`。
- **Policy 最终裁决**：`mall_proof_denial` 拒绝缺失/零/非法成本、非 `task_engine`/非 `MallBuyCredit` 来源、未知/非法商品或货币、单价 >50、以及重复 `command_id`；`daily_budget_denial` 以 `committed + pending + 本次 <= 100` 判断；调用方传入零成本无法绕过。`daily_budget_denial` 对 `cost_units == 0.0` 的购买请求 fail-closed。
- **Reservation / Commit / Rollback**：Policy 在设备写前预留预算并写入 `policy.json`（`mall_pending`、已提交信用点、`mall_credit_commands`、`mall_credit_runs`）。设备写 `Accepted` → 提交该次消费；`Unknown` → 保守提交且不盲目重试；只有明确证明零设备写入的失败才 rollback 清理 pending。同一 `command_id` 不重复扣费；daemon 重启重载 `policy.json`，Agent 重启不能重置每日预算。日切口径沿用 Policy 既有 UTC 日键，不引入本机可随意修改的计时来源。
- **并发**：并发购买在 Policy 锁内按 `committed + pending + 本次 <= 100` 预留，保持既有线性化语义，不超发每日 100 信用点。

### 2.2 Fight：daemon 最终约束人类批准计划与每局理智 checkpoint

- **授权数据**：人类签发的 `fight:start` AI grant 保存 `grant_id`、`capability=fight:start`、AI `lease_holder`、当前 `epoch`、`plan_id`、人类批准的 `plan_hash`、固定 `stage="1-7"`、`sanity_cost=6`、人类批准的 `sanity_floor`、`max_runs`、`count`、TTL；多局 `1<=N<=5`，且必须 daemon `--allow-ai-consuming=true` 与 `--allow-ai-multi-run=true`；单局/Once 继续强制 `count=1`；默认关闭保持。
- **最终设备写验证**：`RecordingSurface` 对 `fight:start` 只接受 task 内部 `WriteAuthorization::FightStart { phase, sanity_current }`，并把任务参数中的 `plan_id`/`plan_hash`/`stage`/`sanity_cost`/`sanity_floor`/`checkpoint_run_id` 作为**不可信候选值**放入 `PolicyRequest`，同时写入 `fight_phase`、当前 lease/epoch、`sanity_current`（仅来源真实 OCR 读数）。Agent 不能通过更换 `task_id`/run_id 或自定义 JSON 成为授权主体。
- **Policy 强制**：`validate_ai_fight_request` 要求 grant 的 `subject=ai`、AI lease/epoch 绑定与当前请求一致；逐项要求 grant 与请求的 `plan_id`、`plan_hash`、`stage=1-7`、`sanity_cost=6`、`sanity_floor`、`max_runs`/`count` 一致且完整；任何缺失/篡改/不匹配 fail-closed。`phase=prepare` 仅用于导航/准备写，不消耗 run；`phase=start` 必须给出有效的 `checkpoint_run_id`。
- **SanityInspect checkpoint**：`SanityInspect` run 完成时，daemon `RecordingSurface` 从该 run 自己的最后一条 `SanityOcr` trace 读取 `currentSanity`（不信任 Agent 任务参数里的理智），记录到 daemon Policy checkpoint，绑定 `run_id`、`plan_id`、`plan_hash`、`lease_holder`、`epoch`、记录时间；TTL 120s，未来时钟偏差超过 5s 或超时即拒绝。`FightStart(phase=start)` 要求 checkpoint 存在、未过期、plan/hash/lease/epoch 与当前 grant/请求一致、`current >= floor + 6`，同时开战前新鲜 OCR 读数存在且 `>= floor + 6` 且等于 checkpoint 读数；上一局 checkpoint 复用或跨 plan/run 复用被拒。
- **run-scoped 预算**：保留 `(grant_id, run_id)` 作为预算去重核心；同一 run 内改变 `task_id`、多次点击、不同设备输入不重复扣；不同 run 每局各扣 1。`Accepted` 提交该局 1；`Unknown` 保守提交该局 1 并立即停止后续局；只有明确零写入失败才允许 rollback；已 Accepted 后游戏内放弃返还理智不退款、不自动追加或续签 grant；revoke、epoch 变化、kill switch 后失效（kill switch 同时清空 checkpoint）。
- **Agent 预检定位**：Validator 要求第一个 `FightStart` 依赖先前 `SanityInspect`，Executor 在缺少可用 grant/`fight_floor`/`checkpoint_run_id` 时零 `task.append`/`task.start` 暂停；这些仅是前置提示，最终强制在 daemon Policy。

### 2.3 MailClaim：奖励 OCR 彻底 fail-closed

- `MailClaim` 在 `ReceiveMail`/`CloseTaskMail*` 领取动作前必须取得当前帧奖励 OCR；`ctx.ocr=None`（未初始化/加载失败）、OCR 调用 `Err`、耗时超过 8000ms、空结果、部分识别（如仅“龙门”）、无法识别、歧义奖励（神秘/随机/概率/盲盒/任选/自选/未知/`???`/替换符）、未知奖励（无明确安全奖励标记）、资源红线（源石/合成玉/加急/加急许可等）、危险按钮（删除/忽略/拒收/丢弃/放弃/销毁/清空/出售/分解）全部返回 `RunStatus::Failed`，在派发任何设备写前发出带明确 `reason_code` 的 `blocked` trace；零点击、无 `mail:claim` 审计/设备写。
- 只有明确识别到安全普通奖励（龙门币/信用点/信用/作战记录/招聘许可/招募许可/家具零件/赤金/技巧概要等安全标记）且无红线/危险按钮/歧义，并经人类明确授权后才允许领取；普通活动安全奖励不因活动属性跳过，但活动属性不能覆盖资源红线。
- 生产执行路径已移除 `ctx.ocr=None` 时自动切换到旧合成夹具的 fallback；旧 synthetic fixture 仅保留在显式测试环境中，且不能为真实 `ctx.ocr=None` 生产路径解锁 claim。

### 2.4 RecruitStart：9 小时状态必须有真实 OCR 证据

- 不重构 OCR/视觉栈、不改模型/阈值、不猜坐标。复用 vendor 资源已有的 `RecruitTimerH`（ROI `[410,195,85,60]`、期望 `09`）与 `RecruitTimerM`（ROI `[575,195,85,60]`、期望 `00`）节点文本契约；task 层克隆任务时清掉冻结 OCR 引擎不支持的 `isAscii`/`withoutDet` 等优化字段，设置 `full_match=true` 与精确期望文本，再通过真实 `recruit_observe` 读取 ROI OCR。
- `recruit_verify_nine_hour_timer` 要求 `RecruitTimerH` 与 `RecruitTimerM` 的 normalized OCR 结果各自**恰好一行**且分别精确等于 `09` 与 `00`；OCR 缺失/失败、空结果、多行、非 9h（如 `08`/`30`）均在任何 `recruit:start` 设备写前拒绝并零点击。通过后返回 `WriteAuthorization::RecruitNineHourVerified { hour, minute }`，仅该 proof 可使 `RecordingSurface` 为 `recruit:start` 写 `recruit_time_verified=Some(true)`。
- Policy `recruit_time_denial` 对 AI 上下文（`lease_holder=="ai"` 或 `actor_kind=="ai"`）的 `recruit:start` 要求 `recruit_time_verified == Some(true)`，否则 `recruit_nine_hour_unverified`；人类/无 AI 上下文 legacy policy projection 保持原行为，但真实设备写仍由 `RecordingSurface` 强制内部 proof，Agent JSON 无法伪造。
- `RecruitInspect` 只读路径不要求 timer 证据，继续可用。**当前只有离线生成 fixture 与 vendor ROI 契约证据，真机 9 小时样本未验证；不得宣称已真机确认 9h。**

## 3. 后果与限制

- 正向：Mall 实际花费、Fight 人类批准计划与 floor、Mail 奖励安全性、Recruit 9h 时长均不再依赖 Agent/planner 善意；跨层测试使用真实 `Core`/`Surface`/`Policy`/task 调用链与真实 vendor OCR，而非只 mock 一个已正确的 `PolicyRequest`。
- schema：`GrantRequest` 新增可选 `plan_hash`、`PolicyStatus` 暴露对应可选字段，生成 `schemas/grant-request.schema.json` 与 `schemas/policy-status.schema.json` 并同步 `hash-manifest.json`；未修改 `NodeTrace`/核心 schema 必填字段、JSON-RPC 方法名或 `rpc.discover`，未修改冻结 schema 语义（仅新增可选字段）。
- 真机边界：本轮无可用 ADB/MuMu 游戏实例，不安装驱动、不修改系统、不伪造设备/截图/trace、不创建真实消耗 grant、不购买/招募/领取/开战；真机单项与端到端验证均为待执行。真机 9h 样本、自然商品详情、自然邮件/活动奖励、多局 Fight 与 Unknown 仍待验证。
- 外部审计：修复仅位于 `fix/daily-mvp-safety-closure`，原始 `feature/daily-mvp` 保持 `1bc5223` 不变；审计通过前不合 `main`。