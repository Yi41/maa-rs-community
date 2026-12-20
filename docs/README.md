# maa-rs 文档索引

本索引把仓库里的文档串成一条可读的线：**项目是什么 → 怎么设计的 → 协议/数据长什么样 → 验证做到了哪一步 → 还剩什么没做 → 发布前要核对什么**。

> 事实口径（全文通用）：只写实际执行过的验证；未执行的明确标为「未验证 / definition only / 待核对」。不使用「1:1 复刻」「全功能覆盖」这类说法。当前只验证了 `StartUp` 与 `Award` 两个任务，真机环境只有 Windows 11 + MuMu。

## 1. 建议阅读路径

| 你是谁 / 想干什么 | 按顺序读 |
| --- | --- |
| 第一次接触这个仓库 | 根 [`README.md`](../README.md) §1 定位 → §2 架构 → §4 已验证范围 → §5 未验证项 |
| 想判断「能不能替代原版 MAA」 | [`comparison.md`](comparison.md) → 根 `README.md` §5 → [`acceptance/m2-matrix.md`](acceptance/m2-matrix.md) |
| 想接 AI / 写自动化客户端 | [`ai-quickstart.md`](ai-quickstart.md) → [`protocol.md`](protocol.md) → [`schemas.md`](schemas.md) → [`mcp.md`](mcp.md) |
| 想审计安全性（租约 / 直写 / kill switch / Policy） | [`adr/ADR-003-mcp-gateway.md`](adr/ADR-003-mcp-gateway.md) → [`adr/ADR-005-policy-diagnosis-automation.md`](adr/ADR-005-policy-diagnosis-automation.md) → [`mcp.md`](mcp.md) → [`protocol.md`](protocol.md) → [`adr/ADR-002-m2-ux-gui-ai-observe.md`](adr/ADR-002-m2-ux-gui-ai-observe.md) |
| 想核对「验证到底做没做」 | [`acceptance/m0-report.md`](acceptance/m0-report.md) → [`acceptance/m1-a-report.md`](acceptance/m1-a-report.md) → [`acceptance/m1-b-report.md`](acceptance/m1-b-report.md) → [`acceptance/m2-award-slice.md`](acceptance/m2-award-slice.md) |
| 想复现构建 / 准备发布 | [`release/reproducible-build.md`](release/reproducible-build.md) → [`release/hash-manifest.json`](release/hash-manifest.json) → [`compliance/THIRD_PARTY.md`](compliance/THIRD_PARTY.md) |
| 要给 AI 编码助手交接这个仓库 | [`../AGENTS.md`](../AGENTS.md) → [`architecture.md`](architecture.md) §0.1 |
| 想知道引擎支持哪些节点/动作 | 根 `README.md` §9 引擎边界 → [`acceptance/startup-coverage.md`](acceptance/startup-coverage.md) → [`acceptance/m2-coverage.md`](acceptance/m2-coverage.md) |
| 想看 GUI 现在能做什么 | [`../apps/desktop/README.md`](../apps/desktop/README.md) → [`acceptance/m1-b-report.md`](acceptance/m1-b-report.md) |

## 2. 总览与设计

| 文档 | 内容 | 事实口径 |
| --- | --- | --- |
| [`architecture.md`](architecture.md) | 计划与架构 v0.3：§0.1 A–F 六项确认、crate 划分、控制接口、GUI 范围、分阶段验收（M0 / M1-A / M1-B / M2 / P1 / P2） | 设计与计划为主；"已实现"以 `acceptance/` 与 ADR 为准 |
| [`comparison.md`](comparison.md) | 与原版 MAA 的对比：设计优势（AI 原生、可观测 trace、可回放、单写者租约、daemon 解耦、跨平台潜力）与明确边界（覆盖远少于原版、依赖 OpenCV/ORT、只在 Win11 真机验证） | 优势=设计意图与已实现部分；边界=当前真实限制 |
| [`m1-kickoff.md`](m1-kickoff.md) | M1 门禁（M1-A → M1-B）、任务拆分 A0–A6、Win11 新增依赖（ADB / 模拟器 / 客户端） | 历史门禁文档，保留作操作手册 |

## 3. 协议、数据与 AI 接入

