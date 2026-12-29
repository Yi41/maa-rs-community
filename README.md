<div align="center">

<h1>maa-rs</h1>

<p><strong>把 MAA 的任务语义，装进一个可观测、可回放、对 AI 安全的 Rust 内核。</strong></p>

<p>
MaaAssistantArknights 的非官方社区重写 · 复用上游 <code>resource/</code> 任务语义 · 无头 daemon + JSON-RPC · Tauri 2 桌面端 · CLI / MCP 原生接入
</p>

<p>
<a href="https://github.com/Yi41/maa-rs-community/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/Yi41/maa-rs-community/actions/workflows/ci.yml/badge.svg?branch=main"></a>
<img alt="License" src="https://img.shields.io/badge/license-AGPL--3.0--only-1f2937?style=flat-square">
<img alt="Rust" src="https://img.shields.io/badge/rust-1.92%2B-b7410e?style=flat-square&logo=rust&logoColor=white">
<img alt="Real device" src="https://img.shields.io/badge/real%20device-Win11%20%C2%B7%20MuMu%20%2B%20PC-15803d?style=flat-square">
<img alt="Schemas" src="https://img.shields.io/badge/JSON%20Schema-15-2563eb?style=flat-square">
<img alt="Status" src="https://img.shields.io/badge/milestone-v0.2.0-7c3aed?style=flat-square">
</p>

<p>
<a href="docs/QUICKSTART.md"><b>快速开始</b></a> ·
<a href="docs/STATUS.md"><b>完成度</b></a> ·
<a href="docs/ROADMAP.md"><b>路线图</b></a> ·
<a href="docs/mcp.md"><b>MCP 接入</b></a> ·
<a href="docs/architecture.md"><b>架构</b></a> ·
<a href="docs/README.md"><b>文档索引</b></a>
</p>

</div>

