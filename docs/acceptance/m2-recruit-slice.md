# M2：公开招募最小垂直切片（B3 Recruit）

> 状态：**只读闭包扫描、离线实现、离线异常压测、回放验证与全量离线门禁 PASS；真机验证待人工确认后执行（本轮未运行真机、未点击、未消耗招募许可）**。日期 2026-12-22。本记录只包含脱敏统计与结论，不含任何凭据、截图或账号信息。

## 1. 范围与权限拆分

仅支持人工已停在公开招募标签选择页、已对当前槽位选好普通标签的单槽位单次招募；任务参数仅接受 `{}`：

| 任务 | 主 capability | 默认模式 | 授权与边界 |
| --- | --- | --- | --- |
| `RecruitInspect` | `recruit:inspect` | `AutoAllow` | 内置预算 64（每次抓帧只计 1 次，无双倍扣减/漏扣）；只读识别公开招募页头、招募时限与 5 个标签，输出 `tags` / `hardRedlineTags` / `rareTags` / `manualReviewRequired` / `recommendedTags` / `slot`，零点击、不消耗许可 |
| `RecruitStart` | `recruit:start` | `Ask` | 仅 `human` / `gui` / `cli` 显式授权，AI / automation 自授返回 `human_approval_required`；所有招募点击均走 `recruit:start`；单次运行最多完成 1 个槽位（`StartRecruit` + `RecruitConfirm` 两次点击），不循环、不重试、不自动刷新 |

- 上游通用 `Recruit` 仍为 `unsupported` / `task:consuming`；`Mission -> Award` 映射未改；JSON-RPC/schema 既有必选字段、OCR/视觉栈、LICENSE/NOTICE、CI 与其他分支均未改。
- 严格截断上游 `next`：`RecruitFlag` / `FromRecruitTagsPage` / `RecruitTags` 纯只读；`RecruitStart` 仅允许 `StartRecruit`（OCR「开始招」+ `ClickSelf`）与 `RecruitConfirm`（`RecruitConfirm.png` + `ClickSelf`）；确认后立即 `Completed` / `recruit_started`，不进入上游 `Recruit` 循环。
- 硬红线纵深防御（即使存在 grant 也不可绕过，零点击 fail-closed）：
  - 标签硬红线：命中「高级资深干员 / 资深干员」（含 OCR 缩写「高级…」「资深…」的窄规范化）立即 `blocked_node` 停机交人工；稀有/高价值标签（`支援` / `削弱` / `快速复活` / `控场` / `爆发` / `召唤` / `元素` / `支援机械` / `新手`）同样按 `rare_tag_manual_review` 交人工，不自动开招。
  - 任何加急许可（`RecruitNow` / `RecruitNowConfirm`）、刷新确认弹窗（`RecruitRefreshConfirm`）、刷新耗尽（`RecruitNoRefresh`）、许可不足（`RecruitNoPermit`）、招募完成/跳过（`RecruitFinish` / `RecruitSkip`）、继续招募（`RecruitContinue`）、掉线/通用确认弹窗（`OfflineConfirm`）、未知弹窗/未知界面全部零点击 fail-closed。
  - Policy 红线标记 `expedite` / `urgency` / `sanity` / `medicine` / `stone` / `originium` / `orundum` / `mall` / `store` / `purchase` / `recruit` 等对 `recruit:start` 直接 `ERR_POLICY_DENY_HARD_REDLINE`，grant 不解锁也不消耗。
