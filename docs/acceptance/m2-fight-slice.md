# M2：单关 Fight 最小垂直切片（B2）

> 状态：**离线实现、离线异常压测与全量离线门禁 PASS；真机 1-7 单次验证待用户确认后执行（本步未跑真机、未消耗理智）**。日期 2026-12-21。本记录只包含脱敏统计与结论，不含任何凭据、截图或账号信息。

## 1. 范围与权限拆分

仅接受人工已停在目标关卡详情页、且代理已启用的单关单次 Fight；任务参数仅接受 `{}`：

| 任务 | 主 capability | 默认模式 | 授权与边界 |
| --- | --- | --- | --- |
| `FightInspect` | `fight:inspect` | `AutoAllow` | 内置预算 64（单次抓帧识别只计 1 次，无双倍扣减/漏扣）；只读识别关卡详情、代理状态与危险弹窗，零点击 |
| `FightStart` | `fight:start` | `Ask` | 仅 `human` / `gui` / `cli` 显式授权，AI / automation 自授返回 `human_approval_required`；所有 Fight 点击走 `fight:start` |

- 上游通用 `Fight` 仍为 `unsupported` / `task:consuming`；`Mission -> Award` 映射未改；JSON-RPC/schema 既有必选字段、OCR/视觉栈、LICENSE/NOTICE、CI 与其他分支均未改。
- 严格 allowlist：Inspect 仅允许 `StartButton1` / `UsePrtsSuccessCheck` / `UnableToAgent2`；Start 额外允许 `StartButton2` / `PRTS1` / `EndOfAction` / `PrtsStillLoading` / `CheckLevelUp` / `ClickCorner` / `ClickCornerAfterPRTS`，且仅允许 `ClickSelf` / `ClickRect` / `DoNothing`。
- 硬红线纵深防御：`UseMedicine` / `MedicineConfirm` / `UseStone` / `NoStone` / `StoneConfirm*` / `CloseStonePage*` / `AbandonAction` / `PrtsErrorConfirm` / `FightMissionFailed*` / `OfflineConfirm*` / `AnnihilationConfirm` 及未知弹窗/`Stop` 全部 fail-closed（`blocked_node`、零点击、grant 不可解锁也不消耗）；`is_hard_redline_request` 已补 `sanity` / `medicine` / `stone` / `originium` 标记，即使 grant 存在也直接 `ERR_POLICY_DENY_HARD_REDLINE`。
- 截断上游 `next`：`ClickCorner` 后回到关卡详情页检测到 `StartButton1` 立即作为 `Completed` / `fight_completed` 终止，严禁二次点击开始行动；`CheckLevelUp` 仅严格命中 `CheckLevelUp.png` + `ClickSelf` 且最多 3 次；`ClickCorner` 最多 10 次；`ClickCornerAfterPRTS` 最多 10 次。
- 长战斗底座边界：战斗等待期轮询 500ms 且无状态变化不刷 trace；单局最大等待 300s 超时 fail-closed（零重试）；自动战斗途中 `task.stop` 若命中点击 in-flight，先落 `dispatch_status=unknown` error trace 再返回 `Cancelled`/`stopped`，`failure.category=action_unknown`、`in_flight_unknown` 递增、不自动重试、不吞 trace。

## 2. 离线实现与测试结果（全部 PASS）

实现涉及：`maa-types`（policy/task 元数据）、`maa-core`（Policy 默认/授权/预算与 `FightInspect` 单次计数、任务分派）、`maa-task`（Fight allowlist/runner、轮询节流、单局超时、Unknown+cancel）、`maa-ipc`（`task.catalog` 与发现描述）、`maa-replay`（Fight 路由与 recorded Unknown 回放）、测试夹具 `testdata/fight_start_button1_roi.png`。

