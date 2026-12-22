# M2：AwardInspect 只读切片

> 状态：**已实现，通过离线测试、全量门禁与 Win11 真机只读验证**（CI [`51076829103`](https://github.com/Yi41/maa-rs-community/actions/runs/51076829103)，后续提交见 [`STATUS.md`](../STATUS.md) §1）。真机零点击完成日常/周常页面读取，大厅、过渡帧与领取弹窗打开场景（`run-1797929382399-01`）均 fail-closed（不误判可领取、不点击）；未执行 `Award` 领取、未捕获列表/按钮未加载完成的精确帧。日期 2026-12-22。本记录只包含脱敏统计与结论，不含凭据、截图或账号信息。

## 范围

- 任务 `AwardInspect`，能力 `award:inspect`，默认 AutoAllow，内置预算 64 次 / run，空参数，一次截图，零点击。
- **支持从已确认大厅自动只读导航到任务页**（见下方 2026-12-22 补验），也支持人工先打开任务页；不滚动、不领取。
- 只回答**当前打开的标签页**。日常标签有没有奖励，不能推断周常标签。

## 判断依据

全部复用锁定资源（`bf524a2`）已有的模板和 ROI，没有新增坐标。

| 节点 | ROI | 用途 |
| --- | --- | --- |
| `WeeklyTask` | `[400,0,880,100]` | “周常任务”标签的未选中样式，说明停在任务页的其他标签 |
| `AwardFinished` | `[400,0,880,100]` | 同一标签的选中样式。名字来自上游用法，**不代表奖励已领完** |
| `ReceiveAward` | `[950,50,330,150]` | “收集全部”按钮，上游会点击，这里只看 |

- 任一标签样式匹配才算确认页面；都不匹配则 `blocked_node / UnknownSurface`。
- 按钮匹配：`claimable=true`。分数比阈值低 0.15 以上：`claimable=false`。介于两者之间：`award_uncertain`，运行失败，不输出结论。
- 0.15 是工程余量，没有经过真机标定。
- 危险弹窗检查与 `InfrastInspect` 相同，命中即零点击失败。

输出在 `AwardClaimState` 节点：`claimable`、`section`（`weekly` / `other` / `unknown`）、`scope=open_tab_only`、`pageScore`、`buttonScore`。上游没有可直接使用的数量识别，因此不输出可领取数量。

## 已知限制

- “不可领取”的依据是**没看到按钮**，资源里没有能证明“已全部领完”的模板。列表还在加载时可能误报 `false`；本轮已测到 150ms 过渡帧会因标签页模板分数不足（`WeeklyTask 0.7131 < 0.8`）直接 `failed`，但未捕获“页头已确认、列表/按钮尚未加载”的精确状态，仍列为真机待补验项。
- `Award` 是低风险奖励领取（非消耗型），`source=task_engine` 的 `input:tap/swipe` 保持 AutoAllow；`AwardInspect` 的结果不会触发或解锁它。`FightStart` / `RecruitStart` / `MallBuyCredit` 等消耗型任务仍必须 Ask，授权绑定当前 lease/epoch，不能用 `any` / `persistent`。
- `AwardInspect` 可从已确认大厅只读导航到任务页（见下方补验），目标页已在前台时零点击；只读当前打开的标签页，不滚动、不领取。计划仍以 `StartUp` 回大厅为前提。

## 真机只读验证结果（2026-12-22）

环境：Win11 + MuMu `127.0.0.1:16384`，1280×720，国服，隔离 `maad`，未开启 `--direct-input`；导航由人工/ADB 完成，Agent 零点击。

| 场景 | run id | 结果 |
| --- | --- | --- |
| 大厅运行 `AwardInspect` | `run-1797920831951-01` | `failed / blocked_node / UnknownSurface`，1 条 trace `action=null`，零点击 |
| 日常任务页，有可领取奖励 | `run-1797920875660-03` | `completed / award_inspected`，`claimable=true`，`section=other`，`pageScore=0.95097`，`buttonScore=0.97388`，零点击 |
| 周常任务页，无可领取奖励 | `run-1797920906648-04` | `completed / award_inspected`，`claimable=false`，`section=weekly`，`pageScore=0.91375`，`buttonScore=0.11898`，零点击 |
| 点击任务页后 150ms，过渡帧 | `run-1797920973772-06` | `failed / UnknownSurface`（`WeeklyTask 0.7131 < 0.8`），未误报 `claimable=false`，零点击 |
| 点击后 450ms / 250ms，页面已加载 | `run-1797920947306-05` / `run-1797920995636-07` | `completed`，`claimable=true`，`section=other`，零点击 |
| 点击后立即启动，仍截到大厅 | `run-1797920849276-02` | `failed / UnknownSurface`，未误报 `false`，零点击 |
| **领取弹窗打开时**（“获得物资”奖励弹窗） | `run-1797929382399-01` | `failed / blocked_node / UnknownSurface`，1 条 trace：`WeeklyTask.png` 得分 `0.41414 < 0.8`，`action=null`、`dispatch_status=not_sent`，零点击；未误报 `claimable=true`，未关闭/确认弹窗；不猜测弹窗下是否残留任务页 |

- `maa-agent state`：`award.claimable=true` confirmed、`award.section=other` confirmed（source `run-1797920995636-07`，带 confidence/status）。
- `maa-agent plan --goal`（`check_task_rewards`）：仅一步 `s01 AwardInspect`（`award:inspect`，`read_only`，`needs_approval=false`），无领奖步骤；`plan_hash=8eda34b060fc10abc001abb621984b4381a87df33dce371688cccaba686dff28`，`verdict.ok=true`。
- 真实 `maa-mcp` stdio 冒烟：`maa_agent_state` / `maa_agent_plan` / `maa_agent_diagnose` 均只读成功，`plan.executed=false`，调用前后队列/租约/grant/Policy 不变。
- 2026-12-22 当时仍未验证：页头已确认但列表/按钮尚未加载完成的精确帧、真机 `Award` 领取（领取弹窗场景已于 `run-1797929382399-01` 以 `UnknownSurface` 零点击失败关闭）。其中真机 `Award` 普通日常/周常奖励单次领取已于 2026-12-23 补验（`run-1797960090998-01`，`completed`，合成玉 `30990→31490` 为普通任务奖励、非消耗，无活动/付费入口，见 `m2-award-slice.md`）；列表/按钮未加载完成的精确帧仍待自然场景。

## 2026-12-22 大厅自动只读导航补验

- `AwardInspect` 可从已确认大厅（`TerminalDefault` + `InfrastDefault` 双锚点）经已确认的 `TaskDefault` 入口只读导航到任务页；导航点击使用 `award:inspect`（AutoAllow），不使用 `input:*` 或任何消耗能力，不点击领取。
- 目标页已在前台时零点击；未知界面、低置信度、单锚点或危险弹窗（含 `OfflineConfirm`）零点击 fail-closed；导航点击最多 3 次，点击后 800ms 等待 + 最多 10 次仅抓帧轮询（350ms/次）。
- Win11 真机（MuMu 127.0.0.1:16384 / 1280×720）从大厅单独运行 `AwardInspect`：`run-1797957278853-01`，`completed / award_inspected`，3 条 trace：`TaskDefault` 1 次导航点击、`WeeklyTask`、`AwardClaimState`；`claimable=true`，未领奖，Policy 审计仅 `award:inspect`；截图 `artifacts/windows-m2-a-verify/after-award-final.png`。
- 离线：`crates/maa-ipc/tests/inspect_nav.rs` 9 tests PASS（含四任务大厅导航正向、目标页在前台零点击、错误/低置信度入口零点击、未知弹窗/单锚点零点击、3 次重试上限）。原有「任务页只读 / 领取弹窗 fail-closed」证据保持有效。
