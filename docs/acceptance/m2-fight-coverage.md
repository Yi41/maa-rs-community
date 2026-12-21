# M2/B6：Fight 覆盖扫描与固定关卡最小自治切片

> 事实口径：资源基线为 CN 官方快照 `bf524a2`（4076 节点 / 2918 模板），引擎为冻结的模板匹配 + PP-OCRv6。本文只记录实际扫描、实现与执行过的验证；通用 `Fight` 完整闭包仍未实现。日期 2026-12-22。

## 1. 上游扫描结论

- 入口：`Fight`、`FightBegin`。
- 闭包规模（`xtask m2-coverage --check` 生成结果）：**87 个扫描节点**（表列可执行节点 83、继承基节点 6；去重后 87）、**718 条边**、`unresolved=0`、`gaps=0`。
- 算法分布：`MatchTemplate ×54`、`OcrDetect ×20`、`JustReturn ×13`。
- 动作分布：`ClickSelf ×40`、`DoNothing ×30`、`ClickRect ×12`、`Stop ×3`、`Swipe ×2`。
- 关键节点族：
  - 安全导航：`CloseAnno`、`TerminalDefault`、`GoLastBattle`、`StartButton1`；`TerminalDefault` 必须显式绑定 `UiTheme/Default/Terminal.png` + `Terminal-90.png`（自动解析会误中 `QuickSwitch/Terminal.png`）。
  - 详情/进入战斗：`FightStageTitle`、`FightSanityGuard`、`LastBattleStageGuard`、`StartButton2`、`PRTS1`、`ClickCornerAfterPRTS`、`EndOfAction`、`ClickCorner`、`CheckLevelUp`、`PrtsStillLoading`。
  - 危险/红线族：`UseMedicine` / `MedicineConfirm*`、`UseStone` / `NoStone` / `StoneConfirm*` / `CloseStonePage*`、`AbandonAction`、`PrtsErrorConfirm`、`FightMissionFailed*`、`OfflineConfirm*`、`AnnihilationConfirm` 以及未知弹窗、`Stop`、`Swipe`。
- 字段边界：闭包扫描无未分类项；但执行层对以下上游 OCR 扩展字段显式 `unsupported_feature`：`isAscii`、`withoutDet`、`useRaw`、`binThreshold`、`ocrReplace`/`replaceFull`、非空且非 `None` 的 `orderBy`。B6 的关卡标题/理智/费用/上次作战卡片使用自定义只读 OCR 守卫（PP-OCRv6 冻结不变），不执行含上述字段的上游 `Stage1-7` 等节点。

## 2. 状态分类

| 能力 | 状态 | 说明 / 证据 |
| --- | --- | --- |
| `FightInspect`（`fight:inspect`） | **Implemented / Verified** | 默认 AutoAllow，单次预算 64；只读详情页守卫，零点击；B2 1-7 真机 PASS，B6 复验 `run-1797884821282-02`（2 条 trace、`fight_ready`、零点击） |
| `FightStart`（`fight:start`） | **Implemented / Verified** | 默认 Ask（仅 human/gui/cli）；B2 人工详情页单次 PASS；B6 固定 1-7 自动安全导航 + 单次开始 + 理智上限 30 真机 PASS（`run-1797884544886-01`） |
| 安全导航（公告→大厅→终端→1-7 卡片→详情） | **Implemented / Verified** | 仅 Start 模式允许；每节点最多 3 次尝试；每次导航点击后等待 1800ms 再抓帧；离线正向/未授权/重试上限覆盖，真机 PASS |
| 固定关卡 1-7 与理智守卫 | **Implemented / Verified** | 仅接受 `1-7`（兼容 OCR `ATION1-7` 前缀）；详情理智必须可读、费用可读、`0 < cost <= 30` 且 `current >= cost`；否则 `blocked_node`、零点击、grant 不可解锁 |
| 通用 `Fight` / 选关 / 换队 / 吃药 / 碎石 / 连续代理 / `Swipe` / `Stop` | **Unsupported** | `task.catalog` 保持 `unsupported` / `task:consuming`；任何写动作仍需 `fight:start`；非空参数显式 `unsupported_capability` / `unsupported_feature` |
| 失败/撤退/代理失效、跨章节/活动导航、`CheckLevelUp` 以外的升级/弹窗变体 | **Unknown / 未实现** | 保持 fail-closed；`PrtsErrorConfirm` / 未知弹窗 / 失败弹窗由离线测试覆盖，真机未触发 |

