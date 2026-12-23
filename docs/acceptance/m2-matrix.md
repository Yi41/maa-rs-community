# M2 静态语义与测试矩阵

> 事实来源：[`testdata/m2_matrix.json`](../../testdata/m2_matrix.json)。`crates/maa-ipc/tests/observe_ux.rs::m2_matrix_agrees_with_task_append` 会核对矩阵与 `task.append` / `task.catalog` 的实际行为，两者不一致时测试失败。2026-12-22 同步 B1–B6 切片状态：`SanityInspect` 1-7 详情页与大厅只读真机 PASS、`AwardInspect` 任务页只读（含领取弹窗打开 fail-closed）、`InfrastInspect` 通知/无通知字段、`FightStart` hardening 与 CLI 单次复验 + 离线 `FightMissionFailed` 等守卫、`MailInspect` 自然红点只读与 `MailClaim` 未授权 Ask 拒绝。`maa-agent run` 真机执行、低价值普通邮件单次授权领取、任务列表未加载完成帧仍标为未验证。2026-12-22 更新：`InfrastInspect` / `RecruitInspect` / `MallInspect` / `AwardInspect` 已支持从已确认大厅自动只读导航（仅各自 `*:inspect` 点击，零消耗/零领取/零购买/零招募开始；目标页已在前台零点击，异常 fail-closed），真机 `run-1797957296637-01` / `run-1797957236831-01` / `run-1797957258559-01` / `run-1797957278853-01` 均 PASS。

