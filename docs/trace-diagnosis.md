# Trace 诊断（只读骨架）

> 状态：源码与离线测试骨架，**待 Win11 编译验证**。只读取已有记录，不连接设备、不重试、不生成识别规则、不修改资源或坐标。

```bash
# 从 daemon 读取（分页调用现有 trace.query）
maa-agent diagnose --run-id <run_id>

# 离线：trace.query 结果（.json），或 trace.jsonl（同目录有 run.json 时一并读取）
maa-agent diagnose --trace <path>

# 另外生成回归样例候选
maa-agent diagnose --trace <path> --sample-out <目录>
```

## 输出（`maa-rs/trace-diagnosis/1`）

| 字段 | 含义 |
| --- | --- |
| `conclusion` | `completed` / `failed` / `stopped` / `unknown`。摘要写着完成，但缺行、有失败行或有下发结果不明的动作时，结论是 `unknown` |
| `last_successful` / `first_failed` | 首个失败之前最后成功的节点，以及首个失败节点。普通的候选未匹配不算失败 |
| `root_cause` | 失败行的原因码、ROI、分数、阈值、OCR 文本；`category` 取自 daemon 的 `failure`，没有就留空 |
| `eliminated` | 失败那一帧上被淘汰的候选 |
| `actions` | 每个设备动作：`verified`（后续帧匹配到预期节点）、`failed`、`unknown`。`verified` 不代表服务器已接受 |
| `suggested_recovery` | 优先使用 daemon 的建议；动作结果不明时，只建议重新截图核对，不建议重放 |
| `missing_evidence` | 缺少摘要、缺行、序号断开、坏行、失败帧缺失、动作未核验等 |

## 回归样例候选

- 文件名 `<run_id>.candidate.json`，状态固定为 `candidate_needs_human_review`。`run_summary` / `traces` 保持 `trace.query` 的结构，可以用 `xtask replay --trace <文件> --lint-only` 检查。
- 不含截图。复现识别决策仍需要人工审查过的帧。
- 脱敏：token、密码、`write_key`、`lease_id`、绝对路径、7 位以上连续数字。**OCR 文本中的玩家昵称无法自动识别，入库前必须人工检查。**
- 不覆盖已有文件；路径中含 `testdata` 时默认拒绝，人工确认后加 `--confirm-testdata`。