| 文档 | 内容 | 事实口径 |
| --- | --- | --- |
| [`protocol.md`](protocol.md) | `maad` JSON-RPC 2.0 协议：方法表、发现文件、bearer token、错误码、订阅补发、退出码与降级语义 | 已实现部分与代码一致；未实现项在文内显式标注 |
| [`schemas.md`](schemas.md) | JSON Schema（draft-07）生成与校验、强类型映射、诊断 JSONPath 约定、`NodeTrace` 字段与 `reason_code` 语义；含资源快照规模（91 文件 / 4076 节点 / 2918 模板） | schema 由代码生成，`xtask schemas --check` 保证同步 |
| [`ai-quickstart.md`](ai-quickstart.md) | AI 客户端如何只靠 RPC/CLI 理解与操控 daemon（含 AI 写权限与 allowlist 说明） | 面向外部 AI 的最小上手路径 |
| [`mcp.md`](mcp.md) | `maa-mcp` 薄网关：只读默认 / 受控写（`--allow-write` + `MAA_RS_AI_WRITE_KEY`）/ 直写（`--direct-write` + `--direct-input`）两把钥匙、kill switch、审计与参数卫生、stdio 已实现 / HTTP·SSE 未实现 | 三档模式的权限闸门已真机验证；直写"实际点击下发"未验证 |

## 4. 验收证据（`acceptance/`）

验收文档是**证据**，不是宣传材料：每条结论都对应一次实际执行（本机日志在 `artifacts/`，gitignored，不随仓库分发）。

| 文档 | 覆盖范围 | 结论 |
| --- | --- | --- |
| [`acceptance/m0-report.md`](acceptance/m0-report.md) | M0 工程骨架与离线底座（六条验收） | 已关闭（2026-12-18）；Linux 实测 + Win11 实机两轮 |
| [`acceptance/windows-m0-checklist.md`](acceptance/windows-m0-checklist.md) | Win11 前置条件、`verify-m0.ps1`、GUI 步骤、截图与回传清单 | 操作手册 + 实测记录 |
| [`acceptance/m1-a2-report.md`](acceptance/m1-a2-report.md) | Core / IPC：设备、截图、识别、任务控制、trace/frame/log/events 链路 | 云端 Mock 完成 + Win11 真机冒烟 PASS（8 checks） |
| [`acceptance/m1-a3-report.md`](acceptance/m1-a3-report.md) | `StartUp` 闭包（D1–D5 / P0→P2） | Win11 真机 PASS（15 checks，92 trace / 21 unique 节点） |
| [`acceptance/m1-a4-report.md`](acceptance/m1-a4-report.md) | 控制语义与降级（无 GUI）：租约、幂等、抢占、断连恢复 | Win11 真机 PASS（20 checks） |
| [`acceptance/m1-a5-report.md`](acceptance/m1-a5-report.md) | `maa` CLI 全子命令 + AI 可读性预演 | Win11 真机 PASS（27 checks） |
| [`acceptance/m1-ai-trace-qa.md`](acceptance/m1-ai-trace-qa.md) | 冻结故障 trace 的「AI 三问」预演（在哪失败 / 为什么 / 动作是否生效） | 3/3（隔离阅读预演，输入为自足 JSON） |
| [`acceptance/m1-a-report.md`](acceptance/m1-a-report.md) | M1-A 真机联调汇总（A2–A6） | Win11 PASS（2026-12-19） |
| [`acceptance/m1-a-report-template.md`](acceptance/m1-a-report-template.md) | 真机联调报告模板与冻结命令/环境变量/回传清单 | 模板，供复现 |
| [`acceptance/m1-b-report.md`](acceptance/m1-b-report.md) | M1-B 最小 GUI 真机验证 | PASS（122 条 trace，磁盘与内存一致） |
| [`acceptance/m1-b-suite-a.md`](acceptance/m1-b-suite-a.md) | Suite A：识别链路 + 预启动不重启 daemon + GUI 不关 | PASS |
| [`acceptance/m1-b-suite-b.md`](acceptance/m1-b-suite-b.md) | Suite B：关闭 GUI 不中断任务 | PASS |
| [`acceptance/m2-award-slice.md`](acceptance/m2-award-slice.md) | M2 日常任务覆盖扫描 + `Award` 最小垂直切片 | 扫描完成；切片 Win11 真机 PASS（CLI 43 trace + GUI） |
| [`acceptance/m2-matrix.md`](acceptance/m2-matrix.md) | 任务静态语义矩阵（Verified / Mapped / Unsupported）与测试对齐 | `StartUp`、`Award` Verified；其余 Unsupported；`Mission`→`Award` |
| [`acceptance/m2-coverage.md`](acceptance/m2-coverage.md) | 日常任务资源覆盖扫描（`supported_m1` / `needs_m2_impl` / `unclassified`） | 生成文档，`--check` 保一致 |
| [`acceptance/startup-coverage.md`](acceptance/startup-coverage.md) | `StartUp` 闭包资源覆盖扫描（M1-A0） | 生成文档，`--check` 保一致 |
| [`acceptance/p0-write-consistency.md`](acceptance/p0-write-consistency.md) | P0-SEC 写一致性（单写 executor、人类 lease/CoopGrant、Policy 硬红线/预算/撤销、停止屏障/Unknown、审计、Surface 最小兼容增量） | 离线 170 tests + Win11 真机 PASS（MuMu 1280×720，真实 maad + GUI）；PC PoC 分支未接入 |

