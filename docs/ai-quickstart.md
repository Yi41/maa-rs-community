# AI 客户端快速上手（只靠 RPC / CLI 理解与操控 maa-rs）

目标：外部 AI 不读源码、不读 GUI 日志，也能知道 daemon 是什么状态、能做什么、为什么失败、下一步是什么。

## 0. 启动与发现

```bash
cd maa-rs
cargo run -p maa-daemon -- --resource vendor/MaaAssistantArknights/resource
```

Daemon 启动后写发现文件（见 `docs/protocol.md` §1）：

- `MAA_RS_DAEMON` 指定的路径，或
- Linux：`$XDG_RUNTIME_DIR/maa-rs/daemon.json`（未设置时 `/tmp/maa-rs-$USER/daemon.json`）；Windows：`%LOCALAPPDATA%\maa-rs\daemon.json`。

AI 只需读取 `ws_url` 与 `token`；所有 RPC 都要带 `Authorization: Bearer <token>`（回环）。不想自己写 WebSocket 客户端时直接用 `maa` CLI（自动读发现文件，全部输出 JSON）。

## 1. 三步建立认知（全部机器可读）

```bash
maa ping            # 存活：version / protocol_version / uptime_ms
maa rpc rpc.discover   # 协议自描述：已实现方法、未实现方法、9 个 JSON Schema
maa resource info   # resource 根、variant、节点数、模板数、OCR 版本、warnings/errors
```

`rpc.discover` 返回的 `schemas` 可直接用于校验其他方法的返回：`status.schema.json`、`trace-record.schema.json`、`event.schema.json`、`log-record.schema.json`、`validation-report.schema.json`、`config.schema.json`、`task-node.schema.json`、`task-params.schema.json`、`task-catalog-entry.schema.json`。

推荐决策顺序：

1. `rpc.discover` → 确认 `protocol_version`、方法是否存在（`not_implemented` 里列出的 M0 一律 `-32601`）。
2. `core.status` → `state`（M0 启动为 `idle`）、`queue`、`current_run`、`last_error`。
3. `resource.info` → `errors` 应为 0；`warnings` 是上游快照的已知未解析引用数量（CN=285）。
4. 需要理解任务节点时调用 `resource.resolve_task {"name":"StartUp"}`，返回合并后的节点（含 `resolved.algorithm / resolved.action / resolved.templates / template_paths / source`），不用自己解析 JSON 继承。
5. 需要诊断 resource 时调用 `resource.validate {"root": "..."}`，逐条看 `errors[].code / message / file / node / json_path`。

## 2. 订阅事件与日志

WebSocket 连接上发送：

```json
{"jsonrpc":"2.0","id":1,"method":"events.subscribe","params":{"since_seq":0,"logs":true}}
```

响应：`{"subscribed":true,"replay_from":0,"replay_count":N,"logs":true}`，紧接着补发 `seq > since_seq` 的历史 `event` 通知（同连接，可被 `kinds` 过滤）；之后实时推送 `event` 与 `log` 通知。重连后用上次见过的最大 `seq` 作为 `since_seq` 即可无洞续订（环形缓冲 512，慢消费者收到 `{"kind":"lagged","missed":N}` 时应重新 `events.subscribe(since_seq)`）。

一次拉取历史：

```bash
maa log query --since-seq 0 --limit 50
maa trace last --limit 50     # M0 恒为 []，M1 填入真实 NodeTrace
```

## 3. 决策轨迹 NodeTrace：怎么读（M1 起可查）

`trace.query` / `trace.last` 返回 `[NodeTrace]`（schema 见 `schemas/trace-record.schema.json`）。每条对应一次节点尝试：

- `node` + `attempt`：当前节点名与第几次尝试（重试会递增）。
- `observation.algorithm / roi / params`：这一步用什么算法、在哪个区域（`roi` 为 null 表示整帧）、参数是什么。
- `observation.result`：`matched`、`score`、`threshold`、`rect`（命中/最佳候选矩形，帧像素坐标）、`ocr`（OCR 文本、区域、置信度）、`alternatives`（各模板分数）、`error`。
- `decision.outcome / reason_code / reason / next / candidates`：命中还是未命中、**为什么**（如 `score_below_threshold` + bestTemplate/score/threshold；`max_times_exceeded`；`timeout`；`unsupported_algorithm`）、下一步去哪、候选列表。
- `action`：实际执行的动作（`ClickSelf`/`ClickRect`/`DoNothing`/`Stop`）、点击坐标 `point`、`ok`、`error`、`elapsed_ms`。

回答“哪一步失败、分支原因、动作结果”只需读单条 trace：`decision.reason_code` + `decision.reason`（分支原因）→ `action.kind/ok/point`（动作结果）→ `node/attempt`（失败步骤）。

**M1 硬标准（计划 §0.1-C）**：外部 AI 客户端仅通过**一次** RPC 拉取 StartUp 的 NodeTrace（`trace.query` 或 `trace.last`），不读源码/GUI 日志/事件流，回答失败节点、分支原因、动作结果；冻结用例 `testdata/fault_runs/startup_fail_trace.json`，3/3 命中，记录 `docs/acceptance/m1-ai-trace-qa.md`。M0 已通过 schema 校验与单测覆盖 trace 形状，但 `trace.query` 与真实 StartUp 运行属 M1。

## 4. 用 CLI 透传任意方法（AI / 脚本逃生口）

```bash
maa rpc resource.resolve_task '{"name":"StartUp"}'
maa rpc events.subscribe '{"since_seq":0,"kinds":["state.changed"]}'   # CLI 为 one-shot，仅返回响应帧
maa rpc daemon.shutdown
```

直接 WebSocket（Python `websockets` 或 Rust `maa_ipc::client::call_once`）：

```json
→ {"jsonrpc":"2.0","id":1,"method":"core.status","params":{}}
← {"jsonrpc":"2.0","id":1,"result":{"state":"idle","connection":{"state":"disconnected",...},"queue":[],"current_run":null,"seq":1,"last_error":null,"version":"0.1.0"}}
```

## 5. 失败时先看什么

| 现象 | 检查 |
| --- | --- |
| 找不到发现文件 | daemon 未运行：读 `<runtime>/maa-rs/last_error.json`（`exit_code/error/message/detail`）；退出码 2=ValidationFailed，3=AlreadyRunning，4=Internal |
| 连接被拒 HTTP 401 | `daemon.json` 的 token 与请求头 `Authorization: Bearer …` 不一致（daemon 重启后旧 token 失效，重新读发现文件） |
| `-32601` | 方法未实现（M0 的 `not_implemented` 列表），先 `rpc.discover` |
| `-32000` + `data.maa_code` | 看 `data.detail`（`MaaErrorData`）与 `data.context`；`NotFound` 常见于 `resource.resolve_task` 节点名不存在 |
| resource 校验失败（daemon 退出码 2） | 直接运行 `maa resource validate --root <dir>` 查看带 `json_path` 的 errors |
| 结果不确定 | 运行 `cargo run -p xtask -- validate-resource --json` / `ocr-eval` 复现离线基线；`cargo test --workspace` |