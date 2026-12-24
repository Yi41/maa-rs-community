# Daily Tasks MVP 安全闭环测试矩阵（fix/daily-mvp-safety-closure）

- 审计基线：`1bc52233e8efdfd7026a8fb515d33f15b8b125dd`（`feature/daily-mvp`，只读保留）。
- 日期：2026-12-24；状态：**离线工程修复与跨层测试完成；真机未执行；外部审计待进行**。
- 原则：所有新增“跨层测试”必须真实经过 `CoreService` / `RecordingSurface` / `Policy` / `maa-task` 执行路径（使用 MockController 与真实 vendor resource/OCR 或真实 task testdata），不以单独构造的 `PolicyRequest` 替代 daemon 边界证明；真机字段均标未执行。

## 1. Mall（P0）

跨层测试：`crates/maa-ipc/tests/mall_slice.rs::mall_cross_layer_validated_price_enforces_daily_budget_and_persistence`（真实 vendor resource + MockController + Core/RPC + task detail OCR + RecordingSurface + Policy 持久化 `policy.json`）。

| 场景 | 期望 | 验证层 | 结果 |
| --- | --- | --- | --- |
| 普通材料价格 30，购买成功 | 设备写入经详情价格验证，账本增加 30，`cost_units=30` | Core → task → RecordingSurface → Policy → 持久化账本 | 离线 PASS |
| 普通材料价格 50 | 允许，每日账本累计正常 | 同上 | 离线 PASS |
| 普通材料价格 51 | 详情/设备写前拒绝，零购买点击 | task 详情校验 + Policy `mall_proof_denial` | 离线 PASS |
| 当日已消费 70，本次 30 | 允许至 100 | Policy 每日预算预留/提交 | 离线 PASS |
| 当日已消费 80，本次 30 | 拒绝（100 上限），零设备写 | Policy 每日预算预留 | 离线 PASS |
| 两个并发购买（pending 预留） | `committed + pending + 本次 <= 100`，不突破 100 | Policy 锁内预留 | 离线 PASS |
| 缺失价格 / 零价格 | fail-closed 拒绝，零购买点击 | task 详情验证 + Policy proof | 离线 PASS |
| 未知支付货币 / 付费商品 / 加急商品 | 拒绝，零购买点击 | task 详情验证 + Policy proof | 离线 PASS |
| 刷新操作 / 未知商品 | 拒绝，零购买点击 | task 详情校验/白名单 + Policy proof | 离线 PASS |
| `cost_units=0` 绕过尝试 | Policy 拒绝，不计为合法消费 | Policy `mall_proof_denial` / `daily_budget_denial` | 离线 PASS |
| Accepted | 提交该次消费到持久化账本 | RecordingSurface → Policy commit | 离线 PASS |
| Unknown | 保守提交（不退款、不重试） | RecordingSurface → Policy Unknown commit | 离线 PASS |
| 明确零写入失败 | rollback 预留，不扣账本 | Policy rollback | 离线 PASS |
| 重复 `command_id` | 不重复扣费，拒绝重复购买命令 | Policy `mall_command_id_duplicate` | 离线 PASS |
| daemon 重启 | 重载 `policy.json`，每日账本保持 | Core 重启 + PolicyStore load | 离线 PASS |
| Agent 重启 | 不重置每日预算（预算在 daemon，不在 Agent） | 新 Agent/新 Core session + 已有状态目录 | 离线 PASS |

## 2. Fight（P1）

跨层测试：`crates/maa-ipc/tests/fight_safety_closure.rs`（6 tests，真实 vendor resource + MockController + Core RPC + task `FightStart`/`SanityInspect` + RecordingSurface + Policy）；另适配 `crates/maa-agent/tests/{sanity,agent,daily,daemon_process_tests}.rs`、`crates/maa-ipc/tests/{fight_slice,ai_consuming_grant}.rs`。

