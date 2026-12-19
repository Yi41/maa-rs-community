# M2 静态语义与测试矩阵

> 事实来源：[`testdata/m2_matrix.json`](../../testdata/m2_matrix.json)。`crates/maa-ipc/tests/observe_ux.rs::m2_matrix_agrees_with_task_append` 会核对矩阵与 `task.append` / `task.catalog` 的实际行为，两者不一致时测试失败。

| 任务 | 状态 | 证据 | 阻塞项 |
| --- | --- | --- | --- |
| StartUp | **Verified** | `m1-b-report.md`（Win11 MuMu，122 条 trace） | 冷启动（`start_game_enabled=true`）、切换账号 |
| Award | **Verified** | `m2-award-slice.md`（Win11 CLI 43 条 trace 加 GUI）；离线 Mock 矩阵见下 | 非空参数 |
| Mission | **Mapped → Award** | `task.append` 返回 `context.alias_of = "Award"`，不静默改写 | `tasks.json` 中没有 Mission 键 |
| Fight | Unsupported | 静态扫描 83 个可执行节点，0 个未解析 | 关卡、理智、药剂参数；消耗资源 |
| Recruit | Unsupported | 静态扫描 43 个节点 | 招募位、许可、标签策略；消耗资源 |
| Infrast | Unsupported | 静态扫描 47 个节点 | 设施、干员排班 |
| Mall | Unsupported | 静态扫描 45 个节点 | 信用商店购买策略；消耗资源 |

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
