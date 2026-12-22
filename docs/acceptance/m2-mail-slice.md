# M2：Mail 最小垂直切片（B1）

> 状态：**离线实现与全量离线门禁 PASS；真机无红点大厅场景 PASS；2026-12-22 自然红点出现后 `MailInspect` 只读命中 `mail_present`、未授权 `MailClaim` 在 `ReceiveMail` 被 Ask 拒绝（零领取点击）均 PASS；带红点邮件的单次人工授权领取仍未真机验证（唯一红点为 200 合成玉的制作组通讯奖励，且 `ReceiveMail` 命中“收取所有邮件”，按不领高价值/活动歧义项与合成玉不变约束未授权）**。日期 2026-12-22。本记录只包含脱敏统计与结论，不含任何凭据、截图或账号信息。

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

## 4. 真机验证：无红点大厅安全早退（PASS）

环境：Win11 + MuMu 12，ADB `127.0.0.1:16384`，国服 1280×720，安全主界面大厅（信封图标无红点）。隔离 daemon（state-dir `artifacts\windows-m2-mail\state`），`owner=cli` 租约，`mail:inspect=auto_allow`、`mail:claim=ask`，运行前后 `grants=0`、无任何 `policy.grant`。

| 运行 | 场景与结果 |
| --- | --- |
| `MailInspect`（`run-1797860991545-01`） | `run_summary.status=completed`、`reason=completed`、`steps=4`；trace：`MailBegin` matched → `MailReturnToHome` matched → `Mail` unmatched（`Mail.png` 得分 0.6026 < 0.8）→ `MailWithoutAward` matched（得分 0.9536 ≥ 0.9，`next=[]`，DoNothing）。全程零点击、零 `mail:claim` 请求、零 `ReceiveMail` 点击、零越权，`dispatched_total=0`。 |
| 未授权 `MailClaim`（`run-1797861086663-02`） | 未授予 `mail:claim`。同一无红点大厅下同样经 `MailWithoutAward` 早退为 `completed`，全程零点击、零 `input:tap`、`dispatched_total=0`、策略审计 0、零越权；因未进入邮箱，未触发领奖前 Ask 拒绝路径（符合上游 `MailWithoutAward` 无 `next` 的早退语义，判定不改其收敛行为）。 |

- 两轮均核对磁盘 `trace.jsonl` 与 `trace.query`：各 4 行，`seq/node/reason_code/outcome` 逐行一致。
- 测试用隔离 daemon 已 `control.kill_switch` + `daemon.shutdown`，无 `maad` 残留进程，无 discovery 文件，无残留 grant；`docs/acceptance/m2-mail-coverage.md` 已归档提交并纳入 `docs/README.md` 索引。

### 4.1 2026-12-22 红点状态复核（未触发 Ask，待补验）

环境：同一 Win11 + MuMu 12（`127.0.0.1:16384`，1280×720），隔离 daemon（`artifacts\windows-m2-mail-red\state`，`owner=cli`、`epoch=1`），`mail:inspect=auto_allow`、`mail:claim=ask`、有效 `grants=0`。B5 结束后游戏位于基建概览页，仅用 3 次 `input:tap` 单次 grant（每次点击后立即 `policy.revoke`，有效 `grants=0`）安全导航：返回→设置页→返回主页→主页信封图标；未点击公告、活动、其他入口。