| 场景 | 期望 | 验证层 | 结果 |
| --- | --- | --- | --- |
| 正常成功：SanityInspect → FightStart | daemon 记录 checkpoint，`used_count=1`，设备写通过 Policy | Core RPC + task + RecordingSurface + Policy | 离线 PASS |
| 不同 `plan_id` | 拒绝 `fight_plan_mismatch`，零点击 | Policy `validate_ai_fight_request`（daemon 边界） | 离线 PASS |
| 不同 `plan_hash` | 拒绝 `fight_plan_hash_mismatch`，零点击 | 同上 | 离线 PASS |
| plan 元数据缺失（request 或 grant） | `fight_plan_metadata_missing` / mismatch，零点击 | 同上 | 离线 PASS |
| 人类批准 floor 被篡改 | `fight_plan_metadata_mismatch`，零点击 | 同上 | 离线 PASS |
| 不同 stage / 非 1-7 / 缺失 stage | `fight_plan_metadata_mismatch` / missing，零点击 | 同上 | 离线 PASS |
| 非 6 理智成本 / 缺失成本 | 拒绝，零点击 | 同上 | 离线 PASS |
| 旧 / 过期 / 未来 SanityInspect checkpoint | `fight_checkpoint_stale`，零点击 | daemon checkpoint TTL 校验 | 离线 PASS |
| checkpoint 与 run 不匹配 / 复用上一局 | `fight_checkpoint_reused` / 缺少新 checkpoint，零点击 | checkpoint map + run/checkpoint 绑定 | 离线 PASS |
| checkpoint 与 plan/hash 不匹配 | `fight_checkpoint_plan_mismatch`，零点击 | Policy checkpoint 校验 | 离线 PASS |
| checkpoint 理智不足 `floor + 6`（如 floor 50 + 当前 55） | `fight_insufficient_sanity`，零设备写 | Policy `current >= floor + 6` | 离线 PASS |
| 第一局成功、第二局重新读取理智 | 第一局使用 pre-checkpoint，第二局必须新 checkpoint（复用旧 checkpoint 拒绝）；新 checkpoint 后第二局成功 | Core task 执行链 | 离线 PASS |
| 同 run 更换 `task_id` | `(grant_id, run_id)` 去重，只扣 1 | Policy run-scoped 预算 | 离线 PASS（Policy 单测 + Core/Agent 适配） |
| 不同 run | 每局各扣 1 | 同上 | 离线 PASS |
| `count=1` 第二局 | 拒绝（`policy_budget_exhausted`），零点击 | 同上 | 离线 PASS |
| `N>5` / 未开启多局开关 / 元数据非法 | grant RPC 拒绝（`invalid_budget` / `multi_run_disabled` / `multi_run_metadata_required`） | daemon `policy.grant` RPC | 离线 PASS |
| AI 自批 | 拒绝（`human_approval_required` / write denied） | Policy grant 校验 | 离线 PASS |
| 人类 active lease 优先 | AI `control.acquire` 返回 `lease_held`，人类接管轮换 epoch 使 AI grant 失效 | Core lease + Policy | 离线 PASS |
| epoch 改变 / revoke / kill switch | grant 失效，kill switch 清空 checkpoint，零后续点击 | Policy 生命周期 | 离线 PASS |
| Unknown 后停止 | 本局扣 1 并立即停止后续局，不重试 | RecordingSurface → Policy commit | 离线 PASS（Policy/Agent 既有 + 适配） |
| 已 Accepted 后游戏内放弃返还理智 | 不退款（grant 不返还） | Policy 预算/退款语义 | 离线 PASS（Policy 既有测试） |
| Agent 预检失败（缺 pre-check/缺 grant） | `task.append`/`task.start` 零写入，Paused | `maa-agent` validator/executor | 离线 PASS |

说明：Agent/planner 预检只是前置防线；上表 plan/floor/checkpoint 的最终强制均在 daemon `validate_ai_fight_request` 与 `RecordingSurface` 生成的 `PolicyRequest`，不是 Agent 自信声明。多局真机、多局失败/Unknown 真机均**未执行**。

## 3. Mail（P1）

真实任务实现测试：`crates/maa-ipc/tests/mail_slice.rs`（9 tests，真实 Core/RPC/task `MailClaim`，真实 vendor PaddleOCR 加载，token PNG overlay 到 claim frame）；`crates/maa-replay/tests/mail_matrix.rs`（6 tests，真实 `run_mail_claim` 与 replay）；`crates/maa-task/src/lib.rs` `mail_reward_tests`（分类器与 OCR guard 单元测试）。不是只测分类器。

