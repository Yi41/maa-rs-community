# AGENTS.md — 给 AI 编码助手的仓库约定（maa-rs）

本仓库用 Rust 重写 MaaAssistantArknights 核心，首要设计目标之一是 **AI 可理解、可操控**。改代码前先读本文件与 `docs/architecture.md` §0.1。

## 黄金规则

1. **Schema 优先**：结构体字段改动必须落在 `maa-types`（`#[derive(Serialize, Deserialize, JsonSchema)]`），然后运行 `cargo run -p xtask -- schemas` 重新生成 `schemas/*.schema.json`；CI 用 `cargo xtask schemas --check` 卡差异。不要手改 `schemas/`。
2. **不静默降级**：M0 未支持的算法 / 动作 / 字段必须在 `NodeTrace.decision` 或 `MaaError` 中显式给出 `unsupported_*` / `invalid_params` 等 `reason_code`，禁止假装成功或悄悄忽略（见计划 §0.1-F）。
3. **诊断必须带定位**：`ValidationDiagnostic.json_path` 使用 `$.nodes["<name>"].<field>`、`$.nodes["<name>"].<field>[i]`、`$.ocr.files["..."]`、`$` 等约定（详见 `docs/schemas.md`），新诊断不要留 `None`。
4. **协议兼容**：`resource/` 任务 JSON、`next/sub/exceededNext/onErrorNext`、`@` 后缀回退、`#` 注释、`Stop`、`roi` 1280×720 基线坐标为兼容面，不要改名。
5. **错误码用 `MaaCode`**（`maa-types::error`），RPC 层自动映射为 JSON-RPC `-32000` + `data.maa_code / category / retriable / context / detail`。
6. **不扩大 M0 范围**：不要顺手把 `FeatureMatch`、HSV、`PaddleCharOCR`、roguelike 语义、`resource/onnx/*` 等塞进 M0；按里程碑走（M1 最小闭环 → M2 日常任务 → M3 长尾 → M4 产品化）。
7. **GUI 与 Core 解耦**：`apps/desktop` 是独立 workspace，只经 JSON-RPC 与 `maad` 通信；不要把 Core 逻辑写进 Tauri 后端，也不要让前端拿到 bearer token。

## 常用验证（在 `maa-rs/` 下，先 `export PATH="$HOME/.cargo/bin:$PATH"`）

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace                                  # 23 tests，约 1 分钟（OCR/资源/模板/IPC/desktop-core）
cargo run -p xtask -- schemas --check
cargo run -p xtask -- validate-resource --json          # 期望 errors=0、warnings=285（全部带 json_path）
cargo run -p xtask -- ocr-eval                          # 期望 OCR_EVAL ... rate=1.0000 -> PASS
```

- 依赖 `vendor/` 的测试（resource 官方快照回归、54 例模板 oracle、IPC 集成测试、OCR eval）在 `vendor/` 缺失时会打印 skip 或失败；`vendor/` 已 gitignore，准备方法见 `README.md`。
- 本机（Ubuntu 22.04）ORT 链接需要动态库方案：仓库**默认不带** `.cargo/config.toml`（`.cargo/` 已 gitignore），需先 `cp config/ort-linux-glibc235.toml .cargo/config.toml` 或手动导出 `ORT_LIB_LOCATION` / `ORT_PREFER_DYNAMIC_LINK=1` / `LD_LIBRARY_PATH`。**不要把 `.cargo/config.toml` 提交进仓库**（Windows/CI 必须走 `ort` 默认 `download-binaries` 静态链路）。
- 真实二进制生命周期回归：Linux `bash scripts/verify-m0-ipc.sh`；Windows `scripts\windows\verify-m0.ps1`（Win11 实测 PASS 2026-12-18；脚本用 `Invoke-Native`/`Run-ToFile` 兼容 PS5.1 的 stderr 行为，不要退回裸 `2>&1` + `Stop`）。
- **Windows 环境与坑**（详见 `docs/acceptance/windows-m0-checklist.md` §1）：需 LLVM（`LIBCLANG_PATH`）、OpenCV（`OPENCV_INCLUDE_PATHS`/`OPENCV_LINK_PATHS`/`OPENCV_LINK_LIBS=opencv_world510`）、`CARGO_BUILD_JOBS=4`（满并发会触发 `rustc 0xc0000005`）。vendor 必须用 `scripts\windows\bootstrap-vendor.ps1` 或带 `core.autocrlf=false`/`core.eol=lf` 拉取：`PaddleOCR\rec\keys.txt` 被 CRLF 检出会使 SHA-256 变为 `769e7f…` 而非 `resource.lock` 的 `b5f2bf…`，`maa-ipc` 测试失败。Windows 专属 `#[cfg(target_os = "windows")]` 分支的 clippy 在 Linux 上不会被检查，改这些分支时注意返回表达式不要多余 `return`。

## 代码地图（要找什么去哪）

