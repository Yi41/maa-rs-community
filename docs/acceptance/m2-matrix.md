# M2 静态语义与测试矩阵

> 事实来源：[`testdata/m2_matrix.json`](../../testdata/m2_matrix.json)。`crates/maa-ipc/tests/observe_ux.rs::m2_matrix_agrees_with_task_append` 会核对矩阵与 `task.append` / `task.catalog` 的实际行为，两者不一致时测试失败。2026-12-22 同步 B1–B6 切片状态、`SanityInspect` 1-7 真机只读与 `maa-agent` 只读验证、`AwardInspect` 任务页真机只读（日常有奖励/周常无奖励/大厅与过渡帧失败关闭）、`InfrastInspect` 通知字段、Fight hardening 复验与 Mail 当前验证口径。

| 任务 | 状态 | 证据 | 阻塞项 |
| --- | --- | --- | --- |
| StartUp | **Verified** | `m1-b-report.md`（Win11 MuMu，122 条 trace） | 冷启动（`start_game_enabled=true`）、切换账号 |
| Award | **Verified** | `m2-award-slice.md`（Win11 CLI 43 条 trace 加 GUI）；离线 Mock 矩阵见下 | 非空参数 |
| AwardInspect | **Verified** | [`m2-award-inspect-slice.md`](m2-award-inspect-slice.md)（Win11 任务页只读 PASS：日常 `run-1797920875660-03` `claimable=true`/`section=other`、周常 `run-1797920906648-04` `claimable=false`/`section=weekly`、大厅 `run-1797920831951-01` 失败关闭、150ms 过渡帧 `run-1797920973772-06` 失败关闭且未误报 `false`，均零点击；`state` 投影 confirmed，`plan` 仅一步只读 `AwardInspect`） | 仅空参数；仅已打开的任务页，只回答当前标签；不领取。未验证：领取弹窗打开、列表未加载完成的精确帧、真机 `Award` 领取 |
| Mission | **Mapped → Award** | `task.append` 返回 `context.alias_of = "Award"`，不静默改写 | `tasks.json` 中没有 Mission 键 |
| Fight | Unsupported | 静态扫描 87 节点 / 718 边（可执行 83、继承基 6），0 个未解析；[`m2-fight-coverage.md`](m2-fight-coverage.md) | 选关/换队/理智药/碎石/连续代理；通用闭包未实现 |
| FightInspect | **Verified** | `m2-fight-slice.md`（1-7 详情页只读真机 PASS）；B6 复验 `run-1797884821282-02` | 仅空参数 `{}` |
| FightStart | **Verified** | `m2-fight-slice.md` + [`m2-fight-coverage.md`](m2-fight-coverage.md)（B2 人工详情页单次 PASS；B6 自动安全导航至固定 1-7、单次、理智 `60→54` ≤30，`run-1797884544886-01`；**Hardening 复验 `run-1797895561201-01`**：14 trace、6 点击、`EndOfAction` 正向确认后 `ClickCorner`、理智 `84→79`（-6 +1 自然回复）、grant 用后立即 revoke，源石/合成玉/加急/招募许可/信用点不变；2026-12-22 CLI 单次复验 `run-1797933103665-03`：11 trace、4 点击、理智 `182→177`、grant `used_count=4/16` 立即 revoke、有效 grant=0） | 固定 1-7；参数仅 `{}` / `{"max_runs":1}`；无失败/撤退/受控重试/下一关/换队/理智药/碎石/连续代理 |
| SanityInspect | **Verified** | [`m2-sanity-slice.md`](m2-sanity-slice.md)（1-7 详情页只读真机 PASS：`run-1797909510422-01`，`117/201`，3 条 trace / `action=null`，零点击；`maa-agent state` 投影 `observed`，`plan --goal examples/agent/spend-sanity.json` 解除阻塞；CI [`51010459140`](https://github.com/Yi41/maa-rs-community/actions/runs/51010459140) 全绿） | 仅空参数；仅 1-7 详情页，大厅无实测 ROI、未做大厅理智读取；`maa-agent run` 未在真机执行，Agent 未执行 `FightStart` / 未验证 grant 实际审批执行 |
| Recruit | Unsupported | 静态扫描 43 个节点 | 招募位、许可、标签策略；通用闭包未实现 |
| RecruitInspect | **Verified** | `m2-recruit-slice.md`（标签选择页只读真机 PASS） | 仅空参数 `{}` |
| RecruitStart | **Verified** | `m2-recruit-slice.md`（普通标签单槽位单次真机 PASS，许可 `47→46`） | 高资/资深/稀有/加急/刷新 fail-closed |
| Infrast | Unsupported | 静态扫描 47 个节点 | 设施、干员排班；`InfrastShift` / `custom_infrast` 未实现 |
| InfrastInspect | **Verified** | `m2-infrast-slice.md`（基建概览只读真机 PASS；通知字段 `run-1797921085626-08` `notificationVisible=true` / `notificationScore=0.95389`，零点击；`state` 中 `infrast.notification_visible` observed） | 仅空参数；干员/换班/生产房间多目标 `unsupported_feature`；未测无通知图标，Inspect 不自行导航 |
| Mall | Unsupported | 静态扫描 45 个节点 | 信用商店购买策略；通用闭包未实现 |
| MallInspect | **Verified** | `m2-mall-slice.md`（信用商店总览只读真机 PASS） | 仅空参数 `{}` |
| MallBuyCredit | **Verified** | `m2-mall-slice.md`（普通材料单次信用点购买真机 PASS，信用点 `679→629`） | 仅信用点安全商品；非信用/付费/加急/刷新 fail-closed |
| Mail | Unsupported | 通用 `Mail` 未实现，拆为 `MailInspect` / `MailClaim` 切片 | 通用闭包未实现 |
| MailInspect | **Verified** | `m2-mail-slice.md`（无红点大厅早退真机 PASS） | 带红点分支仍待补验 |
| MailClaim | Implemented | `m2-mail-slice.md`（离线 PASS；无红点大厅早退真机 PASS） | 当前账号无可领红点邮件，Back/Ask/单次领取真机待补验 |

状态定义：**Verified** = 已实现，并有 Win11 真机验收记录；**Implemented** = 已实现，只有离线测试；**Mapped** = 显式别名错误；**Unsupported** = 显式返回 `unsupported_capability`；**Unknown** = 只做了静态扫描。

## Award 离线 / Mock 异常矩阵（`crates/maa-replay/tests/award_matrix.rs`）

| 场景 | 测试 | 期望 |
| --- | --- | --- |
| 有奖励 | `rewards_available_claims_then_finishes` | 完成，点了领取 |
| 无奖励 | `no_reward_finishes_without_claiming` | 完成，没有领取点击 |
| 重复执行 | `repeated_execution_is_deterministic` | 两次决策流完全一致 |
| 弹窗干扰 | `popup_is_closed_before_continuing` | 先关弹窗再领取 |
| 停止 | `stop_at_boundary_sends_nothing_more` | 取消，停止后不再有动作 |
| 断线 | `disconnect_fails_explicitly_with_device_error` | 失败，`capture_failed`，`category=device` |
| 验证状态 unknown | `dispatched_actions_are_never_reported_verified_by_the_engine` | 引擎从不声称"已验证" |

这些都是 fixture 资源加 Mock 帧的**引擎语义**测试，不代表真实游戏界面。
