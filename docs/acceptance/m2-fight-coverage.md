# M2/B6 + Hardening：Fight 覆盖扫描与固定关卡最小自治切片

> 事实口径：资源基线为 CN 官方快照 `bf524a2`（4076 节点 / 2918 模板），引擎为冻结的模板匹配 + PP-OCRv6。本文只记录实际扫描、实现与执行过的验证；通用 `Fight` 完整闭包仍未实现。日期 2026-12-22（B6 hardening 合并两份只读审计后更新）。

## 1. 上游扫描结论

- 入口：`Fight`、`FightBegin`。
- 闭包规模（`xtask m2-coverage --check` 生成结果）：**87 个扫描节点**（表列可执行节点 83、继承基节点 6；去重后 87）、**718 条边**、`unresolved=0`、`gaps=0`。本数字由扫描器生成，hardening 未增删上游节点。
- 算法分布：`MatchTemplate ×54`、`OcrDetect ×20`、`JustReturn ×13`。
- 动作分布：`ClickSelf ×40`、`DoNothing ×30`、`ClickRect ×12`、`Stop ×3`、`Swipe ×2`。
- 关键节点族：
  - 安全导航：`CloseAnno`、`TerminalDefault`、`GoLastBattle`、`StartButton1`；`TerminalDefault` 必须显式绑定 `UiTheme/Default/Terminal.png` + `Terminal-90.png`（自动解析会误中 `QuickSwitch/Terminal.png`）。
  - 详情/进入战斗/返回：`FightStageTitle`、`FightSanityGuard`、`LastBattleStageGuard`、`StartButton2`、`PRTS1`、`EndOfAction`、`ClickCorner`、`CheckLevelUp`、`PrtsStillLoading`；`ClickCornerAfterPRTS` 仅在 allowlist/严格校验中保留用于旧 replay 兼容，运行时不派发。
  - 危险/红线族：`UseMedicine` / `MedicineConfirm*`、`UseStone` / `NoStone` / `StoneConfirm*` / `CloseStonePage*`、`AbandonAction`、`PrtsErrorConfirm`、`FightMissionFailed*`、`OfflineConfirm*`、`AnnihilationConfirm`、`Stop`、`Swipe`。
- 字段边界：闭包扫描无未分类项；但执行层对以下上游 OCR 扩展字段显式 `unsupported_feature`：`isAscii`、`withoutDet`、`useRaw`、`binThreshold`、`ocrReplace`/`replaceFull`、非空且非 `None` 的 `orderBy`。关卡标题/理智/费用/上次作战卡片使用自定义只读 OCR 守卫（PP-OCRv6 冻结不变），不执行含上述字段的上游 `Stage1-7` 等节点。

## 2. 状态分类