| 任务 | 状态 | 证据 | 阻塞项 |
| --- | --- | --- | --- |
| StartUp | **Verified** | `m1-b-report.md`（Win11 MuMu，122 条 trace） | 冷启动（`start_game_enabled=true`）、切换账号 |
| Award | **Verified** | `m2-award-slice.md`（Win11 CLI 43 条 trace 加 GUI；2026-12-23 普通日常/周常单次复验 `run-1797960090998-01` `completed`、10 条 trace、合成玉 `30990→31490` 普通奖励、无活动/付费入口、`grants=0`）；离线 Mock 矩阵见下 | 非空参数 |
| AwardInspect | **Verified** | [`m2-award-inspect-slice.md`](m2-award-inspect-slice.md)（Win11 任务页只读 PASS：日常 `run-1797920875660-03` `claimable=true`/`section=other`、周常 `run-1797920906648-04` `claimable=false`/`section=weekly`、大厅 `run-1797920831951-01`、150ms 过渡帧 `run-1797920973772-06` 与领取弹窗打开 `run-1797929382399-01` 全部失败关闭，未误判 `claimable=true`，均零点击；`state` 投影 confirmed，`plan` 仅一步只读 `AwardInspect`；2026-12-23 大厅导航只读 `run-1797960051715-01` `claimable=true`、未领奖） | 仅空参数；可从大厅自动只读导航到任务页（异常/未知界面零点击 fail-closed），只回答当前标签；不领取。未验证：列表/按钮未加载完成的精确帧 |
| Mission | **Mapped → Award** | `task.append` 返回 `context.alias_of = "Award"`，不静默改写 | `tasks.json` 中没有 Mission 键 |
| Fight | Unsupported | 静态扫描 87 节点 / 718 边（可执行 83、继承基 6），0 个未解析；[`m2-fight-coverage.md`](m2-fight-coverage.md) | 选关/换队/理智药/碎石/连续代理；通用闭包未实现 |
| FightInspect | **Verified** | `m2-fight-slice.md`（1-7 详情页只读真机 PASS）；B6 复验 `run-1797884821282-02` | 仅空参数 `{}` |
| FightStart | **Verified** | `m2-fight-slice.md` + [`m2-fight-coverage.md`](m2-fight-coverage.md)（B2 人工详情页单次 PASS；B6 自动安全导航至固定 1-7、单次、理智 `60→54` ≤30，`run-1797884544886-01`；**Hardening 复验 `run-1797895561201-01`**：14 trace、6 点击、`EndOfAction` 正向确认后 `ClickCorner`、理智 `84→79`（-6 +1 自然回复）、grant 用后立即 revoke，源石/合成玉/加急/招募许可/信用点不变；2026-12-22 CLI 单次复验 `run-1797933103665-03`：11 trace、4 点击、理智 `182→177`、grant `used_count=4/16` 立即 revoke、有效 grant=0；离线守卫 `fight_slice` 11 tests 含 `PrtsErrorConfirm`、`FightMissionFailed` 真实 OCR 夹具、`AbandonAction`、`OfflineConfirm`、未知弹窗与 `agent_not_ready`，均零后续点击） | 固定 1-7；参数仅 `{}` / `{"max_runs":1}`；不自动重试/吃药/碎石/换队/下一关/连续代理；真机失败/撤退/代理失效弹窗未触发 |
| SanityInspect | **Verified** | [`m2-sanity-slice.md`](m2-sanity-slice.md)（1-7 详情页只读真机 PASS：`run-1797909510422-01`，`117/201`，3 条 trace / `action=null`，零点击；大厅只读真机 PASS：`run-1797947120868-01`，`201/201`，`sanityLayout=lobby`，3 条 trace / `action=null`，零点击；`maa-agent state` 投影 `observed`，`plan --goal examples/agent/spend-sanity.json` 解除阻塞） | 仅空参数；仅 1-7 详情页或大厅，其他界面 fail-closed；`maa-agent run` 未在真机执行，Agent 未执行 `FightStart`；人类 CLI 单次 grant 已真机验证 |
| Recruit | Unsupported | 静态扫描 43 个节点 | 招募位、许可、标签策略；通用闭包未实现 |
| RecruitInspect | **Verified** | `m2-recruit-slice.md`（标签选择页只读真机 PASS；大厅自动只读导航 `run-1797957236831-01`；2026-12-23 复验 `run-1797960214149-01` / `run-1797960409814-01`，4 条 trace、2 次导航点击、零招募点击） | 仅空参数 `{}` |
| RecruitStart | **Verified** | `m2-recruit-slice.md`（普通标签单槽位单次真机 PASS，许可 `47→46`；2026-12-23 自然槽位 1/2 均含稀有标签“新手”，`run-1797960426758-01` 在 `RecruitTags` `blocked_node / rare_tag_manual_review`、零点击、`accepted=0`、`grants=0`、许可 `53→53` 不变，未刷新/未加急） | 高资/资深/稀有/加急/刷新 fail-closed；M3 离线：daemon `policy.json` 每日许可账本（单 run 1 次、每日 ≤2、持久化），普通标签仅推荐不点芯片，9h 控件不点击/待自然验证；自然无稀有标签槽位待复验授权单次 |
| Infrast | Unsupported | 静态扫描 47 个节点 | 设施、干员排班；`InfrastShift` / `custom_infrast` 未实现 |
| InfrastInspect | **Verified** | `m2-infrast-slice.md`（基建概览只读真机 PASS；通知字段：有图标 `run-1797921085626-08` `notificationVisible=true` / `notificationScore=0.95389`，无图标 `run-1797930301012-03` `notificationVisible=false` / `notificationScore=0.198393`，均 1 条 trace `action=null`、零点击；`state` 中 `infrast.notification_visible` observed） | 仅空参数；干员/换班/生产房间多目标 `unsupported_feature`；支持从大厅自动只读导航到基建概览（`run-1797957296637-01`，异常 fail-closed）；计划仍以 `StartUp` 回大厅为前提 |
| InfrastCollect | Implemented（离线 PASS，真机待验证） | `infrast_slice.rs`（无通知零写 `infrast_nothing_to_collect`；有通知严格确认 `InfrastReward` 一键收取面板与 `ItemObtainedIcon` 弹窗，3 次 `infrast:collect` accepted 点击；未授权/未知界面/危险弹窗零点击） | 仅空参数；独立 `infrast:collect`（Ask，不扩大 `infrast:inspect`）；不换班/不用无人机/不删除/不点未知红点 |
| Mall | Unsupported | 静态扫描 45 个节点 | 信用商店购买策略；通用闭包未实现 |
| MallInspect | **Verified** | `m2-mall-slice.md`（信用商店总览只读真机 PASS；2026-12-23 大厅自动只读导航 `run-1797960287351-01` `completed / mall_inspected`，4 条 trace、2 次导航点击、余额 `119/300`、零购买点击） | 仅空参数 `{}`；可从大厅自动只读导航到信用商店（异常 fail-closed）；不购买 |
| MallBuyCredit | **Verified** | `m2-mall-slice.md`（普通材料单次信用点购买真机 PASS，信用点 `679→629`；2026-12-23 复验 `run-1797960365453-01` 普通材料“碳素 ×3”50 信用点 `completed / mall_purchased`、3 条 trace、1 次 accepted 点击、`CreditShop-Bought` 只读终止、grant 立即 revoke `active=0`、信用点 `119→69`、其他资源不变；M1 详情浮层二次复核离线测试 PASS，自然商品详情真机待验证） | 仅信用点安全商品；非信用/付费/加急/刷新 fail-closed |
| Mail | Unsupported | 通用 `Mail` 未实现，拆为 `MailInspect` / `MailClaim` 切片 | 通用闭包未实现 |
| MailInspect | **Verified** | `m2-mail-slice.md`（无红点大厅早退真机 PASS；自然红点 `run-1797947678342-02` 与 2026-12-23 复验 `run-1797959748183-01` 均 `completed / mail_present`，5 条 trace，仅 `Mail` 导航点击 1 次，`ReceiveMail` 只观察 `action=null`、零领取点击，`trace.jsonl==trace.query`） | 仅空参数；支持从大厅自动只读导航到邮箱；不自选邮件、不领取；等待/加载帧契约有限 |
| MailClaim | Implemented | `m2-mail-slice.md`（离线 PASS；无红点大厅早退真机 PASS；自然红点未授权 `run-1797947729634-03` 与 2026-12-23 复验 `run-1797960028632-01` 均在 `ReceiveMail` 被 Ask 拒绝 `policy_approval_required`、零领奖点击、`trace.jsonl==trace.query`；`grants=0`） | 带红点单次人工授权领取待普通低价值邮件补验（唯一未读为 200 合成玉制作组通讯且 `ReceiveMail` 命中“收取所有邮件”，按不领高价值/活动歧义项未授权）；不领高价值/活动歧义项 |

