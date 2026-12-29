# ROADMAP：未做清单与前置条件

本页只写**还没做完的事**。已完成与已验证的内容不在本页，见 [`STATUS.md`](STATUS.md)。

**说明**：本页不承诺时间表。条目按「不做会卡住什么」排序，不按工作量排序。每条都写清**前置条件**与**验收方式**——没有验收方式的条目不进本页，避免变成 wishlist。

## 0. 里程碑坐标

| 里程碑 | 范围 | 状态 |
| --- | --- | --- |
| M0 | 工程骨架 + 资源 / 识别底座 | 已关闭（[`acceptance/m0-report.md`](acceptance/m0-report.md)） |
| M1-A | 核心引擎 + `StartUp` 真机闭环 | 已关闭（[`acceptance/m1-a-report.md`](acceptance/m1-a-report.md)） |
| M1-B | 最小 GUI 真机验证 | 已关闭（[`acceptance/m1-b-report.md`](acceptance/m1-b-report.md)） |
| M2 | 日常任务覆盖 + `Award` 切片 | 主体切片已验证：`Award`、`AwardInspect`（含领取弹窗 fail-closed）、`SanityInspect`（1-7 详情页 + 大厅只读）、`FightInspect` / `FightStart`（固定 1-7 + hardening + CLI 单次 grant 复验 + PC `1269×713`）、`RecruitInspect` / `RecruitStart`（单槽位）、`MallInspect` / `MallBuyCredit`（单次）、`InfrastInspect`（含通知/无通知字段）、`InfrastCollect`（PC `1269×713` 单轮 `6→2`）、`MailInspect`（自然红点只读）与未授权 `MailClaim` Ask 拒绝均已在 Win11 真机验证，证据见 [`acceptance/`](acceptance/)；普通低价值邮件单次授权领取与上游聚合任务名完整闭包待补/保持 `unsupported`（v0.2.0 显式切片进展见下方 v0.2.0 行与 [`STATUS.md`](STATUS.md)） |
| P0-SEC | 写一致性与安全边界 | 已完成（[`acceptance/p0-write-consistency.md`](acceptance/p0-write-consistency.md)） |
| P1 | MCP 网关 + Policy | 主体已完成；loopback HTTP/SSE 已实现离线 PASS（见 [`STATUS.md`](STATUS.md) §4），部分真机项待补 |
| P2 | 工程化 / 可复现构建 / 合规 | 主体已完成；Windows 便携发行包与 GitHub Release 工作流已就绪（`v0.1.0` 已发布），真机 OCR 黄金样例已固化并接入 `xtask replay --ocr` / `xtask ocr-golden`；macOS、代码签名与自动更新未做 |
| v0.2.0（`feat/pc-full-daily-closure`） | PC 原生全栈 + 日常/基建/自动化扩展 | 进行中：PC Window Surface、`ViewportTransform` 多分辨率归一化、loopback HTTP/SSE、Windows 便携发行包、`GenericFight` / `InfrastShift` / `DailyRun` / `RecruitAuto` / `MallAuto` / `Annihilation` / 本地定时与 Webhook 均已实现并离线通过（见 [`STATUS.md`](STATUS.md)）；**v0.2.0 新增切片的自然真机端到端复验待完成** |

## 1. 任务覆盖（M2 之后的最大缺口）

### 1.1 `Fight`（上游通用闭包）