| 场景 | 期望 | 验证层 | 结果 |
| --- | --- | --- | --- |
| `ctx.ocr=None`（fake OCR/初始化失败） | `MailClaim` 在领取动作前失败 `mail_reward_ocr_unavailable`，零点击、无 `mail:claim` 审计/设备写、无 task 级绕过 | Core task 真实实现（`mail_claim_without_ocr_fails_closed_before_policy_and_device_write`）+ replay（`mail_claim_without_ocr_fails_closed_on_engine_level`） | 离线 PASS |
| OCR 返回 `Err` | `mail_reward_ocr_failed`，零写 | `mail_reward_ocr_guard` 单元测试 | 离线 PASS |
| OCR 超时（>8000ms） | `mail_reward_ocr_timeout`，零写 | 同上 | 离线 PASS |
| OCR 空结果（无内容） | `mail_reward_unknown`，零点击、无 `mail:claim` 审计 | Core task 真实实现（EMPTY fixture） | 离线 PASS |
| OCR 部分识别（如“龙门”） | `mail_reward_unknown`，零点击 | Core task 真实 OCR（`mail_reward_partial.png`） | 离线 PASS |
| OCR 未知奖励（“礼物”） | `mail_reward_unknown`，零点击 | Core task 真实 OCR（`mail_reward_unknown.png`） | 离线 PASS |
| 歧义奖励（“自选奖励”） | `mail_reward_ambiguous`，零点击 | Core task 真实 OCR（`mail_reward_ambiguous.png`） | 离线 PASS |
| 源石 / 合成玉 / 加急许可 | `mail_reward_redline`，零点击、无 `mail:claim` 审计 | Core task 真实 OCR（3 个 redline PNG） | 离线 PASS |
| 删除按钮 / 忽略按钮 | `mail_reward_unsafe_action`，零点击 | Core task 真实 OCR（`unsafe_delete/ignore.png`） | 离线 PASS |
| 普通安全奖励（“龙门币 2000”） | 人类授权后允许一次 claim click；未授权 Ask 零点击 | Core task 真实 OCR + Policy Ask/grant | 离线 PASS |
| 普通活动安全奖励（“活动奖励 信用点 500”） | 人类授权后允许一次 claim click，不因活动属性被跳过 | Core task 真实 OCR + Policy Ask/grant | 离线 PASS |
| 人类未授权 | 零领奖点击、无 `mail:claim` allowed 审计 | Core task + Policy Ask | 离线 PASS |
| OCR 成功但资源红线触发 | 零写（即使有人类 grant） | Core task + Policy grant 绕过检查 | 离线 PASS |
| 旧合成夹具生产 fallback | 已移除；`ctx.ocr=None` 不再自动走合成夹具允许写入 | task 代码路径 + Core 测试 | 离线 PASS |
| 真机普通/活动邮件 | — | — | **未执行**（无 ADB/MuMu） |

## 4. Recruit（P1）

跨层测试：`crates/maa-ipc/tests/recruit_slice.rs`（7 tests，真实 vendor resource + 真实 OCR + Core RPC/task + RecordingSurface/Policy）；`crates/maa-replay/tests/recruit_matrix.rs`（1 test，真实 `run_recruit_start` Unknown replay）；`crates/maa-task` 单元测试 `recruit_timer_guard_without_ocr_fails_closed_with_zero_write`；`crates/maa-core` Policy 单测 `recruit_ai_start_requires_daemon_verified_nine_hour_proof`。

