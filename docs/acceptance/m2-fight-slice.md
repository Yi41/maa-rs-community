# M2：单关 Fight 最小垂直切片（B2）

> 状态：**B2（2026-12-21）离线实现、离线异常压测、全量离线门禁与 Win11 真机 1-7 单关单次验证 PASS**；**B6（2026-12-22）追加固定 1-7 自动安全导航 + 理智 ≤30 单次真机 PASS**；**Hardening（2026-12-22）合并两份只读审计修复返回阶段 fail-closed、严格解析/模板、单次限制与 grant 绑定并完成真机复验 PASS**，见第 4、5 节与 [`m2-fight-coverage.md`](m2-fight-coverage.md)。本记录只包含脱敏统计与结论，不含任何凭据、截图或账号信息。

## 1. 范围与权限拆分

仅接受固定 `1-7` 单关单次 Fight；任务参数仅接受 `{}` 或 `{"max_runs":1}`（默认/最大 1；`max_runs>1` 或其他参数显式 `unsupported_capability`）：

| 任务 | 主 capability | 默认模式 | 授权与边界 |
| --- | --- | --- | --- |
| `FightInspect` | `fight:inspect` | `AutoAllow` | 内置预算 64（单次抓帧识别只计 1 次，无双倍扣减/漏扣）；只读识别关卡详情、代理状态与危险弹窗，零点击 |
| `FightStart` | `fight:start` | `Ask` | 仅 `human` / `gui` / `cli` 显式授权，AI / automation 自授返回 `human_approval_required`；所有 Fight 点击走 `fight:start` |

- 上游通用 `Fight` 仍为 `unsupported` / `task:consuming`；`Mission -> Award` 映射未改；JSON-RPC/schema 既有必选字段、OCR/视觉栈、LICENSE/NOTICE、CI 与其他分支均未改。
- 严格 allowlist：Inspect 仅允许 `StartButton1` / `UsePrtsSuccessCheck` / `UnableToAgent2`；Start 允许白名单内的 `CloseAnno`、`TerminalDefault`、`GoLastBattle`、`StartButton1`、`StartButton2`、`PRTS1`、`EndOfAction`、`CheckLevelUp`、`ClickCorner`、`PrtsStillLoading`，动作仅允许 `ClickSelf` / `ClickRect` / `DoNothing`；`ClickCornerAfterPRTS` 仅保留 allowlist/严格校验兼容旧 replay，运行时不派发；每个执行节点严格校验精确模板集合、ROI 与 algorithm/action，不接受任意 `any` 匹配。
- 硬红线纵深防御：`UseMedicine` / `MedicineConfirm` / `UseStone` / `NoStone` / `StoneConfirm*` / `CloseStonePage*` / `AbandonAction` / `PrtsErrorConfirm` / `FightMissionFailed*` / `OfflineConfirm*` / `AnnihilationConfirm` 及 `Stop`/`Swipe` 命中即 fail-closed（`blocked_node`、零点击、grant 不可解锁也不消耗）；未知弹窗/空白帧/黑加载帧同样**零点击**，但在导航/战斗/返回阶段仅轮询（500ms），超时后 fail-closed `blocked_node`（返回阶段 `FIGHT_RETURN_MAX_WAIT_MS=10000`）；`is_hard_redline_request` 已补 `sanity` / `medicine` / `stone` / `originium` 标记，即使 grant 存在也直接 `ERR_POLICY_DENY_HARD_REDLINE`。
- 截断上游 `next` 与返回门禁：返回阶段只有**正向确认** `EndOfAction` 专用模板（分数 ≥0.80）才允许 `ClickCorner`（最多 10 次）；`ClickCornerAfterPRTS` 仅靠黑色 `PageLoading-Black` 不再放行；`CloseAnno` 单 run 最多 1 次；其余导航节点最多 3 次；`StartButton2` 首次匹配后 sleep `preDelay` 并重新抓帧复查弹窗/按钮后再点击；`CheckLevelUp` 仅严格命中 `CheckLevelUp.png` + `ClickSelf` 且最多 3 次，点击后重置返回确认；回到详情页检测到 `StartButton1` 立即 `Completed / fight_completed` 只读终止（`action=None`），严禁二次点击开始行动。
- 消耗类 grant 绑定：`fight:start`（及 `mail:claim` / `recruit:start` / `mall:buy_credit`）禁止 `subject=any`、禁止 `persistent`，绑定当前 `lease_holder` + `epoch`；换租约、重启或 kill switch 后旧 grant 失效；Fight 默认仍 Ask，只有本轮显式单次授权才可执行并立即 revoke。
- 长战斗底座边界：战斗等待期轮询 500ms 且无状态变化不刷 trace；单局最大等待 300s 超时 fail-closed（零重试）；自动战斗途中 `task.stop` 若命中点击 in-flight，先落 `dispatch_status=unknown` error trace 再返回 `Cancelled`/`stopped`，`failure.category=action_unknown`、`in_flight_unknown` 递增、不自动重试、不吞 trace。