硬红线不变量：`UseMedicine` / `MedicineConfirm`、`UseStone` / `NoStone` / `StoneConfirm*` / `CloseStonePage*`、`AbandonAction`、`PrtsErrorConfirm`、`FightMissionFailed*`、`OfflineConfirm*`、`AnnihilationConfirm`、`Stop`、`Swipe` 与未知弹窗一律零点击 fail-closed；即使存在 `fight:start` grant 也不解锁、不消耗。`Mission -> Award` 映射、Policy 默认策略、JSON-RPC/schema 必选字段均未改动。

## 3. B6 实现摘要

- 入口与路由：`maa-task` 增加固定 `1-7` 与 `FIGHT_MAX_SANITY_COST=30`；`maa-ipc` / `maa-replay` 沿用 B2 的 trace、stop barrier、Unknown、诊断脱敏语义；通用 `Fight` 仍 `unsupported`。
- 只读守卫：`FightStageTitle` 识别 `ATION1-7`（ROI `[890,65,110,45]`）；`FightSanityGuard` 识别 `60/201`（ROI `[1080,15,190,55]`）与 `-6`（ROI `[1180,675,95,42]`）；`LastBattleStageGuard` 识别 `1-7 | 暴君`（ROI `[1180,550,90,75]`）。
- 导航：仅在 `FightStart` 授权后允许 `CloseAnno → TerminalDefault → GoLastBattle`；每节点最多 3 次点击，点击后 `FIGHT_NAV_SETTLE_MS=1800ms` 再重新截图确认；不确认页面即 `blocked_node` / `UnknownSurface`，不盲点。
- 单次收口：结束后回到详情页识别 `StartButton1` 只读终止（`action=None`），不二次开始；无下一关、无重试、无自动吃药/碎石/换队/连续代理。
- 真实 ROI 夹具（均无账号/UID）：`testdata/fight_last_battle_entry_roi.png`、`fight_last_battle_stage_roi.png`、`fight_stage_title_roi.png`、`fight_sanity_roi.png`、`fight_sanity_cost_roi.png`；与既有 `fight_start_button1_roi.png` 一起用于离线回归。

## 4. 离线测试与门禁

| 测试 | 覆盖 | 结果 |
| --- | --- | --- |
| `crates/maa-ipc/tests/fight_slice.rs`（7 tests） | 原有目录/预算/硬红线/弹窗/Unknown/回放断言；新增 B6 导航正向（公告→大厅→终端→1-7 单次开始，仅 6 次点击、`StartButton1` 仅点 1 次）、未授权/导航重试上限/完成不自动重复、固定关卡与理智守卫即使有 grant 也 hard block | 7 passed |
| `crates/maa-replay/tests/fight_matrix.rs`（1 test） | 详情帧守卫夹具；战斗中 Unknown 不合成点击、trace diff、lint | 1 passed |
| `maa-task` Fight 单测（3 tests） | allowlist/危险前缀、固定 1-7 与理智边界（`cost>30`、`insufficient_sanity`）、单局超时 fail-closed | 3 passed |
| `observe_ux::concurrent_readers_and_a_single_writer` | 修复测试自身竞争（`Barrier(5)` 确保读者先完成纯读）；避免全量测试偶发失败 | passed |

