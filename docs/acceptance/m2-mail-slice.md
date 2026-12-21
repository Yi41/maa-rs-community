# M2：Mail 最小垂直切片（B1）

> 状态：**离线实现与全量离线门禁 PASS；真机 MailInspect / MailClaim 尚未执行（待确认后验证）**。日期 2026-12-21。本记录只包含脱敏测试结果，不含任何凭据、截图或账号信息。

## 1. 范围与权限拆分

Mail 从第一天拆分为“看”与“领”两个独立 capability，任务类型仅接受空参数 `{}`：

| 任务 | 主 capability | 默认模式 | 授权与边界 |
| --- | --- | --- | --- |
| `MailInspect` | `mail:inspect` | `AutoAllow` | 内置预算上限 64（每次点击单次计数；`task_engine` 带 `run_id` 时按 run 隔离）；仅导航与观察，`ReceiveMail` 命中只记录 matched trace、`action=None`，不点击领取 |
| `MailClaim` | `mail:claim` | `Ask` | 仅人工显式授权；`authorized_by` 仅接受 `human` / `gui` / `cli`，AI / automation 自授返回 `human_approval_required`；点击 `ReceiveMail` / `CloseTaskMail` / `CloseTaskMailDouble` 走 `mail:claim`，导航仍走 `mail:inspect` |

- 任务控制（append/update/remove/start）使用 `task_control_capability`，`MailClaim` 属于已知任务走 `task:start`，不会误消耗或绕过 `mail:claim` 的运行期授权。
- 严格 allowlist：仅允许 `MailBegin`、`MailReturnToHome`、`Mail`、`MailWithoutAward`、`ReceivedAllMail`、`ReceiveMail`、`CloseTaskMail*`、`LoadingText*`、`LoadingIcon`、`ReturnButton`、`ReturnConfirm`、`QuickSwitch@ToHome*`、`QuickSwitch@Confirm` 等白名单节点；`MailClaim` 才允许 `ReceiveMail` / `CloseTaskMail*` 执行点击，`MailInspect` 对 `ReceiveMail` 只观察。
- 危险节点一律 fail-closed（禁止落入 `Stop` 或通用 `input:tap`）：`TodaysSupplies*`、`StartToWakeUp*`、`StartLoginBServer*`、`GameStart*`、`OfflineConfirm*`、`SwitchTheme@*`、`CloseAnno*`、`WeeklyTask*`、`AwardFinished*`、`DailyTask*`、`ReceiveAward*`、`NotDownloadVoice*`、`Home` 及 `Stop` 均不执行点击；编译后的候选节点名与动作类型也会二次校验（仅允许 `ClickSelf` / `ClickRect` / `DoNothing`）。

## 2. 最小节点链路与收敛

- 入口 `MailBegin`（retry 20 / delay 500ms）→ `MailReturnToHome`（必要时走 `QuickSwitch@ToHome*` / `QuickSwitch@Confirm`）→ `Mail` → `ReturnButton` → `ReceiveMail` / `ReceivedAllMail`。
- 成功退出：匹配 `ReceivedAllMail`（两模式）或 `ReceiveMail`（仅 `MailInspect` 观察）时在动作前结束，返回 `Completed`，reason 分别为 `mailbox_empty` / `mail_present`，不产生领取点击。
- 安全收敛：仅剩 `Stop` 视为 `Completed`；白名单为空或出现未知/危险节点时返回 `blocked_node` fail-closed，并落 error trace，不重试、不降级到通用点击；`Mail` 步数上限 64，超限返回 `mail_step_limit`。
- `task.stop` 与动作 Unknown 并发：即使已置位 cancel，也先落 `dispatch_status=unknown`、`reason_code=action_outcome_unknown` 的 error trace，再返回 `Cancelled`/`stopped`；failure 摘要归类 `action_unknown`，不自动重试、不吞 trace；`in_flight_unknown` 递增。
- 弹窗遮挡：`OfflineConfirm` 等危险节点作为 watch 命中后立即 `blocked_node`，failure 归类 `popup_or_unknown_surface`，诊断包导出脱敏且不含 key 与截图。

## 3. 离线实现与测试结果（全部 PASS）

实现：`maa-types`（policy/task 元数据）、`maa-core`（Policy 默认/授权/预算、control、failure、执行分派）、`maa-controller`（capability 输入分派）、`maa-task`（Mail allowlist/runner、Unknown+cancel 修复）、`maa-ipc`（`task.catalog` 与发现描述）、`maa-replay`（Mail 路由、recorded Unknown 抑制点击、lint）、`xtask`（replay 输出 `unknown_actions`）。

