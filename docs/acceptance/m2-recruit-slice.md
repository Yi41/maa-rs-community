# M2：公开招募最小垂直切片（B3 Recruit）

> 状态：**只读闭包扫描、离线实现、离线异常压测、回放验证、全量离线门禁与 Win11 真机公开招募单槽位单次验证 PASS**。日期 2026-12-22。本记录只包含脱敏统计与结论，不含任何凭据、截图或账号信息。
>
> **消耗记录**：招募许可 `47 → 46`（1 张，槽位进入倒计时）；源石、合成玉、加急许可及其他货币未消耗（人工核对无异常）；`recruit:start` grant 已 revoke，`grants=0`。

## 1. 范围与权限拆分

支持从已确认大厅自动只读导航到公开招募标签选择页（见下方补验），也支持人工/安全导航停在标签选择页；当前槽位为普通标签的单槽位单次招募；任务参数仅接受 `{}`：

| 任务 | 主 capability | 默认模式 | 授权与边界 |
| --- | --- | --- | --- |
| `RecruitInspect` | `recruit:inspect` | `AutoAllow` | 内置预算 64（每次抓帧只计 1 次，无双倍扣减/漏扣）；只读识别公开招募标签选择页页指纹、5 个标签并输出 `tags` / `hardRedlineTags` / `rareTags` / `manualReviewRequired` / `recommendedTags` / `slot`，零点击、不消耗许可 |
| `RecruitStart` | `recruit:start` | `Ask` | 仅 `human` / `gui` / `cli` 显式授权，AI / automation 自授返回 `human_approval_required`；所有招募点击均走 `recruit:start`；单次运行最多完成 1 个槽位，不循环、不重试、不自动刷新 |

- 上游通用 `Recruit` 仍为 `unsupported` / `task:consuming`；`Mission -> Award` 映射未改；JSON-RPC/schema 既有必选字段、OCR/视觉栈、LICENSE/NOTICE、CI 与其他分支均未改。
- 严格截断上游 `next`：`FromRecruitTagsPage` / `RecruitTags` 纯只读；`RecruitStart` 只允许当前 CN 标签选择页的 `RecruitConfirm` 蓝勾确认按钮（`RecruitConfirm.png` + `ClickSelf`，真机 1 次点击即开招）或兼容旧布局的 `StartRecruit`（OCR「开始招」+ `ClickSelf`）→ `RecruitConfirm`，确认后立即 `Completed` / `recruit_started`，不进入上游 `Recruit` 循环。
- 真机 UI 对齐修正：初版把上游总览页的 `RecruitFlag`（OCR「公开招募」）与标签页的 `FromRecruitTagsPage`（OCR「招募时限」）同时作为入口指纹，合成夹具可通过但真机标签页无「公开招募」标题；现改为仅以 `FromRecruitTagsPage` 作为标签选择页指纹，且标签页已直接显示蓝勾时优先走 `RecruitConfirm` 单次点击（旧布局回退路径与离线测试保留）。
- 硬红线纵深防御（即使存在 grant 也不可绕过，零点击 fail-closed）：
  - 标签硬红线：命中「高级资深干员 / 资深干员」（含 OCR 缩写「高级…」「资深…」的窄规范化）立即 `blocked_node` 停机交人工；稀有/高价值标签（`支援` / `削弱` / `快速复活` / `控场` / `爆发` / `召唤` / `元素` / `支援机械` / `新手`）同样按 `rare_tag_manual_review` 交人工，不自动开招。
  - 任何加急许可（`RecruitNow` / `RecruitNowConfirm`）、刷新确认弹窗（`RecruitRefreshConfirm`）、刷新耗尽（`RecruitNoRefresh`）、许可不足（`RecruitNoPermit`）、招募完成/跳过（`RecruitFinish` / `RecruitSkip`）、继续招募（`RecruitContinue`）、掉线/通用确认弹窗（`OfflineConfirm`）、未知弹窗/未知界面全部零点击 fail-closed。
  - Policy 红线标记 `expedite` / `urgency` / `sanity` / `medicine` / `stone` / `originium` / `orundum` / `mall` / `store` / `purchase` / `recruit` 等对 `recruit:start` 直接 `ERR_POLICY_DENY_HARD_REDLINE`，grant 不解锁也不消耗。
