# M2：日常任务覆盖扫描 + Award 最小垂直切片

> 状态：**M2 覆盖扫描完成；Award 垂直切片 Win11 真机 PASS（CLI 完整运行 + GUI 勾选/运行/停止）**。日期 2026-12-19；2026-12-23 补充普通日常/周常任务奖励单次真机复验（`run-1797960090998-01`）与 AwardInspect 只读确认（`run-1797960051715-01`）。本报告不包含任何 token / discovery 文件内容。

## 1. 日常任务覆盖扫描（类似 A0）

- 命令：`cargo run -p xtask -- m2-coverage --out docs/acceptance/m2-coverage.md`（`--check` 通过；JSON 归档 `artifacts\windows-m1-b\m2-coverage.json`）。
- 覆盖任务入口：Fight（`FightBegin`,`Fight`）、Recruit（`RecruitBegin`,`Recruit`）、Infrast（`InfrastBegin`,`Infrast`）、Mall（`MallBegin`,`Mall`）、Mission / Award（`AwardBegin`,`Award`；**tasks.json 无 `Mission` 键**，MAA 以 Award 表示任务奖励，接口层显式映射）。

| 任务 | 可执行 | 继承 | 扫描节点 | 边 | 未解析 | 静态缺项 | 任务级参数/配置缺项 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| Fight | 83 | 6 | 87 | 718 | 0 | 0 | 关卡/理智/作战参数 |
| Recruit | 43 | 5 | 47 | 541 | 0 | 0 | 招募位/许可/招募参数 |
| Infrast | 47 | 6 | 52 | 937 | 0 | 0 | 基建顺序/设施/干员排班 |
| Mall | 45 | 4 | 48 | 479 | 0 | 0 | 信用商店购买策略 |
| Mission | 46 | 5 | 49 | 475 | 0 | 0 | 无 Mission 键，显式提示用 Award |
| Award | 46 | 5 | 49 | 475 | 0 | 0 | 切片仅支持空参数 `{}`；扩展参数显式 unsupported |

- 静态闭包内算法（JustReturn / MatchTemplate / OcrDetect）、动作（ClickRect / ClickSelf / DoNothing / Stop / Swipe）、字段（24 类，含 next/onErrorNext/preDelay/postDelay/template/roi 等）均为 `supported_m1`，未解析 0、未归类 0；完整清单见 `docs/acceptance/m2-coverage.md`。
- 扫描修复：`scan_with_entries` 增加前缀去重（与上游 `append_prefix` 语义一致：已有同名 `@` 前缀段不重复加前缀），并缓存展开结果/递归保护，解决 `Recruit` 闭包因 `Recruit@RecruitBegin...` 反复加前缀不终止的问题；StartUp 扫描结果不变。文档字段识别补充 `Docs`（避免 `Docs` 被当未知字段）。

## 2. 垂直切片选型：Award（任务奖励）

选择 Award 而非 Fight：不消耗理智、不依赖关卡配置；入口 `AwardBegin` 在 M1 引擎静态闭包内全部支持。扩展 M2 接口时保留显式拒绝，不静默跳过：

- `maa-core`：`task.append` 支持 `StartUp` 与 `Award`；`Award` 仅接受空参数对象 `{}`，非空参数返回 `InvalidParams`（`unsupported_capability`）；`Mission` 显式拒绝并给出 `alias_of: "Award"` 提示；run summary/事件中的 `chain` 使用实际任务类型（不再硬编码 StartUp）。
- `maa-task`：新增 `run_award`（初始列表 `["AwardBegin"]`，retry_times=20，task_delay_ms=500）。
- `maa-ipc`：`task.catalog` 返回 `StartUp`（已实现）与 `Award`（已实现，空参数 schema）；`rpc.discover` 保持 27 methods。
- GUI：任务选择改为可勾选目录（`task-check-StartUp`、`task-check-Award`），`btn-add-selected` 按勾选追加（StartUp 携带 `start_game_enabled=false`，Award 携带 `{}`），并修复因按钮来源变更导致的 `btn-add-startup` 空引用异常。

## 3. 真机验证

环境：MuMu 12，`D:\MuMuPlayer\nx_main\adb.exe`，serial `127.0.0.1:16384`，1280×720，国服《明日方舟》主界面大厅（任务按钮可见）；daemon `maad.exe` pid 30608，state-dir `artifacts\windows-m2-award\state`，CN 资源；无 token 文件外发。

### 3.1 CLI 完整运行（trace 完整）

- 命令：`maa connect --adb-path D:\MuMuPlayer\nx_main\adb.exe --serial 127.0.0.1:16384 --touch-mode auto` → `maa task append --type Award --params '{}'`（task #1 pending）→ `maa task start`。
- run_id `run-1797674278962-01`；结果 `run_summary.status=completed`、`task_type=Award`、`chain=Award`、`steps=43`、`trace_count=43`。
- trace 43 条：`matched=13`、`unmatched=30`；`unique_nodes=14`；`unsupported=0`；`decision_errors=0`；无 error 动作。
- 关键节点：`AwardBegin` → `Award` → `Task-Entry` → `Task-Entry@SwitchTheme@ToggleSettingsMenu`（兜底换主题）→ `TaskDefault` → `DailyTask` / `WeeklyTask` → `Stop`；最终截图到达任务页并弹窗“报酬已领取”。
- 归档：`artifacts\windows-m2-award\award-status.json`、`award-tasks.json`、`award-trace.json`、`before-award.png`、`award-after.png`。