- **已完成**：`FightInspect`（`fight:inspect`）与 `FightStart`（`fight:start`）**固定 1-7 自动安全导航 + 单关单次最小切片**已真机 PASS（B2 人工停在详情页单次；B6 自动导航 `CloseAnno → TerminalDefault → GoLastBattle`；**Hardening** 合并两份只读审计修复返回阶段仅正向 `EndOfAction` 确认才 `ClickCorner`、严格费用/理智/关卡解析、模板白名单、`CloseAnno` 单 run 最多 1 次、`StartButton2` preDelay 重抓帧、`max_runs=1` 与消耗类 grant 绑定 lease/epoch；真机复验 `run-1797895561201-01` 14 trace、6 点击、理智 `84→79`（-6 +1 自然回复），源石/合成玉/加急/招募许可/信用点不变，grant 用后立即 revoke；见 [`acceptance/m2-fight-coverage.md`](acceptance/m2-fight-coverage.md) 与 [`acceptance/m2-fight-slice.md`](acceptance/m2-fight-slice.md)）。`FightStart` 默认 Ask，失败/未知弹窗/吃药/碎石/换队/连续代理均 fail-closed。
- **剩余目标**：上游通用 `Fight` 仍**未实现**（`task.catalog` 显式 `unsupported` / `task:consuming`）；需补齐跨章节/活动选关导航、完整 `Fight` 闭包、换队、真机失败/撤退/代理失效验证与受控失败重试。已完成离线整帧守卫（`PrtsErrorConfirm`、`FightMissionFailed` 真实 OCR 夹具、`AbandonAction`、`OfflineConfirm`、未知弹窗、`agent_not_ready`，均零后续点击、不自动重试）；2026-12-22 CLI 单次 grant 复验 `run-1797933103665-03` 已真机通过（`182→177`、4 次点击、grant 用后 revoke）。Hardening 后置 TODO：Unknown 执行结果持久化、非 1280×720 ROI 缩放、`GoLastBattle` 文案变体、Policy 红线节点结构化分类；`FIGHT_NAV_SETTLE_MS=1800ms` 为过渡方案，后续改为状态确认轮询。
- **前置条件**：`Fight` 完整闭包资源扫描（见 [`acceptance/m2-fight-coverage.md`](acceptance/m2-fight-coverage.md)）；`Swipe` 在上游的 `specialParams` 变体核对；真机失败/撤退/代理失效弹窗仍需自然出现或受控样本后补验。理智药/碎石、自动换队与连续代理继续维持硬红线，永不 `auto_allow`；若未来支持自动用药/碎石策略需单独安全评审。
- **验收**：固定 1-7 自动导航单次 + hardening + 离线守卫已由 `acceptance/m2-fight-coverage.md` 记录；通用闭包还需真机补验失败/撤退/代理失效与选关路径落到明确 `reason_code`，并维持异常弹窗拦截与 `task.catalog` 口径一致。
- **风险**：战斗内识别对帧率与动画时序敏感，可能需要「等待 / 重试」语义扩展；本轮不扩失败/撤退/受控重试/M3/PC/Video。

### 1.2 `Recruit`（公开招募）

- **已完成**：`RecruitInspect`（`recruit:inspect`）与 `RecruitStart`（`recruit:start`）**单槽位最小切片**已真机 PASS（[`acceptance/m2-recruit-slice.md`](acceptance/m2-recruit-slice.md)）：`RecruitInspect` 2026-12-22 起支持从大厅经公开招募总览与安全槽位导航到标签页（`run-1797957236831-01`，2 次导航点击，零招募点击）；标签选择页只读识别 5 个普通标签与推荐组合，`RecruitStart` 默认 Ask、人工 session 授权后仅点击 `RecruitConfirm` 蓝勾 1 次完成单槽位确认；高资/资深/稀有标签、加急、刷新确认/耗尽、未知弹窗与付费/消耗红线均 fail-closed。2026-12-23 复验 `RecruitInspect` `run-1797960214149-01` / `run-1797960409814-01` 从大厅只读导航成功；自然槽位 1/2 均含稀有标签“新手”，`RecruitStart` `run-1797960426758-01` 在 `RecruitTags` 以 `rare_tag_manual_review` 零点击 fail-closed，未刷新/未消耗许可（`53→53`）；普通标签单次授权开招仍以 2026-12-22 真机 PASS 为准，待自然无稀有标签槽位再复验。2026-12-23 M3 日常收口（离线）：daemon Policy 持久化每日许可账本（每 run 最多 1 次、每日最多 2 张、重启不重置），普通标签仅按内置优先级前 3 推荐，高资/资深/稀有标签 fail-closed，不加急不刷新；标签芯片保持不点击。**M7 安全闭环（离线）**：`RecruitStart` 在任何设备写前必须通过 vendor `RecruitTimerH`/`RecruitTimerM` ROI 严格 OCR 证明恰为 `09`/`00`（无可靠证据/OCR 失败/非 9h 均零写），`RecruitInspect` 只读不受影响；真机 9h 样本尚未验证。
- **剩余目标**：上游通用 `Recruit` 仍**未实现**（`task.append` 显式 `unsupported_capability` / `task:consuming`）；需补齐多槽位循环、自动选标签与组合策略、计时调节、刷新策略、加急/停止招募与招募完成领取流程。
- **前置条件**：标签 combo 规则表与稀有标签二次保护；许可/加急/刷新等消耗边界单独评审；OCR 对上游 `ocrReplace`、计时/许可数量字段的受控支持评估（冻结 OCR 视觉栈不随任务改动）。
- **验收**：单槽位真机 PASS 已由 `acceptance/m2-recruit-slice.md` 记录；通用闭包还需真机覆盖多槽位选择、标签组合与计时、候选耗尽/加急拦截落到明确 `reason_code`，并维持硬红线永不 `auto_allow`。
- **风险**：自动选标签与刷新策略会消耗稀缺刷新/许可资源，必须保持默认 Ask 与人工显式授权边界。