| 测试 | 覆盖 | 结果 |
| --- | --- | --- |
| `crates/maa-ipc/tests/mail_slice.rs`（6 tests） | 目录/默认模式/参数校验/AI 自授拒绝；`mail:inspect` 内置预算单次计数（2 次 inspect tap：`used_count=[0,1]`、`remaining=[63,62]`、`dispatched_total=2`，无 `mail:claim` 请求）；空邮箱零 `mail:claim` 请求且零 `ReceiveMail` 点击；`MailClaim` 默认 Ask 拒绝 → 人工 `policy.grant` 后仅领取一次；意外弹窗 fail-closed + 诊断包脱敏 + `trace.jsonl==trace.query`；执行中 `task.stop` 产生 Unknown（`in_flight_unknown==1`、`failure.category=action_unknown`、trace 末条 `dispatch_status=unknown`、无自动重试、脱敏通过） | 6 passed |
| `crates/maa-replay/tests/mail_matrix.rs`（5 tests） | 引擎级 `MailInspect` 只观察不点击；`MailClaim` 空邮箱不领取；弹窗 watch 零点击阻断；recorded Unknown 回放识别 `unknown_actions==1`、不合成 Claim 点击、diff identical；`MailClaim` 单次领取点击 | 5 passed |
| `crates/maa-task/src/lib.rs` 单测（`mail_allowlist_is_strict_and_fail_closed`） | 危险节点 deny / 白名单 allow / `Stop` 安全收敛 / blocked / frontier 过滤 / capability 映射 | 2 passed |

全量离线门禁：

```bash
cargo fmt --all -- --check                               # PASS
cargo clippy --workspace --all-targets -- -D warnings    # PASS
cargo test --workspace --locked --no-fail-fast           # PASS（全 workspace）
cargo run -p xtask -- schemas --check                    # PASS（schemas OK, 15 files）
```

## 4. 真机待验项（尚未执行）

本次不执行真机 MailClaim 点击；以下项目待在 1280×720 国服 ADB 真机确认：

- 真机识别 `MailBegin` / `MailReturnToHome` / `Mail` / `ReturnButton` / `ReceiveMail` / `ReceivedAllMail` 的命中情况与误识别率（含真实上游资源模板与 OCR）。
- `MailInspect`：空邮箱与有邮件两种状态均 `Completed`（reason `mailbox_empty`/`mail_present`），后者零领取点击。
- `MailClaim`：默认 Ask 在未授权时拒绝且只完成导航；人工授权后仅领取一次，不重复领取。
- 真机 `task.stop` 与 Unknown 场景的 `trace.jsonl == trace.query`、`in_flight_unknown`、failure 摘要与脱敏诊断包。
- 真机 `maa-replay` 可读取 Unknown 记录且不合成点击。

## 5. 真机最小操作步骤（待确认后执行）

前置：MuMu 12 / `127.0.0.1:16384` / 1280×720，游戏停在安全的主界面大厅；按 `docs/QUICKSTART.md` 启动 daemon 并连接设备、获取租约。

```powershell
# 1) 确认任务目录包含 MailInspect / MailClaim
cargo run -p maa-cli -- task catalog

# 2) 只读：MailInspect（AutoAllow，内置预算 64，不点击领取）
cargo run -p maa-cli -- task append --type MailInspect --params "{}"
cargo run -p maa-cli -- task start
cargo run -p maa-cli -- trace last --limit 50

# 3) 领取：先不授权运行 MailClaim，确认 Ask 拒绝（只导航、零领取点击）
cargo run -p maa-cli -- task append --type MailClaim --params "{}"
cargo run -p maa-cli -- task start
cargo run -p maa-cli -- task list

# 4) 人工显式授权后（本人 CLI/GUI，非 AI 自动授予），再运行仅一次领取
cargo run -p maa-cli -- policy grant '{"capability":"mail:claim","subject":"any","scope":"once"}'
cargo run -p maa-cli -- task start
cargo run -p maa-cli -- trace last --limit 50
```

每次运行后核对 `trace.query` 与磁盘 `trace.jsonl` 按 `run_id` 逐行一致；如出现任何危险弹窗/非白名单节点应立即停止并保留脱敏诊断包。