| 场景 | 期望 | 验证层 | 结果 |
| --- | --- | --- | --- |
| 已确认 9h（`09`/`00`） | 进入人类授权流程；授权后正常点击；未授权 Ask 零点击 | Core task 真实 OCR + Policy | 离线 PASS |
| 9h 状态无法确认（timer ROI 空白） | `recruit_time_unverified`，零点击、无 `recruit:start` 审计、grant 不消耗 | Core task 真实 OCR | 离线 PASS |
| OCR 失败 / OCR 缺失 | `recruit_time_ocr_failed`（timer 直调）或 task 入口失败；零设备写 | `maa-task` 单元测试真实 `recruit_verify_nine_hour_timer` + ocr=None；Core task 无 OCR 零点击 | 离线 PASS |
| 非 9h 状态（`08`/`30`） | `recruit_time_not_nine_hours`，零点击、无 `recruit:start` 审计 | Core task 真实 OCR | 离线 PASS |
| AI 无 `recruit_time_verified` proof | Policy `recruit_nine_hour_unverified`，拒绝 | `maa-core` Policy 单测 | 离线 PASS |
| `RecruitInspect` 无 timer 证据 | 只读正常完成（仅 `FromRecruitTagsPage`/`RecruitTags`），零点击 | Core task 真实 OCR（`recruit_inspect_remains_available_without_timer_evidence`） | 离线 PASS |
| 已授权成功/停止 Unknown | 既有正向单槽位、蓝勾单次、Unknown stop 测试在含 9h timer 夹具下通过 | Core RPC/task | 离线 PASS |
| 真机 9 小时样本 | — | — | **未执行**；vendor ROI 来自上游 CN 资源，离线 fixture 为合成 09/00/08/30 图像，真实游戏字体/布局待自然样本验证 |

## 5. 工程门禁与环境边界

- 已执行：`cargo fmt --all --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test --workspace --locked --no-fail-fast`、`xtask schemas --check`、`xtask hash-manifest --check`、`xtask validate-resource --json`、`xtask ocr-eval`、`xtask ocr-golden`、`xtask replay --trace testdata/fault_runs/startup_fail_trace.json --lint-only`、`xtask startup-coverage --check`、`xtask m2-coverage --check`、`cargo test -p maa-mcp`、`cargo test -p maa-replay`、`cargo test -p maa-desktop-core`、`apps/desktop/src-tauri cargo build`；CI 结果见最终交付报告。
- 未执行/不适用：Node 测试（仓库无 `package.json`/Node 测试套件）；coverage（仓库未配置 `cargo-llvm-cov`/`tarpaulin` 覆盖率门禁，覆盖扫描使用 `startup-coverage --check` 与 `m2-coverage --check`）；Linux CI 与 Windows CI 为 GitHub Actions 任务，本地仅执行等价离线门禁并随后检查远端 CI 结果。
- 真机约束：本轮无 ADB/MuMu 游戏实例，未安装驱动、未修改系统配置、未伪造设备/截图/trace、未创建真实消耗 grant、未执行购买/RecruitStart/MailClaim/FightStart；所有真机验证项保持待执行。

## 6. Policy 最终防御加固（fix/daily-mvp-policy-hardening，起始 32a14fb，仅离线）

- 设计：见 [`../adr/ADR-010-policy-hardening.md`](../adr/ADR-010-policy-hardening.md)。
- 新增跨层测试：`crates/maa-core/src/policy_hardening_tests.rs`（18 tests），真实经过 `RecordingSurface::execute_input` → `PolicyRequest` → `PolicyStore` 预留/提交/回滚 → `DeviceWriteExecutor` + `MockController`；每个负向用例同时断言 Policy reason code 与真实 `controller.clicks()` 零增量，不直接伪造 `PolicyRequest`；任务→Core 正向链路另由既有 `crates/maa-ipc/tests/{mall_slice,fight_safety_closure}.rs` 覆盖。
- 适配测试：`crates/maa-ipc/tests/ai_consuming_grant.rs`、`crates/maa-core/src/policy.rs` 单测中同 run 第二次 `phase=start` 改为拒绝语义，`phase=prepare` 保持允许。
- 状态：**离线跨层 PASS；真机未执行**。

### 6.1 Mall（同一购买 run 最多一个 Accepted/Unknown）

