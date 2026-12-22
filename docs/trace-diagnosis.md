# Trace 诊断（只读）

> 状态：**已实现并通过离线测试、门禁、CI（[`51079866733`](https://github.com/Yi41/maa-rs-community/actions/runs/51079866733)）与 Win11 只读真机验证**。只读取已有记录，不连接设备、不重试、不生成识别规则、不修改资源或坐标。真机只读：失败 run `run-1797920831951-01` 归类 `mode=unknown_surface` / `root_cause.category=popup_or_unknown_surface`，与 `run-1797920995636-07` 对比 `common_steps=0`；完成 run `run-1797920875660-03` 结论 `completed`、与成功基线对比 `common_steps=2` 且无 divergence。脱敏回归已修复：`schema` 与中文斜杠提示保持原样，默认不写 `testdata`，`--sample-out` 的 `expected.schema` 保持完整。2026-12-22 新增只读/失败切片（大厅 `SanityInspect`、`AwardInspect` 弹窗 fail-closed、`InfrastInspect` 无通知、`MailInspect` 自然红点、未授权 `MailClaim` Ask 拒绝）的 trace 使用同一 `NodeTrace` 结构，诊断格式与字段不变；其中 Policy 拒绝类原因按现有规则归入 `policy_denied`。

```bash
# 从 daemon 读取（分页调用现有 trace.query）
maa-agent diagnose --run-id <run_id>

# 离线：trace.query 结果（.json），或 trace.jsonl（同目录有 run.json 时一并读取）
maa-agent diagnose --trace <path>

# 指定一次成功运行作对比（用 --run-id 时默认自动查找）
maa-agent diagnose --trace <path> --baseline <成功运行的 trace>

# 另外生成回归样例候选
maa-agent diagnose --trace <path> --sample-out <目录>
```

## 输出（`maa-rs/trace-diagnosis/1`）

| 字段 | 含义 |
| --- | --- |
| `conclusion` | `completed` / `failed` / `stopped` / `unknown`。摘要写着完成，但缺行、有失败行或有下发结果不明的动作时，结论是 `unknown`。**动作 accepted 但未视觉确认 → 动作标 `unknown` / `missing_evidence` 含 `action_unverified`，run 结论仍为 `completed`**（不把未视觉确认误报为已验证，也不把已完成的 run 误判为失败） |
| `last_successful` / `first_failed` | 首个失败之前最后成功的节点，以及首个失败节点。普通的候选未匹配不算失败 |
| `root_cause` | 失败行的原因码、ROI、分数、阈值、OCR 文本；`category` 取自 daemon 的 `failure`，没有就留空 |
| `failure_class` | 失败分类 `mode`，以及判断用到的证据字段，见下节 |
| `comparison` | 与成功运行的对比，见下节 |
| `eliminated` | 失败那一帧上被淘汰的候选 |
| `actions` | 每个设备动作：`verified`（后续帧匹配到预期节点）、`failed`、`unknown`。`verified` 不代表服务器已接受 |
| `suggested_recovery` | 优先使用 daemon 的建议；动作结果不明时，只建议重新截图核对，不建议重放；即使 run 结论为 `completed`，只要 `missing_evidence` 含 `action_unverified`，也不会输出 “No recovery needed”，而是提示用只读 `observe.screenshot` 或下一轮 `Inspect` 核实 |
| `missing_evidence` | 缺少摘要、缺行、序号断开、坏行、失败帧缺失、动作未核验（`action_unverified`）等 |
| `mask_text` / 脱敏 | 自由文本中 token、密码、`write_key`（含 `ai_write_key` / `MAA_RS_AI_WRITE_KEY` 等带 `_` 前缀关键字）、`access_token`、`lease_id` 均脱敏为 `***`；绝对路径覆盖盘符 `C:\...`、UNC `\\server\share`、`/home/`、`/Users/`、`/c/Users/`、`/Volumes/`、`/run/media/`、`/data/user/`、`file://`，支持带空格路径与 `path=C:\...` / `截图C:\...` / `saved:/home/...` 前缀贴连，统一替换为 `<path>`；不影响 `60/201`、`60/201/9`、日期、`1-7`、`ATION1-7` 等文本，也不误伤 `maa-rs/...` schema 与 `人工处理公告/更新/登录界面` 等中文斜杠提示。路径停在用户目录时，会多遮后面最多两个词，避免漏出带空格的用户名。`sanitize` 对每个字段值只做一次密钥/路径/长数字脱敏，生成标识字段（含 `schema`）原样保留 |

## 失败分类

按证据归类，帮助决定先查什么，**不是根因证明**。从上到下，先命中先用：

| `mode` | 依据 |
| --- | --- |
| `policy_denied` | 原因或错误文本含 Policy、租约、epoch 或 kill switch 的拒绝码 |
| `action_unknown` | 动作可能已下发，结果不明 |
| `state_machine` | 超时、达到重试上限、没有匹配到后继节点 |
| `recognition` | OCR 或模板读不出、分数不足、结果含糊 |
| `unknown_surface` | 弹窗或不认识的界面 |
| `resource` | 资源节点缺失或结构不符 |
| `device_io` | 连接、截图或下发报错；**不能证明设备已断线** |
| `other` | 以上都不符合 |

Policy 拒绝和结果不明的动作在摘要里也属于 `device` 类错误，所以不能只看错误类别。

## 与成功运行对比

- 默认取同一任务类型中，在本次之前最近一次完成的运行；没有则取之后最近的一次。
- 只比较匹配或失败的节点。普通的未匹配候选和连续重复不计，因为轮询次数每次都不同。
- `first_divergence` 给出首个不同步骤的双方节点、`seq`、分数，以及候选差异（最多 20 项）。
- `status` 为 `no_baseline` 或 `baseline_unusable` 时没有对比结果。基准运行证据不全时不会使用。
- 对比只提供线索，**不改变 `conclusion`**。

## 仍按未知处理的情况

摘要写着完成，但出现以下任一情况时，结论为 `unknown`：摘要同时带有错误、实际行数与 `trace_count` 不符、动作类型无法识别、`failure` 或摘要损坏。

## 回归样例候选

- 文件名 `<run_id>.candidate.json`，状态固定为 `candidate_needs_human_review`。`run_summary` / `traces` 保持 `trace.query` 的结构，可以用 `xtask replay --trace <文件> --lint-only` 检查。
- 不含截图。复现识别决策仍需要人工审查过的帧。
- 脱敏：token、密码、`write_key`（允许 `_` 前缀，如 `ai_write_key` / `MAA_RS_AI_WRITE_KEY`）、`access_token`、`lease_id`、绝对路径（盘符、UNC、`/home/`、`/Users/`、`file://`，支持带空格与 `path=` / `截图` / `saved:` 贴连前缀）、7 位以上连续数字。`60/201`、`1-7`、`ATION1-7` 等游戏文本保持不变。顶层 `schema`（`maa-rs/regression-candidate/1`）与 `expected.schema`（`maa-rs/trace-diagnosis/1`）原样保留；已用 `--sample-out` 与单元测试核对。**OCR 文本中的玩家昵称无法自动识别，入库前必须人工检查。**
- 默认不写 `testdata`；路径中含 `testdata` 或 `fixtures` 时默认拒绝，人工确认后加 `--confirm-testdata`；不覆盖已有文件。