### 1.3 `Infrast`（基建）

- **已完成**：`InfrastInspect`（`infrast:inspect`）真机只读 PASS（[`acceptance/m2-infrast-slice.md`](acceptance/m2-infrast-slice.md)）；`InfrastCollect`（`infrast:collect`）Win11 PC `1269×713` 单轮收取 `6→2` 真机 PASS（[`acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md`](acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md)），`a1d223b` 已补齐多分类收取与 toast 消散后复检（离线 PASS）；v0.2.0 `InfrastShift` 离线排班引擎、`custom_infrast` / 一图流 JSON 导入、`243`/`153`/`252`/`333` 布局、多班次轮转持久化、心情阈值宿舍轮换、前后置 `AccelerateRoom` 无人机加速与只读零点击预演 `infrast.preview_shift` 已实现并离线 PASS（详见 [`STATUS.md`](STATUS.md) §2）。
- **剩余目标**：
  - 上游聚合任务名 `Infrast` 仍保持 `unsupported`（不静默降级）。
  - **自然真机复验**：PC / MuMu 上验证 `InfrastCollect` 多分类全清（无 toast 遗漏）与 `InfrastShift` 真机房间 OCR、干员选择/确认与换班链路（含异常弹窗零点击退回）。
- **前置条件**：连接真机客户端，准备可复核的社区排班 JSON 与预演确认结果；先只读执行 `infrast.preview_shift`，再在人工确认下授有界 `infrast:collect` 权限。
- **验收**：真机留存 `trace.jsonl` 与换班前后房间/心情截图，无误撤训练室干员、无意外资源变动，回写 `docs/acceptance/` 并更新 [`STATUS.md`](STATUS.md)。
- **风险**：干员名 OCR 依赖字体渲染一致性，误触换班/收获链会影响基建产出与心情，必须保持低置信度与未知界面零点击 fail-closed。

### 1.4 `Mall`（信用商店）

