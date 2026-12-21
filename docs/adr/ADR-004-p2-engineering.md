# ADR-004：P2 工程化（回放、持久化、可复现构建、M2 矩阵、合规、安全补测）

- 状态：**采纳（已编译并完成 Win11 真机验证）**。原成文时的验证状态说明已过期，现状见 [`../STATUS.md`](../STATUS.md)
- 非官方社区重写，AGPL-3.0。

## 1. 决策

| 模块 | 结论 | 不做 / 后置 |
| --- | --- | --- |
| E 回放 | 新增 crate `maa-replay`：`ReplayController`（只有帧序列，点击和滑动只记录，不存在设备句柄）、`replay`、`diff`（只比较决策投影：节点、attempt、帧、结果、原因码、next、候选命中、动作）、`lint`（不需要帧的结构检查）；新增 `xtask replay` | OCR 节点在 `ocr=None` 下回放会显式分叉，不猜测；真实 vendor 运行的黄金样例要等 Win11 录制后用 `xtask replay` 再固化 |
| E 帧顺序规则 | 按帧 ID 首次出现的顺序，合并相邻重复；帧用完报 `replay_frames_exhausted` | 不为没有记录的抓取"补帧" |
| F 持久化 | `session.json` 记录重启边界（上一会话的 `started_at/pid/last_event_seq/clean_shutdown`）；**明确降级**：租约、epoch 和 command_id 缓存不跨重启保留——旧凭证一律 `stale_or_missing_lease`，所以重试**不可能**重复执行；event_seq 从 0 重新开始，客户端按 `started_at` 判断能否续传 | 不引入数据库；不持久化幂等缓存（旧租约已失效，持久化没有意义还会增加攻击面） |
| F 诊断包 | `xtask diag-bundle`：输出目录加 `manifest.json`，run.json 和 trace.jsonl 再脱敏一遍，附 schema 摘要和 resource.lock；**不含任何截图像素和凭证文件**，拒绝路径穿越，不覆盖非空目录 | 不打 zip（不新增依赖）；日志需要先用 `maa rpc log.query` 导出再传 `--logs` |
| G 可复现 | `.gitattributes`、`hash-manifest`（文本先做 CRLF→LF 再哈希）、`release-check.ps1`、CI 追加步骤 | CI 和打包脚本当时尚未实际运行（现均已在 GitHub Actions / Win11 实际执行，见 [`../STATUS.md`](../STATUS.md)） |
| H 矩阵 | `testdata/m2_matrix.json` 是唯一的事实来源，测试要求它和 `task.append` 的实际行为一致；Award 的 Mock 异常矩阵在 `crates/maa-replay/tests/award_matrix.rs` | 不做 Fight / Recruit / Infrast / Mall 真机执行 |
| I 合规 | 补上 `LICENSE`（AGPL-3.0 官方原文）、`NOTICE`、`docs/compliance/THIRD_PARTY.md`（来源和风险；维护者已人工核对，不替代 `cargo about` 权威输出） | 不给出法律结论 |
| J 安全 | 多读单写并发、接管/释放/重开、重启降级、unknown 动作、trace.jsonl 一致性、旧 epoch | —— |

## 2. M1 / M2 门槛（不变）

- **M1**：StartUp 最小闭环 + AI 单次 `trace.query` 三问可答（已在 Win11 真机通过）。
- **M2**：Award 垂直切片在 Win11 真机通过；其余日常任务只做静态覆盖，保持 `Unsupported`，并显式拒绝。
- **本轮新增的门槛**：回放黄金样例（fixture）完全一致；矩阵测试通过；`hash-manifest --check` 通过。

## 3. 协议与 schema 版本

- `PROTOCOL_VERSION = 1`、`TraceQueryResult.schema_version = 1` 都不变；`schemas/*.schema.json` 没有修改。
- 新增的独立文档格式各自带 schema 标识：`maa-rs/replay-diff/1`、`maa-rs/trace-lint/1`、`maa-rs/diag-bundle/1`、`maa-rs/session/1`、`maa-rs/hash-manifest/1`、`maa-rs/m2-matrix/1`。