- 主页截图 `home-red-dot.png`（`artifacts\windows-m2-mail-red\`，gitignored）：信封图标为无角标版本，橙红菱形角标仅在公告与检索入口；邮件模板匹配结果 `Mail.png` 得分 `0.6029 < 0.8`、`MailWithoutAward.png` 得分 `0.9550 ≥ 0.9`。进入邮箱截图 `mailbox-before.png` 显示 `8/100 未读邮件 0`，邮件为已读状态。
- 未授权 `MailClaim`（`run-1797879516851-01`，未授予 `mail:claim`）：`run_summary.status=completed`、`reason=completed`、`steps=8`；trace 依次为 `MailBegin` → `MailReturnToHome@ReturnButton`（仅 1 次 `mail:inspect` 点击返回主页）→ `MailReturnToHome` → `Mail` 未命中 → `MailWithoutAward` 命中（`DoNothing`，`next=[]`）早退；**零 `mail:claim` 请求、零领奖点击、零资源变化**，未进入 `ReceiveMail`，因此未触发 Ask 拒绝路径。
- 脱敏诊断包 `diagnosis.export run-1797879516851-01`：`redacted=true`、`screenshot_pixels_included=false`、11 文件、0 PNG；逐文件扫描无 `write_key` / `Bearer ` / token 值 / discovery 内容泄漏（仅 `README.txt` 声明句中出现这些词），`trace.jsonl` 与 `trace.query` 8 行按 `seq/node/reason_code/outcome` 逐行比对全部一致。
- 清理：`control.kill_switch` → `kill_switch=true`、`direct_input=false`；`shutdown` → `ok=true`；`maad` 进程 0、`daemon*.json` 残留 0、持久化 `policy.json` 有效 `grants=0`。
- 结论：当前账号没有可领的红点邮件（仅“邮件夹”页签 NEW 角标与公告/检索红点，不属于 `MailClaim` 的 `Mail.png` 可领红点状态）。未进行任何人工代点“收取所有邮件”或跨页签操作；本节时带红点 `MailClaim` 的 Ask 拒绝、人工授权与单次领取仍待补验；其中未授权 Ask 拒绝已在下方 4.2 自然红点场景补验 PASS，人工授权单次领取继续待普通低价值邮件补验。


### 4.2 2026-12-22 自然红点出现：只读 Inspect 与未授权 Ask 拒绝（PASS，未执行领取）

环境：同一 Win11 + MuMu 12（`127.0.0.1:16384`，1280×720），隔离 daemon（`artifacts\windows-m2-batch3-real\state`，`owner=cli`、`epoch=1`、有效 `grants=0`，`mail:inspect=auto_allow`、`mail:claim=ask`）。大厅信封图标自然出现橙红菱形角标；未制造、删除或修改任何邮件。

| 运行 | 场景与结果 |
| --- | --- |
| `MailInspect`（`run-1797947678342-02`） | `completed / mail_present`，5 条 trace：`MailBegin`（`DoNothing`）→ `MailReturnToHome`（`0.99977`，`DoNothing`）→ `Mail`（`0.98579`，`ClickSelf accepted` 1 次导航点击进入邮箱）→ `Mail@LoadingText` unmatched → `ReceiveMail`（`0.95425`，`action=null` 只观察）。零 `mail:claim` 请求、零领取点击；`trace.jsonl` 与 `trace.query` 5 行逐行一致。 |
| 未授权 `MailClaim`（`run-1797947729634-03`） | `failed / action_failed`，`failed_node=ReceiveMail`，9 条 trace；`ReturnButton` 与 `Mail` 共 2 次导航点击 `accepted`；领奖点击 `ClickSelf` 在派发前失败：`ok=false`、`dispatch_status=failed`、`error=policy_approval_required: explicit approval required; choose once/this_run/session/time_window/persistent`，策略审计 `mail:claim` 为 `decision=ask / reason_code=policy_approval_required`（`actor_kind=human_cli`、`lease_holder=cli`、`epoch=1`、`grant_id=null`）；**零领奖像素点击**。`trace.jsonl` 与 `trace.query` 9 行逐行一致。 |

邮箱画面（gitignored `artifacts\windows-m2-batch4-realtime\mailbox-inspect.png`，仅本地查看，不交付）：`9/100`、`未读邮件 1`；唯一未读可领项为“制作组通讯#72期奖励发放”（200 合成玉），其余 8 封为已读/已领状态；`ReceiveMail` 模板命中的目标 rect 为 `[1030,633,223,64]`（右下“收取所有邮件”按钮），授权后会一次领取全部可领邮件。按“不领活动歧义/高价值项”以及“源石/合成玉/加急必须不变”的约束，**未签发 `mail:claim` grant、未执行授权领取**；带红点人工授权单次领取继续保持**待补验**，待出现普通低价值单封可领邮件时再补。

资源核对（前后均为零领取点击）：大厅 理智 `201/201`、源石 `1192`、合成玉 `30990`、LMD `1909890`；仓库 `depot-after-mail.png` 加急许可 `1`、招聘许可 `53`；信用点沿用最近实测基线 `59`（本次无领取/购买操作）。源石/合成玉/加急均未变化。有效 `grant=0`，任务队列仅 `done`/`failed` 记录。

### 2026-12-23 自然红点复验（仍不领取活动高价值邮件）

环境：Win11 + MuMu 12 `127.0.0.1:16384`，1280×720，国服大厅（信封自然橙红菱形角标）；未制造/删除/修改邮件，未签发任何 `mail:claim` grant。

| 运行 | 结果 |
| --- | --- |
| `MailInspect`（`run-1797959748183-01`，`c-mail-inspect`） | 从大厅只读运行：`completed / mail_present`，5 条 trace（`MailBegin`、`MailReturnToHome`、`Mail` 导航点击 1 次 `accepted`、`Mail@LoadingText`、`ReceiveMail` 只观察 `action=null`）；零 `mail:claim` 请求、零领取点击；截图 `c-after-mail-inspect.png` 显示邮箱 `9/100`、未读 `1`，唯一未读仍是“制作组通讯#72期奖励发放”200 合成玉（活动高价值/歧义，且“收取所有邮件”会一次全领）。 |
| 未授权 `MailClaim`（`run-1797960028632-01`，`c-mail-claim-unauth`） | `failed / action_failed`，`failed_node=ReceiveMail`，5 条 trace；`Mail` 1 次导航点击 `accepted`；领奖 `ClickSelf` 在派发前失败：`dispatch_status=failed`、`error=policy_approval_required: explicit approval required; choose once/this_run/session/time_window/persistent`；策略审计 `mail:claim` 为 `decision=ask / reason_code=policy_approval_required`（`actor_kind=human_cli`、`lease_holder=cli`、`epoch=1`、`grant_id=null`），**零领奖像素点击**；有效 `grants=0`。 |

按“不领活动高价值/歧义项”和“源石/合成玉/加急必须不变”，本次未对制作组通讯邮件签发 grant、未领取。**普通低价值可领邮件单次人工授权领取仍待自然场景补验。**

### 待有可领邮件时补验

- 带红点可领普通低价值邮件下的**单次人工授权 `MailClaim`**：`run-1797947729634-03` 已验证未授权在 `ReceiveMail` 前被 Ask 拒绝（零领奖点击）；人工显式授权后仅领取一次（授权绑定当前实际 subject，`scope="once"`，结束后确认 grant 已消费或显式撤销，不留残留），且记录理智/源石/合成玉/加急/招募许可/信用点前后值。
- 带红点时的 `Mail` / `ReturnButton` / `ReceiveMail` / `ReceivedAllMail` 授权领取后命中与退出 reason（`mailbox_empty` / `mail_present`）。
- 以上路径的离线与回放已由第 3 节测试覆盖；`task.stop` 产生 Unknown、failure 摘要与脱敏诊断包仍为后续真机待验项。

## 5. 真机最小操作步骤（带红点邮件补验时参考）

前置：MuMu 12 / `127.0.0.1:16384` / 1280×720，游戏停在安全的主界面大厅；按 `docs/QUICKSTART.md` 启动隔离 daemon 并连接设备、获取租约。

```powershell
# 1) 确认任务目录包含 MailInspect / MailClaim
cargo run -p maa-cli -- task catalog

# 2) 只读：MailInspect（AutoAllow，内置预算 64，不点击领取）
cargo run -p maa-cli -- task append --type MailInspect --params "{}"
cargo run -p maa-cli -- task start
cargo run -p maa-cli -- trace last --limit 50

# 3) 领取：先不授权运行 MailClaim，确认 Ask 拒绝（零领取点击）
cargo run -p maa-cli -- task append --type MailClaim --params "{}"
cargo run -p maa-cli -- task start
cargo run -p maa-cli -- task list

# 4) 人工显式授权当前实际 subject 且 scope=once（非 AI 自动授予），再运行仅一次领取
cargo run -p maa-cli -- policy grant '{"capability":"mail:claim","subject":"<当前实际subject>","scope":"once"}'
cargo run -p maa-cli -- task start
cargo run -p maa-cli -- trace last --limit 50
cargo run -p maa-cli -- policy status   # 确认 grant 已消费或显式撤销
```

每次运行后核对 `trace.query` 与磁盘 `trace.jsonl` 按 `run_id` 逐行一致；如出现任何危险弹窗/非白名单节点应立即停止并保留脱敏诊断包。