**P1 / P2 / P0 / P1-自动化 相关结论**目前主要落在 [`adr/ADR-003-mcp-gateway.md`](adr/ADR-003-mcp-gateway.md)、[`adr/ADR-004-p2-engineering.md`](adr/ADR-004-p2-engineering.md)、[`adr/ADR-005-policy-diagnosis-automation.md`](adr/ADR-005-policy-diagnosis-automation.md)、[`adr/ADR-006-runtime-surface.md`](adr/ADR-006-runtime-surface.md) 与根 `README.md` §4/§5；P0-SEC 写一致性验收证据见 [`acceptance/p0-write-consistency.md`](acceptance/p0-write-consistency.md)（对应真机日志在 `artifacts/windows-p0`、`artifacts/windows-p1`、`artifacts/windows-p2`、`artifacts/windows-policy`，gitignored）。

## 5. 架构决策记录（`adr/`）

| 文档 | 决策 | 状态 |
| --- | --- | --- |
| [`adr/ADR-002-m2-ux-gui-ai-observe.md`](adr/ADR-002-m2-ux-gui-ai-observe.md) | 引入只读 `observe.screenshot`（与写动作 `core.screenshot` 区分）、trace 查询分页与 `trace.runs`、GUI `reason_code` 映射、同 owner 接回租约、ADB 手动恢复 | 采纳（M2-UX 增量）；后置项含离线回放、持久化、可复现构建、合规、安全补测 |
| [`adr/ADR-003-mcp-gateway.md`](adr/ADR-003-mcp-gateway.md) | `maa-mcp` 薄网关；权限由 daemon 执行；`input.tap/swipe` 默认关闭需 `--direct-input`；AI 不能运行时提权；`control.kill_switch` 无需租约且幂等；消耗型动作默认拒绝 | 采纳（P1），闸门已真机验证；直写实际下发未验证 |
| [`adr/ADR-004-p2-engineering.md`](adr/ADR-004-p2-engineering.md) | P2 工程化：`maa-replay` 离线回放/差分/lint、session 持久化与重启降级、`diag-bundle`、`hash-manifest` / `release-check`、M2 矩阵、合规、安全补测 | 采纳；CI/打包仍为 definition only；OCR 黄金样例待固化 |
| [`adr/ADR-005-policy-diagnosis-automation.md`](adr/ADR-005-policy-diagnosis-automation.md) | 统一 Policy / Capability Kernel（`deny/ask/auto_allow/auto_deny`、带 scope+budget+conditions+audit 的自动授权与撤销、`Admission::admit` 顺序）、`trace.query.failure` 失败诊断摘要 + 脱敏诊断包 `diagnosis.export`、默认全部关闭的 P1 ADB 自愈/通知/定时 | 采纳；离线验证通过（policy 8 / failure 2 / automation 2 / policy_diag 5 等）；Win11 真机验证受环境阻塞（第三方进程 `GHAccelUnified.exe` 占满动态端口），已完成默认安全态截图，剩余项见 ADR-005 §6.2 |
| [`adr/ADR-006-runtime-surface.md`](adr/ADR-006-runtime-surface.md) | Runtime Surface 抽象（阶段 0 审计 + 阶段 1 实现）：`RuntimeProvider` / `SurfaceSession` / `FrameSource` / `InputSink` / `Supervisor` / `SurfaceLifecycle`；ADB/MuMu 内部迁入，默认 provider 仍为 `adb`，`core.connect` 仅新增可选 `provider` 与只读 `surface` 字段 | 采纳（阶段 1）；PC Window / 虚拟显示 / VideoSurface 未实现，多分辨率归一化未做 |