| 能力 | 状态 | 说明 / 证据 |
| --- | --- | --- |
| `FightInspect`（`fight:inspect`） | **Implemented / Verified** | 默认 AutoAllow，单次预算 64；只读详情页守卫，零点击；B2 1-7 真机 PASS，B6 复验 `run-1797884821282-02`（2 条 trace、`fight_ready`、零点击）。hardening 未改其行为 |
| `FightStart`（`fight:start`） | **Implemented / Verified** | 默认 Ask（仅 human/gui/cli）；B2 详情页单次 PASS；B6 固定 1-7 自动安全导航 + 单次 PASS（`run-1797884544886-01`）；**hardening 复验 `run-1797895561201-01` PASS**：14 条 trace、6 次 accepted 点击、`Completed / fight_completed`、理智 `84→79`（战斗消耗 6 + 自然回复 1）、grant 用后立即 revoke（`used_count=6/16`） |
| 安全导航（公告→大厅→终端→1-7 卡片→详情） | **Implemented / Verified** | 仅 Start 模式允许；**严格模板集合**不允许任意 `any` 匹配；`CloseAnno` 单 run 最多点击 1 次，其余导航节点最多 3 次；每次导航点击后等待 1800ms 再抓帧确认（**过渡方案**，见 §7）；离线正向/未授权/重试上限/重复 `CloseAnno` 覆盖，真机 PASS |
| 固定关卡 1-7 与理智守卫 | **Implemented / Verified** | 标题白名单匹配 `1-7` 或 `OPERATION` 合法尾缀（`ATION1-7`/`RATION1-7`/`ERATION1-7`/`PERATION1-7`/`OPERATION 1-7`/`OPERATION1-7`，拒绝 `S1-7`/`H1-7`/`EX1-7`/`A1-7`/`l1-7`/`I1-7`/`1-1-7` 等）；费用整串严格匹配 `^[-−][1-9][0-9]*$`（拒绝 `1-6`、`-0`、`--6`、`-6abc`、空串），费用范围必须 `1..=30` 且固定 1-7 费用**必须恰好等于 6**；理智数字对必须恰好一个 `/`、两侧纯 ASCII 数字、`max > 0`（保留 `cur > max` 允许以兼容吃药后溢出，但本切片禁止吃药）；`current >= cost`；OCR 分数须 `>=0.80`；任一不满足即 `blocked_node`、零点击、grant 不可解锁 |
| 返回阶段结算页门禁 | **Implemented / Verified** | 返回阶段（`ReturnToDetail`）仅在**正向确认** `EndOfAction` 专用模板（分数 ≥0.80）后才允许派发 `ClickCorner`；`ClickCornerAfterPRTS` 仅靠黑色 `PageLoading-Black` 不再放行、运行时完全不派发；未知弹窗/空白帧/黑加载帧只轮询（500ms），返回超时 `FIGHT_RETURN_MAX_WAIT_MS=10000` 后 `blocked_node`（`return_fail_closed`）、零 `ClickCorner` 点击 |
| 单次执行与 grant 绑定 | **Implemented / Verified** | `StartButton1` 每次派发扣 1 局，默认/最大 `max_runs=1`；任务参数仅接受 `{}` 或 `{"max_runs":1}`，`max_runs>1`/其他参数显式 `unsupported_capability`；`fight:start` 禁止 `subject=any`、禁止 `persistent`，消耗类 grant 绑定当前 `lease_holder` + `epoch`，换租约/重启/kill switch 后失效；hardening 真机 grant 用后立即 revoke，有效 `grants=0` |
| 通用 `Fight` / 选关 / 换队 / 吃药 / 碎石 / 连续代理 / `Swipe` / `Stop` | **Unsupported** | `task.catalog` 保持 `unsupported` / `task:consuming`；任何写动作仍需 `fight:start`；非空/不支持参数显式 `unsupported_capability` / `unsupported_feature`；本轮不扩失败/撤退/受控重试 |
| 失败/撤退/代理失效/未知弹窗守卫（整帧离线） | **Implemented / Offline Verified；真机未触发** | 不实现自动重试、自动吃药/碎石、换队、自动选关或连续代理；仅守卫 fail-closed。`fight_slice.rs` 整帧覆盖：`PrtsErrorConfirm`（开战前与战斗中）、`FightMissionFailed`（真实 OCR 夹具 `testdata/fight_mission_failed_roi.png`，`任务失败` 分数 `0.99983`）、`AbandonAction`、`OfflineConfirm`/`OfflineConfirmAfterBattle`、未知弹窗/空白帧、代理失效 `agent_not_ready`；均零后续点击、不消耗额外 grant。 |

硬红线与未知界面口径（修正旧表述）：**已识别的**危险/红线节点（`UseMedicine` / `MedicineConfirm`、`UseStone` / `NoStone` / `StoneConfirm*` / `CloseStonePage*`、`AbandonAction`、`PrtsErrorConfirm`、`FightMissionFailed*`、`OfflineConfirm*`、`AnnihilationConfirm`、`Stop`、`Swipe`）命中即 `blocked_node`、零点击，即使存在 `fight:start` grant 也不解锁、不消耗。**未识别界面/未知弹窗/空白帧/黑加载帧**同样不点击任何目标，但处理方式是只轮询（500ms）；在导航/战斗/返回阶段超过各自等待上限后 fail-closed `blocked_node`（返回阶段 10s），全程零点击；不把“未知弹窗”描述为命中即瞬时阻断，也不把“零点击”误写为任何阶段都立即失败。`Mission -> Award` 映射、Policy 默认策略、JSON-RPC 方法名/schema 必选字段均未改动。