- **已完成**：`MallInspect`（`mall:inspect`）与 `MallBuyCredit`（`mall:buy_credit`）**信用商店最小切片**已真机 PASS（[`acceptance/m2-mall-slice.md`](acceptance/m2-mall-slice.md)）：总览页只读信用点/商品/购买按钮/售罄/信用不足状态，零点击；`MallBuyCredit` 默认 Ask、人工 session 授权后仅对普通商品“聚酯”单次点击 `CreditShop-BuyIt`，信用点 `679→629`，源石/合成玉/凭证/付费/加急/刷新与未知弹窗均 fail-closed；`MallInspect` 2026-12-22 起支持从大厅自动只读导航（含已确认的信用交易所页签，`run-1797957258559-01`，2 次导航点击，零购买点击）。2026-12-23 复验 `MallInspect` `run-1797960287351-01`（余额 119、2 次导航点击）与单次授权 `MallBuyCredit` `run-1797960365453-01`（普通材料“碳素 ×3”50 信用点，`completed / mall_purchased`、3 条 trace、1 次 accepted 点击、`CreditShop-Bought` 只读终止、grant 立即 revoke `active=0`、信用点 `119→69`），理智/源石/合成玉/招募许可/加急未变。
- **剩余目标**：上游通用 `Mall` 仍**未实现**（`task.append` 显式 `unsupported_capability` / `task:consuming`）；商品详情步骤已补齐（白名单普通材料、价格 ≤50、CreditPoint 货币复核、加急/付费/刷新/未知 fail-closed，离线测试 PASS），仍需在自然商品详情上补真机证据；**M7 安全闭环（离线）**：已验证详情价格经 task 内部 proof 进入 `RecordingSurface`/Policy，按 `committed + pending + 本次 ≤100` 预留并持久化每日账本（单件 ≤50、`command_id` 幂等、Accepted/Unknown 提交、明确零写失败才 rollback，重启保持），通用多物品循环购买仍待后续模块。
- **前置条件**：`CreditShop-DiscountOcr` / `CreditShop-ProductName` 等特殊 OCR 字段评估（冻结 OCR 视觉栈不随任务改动）；刷新/加急等消耗边界单独评审；避免误买加急许可/招聘许可等高价值或敏感商品。
- **验收**：单次信用点购买真机 PASS 已由 `acceptance/m2-mall-slice.md` 记录；通用闭包还需真机覆盖多商品筛选、购买清单与刷新/不足拦截落到明确 `reason_code`，并维持非信用/付费硬红线永不 `auto_allow`。
- **风险**：自动选品与刷新会消耗稀缺信用/刷新资源，必须保持默认 Ask 与人工显式授权边界。

### 1.5 `Mail`（邮件）

- **待补验**：带红点可领普通低价值邮件下的**单次人工授权 `MailClaim`**。已完成真机只读与拒绝路径：无红点大厅早退 PASS；2026-12-22 自然红点下 `MailInspect` `run-1797947678342-02` 只读命中 `mail_present`（5 条 trace、1 次导航点击、`ReceiveMail` 仅观察、零领取点击）；未授权 `MailClaim` `run-1797947729634-03` 在 `ReceiveMail` 被 Ask 拒绝（`policy_approval_required`、2 次导航点击后零领奖点击、`trace.jsonl==trace.query` 9 行）；2026-12-23 复验 `MailInspect` `run-1797959748183-01`（`completed / mail_present`、5 条 trace、1 次导航点击）与未授权 `MailClaim` `run-1797960028632-01`（`failed / action_failed` 于 `ReceiveMail`、`policy_approval_required`、`grants=0`、零领奖点击）。唯一未读仍为“制作组通讯#72期奖励发放”（200 合成玉）且 `ReceiveMail` 命中“收取所有邮件”会一次领取全部可领邮件，按“不领活动歧义/高价值项”与“源石/合成玉/加急必须不变”约束未签发 grant，故普通低价值邮件单次授权领取仍待补验。**M7 安全闭环（离线）**：`MailClaim` 在奖励 OCR 缺失/初始化失败/OCR 失败/超时/空结果/部分识别/未知/歧义/源石/合成玉/加急/删除/忽略时彻底 fail-closed（零点击、无 `mail:claim` 审计/设备写），移除生产路径无 OCR 合成夹具 fallback；真实任务路径与 replay 测试离线 PASS，真机未验证。见 [`acceptance/m2-mail-slice.md`](acceptance/m2-mail-slice.md)。
- **验收**：出现普通低价值可领邮件时真机补验并回写 `docs/acceptance/m2-mail-slice.md`；记录理智/源石/合成玉/加急/招募许可/信用点前后值，源石/合成玉/加急不变；结束后确认 grant 已消费或显式撤销、无残留。不主动制造邮件、不领活动歧义/高价值项。

## 2. Runtime Surface 与跨平台

### 2.1 PC Window Surface（已合入 `main`）