| 测试 | 覆盖 | 结果 |
| --- | --- | --- |
| `crates/maa-ipc/tests/fight_slice.rs`（4 tests） | 目录/默认模式/参数校验/AI 自授拒绝/通用 Fight 仍 unsupported；`FightInspect` 单帧 `fight:inspect` 预算恰好计数 1 次（`used_count=0`、`remaining=63`、零点击、无 `fight:start`）；人工授予 `fight:start` 后 `UseMedicine` / `UseStone` / `MedicineConfirm` / `NoStone` / `AbandonAction` / `OfflineConfirm` / `OfflineConfirmAfterBattle` 仍全部 fail-closed 且 grant `used_count=0`；sanity/medicine/stone/originium 红线；未授权 Ask 拒绝与未知弹窗 `UnknownSurface`；代理未就绪 `agent_not_ready`；`PrtsErrorConfirm` 阻断、诊断分类 `popup_or_unknown_surface` 与脱敏诊断包无 key/像素泄漏；正向链 `ClickCorner` 后回到详情页 `StartButton1` 只读终止、共 4 次点击且 `StartButton1` 仅点击 1 次；长战斗空帧节流 + in-flight `task.stop` 产生 Unknown（`in_flight_unknown==1`、`failure.category=action_unknown`、trace 末条 `dispatch_status=unknown`、`trace.jsonl==trace.query` 逐行一致、脱敏通过） | 4 passed |
| `crates/maa-replay/tests/fight_matrix.rs`（1 test） | 战斗内第 3 次点击（`ClickCornerAfterPRTS`）Unknown：回放识别 `unknown_actions==1`、不合成该点击（仅保留前 2 次 Start 点击）、trace diff identical、末条 `dispatch_status=unknown`、lint 无 error | 1 passed |
| `maa-core` Policy 单测（3 个 Fight 用例） | `fight:inspect=AutoAllow`、`fight:start=Ask`、human-only 授权；硬红线前缀在 grant 下仍拒绝；`fight:inspect` 连续 2 次 reserve/commit 为 `used=1/2`、`remaining=63/62`（单次计数）；既有 task metadata fail-closed 仍通过 | 3 passed |
| `maa-task` 单测（`fight_allowlist_is_strict_and_dangerous_nodes_fail_closed`、`fight_single_battle_timeout_boundary_is_fail_closed`） | 危险前缀 deny、未知变体 fail-closed、Inspect/Start allowlist 差异、动作安全与 capability 映射；单局超时边界 fail-closed | 2 passed |

全量离线门禁：

```bash
cargo fmt --all -- --check                               # PASS
cargo clippy --workspace --all-targets -- -D warnings    # PASS
cargo test --workspace --locked --no-fail-fast           # PASS（全 workspace）
cargo run -p xtask -- schemas --check                    # PASS（schemas OK, 15 files）
```

## 3. 真机验证待验项与最小安全步骤（1-7）

前置与红线：Win11 + MuMu 12 / `127.0.0.1:16384` / 1280×720；游戏人工停在目标关卡详情页且**代理已启用**、理智充足、无消耗性弹窗；使用隔离 daemon 与人工租约；任何未知弹窗/非白名单节点/非预期界面立即停止并仅保存脱敏诊断包，禁止强行重试；不得由 AI 自授。

1. 启动隔离 daemon，完成 `core.connect`、`control.acquire`，`policy.status` 确认 `fight:inspect=auto_allow`、`fight:start=ask`、无残留 grant。
2. `task.catalog` 确认 `FightInspect` / `FightStart` 为 `implemented`（空参数），并确认通用 `Fight` 仍未 implemented；记录当前理智/源石/合成玉/公招加急基线。
3. 只读 `FightInspect`（`params={}`）：确认 `Completed` / `fight_ready`、零点击、`dispatched_total=0`、零 `fight:start` 请求/审计、`fight:inspect` 仅单次计数；核对 `trace.jsonl` 与 `trace.query` 逐行一致（预期 `StartButton1` + `UsePrtsSuccessCheck` 两行无 action）。
4. 不授权直接运行一次 `FightStart`：确认在点击前被 Ask 拒绝（`permission_or_policy`、零点击、grant 0）。
5. 人工显式授权并绑定**当前实际 subject**：`scope="session"` + 小额预算（建议 `budget.count<=16`、`cooldown_ms=0`；因单局至少 2 次开始确认 + 1 次收尾点击，`scope="once"` 不足以完成一局，必须结束后立即 `policy.revoke`）；再次 `policy.status` 确认 grant 生效且额度受限。
6. 运行仅 1 次 `FightStart`（不重试）：确认进入战斗并正常结算回到关卡详情页后 `Completed` / `fight_completed`；核对 trace 顺序为 `StartButton1 -> StartButton2 -> PRTS1 -> (可选 ClickCornerAfterPRTS/CheckLevelUp/ClickCorner) -> StartButton1`，最后一条 `StartButton1` 为只读终止（action=None）、绝无第二次开始点击；战斗中如出现 `PrtsErrorConfirm` 等弹窗立即停止。
7. 收尾核对：立即 `policy.revoke` 并 `policy.status` 确认无残留 grant；核对 `trace.jsonl` 与 `trace.query` 按 `run_id` 逐行一致；`diagnosis.export` 确认脱敏且无凭据/像素；人工核对理智仅正常关卡消耗，源石/合成玉/公招加急未发生意外消耗。当前仅完成离线验证，真机上述 1-7 待用户确认后再执行。