## 3. 实现摘要（B6 + Hardening）

- 入口与路由：`maa-task` 固定 `1-7` 与 `FIGHT_MAX_SANITY_COST=30`、`FIGHT_FIXED_SANITY_COST=6`、`FIGHT_MAX_RUNS=1`、`FIGHT_RETURN_MAX_WAIT_MS=10000`、`FIGHT_OCR_MIN_SCORE=0.80`；`maa-ipc` / `maa-replay` 沿用 B2 的 trace、stop barrier、Unknown、诊断脱敏语义；通用 `Fight` 仍 `unsupported`。
- 只读守卫 ROI：`FightStageTitle` `[890,65,110,45]`；`FightSanityGuard` 理智 `[1080,15,190,55]`、费用 `[1180,675,95,42]`；`LastBattleStageGuard` `[1180,550,90,75]`。
- 严格执行节点白名单（`fight_validate_exec_node`）：按节点校验精确模板集合 + ROI + algorithm/action，不接受任意 `any` 匹配，未知节点直接 `false`。`CloseAnno` 仅 `CloseAnno.png`；`TerminalDefault` 仅 `Default/Terminal.png` / `Default/Terminal-90.png`；`GoLastBattle` OCR 文本仅 `前往上一次作战` / `作战`；`StartButton1` OCR 文本 `开始行动` / `开始作战` / `开始推演`；`StartButton2` 仅 `StartButton2.png` / `StartButton2Adverse.png`；`PRTS1` / `EndOfAction` / `PrtsStillLoading` 等均精确绑定对应模板；`ClickCorner` / `ClickCornerAfterPRTS` 为 `JustReturn` 空模板特定矩形。
- 导航与返回：仅 `FightStart` 授权后允许 `CloseAnno → TerminalDefault → GoLastBattle`；`CloseAnno` 单 run 最多 1 次点击，超出即 `close_anno_limit`；其余导航节点最多 3 次。战斗阶段识别 `EndOfAction` 后转入返回阶段；返回阶段必须**再次正向确认** `EndOfAction` 才允许 `ClickCorner`（最多 10 次/run，带 `settlement_page_confirmed` 原因）；`ClickCorner` 后若出现 `CheckLevelUp` 可点击（最多 3 次）并重置结算确认，之后重新等待 `EndOfAction`；黑加载/空白/未知弹窗只轮询，超时 `blocked_node` 零点击。回到详情页识别 `StartButton1` 只读终止（`action=None`），不二次开始；无下一关、无重试、无自动吃药/碎石/换队/连续代理。
- `StartButton2`：首次匹配后校验并 sleep `preDelay`（1000ms），随后重新抓帧、重新复查弹窗与按钮模板，只有新帧再次匹配且无干扰才派发点击，避免旧帧坐标；弹窗出现时 `blocked_node`、零 `StartButton2` 点击。
- Policy / 权益：`maa-core` 识别消耗类 capability（`mail:claim`、`fight:start`、`recruit:start`、`mall:buy_credit`）；`grant_bound` 要求绑定当前 `lease_holder` + `epoch`，拒绝 `subject=any`（`invalid_subject`）、`persistent`（`invalid_scope`）、缺绑定/epoch=0（`lease_binding_required`）；`load` 过滤持久化消耗类 grant；`reserve/authorize` 匹配要求 lease/epoch 一致；`kill_switch` 撤销所有消耗类 grant 并清除绑定；`maa-ipc policy.grant` 自动绑定请求 owner/active epoch；Fight 默认仍 Ask，本轮的 `{"max_runs":1}` 参数与绑定 grant 仅用于单次真机复验。
- 真实 ROI 夹具（均无账号/UID）：`testdata/fight_last_battle_entry_roi.png`、`fight_last_battle_stage_roi.png`、`fight_stage_title_roi.png`、`fight_sanity_roi.png`、`fight_sanity_cost_roi.png`、`fight_start_button1_roi.png`；用于离线回归。