- **状态**：已合入 `main` 并完成 Win11 PC 原生客户端（`1269×713`，`foreground_only`）全栈验收（`0 P0 / 0 P1 / 0 P2`，见 [`acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md`](acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md) 与 [`STATUS.md`](STATUS.md) §7）；原 PoC 分支已归档为 tag `archive/pc-surface-poc`。
- **剩余可选增强**：
  - MuMu 12 **后台双轨复验**（验证 `adb` 后台路径与 PC `foreground_only` 路径回归无漂移）。
  - PC 原生客户端下对 v0.2.0 新增切片（`RecruitAuto` / `MallAuto` / `Annihilation` / `InfrastShift` 房间 OCR / `InfrastCollect` 多分类全清）的真机 E2E 复验。
- **前置条件**：具备在线 Win11 PC 原生客户端与/或 MuMu 12 实例、可观察的自然样本；严禁伪造设备或截图。
- **验收**：每项新增切片留存 `run_id`、`trace.jsonl` 与关键资源前后对照，确认授权用后撤销（`active_grants=0`），并回写 `docs/acceptance/`。

### 2.2 VideoSurface（仅预留接口）

- **目标**：从视频 / 投屏帧源驱动识别与动作回放。
- **前置条件**：`FrameSource` 时间戳与去重语义；无输入通道时的「只观测」模式。
- **验收**：离线视频跑通一次完整回放并输出 trace。

### 2.3 多分辨率归一化（已实现，待更多真机尺寸复验）

- **状态**：`ViewportTransform` / `FrameScale` 与离线多分辨率测试（`1600×900` / `1920×1080` / `2560×1440` / `21:9` 黑边检测）已实现通过，真机已验 `1280×720` 与 PC `1269×713`（见 [`STATUS.md`](STATUS.md) §7）。
- **剩余验收**：在 `1600×900` / `1920×1080` / 带黑边比例的真机窗口各跑通一次 `StartUp` 或核心检查，核对识别分数不低于 720p 基线。

### 2.4 macOS / Linux 真机

- **前置条件**：macOS 上 OpenCV / ORT 链接与 Tauri 打包；Linux 上的模拟器连接方案（当前只有 Mock）。
- **验收**：macOS 至少构建 + Mock 跑通；Linux 有真实设备路径或明确「仅 Mock」结论写入 `STATUS.md`。

### 2.5 `StartUp` 冷启动（`start_game_enabled=true`）

- **前置条件**：模拟器或 PC 客户端侧启动 App 权限与冷启动路径评审。
- **验收**：在真机从关闭状态启动游戏并稳定抵达大厅，回写 `docs/acceptance/`。

## 3. 识别与可复现

### 3.1 更多上游算法 / 动作

- **未实现**：`PaddleCharOCR`、`resource/onnx/*.onnx`、`highResolutionSwipeFix=true` 的完整语义、`specialParams` 额外值。
- **前置条件**：逐个评估能否在不改视觉栈的前提下用现有能力近似（`unsupported_feature` → 支持）。
- **验收**：每项都要有离线 fixture + 真机一次。

## 4. 协议与 AI 接入

### 4.1 loopback HTTP / SSE 传输（已实现，离线 PASS）

- **状态**：已在 `crates/maa-ipc/src/http/` 实现（`POST /rpc`、`GET /health`、`GET /events`，含回环 Host/Origin 校验、常量时间鉴权、限流、连接上限与 slowloris 超时防护），`crates/maa-ipc/tests/http_sse.rs` 5 tests PASS（见 [`STATUS.md`](STATUS.md) §4）。
- **剩余项**：如需面向外部 MCP HTTP/SSE 客户端正式开放，需补齐独立安全评审与真实客户端联调记录。

### 4.1a Agent 层