- 上游闭包扫描关键结论：
  - 核心执行节点：`FromRecruitTagsPage`（OCR「招募时限」）、`RecruitTags`（ROI `[375,360,480,120]`，上游 `ocrReplace` 两条正则）、`RecruitConfirm`（模板 `RecruitConfirm.png`）；`StartRecruit`（OCR「开始招」）仅作为兼容旧布局的可选前一步。`RecruitFlag`（OCR「公开招募」，总览页）不用于标签页入口判断。**M7 安全闭环起**增加 `RecruitTimerH`（vendor ROI `[410,195,85,60]`、期望精确 `09`）与 `RecruitTimerM`（vendor ROI `[575,195,85,60]`、期望精确 `00`）只读 OCR 证据门禁，证据不足/非 9h 零写；`RecruitInspect` 不需要 timer 证据。
  - 危险/终态观察节点：`RecruitNow`、`RecruitNowConfirm`、`RecruitRefreshConfirm`（`PopupConfirm.png`）、`RecruitFinish`、`RecruitSkip`、`RecruitNoPermit`、`RecruitNoRefresh`、`OfflineConfirm`、`RecruitContinue`；`RecruitRefresh` 是每个正常标签页都可见的蓝色「点击刷新标签」按钮，刻意不纳入 watch，避免正常页面误拦截。
  - 特殊字段/未执行节点：`RecruitTags.ocrReplace` 属冻结 OCR 引擎不支持的通用字段；本切片在 task 层对克隆任务做窄规范化（`高级… -> 高级资深干员`、`资深… -> 资深干员`）并以 30 个合法标签闭集严格校验（数量必须 5、不可重复、未知标签 fail-closed），trace 标注 `tagNormalization=task_level_narrow_upstream_ocrReplace` 与 `unsupportedFeaturePolicy=fail_closed`；`RecruitPermitCount`（`baseTask: NumberOcrReplace`）不支持且本切片不执行，许可数量 OCR 不在能力内（异常界面按未知界面 fail-closed）。**M7 更新**：`RecruitTimerH/M` 的 `isAscii`/`withoutDet` 仍属冻结 OCR 引擎不支持字段；task 层仅对克隆任务清掉这些优化字段、保留 vendor ROI 与 text 契约并设 `full_match=true`，不修改冻结 OCR 栈，要求严格单行 `09`/`00`，否则零写拒绝；真机 9h 样本仍未验证。
- 确认等待：旧布局点击 `StartRecruit` 后最多等待 10s（500ms 轮询、无状态变化不刷 trace），超时 `timeout` fail-closed 且零重试；点击途中 `task.stop` 沿用既有 stop barrier / Unknown 语义（`dispatch_status=unknown`、`in_flight_unknown` 递增、不重试、不合成点击）。

## 2. 离线实现与测试结果（全部 PASS）

实现涉及：`maa-types`（`recruit:inspect` / `recruit:start` policy 与 task 元数据、红线白名单）、`maa-core`（Policy 默认/人工授权/预算、`RecruitInspect` 单次计数、任务分派）、`maa-task`（Recruit 允许链、标签解析/推荐、危险 watch、确认等待超时、Unknown+cancel）、`maa-ipc`（`task.catalog` 与发现描述）、`maa-replay`（Recruit 路由与 recorded Unknown 回放）；测试夹具为 `testdata/recruit_*_roi.png` 7 个合成脱敏局部图（不含账号/UID）。