- 上游闭包扫描关键结论：
  - 核心执行节点：`RecruitFlag`（OCR「公开招募」，`Stop`）、`FromRecruitTagsPage`（OCR「招募时限」）、`RecruitTags`（ROI `[375,360,480,120]`，上游 `ocrReplace` 两条正则）、`StartRecruit`（OCR「开始招」）、`RecruitConfirm`（模板 `RecruitConfirm.png`）。
  - 危险/终态观察节点：`RecruitNow`、`RecruitNowConfirm`、`RecruitRefreshConfirm`（`PopupConfirm.png`）、`RecruitFinish`、`RecruitSkip`、`RecruitNoPermit`、`RecruitNoRefresh`、`OfflineConfirm`、`RecruitContinue`；`RecruitRefresh` 是每个正常标签页都可见的蓝色「点击刷新标签」按钮，刻意不纳入 watch，避免正常页面误拦截。
  - 特殊字段/未执行节点：`RecruitTags.ocrReplace` 属冻结 OCR 引擎不支持的通用字段；本切片在 task 层对克隆任务做窄规范化（`高级… -> 高级资深干员`、`资深… -> 资深干员`）并以 30 个合法标签闭集严格校验（数量必须 5、不可重复、未知标签 fail-closed），trace 标注 `tagNormalization=task_level_narrow_upstream_ocrReplace` 与 `unsupportedFeaturePolicy=fail_closed`；`RecruitTimerH/M` 依赖 `isAscii/withoutDet`、`RecruitPermitCount` 依赖 `baseTask: NumberOcrReplace`，均不支持且本切片不执行，计时/许可数量 OCR 不在能力内（异常界面按未知界面 fail-closed）。
- 确认等待：点击 `StartRecruit` 后最多等待 10s（500ms 轮询、无状态变化不刷 trace），超时 `timeout` fail-closed 且零重试；点击途中 `task.stop` 沿用既有 stop barrier / Unknown 语义（`dispatch_status=unknown`、`in_flight_unknown` 递增、不重试、不合成点击）。

## 2. 离线实现与测试结果（全部 PASS）

实现涉及：`maa-types`（`recruit:inspect` / `recruit:start` policy 与 task 元数据、红线白名单）、`maa-core`（Policy 默认/人工授权/预算、`RecruitInspect` 单次计数、任务分派）、`maa-task`（Recruit 允许链、标签解析/推荐、危险 watch、确认等待超时、Unknown+cancel）、`maa-ipc`（`task.catalog` 与发现描述）、`maa-replay`（Recruit 路由与 recorded Unknown 回放）；测试夹具为 `testdata/recruit_*_roi.png` 7 个合成脱敏局部图（不含账号/UID）。

| 测试 | 覆盖 | 结果 |
| --- | --- | --- |
| `crates/maa-ipc/tests/recruit_slice.rs`（4 tests） | 目录/默认模式/参数校验/AI 自授拒绝/通用 Recruit 仍 unsupported/`Mission->Award`；`RecruitInspect` 单帧 `recruit:inspect` 预算恰好计数 1 次（`used_count=0`、`remaining=63`、零点击、无 `recruit:start`），稀有标签完成并输出 `manualReviewRequired=true`；未授权 `RecruitStart` 被 Ask 拒绝（`permission_or_policy`、零点击）；人工授予 `recruit:start` 后高资/资深与稀有标签仍 `blocked_node`、零点击、grant `used_count=0`；加急 `RecruitNow`、未知弹窗 `UnknownSurface`、刷新耗尽 `RecruitNoRefresh`、刷新确认 `RecruitRefreshConfirm` 全部 fail-closed 且脱敏诊断包无 token/像素泄漏；普通标签单槽位正向链 `StartRecruit` + `RecruitConfirm` 两次点击完成 `recruit_started`、grant `used_count=2`；`StartRecruit` 点击 in-flight `task.stop` 产生 `action_unknown`（`dispatch_status=unknown`、`in_flight_unknown==1`、trace 逐行一致、脱敏通过） | 4 passed |
| `crates/maa-replay/tests/recruit_matrix.rs`（1 test） | `StartRecruit` 首次点击 Unknown：回放识别 `unknown_actions==1`、不合成任何点击（`clicks==0`）、trace diff identical、末条 `dispatch_status=unknown`、lint 无 error | 1 passed |
| `maa-core` Policy 单测（2 个 Recruit 用例） | `recruit:inspect=AutoAllow`、`recruit:start=Ask`、human-only 授权；expedite/urgency/sanity/medicine/stone/originium/orundum/mall/store/purchase/recruit 标记在 grant 下仍拒绝；通用 `Recruit` task_type 仍硬红线；`recruit:inspect` 连续 2 次 reserve/commit 为 `used=1/2`、`remaining=63/62`（单次计数） | 2 passed |
| `maa-task` 单测（2 个 Recruit 用例） | 30 标签闭集、高资/资深/缩写红线、稀有标签人工复核、未知/数量错误/重复标签 fail-closed；watch 列表不含正常 `RecruitRefresh` 按钮、包含加急与未知弹窗节点 | 2 passed |