- **只读切片已验证**：`SanityInspect`（1-7 详情页 `117/201` + 大厅 `201/201`，均零点击）、`AwardInspect`（日常有奖励 / 周常无奖励 / 大厅 / 150ms 过渡帧 / 领取弹窗 `run-1797929382399-01` 全部符合预期，异常场景 fail-closed，零点击）、`InfrastInspect` 通知字段（有通知 `true` / 无通知 `false`，均零点击）、`MailInspect` 自然红点 `mail_present` 只读、未授权 `MailClaim` Ask 拒绝、MCP 只读 Agent 工具（真实 stdio 冒烟）、`diagnose` 分类与成功对比，已通过离线/门禁/CI 与 Win11 只读验证。**未验证/待补**：`maa-agent run` 未在真机执行，Agent 未执行 `FightStart` / `Award` / `MailClaim` / `MallBuyCredit` / `RecruitStart`；未捕获任务列表/按钮未加载完成的精确帧；普通低价值邮件单次授权领取待补验；Agent 使用 `ai` 租约不能复用人类租约下签发的消耗类 grant（lease/epoch 绑定不变；人类 CLI 单次 grant `FightStart` 已真机验证）。
- **大厅只读导航已补**：`InfrastInspect` / `RecruitInspect` / `MallInspect` / `AwardInspect` 可从已确认大厅自动只读导航（各自 `*:inspect` 能力，零消耗/零领取/零购买/零招募开始；目标页已在前台零点击，异常 fail-closed）。真机 `run-1797957296637-01` / `run-1797957236831-01` / `run-1797957258559-01` / `run-1797957278853-01` 均 PASS；离线 `crates/maa-ipc/tests/inspect_nav.rs` 9 tests PASS。计划仍以 `StartUp` 回大厅为前提；`SanityInspect` 仍要求 1-7 详情页或大厅。
- **AI 执行消耗动作**：ADR-008 **实验实现，默认关闭**（[`adr/ADR-008-ai-consuming-grant.md`](adr/ADR-008-ai-consuming-grant.md)）；默认仍由人类主导执行，默认仍由人类主导执行，AI 只规划 / 核验 / 诊断，消耗型任务保持 Ask 并绑定 lease/epoch。实验路径需 daemon 与 `maa-agent run` 同时显式 `--allow-ai-consuming`，由人类 CLI 为当前 active AI lease/epoch 签发短 TTL/小预算 grant（`subject=ai`），用后立即 revoke；AI 不能自批，人类优先，换 epoch/租约/kill switch 即失效，硬红线不变。**2026-12-23 真机单次固定 1-7 `FightStart` PASS**（`run-1798023537233-12`，理智 `201→195`，`grant-1798023525523471900-62` `used_count=1/1`，用后 revoke active=0）。**M5 多局扩展（feature/daily-mvp，仅离线）**：新增独立默认关闭 `--allow-ai-multi-run`（daemon + agent 双开关），`fight:start` 受控 run-scoped `count=N`（2..=5，绑定 `plan_id`/1-7/cost6/floor/短 TTL），每局独立 run_id + 战后 `SanityInspect` checkpoint，同 `grant_id+run_id` 跨 task/点击只扣 1；未做多局真机验证。`Award` 为低风险奖励领取（非消耗型），`source=task_engine` 的 `input:tap/swipe` 保持 AutoAllow。

### 4.2 Policy / 无人值守真机收尾

- **现状**：Policy 的 P0-SEC 真机验证已在 Win11 通过（人类 lease 拒直写、CoopGrant、硬红线、预算、审计、kill switch，见 [`acceptance/p0-write-consistency.md`](acceptance/p0-write-consistency.md)）；无人值守自动化仍仅离线 2 + 2 例通过，默认全部关闭，真机未验证。
- **前置条件**：干净端口环境；确认是否需要真机验证定时 / 通知 / ADB 自愈。
- **验收**：在真机跑完无人值守自动化相关项并补入验收文档。

### 4.3 子串 / 正则式任务参数

- **现状**：`Award` 只接受空参数 `{}`；`StartUp` 冷启动与切号未验证。
- **前置条件**：参数校验与 schema 扩展；未知参数的显式 `unsupported` 语义保持。
- **验收**：非空参数任务真机跑通，未知参数仍被拒绝。

## 5. 交付与分发

### 5.1 代码签名与自动更新

- **现状**：Windows 便携发行包流水线（`.github/workflows/release-windows.yml`）已就绪并发布 `v0.1.0`（含 `maa-rs-windows-x64.zip`、`SHA256SUMS.txt` 与 clean-PATH 冒烟测试，见 [`STATUS.md`](STATUS.md) §8）；**代码签名与自动更新仍未实现**。
- **前置条件**：确定证书/签名托管方案（如 EV/OV 或开源项目签名服务）；完成 AGPL-3.0-only 下自动更新分发义务复审。
- **验收**：签发带有效 Authenticode 签名的 release 包并通过 `Get-AuthenticodeSignature` 与哈希校验；自动更新支持回滚与校验失败拒装。