## 2. 离线实现与测试结果（B2 当轮历史记录，全部 PASS）

> 以下 B2 表格为当轮历史记录；hardening 后测试数量、严格行为与真机复验以第 5 节及 [`m2-fight-coverage.md`](m2-fight-coverage.md) 为准。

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

## 3. 真机验证：1-7 单关单次（PASS）

环境：Win11 + MuMu 12，ADB `127.0.0.1:16384`，国服 1280×720；游戏人工停在 **1-7「暴君」关卡详情页**，**代理指挥已启用**，无消耗性弹窗，执行前截图理智 `85/201`。隔离 daemon（`state-dir artifacts\windows-m2-fight\state`，独立 `MAA_RS_DAEMON` discovery），`owner=cli`、`epoch=1`；使用当前 HEAD 重建后的 `maad` / `maa`。开始前只读截图核查为非预期标题页时曾熔断未启动 daemon；人工切到 1-7 详情页并再次截图确认后才开始。

| 步骤 | 实测结果 |
| --- | --- |
| 1. 快速核查 | `testdata/fight_start_button1_roi.png` 为 `260×61` 按钮局部 OCR 夹具（`4b9f8fd8…`），不含账号/UID；`core.connect` 成功、`control.acquire` 得到 `owner=cli`；`policy.status` 默认 `fight:inspect=auto_allow`、`fight:start=ask`、`grants=0`；`task.catalog` 中 `FightInspect`（`fight:inspect`，不消耗）与 `FightStart`（`fight:start`，消耗、不可逆）均 `implemented` 且空参数 schema（`additionalProperties=false`、无 properties）；通用 `Fight` 仍 `unsupported_capability` / `task:consuming`，append 被拒且队列不残留 |
| 2. 只读 `FightInspect`（`run-1797869888593-01`） | `run_summary.status=completed`、`reason=fight_ready`、`steps=2`；trace：`StartButton1` matched（得分 `0.9997565895318984`，`action=None`）→ `UsePrtsSuccessCheck` matched（得分 `0.9980063438415528`，`action=None`）；`dispatched_total=0`、零点击、无 `fight:start` 审计；`fight:inspect` 审计 1 次 allowed（`used_count=0`、`remaining=63`）；`trace.jsonl` 与 `trace.query` 2 行逐行一致 |
| 3. 未授权 `FightStart`（`run-1797869904486-02`） | 未创建任何 grant；结果 `status=failed`、`reason=action_failed`、`failed_node=StartButton1`，failure 摘要 `category=permission_or_policy`（`policy_approval_required`）；trace 1 行 error 且无 action；`dispatched_total=0`、`rejected_total=1`、零点击、零理智消耗；审计 `fight:start` ask（`policy_approval_required`）；该失败按状态机进入 `core.state=error`，随后 `core.connect` 恢复后仅启动已排队待执行的授权任务（未重试失败动作） |
| 4. 人工显式授权 | `policy.grant`：`capability=fight:start`、`subject=cli`（绑定当前实际租约主体，非 `any`）、`scope=session`、`budget={count:16, cooldown_ms:0}`、`authorized_by=cli`（`source=human_rpc`）；`policy.status` 确认仅 1 条未撤销 grant、`used_count=0` |
| 5. 授权单次 `FightStart`（`run-1797869976104-03`） | 仅运行 1 次、不重试：`status=completed`、`reason=fight_completed`、`steps=9`（9 条 trace）；节点顺序：`StartButton1`（ClickSelf accepted）→ `StartButton2`（ClickSelf accepted）→ `PRTS1`（无 action）→ `ClickCornerAfterPRTS`（ClickRect accepted）→ `EndOfAction`（无 action）→ `ClickCorner` ×3（ClickRect accepted）→ `StartButton1` matched（**`action=None`，只读终止，无二次开始点击**）；共 6 次 accepted 点击，`in_flight_unknown=0`，无 `CheckLevelUp`，无吃药/碎石/抽卡/商城/公招节点 |
| 6. 撤销与一致性/脱敏核对 | 运行结束立即 `policy.revoke`：`effective_immediately=true`、`revoked=true`、`used_count=6/16`；`policy.status` 中有效 grant 数为 0（列表保留 1 条 `revoked=true` 审计记录），daemon 优雅关闭并持久化后 `policy.json` 的 `grants` 为 0；三次运行（含未授权 Run）`trace.jsonl` 与 `trace.query` 按 `run_id` 逐行一致；`diagnosis.export`：`redacted=true`、`screenshot_pixels_included=false`、11 个文件、0 个 PNG、扫描无 token/write_key/测试密钥泄漏 |
| 7. 收尾与清理 | `policy` 审计（`audit_limit=200`）显示 `fight:start` 6 次 allowed（`used_count 0→5`、`remaining 15→10`）、1 次 ask、1 次 revoked；`control.kill_switch` → `kill_switch=true`，`daemon.shutdown` → `ok=true`；`maad` 残留进程 0、`daemon*.json`/`*.write.json` 残留 0；运行后截图确认回到 1-7 详情页、界面理智 `80/201`；仅执行 1 次正常 1-7 关卡，无其他消耗性动作（源石/合成玉/公招加急未发生任何点击，需人工按资源界面复核） |