状态定义：**Verified** = 已实现，并有 Win11 真机验收记录；**Implemented** = 已实现，只有离线测试；**Mapped** = 显式别名错误；**Unsupported** = 显式返回 `unsupported_capability`；**Unknown** = 只做了静态扫描。

## Award 离线 / Mock 异常矩阵（`crates/maa-replay/tests/award_matrix.rs`）

| 场景 | 测试 | 期望 |
| --- | --- | --- |
| 有奖励 | `rewards_available_claims_then_finishes` | 完成，点了领取 |
| 无奖励 | `no_reward_finishes_without_claiming` | 完成，没有领取点击 |
| 重复执行 | `repeated_execution_is_deterministic` | 两次决策流完全一致 |
| 弹窗干扰 | `popup_is_closed_before_continuing` | 先关弹窗再领取 |
| 停止 | `stop_at_boundary_sends_nothing_more` | 取消，停止后不再有动作 |
| 断线 | `disconnect_fails_explicitly_with_device_error` | 失败，`capture_failed`，`category=device` |
| 验证状态 unknown | `dispatched_actions_are_never_reported_verified_by_the_engine` | 引擎从不声称"已验证" |

这些都是 fixture 资源加 Mock 帧的**引擎语义**测试，不代表真实游戏界面。

> **M5 多局 Fight（feature/daily-mvp，离线）**：`FightStart` 多局需 daemon 与 Agent 同时显式 `--allow-ai-consuming` + `--allow-ai-multi-run`，并由人类 CLI 签发绑定当前 AI lease/epoch、`plan_id`、`stage=1-7`、`sanity_cost=6`、`sanity_floor` 的短 TTL `fight:start` `count=N`（2..=5）grant；每局独立 run_id + 战后 `SanityInspect` checkpoint，`(grant_id, run_id)` 去重只扣 1。离线测试通过，多局真机与多局失败/Unknown 真机未验证。

> **M6 Daily Orchestrator（feature/daily-mvp，离线）**：`CollectInfrast` 独立 objective 与只读 `InfrastInspect` 分离；日常 DAG 以 `StartUp` 为大厅锚点，`plan` 输出按 capability 独立的 `grant_drafts`（各带 `plan_id`/TTL/资源上限，多局 `fight:start` 需人类单独确认 N）；`run` Report 审计 objectives、grant_id、跳过/暂停/失败与 revoke 状态。离线测试 `crates/maa-agent/tests/daily.rs` 通过；本轮 M1–M6 真机单项与端到端日常链未执行（设备离线），上述历史真机记录不构成本轮验收。