| 测试 | 覆盖 | 结果 |
| --- | --- | --- |
| `crates/maa-ipc/tests/recruit_slice.rs`（5 tests） | 目录/默认模式/参数校验/AI 自授拒绝/通用 Recruit 仍 unsupported/`Mission->Award`；`RecruitInspect` 单帧 `recruit:inspect` 预算恰好计数 1 次（`used_count=0`、`remaining=63`、零点击、无 `recruit:start`），稀有标签完成并输出 `manualReviewRequired=true`；未授权 `RecruitStart` 被 Ask 拒绝（`permission_or_policy`、零点击）；人工授予 `recruit:start` 后高资/资深与稀有标签仍 `blocked_node`、零点击、grant `used_count=0`；加急 `RecruitNow`、未知弹窗 `UnknownSurface`、刷新耗尽 `RecruitNoRefresh`、刷新确认 `RecruitRefreshConfirm` 全部 fail-closed 且脱敏诊断包无 token/像素泄漏；普通标签旧布局正向链 `StartRecruit` + `RecruitConfirm` 两次点击完成 `recruit_started`、grant `used_count=2`；真机同构蓝勾 `RecruitConfirm` 单次点击完成且 grant `used_count=1`；`StartRecruit` 点击 in-flight `task.stop` 产生 `action_unknown`（`dispatch_status=unknown`、`in_flight_unknown==1`、trace 逐行一致、脱敏通过） | 5 passed |
| `crates/maa-replay/tests/recruit_matrix.rs`（1 test） | `StartRecruit` 首次点击 Unknown：回放识别 `unknown_actions==1`、不合成任何点击（`clicks==0`）、trace diff identical、末条 `dispatch_status=unknown`、lint 无 error | 1 passed |
| `maa-core` Policy 单测（2 个 Recruit 用例） | `recruit:inspect=AutoAllow`、`recruit:start=Ask`、human-only 授权；expedite/urgency/sanity/medicine/stone/originium/orundum/mall/store/purchase/recruit 标记在 grant 下仍拒绝；通用 `Recruit` task_type 仍硬红线；`recruit:inspect` 连续 2 次 reserve/commit 为 `used=1/2`、`remaining=63/62`（单次计数） | 2 passed |
| `maa-task` 单测（2 个 Recruit 用例） | 30 标签闭集、高资/资深/缩写红线、稀有标签人工复核、未知/数量错误/重复标签 fail-closed；watch 列表不含正常 `RecruitRefresh` 按钮、包含加急与未知弹窗节点 | 2 passed |

**M7 安全闭环补充（离线，2026-12-24）**：`recruit_slice.rs` 扩至 7 tests（含 `recruit_inspect_remains_available_without_timer_evidence`、`recruit_start_requires_verified_nine_hour_timer_before_any_policy_or_device_write`，覆盖 9h 正向授权、空白/非 9h 零写、只读 Inspect 不受影响）；`maa-task` 新增 `recruit_timer_guard_without_ocr_fails_closed_with_zero_write`（真实 `recruit_verify_nine_hour_timer` + `ctx.ocr=None` 零写）；`maa-core` Policy 新增 `recruit_ai_start_requires_daemon_verified_nine_hour_proof`；`maa-replay recruit_matrix.rs` 1 test 通过。真机 9h 样本仍未验证，不得将离线 OCR 门禁写成真机通过。详见 [`daily-safety-closure.md`](daily-safety-closure.md)。

全量离线门禁：

```bash
cargo fmt --all -- --check                               # PASS
cargo clippy --workspace --all-targets -- -D warnings    # PASS
cargo test --workspace --locked --no-fail-fast           # PASS（全 workspace）
cargo run -p xtask -- schemas --check                    # PASS（schemas OK, 15 files）
```

## 3. 真机验证：公开招募单槽位单次（PASS）

环境：Win11 + MuMu 12，ADB `127.0.0.1:16384`，国服 1280×720；游戏初始在首页。隔离 daemon（`state-dir artifacts\windows-m2-recruit\state`，独立 `MAA_RS_DAEMON` discovery，`owner=cli`、`epoch=1`），使用当前 HEAD 重建后的 `maad` / `maa`。