## 4. 离线测试与门禁

> 口径区分：**纯函数单测**只调用解析/评分/守卫函数构造字符串或 Observation，不经过真实 OCR 或整帧资源；**整帧集成测试**使用 `MockController` + 真实 vendor 模板/ROI 帧走完整 `FightStart` 状态机；**真机**使用 MuMu 实际帧。下表如实标明层级，不把纯函数用例表述为整帧 OCR 用例。

| 测试 | 层级 | 覆盖 | 结果 |
| --- | --- | --- | --- |
| `maa-task` Fight 单测（3 tests，`fight_b6_fixed_stage_and_sanity_guard_are_strict` 等） | **纯函数单测**（无整帧 OCR） | 费用整串负向（`1-6`、`-0`、`--6`、`-6abc`、空串/前导 0 等）、cost `0/12/30/31` 边界、理智不足、低 OCR 分数、理智数字对 `60/0`/`60/201/9`/`6a0/201`、错误关卡与 `S1-7`/`H1-7`/`EX1-7`/`A1-7`/`l1-7`/`I1-7`/`1-1-7`、保留 `1-7`/`ATION1-7`/`OPERATION1-7`、`max_runs`/返回超时常量、单局超时边界 fail-closed | 3 passed |
| `crates/maa-ipc/tests/fight_slice.rs`（11 tests） | **整帧 Mock 集成测试**（真实 vendor 模板/ROI 帧 + MockController） | 既有目录/预算/硬红线/弹窗/Unknown/回放断言；B6 导航正向、未授权/重试上限/完成不自动重复、错误标题/缺费用/错误关卡卡片帧守卫；hardening 新增：① 黑加载帧零 `ClickCornerAfterPRTS` + `EndOfAction` 正向确认后才 `ClickCorner` + 返回未知空白帧 10s 超时 `blocked_node` 零点击；② `CloseAnno` 重复仅点 1 次并 `close_anno_limit` + `StartButton2` preDelay 后重抓帧遇到 `PrtsErrorConfirm` 零 `StartButton2` 点击；③ 参数 `max_runs=1` 接受/`>1` 等 `unsupported_capability`、grant 禁止 `subject=any`/`persistent`、大预算（1000）下仅 1 次 `StartButton1`、切租约 epoch1→2 后旧 grant 拒绝零点击、kill switch 撤销；④ `FightMissionFailed` 真实 OCR 整帧（`任务失败` `0.99983`，`dispatch_status=not_sent`，仅开战前 2 次 StartButton 点击、零结算/重试/吃药/碎石点击） | 11 passed |
| `crates/maa-core/src/policy.rs`（Policy 测试含 `consuming_grants_forbid_any_persistent_and_bind_lease_epoch`） | 纯函数/Store 单测 | consuming grant 禁止 any/persistent/缺绑定/epoch=0；lease/epoch 不匹配拒绝；reload 重启后 session grant 不存活；kill switch 撤销；非 consuming grant 不受影响；既有 Policy 用例 | 20 passed |
| `crates/maa-replay/tests/fight_matrix.rs`（1 test） | 回放 + 帧集成 | 详情/导航帧守卫；`StartButton2` preDelay 需要未追踪的重复帧；返回阶段 `EndOfAction` 正向确认后 `ClickCorner` Unknown 不合成第三次点击（仅保留前 2 次 Start 点击）、trace diff identical、lint 无 error | 1 passed |
| `maa-controller` ADB 单测（含 `cancelled_controller_rejects_input_before_write`） | 纯函数/控制器单测 | `cancel_inflight` 后 tap/swipe 在触控写入前 `Dropped("cancelled_before_write")`；clear 后恢复可达 spawn（missing binary 证明只是取消拦截）；复核 `Accepted` 仅来自实际 adb 进程 exit 0，取消/启动失败为 `Dropped`，超时/非零/读错误为保守 `Unknown` | passed |
| `observe_ux::m2_matrix_agrees_with_task_append` / `concurrent_readers_and_a_single_writer` | 整机 Core/IPC 集成 | 矩阵与 `task.append`/`task.catalog` 一致（`FightStart` 使用 `{"max_runs":1}`）；并发读写行为 | passed |