完整离线门禁（当前代码）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --locked --no-fail-fast`、`xtask schemas --check`（15 files）、`validate-resource`（4076/2918，errors=0）、`ocr-eval`（95/95）、`startup-coverage --check`（unresolved=0）、`m2-coverage --check`（Fight 87/718/gaps=0）、`ocr-golden`、`hash-manifest --check`（24 files）、`replay --ocr`（139 traces，`identical=true`）、GUI fmt/check/clippy/build、`node --check apps\desktop\src\main.js` 均 PASS。B6 新增 5 个夹具不改变 `hash-manifest` 受控文件数。

## 5. 真机验证（Win11 + MuMu 12，`127.0.0.1:16384`，1280×720，国服）

- 隔离 daemon（独立 `state-dir` 与 discovery，`owner=cli`），默认 `FightInspect=auto_allow`、`FightStart=ask`；运行前大厅理智 `60/201`；自动导航后固定 `1-7` 单次开战。
- 未授权验证：`run-1797883913694-01` 在公告弹窗 `CloseAnno` 前被 Ask 拒绝（`permission_or_policy`、零点击、截图仍为公告）。
- 首次转场失败与修复：`run-1797883961864-02` 点击 `TerminalDefault` 后 0.5s 抓到转场渐变帧导致 `UnknownSurface`，零消耗；增加 1800ms 稳定等待并复验。
- 环境中断记录：`run-1797884108267-01` 期间 Windows 于 `2026-12-22 04:15:51` 异常重启，daemon/模拟器/ADB 同时中断（无消耗；恢复后理智自然回复 `58→59`）。未改系统配置；随后用同一账号回到大厅继续。
- 最终 `FightStart`：`run-1797884544886-01`，`status=completed`、`reason=fight_completed`、**14 条 trace**，节点顺序：
  `TerminalDefault`（ClickSelf, 0.99747）→ `LastBattleStageGuard`（OCR “1-7 | 暴君”）→ `GoLastBattle` → `FightStageTitle`（OCR “ATION1-7”）→ `FightSanityGuard`（OCR “60/201” / “-6”）→ `StartButton1` → `StartButton2` → `PRTS1` → `ClickCornerAfterPRTS` → `EndOfAction` → `ClickCorner ×3` → `StartButton1`（`action=None` 只读终止）。
- 授权与清理：grant `subject=cli`、`scope=session`、`budget.count=16`，`used_count=8/16`；运行后立即 `policy.revoke`（`revoked=true`、有效 `grants=0`）；`write_executor.dispatched_total=8`、`in_flight_unknown=0`、`rejected_total=0`；`control.kill_switch` + `daemon.shutdown` 清理，残留进程/状态文件为 0。
- 资源前后：理智 **`60→54`**（消耗 6，≤30）；合成玉 `30990`、源石 `1192`、LMD `1890674` 前后不变；招募许可 `46`、信用点 `629` 为 B3/B4 基线，本轮零公招/零商城操作；加急许可未进入招募页、零点击。未验证邮箱红点。
- 只读复验：`run-1797884821282-02`（`FightInspect`，2 条 trace，`fight_ready`，零点击）。
- 证据与脱敏：trace 与 `trace.query` 均 14 行，节点/动作/字段结构逐行一致（`score`/`elapsed_ms` 因 f64 JSON 序列化存在末位精度差，非语义差异）；`diagnosis.export`：`redacted=true`、`screenshot_pixels_included=false`、11 个文件、0 PNG，token/write_key 命中 0；仅 `logs-summary.txt` 含 loopback `ws_url`（无 token）。原始证据位于 gitignored `artifacts/windows-m2-fight-autonomy/`（含 `evidence-run1/`、`evidence-reboot/`、`diagnosis-run3/`）；截图示例：`artifacts/windows-m2-fight-autonomy/state/frames/run-1797884544886-01/` 与 `standalone/adb-78.png`。

## 6. 未验证项与风险

- 真机未触发：失败/撤退/代理失效、未知弹窗、`task.stop` in-flight Unknown、理智不足/超 30 硬拦截；由离线测试覆盖。
- 上游通用 `Fight` 仍缺跨章节/活动选关、换队、失败重试、连续代理与完整 OCR 字段；一律保持 `unsupported` / fail-closed。
- 真机导航依赖固定 1280×720 与已保存的“上一次作战 1-7”卡片；若账号无该卡片，`LastBattleStageGuard` 会 fail-closed，不发生点击。
- 建议下一步（仅 Fight 范围）：先补失败/撤退/代理失效的离线状态机与真实失败弹窗守卫样本，再评估受控重试；自动吃药/碎石、换队与连续代理继续永久硬红线，不纳入 `auto_allow`。