### 5.2 文档站 / 在线索引

- **现状**：只有仓库内 Markdown。
- **前置条件**：确认是否需要站点；避免与 AGPL 分发义务冲突。
- **验收**：文档站链接全部可达，且与仓库内文档同源。

## 6. 明确不做（Non-goals）

写在这里是为了避免反复讨论：

1. **不做与原版 MAA 的功能等价替代**：覆盖范围永远跟随实际实现，不做「1:1 复刻」承诺。
2. **不做绕过反作弊 / 规避服务条款的能力**：不注入游戏进程、不改客户端、不做内存读写。
3. **不重新实现识别算法**：视觉栈冻结在 `MatchTemplate` + `OcrDetect`（PP-OCRv6），不训模型、不调参。
4. **不分发上游资源**：`vendor/` 与完整 `resource/` 不入库；仓库只保留必要的离线测试夹具。
5. **不为了跑通而静默降级**：不认识的节点 / 算法 / 参数 / 动作一律显式 `unsupported_*`。
6. **不在 hosted CI 里跑真机**：MuMu / ADB / GUI 交互 / PC 窗口不进 GitHub Actions。
7. **不做 AI 接管人类的能力**：AI 永远不能抢占人类租约、不能运行时提权；kill switch 保持无需租约且幂等。

## 7. 怎么加条目

新增一条需要同时给出四件事，否则不进本页：

1. **目标**：做完之后能做什么（可观察的行为）。
2. **前置条件**：缺什么就做不了（资源 / 协议 / 环境 / 评审）。
3. **验收方式**：用什么命令、在什么环境、看什么输出。
4. **风险**：合规、稳定性或维护成本上的已知代价。

状态变化后回写 [`STATUS.md`](STATUS.md)，本页删除对应条目。

### 8.1 v0.2.0 新增切片自然真机端到端复验清单

- **前置条件**：在线 Win11 PC 原生客户端（`pc_window:明日方舟`）与/或 MuMu 12 实例；存在对应的自然样本（普通低价值邮件、无稀有标签公开招募槽位、可购白名单信用商品、有 PRTS 代理卡的剿灭、多分类基建通知）。
- **待复验项**：
  - `RecruitAuto`：多槽位收菜、普通标签 `09:00` 实时 OCR 验证与派发、高资/稀有标签零点击拦回。
  - `MallAuto`：每日免费信用领取 + 人类授权下多件白名单普通材料购买（单件 `≤200` / 每日 `≤500`）与售罄/余额不足跳过。
  - `Annihilation`：PRTS 代理卡优先执行、无代理卡干净跳过与合成玉满额停机。
  - `InfrastShift`：真机房间 OCR、干员选择/确认、心情阈值宿舍轮换、定向 `AccelerateRoom` 与多班次轮转持久化。
  - `InfrastCollect`：`a1d223b` 修复后的多分类全清（确认 toast 消散后复检无漏收）。
  - `GenericFight` / `DailyRun` / 本地定时 + 回环 Webhook 战报（`automation.test_webhook`）真机联调。
  - MuMu 12 后台双轨复验（`adb` 路径回归）、普通低价值 `MailClaim` 自然样本与 `StartUp` 冷启动。
- **验收**：逐项留存 `run_id`、`trace.jsonl`、前后资源数值与 `active_grants=0` 证明，补写 `docs/acceptance/` 并回写 [`STATUS.md`](STATUS.md)。

## 8. Daily Tasks MVP（feature/daily-mvp，外部审计前不合 main）