> [!IMPORTANT]
> **非官方社区重写。** 本项目与 MaaAssistantArknights 官方、鹰角网络均无隶属或背书关系，不是官方发行版，也**不是原版的功能等价替代**：当前只覆盖少量任务的最小切片，详见下方[能力矩阵](#能力矩阵)与 [`docs/STATUS.md`](docs/STATUS.md)。

<br>

## 设计原则

<table>
<tr>
<td width="33%" valign="top">

**解耦的无头内核**

任务由 `maad` daemon 承载，GUI、CLI、MCP、AI 都只是客户端。关掉 GUI，任务照跑；重开 GUI，接回同一份租约。

</td>
<td width="33%" valign="top">

**每一步都有证据**

每个决策落一条 `NodeTrace`：观察 → 决策 → 下发 → 验证。一次 `trace.query` 就能回答**在哪失败、为什么、动作是否生效**。

</td>
<td width="33%" valign="top">

**可复现**

离线回放 + 决策差分定位第一处分叉；`resource.lock` 与哈希清单锁定资源和依赖；诊断包脱敏、不含像素。

</td>
</tr>
<tr>
<td valign="top">

**单写者与线性化**

写操作必须持有租约并带 `epoch`；`command_id` 幂等；所有设备写入走同一个线性化点，任务和 AI 不会同时点屏幕。

</td>
<td valign="top">

**AI 原生，但默认只读**

`rpc.discover` 自描述 + 15 个 JSON Schema，AI 不读源码也能理解能力边界。写权限只能由人类用启动参数逐层打开。

</td>
<td valign="top">

**不静默降级**

不认识的节点、算法、参数、动作一律显式 `unsupported_*`。动作只报 `accepted / unknown`，从不伪造"已验证"。

</td>
</tr>
</table>

<br>

## 能力矩阵

<sub>● Win11 真机验证 &nbsp;·&nbsp; ◐ 最小切片 / 离线跨层 PASS（待自然真机复验） &nbsp;·&nbsp; ○ 未实现，接口层显式 <code>unsupported</code></sub>

| 任务 | 状态 | 范围 | 证据 |
| :-- | :-: | :-- | :-- |
| `StartUp` | ● | 完整闭包（含 `StartWithSanity` 等）；冷启动与切换账号未验证 | [m1-a3](docs/acceptance/m1-a3-report.md) · [m1-b](docs/acceptance/m1-b-report.md) |
| `Award` | ● | 默认领奖，空参数；`Mission` 在接口层显式映射为 `Award`；低风险奖励领取，`input:tap/swipe` 保持 AutoAllow；Win11 PC `1269×713` 已真机验证（`5/5` 点击 accepted） | [m2-award](docs/acceptance/m2-award-slice.md) · [win11-pc](docs/acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md) |
| `AwardInspect` | ● | 只读当前任务页/标签（支持从大厅自动只读导航）；日常、周常、大厅、150ms 过渡帧与领取弹窗打开均零领取点击（异常场景 fail-closed） | [m2-award-inspect](docs/acceptance/m2-award-inspect-slice.md) |
| `MailInspect` / `MailClaim` | ◐ | 无红点早退、自然红点 `MailInspect` 只读与未授权 `MailClaim` 在 `ReceiveMail` 被 Ask 拒绝均真机 PASS（零领奖点击）；**普通低价值邮件单次授权领取待补验**（不领高价值/活动歧义项） | [m2-mail](docs/acceptance/m2-mail-slice.md) |
| `FightInspect` / `FightStart` | ◐ | 自动安全导航到**固定 1-7** + 单关单次；Win11 MuMu（`182→177`）与 PC 原生 `1269×713`（`2c6bdd2` 扩宽标题 ROI 后 `196→190`，`5/5` 点击 accepted，战前/战后 `SanityInspect` 精确扣减 `-6`）均真机 PASS；离线失败/掉线/撤退守卫零后续点击 | [m2-fight](docs/acceptance/m2-fight-slice.md) · [coverage](docs/acceptance/m2-fight-coverage.md) · [win11-pc](docs/acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md) |
| `GenericFight` | ◐ | v0.2.0 通用关卡/资源本/活动导航与单/多局战斗切片；不碎石/不吃药/代理失败即停；离线跨层测试 PASS（待自然真机复验） | [STATUS](docs/STATUS.md) |
| `SanityInspect` | ● | 1-7 详情页（`117/201`）与大厅（`201/201`；PC `1269×713` 战后 `190/201`）零点击只读；严格解析、双锚点确认大厅，其他界面 fail-closed | [m2-sanity](docs/acceptance/m2-sanity-slice.md) · [win11-pc](docs/acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md) |
| `RecruitInspect` / `RecruitStart` | ◐ | 公开招募**单槽位单次**，只用普通标签；高资 / 资深 / 稀有一律 fail-closed（实测许可 `47 → 46`）；`RecruitInspect` 支持大厅自动只读导航 | [m2-recruit](docs/acceptance/m2-recruit-slice.md) |
| `RecruitAuto` | ◐ | v0.2.0 多槽位收菜 + 普通标签 `09:00` 实时 OCR 核验派发；高资/资深/稀有零点击拦回人工复核；离线跨层测试 PASS（待自然真机复验） | [STATUS](docs/STATUS.md) |
| `MallInspect` / `MallBuyCredit` | ◐ | 信用商店总览只读（支持大厅自动只读导航）+ **单次**信用点购买普通商品（MuMu 实测 `679 → 629`；Win11 PC `1269×713` `MallInspect` 实测 `14/300` 售罄安全跳过购买） | [m2-mall](docs/acceptance/m2-mall-slice.md) · [win11-pc](docs/acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md) |
| `MallAuto` | ◐ | v0.2.0 每日免费信用领取 + 多件白名单普通材料购买（**仅人类授权，AI 拒绝**，单件 `≤200` / 每日 `≤500`）；离线跨层测试 PASS（待自然真机复验） | [STATUS](docs/STATUS.md) |
| `InfrastInspect` | ◐ | 基建概览**只读**识别（支持大厅自动只读导航），零换班点击；通知字段有图标 `true` / 无图标 `false` 均真机验证 | [m2-infrast](docs/acceptance/m2-infrast-slice.md) |
| `InfrastCollect` | ◐ | 仅基建铃铛通知收取（不换班）；Win11 PC `1269×713` 真机 `6 → 2`（`4/4` 点击 accepted，单轮制造 toast 短暂遮挡贸易站）；多分类收取与 toast 消散后复检修复已合入 `a1d223b`（离线单测覆盖，多分类全清待真机复验） | [win11-pc](docs/acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md) |
| `InfrastShift` | ◐ | v0.2.0 基建排班与换班（支持 MAA / 一图流 JSON 导入、`243`/`153`/`252`/`333`、多班次轮转持久化、心情阈值宿舍轮换、定向无人机加速与零点击只读预演 `infrast.preview_shift`）；离线跨层测试 PASS（待自然真机复验） | [STATUS](docs/STATUS.md) |
| `Annihilation` | ◐ | v0.2.0 每周剿灭（PRTS 代理卡优先，无代理卡干净跳过，满额/低于理智下限停机）；离线跨层测试 PASS（待自然真机复验） | [STATUS](docs/STATUS.md) |
| `DailyRun` | ◐ | v0.2.0 持久化日常编排执行器，逐项过 Policy 门禁并审计跳过/失败；离线跨层测试 PASS（待自然真机复验） | [STATUS](docs/STATUS.md) |
| 通用聚合名 `Fight` / `Recruit` / `Mall` / `Infrast` | ○ | 上游聚合任务名仍显式 `unsupported`（请使用上方具体切片） | [m2-matrix](docs/acceptance/m2-matrix.md) |
| 肉鸽 / Copilot / SSS | ○ | 不在当前范围 | [ROADMAP](docs/ROADMAP.md) |

消耗资源或不可逆的动作（`fight:start`、`recruit:start`、`mall:buy_credit`、`mail:claim`）默认 **Ask**，必须由人工授权并带预算；只读检查（`*:inspect`）默认在内建预算内自动放行。

<details>
<summary><b>控制、恢复与工具链（均已实际验证）</b></summary>

<br>

| 能力 | 结果 |
| :-- | :-- |
| Win11 PC 原生客户端全栈验收（`0 P0 / 0 P1 / 0 P2`，`pc_window:明日方舟` `1269×713`，`maa doctor --bench 5` `40.39 FPS` / `p50 24.67 ms` / `p95 25.16 ms`，`maa-desktop` 7/7 只读验收） | [通过](docs/acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md) |
| 暂停 / 恢复 / 停止（含停止屏障） | Win11 真机通过 |
| 租约：`epoch` 递增、`command_id` 重试、重启后旧凭证被拒 | Win11 真机通过 |
| GUI 关闭后任务继续，重开后接回租约 | Win11 真机通过 |
| ADB 断线 → `error` + GUI 横幅，重连恢复 | Win11 真机通过 |
| `trace.jsonl` 与 `trace.query` 逐行一致，按 run 过滤 | Win11 真机通过 |
| `observe.screenshot` 只读截图（2 s 限流，运行中由任务持有） | Win11 真机通过 |
| MCP 只读、受控写与直写两把钥匙、kill switch | Win11 真机通过 |
| P0 写一致性 / CoopGrant（离线 170 个测试 + 真机） | 通过 |
| 资源校验：官方快照 `bf524a2`，4076 节点 / 2918 模板，0 error | 通过 |
| 模板匹配对照 cv2 oracle 54 例（分数差 ≤ 6e-6）；PP-OCRv6 离线评估 95/95 | 通过 |
| 真机 `StartUp` 139 条 trace 在 `xtask replay --ocr` 下 `identical=true` | 通过 |
| `hash-manifest --check`、`release-check.ps1`、GitHub Actions 4 个 job（`ci hygiene` / `linux` / `windows` / `desktop-windows`） | 通过 |

完整证据见 [`docs/STATUS.md`](docs/STATUS.md) 与 [`docs/acceptance/`](docs/acceptance/)。

</details>

<br>

## 架构

```mermaid
flowchart LR
  subgraph C[" 客户端 "]
    direction TB
    GUI["Tauri 2 GUI"]
    CLI["maa CLI"]
    MCP["maa-mcp 网关"]
    AI["任意 JSON-RPC 客户端"]
  end

  subgraph D[" maad · 单进程 daemon "]
    direction TB
    IPC["maa-ipc<br/>JSON-RPC 2.0"]
    CORE["maa-core<br/>状态机 · 队列 · 租约 · Policy · 轨迹"]
    TASK["maa-task<br/>ProcessTask 引擎"]
    VIS["maa-vision<br/>模板匹配 · PP-OCRv6"]
    CTRL["maa-controller<br/>Runtime Surface · ADB"]
    RES["maa-resource<br/>加载 · 合并 · 校验"]
    IPC --> CORE --> TASK
    TASK --> VIS
    TASK --> CTRL
    CORE --> RES
  end

  GUI & CLI & AI -- "WS + Bearer" --> IPC
  MCP -- "WS + Bearer" --> IPC
  CTRL --> DEV[("模拟器 / PC 客户端<br/>1280×720 · 1269×713")]

  classDef client fill:#eef2ff,stroke:#6366f1,color:#1e1b4b
  classDef core fill:#f8fafc,stroke:#334155,color:#0f172a
  classDef device fill:#ecfdf5,stroke:#059669,color:#064e3b
  class GUI,CLI,MCP,AI client
  class IPC,CORE,TASK,VIS,CTRL,RES core
  class DEV device
```

所有设备写入——任务动作和直写——都经过同一条线性化链路：

```mermaid
flowchart LR
  R["请求<br/>任务 · GUI · CLI · MCP"] --> G{"权限闸门<br/>租约 · epoch · 写密钥 · allowlist"}
  G -- 拒绝 --> X["stale_or_missing_lease<br/>write_denied · tool_not_enabled"]
  G -- 通过 --> E["DeviceWriteExecutor<br/>单写线性化点"]
  E --> L["停止屏障 · kill latch"]
  L --> P["Policy 两阶段预算<br/>deny · ask · auto_allow"]
  P --> S["InputSink<br/>ADB / Win32 tap · swipe"]
  S --> T["NodeTrace<br/>accepted · unknown"]
```

<sub>更多取舍见 <a href="docs/architecture.md"><code>docs/architecture.md</code></a> 与 <a href="docs/adr/"><code>docs/adr/</code></a>（ADR-002 观察与 trace · ADR-003 MCP 与直写 · ADR-004 工程化 · ADR-005 Policy · ADR-006 Runtime Surface）。</sub>

<br>

## 安全模型

| 谁 | 默认 | 如何获得写权限 |
| :-- | :-- | :-- |
| 本地客户端（持有 bearer token） | **只读**：状态、trace、日志、只读截图 | `control.acquire` 获取租约；写密钥只给 GUI 和 CLI |
| AI（`owner = ai`） | **只读** | 需要独立的 `MAA_RS_AI_WRITE_KEY`；只能调用 allowlist；**永远不能接管人类** |
| 直写（tap / swipe） | **关闭** | daemon `--direct-input` **且** MCP 网关 `--direct-write`，两把钥匙缺一不可 |

- **权限只来自启动参数。** 没有任何 RPC 或 MCP 工具能提升权限，AI 也不能调用 `policy.grant` / `policy.revoke`。
- **kill switch 一键拔线。** `control.kill_switch` 不需要租约、幂等，CLI 与 GUI 都能触发：停止 AI 的运行、撤销其租约，daemon 重启前 AI 无法重新获取。人类租约不受影响。
- **MCP 工具逐层可见。** 共 **28** 个工具：默认只读暴露 **18** 个；`--allow-write` 后 **25** 个；再加 `--direct-write` 为 **27** 个；再加 `--allow-config-patch` 为 **26** 个（与 `--direct-write` 叠加时为 **28** 个，详见 [`docs/STATUS.md`](docs/STATUS.md) §1）。

> [!NOTE]
> 仓库与文档中不包含 bearer token、`write_key`、`daemon*.json`、发现文件或任何个人凭据，这些文件都在 `.gitignore` 中。

<br>

## 快速开始

> 完整步骤（vendor 准备、环境变量、真机任务）见 **[`docs/QUICKSTART.md`](docs/QUICKSTART.md)**。

```bash
# 1. 离线质量门：不需要模拟器
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p xtask -- schemas --check

# 2. 启动 daemon：只绑定 127.0.0.1 随机端口，写出发现文件
cargo run -p maa-daemon -- --resource vendor/MaaAssistantArknights/resource

# 3. 另开一个终端，只读查看
cargo run -p maa-cli -- status
cargo run -p maa-cli -- rpc rpc.discover
```

### 便携发行包与一键启动桌面端（Windows）

- **便携发行包**：GitHub Releases 已发布 `v0.1.0`；`.github/workflows/release-windows.yml` 自动打包 `maa-rs-windows-x64.zip`（含 `maad.exe`、`maa.exe`、`maa-desktop.exe`、`LICENSE`、`NOTICE`、`resource.lock`、`start-maa-desktop.ps1`、`bootstrap-vendor.ps1`）与 `SHA256SUMS.txt`，并通过 clean-PATH 冒烟测试。解压后运行 `bootstrap-vendor.ps1` 拉取固定快照资源，再运行 `start-maa-desktop.ps1` 即可启动。
- **PRTS 桌面端**：含日常主页 / 工程遥测调试台双视图、一键预检授权弹窗、只读实时帧追踪 + 光学目标锁定 HUD、自定义日常方案、**原生系统托盘与关闭最小化到托盘**，以及**本地基建管家**（社区 MAA / 一图流排班 JSON 导入、零点击只读预演 `infrast.preview_shift`、本地定时倒计时与默认关闭的脱敏回环 Webhook 战报）。

使用 [scripts/windows/start-maa-desktop.ps1](scripts/windows/start-maa-desktop.ps1) 自动检测并复用在线 `maad`；若未运行，则以默认**只读安全模式**在后台启动 `maad` 并打开 `maa-desktop`（同时支持源码仓库布局与便携发布包同目录布局）：

```powershell
# 直接复用已有构建或便携包启动
powershell -ExecutionPolicy Bypass -File scripts\windows\start-maa-desktop.ps1

# 若缺少 release 产物，先执行 --release --locked 构建再启动
powershell -ExecutionPolicy Bypass -File scripts\windows\start-maa-desktop.ps1 -Build
```

该脚本不会传入 `--direct-input`、`--ai-allow-config-patch` 或 `--allow-ai-consuming`；默认只读，写权限仍需由用户按需显式打开。

真机任务还需要 MuMu 模拟器（1280×720、国服客户端）与 ADB 连接，或《明日方舟》PC 原生客户端（已实测 `pc_window:明日方舟` `1269×713`，`foreground_only` 模式），见 [`QUICKSTART.md` §4](docs/QUICKSTART.md) 与 [Win11 PC 全栈验收报告](docs/acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md)。

<br>

## 四种入口

| 入口 | 适合 | 起步 |
| :-- | :-- | :-- |
| **桌面 GUI** | 日常操作、看诊断 | [start-maa-desktop.ps1](scripts/windows/start-maa-desktop.ps1)，或 `scripts\windows\build-desktop.ps1 -Run` / `apps/desktop` 下 `cargo tauri dev` |
| **CLI** | 脚本、排障 | `maa status` · `maa task append --type Award --params '{}'` · `maa kill-switch` |
| **MCP** | AI 助手 | `maa-mcp`（stdio，默认只读），见 [`docs/mcp.md`](docs/mcp.md) |
| **JSON-RPC** | 自定义客户端 | 回环 WebSocket + Bearer，先调 `rpc.discover`，见 [`docs/protocol.md`](docs/protocol.md) |

**一次查询，回答三个问题** —— `maa rpc trace.query '{"limit":1,"tail":true}'`，返回中的诊断字段大致是这样（示例）：

```jsonc
"diagnostic": {
  "last_successful_node": "StartUp",
  "first_failed_node": "AwardBegin",          // 在哪失败
  "reason_code": "timeout_no_next_matched",   // 为什么
  "candidates": [{ "target": "Award@ReceiveAll", "matched": false, "reason": "below threshold" }],
  "last_device_action": {                     // 动作是否生效
    "dispatch_status": "accepted",
    "verification": "unknown"
  },
  "recovery": "Inspect core.status and recapture; do not replay clicks"
}
```

<br>

## 边界

> [!WARNING]
> 这一节比上面的能力矩阵更重要：以下是当前的真实边界，不要据此做超出范围的承诺。

| 方面 | 现状 |
| :-- | :-- |
| 任务覆盖 | 只有上表中的任务与切片；远未达到原版覆盖，不使用"1:1 复刻""全功能"之类的说法 |
| 平台 | 已在 **Windows 11 + MuMu（ADB）** 与 **Windows 11 + 《明日方舟》PC 原生客户端**（`pc_window:明日方舟` `1269×713`、`foreground_only`）完成真机验证；Linux 只有 Mock / fixture 离线验收；macOS 未验证 |
| 分辨率 | 以 **1280×720** 为基线；`ViewportTransform` 多分辨率归一化已通过离线测试（`1600×900` / `1920×1080` / `2560×1440` / `21:9`），PC 原生客户端已真机验证 **1269×713**（16:9，见 [Win11 PC 验收报告](docs/acceptance/windows-11-pc-fullstack-acceptance-2026-12-27.md)） |
| 客户端与资源 | 只验证过国服与官方资源快照 `bf524a2`；不追上游最新资源 |
| 视觉栈 | 冻结为 `MatchTemplate` + `OcrDetect`（PP-OCRv6）；`PaddleCharOCR`、`resource/onnx/*` 不支持 |
| 直写 | 权限闸门已真机验证；真实下发只覆盖 P0 安全空白区用例，**没有用于常规任务流程** |
| PC Window Surface | **已合入 `main`**（`crates/maa-controller/src/pc_window.rs`、`crates/maa-controller/src/win32_backend/`）并完成 Win11 `1269×713` 真机全栈验收（含 `PrintWindow` 挂起防护 `b14a825` 与 `foreground_only` 焦点守卫）；原 PoC 分支归档为 tag `archive/pc-surface-poc` |
| 传输层 | stdio、回环 WS 及回环 **HTTP/SSE**（`crates/maa-ipc/src/http/`：`POST /rpc`、`GET /health`、`GET /events`，离线 5 tests PASS）均已实现 |
| 基线状态 | v0.2.0 分支 `feat/pc-full-daily-closure`（`edabddb`）在 `0 P0 / 0 P1 / 0 P2` 收敛基线之上新增完整日常切片、本地基建排班管家与只读预演；新增切片仍待自然真机复验，详见 [`docs/STATUS.md`](docs/STATUS.md) |
| GUI | PRTS 桌面端（Tauri 2，双视图 + 系统托盘 + 社区排班预演与定时倒计时；Win11 只读 7/7 UIA 验收 PASS，v0.2.0 新增交互已做离线校验）；不是原版 GUI 的等价实现 |

<br>

## 仓库结构

<details>
<summary><b>展开目录树</b></summary>

```text
maa-rs/
├── crates/
│   ├── maa-types/         基础类型：Rect / Frame / TaskNode / NodeTrace / 事件 / 状态 / 配置 / 错误
│   ├── maa-schema/        JSON Schema（draft-07）生成与校验
│   ├── maa-resource/      resource/ 加载、CN + variant 合并、模板索引、带 JSONPath 的校验诊断
│   ├── maa-vision/        模板匹配（OpenCV CCOEFF_NORMED）、PP-OCRv6（ONNX Runtime）、离线评估
│   ├── maa-controller/    Runtime Surface（FrameSource / InputSink / Supervisor）+ ADB / Mock
│   ├── maa-task/          ProcessTask 引擎
│   ├── maa-core/          状态机、队列、租约、Policy、事件 / 日志 / 轨迹环形缓冲、会话持久化
│   ├── maa-ipc/           JSON-RPC 2.0 分发、WS 服务端 / 客户端、stdio、发现文件
│   ├── maa-daemon/        maad：校验 → 加载 → 绑定 127.0.0.1 → 发现文件 → 服务
│   ├── maa-cli/           maa：status / rpc / task / trace / config / control …
│   ├── maa-mcp/           可选 MCP 薄网关（只读 / 受控写 / 直写）
│   ├── maa-replay/        离线回放、决策差分、trace lint
│   └── maa-desktop-core/  GUI 侧逻辑核心（Tauri 壳只做薄适配）
├── apps/desktop/          Tauri 2 外壳（独立 workspace）
├── xtask/                 schemas · validate-resource · ocr-* · *-coverage · replay · diag-bundle · hash-manifest
├── schemas/               15 个生成的 *.schema.json（xtask schemas --check 校验）
├── testdata/              离线夹具：OCR golden、模板 oracle、故障 trace、M2 矩阵、MCP 握手
├── scripts/               verify-m0-ipc.sh · windows/（bootstrap-vendor、release-check、build-desktop …）
├── docs/                  架构 · 协议 · Schema · ADR · 验收 · 合规 · 发布
├── resource.lock          上游 resource / MaaTestSet / OCR 资产锁定
└── vendor/                gitignored：上游资源快照、MaaTestSet、ONNX Runtime
```

</details>

<br>

## 环境与依赖

Rust **1.92+** · `opencv = "=0.102.0"` · `ort = "=2.0.0-rc.15"`（内置 ONNX Runtime 1.31.0，只用 CPU 执行器）。版本锁定与发布前检查见 [`docs/release/reproducible-build.md`](docs/release/reproducible-build.md)。

<details>
<summary><b>Windows 11（已实测）</b></summary>

<br>

| 变量 | 值 |
| :-- | :-- |
| `PATH` 追加 | `%USERPROFILE%\.cargo\bin`、LLVM 的 `bin`、OpenCV 的 `x64\vc16\bin` |
| `LIBCLANG_PATH` | LLVM 的 `bin` 目录，例如 `C:\Program Files\LLVM\bin` |
| `OPENCV_INCLUDE_PATHS` | 例如 `C:\opencv\build\include` |
| `OPENCV_LINK_PATHS` | 例如 `C:\opencv\build\x64\vc16\lib` |
| `OPENCV_LINK_LIBS` | `opencv_world510` |
| `CARGO_BUILD_JOBS` | `4`（满并发会触发 `rustc 0xc0000005`） |

- **DirectML**：`ort-sys` 会复制 `DirectML.dll`，可能触发 os error 5 / 32，用 `scripts\windows\ort-directml-guard.ps1` 规避，不要删除整个 `target`。
- **不要**在 Windows 上放 `.cargo/config.toml`，直接走 `ort` 默认的 `download-binaries` 静态链接。
- 详细前置条件与排障见 [`docs/acceptance/windows-m0-checklist.md`](docs/acceptance/windows-m0-checklist.md) §1。

</details>

<details>
<summary><b>vendor 目录准备</b></summary>

<br>

Windows **必须**用脚本拉取：Git for Windows 默认的 `core.autocrlf=true` 会把 `keys.txt` 检出为 CRLF，哈希与 `resource.lock` 不符，集成测试会失败。

```powershell
powershell -ExecutionPolicy Bypass -File scripts\windows\bootstrap-vendor.ps1
```

Linux：

```bash
mkdir -p vendor
git clone -c core.autocrlf=false -c core.eol=lf --filter=blob:none --no-checkout \
  https://github.com/MaaAssistantArknights/MaaAssistantArknights vendor/MaaAssistantArknights
git -C vendor/MaaAssistantArknights checkout bf524a20b2c1028940f9fa00aeb46e11de65bde9 -- resource

git clone -c core.autocrlf=false -c core.eol=lf \
  https://github.com/MaaAssistantArknights/MaaTestSet vendor/MaaTestSet
git -C vendor/MaaTestSet checkout dfb2238c3882a396026d9963e0b5c6fcc6c858c4
```

</details>

<details>
<summary><b>Ubuntu 22.04（glibc 2.35）的 ONNX Runtime 链接</b></summary>

<br>

`ort-sys` 默认下载的静态库需要 glibc ≥ 2.38，22.04 上链接会失败。改用动态链接：把 ONNX Runtime 1.31.x 的 `libonnxruntime.so*` 放到 `vendor/onnxruntime/lib/`，然后：

```bash
mkdir -p .cargo && cp config/ort-linux-glibc235.toml .cargo/config.toml
```

`.cargo/` 已 gitignore，**不要提交**；Windows 和 CI 必须走默认的静态链路。

</details>

<br>

## 文档

| 想要 | 去看 |
| :-- | :-- |
| 5 分钟在本机跑起来 | [`docs/QUICKSTART.md`](docs/QUICKSTART.md) |
| 现在到底做到哪一步 | [`docs/STATUS.md`](docs/STATUS.md) |
| 还没做什么、为什么 | [`docs/ROADMAP.md`](docs/ROADMAP.md) |
| 与原版 MAA 的优势和边界 | [`docs/comparison.md`](docs/comparison.md) |
| 协议、错误码、订阅补发 | [`docs/protocol.md`](docs/protocol.md) · [`docs/schemas.md`](docs/schemas.md) |
| 让 AI 接入 | [`docs/ai-quickstart.md`](docs/ai-quickstart.md) · [`docs/mcp.md`](docs/mcp.md) |
| 目标驱动的日常管家（框架） | [`docs/agent.md`](docs/agent.md) · [`ADR-007`](docs/adr/ADR-007-agent-layer.md) |
| 设计决策 | [`docs/architecture.md`](docs/architecture.md) · [`docs/adr/`](docs/adr/) |
| 验收证据 | [`docs/acceptance/`](docs/acceptance/) |
| 给 AI 编码助手交接 | [`AGENTS.md`](AGENTS.md) |
| 按角色浏览全部文档 | [`docs/README.md`](docs/README.md) |

<br>

## 许可与免责

- 以 **AGPL-3.0-only** 发布，见 [`LICENSE`](LICENSE) 与 [`NOTICE`](NOTICE)。上游 MaaAssistantArknights 的代码与资源遵循其自身的 AGPL-3.0 许可。
- 仓库**不包含**完整的上游资源（`vendor/` 由 `resource.lock` 固定并 gitignore），但提交了 `testdata/` 离线夹具，其中有少量模板截图与 ROI 帧图，仅用于离线回归。
- 模板图来自游戏画面，**游戏美术著作权归游戏权利人所有**，再分发前需单独评估。第三方依赖与资源来源见 [`docs/compliance/THIRD_PARTY.md`](docs/compliance/THIRD_PARTY.md)，该清单**不构成法律结论**。
- 使用自动化工具可能违反游戏服务条款，账号风险由使用者自行承担。本项目不提供绕过反作弊或规避服务条款的能力。
- 历史 `b4cb5d9` / M2-UX 增量说明文件已从根目录清理（保留于 git 历史），当前状态以本文档、`docs/STATUS.md` 与 `docs/acceptance/` 为准。

<div align="center">
<br>
<sub>maa-rs · unofficial community rewrite · AGPL-3.0-only</sub>
</div>
