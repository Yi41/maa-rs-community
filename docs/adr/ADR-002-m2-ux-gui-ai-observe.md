# ADR-002：M2-UX 轮 GUI 控制台与 AI 只读观测

- 状态：**采纳（已在 Win11 真机验证）**；基线 `00cc7d0`。原成文时的验证状态说明已过期，现状见 [`../STATUS.md`](../STATUS.md)
- 范围：仍只支持 StartUp / Award；不扩新任务，不加 gRPC / C ABI / 动态插件 / 多设备调度 / 自动更新。
- 非官方社区重写，AGPL-3.0，不冒充官方 MAA。

## 1. 决策

| # | 议题 | 结论 | 理由 |
| --- | --- | --- | --- |
| 1 | 只读 AI 无法主动抓帧（`core.screenshot` 属 WRITES） | **采纳方案 a**：新增 `observe.screenshot`（只读、无需租约） | 诊断需要“现在屏幕是什么”；方案 b（仅靠运行器自动抓帧）在空闲/停止后无法补证据 |
| 2 | `observe.screenshot` 的边界 | 只在 `connected` 且无运行时允许；不点击/滑动/改队列/连接；**失败不改 core 状态**；全局 2 s 限流；返回 `retry_after_ms` | 防止只读客户端把 core 推入 `error`，或用高频抓帧干扰运行；运行中抓帧会与任务争用设备 |
| 3 | `core.screenshot` 是否降级为只读 | **不降级**，仍为写，AI allowlist 不变 | 它失败会置 `state=error`（既有语义与测试依赖），属于有副作用操作 |
| 4 | `trace.query` 分页 | 新增可选 `tail`；分页元数据放进已有自由对象 `query`（`matched_total/returned/has_more/next_since_seq`） | **不改 `maa-types` 结构 → 不需重新生成 schema**；旧客户端忽略新字段；旧参数语义不变 |
| 5 | run 列表 | 新增只读 `trace.runs`，返回已有的 `RunSummary[]` | 复用现有 schema，AI 可先选 run 再查询，GUI 可做 run 筛选 |
| 6 | 内部码给人看 | **只在 GUI 做映射**（`LABELS` 等），不改 RPC 返回 | 保持 NodeTrace / TraceQueryResult 的机器字段与 schema 兼容；GUI 每个标签的 `title` 保留原码，可复制原始 JSON |
| 7 | 重开 GUI 与租约 | 同 owner 再次 `control.acquire`（不带 `expected_epoch`）= **接回**，不停任务；轮换/跨 owner 接管需二次点击 | 复用 `control.rs` 既有语义（同 owner 返回当前租约），不改后端 |
| 8 | ADB 断开恢复 | **保留手动恢复**，GUI 明确提示“不会自动重连，恢复后点连接” | 自动重连需要写权限并可能与运行/他人租约竞争；受控自动重连列为后置 |

## 2. 后置 / 不做（本轮明确 TODO，不以空壳代码凑数）

| 模块 | 本轮状态 | 原因 / 下一步最小切片 |
| --- | --- | --- |
| E 离线确定性回放与差分 | **TODO（仅设计）** | 需要能编译跑 `maa-task` 的环境验证确定性。最小切片：`xtask replay --trace runs/<id>/trace.jsonl --frames frames/<id>/ --resource <root>`，用 `MockController`（只读帧序列，`click/swipe` 记录但不下发）重放，逐条比较 `decision.{outcome,reason_code,next,candidates[].matched}`，输出差分 JSON；StartUp/Award 黄金样例放 `testdata/replay/`。 |
| F 持久化与恢复 | **TODO** | `command_id` 幂等缓存和 `event_seq` 目前只在内存。daemon 重启后**明确降级**：新 daemon 的 `started_at/pid` 变化即视为新会话，客户端按 `core.status.seq` 重新起点（桌面端 `stream_worker` 已如此）。下一步：`state_dir/session.json` 记录 `{started_at, last_event_seq}`；脱敏诊断包 `xtask diag-bundle`（trace.jsonl + run.json + 日志 ring + schema 版本 + resource.lock 摘要，不含 token/write_key/原图）。 |
| G 可复现构建 | **部分**：新增 `scripts/windows/build-desktop.ps1`（防旧 exe） | ORT 1.31.0 / DirectML 规避已有 `ort-directml-guard.ps1`；`.gitattributes`（`*.txt -text` 保护 `keys.txt`、`*.ps1 eol=crlf`）与依赖哈希清单留待有 git 仓库的维护者落地，避免在未知 checkout 状态下改 EOL。 |
| H M2 静态语义矩阵 | **沿用** `xtask m2_coverage` 与 `docs/acceptance/m2-coverage.md` | 本轮未扩展；Award 异常矩阵（无奖励/重复/弹窗/停止/断线）需 Mock 夹具，随 E 一起做。 |
| I 合规 | **TODO** | NOTICE 与第三方依赖/资源来源清单需 `cargo about`/`cargo deny` 输出；本轮无工具链，未生成，避免手写出错。 |
| J 安全补测 | **部分**：`crates/maa-ipc/tests/observe_ux.rs` | 已覆盖只读观测权限、限流、失败不改状态、未连接拒绝、discover 自描述、run 过滤/分页；并发只读+单写者、GUI 重开接回的 IPC 级测试待补。 |

## 3. 协议与 schema 版本

- `PROTOCOL_VERSION` 仍为 1（只新增方法与可选参数，向后兼容）。
- `TraceQueryResult.schema_version` 仍为 1；新增内容均在 `query`（`Value`）内，`schemas/*.schema.json` **无需重新生成**（建议仍跑 `cargo xtask schemas --check` 确认零差异）。
- `rpc.discover.methods` 新增 `trace.runs`、`observe.screenshot`（`introduced: "M2-UX"`, `read_only: true`），`control.read_only_observe` 自描述限流与边界。

## 4. M1 / M2 门槛（不变）

- M1：StartUp 最小闭环 + AI 单次 `trace.query` 三问可答（`docs/acceptance/m1-ai-trace-qa.md`）。
- M2：Award 垂直切片 + 覆盖矩阵；本轮只提升可操作性与可诊断性，不改变门槛定义。