| 需求 | 位置 |
| --- | --- |
| 任务节点字段 / NodeTrace / 事件 / 状态快照 / 配置 | `crates/maa-types/src/{task,trace,event,status,config}.rs` |
| JSON Schema 生成入口 | `crates/maa-schema/src/lib.rs` → `xtask schemas` |
| resource 校验/合并/模板索引/OCR 资产发现 | `crates/maa-resource/src/lib.rs`（`load_internal`、`load_ocr_assets`），`lock.rs` |
| 模板匹配（OpenCV `TM_CCOEFF_NORMED`） | `crates/maa-vision/src/template.rs` |
| PP-OCRv6 det+rec+CTC、归一化、离线评估 | `crates/maa-vision/src/{ocr.rs,ocr_eval.rs}` |
| 引擎主循环 / 分支决策 / reason_code | `crates/maa-task/src/lib.rs` |
| 状态机 / 事件与日志广播 / 环形缓冲 | `crates/maa-core/src/lib.rs` |
| JSON-RPC 方法实现 / WS / stdio | `crates/maa-ipc/src/server.rs`（`dispatch`、`serve_ws`、`serve_stdio`） |
| 发现文件 / `last_error.json` | `crates/maa-ipc/src/discovery.rs` |
| daemon 进程生命周期 / 退出码 | `crates/maa-daemon/src/main.rs` |
| 控制 CLI | `crates/maa-cli/src/main.rs` |
| 目标驱动 Agent 层（GoalSpec→状态投影→确定性规划→校验→审批→执行→核验；LLM 不进执行路径） | `crates/maa-agent/src/{goal,catalog,state,plan,validate,execute,verify}.rs`，测试 `tests/agent.rs`，ADR-007 |
| MCP 网关（可选，薄转发；权限在 daemon） | `crates/maa-mcp/src/{gateway,policy,server,agent_tools,audit}.rs`（`Backend` 在 `crates/maa-ipc/src/backend.rs`），测试 `tests/{mcp,agent_tools}.rs`，说明 `docs/mcp.md` |
| 离线回放 / 决策差分 / trace lint | `crates/maa-replay/src/lib.rs`，`xtask replay`；黄金样例 `crates/maa-replay/tests/{golden,award_matrix}.rs` |
| 诊断包 / 哈希清单 | `xtask/src/{diag_bundle,hash_manifest}.rs`；清单 `docs/release/hash-manifest.json` |
| M2 矩阵（事实来源） | `testdata/m2_matrix.json`，一致性测试在 `crates/maa-ipc/tests/observe_ux.rs` |
| 直写 / kill switch / AI 策略 | `crates/maa-core/src/control.rs`（`set_ai_policy`、`kill_switch`、`admit`），`input_tap/input_swipe` 在 `maa-core/src/lib.rs` |
| 桌面外壳的 daemon 客户端（discovery / WS Bearer / 重连） | `crates/maa-desktop-core/src/lib.rs`，测试 `tests/reconnect.rs` |
| 离线 fixture 生成 | `xtask/src/main.rs`、`tools/gen_template_fixtures.py` |
| Tauri 2 外壳 | `apps/desktop/`（`src-tauri/src/main.rs` 仅薄命令适配 + `src/` 静态前端） |
| CI / 验证脚本 | `.github/workflows/ci.yml`、`scripts/verify-m0-ipc.sh`、`scripts/windows/{verify-m0,run-daemon}.ps1` |

## 测试与 fixture 约定

- 模板匹配 oracle：`testdata/template_fixtures/manifest.json`（54 例：42 全图 + 6 阈值负例 + 6 ROI 缩放），由 `tools/gen_template_fixtures.py` 用 cv2 4.11.0 生成；改匹配实现后跑 `cargo test -p maa-vision`，必须满足分数差 ≤1e-3 且命中矩形完全一致。
- OCR golden：`testdata/ocr_golden.json`（95 行、12 图，来自 `ocr_subset.json` 前 12 张中过滤后的行）；模型版本/哈希来自 `resource.lock` 与 `resource/PaddleOCR/rec/version.txt`，不要手工修改 golden 去迎合实现。
- 负例：`crates/maa-resource/tests/negative.rs`（14 个场景）——新增诊断时顺手加负例并断言 `code + json_path`。
- NodeTrace 必须能通过 `schemas/trace-record.schema.json`（`crates/maa-task/tests/engine.rs::traces_validate_against_trace_record_schema` 用 `jsonschema` 实测）。
- IPC 集成测试在 `crates/maa-ipc/tests/ipc.rs`（分发、补发、WS 401/鉴权、daemon.shutdown）。

## M1 开工提示（M0 已于 2026-12-18 关闭；M1-A 不依赖 GUI 先行，门禁与任务拆分见 `docs/m1-kickoff.md`）

- `maa-core` 的 `connect/disconnect/screenshot/task.*/trace.query/frame.get/config.patch` 目前统一返回 `-32601` 并在 `rpc.discover.not_implemented` 中列出。
- `maa-controller` 目前只有 `MockController`；M1 需加 ADB 控制器（`spawn_blocking` 包装）。
- 视觉调用需在 M1 的 Core 中经 `spawn_blocking` 调度并遵守 `ocr.max_concurrency` / `vision.max_concurrency` 信号量；`Session::run(&mut self)` 需经 `Mutex<Session>`。
- M1 的 AI 硬标准（计划 §0.1-C）：外部 AI 仅通过一次 `trace.query`/`trace.last` 拿到 StartUp 的 NodeTrace JSON，不读源码/GUI 日志即可回答失败节点、分支原因、动作结果；冻结用例 `testdata/fault_runs/startup_fail_trace.json` + 记录 `docs/acceptance/m1-ai-trace-qa.md`。