全量离线门禁：

```bash
cargo fmt --all -- --check                               # PASS
cargo clippy --workspace --all-targets -- -D warnings    # PASS
cargo test --workspace --locked --no-fail-fast           # PASS（全 workspace）
cargo run -p xtask -- schemas --check                    # PASS（schemas OK, 15 files）
```

## 3. 真机验证最小安全步骤（待人工确认，本轮未执行）

1. 人工确认 MuMu 12 在线（`127.0.0.1:16384`，1280×720），游戏已进入「公开招募」标签选择页；当前槽位已选好普通标签（**无**「高级资深干员 / 资深干员」及稀有高价值标签）、许可充足、无加急/刷新/确认弹窗；先用只读 `observe.screenshot` 预检标签与界面，异常立即熔断。
2. 以当前 HEAD 构建 `maad` / `maa`，使用独立隔离 state-dir 与 `MAA_RS_DAEMON` discovery；确认无残留 `maad` / `daemon*.json`；启动 isolation daemon，`core.connect`、`control.acquire` 确认 `owner=cli`；`policy.status` 确认 `recruit:inspect=auto_allow`、`recruit:start=ask`、`grants=0`；`task.catalog` 确认 `RecruitInspect` / `RecruitStart` 均 implemented 且空参数 schema，通用 `Recruit` 仍 `unsupported` / `task:consuming`。
3. 运行 1 次只读 `RecruitInspect`（`params={}`）：必须 `Completed` / `recruit_inspected`，trace 为 `RecruitFlag` → `FromRecruitTagsPage` → `RecruitTags`，`manualReviewRequired=false`、`hardRedlineTags=[]`、`rareTags=[]`，`dispatched_total=0`、零点击、`recruit:inspect` 审计 1 次 allowed（`used_count=0`、`remaining=63`），`trace.jsonl` 与 `trace.query` 逐行一致；若出现红线/稀有标签/未知界面，立即停止且不进入下一步。
4. 不授权直接运行 1 次 `RecruitStart`：必须被 Ask 拒绝（`permission_or_policy`、`StartRecruit` error trace、零点击、零许可消耗、无 `recruit:start` allowed 审计）。
5. 人工显式授权：`policy.grant` 绑定当前实际租约主体（`subject=cli`，非 `any`），`capability=recruit:start`、`scope=session`、`budget.count=2`（`StartRecruit`+`RecruitConfirm` 两次点击，最多 1 个槽位）、`cooldown_ms=0`；确认 `grants=1`、`used_count=0`。
6. 仅运行 1 次 `RecruitStart`（不重试）：必须 `Completed` / `recruit_started`，5 条 trace（`RecruitFlag` → `FromRecruitTagsPage` → `RecruitTags` → `StartRecruit` accepted → `RecruitConfirm` accepted），仅 2 次 accepted 点击，无加急/刷新/碎石/商城/未知节点；随后立即 `policy.revoke` 并确认 `policy.status` 中有效 `grants=0`、`used_count=2/2`。
7. 核对 `trace.jsonl` 与 `trace.query` 按 `run_id` 逐行一致，运行一次 `diagnosis.export` 确认 `redacted=true`、`screenshot_pixels_included=false`、无 token/write_key/像素泄漏；`control.kill_switch` + `daemon.shutdown` 关闭 daemon，确认无 `maad` 残留、无 `daemon*.json`；人工核对只消耗 1 次招募许可、源石/合成玉/加急许可/刷新次数未发生意外变动。任一步异常即停止、保存脱敏诊断包、禁止重试。