## 6. 合规、发布与风险

| 文档 | 内容 | 注意 |
| --- | --- | --- |
| [`compliance/THIRD_PARTY.md`](compliance/THIRD_PARTY.md) | 第三方依赖与资源来源清单（上游 resource、PaddleOCR 模型、ONNX Runtime、OpenCV、WebView2、测试数据） | **许可证一栏统一为「待核对」**：尚未用 `cargo about` / `cargo deny check licenses` 产出权威结论；模板图含游戏美术，再分发需单独评估 |
| [`release/reproducible-build.md`](release/reproducible-build.md) | 版本锁定（`Cargo.lock`、`resource.lock`、`opencv` / `ort` 精确版本）、Windows 环境要点、CRLF/BOM 约定、发布前检查清单 | CI 与打包脚本为 **definition only**（未在 GitHub Actions 跑过）；验收以本机 Win11 结果为准 |
| [`release/hash-manifest.json`](release/hash-manifest.json) | 受控文件哈希清单（两个 lockfile、`resource.lock`、`schemas/*`、OCR/模板/故障黄金数据），由 `cargo run -p xtask -- hash-manifest [--check]` 生成或校验 | 本机 `--check` 通过（22 个文件） |

### 已知风险与未验证项（汇总，详见根 `README.md` §5）

1. **GitHub Windows CI 仅定义**：`.github/workflows/ci.yml` 从未在 Actions 上运行，Windows 结论全部来自本机真机。
2. **真实直写点击未真机执行**：直写只验证到权限闸门与参数校验（含 `point_out_of_bounds` 拒绝），没有真正下发过点击/滑动并观察效果。
3. **vendor OCR 黄金样例待固化**：真实 `StartUp` trace（123 条）回放在 `ocr=None` 下于第 5 条分叉（`ocr_mismatch` → `ocr_unavailable`），回放因此提前结束；OCR 节点回放的可复现性依赖真机录像固化的黄金样例。
4. **第三方许可证待核对**：`THIRD_PARTY.md` 全表「待核对」。
5. **跨平台预留**：只有 Win11 + MuMu 真机；Linux 为 Mock/fixture，macOS 未验证；loopback HTTP/SSE 未实现。

## 7. 仓库外的证据与 gitignore 约定

- `artifacts/`、`vendor/`、`target/`、`runtime/`、`.cargo/`、`*.log` 均 gitignore，不随仓库分发；`artifacts/windows-*` 是本机验证日志与截图，只在本地作为证据留存。
- `daemon*.json`、`discovery*.json`、`*token*`、`last_error.json` 永不入库：任何文档与回传内容都不得包含 bearer token、`write_key`、发现文件内容或个人凭据。
- 根目录的 `README-b4cb5d9-overlay.md`、`README-m2ux-overlay.md`、`TESTS-b4cb5d9-overlay.md` 是历史基线（`b4cb5d9` / M2-UX）的**增量说明留存**，不代表当前状态；当前状态以根 `README.md` 与 `acceptance/` 为准。
- `AGENTS.md` 是给 AI 编码助手的仓库约定（构建、CRLF、测试与提交习惯），与新读者关系不大。

## 8. 文档维护约定

- 新增验收结论时：先写 `acceptance/*.md`（含命令、结果、未验证项），再更新根 `README.md` §4/§5。
- 新增架构级决定时：先写 `adr/ADR-00X-*.md`，再在本文档 §5 登记。
- 生成类文档（`m2-coverage.md`、`startup-coverage.md`、`release/hash-manifest.json`）**不要手改**，改生成器并跑 `--check`。
- 任何文档都不得写入 token、`write_key`、`daemon*.json`、discovery 文件内容或个人敏感信息。