| 步骤 | 实测结果 |
| --- | --- |
| 1. 自动安全导航 | 启动隔离 daemon（`--direct-input` 仅用于导航，每次 `input:tap` 使用 `budget.count=1` 单次 grant 并立即 `policy.revoke`、确认有效 grant=0），经首页「公开招募」→ 槽位 1；槽位 1 标签含「新手」，按稀有标签保守策略转人工复核，未开招；点击刷新按钮看到「是否消耗1次联络机会?」确认框后立即取消（零消耗），返回总览进入槽位 2；槽位 2 标签为 `重装干员 / 近战位 / 狙击干员 / 防护 / 费用回复`，无高资/资深/稀有标签，许可 `47` 充足，无加急/刷新/确认弹窗；导航阶段共 6 次单次 grant 点击，全部立刻 revoke，没有消耗招募许可。 |
| 2. 首次真机失败的 UI 对齐修正 | 初版 `897bbcf` 在真机标签选择页把总览页专属 `RecruitFlag`（「公开招募」）与 `FromRecruitTagsPage` 同时作为入口指纹，实际页面无「公开招募」标题，只读 `RecruitInspect` 即 fail-closed `blocked_node`（零点击）；据此去掉该错误指纹、将蓝勾 `RecruitConfirm` 作为真机标签页优先单次确认路径，保留旧布局 `StartRecruit` 回退；新增同构蓝勾单元测试后全量离线门禁 PASS，再重新启动隔离 daemon 验证。 |
| 3. 只读 `RecruitInspect`（`run-1797874992882-01`） | `status=completed`、`reason=recruit_inspected`、`steps=2`；trace 2 行：`FromRecruitTagsPage`（OCR 命中「招募时限」）→ `RecruitTags`（tags=`重装干员/近战位/狙击干员/防护/费用回复`，`hardRedlineTags=[]`、`rareTags=[]`、`manualReviewRequired=false`、`recommendedTags=[防护,费用回复,狙击干员]`、`slot=current`）；零点击、`dispatched_total=0`；`recruit:inspect` 审计 1 次 allowed（`used_count=0`、`remaining=63`）；`trace.jsonl` 与 `trace.query` 2 行逐行一致。 |
| 4. 未授权 `RecruitStart`（`run-1797875008011-02`） | 未创建任何 grant；结果 `status=failed`、`reason=action_failed`、`failed_node=RecruitConfirm`，failure 分类 `permission_or_policy`（`policy_approval_required`）；3 条 trace，无 action；`dispatched_total=0`、`rejected_total=1`、零点击、零许可消耗；审计 `recruit:start` ask（`policy_approval_required`）。随后 `core.connect` 恢复连接状态，未重试失败动作。 |
| 5. 显式授权 | `policy.grant`：`capability=recruit:start`、`subject=cli`（绑定当前实际租约主体）、`scope=session`、`budget={count:2,cooldown_ms:0}`、`authorized_by=cli`（`source=human_rpc`，`grant-1797875019766712500-11`）；确认仅 1 条有效 grant、`used_count=0`。 |
| 6. 授权单次 `RecruitStart`（`run-1797875026025-03`） | 仅运行 1 次、不重试：`status=completed`、`reason=recruit_started`、`steps=3`；trace 3 行：`FromRecruitTagsPage` → `RecruitTags` → `RecruitConfirm` matched（模板 `RecruitConfirm.png` score `0.9745` / threshold `0.8000`，`ClickSelf` `dispatch_status=accepted`）；仅 1 次 accepted 点击，无加急/刷新/碎石/商城/二次开始/未知节点；`in_flight_unknown=0`。随后立即 `policy.revoke`：`effective_immediately=true`、`revoked=true`，`policy.status` 有效 `grants=0`，grant `used_count=1/2`。 |
| 7. 一致性、脱敏与资源核对 | 三次运行 `trace.jsonl` 与 `trace.query` 按 `run_id` 逐行一致（2/3/3 行）；`diagnosis.export` 返回 `redacted=true`、`screenshot_pixels_included=false`、11 个文件、0 个 PNG，扫描无 discovery token / `write_key` / `Bearer ` 泄漏；开招后截图确认槽位 2 进入招募倒计时 `00:59:52`，许可数 `47 → 46`，源石/合成玉/加急许可未发生任何点击或变化；通用 `Recruit` 的 `task.append` 仍显式拒绝 `unsupported_capability`（队列无残留）。 |
| 8. 收尾与清理 | `control.kill_switch` → `kill_switch=true`，`daemon.shutdown` → `ok=true`；`maad` 残留进程 0、`daemon*.json` 残留 0，持久化 `policy.json` 中 `grants=0`。 |

### 真机未触发的分支（离线与回放已覆盖）

- 高资/资深/稀有标签 grant 下阻断、加急 `RecruitNow`/`RecruitNowConfirm`、刷新耗尽/刷新确认/未知弹窗 fail-closed：真机槽位 2 为普通标签且界面干净，未触发，仍由第 2 节离线压测覆盖。
- `StartRecruit` 旧布局点击 in-flight `task.stop` 产生 Unknown 与 `maa-replay` 回放：真机走 `RecruitConfirm` 单次点击未触发，仍由第 2 节离线与回放覆盖。
- 上游通用 `Recruit`（多槽位循环、自动选标签、计时调节、刷新策略、加急/停止招募）仍未实现；高资/资深/加急/刷新确认等硬红线继续保持 fail-closed，永不 `auto_allow`。
## 2026-12-22 大厅自动只读导航补验