| 场景 | 测试名 | 期望与真实写入断言 | 结果 |
| --- | --- | --- | --- |
| 同 run 同 `command_id` 重复 | `mall_same_run_same_command_replay_is_idempotent_and_has_zero_extra_device_write` | 幂等，无额外点击、无额外扣账 | 离线 PASS |
| 同 run 换 `command_id`/`task_id` | `mall_second_purchase_same_run_with_different_command_or_task_is_denied_zero_write` | 拒绝、`clicks()` 不增、每日账本不变 | 离线 PASS |
| AI run-scoped 第二次购买 | `mall_ai_run_scoped_second_purchase_is_denied_zero_write` | 同 run 第二次拒绝、零写入 | 离线 PASS |
| 同 run 并发不同 `command_id` | `mall_concurrent_different_commands_same_run_only_one_reservation_and_one_click` | 只有一个预留/一次真实点击，另一个拒绝 | 离线 PASS |
| 不同 run 并发（同 grant） | `mall_different_runs_same_grant_are_independent_and_concurrent_budget_never_exceeds_100` | 各自独立计费，日累计不超 100 | 离线 PASS |
| 零写入失败 rollback 重试 | `mall_rollback_only_allows_new_command_and_old_command_cannot_replay` | 旧 `command_id` 不可重放；仅新 `command_id` 经完整校验后可重试，真实点击恰好一次 | 离线 PASS |
| Unknown 后拒绝 | `mall_unknown_commits_conservatively_locks_run_and_rejects_second_command` | 保守入账并锁 run，第二命令零点击 | 离线 PASS |
| daemon 重启 | `mall_restart_preserves_reserved_pending_and_committed_spend` | `Reserved` pending 不视为可重试；`Committed` 不重复消费；累计金额保持 | 离线 PASS |
| `cost_units=0` | `mall_zero_cost_units_still_fails_closed_with_zero_write` | fail-closed、零点击、零账本、无 run 状态 | 离线 PASS |
| 真机购买 | — | — | **未执行** |

### 6.2 Fight（同一 grant_id + run_id 最多一次 Accepted/Unknown phase=start）

| 场景 | 测试名 | 期望与真实写入断言 | 结果 |
| --- | --- | --- | --- |
| prepare 与 start 边界 | `fight_prepare_is_free_and_does_not_consume_start_slot` | 多次 prepare 允许且 `used_count` 不增、不占槽；首次 start 成功点击 1 次 | 离线 PASS |
| 同 run 第二次 start 换 `command_id`/`task_id`/新 checkpoint | `fight_same_run_second_start_with_changed_command_or_task_is_denied_with_zero_click` | `fight_run_already_started`，真实点击零增量，`used_count` 不增 | 离线 PASS |
| Unknown 永久锁定 | `fight_unknown_start_permanently_locks_run_and_never_auto_retries` | `unknown_committed`、扣 1、后续零点击拒绝 | 离线 PASS |
| 零写入 rollback 重试 | `fight_rollback_requires_fresh_checkpoint_and_allows_new_command_retry` | 旧命令重放零点击；旧 checkpoint 拒绝 `fight_checkpoint_reused`（重录同 id 仍无效）；新 checkpoint + 新命令成功一次 | 离线 PASS |
| 不同 run / count=1 | `fight_different_runs_are_independent_and_count_one_blocks_second_run` | 第二 run 拒绝、零点击 | 离线 PASS |
| count=N 不同 run | `fight_multi_run_grant_charges_each_run_once_and_blocks_replay_separately` | 每 run 各扣 1，第三 run 预算耗尽，同 run 重放拒绝且零点击 | 离线 PASS |
| revoke/epoch/kill switch/人类 lease | `fight_revoke_epoch_change_kill_switch_and_human_active_lease_deny_with_zero_click` | 全部立即拒绝、零点击 | 离线 PASS |
| daemon 重启 | `fight_restart_preserves_reserved_committed_and_unknown_start_locks` | 重启后 `Reserved`/`Committed`/`UnknownCommitted` 均不允许再次 start、零点击 | 离线 PASS |
| `policy.json` 损坏 | `corrupt_persisted_policy_state_fails_closed_for_mall_and_fight_reservations` | Mall `mall_state_untrusted` / Fight `fight_state_untrusted`，无 ticket、零写入 | 离线 PASS |
| 真机 start/多局/Unknown | — | — | **未执行** |

### 6.3 真机与审计边界

- 本轮**未执行真机**：未安装驱动、未修改系统配置、未伪造 ADB、未创建真实消耗 grant，未执行 Mall 购买、RecruitStart、MailClaim、FightStart。
- Recruit 真实游戏 9 小时 OCR 样本仍待验证；Daily Tasks 端到端仍待验证；上述所有离线跨层/Mock 测试不得写成真机通过。
- 待下一轮独立审计；审计通过前不合 main、不宣称正式稳定版。