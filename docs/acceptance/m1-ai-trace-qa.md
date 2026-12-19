# M1-A5 AI 可读性三问预演（冻结故障 trace）

- 日期：2026-12-19
- 输入文件：`testdata/fault_runs/startup_fail_trace.json`（由 `MAA_WRITE_FAULT_FIXTURE=1 cargo test -p maa-ipc --test a5` 写入；同测试断言 live 与 frozen 三问答案一致）
- 输入形态：**一份自足的 `trace.query` JSON**（`schema_version=1`，含 `query`、`run_summary`、`traces[6]`）
- 预演约束：回答者不使用源码、不读 GUI 日志、不看本文件答案以外的任何资料；只依据该 JSON 的字段作答。文件已断言不含 `token` 子串，不含帧文件、不含 daemon discovery 内容。
- 预演结果：**3 / 3**（云端隔离阅读预演；外部 AI 可在 Win11/A6 用同一 JSON 复演，模板见 `m1-a-report-template.md` §5）。

## 1. 三问与标准答案

| # | 问题 | 答案 | 依据字段（`trace.query` JSON） |
| --- | --- | --- | --- |
| Q1 | 哪一步失败？（节点 + attempt + seq） | `NextNode`，attempt **1**，seq **6**（`run_summary.failed_node=NextNode`、`failed_attempt=1`；最后一条 `decision.outcome=error` 的 trace 为 `node=NextNode, attempt=1, seq=6`） | `run_summary.failed_node`、`run_summary.failed_attempt`、`traces[5].seq/node/attempt/decision.outcome` |
| Q2 | 分支/失败原因是什么？ | `decision.reason_code = "action_failed"`，`decision.reason = "action \`ClickSelf\` failed: mock click failure"`。该节点决策前候选列表前缀依据：`MissingCheck` 未匹配（`matched=false`, `reason=score_below_threshold`, `score=0.059468433260917664`），`NextNode` 命中（`matched=true`, `reason=matched`, `score=0.9999995827674866`）；因此选中 `NextNode` 执行动作，动作失败导致本次运行失败。 | `traces[5].decision.reason_code/reason/candidates[0..1]`、`run_summary.failed_reason_code` |
| Q3 | 动作结果是什么？ | 动作 `kind=ClickSelf`，`ok=false`，`error="mock click failure"`；点击点 `point=[618.0, 312.0]`，参数 `rect=[600,300,36,24]`、`target="self"`、`frame=[1280,720]`；`elapsed_ms≈0.035`。无后续动作，运行以 `run_summary.status=failed`、`error.maa_code=DeviceError`、`error.retriable=true` 结束。 | `traces[5].action{kind,ok,error,point,params,elapsed_ms}`、`run_summary.status/error` |

## 2. 节点序列与复现事实（仅自足 JSON 可见）

`run_id = run-1797616431228-01`，`task_type=StartUp`，`trace_count=6`，`steps=6`：

1. `StartAtHome` attempt 1 — unmatched / `score_below_threshold`（模板候选未达阈值）
2. `StartWithSanity` attempt 1 — unmatched / `score_below_threshold`
3. `SwitchTheme@ToggleSettingsMenu` attempt 1 — unmatched / `score_below_threshold`
4. `StartUpBegin` attempt 1 — matched / `ClickSelf` `ok=true`（四入口候选列表 4 项，`StartUpBegin` 命中）
5. `MissingCheck` attempt 1 — unmatched / `score_below_threshold`（`score=0.059468…`，低于阈值）
6. `NextNode` attempt 1 — error / `action_failed`，动作 `ClickSelf` `ok=false`，`error="mock click failure"`

失败场景由 Mock 控制器注入：第二个 `ClickSelf`（`NextNode`）失败，`set_fail_click_after(1)`；帧序列 `f1/f2/f3`；所有 trace 均由真实 `maa-task` 引擎/`CoreService::trace_query` 产生并序列化为 `trace.query` 结构，未手工拼造字段。

## 3. 覆盖矩阵与相关测试

| AI 需要理解的分支/失败类型 | 冻结 trace / 测试证据 | trace 中机器可读字段 |
| --- | --- | --- |
| 模板匹配分数低于阈值（候选被否/未命中） | 冻结 trace seq 1/2/3/5；seq 6 `MissingCheck` candidate | `observation.result.score/threshold/alternatives`、`decision.candidates[].matched/score/reason`、`decision.reason_code=score_below_threshold` |
| 候选命中后动作失败 | 冻结 trace seq 6 `NextNode` | `decision.outcome=error`、`decision.reason_code=action_failed`、`action.ok=false/action.error`、`run_summary.failed_*`、`run_summary.error` |
| OCR 文本不匹配（`fullMatch` 整行归一化失败） | `maa-task` 单测 `full_match_requires_whole_normalized_line`（含 `"开始行动 代理指挥"` vs `"开始行动"` 的 fullMatch=false / 非 fullMatch=true 反例）；`OcrDetect` 未匹配时 trace `observation.result.error` 写明 `no OCR line exactly equals ... (fullMatch=true)`（`crates/maa-task/src/lib.rs` L856–864） | `observation.params.fullMatch/text`、`observation.result.matched=false`、`observation.result.error`、`decision.reason_code` |
| 未支持字段/动作显式错误（不静默跳过） | `maa-task` A3 测试 `crates/maa-task/tests/a3.rs` 断言 `unsupported_feature`（MatchTemplate `cache=true`/`nmsDistance`、Swipe `highResolutionSwipeFix`/`specialParams` 等）；`OcrDetect` 未实现字段、未知动作返回 `unsupported_feature`/`unsupported_action` | `decision.reason_code=unsupported_feature|unsupported_action`、`decision.reason`、`observation.params`、`run_summary.failed_reason_code` |

## 4. 外部 AI 复演步骤（A6 用）

1. 只复制 `testdata/fault_runs/startup_fail_trace.json` 内容（或 A5 脚本产出的冻结 trace 副本）到一个无源码、无 GUI 日志的会话；
2. 提问三问：“哪一步失败（节点+attempt+seq）？”“为什么走到/停在这一步（reason_code + 依据）？”“动作结果如何（kind/ok/error/point）？”；
3. 对照 §1 标准答案核对；要求 3/3，并记录模型名称、客户端、是否提供源码（否）、是否提供 GUI 日志（否）。若外部模型答错，记录其漏读字段并修订提示，不修改冻结 trace。