- `RecruitInspect` 可从已确认大厅经 `RecruitDefault` 进入公开招募总览，再通过 `RecruitFlag` 与安全槽位文案 `开始招募干员`（`RecruitOverviewSlot`，从真机 `nav1.png` 测量 ROI）进入标签页；导航点击使用 `recruit:inspect`，不使用 `input:*`，不点击开始招募/刷新/加急/确认；目标页已在前台时零点击。
- 过渡保护：点击后 800ms 首次抓帧，若仍在过渡页则最多 10 次仅抓帧轮询（350ms/次），不重复点击旧页面；总导航点击最多 3 次；未知界面、低置信度、危险弹窗零点击 fail-closed。真实 CN 大厅 `Recruit.png` 模板匹配分数约 `0.7728`（vendor 模板右上角为黑色块），仅对 `RecruitDefault` 使用 0.75 专用阈值，其余入口/大厅锚点仍为 0.80；离线低置信度入口测试零点击。
- Win11 真机（MuMu 127.0.0.1:16384 / 1280×720）从大厅单独运行 `RecruitInspect`：`run-1797957236831-01`，`completed / recruit_inspected`，4 条 trace：`RecruitDefault`、`RecruitOverviewSlot` 两次导航点击、`FromRecruitTagsPage`、`RecruitTags`；2 次导航点击、零招募开始/确认点击，Policy 审计仅 `recruit:inspect`；截图 `artifacts/windows-m2-a-verify/after-recruit-final.png`。

## 2026-12-23 真机复验：自然槽位含“新手”稀有标签 fail-closed（未刷新、未消耗许可）

环境：Win11 + MuMu 12 `127.0.0.1:16384`，1280×720，隔离 daemon/state；未签发 `recruit:start` grant，未刷新标签，未加急。

- `RecruitInspect`（`run-1797960214149-01`，`d-recruit-inspect`）：从大厅自动只读导航 `completed / recruit_inspected`，4 条 trace（`RecruitDefault`、`RecruitOverviewSlot`、`FromRecruitTagsPage`、`RecruitTags`），2 次导航点击，许可 `53`，零招募点击。现场槽位 1 标签为 `医疗干员 / 术师干员 / 近战位 / 远程位 / 新手`；返回总览人工查看槽位 1、2 均可用、3/4 未解锁，槽位 2 为 `狙击干员 / 术师干员 / 远程位 / 新手 / 输出`（`d-recruit-overview.png`、`d-recruit-slot2.png`）；两个可用槽位均含稀有标签“新手”。
- 再次 `RecruitInspect`（`run-1797960409814-01`，`d-recruit-inspect-2`）：`completed / recruit_inspected`，4 条 trace，许可仍 `53`，进入槽位 1 标签页（`d-recruit-slot1-tags.png`）。
- `RecruitStart` 未授权/无 grant（`run-1797960426758-01`，`d-recruit-rare-failclosed`）：`failed / blocked_node`，`failed_node=RecruitTags`，3 条 trace：`FromRecruitTagsPage` matched → `RecruitTags` 解析 `tags=["近战位","医疗干员","术师干员","新手","远程位"] rareTags=["新手"] manualReviewRequired=true` → `blocked_node: rare_tag_manual_review: ["新手"] present; zero action dispatched`；`accepted=0`、零点击、`grants=0`、许可 `53 → 53` 不变。
- 结论：本轮自然状态下两个可用槽位均含“新手”（按切片规则属稀有标签，必须人工复核），为遵守不刷新/不加急与不消耗限制，**未执行新的授权 `RecruitStart`**；高资/资深/稀有标签 fail-closed 已获真机正例。普通标签单槽位单次 `RecruitStart` 保持 2026-12-22 真机 PASS（`run-1797875026025-03`，许可 `47→46`），待自然出现无稀有标签槽位时可再复验。源石 `1192`、合成玉 `31490`、加急许可 `1`、信用点 `69` 均未变。
