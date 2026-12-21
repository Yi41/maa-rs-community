<div align="center">

# maa-rs

**MaaAssistantArknights 的非官方 Rust 重写**

保留 MAA 的 `resource/` 任务语义与识别规则，用 Rust 重做引擎与协议层（daemon + JSON-RPC），配套 Tauri 2 桌面客户端，并面向 **AI 可理解 / 可操控** 设计。

[![CI](https://github.com/Yi41/maa-rs-community/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/Yi41/maa-rs-community/actions/workflows/ci.yml)
![License](https://img.shields.io/badge/license-AGPL--3.0--only-blue)
![Rust](https://img.shields.io/badge/rust-1.92%2B-orange)
![Real device](https://img.shields.io/badge/real--device-Windows%2011%20%C2%B7%20MuMu-brightgreen)

已验证：`StartUp` · `Award`（默认领奖） · `Mail`（无红点大厅早退；2026-12-22 复核仍无可领红点邮件，带红点补验待办） · `FightInspect` / `FightStart`（固定 1-7 自动安全导航 + 单关单次；hardening 合并两份只读审计并真机复验 `run-1797895561201-01`：理智 `84→79`（-6 +1 自然回复）、费用必须恰好 6、≤30 硬上限、返回阶段仅正向 `EndOfAction` 确认后 `ClickCorner`；通用 `Fight` 未实现） · `RecruitInspect` / `RecruitStart`（公开招募标签页单槽位单次，许可 `47→46`；通用 `Recruit` 未实现） · `MallInspect` / `MallBuyCredit`（信用商店总览只读 + 普通商品单次信用点购买，信用点 `679→629`；通用 `Mall` 未实现） · `InfrastInspect`（基建概览只读识别，零换班点击、零消耗；`InfrastShift` / 通用 `Infrast` 未实现） · 真机 OCR 黄金样例与 `StartUp` 139 条 trace 回放一致 · 暂停 / 恢复 / 停止 · ADB 断线重连 · GUI 关闭后任务继续

未实现：通用 `Fight`（完整闭包） / 通用 `Recruit`（完整闭包） / 通用 `Mall`（完整闭包） / 通用 `Infrast`（换班闭包、`InfrastShift`、`custom_infrast`） · 肉鸽 / Copilot / SSS · PC Window Surface（仅 `feature/pc-surface-poc` PoC，未合入 `main`）

</div>

> **非官方社区重写**：本项目与 MaaAssistantArknights 官方无隶属关系，不是官方发行版，也不代表官方路线。许可证 **AGPL-3.0-only**（见 [`LICENSE`](LICENSE)、[`NOTICE`](NOTICE)、第三方清单 [`docs/compliance/THIRD_PARTY.md`](docs/compliance/THIRD_PARTY.md)）。
>
> **覆盖范围**：真机已验证 **`StartUp`**、**`Award`**、**`Mail` 无红点大厅早退**（2026-12-22 复核仍无可领红点邮件，带红点 `MailClaim` 待补验）、**`FightInspect` / `FightStart` 固定 1-7 自动安全导航 + 单关单次最小切片**（安全导航至固定 1-7 后单次开战，费用严格解析且固定 1-7 必须为 6、硬上限 30，返回阶段仅正向 `EndOfAction` 确认后 `ClickCorner`；hardening 真机复验 `run-1797895561201-01` PASS）与 **`RecruitInspect` / `RecruitStart` 公开招募单槽位最小切片**（普通标签、标签选择页单次确认，许可 `47→46`）与 **`MallInspect` / `MallBuyCredit` 信用商店最小切片**（总览只读 + 单次信用点购买普通材料，信用点 `679→629`）与 **`InfrastInspect` 基建概览只读切片**（零换班点击、零消耗）；通用 `Fight` 完整闭包、通用 `Recruit` 完整闭包、通用 `Mall` 完整闭包、通用 `Infrast`（含 `InfrastShift` / `custom_infrast`）及其他任务仍显式 `unsupported`；远未达到原版功能覆盖，不使用「1:1 复刻」「全功能覆盖」这类说法。优势与边界见 [`docs/comparison.md`](docs/comparison.md)，逐项完成度见 [`docs/STATUS.md`](docs/STATUS.md)，未做清单见 [`docs/ROADMAP.md`](docs/ROADMAP.md)。

## 从这里开始

| 我想 | 去看 |
| --- | --- |
| 5 分钟在本机跑起来 | [`docs/QUICKSTART.md`](docs/QUICKSTART.md) |
| 知道现在到底做到了哪一步 | [`docs/STATUS.md`](docs/STATUS.md) |
| 知道哪些没做、为什么 | [`docs/ROADMAP.md`](docs/ROADMAP.md) |
| 按角色找文档 | [`docs/README.md`](docs/README.md) |
| 给 AI 编码助手交接 | [`AGENTS.md`](AGENTS.md) |

<details>
<summary>目录</summary>

- [1. 项目定位](#1-项目定位)
- [2. 架构](#2-架构)
- [3. 授权与安全模型](#3-授权与安全模型)
- [4. 当前已验证范围](#4-当前已验证范围)
- [5. 明确未实现 / 边界](#5-明确未实现--边界)
- [6. 快速开始](#6-快速开始)
- [7. 仓库结构](#7-仓库结构)
- [8. 引擎边界](#8-引擎边界)
- [9. 环境与依赖](#9-环境与依赖)
- [10. 文档](#10-文档)
- [合规与免责](#合规与免责)

</details>

## 1. 项目定位

| 维度 | 说明 |
| --- | --- |
| 是什么 | 非官方社区 Rust 重写：MAA `resource/` 资源 + Rust 引擎 + JSON-RPC 控制面 + Tauri 2 GUI + CLI / MCP / AI 接入 |
| 不是什么 | 不是官方发行版；不带完整上游资源（`vendor/` 由 `resource.lock` 固定并 gitignore）；不是原版的功能等价替代 |
| 已验证任务 | `StartUp`（含 `StartWithSanity` 等闭包）、`Award`（`Mission` 接口层映射到 `Award`，默认领奖路径）、`MailInspect` / `MailClaim`（无红点大厅安全早退；带红点 `MailClaim` 待补验）、`FightInspect` / `FightStart`（固定 1-7 自动安全导航 + 单关单次最小切片；hardening 真机复验 PASS，固定 1-7 费用必须恰好 6、返回阶段仅正向 `EndOfAction` 确认后 `ClickCorner`、≤30 硬上限；通用 `Fight` 未实现）、`RecruitInspect` / `RecruitStart`（公开招募标签页单槽位单次最小切片；通用 `Recruit` 未实现）、`MallInspect` / `MallBuyCredit`（信用商店总览只读 + 普通商品单次信用点购买最小切片；通用 `Mall` 未实现）、`InfrastInspect`（基建概览只读识别最小切片；`InfrastShift` / 通用 `Infrast` 未实现） |
| 未实现任务 | 通用 `Fight`（完整闭包）/ 通用 `Recruit`（完整闭包）/ 通用 `Mall`（完整闭包）/ 通用 `Infrast`（换班闭包、`InfrastShift`、`custom_infrast`）及肉鸽 / Copilot / SSS：接口层显式 `unsupported_*`，不做静默降级 |
| 运行形态 | 无头 daemon（`maad`）为主，GUI 是薄客户端；GUI 关闭不影响任务执行 |
| 真机环境 | Windows 11 + MuMu 模拟器（固定 1280×720）+ 国服客户端，`127.0.0.1:16384` |
| 许可 | AGPL-3.0-only；上游资源各自遵循其原始许可（见 `NOTICE`） |

## 2. 架构

```mermaid
flowchart TB
  subgraph clients["客户端：都只是 daemon 的客户端"]
    G["Tauri 2 GUI<br/>maa-desktop"]
    C["maa CLI<br/>人类 / 脚本"]
    M["maa-mcp<br/>MCP 网关"]
    A["任意 AI 客户端<br/>JSON-RPC over WS"]
  end

  G -->|"WS + Bearer"| D
  C -->|"WS + Bearer"| D
  M -->|"stdio JSON-RPC"| D
  A -->|"WS + Bearer"| D

  subgraph daemon["maa-daemon（maad）单进程"]
    IPC["maa-ipc<br/>JSON-RPC 2.0 分发"]
    CORE["maa-core<br/>状态机 / 队列 / 租约 / 轨迹"]
    TASK["maa-task<br/>ProcessTask 引擎"]
    VIS["maa-vision<br/>模板匹配 + OCR"]
    CTRL["maa-controller<br/>Runtime Surface + ADB / Mock"]
    RES["maa-resource<br/>资源加载与校验"]
  end

  D["maa-daemon（maad）"] --> IPC
  IPC --> CORE
  CORE --> TASK
  TASK --> VIS
  TASK --> CTRL
  CORE --> RES
  CTRL --> DEV["模拟器<br/>ADB 127.0.0.1:16384<br/>固定 1280×720"]
```

<details>
<summary>纯文本架构图（Mermaid 不可用时看这个）</summary>

```
┌──────────────┐  ┌──────────────┐  ┌──────────────┐  ┌──────────────┐
│  Tauri 2 GUI │  │   maa CLI    │  │   maa-mcp    │  │  任意 AI 客户端│
│ (maa-desktop)│  │  (人类/脚本)  │  │ (MCP 网关)    │  │ (JSON-RPC)   │
└──────┬───────┘  └──────┬───────┘  └──────┬───────┘  └──────┬───────┘
       │  WS + Bearer    │  WS + Bearer    │ stdio JSON-RPC   │
       └─────────────────┴────────┬────────┴──────────────────┘
                                  ▼
                    ┌──────────────────────────────┐
                    │  maa-daemon (maad)           │
                    │  maa-ipc  JSON-RPC 2.0 分发   │
                    │  maa-core 状态机/队列/租约/轨迹 │
                    │  maa-task ProcessTask 引擎    │
                    │  maa-vision 模板匹配 + OCR    │
                    │  maa-controller Surface + ADB/Mock │
                    │  maa-resource 资源加载与校验   │
                    └──────────────┬───────────────┘
                                   ▼
                       模拟器（ADB 127.0.0.1:16384）
```

</details>

关键设计取舍（详见 [`docs/architecture.md`](docs/architecture.md) 与 [`docs/adr/`](docs/adr/)）：

- **daemon 与 GUI 解耦**：任务由 daemon 承载，GUI 只是持有租约的客户端；GUI 关闭后任务继续跑（真机已验证）。
- **单写者租约**：写操作必须 `control.acquire` 拿租约并带 `epoch`；`command_id` 幂等重试；旧 epoch 证明一律 `stale_or_missing_lease`。
- **AI 不能接管人类**：`owner=ai` 只能拿空闲租约；人类租约存在时 AI 的 acquire 被拒；kill switch 可撤销 AI 写入。
- **可观测**：每个节点产出 `NodeTrace`（`reason_code`、`candidates`、`last_device_action.verification`），trace 落盘 `.jsonl`，支持离线回放与差分。
- **协议优先**：`rpc.discover` 自描述方法表 + **15 个 JSON Schema**，AI 无需读源码即可理解能力边界。

### 写一致性的线性化链路

所有设备写入（任务动作与直写）走同一个线性化点，避免「任务和 AI 同时点屏幕」：

```mermaid
flowchart LR
  REQ["请求来源<br/>任务 / GUI / CLI / MCP"] --> GATE{"权限闸门<br/>租约 + epoch + 写密钥 + allowlist"}
  GATE -- 拒绝 --> REJ["tool_not_enabled<br/>write_denied<br/>stale_or_missing_lease"]
  GATE -- 通过 --> EXEC["DeviceWriteExecutor<br/>单写线性化点"]
  EXEC --> LEDGER["ledger / 停止屏障 / kill latch"]
  LEDGER --> POLICY["Policy 两阶段预算<br/>deny / ask / auto_allow"]
  POLICY --> SINK["Surface InputSink<br/>ADB tap / swipe"]
  SINK --> RESULT["dispatch_status<br/>accepted / unknown"]
  RESULT --> TRACE["NodeTrace + verification"]
```

这条链路的语义是「只报下发结果，不伪造效果确认」：`input.*` 返回 `dispatch_status` 与 `verification:"unknown"`，效果必须由后续 observe 确认（详见 [`docs/mcp.md`](docs/mcp.md) §3 与 [`docs/acceptance/p0-write-consistency.md`](docs/acceptance/p0-write-consistency.md)）。

## 3. 授权与安全模型

| 客户端 | 默认 | 写操作 |
| --- | --- | --- |
| 任意持有 bearer token 的本地客户端 | **只读**（状态、trace、日志、`observe.screenshot`） | 需要 `control.acquire` 拿租约（写密钥由 daemon 生成并写入同目录的 `daemon.write.json`，来源为 `MAA_RS_WRITE_KEY`，只给 GUI 和 CLI） |
| AI（`owner=ai`） | 只读 | 需要单独的 `MAA_RS_AI_WRITE_KEY`；只能用 allowlist 里的方法；**不能接管人类** |
| 直写（tap / swipe） | **关闭** | daemon 带 `--direct-input` 且 MCP 网关带 `--direct-write`；GUI 和 CLI 醒目提示直写状态；kill switch 一键关闭 |

**两把钥匙**：受控写需要网关 `--allow-write` **且** AI 写密钥就位（daemon 侧 `MAA_RS_AI_WRITE_KEY`，网关侧同名环境变量或 `--ai-key-file`；`--allow-write` 但网关读不到密钥时启动即返回 `ai_write_key_missing`）；直写在此基础上还要网关 `--direct-write` **且** daemon `--direct-input`。任一侧未开即按层级拒绝（`tool_not_enabled` / `direct_input_disabled` / `write_denied`），已真机逐项验证。

**kill switch**：`control.kill_switch` 无需租约、幂等；CLI 与 GUI 都可触发（GUI 需二次确认）。触发后撤销 AI 租约、AI 写入在 daemon 重启前不可恢复，人类租约与已有运行按语义处理（详见 [`docs/mcp.md`](docs/mcp.md) §3 与 [`docs/protocol.md`](docs/protocol.md)）。

**MCP 工具面**：网关共 22 个工具，默认只读模式暴露 **12 个**（11 个 `Read` 类 + 1 个 `kill_switch` 安全类）。写类 10 个必须由人类在启动参数里逐层显式开启：`--allow-write` 后可见 **19 个**（含 7 个受控写），再加 `--direct-write` 为 **21 个**（含 2 个直写），再加 `--allow-config-patch` 为 **22 个**（`config.patch`，daemon 侧还需 `--ai-allow-config-patch`）。

> 安全卫生：仓库与文档不写入 bearer token、`write_key`、`daemon*.json`、discovery 文件或任何个人凭据；`daemon*.json` / `discovery*.json` / `*token*` 均在 `.gitignore` 中。

## 4. 当前已验证范围

以下结论均来自**实际执行过的验证**；证据文档在 [`docs/acceptance/`](docs/acceptance/)，本机原始日志在 `artifacts/`（gitignored，不随仓库分发）。

**任务链路**

| 能力 | 状态 | 证据 |
| --- | --- | --- |
| `StartUp` 全流程（CLI） | Win11 真机 PASS：`run_status=completed`，92 条 trace / 21 个 unique 节点，`unsupported=0`、error 全 null | [`m1-a3-report.md`](docs/acceptance/m1-a3-report.md) |
| `StartUp` 连续 3 次重置后重跑 | Win11 PASS（A6，三次运行归档） | [`m1-a-report.md`](docs/acceptance/m1-a-report.md) |
| `StartUp`（GUI 勾选 / 运行 / trace 实时） | Win11 PASS：122 条 trace，磁盘与内存一致 | [`m1-b-report.md`](docs/acceptance/m1-b-report.md) |
| `Award` 默认领奖垂直切片 | Win11 PASS：CLI 43 条 trace + GUI 勾选 / 运行 / 停止 | [`m2-award-slice.md`](docs/acceptance/m2-award-slice.md) |
| `MailInspect`（`mail:inspect`） | Win11 真机 PASS（无红点大厅早退 `completed`，零点击、零 `mail:claim` 请求、`dispatched_total=0`；`5a293d6`） | [`m2-mail-slice.md`](docs/acceptance/m2-mail-slice.md) |
| `MailClaim`（`mail:claim`） | 无红点大厅早退真机 PASS；2026-12-22 复核当前账号仍无红点可领邮件（再次按 `MailWithoutAward` 早退、零 `mail:claim` 请求）；带红点 Ask 拒绝与单次领取仅离线 PASS，真机待补验 | [`m2-mail-slice.md`](docs/acceptance/m2-mail-slice.md) |
| `FightInspect`（`fight:inspect`） | Win11 真机 PASS：1-7 详情页 `Completed / fight_ready`，2 条 trace（`StartButton1`、`UsePrtsSuccessCheck` 只读无 action），零点击、`dispatched_total=0`、单次预算计数；`trace.jsonl` 与 `trace.query` 逐行一致（`3d05d2f`；B6 复验 `run-1797884821282-02`） | [`m2-fight-slice.md`](docs/acceptance/m2-fight-slice.md)、[`m2-fight-coverage.md`](docs/acceptance/m2-fight-coverage.md) |
| `FightStart`（`fight:start`） | Win11 真机 PASS（固定 1-7 自动安全导航 + 单关单次 + hardening）：B6 在 `fight:start` 授权下自动导航公告/大厅/终端至固定 1-7；hardening 增加返回阶段仅正向 `EndOfAction` 确认才 `ClickCorner`（黑加载/未知弹窗/空白只轮询，10s 超时 `blocked_node` 零点击）、费用整串严格解析且固定 1-7 必须恰好 6（范围 `1..=30`）、严格理智对/标题白名单/模板集合、`CloseAnno` 单 run 最多 1 次、`StartButton2` preDelay 后重抓帧复查、`StartButton1` 按局扣 1 次且 `max_runs=1`、消耗类 grant 绑定 lease/epoch 禁 `any`/`persistent`；复验 `run-1797895561201-01` `Completed / fight_completed`，14 条 trace，6 次 accepted 点击，返回 `ClickCorner×2` 均在 `EndOfAction` score 1.0 帧之后，末条 `StartButton1` 只读终止；理智 `84→79`（-6 +1 自然回复），源石 `1192` / 合成玉 `30990` / 加急 `1` / 招募许可 `52` / 信用点 `59` 不变，LMD `+72` 战斗掉落；grant `used_count=6/16` 后立即 `policy.revoke` 有效 `grants=0`；脱敏诊断包 11 文件 0 PNG 无 token/像素。B2 人工详情页单次 PASS 仍保留 | [`m2-fight-slice.md`](docs/acceptance/m2-fight-slice.md)、[`m2-fight-coverage.md`](docs/acceptance/m2-fight-coverage.md) |
| `RecruitInspect`（`recruit:inspect`） | Win11 真机 PASS：公开招募标签选择页 `Completed / recruit_inspected`，2 条 trace（`FromRecruitTagsPage`、`RecruitTags` 只读无 action），普通标签 `manualReviewRequired=false`、推荐标签组合输出，零点击、`dispatched_total=0`、单次预算计数；`trace.jsonl` 与 `trace.query` 逐行一致 | [`m2-recruit-slice.md`](docs/acceptance/m2-recruit-slice.md) |
| `RecruitStart`（`recruit:start`） | Win11 真机 PASS（单槽位单次）：未授权蓝勾前 Ask 拒绝 `permission_or_policy`、零点击、零许可消耗；人工 `subject=cli` / `scope=session` / `budget.count=2` 授权后 1 次 `Completed / recruit_started`，3 条 trace，仅 `RecruitConfirm` `ClickSelf accepted` 1 次点击；立刻 `policy.revoke` 有效 `grants=0`；许可 `47→46`，槽位进入倒计时，源石/合成玉/加急未变化 | [`m2-recruit-slice.md`](docs/acceptance/m2-recruit-slice.md) |
| `MallInspect`（`mall:inspect`） | Win11 真机 PASS：信用商店总览页 `Completed / mall_inspected`，2 条 trace（`CreditStoreOcr`、`CreditShop-CreditOcr` 只读无 action），信用点/商品/购买按钮/售罄/不足状态输出，零点击、`dispatched_total=0`、单次预算计数；购买后复验余额 `679→629`，`trace.jsonl` 与 `trace.query` 逐行一致 | [`m2-mall-slice.md`](docs/acceptance/m2-mall-slice.md) |
| `MallBuyCredit`（`mall:buy_credit`） | Win11 真机 PASS（单次信用点购买）：未授权 Ask 拒绝 `permission_or_policy` 零点击；人工 `subject=cli` / `scope=session` / `budget.count=1` 授权后选中普通材料“聚酯”单次 `Completed / mall_purchased`，3 条 trace，仅 `CreditShop-BuyIt` accepted 1 次点击，`CreditShop-Bought` 只读终止无二次点击；立刻 `policy.revoke` 有效 `grants=0`、`used_count=1/1`；信用点 `679→629`，源石/合成玉/凭证/付费/加急/刷新零触发；脱敏诊断包无 token/像素 | [`m2-mall-slice.md`](docs/acceptance/m2-mall-slice.md) |
| `InfrastInspect`（`infrast:inspect`） | Win11 真机 PASS：基建概览页 `Completed / infrast_inspected`，1 条 `InfrastEnteredFlag` trace（`action=null`），`roomsDetected=["dorm","office","reception","processing"]`，零点击/零换班、`dispatched_total=2` 仅导航单点、单次预算计数；`operators`/`roomShift`/`customInfrast`/`productionRooms` 显式 `unsupported_feature`；`trace.jsonl` 与 `trace.query` 逐行一致；脱敏诊断包无 token/像素 | [`m2-infrast-slice.md`](docs/acceptance/m2-infrast-slice.md) |
| 任务矩阵与 `unsupported` 语义 | 静态矩阵与 `task.append` / `task.catalog` 行为由测试核对；通用 `Fight` / `Recruit` / `Mall` / `Infrast` 显式 `unsupported`，`Mail`、`FightInspect` / `FightStart`、`RecruitInspect` / `RecruitStart`、`MallInspect` / `MallBuyCredit` 与 `InfrastInspect` 已按上述切片实现 | [`m2-matrix.md`](docs/acceptance/m2-matrix.md)、[`m2-coverage.md`](docs/acceptance/m2-coverage.md)、[`m2-mail-slice.md`](docs/acceptance/m2-mail-slice.md)、[`m2-fight-slice.md`](docs/acceptance/m2-fight-slice.md)、[`m2-recruit-slice.md`](docs/acceptance/m2-recruit-slice.md)、[`m2-mall-slice.md`](docs/acceptance/m2-mall-slice.md)、[`m2-infrast-slice.md`](docs/acceptance/m2-infrast-slice.md) |

**控制、恢复与可观测**

| 能力 | 状态 | 证据 |
| --- | --- | --- |
| 暂停 / 恢复 / 停止 | Win11 真机 PASS：语义符合计划 §0.1-B（含停止屏障） | [`m1-a4-report.md`](docs/acceptance/m1-a4-report.md)、[`m1-b-suite-b.md`](docs/acceptance/m1-b-suite-b.md) |
| 控制权 / 租约 | 真机 PASS：`epoch` 递增、`command_id` 重试同 task、重启后旧租约证明被拒（`pending_after_old_proof=0`） | [`m1-a4-report.md`](docs/acceptance/m1-a4-report.md) |
| GUI 关闭后任务继续 / 重开接回租约 | 真机 PASS：关闭 GUI 不中断运行；重开后同 owner 接回既有租约 | [`m1-b-report.md`](docs/acceptance/m1-b-report.md)、[`m1-b-suite-b.md`](docs/acceptance/m1-b-suite-b.md) |
| ADB 断线重连 | 真机 PASS：断连 → `state=error` + GUI 横幅；重连 → `state=connected` | [`m1-a-report.md`](docs/acceptance/m1-a-report.md) |
| 会话持久化与重启降级 | 真机 PASS：`session.json`（`maa-rs/session/1`）标记 running/pid，重启后旧租约拒绝、新会话重新获取 | [`docs/adr/ADR-004-p2-engineering.md`](docs/adr/ADR-004-p2-engineering.md) |
| `trace.jsonl` == `trace.query` / 按 run 过滤 | 真机 PASS：磁盘与内存一致，`trace.runs` + `trace.query {"run_id":...}` 可定位单次运行 | [`m1-b-report.md`](docs/acceptance/m1-b-report.md)、[`m1-a5-report.md`](docs/acceptance/m1-a5-report.md) |
| `observe.screenshot`（只读截图） | 真机 PASS：只读可用、2s 限流（`observe_rate_limited`）、任务运行时由任务持有（`observe_capture_owned_by_task`） | [`ADR-002`](docs/adr/ADR-002-m2-ux-gui-ai-observe.md)、[`docs/mcp.md`](docs/mcp.md) |
| 离线回放 / 差分 / lint | 已实现并跑通：fixture 回放一致、`xtask replay` 输出 `maa-rs/replay-diff/1` 差分报告（可定位首个分叉）、`xtask replay --lint-only` 无告警 | [`ADR-004`](docs/adr/ADR-004-p2-engineering.md)、`xtask replay` |

**安全与写一致性**

| 能力 | 状态 | 证据 |
| --- | --- | --- |
| P0-SEC 写一致性 / CoopGrant | 离线 170 tests + Win11 真机 PASS：人类 lease 拒 AI 直写、CoopGrant 短 TTL 单次安全空白区真实下发且真实鼠标不动、幂等 / 预算 / 硬红线 / 停止屏障 / 旧 epoch 拒绝 / kill switch / ADB 断线重连回归 | [`p0-write-consistency.md`](docs/acceptance/p0-write-consistency.md) |
| MCP 只读模式 | 真机 PASS：12 个默认工具可用，写工具返回 `tool_not_enabled` | [`docs/mcp.md`](docs/mcp.md) |
| MCP 受控写 / 直写两钥匙 | 真机 PASS：单边开启被拒、两把钥匙齐开才生效、消耗型动作仍 `consuming_action_disabled`、越界点被拒（`point_out_of_bounds`） | [`docs/mcp.md`](docs/mcp.md)、[`ADR-003`](docs/adr/ADR-003-mcp-gateway.md) |
| kill switch | 真机 PASS：CLI 与 GUI 均可触发，停止运行 + 撤销 AI 租约 + `already_engaged` 幂等；engaged 后 AI `kill_switch_engaged` | [`ADR-003`](docs/adr/ADR-003-mcp-gateway.md)、[`m1-b-report.md`](docs/acceptance/m1-b-report.md) |

**工具链与质量门**

| 能力 | 状态 | 证据 |
| --- | --- | --- |
| 资源校验底座 | 官方快照 `bf524a2`（CN）：91 文件 / **4076 节点** / **2918 模板**，校验 0 error / 285 warning（warning 全带 `json_path`） | [`docs/schemas.md`](docs/schemas.md)、[`m0-report.md`](docs/acceptance/m0-report.md) |
| 识别底座回归 | 模板匹配 54 例对照 cv2 4.11.0 oracle（分数差 ≤ 6e-6）；PP-OCRv6 离线评估 95/95 = 100%（门槛 98%）；真机 OCR 黄金样例 `testdata/ocr_replay_golden/`（ROI `[500,50,300,150]`「今日配给」、分数 `0.9992564`、资源/帧哈希校验）通过 `xtask ocr-golden` 与 workspace 回归，真实 `StartUp` 139 条 trace 在 `xtask replay --ocr` 下 `identical=true` | [`m0-report.md`](docs/acceptance/m0-report.md)、`xtask ocr-golden`、`xtask replay --ocr` |
| 可复现构建检查 | `xtask hash-manifest --check` 通过（**24 个受控文件**，3 个 pins）；`scripts\windows\release-check.ps1` 全流程 PASS | [`docs/release/reproducible-build.md`](docs/release/reproducible-build.md)、[`hash-manifest.json`](docs/release/hash-manifest.json) |
| 静态质量门 | `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`xtask schemas --check`、`xtask m2-coverage --check` 本机全 PASS | `docs/acceptance/*`、`artifacts/` 日志 |
| GitHub Actions CI | **已实际执行**：`linux` / `windows` / `desktop-windows` 三个 job 在 GitHub Actions 上通过（真机、GUI 交互、PC Window Surface 不纳入 hosted CI） | [`.github/workflows/ci.yml`](.github/workflows/ci.yml) |

## 5. 明确未实现 / 边界

**这一节比上一节更重要：以下是当前真实边界，不要据此做承诺。**

| 未覆盖项 | 当前真实情况 |
| --- | --- |
| 任务覆盖 | 已实现 `StartUp`、`Award`（默认领奖）、`MailInspect` / `MailClaim` 最小切片（无红点大厅早退真机 PASS；带红点 `MailClaim` 的 Ask 拒绝与单次领取待真机补验）、`FightInspect` / `FightStart` 固定 1-7 自动安全导航 + 单关单次最小切片（B6 + hardening 真机 PASS，返回阶段仅正向 `EndOfAction` 确认后 `ClickCorner`、固定 1-7 费用必须恰好 6、≤30 硬上限、grant 绑定 lease/epoch 用后立即 revoke；不含跨章节/活动选关、换队、失败/撤退重试、连续代理或理智药/碎石策略）与 `RecruitInspect` / `RecruitStart` 公开招募单槽位最小切片（普通标签、标签选择页单次确认；真机 PASS，不含多槽位循环、自动选标签/计时或刷新策略）与 `MallInspect` / `MallBuyCredit` 信用商店最小切片（总览页只读 + 商品详情浮层单次信用点购买普通材料；真机 PASS，不含自动选品/优先级/刷新/领取每日信用）与 `InfrastInspect` 基建概览只读切片（识别房间模板；真机 PASS，零换班点击，不含 `InfrastShift` / `custom_infrast` / 干员与收获链）。通用 `Fight`（完整闭包）/ 通用 `Recruit`（完整闭包）/ 通用 `Mall`（完整闭包）/ 通用 `Infrast`（换班闭包）、肉鸽（Roguelike）、Copilot、SSS 均**未实现**，接口层显式 `unsupported` |
| PC Window Surface | 只在 `feature/pc-surface-poc` 分支上有 PoC（`29146e5`），**未合入 `main`**；登录标题帧 WGC 10–11ms，需要 PC Resource Overlay，单次前台 SendInput 稳定响应但会移动光标；缺已登录大厅帧，未安装输入驱动，不能视为可用能力 |
| VideoSurface | 仅预留接口（`maa-controller` 的 Runtime Surface 抽象），无实现 |
| 分辨率 | 固定 **1280×720** 基线；其它分辨率归一化未做 |
| OCR / 视觉栈 | 当前**冻结**：只用 `MatchTemplate` + `OcrDetect`（PP-OCRv6），不新增算法、不改模型、不做调参；`PaddleCharOCR`、`resource/onnx/*.onnx` 不支持 |
| 真实直写点击 | 直写的**权限闸门**与参数校验已真机验证；真实设备上的下发只覆盖 P0-SEC 的 CoopGrant 安全空白区用例（真实下发、真实鼠标不动），**没有把直写用于常规任务流程**，效果验证仍依赖 observe |
| vendor OCR 黄金样例 | 已固化 `testdata/ocr_replay_golden/`（真机 `StartUp` 帧 + ROI + 预期文本「今日配给」+ 分数 + 资源/模型/帧哈希，不含 token/write_key），纳入 `hash-manifest`；`xtask replay --ocr` 加载冻结 PP-OCRv6 引擎回放真实 `StartUp` 139 条 trace 与录制逐条一致（`identical=true`），`ocr=None` 仍会按预期在第 5 条显式分叉 |
| 跨平台 | 只有 **Windows 11 + MuMu** 真机验证；Linux 只有 Mock / fixture 与离线验收；macOS 未验证；打包为预留设计 |
| 传输层 | stdio JSON-RPC 已实现；loopback HTTP/SSE **未实现**（ADR-003 后置项） |
| 任务参数 | `Award` / `MailInspect` / `MailClaim` 只支持空参数 `{}`，非空参数显式 `unsupported`；`FightInspect` / `RecruitInspect` / `RecruitStart` / `MallInspect` / `MallBuyCredit` / `InfrastInspect` 仅支持空参数 `{}`；`FightStart` 仅支持 `{}` 或 `{"max_runs":1}`（`max_runs>1`/其他参数显式 `unsupported_capability`）；`StartUp` 的冷启动（`start_game_enabled=true`）与切换账号未验证 |
| GUI 范围 | 仅最小闭环：连接 / 租约 / 任务勾选 / 运行停止 / trace 浏览 / 直写与 kill switch 提示；不是完整 MAA GUI 的等价实现 |
| 平台与账号 | 仅 CN 客户端与官方 resource 快照 `bf524a2`；其它 client variant 未真机验证 |

## 6. 快速开始

完整步骤（含 vendor 准备、环境变量、离线门禁）见 **[`docs/QUICKSTART.md`](docs/QUICKSTART.md)**。最短路径：

```bash
cd maa-rs

# 1) 离线质量门（不需要模拟器）
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p xtask -- schemas --check

# 2) 启动 daemon（默认回环随机端口，写发现文件 daemon.json）
cargo run -p maa-daemon -- --resource vendor/MaaAssistantArknights/resource

# 3) 另一个终端：只读看状态
cargo run -p maa-cli -- status
cargo run -p maa-cli -- rpc rpc.discover
```

真机任务还需要 MuMu 模拟器（1280×720、国服客户端、停在「开始唤醒」）与 ADB 连接，见 [`docs/QUICKSTART.md`](docs/QUICKSTART.md) §4。

## 7. 仓库结构

```
maa-rs/
├── Cargo.toml                 # workspace（不含 apps/desktop）
├── config/ort-linux-glibc235.toml  # Ubuntu 22.04 动态链接模板（不生效；需要时复制到 .cargo/，已 gitignore）
├── .github/workflows/ci.yml   # Linux / Windows / Tauri 编译 CI（已在 GitHub Actions 实际执行）
├── scripts/
│   ├── verify-m0-ipc.sh       # 真实 maad/maa 生命周期·token·重连脚本（Linux，已实跑）
│   └── windows/               # bootstrap-vendor / verify-m0 / verify-m1-a2..a5 / run-daemon / build-desktop / ort-directml-guard / release-check
├── resource.lock              # 上游 resource / MaaTestSet / OCR 摘要锁定
├── crates/
│   ├── maa-types/             # 基础类型：Rect/Frame/TaskNode/NodeTrace/事件/状态/配置/错误
│   ├── maa-schema/            # JSON Schema（draft-07）生成与校验
│   ├── maa-resource/          # resource/ 加载、CN+variant 合并、模板索引、校验诊断（带 JSONPath）
│   ├── maa-vision/            # 模板匹配（OpenCV CCOEFF_NORMED）、PP-OCRv6（ort）、离线评估
│   ├── maa-controller/        # Runtime Surface（RuntimeProvider/FrameSource/InputSink/Supervisor）+ ADB/Mock
│   ├── maa-task/              # ProcessTask 引擎（MatchTemplate/OcrDetect/JustReturn + Click*/Swipe/Stop）
│   ├── maa-core/              # CoreService：状态机、队列、租约、事件/日志/轨迹环形缓冲、会话持久化
│   ├── maa-ipc/               # JSON-RPC 2.0 分发、WS 服务端/客户端、stdio、发现文件
│   ├── maa-daemon/            # `maad` 二进制：校验→加载→绑定 127.0.0.1→发现文件→服务；退出码 2/3/4
│   ├── maa-cli/               # `maa` 二进制：status/ping/rpc/resource/task/log/trace/config/control
│   ├── maa-mcp/               # 可选 MCP 薄网关（只读 / 受控写 / 直写）
│   ├── maa-replay/            # 离线回放、trace 差分、回放 lint
│   └── maa-desktop-core/      # GUI 侧逻辑核心（Tauri 壳只做薄适配）
├── xtask/                     # schemas / validate-resource / ocr-* / m2-coverage / startup-coverage / replay / diag-bundle / hash-manifest
├── schemas/                   # 生成的 *.schema.json（15 个，与代码同步，`xtask schemas --check` 校验）
├── testdata/                  # 离线夹具：OCR golden、模板匹配 oracle、故障 trace、M2 矩阵、MCP 握手
├── tools/gen_template_fixtures.py  # 54 例模板 oracle 生成器（cv2 4.11.0）
├── apps/desktop/              # Tauri 2 外壳（独立 workspace，不参与主 workspace 构建）
├── docs/                      # 架构 / 协议 / schema / ADR / 验收 / 合规 / 发布（索引见 docs/README.md）
└── vendor/                    # gitignored：上游 resource 快照、MaaTestSet、onnxruntime 动态库
```

## 8. 引擎边界

**边界原则**：不认识的节点、算法、参数、动作一律在 trace 里显式 `unsupported_*`，不静默降级、不猜测。

- **直接复用上游**：`resource/tasks/**/*.json`（解析、CN+variant 合并、校验、`resource.resolve_task` 查询，**不执行**未经实现的线上任务链）；`resource/template/**/*.png` 索引与模板；`PaddleOCR/{det,rec}/inference.onnx`、`rec/keys.txt`、`version.txt`、`ocr_config.json`；`tasks/hotfix/*.json`。
- **不支持的上游部分**：`PaddleCharOCR`、`resource/onnx/*.onnx`、`copilot/roguelike/custom_infrast/stronghold_protocol/Arknights-Tile-Pos/arps/minitouch/platform_diff` 等语义、`resource_android`、`interface.json`、`package-definition.json`。
- **已实现的算法**：`MatchTemplate`（Ccoeff、`templThreshold`、单/多 template、1280×720 基线 ROI 缩放）、`OcrDetect`（默认 det+rec、`text` 任一命中、子串匹配）、`JustReturn`。
- **已实现的动作**：`ClickSelf` / `ClickRect` / `DoNothing` / `Stop` / `Swipe`（`highResolutionSwipeFix=true` 与 `specialParams` 额外值显式 `unsupported_feature`）。
- **任务层**：实现 `StartUp` 闭包、`Award`（空参数、默认领奖）、`MailInspect` / `MailClaim`、`FightInspect` / `FightStart` 固定 1-7 自动安全导航 + 单关单次与 `RecruitInspect` / `RecruitStart` 公开招募单槽位最小切片、`MallInspect` / `MallBuyCredit` 信用商店最小切片、`InfrastInspect` 基建概览只读切片（`mail:inspect` / `fight:inspect` / `recruit:inspect` / `mall:inspect` / `infrast:inspect` 默认 AutoAllow 受内置预算限制，`mail:claim` / `fight:start` / `recruit:start` / `mall:buy_credit` 默认 Ask 仅人工授权且消耗类 grant 绑定当前 lease/epoch、禁止 `any`/`persistent`；`FightInspect` 仅只读识别当前关卡详情页（`StartButton1` / 代理状态）且零点击；`FightStart` 仅在人工授权后自动安全导航公告/大厅/终端到固定 1-7，`CloseAnno` 单 run 最多 1 次、其余导航节点最多 3 次（1800ms 为过渡等待），`FightStageTitle` / `FightSanityGuard` / `LastBattleStageGuard` 严格校验标题白名单/费用整串且固定 1-7 必须恰好 6/范围 `1..=30`/理智对 `cur/max` 与低分阈值，返回阶段仅正向 `EndOfAction` 确认后才 `ClickCorner`（黑加载/未知弹窗/空白只轮询并在 10s 超时 fail-closed 零点击），`StartButton2` preDelay 后重抓帧复查，单次开战后返回详情页 `StartButton1` 只读终止；`FightStart` 参数仅 `{}` 或 `{"max_runs":1}`；`RecruitStart` 仅允许标签选择页普通标签单次确认，高资/资深/稀有标签、加急/刷新确认/未知弹窗一律 fail-closed；`MallBuyCredit` 仅允许信用商店总览或商品详情浮层单次点击 `CreditShop-BuyIt`，源石/合成玉/凭证/付费/加急/刷新/未知弹窗与超时一律 fail-closed；`InfrastInspect` 仅基建概览只读模板识别，危险弹窗/未知页面 fail-closed，`InfrastShift` / `custom_infrast` 未实现；通用 `Fight` / `Recruit` / `Mall` / `Infrast` 完整闭包未实现）；`Mission` 在接口层映射到 `Award`；其余日常任务与肉鸽 / Copilot / SSS 显式 `unsupported`。
- **不可绕过的安全语义**：写操作需租约（`epoch`）、`command_id` 幂等、kill switch 撤销 AI 写入、直写双钥匙。

## 9. 环境与依赖

- Rust **1.92+**（workspace `rust-version = "1.92"`；Linux 实跑 1.100.1，Windows 为 MSVC 工具链）
- 系统库（Linux 开发机）：`libopencv-dev`（本机 4.5.4）、`libclang-dev`、`clang`
- 锁定版本：`opencv = "=0.102.0"`（`default-features = false, features = ["imgproc"]`）、`ort = "=2.0.0-rc.15"`（默认 features，内置 ONNX Runtime 1.31.0），详见 [`docs/architecture.md`](docs/architecture.md) §0.1-E。

### Windows（Win11）环境（已实测通过，2026-12-18）

| 变量 | 值（用户 Win11 实测环境） |
| --- | --- |
| `PATH`（追加） | `C:\Users\Yi41\.cargo\bin`、`C:\Program Files\LLVM\bin`、`C:\opencv\build\x64\vc16\bin` |
| `LIBCLANG_PATH` | `C:\Program Files\LLVM\bin` |
| `OPENCV_INCLUDE_PATHS` | `C:\opencv\build\include`（按实际安装目录核对） |
| `OPENCV_LINK_PATHS` | `C:\opencv\build\x64\vc16\lib`（按实际安装目录核对） |
| `OPENCV_LINK_LIBS` | `opencv_world510` |
| `CARGO_BUILD_JOBS` | `4` |

- **构建稳定性规避（实测）**：Windows 下 cargo 满并发构建 + link 后立即读取产物会触发 `rustc 0xc0000005`（access violation）；设置 `CARGO_BUILD_JOBS=4`（或 `cargo build -j 4`）后编译稳定通过。CI 的 Windows job 同样设置 `CARGO_BUILD_JOBS: "4"`。
- **DirectML 规避**：`ort-sys` 在 Windows 会复制 `DirectML.dll` 并可能触发符号链接权限问题（os error 5/32），用 `scripts\windows\ort-directml-guard.ps1` 规避；**不要为了绕过它删除整个 `target`**。
- **PowerShell 5.1**：`scripts\windows\*.ps1` 已用 `Invoke-Native` / `Run-ToFile` 包装原生命令（执行期间临时 `$ErrorActionPreference = "Continue"`），cargo 写到 stderr 的进度不会被当成终止性 `NativeCommandError`，只看退出码。
- 详细前置条件、`setx` 示例与排障见 [`docs/acceptance/windows-m0-checklist.md`](docs/acceptance/windows-m0-checklist.md) §1。

### vendor 目录准备（gitignored，需本地拉取）

**Windows 必须用 `scripts\windows\bootstrap-vendor.ps1`（或按清单 §1.2 手动带 `core.autocrlf=false` / `core.eol=lf`）**：Git for Windows 默认 `core.autocrlf=true` 会把 `resource\PaddleOCR\rec\keys.txt` 检出为 CRLF（SHA-256 `769e7f…` ≠ `resource.lock` 的 `b5f2bf…`），导致 `maa-ipc` 集成测试失败。`bootstrap-vendor.ps1` 会在 clone/checkout 前写入 `core.autocrlf=false`、`core.eol=lf`，并用 `Get-FileHash` 校验 keys.txt 哈希；若旧检出已被 CRLF 污染会按字节转回 LF 并复验（18708 行、74947 字节）。

```powershell
# Windows (Win11)
cd maa-rs
powershell -ExecutionPolicy Bypass -File scripts\windows\bootstrap-vendor.ps1
```

```bash
# Linux
cd maa-rs && mkdir -p vendor
# 1) 上游 resource 快照（resource.lock 锁定 commit）
git clone -c core.autocrlf=false -c core.eol=lf --filter=blob:none --no-checkout https://github.com/MaaAssistantArknights/MaaAssistantArknights vendor/MaaAssistantArknights
git -C vendor/MaaAssistantArknights config core.autocrlf false && git -C vendor/MaaAssistantArknights config core.eol lf
git -C vendor/MaaAssistantArknights checkout bf524a20b2c1028940f9fa00aeb46e11de65bde9 -- resource
# 2) MaaTestSet（OCR 评估子集来源）
git clone -c core.autocrlf=false -c core.eol=lf https://github.com/MaaAssistantArknights/MaaTestSet vendor/MaaTestSet
git -C vendor/MaaTestSet config core.autocrlf false && git -C vendor/MaaTestSet config core.eol lf
git -C vendor/MaaTestSet checkout dfb2238c3882a396026d9963e0b5c6fcc6c858c4
```

**ONNX Runtime 链接（关键，仅 Ubuntu 22.04 / glibc 2.35 开发机需要）**

`ort-sys 2.0.0-rc.15` 默认下载的静态库要求 glibc ≥ 2.38 / GCC 13，Ubuntu 22.04 链接会报 `__isoc23_strtoull` / `_M_replace_cold` 未定义。本机改用动态链接：

```bash
mkdir -p vendor/onnxruntime/lib
cp /opt/python3.12/lib/python3.12/site-packages/onnxruntime/capi/libonnxruntime.so.1.31.1 vendor/onnxruntime/lib/
cp /opt/python3.12/lib/python3.12/site-packages/onnxruntime/capi/libonnxruntime_providers_shared.so vendor/onnxruntime/lib/
ln -sf libonnxruntime.so.1.31.1 vendor/onnxruntime/lib/libonnxruntime.so
ln -sf libonnxruntime.so.1.31.1 vendor/onnxruntime/lib/libonnxruntime.so.1
```

仓库**不携带** `.cargo/config.toml`（`.cargo/` 已 gitignore），只保存模板 `config/ort-linux-glibc235.toml`（`ORT_LIB_LOCATION = vendor/onnxruntime/lib`、`ORT_PREFER_DYNAMIC_LINK=1`、`LD_LIBRARY_PATH`）。Ubuntu 22.04 开发机需要时：

```bash
mkdir -p .cargo && cp config/ort-linux-glibc235.toml .cargo/config.toml
# 或手动: export ORT_LIB_LOCATION="$PWD/vendor/onnxruntime/lib" ORT_PREFER_DYNAMIC_LINK=1 LD_LIBRARY_PATH="$PWD/vendor/onnxruntime/lib"
```

**Windows 不要有 `.cargo/config.toml`**：直接使用 `ort` 默认 `download-binaries` 静态链接链路——已由用户在 Win11 实测通过（`ort-sys` 下载 ONNX Runtime 1.31.0 Windows 预编译包并静态链接，`ocr-eval` 在该环境跑通，2026-12-18）。

## 10. 文档

完整索引（阅读路径、每份文档的用途与事实口径）见 **[`docs/README.md`](docs/README.md)**。

| 文档 | 内容 |
| --- | --- |
| [`docs/QUICKSTART.md`](docs/QUICKSTART.md) | 从零到跑通：环境、离线门禁、daemon / CLI、真机任务 |
| [`docs/STATUS.md`](docs/STATUS.md) | 单一事实表：已实现 / 已验证 / 未实现 / 不做什么 |
| [`docs/ROADMAP.md`](docs/ROADMAP.md) | 未做清单与前置条件、明确不做的范围 |
| [`docs/README.md`](docs/README.md) | 文档索引：架构 / 协议 / 验收 / ADR / 风险 / 与原版对比 |
| [`docs/architecture.md`](docs/architecture.md) | 计划与架构 v0.3（§0.1 A–F 六项确认、crate 划分、控制接口、GUI 范围、分阶段验收） |
| [`docs/protocol.md`](docs/protocol.md) | `maad` JSON-RPC 协议、发现文件、错误码、订阅补发、退出码与降级语义 |
| [`docs/schemas.md`](docs/schemas.md) | 15 个 JSON Schema、强类型映射、诊断 JSONPath 约定、NodeTrace 字段与 reason_code |
| [`docs/mcp.md`](docs/mcp.md) | MCP 网关三种模式（只读 / 受控写 / 直写）与两把钥匙、kill switch |
| [`docs/ai-quickstart.md`](docs/ai-quickstart.md) | AI 客户端如何只靠 RPC/CLI 理解与操控 daemon |
| [`docs/comparison.md`](docs/comparison.md) | 与原版 MAA 的优势、边界与不做的事 |
| [`docs/compliance/THIRD_PARTY.md`](docs/compliance/THIRD_PARTY.md) | 第三方依赖与资源来源清单（含许可证列与风险提示） |
| [`docs/release/reproducible-build.md`](docs/release/reproducible-build.md) | 版本锁定、可复现构建、发布前检查 |
| [`docs/acceptance/`](docs/acceptance/) | M0 / M1-A / M1-B / M2 / P0 逐条验收证据 |
| [`docs/adr/`](docs/adr/) | 架构决策记录（ADR-002 观察与 trace、ADR-003 MCP 与直写、ADR-004 P2 工程化、ADR-005 Policy、ADR-006 Runtime Surface） |
| [`docs/m1-kickoff.md`](docs/m1-kickoff.md) | M1 门禁（M1-A → M1-B）、任务拆分 A0–A6（历史文档） |
| [`AGENTS.md`](AGENTS.md) | 给 AI 编码助手的仓库约定 |

## 合规与免责

- 本项目以 **AGPL-3.0-only** 发布；上游 MaaAssistantArknights 的代码与资源遵循其自身 AGPL-3.0 许可。仓库**不包含完整的上游 resource / vendor 内容**（`vendor/` 由 `resource.lock` 固定并 gitignore），但**提交了 `testdata/` 离线测试夹具**，其中含少量模板截图与帧图，仅用于离线回归与模板匹配 oracle。
- 模板图来自游戏画面截图，**游戏美术著作权归游戏权利人**；再分发前需单独评估。第三方依赖与资源来源、许可证列与风险提示记录在 [`docs/compliance/THIRD_PARTY.md`](docs/compliance/THIRD_PARTY.md)；维护者已完成人工核对，该清单基于人工比对整理，**不构成法律结论**。
- 根目录的 [`README-b4cb5d9-overlay.md`](README-b4cb5d9-overlay.md)、[`README-m2ux-overlay.md`](README-m2ux-overlay.md)、[`TESTS-b4cb5d9-overlay.md`](TESTS-b4cb5d9-overlay.md) 是历史基线增量留存，不代表当前状态。
- 使用自动化工具可能违反游戏服务条款，账号风险由使用者自担；本项目不提供绕过游戏反作弊或规避服务条款的能力。
- 本项目与 MaaAssistantArknights 官方、鹰角网络（Hypergryph）均无隶属或背书关系。