### 真机未触发的分支（离线与回放已覆盖）

- `PrtsErrorConfirm` / 未知弹窗、代理未就绪、`task.stop` 命中战斗内 in-flight 点击的 Unknown 路径：本次正常低理智战斗未触发，仍由第 2 节离线压测与回放覆盖。
- `CheckLevelUp`：本次 1-7 代理录像无升级弹窗，严格模板与最多 3 次限制由代码和第 2 节正向/单测覆盖。
- 上游通用 `Fight`（跨章节/活动选关导航、失败/撤退/代理失效额外 OCR、`Swipe specialParams`、理智药/碎石自动策略）仍未实现；理智药/碎石等硬红线继续保持 fail-closed，永不 `auto_allow`。

## 4. B6 追加：固定 1-7 自动安全导航与单次 / 理智 ≤30（PASS）

完整覆盖扫描、离线矩阵与资源记录见 [`m2-fight-coverage.md`](m2-fight-coverage.md)。要点：

- 仅 `FightStart` 可在 `fight:start` 授权下自动安全导航 `CloseAnno → TerminalDefault → GoLastBattle`，每节点最多 3 次尝试，点击后等待 1800ms 再抓帧确认；`FightInspect` 仍只读、零点击。
- 固定关卡 `1-7` 与理智硬上限 30：`FightStageTitle` / `FightSanityGuard` / `LastBattleStageGuard` 只读守卫不通过即 `blocked_node`、零点击，即使有 grant 也不解锁；非空参数、通用 `Fight`、选关/换队/吃药/碎石/连续代理保持 `unsupported` / fail-closed。
- 离线：`fight_slice.rs` 7 tests（新增导航正向、未授权/重试上限/重复执行、fixed-stage/sanity hard block）、`fight_matrix.rs` 1 test、`maa-task` Fight 单测 3 tests 全 PASS；修复 `observe_ux` 并发测试 fixture 竞争，全量 workspace 测试 PASS。
- 真机 `run-1797884544886-01`：从大厅自动导航至 1-7 单次开战，`Completed / fight_completed`，14 条 trace，末条 `StartButton1` 只读终止；`grant used_count=8/16` 后立即 `policy.revoke`（有效 `grants=0`），`dispatched_total=8`、`in_flight_unknown=0`；理智 `60→54`（-6），合成玉/源石/LMD 不变；`trace.jsonl` 与 `trace.query` 14 行结构逐行一致（f64 末位精度差）；脱敏诊断包 `redacted=true`、11 文件、0 PNG、token/write_key 零命中；daemon 已 `kill_switch` + `shutdown` 清理。只读复验 `run-1797884821282-02`（2 条 trace、`fight_ready`、零点击）。
- 过程记录：未授权 `run-1797883913694-01` 在 `CloseAnno` 前 Ask 拒绝零点击；首次 `run-1797883961864-02` 因 0.5s 转场渐变帧 `UnknownSurface` 零消耗，已加 1800ms 稳定等待修复（**过渡方案**，后续应以状态确认轮询替代）；`run-1797884108267-01` 期间 Windows 异常重启导致中断（无消耗，恢复后同一账号大厅）。真机未触发失败/撤退/未知弹窗/`task.stop` Unknown，由离线测试覆盖。