完整离线门禁（hardening 提交前实测）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --locked --no-fail-fast`、`xtask schemas --check`、`validate-resource`（4076/2918，errors=0）、`ocr-eval`（95/95）、`startup-coverage --check`、`m2-coverage --check`（Fight 87/718/gaps=0）、`ocr-golden`、`hash-manifest --check`、`replay --ocr`、GUI `cargo fmt/check/clippy/build`、`node --check apps\desktop\src\main.js` 均 PASS（详见提交说明与验收回传）。`ocr-eval` 只改报告耗时字段，已恢复。

## 5. 五处旁路核实结论

1. **`ingest_trace` / `boundary_check`**（`maa-core/src/lib.rs` 约 2519/2618）：`ingest_trace` 在落盘与推送前对 `NodeTrace` 做 `redact_value`；`boundary_check` 在每个动作边界先检查停止/暂停/kill switch，返回对应 `BoundaryAction`，不会被 trace/导航绕过。未发现同类旁路；由 `trace.jsonl == trace.query` 与脱敏测试持续覆盖。
2. **kill switch / 租约轮换**：核实发现**旁路**——consuming capability（`fight:start` 等）原先 grant 未绑定 lease/epoch，租约轮换或 kill switch 不会自动失效，且 `subject=any`/`persistent` 可配置。已修：绑定 `lease_holder+epoch`、禁止 any/persistent、kill switch 撤销所有 consuming grant、重启丢弃 session grant、IPC `policy.grant` 绑定当前 owner/epoch；新增 Policy 单测和 `fight_slice` 切租约/大预算/参数负向集成测试。与 `mail:claim` / `recruit:start` / `mall:buy_credit` 共用同一绑定逻辑（本轮未新增这些模块真机消耗）。
3. **export / diagnosis 脱敏**（`maa-core/src/export.rs`）：所有 bundle JSON 经 `write_json`（内部 `redact_value`），trace 逐行脱敏，日志经 `redact_text`；诊断包明确 `screenshot_pixels_included=false`，不打包 PNG。真机 hardening 导出 11 文件、0 PNG，重扫无 token/write_key 泄漏；`README.txt` 中出现的 `Bearer`/`token` 仅为脱敏说明文字，`status.json`/日志仅含 loopback 地址（无 token）。未发现旁路。
4. **ADB 输入 `Accepted` / 取消**：核实 `run_adb_raw` 在 spawn 前取消返回 `Dropped`（零写入），spawn 后超时/非零/输出读取失败返回保守 `Unknown`（可能已触碰设备，不自动重试），仅 `adb shell input` 干净 exit 0 才返回 `Accepted`。发现 **minitouch 直写前未检查 cancel token** 的旁路：已在 `tap_clamped` / `swipe_clamped` 开头加 `cancel.is_cancelled()` 检查，返回 `Dropped("cancelled_before_write")`，不触达 minitouch/adb；新增 `cancelled_controller_rejects_input_before_write` 单测。`DeviceWriteExecutor` 仅对 `Accepted`/`Unknown` 提交执行结果，`Dropped` 不产生设备写入。
5. **`fight_slice.rs` 旧流程（原 497–961 行）**：旧测试依赖已移除的 `ClickCornerAfterPRTS` 派发与单帧 `StartButton2`；已适配为 preDelay 重抓帧（连续两个 start2 帧）+ 返回阶段正向 `EndOfAction` 确认 + 未知空白轮询，并新增 3 个 hardening 整帧负向测试；未发现残留绕过路径。旧 `fight_matrix` 同步更新并通过。

## 6. 真机验证（Win11 + MuMu 12，`127.0.0.1:16384`，1280×720，国服）

环境与前置：仅连接 `127.0.0.1:16384`（未触碰其他设备），`resource info` 确认 `CN`、`4076` 节点 / `2918` 模板、validated=true；隔离 daemon（独立 `state-dir` 与 discovery，`owner=cli`、`epoch=1`、`direct_input=true`），默认 `fight:inspect=auto_allow`、`fight:start=ask`、`mail:claim=ask`、`input:tap=ask`，初始 `grants=0`。真机前通过单次 `input:tap` grant 在详情页/大厅/仓库/信用交易所只读核对资源，逐次立即 revoke（无购买/招募/刷新/领取动作）。

- 任务：`FightStart`，参数 `{"max_runs":1}`；grant `capability=fight:start`、`subject=cli`、`scope=session`、`budget.count=16`、`authorized_by=cli`，由 IPC 绑定当前 lease/epoch。
- 运行：`run-1797895561201-01`，从大厅自动导航，`status=completed`、`reason=fight_completed`、**14 条 trace**、6 次 accepted 点击：
  `TerminalDefault`（ClickSelf）→ `LastBattleStageGuard`（OCR 1-7）→ `GoLastBattle`（ClickSelf）→ `FightStageTitle`（1-7）→ `FightSanityGuard`（`current=84/201, cost=6 == 6 (fixed 1-7, cap 30)`）→ `StartButton1`（ClickSelf）→ `StartButton2`（preDelay 1000ms 后新帧重确认，ClickSelf）→ `PRTS1`（无 action）→ `EndOfAction`（战斗结束）→ `EndOfAction`（返回结算页正向确认）→ `ClickCorner`（1/10，ClickRect）→ `EndOfAction`（结算页再次确认）→ `ClickCorner`（2/10，ClickRect）→ `StartButton1`（返回详情页只读终止，`action=None`）。
- 关键 hardening 证据：战斗/返回期间黑加载/空白帧（`adb-72`、`adb-75`、`adb-76` 等）零点击、未出现 `ClickCornerAfterPRTS`；只有 `EndOfAction` 分数 1.0 的 `adb-73`/`adb-74` 帧后派发 `ClickCorner`，随后轮询回到详情页 `adb-77`；`StartButton2` preDelay 后使用新帧 `adb-6` 重确认；6 次点击与 trace 完全一致。
- 授权与清理：运行结束立即 `policy.revoke`（`revoked=true`、`used_count=6/16`、有效 `grants=0`）；`control.kill_switch` + `daemon.shutdown` 成功，daemon 退出，`runtime/`（含 discovery/write 文件）已删除；后续仅使用已关闭的隔离状态做只读证据。
- 资源前后（实测 UI）：

| 资源 | 运行前 | 运行后 | 结论 |
| --- | --- | --- | --- |
| 理智 | `84/201`（`FightSanityGuard` OCR 与大厅截图 `home-before-run.png`） | `79/201`（详情页截图 `after-run-detail.png`；大厅 `home-after-run.png`） | 战斗费用 6；期间自然回复 +1（07:26→07:30），净 `-5`；单次且 ≤30 |
| 源石 | `1192`（`home-before-run.png`、`depot-before.png`） | `1192`（`home-after-run.png`、`depot-after-run.png`） | 不变 |
| 合成玉 | `30990`（`home-before-run.png`） | `30990`（`home-after-run.png`） | 不变 |
| 加急许可 | `1`（`depot-before.png`/`depot-items2.png`） | `1`（`depot-after-run.png`） | 不变，零点击 |
| 招募许可 | `52`（`depot-before.png`/`depot-items2.png`） | `52`（`depot-after-run.png`） | 不变，零点击 |
| 信用点 | `59/300`（`store-before.png`） | `59/300`（`store-after-run.png`） | 不变，零点击 |
| LMD（补充观察） | `1890746` | `1890818` | +72 为 1-7 战斗掉落，非购买/刷新/领取消耗 |

- 证据与脱敏：`trace.jsonl` 与 `trace.query` 均 14 行、节点/决策/动作逐行一致（`mismatches=0`）；`diagnosis.export`：`redacted=true`、`screenshot_pixels_included=false`、11 个文件、0 PNG、无 token/write_key/discovery 泄漏。原始证据位于 gitignored `artifacts/windows-m2-fight-hardening/`：trace `state/runs/run-1797895561201-01/trace.jsonl`，帧 `state/frames/run-1797895561201-01/adb-*.png`（含 `adb-1/2/3/6/13/72/73/74/75/76/77.png`），脱敏诊断 `diagnosis-run1/diagnostic-run-1797895561201-01-1797895817367/`，截图 `pre-screen.png`、`home-before-run.png`、`home-after-run.png`、`after-run-detail.png`、`depot-before.png`、`depot-items2.png`、`depot-after-run.png`、`store-before.png`、`store-after-run.png`。

- **2026-12-22 CLI 单次授权 1-7 复验（人工在场，全程未用 `maa-agent run` / `--take-control`，未重启 daemon 或切换租约）**：详情页战前 `SanityInspect` `run-1797933009347-02` 读取 `182/201`；人工签发 `subject=cli`、`scope=time_window`、`ttl_seconds=900`、`budget.count=16`、`allowed_task_types=["FightStart"]` 的 `fight:start` grant（`grant-1797933046896536600-10`，由 IPC 绑定当前 lease/epoch），确认队列无 pending/running 后追加 `FightStart {"max_runs":1}` 并单次启动。`run-1797933103665-03` 为 `completed / fight_completed`，11 条 trace，4 次 accepted 点击（`StartButton1`、`StartButton2`、`ClickCorner` ×2），无失败点击；运行后立即 revoke 该 grant，并撤销此前遗留 grant，核验有效 grant=0（该 grant `used_count=4/16`）。随后详情页 `SanityInspect` `run-1797933258034-04` 读取 `177/201`；`182→177` 为战斗消耗 6 + 期间自然回复 1，符合单次固定 1-7 口径；只读 Inspect 零点击。

## 7. 未验证项、后置项与下一步建议

- 真机未触发（离线整帧/纯函数覆盖）：失败（`FightMissionFailed` 真实 OCR 夹具）、撤退（`AbandonAction`）、代理失效（`agent_not_ready`）、未知弹窗/空白超时（`PrtsErrorConfirm`/`OfflineConfirm` 亦含在内）、`CloseAnno` 重复、`StartButton2` preDelay 中途弹窗、理智不足/费用误读/0/12/30/31、租约轮换与 kill switch 后旧 grant 失效、`task.stop` in-flight Unknown；真机导航依赖固定 1280×720 与已保存的“上一次作战 1-7”卡片，缺卡片即 fail-closed。
- 后置 TODO（本轮记录不扩范围）：① Unknown 执行结果持久化与跨重启恢复审计；② 非 1280×720 的 ROI 缩放（当前固定基准）；③ `GoLastBattle` 文案/日文等 OCR 变体；④ Policy 红线节点的结构化节点分类（当前按 capability/标记与前缀纵深防御）；⑤ `FIGHT_NAV_SETTLE_MS=1800ms` 是**过渡方案**（点击后固定等待再抓帧），后续应以状态确认轮询替代固定等待。
- 上游通用 `Fight` 仍缺跨章节/活动选关、换队、失败重试、连续代理与完整 OCR 字段；一律保持 `unsupported` / fail-closed。自动吃药/碎石、换队与连续代理继续永久硬红线，不纳入 `auto_allow`。
- 自动推荐下一步（仅 Fight 范围，按风险/收益排序，本轮未执行）：1) 为 Unknown 结果 + stop/kill-switch 中断补持久化与离线恢复矩阵；2) 用真实失败/撤退/代理失效帧样本实现离线状态机，再评估受控失败重试（真机需单独授权）；3) 处理 GoLastBattle OCR 文案变体与 ROI 缩放设计评审；4) 把 1800ms 固定等待替换为可观测状态轮询；不启动 M3/PC Provider/VideoSurface/驱动安装/new stage。