- [x] M6 Daily Orchestrator 离线实现：`CollectInfrast` objective、日常 DAG、按 capability 独立 grant 草案（含 `plan_id` 与资源上限，多局需人类单独确认 N）、可审计 Run Report（objectives/顺序/跳过/暂停/失败/grant_id/资源状态/lease 与 revoke 状态）。
- [x] `examples/agent/daily-mvp.json` 日常 goal 示例与 `crates/maa-agent/tests/daily.rs` 离线测试。
- [ ] 六项门禁 CI 全绿（取消失败原因定位与修复）。
- [ ] 真机单项（Mall 详情 / InfrastCollect / Recruit 普通标签 / Mail 普通与活动奖励 / 多局 Fight / 失败与 Unknown）——本轮环境设备离线，未执行，待自然样本。
- [ ] 真机端到端日常链（一次 StartUp → Award → Mail → Recruit → InfrastCollect → MallBuyCredit → Fight，按自然条件跳过并审计）——未执行。
- [ ] 外部审计；审计通过前不 fast-forward main。

## 9. Daily Tasks MVP 安全闭环（fix/daily-mvp-safety-closure，审计基线 1bc5223）

- [x] Mall 真实详情价格接入 Policy/每日账本（离线跨层测试；committed+pending 预留、`command_id` 幂等、Accepted/Unknown 提交、明确零写 rollback、daemon/Agent 重启保持）。
- [x] Fight 多局 plan/plan_hash/stage/cost/floor/max_runs 与每局 daemon `SanityInspect` checkpoint 在最终设备写入边界强制（离线跨层测试；每局 run-scoped 预算、TTL、revoke/epoch/kill switch 失效、Unknown 停止）。
- [x] MailClaim 奖励 OCR 缺失/失败/超时/空/部分/未知/歧义/红线/删除忽略全部 fail-closed（真实任务路径跨层测试；移除生产路径合成夹具 fallback）。
- [x] RecruitStart 在任何设备写前强制 vendor timer ROI 严格 OCR 证明 `09`/`00`；证据不足/非 9h 零写，`RecruitInspect` 保持可用；真机 9h 样本未验证。
- [ ] 外部审计；审计通过前 `fix/daily-mvp-safety-closure` 不合 main，不将 Daily Tasks MVP 宣称为正式稳定版。
- [ ] 真机单项与端到端验证仍待执行（本轮无 ADB/MuMu，不安装驱动、不伪造数据、不创建真实消耗 grant）。

## 10. Daily Tasks MVP 最终 Policy 防御加固（fix/daily-mvp-policy-hardening，起始 32a14fb）

- [x] Mall 同一购买 run 最多一个 `Accepted`/`Unknown` 有效购买：daemon Policy 以可信 `grant_id:run_id` 持久化 run 状态机（`reserved`/`committed`/`unknown_committed`/`rolled_back`）；同 run 换 `command_id`/`task_id` 第二次购买拒绝且零设备写，同 `command_id` 幂等；不同 run 独立计算每日预算；仅明确零写入 rollback 可释放预留且旧 `command_id` 不可重放。
- [x] Fight 同一 `grant_id + run_id` 最多一次 `Accepted`/`Unknown` `phase=start`：daemon Policy 持久化 start 状态机；`phase=prepare` 允许且不扣预算/不占 start 槽；`Accepted`/`Unknown` 均永久禁止该 run 第二次 start，`Unknown` 同时停止后续局；明确零写入 rollback 后必须重新获取新 `SanityInspect` checkpoint 才能重试；不同 run 按 `count=N` 独立扣减。
- [x] `policy.json` 中 Mall/Fight reservation/commit 状态跨 daemon 重启保持；状态损坏或无法解析时 fail-closed（不自动释放不确定消费）。
- [x] 离线跨层测试（真实 `RecordingSurface` → `PolicyRequest` → Policy reservation → `DeviceWriteExecutor` + `MockController`，断言真实设备点击次数/账本/状态/reason code）与工程门禁；见 [`acceptance/daily-safety-closure.md`](acceptance/daily-safety-closure.md) §6 与 [`adr/ADR-010-policy-hardening.md`](adr/ADR-010-policy-hardening.md)。
- [ ] 真机验证未执行：Mall 购买、RecruitStart（真实游戏 9h OCR 样本）、MailClaim、FightStart、多局与 Unknown 均待自然样本/设备；Daily Tasks 端到端仍待验证。
- [ ] 下一轮独立审计；审计通过前不合 main，不宣称稳定版。
