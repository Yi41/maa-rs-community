# maa-rs 文档索引

本索引把仓库里的文档串成一条可读的线：**项目是什么 → 怎么设计 → 协议 / 数据长什么样 → 验证做到哪一步 → 还剩什么没做 → 发布前要核对什么**。

> **事实口径（全文通用）**：只写实际执行过的验证；没执行的明确标为「未实现 / 未验证」。不使用「1:1 复刻」「全功能覆盖」这类说法。
> 真机环境只有 Windows 11 + MuMu（1280×720）。**真机已验证（daemon / CLI / GUI 直接驱动任务或只读切片，不等同于 `maa-agent run`）**：`StartUp`、`Award`、`Mail` 无红点早退、`MailInspect` 自然红点 `mail_present`（`run-1797947678342-02`，1 次导航点击、零领取点击）、未授权 `MailClaim` 在 `ReceiveMail` 被 Ask 拒绝（`run-1797947729634-03`，零领奖点击）、`FightStart`（含 hardening 复验与 2026-12-22 CLI 单次 grant 复验 `run-1797933103665-03`，4 次点击、理智 `182→177`、grant `used_count=4/16` 用后立即 revoke 且有效 grant=0）、`RecruitStart`、`MallBuyCredit`、`InfrastInspect`（有通知 `run-1797921085626-08` `notificationVisible=true`；无通知 `run-1797930301012-03` `notificationVisible=false`）、`SanityInspect`（1-7 详情页 `run-1797909510422-01` `117/201` 与大厅 `run-1797947120868-01` `201/201`，均零点击）、`AwardInspect`（日常 `run-1797920875660-03` `claimable=true`、周常 `run-1797920906648-04` `claimable=false`、大厅 / 150ms 过渡帧 / 领取弹窗 `run-1797929382399-01` 失败关闭，均零点击）、通用控制 / Policy；2026-12-22 补齐 `InfrastInspect` / `RecruitInspect` / `MallInspect` / `AwardInspect` 从大厅自动只读导航到目标页（仅 `*:inspect` 点击，零领取/购买/招募开始；真机 `run-1797957296637-01` / `run-1797957236831-01` / `run-1797957258559-01` / `run-1797957278853-01` 均 PASS，离线 `inspect_nav` 9 tests PASS）。**`maa-agent` 目前只完成只读真机验证**：`state` / `plan` / `SanityInspect` / `AwardInspect` / `InfrastInspect` 通知字段 / `MailInspect`、`maa_agent_*` MCP 冒烟与 `diagnose`。**`maa-agent run` 尚未在真机执行任何任务**：Agent 未执行 `FightStart` / `Award` / `MailClaim` / `MallBuyCredit` / `RecruitStart`，且 Agent 使用 `ai` 租约，不能复用人类租约下签发的消耗类 grant（lease/epoch 绑定不变）。**仍未验证或未实现**：带红点普通低价值邮件的单次授权领取（当前唯一未读为 200 合成玉活动邮件且“收取所有邮件”会全领，未授权）、任务列表/按钮未加载完成的精确帧、通用 `Fight` / `Recruit` / `Mall` / `Infrast` 完整闭包；ADR-008 消耗授权实验路径已实现但默认关闭、仅离线验证（未真机执行 `maa-agent run` 消耗步骤）。`InfrastInspect` / `RecruitInspect` / `MallInspect` / `AwardInspect` 已支持大厅自动只读导航（详见 `docs/acceptance/` 与 `docs/STATUS.md`）；`SanityInspect` 仍要求 1-7 详情页或大厅。CI 已在 GitHub Actions 实际执行（[`51079866733`](https://github.com/Yi41/maa-rs-community/actions/runs/51079866733)，`main` @ `5a1341a`；Linux / Windows / Tauri 编译三个 job 通过），但真机、GUI 交互与 PC Window Surface 不在 hosted CI 范围内。

如果你只读三份文档：本页 → [`../README.md`](../README.md) → [`STATUS.md`](STATUS.md)。

## 1. 建议阅读路径

| 你是谁 / 想干什么 | 按顺序读 |
| --- | --- |
| 第一次接触这个仓库 | 根 [`README.md`](../README.md) §1 定位 → §2 架构 → §4 已验证范围 → §5 未实现与边界 |
| 想 5 分钟跑起来 | [`QUICKSTART.md`](QUICKSTART.md) → [`../AGENTS.md`](../AGENTS.md) |
| 想判断「能不能替代原版 MAA」 | [`comparison.md`](comparison.md) → [`STATUS.md`](STATUS.md) → [`ROADMAP.md`](ROADMAP.md) |
| 想接 AI / 写自动化客户端 | [`ai-quickstart.md`](ai-quickstart.md) → [`protocol.md`](protocol.md) → [`schemas.md`](schemas.md) → [`mcp.md`](mcp.md) |
| 想审计安全性（租约 / 直写 / kill switch / Policy） | [`adr/ADR-003-mcp-gateway.md`](adr/ADR-003-mcp-gateway.md) → [`adr/ADR-005-policy-diagnosis-automation.md`](adr/ADR-005-policy-diagnosis-automation.md) → [`mcp.md`](mcp.md) → [`protocol.md`](protocol.md) → [`acceptance/p0-write-consistency.md`](acceptance/p0-write-consistency.md) |
| 想核对「验证到底做没做」 | [`acceptance/m0-report.md`](acceptance/m0-report.md) → [`acceptance/m1-a-report.md`](acceptance/m1-a-report.md) → [`acceptance/m1-b-report.md`](acceptance/m1-b-report.md) → [`acceptance/m2-award-slice.md`](acceptance/m2-award-slice.md) → [`acceptance/p0-write-consistency.md`](acceptance/p0-write-consistency.md) |
| 想复现构建 / 准备发布 | [`release/reproducible-build.md`](release/reproducible-build.md) → [`release/hash-manifest.json`](release/hash-manifest.json) → [`compliance/THIRD_PARTY.md`](compliance/THIRD_PARTY.md) |
| 要给 AI 编码助手交接这个仓库 | [`../AGENTS.md`](../AGENTS.md) → [`architecture.md`](architecture.md) §0.1 |
| 想知道引擎支持哪些节点 / 动作 | 根 [`README.md`](../README.md) §8 引擎边界 → [`acceptance/startup-coverage.md`](acceptance/startup-coverage.md) → [`acceptance/m2-coverage.md`](acceptance/m2-coverage.md) |
| 想看 GUI 现在能做什么 | [`../apps/desktop/README.md`](../apps/desktop/README.md) → [`acceptance/m1-b-report.md`](acceptance/m1-b-report.md) |

## 2. 现状与计划（新增）

| 文档 | 内容 | 事实口径 |
| --- | --- | --- |
| [`QUICKSTART.md`](QUICKSTART.md) | 从零到跑通：依赖、Windows / Linux 环境、vendor 准备、离线门禁命令、daemon + CLI、真机任务、MCP 接入、常见故障 | 命令均以仓库现有脚本与源码头为准，可直接复制执行 |
| [`STATUS.md`](STATUS.md) | 单一事实表：任务 / 控制 / MCP / 识别 / Surface / 工程化的已实现、已验证、未实现 | 一处维护，其它文档引用它，避免多处口径漂移 |
| [`ROADMAP.md`](ROADMAP.md) | 未做清单、前置条件、明确不做的范围与验收方式 | 只列未实现项，不含已通过内容 |

## 3. 总览与设计

| 文档 | 内容 | 事实口径 |
| --- | --- | --- |
| [`architecture.md`](architecture.md) | 计划与架构 v0.3：§0.1 A–F 六项确认、crate 划分、控制接口、GUI 范围、分阶段验收（M0 / M1-A / M1-B / M2 / P1 / P2） | 设计与计划文档；"已实现"以 `acceptance/` 与 ADR 为准，文中早期计划/待评审措辞为历史表述 |
| [`comparison.md`](comparison.md) | 与原版 MAA 的对比：设计优势（AI 原生、可观测 trace、可回放、单写者租约、daemon 解耦、跨平台潜力）与明确边界（覆盖远少于原版、依赖 OpenCV / ORT、只在 Win11 真机验证） | 优势 = 设计意图与已实现部分；边界 = 当前真实限制 |
| [`m1-kickoff.md`](m1-kickoff.md) | M1 门禁（M1-A → M1-B）、任务拆分 A0–A6、Win11 新增依赖（ADB / 模拟器 / 客户端） | **历史文档**：M1 已关闭，保留作操作手册与当时的门禁记录；文内 CI 相关表述为当时状态 |

## 4. 协议、数据与 AI 接入

| 文档 | 内容 | 事实口径 |
| --- | --- | --- |
| [`protocol.md`](protocol.md) | `maad` JSON-RPC 2.0 协议：方法表、发现文件、bearer token、错误码、订阅补发、退出码与降级语义 | 已实现部分与代码一致；未实现项在文内显式标注 |
| [`schemas.md`](schemas.md) | **15 个** JSON Schema（draft-07）的生成与校验、强类型映射、诊断 JSONPath 约定、`NodeTrace` 字段与 `reason_code` 语义；含资源快照规模（91 文件 / 4076 节点 / 2918 模板） | schema 由代码生成，`xtask schemas --check` 保证同步 |
| [`ai-quickstart.md`](ai-quickstart.md) | AI 客户端如何只靠 RPC / CLI 理解与操控 daemon（含 AI 写权限与 allowlist 说明） | 面向外部 AI 的最小上手路径 |
| [`mcp.md`](mcp.md) | `maa-mcp` 薄网关：共 **25 个工具**，默认只读暴露 **15 个**；受控写（`--allow-write` + `MAA_RS_AI_WRITE_KEY`）/ 直写（`--direct-write` + `--direct-input`）两把钥匙、kill switch、审计与参数卫生、stdio 已实现 / HTTP·SSE 未实现 | 三档模式的权限闸门已真机验证；直写「实际点击下发」只覆盖 P0-SEC 的 CoopGrant 安全空白区用例 |

## 5. 验收证据（`acceptance/`）

验收文档是**证据**，不是宣传材料：每条结论都对应一次实际执行（本机日志在 `artifacts/`，gitignored，不随仓库分发）。

| 文档 | 覆盖范围 | 结论 |
| --- | --- | --- |
| [`acceptance/m0-report.md`](acceptance/m0-report.md) | M0 工程骨架与离线底座（六条验收） | 已关闭（2026-12-18）；Linux 实测 + Win11 实机两轮 |
| [`acceptance/windows-m0-checklist.md`](acceptance/windows-m0-checklist.md) | Win11 前置条件、`verify-m0.ps1`、GUI 步骤、截图与回传清单 | 操作手册 + 实测记录 |
| [`acceptance/m1-a2-report.md`](acceptance/m1-a2-report.md) | Core / IPC：设备、截图、识别、任务控制、trace / frame / log / events 链路 | 云端 Mock 完成 + Win11 真机冒烟 PASS（8 checks） |
| [`acceptance/m1-a3-report.md`](acceptance/m1-a3-report.md) | `StartUp` 闭包（D1–D5 / P0→P2） | Win11 真机 PASS（15 checks，92 trace / 21 unique 节点） |
| [`acceptance/m1-a4-report.md`](acceptance/m1-a4-report.md) | 控制语义与降级（无 GUI）：租约、幂等、抢占、断连恢复 | Win11 真机 PASS（20 checks） |
| [`acceptance/m1-a5-report.md`](acceptance/m1-a5-report.md) | `maa` CLI 全子命令 + AI 可读性预演 | Win11 真机 PASS（27 checks） |
| [`acceptance/m1-ai-trace-qa.md`](acceptance/m1-ai-trace-qa.md) | 冻结故障 trace 的「AI 三问」预演（在哪失败 / 为什么 / 动作是否生效） | 3/3（隔离阅读预演，输入为自足 JSON） |
| [`acceptance/m1-a-report.md`](acceptance/m1-a-report.md) | M1-A 真机联调汇总（A2–A6） | Win11 PASS（2026-12-19） |
| [`acceptance/m1-a-report-template.md`](acceptance/m1-a-report-template.md) | 真机联调报告模板与冻结命令 / 环境变量 / 回传清单 | 模板，供复现 |
| [`acceptance/m1-b-report.md`](acceptance/m1-b-report.md) | M1-B 最小 GUI 真机验证 | PASS（122 条 trace，磁盘与内存一致） |
| [`acceptance/m1-b-suite-a.md`](acceptance/m1-b-suite-a.md) | Suite A：识别链路 + 预启动不重启 daemon + GUI 不关 | PASS |
| [`acceptance/m1-b-suite-b.md`](acceptance/m1-b-suite-b.md) | Suite B：关闭 GUI 不中断任务、进程与降级 | PASS |
| [`acceptance/m2-award-slice.md`](acceptance/m2-award-slice.md) | M2 日常任务覆盖扫描 + `Award` 最小垂直切片 | 扫描完成；切片 Win11 真机 PASS（CLI 43 trace + GUI） |
| [`acceptance/m2-award-inspect-slice.md`](acceptance/m2-award-inspect-slice.md) | `AwardInspect` 只读任务奖励切片 | 已实现；Win11 任务页只读 PASS（日常/周常/大厅/过渡帧/领取弹窗 fail-closed）；2026-12-22 大厅自动只读导航 `run-1797957278853-01` PASS，1 次导航点击、`claimable=true`、未领奖；未真机 `Award` 领取、未捕获列表未加载完成帧 |
| [`acceptance/m2-matrix.md`](acceptance/m2-matrix.md) | 任务静态语义矩阵（Verified / Implemented / Mapped / Unsupported）与测试对齐 | 通用 `Fight` / `Recruit` / `Mall` / `Infrast` Unsupported；`Mission`→`Award`；B1–B6 切片与 Fight hardening 同步记录 |
| [`acceptance/m2-mail-coverage.md`](acceptance/m2-mail-coverage.md) | Mail B0 覆盖扫描与最小计划（归档） | 历史扫描归档；当前实现与真机结论见 `m2-mail-slice.md` |
| [`acceptance/m2-mail-slice.md`](acceptance/m2-mail-slice.md) | Mail B1 最小切片（`MailInspect` / `MailClaim`） | 离线/回放 PASS；无红点大厅早退真机 PASS；自然红点 `MailInspect` 只读与未授权 `MailClaim` Ask 拒绝真机 PASS（零领取点击）；普通低价值邮件单次授权领取待补验 |
| [`acceptance/m2-fight-slice.md`](acceptance/m2-fight-slice.md) | Fight B2/B6 + Hardening 最小切片（`FightInspect` / `FightStart`） | 离线/回放/门禁 PASS；1-7 真机 PASS（B2 人工停在详情页；B6 自动安全导航；Hardening `run-1797895561201-01` 返回阶段正向结算确认与严格守卫复验） |
| [`acceptance/m2-fight-coverage.md`](acceptance/m2-fight-coverage.md) | Fight 覆盖扫描 + B6 固定 1-7 最小自治切片 + Hardening 合并审计 | 扫描 87 节点 / 718 边 / 0 未解析；离线/回放/门禁 PASS；Hardening 真机 `run-1797895561201-01` PASS（14 trace、6 点击、理智 `84→79`（-6 +1 自然回复）、资源核对、grant 已撤销）；含五处旁路核实与 TODO |
| [`acceptance/m2-sanity-slice.md`](acceptance/m2-sanity-slice.md) | `SanityInspect` 只读理智切片与 `maa-agent` 只读验证 | 离线/门禁/CI PASS；Win11 1-7 详情页与大厅只读真机 PASS（`run-1797909510422-01` `117/201`；`run-1797947120868-01` `201/201`；均零点击，`state`/`plan` 解阻塞）；`maa-agent run` 未在真机执行，Agent 未执行 `FightStart` |
| [`acceptance/m2-recruit-slice.md`](acceptance/m2-recruit-slice.md) | Recruit B3 单槽位最小切片（`RecruitInspect` / `RecruitStart`） | 离线/回放 PASS；真机 PASS（许可 `47→46`）；2026-12-22 `RecruitInspect` 大厅自动只读导航 `run-1797957236831-01` PASS（2 次导航点击，0 招募点击） |
| [`acceptance/m2-mall-slice.md`](acceptance/m2-mall-slice.md) | Mall B4 信用商店最小切片（`MallInspect` / `MallBuyCredit`） | 离线/回放 PASS；真机 PASS（信用点 `679→629`）；2026-12-22 `MallInspect` 大厅自动只读导航 `run-1797957258559-01` PASS（2 次导航点击含信用交易所页签，0 购买点击，余额 `119`） |
| [`acceptance/m2-infrast-slice.md`](acceptance/m2-infrast-slice.md) | Infrast B5 概览只读切片（`InfrastInspect`） | 离线/回放 + 真机只读 PASS（通知字段有图标 `true` / 无图标 `false`；2026-12-22 大厅自动只读导航 `run-1797957296637-01` PASS，1 次导航点击）；`InfrastShift` / 通用 `Infrast` 未实现 |
| [`acceptance/m2-coverage.md`](acceptance/m2-coverage.md) | 日常任务资源覆盖扫描（`supported_m1` / `needs_m2_impl` / `unclassified`） | 生成文档，`--check` 保一致 |
| [`acceptance/startup-coverage.md`](acceptance/startup-coverage.md) | `StartUp` 闭包资源覆盖扫描（M1-A0） | 生成文档，`--check` 保一致 |
| [`acceptance/p0-write-consistency.md`](acceptance/p0-write-consistency.md) | P0-SEC 写一致性（单写 executor、人类 lease / CoopGrant、Policy 硬红线 / 预算 / 撤销、停止屏障 / Unknown、审计、Surface 最小兼容增量） | 离线 170 tests + Win11 真机 PASS（MuMu 1280×720，真实 maad + GUI）；PC PoC 分支未接入 |

**P1 / P2 / P0 相关结论**主要落在 [`adr/ADR-003-mcp-gateway.md`](adr/ADR-003-mcp-gateway.md)、[`adr/ADR-004-p2-engineering.md`](adr/ADR-004-p2-engineering.md)、[`adr/ADR-005-policy-diagnosis-automation.md`](adr/ADR-005-policy-diagnosis-automation.md)、[`adr/ADR-006-runtime-surface.md`](adr/ADR-006-runtime-surface.md) 与根 `README.md` §4/§5；P0-SEC 写一致性验收证据见 [`acceptance/p0-write-consistency.md`](acceptance/p0-write-consistency.md)（对应真机日志在 `artifacts/windows-p0`、`artifacts/windows-p1`、`artifacts/windows-p2`、`artifacts/windows-policy`，gitignored）。

## 6. 架构决策记录（`adr/`）

| 文档 | 决策 | 状态 |
| --- | --- | --- |
| [`adr/ADR-002-m2-ux-gui-ai-observe.md`](adr/ADR-002-m2-ux-gui-ai-observe.md) | 引入只读 `observe.screenshot`（与写动作 `core.screenshot` 区分）、trace 查询分页与 `trace.runs`、GUI `reason_code` 映射、同 owner 接回租约、ADB 手动恢复 | 采纳（M2-UX 增量）；后置项含离线回放、持久化、可复现构建、合规、安全补测 |
| [`adr/ADR-003-mcp-gateway.md`](adr/ADR-003-mcp-gateway.md) | `maa-mcp` 薄网关；权限由 daemon 执行；`input.tap/swipe` 默认关闭需 `--direct-input`；AI 不能运行时提权；`control.kill_switch` 无需租约且幂等；消耗型动作默认拒绝 | 采纳（P1），两把钥匙与 kill switch 已真机验证；loopback HTTP/SSE 未实现 |
| [`adr/ADR-004-p2-engineering.md`](adr/ADR-004-p2-engineering.md) | P2 工程化：`maa-replay` 离线回放 / 差分 / lint、session 持久化与重启降级、`diag-bundle`、`hash-manifest` / `release-check`、M2 矩阵、合规、安全补测 | 采纳；CI 已在 GitHub Actions 执行；`hash-manifest --check` 通过（24 个受控文件）；真机 OCR 黄金样例已固化并纳入 `hash-manifest` |
| [`adr/ADR-005-policy-diagnosis-automation.md`](adr/ADR-005-policy-diagnosis-automation.md) | 统一 Policy / Capability Kernel（`deny/ask/auto_allow/auto_deny`、带 scope + budget + conditions + audit 的自动授权与撤销、`Admission::admit` 顺序）、`trace.query.failure` 失败诊断摘要 + 脱敏诊断包 `diagnosis.export`、默认全部关闭的 P1 ADB 自愈 / 通知 / 定时 | 采纳；离线验证通过（policy 8 / failure 2 / automation 2 / policy_diag 5 等）；P0-SEC 写一致性 / CoopGrant / 审计已在 Win11 真机验证（[`acceptance/p0-write-consistency.md`](acceptance/p0-write-consistency.md)）；P1 自动化定时真机未验证 |
| [`adr/ADR-006-runtime-surface.md`](adr/ADR-006-runtime-surface.md) | Runtime Surface 抽象（阶段 0 审计 + 阶段 1 实现）：`RuntimeProvider` / `SurfaceSession` / `FrameSource` / `InputSink` / `Supervisor` / `SurfaceLifecycle`；ADB / MuMu 内部迁入，默认 provider 仍为 `adb`，`core.connect` 仅新增可选 `provider` 与只读 `surface` 字段 | 采纳（阶段 1）；PC Window Surface 仅在 `feature/pc-surface-poc` PoC，未合入 `main`；VideoSurface 仅预留；多分辨率归一化未做 |
| [`adr/ADR-007-agent-layer.md`](adr/ADR-007-agent-layer.md) | 目标驱动 Agent 层（`GoalSpec` → `AccountState` → 确定性 `plan` / `validate` → 审批门槛 → `execute` / `verify`）；`SanityInspect`（详情页 + 大厅）/ `AwardInspect`（含领取弹窗 fail-closed）/ 基建通知有无字段 / `MailInspect` 与未授权 `MailClaim` Ask 拒绝只读真机验证、`maa-agent diagnose`、MCP 只读 `maa_agent_*`、消耗类 grant 绑定 / lease / epoch / kill switch 语义不变 | 采纳（MVP）；离线/门禁/CI 与 Win11 只读 PASS；人类 CLI 单次 grant `FightStart` 真机 PASS；**`maa-agent run` 未在真机执行**，Agent 未执行消耗步骤，低价值普通邮件单次授权领取与列表未加载完成帧待补验；ADR-008 仍为草案，默认人类主导执行 |
| [`adr/ADR-008-ai-consuming-grant.md`](adr/ADR-008-ai-consuming-grant.md) | AI 执行消耗类动作的授权流程：三种方案对比、不可放松的条件、接口草案与测试计划 | **草案，未实现**；建议默认维持“人类执行、Agent 只规划” |

## 7. 合规、发布与风险

| 文档 | 内容 | 注意 |
| --- | --- | --- |
| [`compliance/THIRD_PARTY.md`](compliance/THIRD_PARTY.md) | 第三方依赖与资源来源清单（上游 resource、PaddleOCR 模型、ONNX Runtime、OpenCV、WebView2、测试数据） | 许可证与来源**已由维护者人工核对**并记录在该清单；风险项（模板图含游戏美术、再分发需单独评估）保留在表内。该清单为人工比对整理，**不构成法律结论** |
| [`release/reproducible-build.md`](release/reproducible-build.md) | 版本锁定（`Cargo.lock`、`resource.lock`、`opencv` / `ort` 精确版本）、Windows 环境要点、CRLF / BOM 约定、发布前检查清单 | `scripts\windows\release-check.ps1` 已在本机全流程执行通过；CI job 已在 GitHub Actions 实际运行（真机步骤不在 hosted CI 内） |
| [`release/hash-manifest.json`](release/hash-manifest.json) | 受控文件哈希清单（两个 lockfile、`resource.lock`、15 个 `schemas/*`、OCR / OCR 真机 golden / 模板 / 故障黄金数据，共 **24 个文件**；另有 3 个 `pins`：onnxruntime / opencv / resource），由 `cargo run -p xtask -- hash-manifest [--check]` 生成或校验 | 本机 `--check` 通过（24 个受控文件 / 3 个 pins） |

### 已知风险与未验证项（汇总，详见 [`STATUS.md`](STATUS.md) 与根 [`README.md`](../README.md) §5）

1. **真机覆盖窄**：只有 Windows 11 + MuMu（1280×720）真机；Linux 为 Mock / fixture，macOS 未验证。
2. **任务覆盖窄**：已实现 `StartUp`、`Award` 与 B1–B6 切片（`MailInspect` / `MailClaim`、`FightInspect` / `FightStart`、`SanityInspect`、`RecruitInspect` / `RecruitStart`、`MallInspect` / `MallBuyCredit`、`InfrastInspect` / `AwardInspect`）；`FightStart` 固定 1-7 切片已完成 hardening 与离线失败弹窗守卫（`PrtsErrorConfirm` / `FightMissionFailed` / `AbandonAction` / `OfflineConfirm` / 未知弹窗 / `agent_not_ready` 零后续点击）；`SanityInspect` 1-7 与大厅真机只读均 PASS；人类 CLI 单次 grant `FightStart` 真机 PASS；自然红点 `MailInspect` 与未授权 `MailClaim` Ask 拒绝真机 PASS；通用 `Fight` / `Recruit` / `Mall` / `Infrast`、肉鸽 / Copilot / SSS 未实现，接口显式 `unsupported`；普通低价值邮件单次授权领取、列表/按钮未加载完成帧待补验；`maa-agent run` 未在真机执行，Agent 未执行消耗步骤，且不能复用人类租约下签发的 grant。
3. **PC Window Surface 未落地**：仅 `feature/pc-surface-poc`（`9b7a545`）PoC，未合 `main`，未装驱动，未使用 `SendInput`；VideoSurface 仅预留。
4. **固定分辨率**：1280×720 基线，其它分辨率归一化未做。
5. **OCR / 视觉栈冻结**：只支持 `MatchTemplate` + `OcrDetect`（PP-OCRv6）；不新增算法、不调参、不支持 `PaddleCharOCR` 与 `resource/onnx/*.onnx`。
6. **OCR 真机黄金样例已固化**：`testdata/ocr_replay_golden/` 保存真机 `StartUp` 帧（SHA-256 `e9f69730…166d7`）、ROI `[500,50,300,150]`、预期文本「今日配给」、真机分数 `0.9992564` 与资源/模型哈希，纳入 `hash-manifest`；`xtask ocr-golden` 与 workspace 回归校验，`xtask replay --ocr` 回放真实 `StartUp` 139 条 trace 与录制逐条一致；`ocr=None` 仍会在 OCR 节点显式分叉。
7. **直写效果验证有限**：直写权限闸门与参数校验已真机验证；真实下发只覆盖 P0-SEC 的 CoopGrant 安全空白区用例，未用于常规任务流程。
8. **传输层**：stdio 已实现；loopback HTTP/SSE 未实现。
9. **第三方再分发**：模板图含游戏美术，再分发需单独评估；`THIRD_PARTY.md` 为人工核对记录，不构成法律结论。

## 8. 仓库外的证据与 gitignore 约定

- `artifacts/`、`vendor/`、`target/`、`runtime/`、`.cargo/`、`*.log` 均 gitignore，不随仓库分发；`artifacts/windows-*` 是本机验证日志与截图，只在本地作为证据留存。
- `daemon*.json`、`discovery*.json`、`*token*`、`last_error.json` 永不入库：任何文档与回传内容都不得包含 bearer token、`write_key`、发现文件内容或个人凭据。
- 根目录的 [`README-b4cb5d9-overlay.md`](../README-b4cb5d9-overlay.md)、[`README-m2ux-overlay.md`](../README-m2ux-overlay.md)、[`TESTS-b4cb5d9-overlay.md`](../TESTS-b4cb5d9-overlay.md) 是历史基线（`b4cb5d9` / M2-UX）的**增量说明留存**，不代表当前状态，按要求保留不删；当前状态以根 [`README.md`](../README.md)、[`STATUS.md`](STATUS.md) 与 `acceptance/` 为准。
- [`AGENTS.md`](../AGENTS.md) 是给 AI 编码助手的仓库约定（构建、CRLF、测试与提交习惯），与新读者关系不大。

## 9. 文档维护约定

- 新增验收结论时：先写 `acceptance/*.md`（含命令、结果、未验证项），再更新根 `README.md` §4/§5 与 [`STATUS.md`](STATUS.md)。
- 新增架构级决定时：先写 `adr/ADR-00X-*.md`，再在本文档 §6 登记。
- 生成类文档（`m2-coverage.md`、`startup-coverage.md`、`release/hash-manifest.json`）**不要手改**，改生成器并跑 `--check`。
- 数字（schema 数、MCP 工具数、受控文件数）只在 [`STATUS.md`](STATUS.md) 维护一份，其它文档引用其结论。
- 任何文档都不得写入 token、`write_key`、`daemon*.json`、discovery 文件内容或个人敏感信息。