### 3.2 GUI 勾选 / 运行 / 停止

- GUI pid 71224 附着 daemon；UIA 将 `task-check-StartUp` 置 Off、`task-check-Award` 置 On，点击 `btn-add-selected` 追加 task #2 Award pending。
- 点击 `btn-start`：4 s 时 `state=running`、停止按钮可用；截图 `gui-16-m2-award-running.png`（队列截图 `gui-15-m2-award-selected.png`）。
- 点击 `btn-stop`：2 s 内回到 `connected`，task #2 `stopped`；run_id `run-1797674469283-02`，`run_summary.status=stopped`、`reason=stopped`、`steps=7`、`trace_count=7`、`unique_nodes=7`；截图 `gui-17-m2-award-stopped.png`。
- 归档：`artifacts\windows-m2-award\gui-15-m2-award-selected.png`、`gui-16-m2-award-running.png`、`gui-17-m2-award-stopped.png`、`gui-status-after-stop.json`、`gui-tasks-after-stop.json`、`gui-stopped-trace.json`。

## 4. 测试与回归

| 检查 | 结果 |
| --- | --- |
| `node --check apps\desktop\src\main.js` | PASS |
| `cargo fmt --all -- --check` / `cargo clippy --workspace --all-targets -- -D warnings` | PASS |
| `cargo test --workspace -- --nocapture` | PASS（全 workspace 测试通过，含新增 `m2_award_vertical_slice_runs_with_chain_award_and_full_trace` 与 xtask M2 扫描单测；xtask 5 tests） |
| `cargo test -p xtask -p maa-task -p maa-core --test core_flow -- --nocapture` | PASS：core_flow 7 tests、xtask 覆盖扫描单测 PASS |
| `cargo run -p xtask -- m2-coverage --check` | PASS（6 tasks, unresolved=0, unclassified=0） |
| GUI workspace `cargo fmt --check` / `cargo clippy --all-targets -- -D warnings` / `cargo build` | PASS |

## 5. 后续（不在本切片内，均需显式 unsupported 或后续实现）

- Mall / Infrast / Recruit / Fight 的任务参数与配置层尚未实现；当前 `task.append` 对未实现类型显式返回 `unsupported_capability`。
- Award 仅支持 `{}`；`award` 等扩展参数显式 unsupported。

## 2026-12-23 真机复验：普通日常/周常奖励单次领取（非活动）

环境：Win11 + MuMu 12 `127.0.0.1:16384`，1280×720，隔离 data dir/新 daemon；大厅任务图标有自然徽标 `3`，邮件红点仍在（未处理）。先只读确认，再运行默认 `Award` 一次；未修改代码、未签消耗 grant。

- `AwardInspect`（`run-1797960051715-01`，`c-award-inspect`）：从大厅自动只读导航：`completed / award_inspected`，3 条 trace（`TaskDefault` 1 次导航点击、`WeeklyTask`、`AwardClaimState`），`claimable=true`；截图 `c-after-award-inspect.png` 显示仅“日常任务 / 周常任务”标签有奖励徽标，条目为“累计歼灭任意100名敌人”等普通任务，未出现活动/付费/高价值歧义入口。
- `Award` 默认领奖（`run-1797960090998-01`，`c-award-claim`，参数 `{}`）：`completed / completed`，10 条 trace（`AwardBegin → ReceiveAward → CloseTaskAward → CloseTaskAwardDouble → WeeklyTask → ReceiveAward → CloseTaskAward → CloseTaskAwardDouble → WeeklyTask → AwardFinished`），`accepted` 点击 7 次；仅操作 `ReceiveAward`/`CloseTaskAward*`/`WeeklyTask`/`AwardFinished`，无活动池/付费/源石/碎石/换队/刷新入口；结束后截图 `c-after-award-claim.png` 显示周常任务页已无可收集横幅，大厅任务徽标消失。
- 资源前后（大厅截图 `c-lobby2.png` → `c-lobby-after-award.png`）：理智 `201/201 → 201/201`（不变）、源石 `1192 → 1192`（不变）、合成玉 `30990 → 31490`（+500，普通周常任务奖励，非消耗）、LMD `1909890 → 1909890`（不变）；加急许可 `1`、招募许可 `53`、信用点 `119` 未在本操作中消耗（无相关请求/审计）；有效 `grants=0`。
- `maa-core`/`maa-task`/`maa-ipc` 已改动；如需守门可在下一轮真机门禁复跑 `scripts\windows\verify-m0.ps1` / `verify-m1-a3.ps1`。