## 5. Hardening：合并两份只读审计的修复与真机复验（PASS）

完整细节、五处旁路核实、资源前后表与后续 TODO 见 [`m2-fight-coverage.md`](m2-fight-coverage.md) §3–§7。摘要：

- **返回阶段 fail-closed**：`EndOfAction` 正向确认（score ≥0.80）才允许 `ClickCorner`；`ClickCornerAfterPRTS` 不再因 `PageLoading-Black` 黑加载图标派发；未知弹窗/空白帧只轮询，返回超时 10s 后 `blocked_node`、零点击。
- **解析与守卫严格化**：费用整串严格 `^[-−][1-9][0-9]*$`、范围 `1..=30` 且固定 1-7 必须恰好 6；理智对恰好一个 `/`、两侧 ASCII 数字、`max>0` 且保留 `cur>max`；关卡标题白名单 `1-7` / `OPERATION` 合法尾缀；OCR 分数 <0.80 拒绝；`CloseAnno` 单 run 最多 1 次；`fight_validate_exec_node` 精确模板集合不接受任意 `any`；`StartButton2` preDelay 后重抓帧并复查弹窗/按钮；`StartButton1` 按局扣 1 次且 `max_runs=1`。
- **消耗类 grant**：绑定当前 lease/epoch，禁止 `subject=any` / `persistent`，换租约/重启/kill switch 后失效；Fight 默认仍 Ask；IPC `policy.grant` 绑定 owner/epoch。
- **测试**：`maa-task` 纯函数单测 3 tests；`maa-ipc/fight_slice.rs` 整帧集成 10 tests（新增黑加载/返回未知超时、`CloseAnno` 重复/preDelay 弹窗、大预算 `max_runs=1`/切租约/kill switch 3 tests）；Policy 测试 20 passed（含 consuming 绑定）；`maa-replay/fight_matrix.rs` 1 test 更新通过；ADB 取消新单测通过。
- **真机复验 `run-1797895561201-01`**：从大厅自动导航，`Completed / fight_completed`、14 条 trace、6 次 accepted 点击（`TerminalDefault`→`GoLastBattle`→`StartButton1`→`StartButton2`→`ClickCorner×2`），返回阶段仅 `EndOfAction` 分数 1.0 帧（`adb-73`/`adb-74`）后点击 `ClickCorner`，黑加载/空白帧零点击；`FightSanityGuard` 读取 `84/201` 与 `-6`；grant 运行结束立即 revoke（`used_count=6/16`、有效 `grants=0`），随后 `kill_switch` + `shutdown`。资源实测：理智 `84/201 → 79/201`（战斗消耗 6，自然回复 +1）；源石 `1192→1192`、合成玉 `30990→30990`、加急许可 `1→1`、招募许可 `52→52`、信用点 `59/300→59/300` 均不变；LMD `1890746→1890818`（+72 为战斗掉落）。截图/帧/trace/脱敏诊断位于 gitignored `artifacts/windows-m2-fight-hardening/`（诊断 `redacted=true`、11 文件、0 PNG、无 token/write_key 泄漏）。
- **后置/未验证**：Unknown 持久化、ROI 缩放、`GoLastBattle` 文案、Policy 红线节点分类记 TODO；1800ms 标为过渡方案；真机未触发失败/撤退/未知弹窗/租约轮换 grant 失效等由离线测试覆盖；不扩失败/撤退/受控重试/M3/PC/Video。