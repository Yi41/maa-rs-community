# M0 验收报告（工程骨架与离线底座）

- 报告日期：2026-12-18（M0 关闭日；初版 2026-12-17）；里程碑：M0。
- 助手环境：云主机 Linux Ubuntu 22.04.5（glibc 2.35，2 核，Rust 1.100.1，`rust-version = 1.92`）；`opencv` crate `=0.102.0` 链接系统 OpenCV 4.5.4；`ort = 2.0.0-rc.15` 动态链接 ONNX Runtime 1.31.1（Ubuntu 22.04 静态库绕过方案，见计划 §0.1-E；仓库不携带 `.cargo/config.toml`，模板在 `config/ort-linux-glibc235.toml`）；`cv2` oracle 4.11.0。
- 用户环境：Win11 实机（Rust MSVC ≥ 1.92、VS Build Tools、LLVM `C:\Program Files\LLVM\bin`、OpenCV `C:\opencv\build` + `opencv_world510`、`CARGO_BUILD_JOBS=4`，详见 `docs/acceptance/windows-m0-checklist.md` §1.1）。协作方式：助手在云端改代码出补丁，用户在 Win11 执行并回传日志/截图。
- **总体结论：M0 已关闭（2026-12-18）。** 计划 §6 M0 六条验收全部为**关闭**：第 1 条（Linux 云主机实测 + Win11 两轮实机自动验证）、第 2–5 条（Linux 实测）、第 6 条（Win11 实机 GUI：4 步状态栏/断连/自动重连/重开附加 + 4 张截图与日志回传）。
- 状态用词严格限定三种：**关闭** / **未关闭** / **待我侧 Win11 验证**（不使用“部分通过”）。

## 逐条对照（计划 §6 M0）

| # | 验收项 | 状态 | 证据 / 复现 |
| --- | --- | --- | --- |
| 1a | Linux：`cargo build/test --workspace`；clippy 零警告；fmt 无差异；`maa-cabi` 不参与默认构建 | **关闭** | 云主机实测：`cargo build --workspace` OK；`cargo test --workspace` 23 个测试全绿（desktop-core 5、ipc 3、resource 7、task 6、vision 2）；`cargo clippy --workspace --all-targets -- -D warnings` 退出 0；`cargo fmt --all -- --check` 退出 0。`maa-cabi` crate 尚未创建（M1 起作为可选 feature），不存在默认构建问题。 |
| 1b | Windows：`cargo build/test --workspace`、clippy、fmt 在 Windows 通过（含 `ort` 默认 `download-binaries` 静态链接链路） | **关闭**（用户 Win11 两轮实测） | ① 初轮（2026-12-18）：用户 Win11 执行 `scripts\windows\verify-m0.ps1` → `PASS / EXIT=0`，暴露并修复 3 个 Windows 专属问题（见下节）。② 云端同步新包覆盖后复跑：`verify-m0.ps1` → **PASS**；`lifecycle-summary.json` `result=PASS`、11 项 checks 全过（run1 pid 56328 / run2 pid 61068；与 GUI 那轮 daemon pid 不同属正常）。通过项：fmt、clippy、build、workspace test、`maa-desktop-core` 5 tests、schemas、validate-resource（`errors=0 / warnings=285 / nodes=4076 / templates=2918 / PP-OCRv6_small / digests_checked=true`）、ocr-eval（Windows 上 ONNX Runtime 真实执行）、`maa-desktop.exe` 产出、daemon 生命周期 11 项；`rustc 1.100.1`。`ort-sys` 默认 `download-binaries` 静态链接链路在 Windows 实测可用。`.github/workflows/ci.yml` 截至 M0 关闭时**尚未在 GitHub Actions 运行**（历史状态；当前三个 job 已实际通过，见 [`../STATUS.md`](../STATUS.md)）；Windows 结论来自本机 Win11 实测，不是 CI。 |
| 2 | `xtask schemas --check`；`resource.validate` 0 error 含统计；≥10 负例带 JSON path | **关闭** | `cargo run -p xtask -- schemas --check` → `schemas OK (9 files)`。`xtask validate-resource --json`：CN 快照 `bf524a20…`：`task_files=91, nodes=4076, templates=2918, match_template_nodes=2116, explicit_template_refs=1514, default_template_refs=903, dynamic_refs=1153, unresolved_refs=135, missing_default_templates=130, errors=0, warnings=285`，全部 285 条 warning 带 `json_path`；`ocr.digests_checked=true`，det `PP-OCRv6_small_det_infer` sha256 `decf4b48…`、rec `PP-OCRv6_small_rec_infer` sha256 `f9439bc4…`、keys sha256 `b5f2bfe2…`，与 `resource.lock` 一致。负例：`crates/maa-resource/tests/negative.rs` 覆盖 14 个场景，全部断言 `code + json_path`。Windows 侧同项通过（见 1b）。 |
| 3a | 模板匹配 ≥50 fixture，矩形与 cv2 4.11.0 完全一致，分数差 ≤1e-3，含完整结果字段 | **关闭** | `crates/maa-vision/tests/oracle_suite.rs`：`TEMPLATE_ORACLE fixtures=54 matched_true=48 matched_false=6 max_score_diff=0.000006 tolerance=0.001 -> PASS`（42 全图 + 6 阈值负例 + 6 个 ROI 缩放例；resource 真实模板 16 个；生成器 `tools/gen_template_fixtures.py`，seed 20261217，清单 `testdata/template_fixtures/manifest.json`）；另有 `tests/template.rs` 4 项断言通过。 |
| 3b | OCR：ort 加载 PP-OCRv6 det/rec，版本与 SHA-256 校验；MaaTestSet 子集 golden 完全匹配率 ≥98% | **关闭** | `cargo run -p xtask -- ocr-eval` → `OCR_EVAL total=95 matched=95 rate=1.0000 threshold=0.98 sha_errors=0 -> PASS`；`DET_SMOKE` boxes=14/16/15。模型版本/哈希按 §0.1-A 与 `resource.lock` 校验；子集规则固定（MaaTestSet commit `dfb2238c3882a396026d9963e0b5c6fcc6c858c4`，`ocr_subset.json` 前 12 张图中过滤后 95 行，固定归一化，见计划 §0.1-A 与 `testdata/ocr_golden.json`），报告 `testdata/ocr_eval_report.json`。Windows 侧 ocr-eval 亦通过（见 1b）。 |
| 4 | fixture 帧 + Mock 跑通 3 节点测试链，≥3 条 NodeTrace（命中+失败回退），通过 `trace-record.schema.json` | **关闭** | `crates/maa-task/tests/engine.rs` 6 测试：`three_node_chain_with_retry_and_clickself`（4 条 trace：Start 命中→Middle 未命中 `score_below_threshold`→Middle 重试命中→Finish Stop；点击 (618,312)、(115,110)）、`max_times_exceeded_follows_exceeded_next`、`max_times_without_exceeded_next_is_terminal_failure`、`unsupported_algorithm_is_reported_not_silently_ignored`（`FeatureMatch`→`unsupported_algorithm`）、`rois_are_scaled_from_the_1280x720_baseline`、`traces_validate_against_trace_record_schema`（jsonschema 0.26 校验 4 条正常 + 1 条 error trace，`TRACE_SCHEMA traces_checked=5 -> PASS`）。 |
| 5 | `maad --stdio` 与 `--ws` 响应 `system.ping` / `core.status` / `rpc.discover`；`maa status --json` 校验；错误 token 被拒；拒绝非回环绑定 | **关闭** | 离线测试 `crates/maa-ipc/tests/ipc.rs` 3 测试（dispatch/replay、WS 401 鉴权与事件流、status/log/event schema 校验）。Linux 实测：`maad` 写 `daemon.json`、`maa ping/status/status --json/resource info/resource resolve StartUp/task catalog/log query/rpc daemon.shutdown`、`maad --stdio` NDJSON；降级语义实测：重复启动退出码 3 + `last_error.json`、`--replace` 接管、过期 discovery 清理、未知 variant 退出码 2；`maad` 硬编码绑定 `127.0.0.1`。`scripts/verify-m0-ipc.sh` 用真实二进制在 Linux 实跑通过（discovery/status idle/ping/resource.info 4076·2918/resolve StartUp/错 token 拒/shutdown 清理 discovery/重启后 pid·ws_url·token 全变并重新连上/旧 token 被拒）。`crates/maa-desktop-core` 5 测试（mock WS：Bearer 校验、401 归类 Unauthorized、token 不进入 status 序列化、RPC 错误透出、daemon 重启后经新 discovery 自动重连）。Windows 侧 11 项生命周期断言通过（见 1b）。 |
| 6 | Tauri 2 应用在 Windows 启动，状态栏经真实 RPC 显示 daemon 版本与 resource 信息；附加外部 daemon；daemon 重启后自动重连（附截图） | **关闭**（用户 Win11 实机，2026-12-18） | 用户以方式 B 直接运行 `apps\desktop\src-tauri\target\debug\maa-desktop.exe`（本轮未走 `cargo tauri dev`；`tauri-cli 2.13.1` 已装、`WebView2 159.0.4402.55`）。四步实测：**A** 初始连接 pid=50220，状态栏 `已连接` / `daemon 0.1.0 (协议 v1) · pid 50220` / `resource CN · 4076 节点 / 2918 模板 · 285 警告 · OCR PP-OCRv6_smal…`（OCR 文案因窗口宽度截断，RPC `resource.info` 实际 `ocr.rec_version=PP-OCRv6_small_rec_infer`）；**B** 执行 `maa.exe rpc daemon.shutdown` 后约 2 s 显示 `daemon 未运行`，未崩溃；**C** 重启 daemon 后自动重连，pid 变为 63960（与 A 不同）、resource 信息恢复；**D** 关闭并重开 GUI 后直接附加，pid 保持 63960。截图 A/B/C/D 已由用户保存回传；终端 1 日志 `D:\maa-rs-m0\maa-rs\artifacts\windows-m0\terminal1-daemon.log`（重启段有 relaunch 标记）；未回传任何 `daemon-*.json`，无 token 泄露。代码：`apps/desktop/src-tauri` 为薄适配（`daemon_status` / `rpc_call_proxy`，逻辑在 `crates/maa-desktop-core`）+ 静态前端（2 s 轮询、四态文案）+ `icons/icon.ico`；客户端逻辑已由 `maa-desktop-core` 5 测试与 Win11 生命周期脚本覆盖。 |

## 本轮同步：Win11 实机反馈修复（2026-12-18）

| # | Win11 暴露的问题 | 云端同步内容 |
| --- | --- | --- |
| 1 | `crates\maa-ipc\src\discovery.rs:16` Windows 分支 `clippy::needless_return` 被 `-D warnings` 拦截 | 已把 Windows 分支末尾 `return std::env::temp_dir().join("maa-rs");` 改为返回表达式 `std::env::temp_dir().join("maa-rs")`（与用户本地修法一致）；`maa-desktop-core` 的 Windows 分支本来就是表达式形式，无需改动。云端为 Linux，仅验证了 Linux 目标下的 fmt/clippy/test，Windows 目标由下一轮 Win11 复跑确认。 |
| 2 | `verify-m0.ps1` 在 Windows PowerShell 5.1 下 `$ErrorActionPreference = "Stop"` + `2>&1` 把 cargo 写到 stderr 的正常进度（如 `Updating rsproxy-sparse index`）当成终止性 `NativeCommandError` | 重写脚本：新增 `Invoke-Native`（执行原生命令期间临时设 `Continue`，合并 stdout+stderr 文本，退出码为准）与 `Run-ToFile`（stdout 写 UTF-8 无 BOM 文件，stderr 只入日志）；所有 cargo / maa / xtask 调用改走这两个函数，不再用 `cmd /c` 拼接引号，也不再直接把 `2>&1` / `*>` 暴露在 `Stop` 上下文中。 |
| 3 | vendor 在 Windows 被 Git 按 CRLF 检出：`PaddleOCR\rec\keys.txt` SHA-256 变成 `769e7f…`（resource.lock 为 `b5f2bf…`），`maa-ipc` 集成测试失败 | `scripts\windows\bootstrap-vendor.ps1` 重写：clone 时带 `-c core.autocrlf=false -c core.eol=lf`，并在两个 vendor 仓库 checkout 前写入 `core.autocrlf=false` / `core.eol=lf`；checkout 后校验 keys.txt SHA-256 == `resource.lock` 的 `b5f2bf…`，若已是 CRLF 旧检出则按字节 `CRLF → LF` 原地规范化并复验（18708 行、74947 字节），仍不符则报错退出。文档补充手动命令与修复命令。`ci.yml` Windows job 也加了 keys.txt 哈希断言。 |
| 4 | Win11 环境变量（PATH / `LIBCLANG_PATH` / `OPENCV_*` / `CARGO_BUILD_JOBS`） | 写入 `docs/acceptance/windows-m0-checklist.md` §1.1（含 `setx` 示例）与 README Windows 环境小节；`verify-m0.ps1` 启动时打印这些变量便于日志核对。 |
| 5 | Windows 下 cargo 满并发 + read-after-link 触发 `rustc 0xc0000005`，降 `-j 4` 后 66 个 crate 全部编过 | 文档 §1.1 与 README 记录为 Windows 稳定性规避（`CARGO_BUILD_JOBS=4` 或 `cargo build -j 4`）；`ci.yml` Windows job 设置 `CARGO_BUILD_JOBS: "4"`；排障表补充该现象。 |
| 6 | 本地已验证项：fmt/clippy/build/test、desktop-core 5、schemas、validate-resource、ocr-eval、`maa-desktop.exe`、daemon 生命周期 11 项 | 已记入 1b 与本文档；随后新包覆盖复跑 PASS，并完成第 6 条 GUI 实机验收；README/计划 §6 状态同步更新为 M0 关闭。 |

## M0 关闭结论与证据摘要（2026-12-18）

**M0 状态：关闭。** 六条验收逐条状态：第 1 条关闭（1a Linux 关闭；1b Windows 关闭，用户 Win11 两轮实测）、第 2 条关闭、第 3 条关闭（3a 模板、3b OCR）、第 4 条关闭、第 5 条关闭、第 6 条关闭（Win11 GUI 实机）。未关闭项：无。

第 6 条 GUI 验收证据摘要（用户 Win11 回传）：

- 执行方式：方式 B 直接运行 debug `maa-desktop.exe`（未走 `cargo tauri dev`）；`tauri-cli 2.13.1` 已安装、`WebView2 159.0.4402.55`、`rustc 1.100.1`。
- 四步 pid：A=50220 → C=63960（自动重连后变化）→ D=63960（关闭并重开 GUI 后保持，证明附加到外部 daemon）。
- 截图：A/B/C/D 已按约定保存（本报告不内嵌图片，文件在用户 Win11 侧）。
- 文案：状态栏文案符合预期；OCR 行因窗口宽度在 UI 截断为 `PP-OCRv6_smal`，经 RPC `resource.info` 确认实际 `ocr.rec_version=PP-OCRv6_small_rec_infer`（属显示截断，非数据错误）。
- B 步骤：`maa.exe rpc daemon.shutdown` 后 GUI 显示 `daemon 未运行`，进程未崩溃。
- 终端 1 日志：`D:\maa-rs-m0\maa-rs\artifacts\windows-m0\terminal1-daemon.log`，重启段含 relaunch 标记。
- 新包复跑自动验证：`verify-m0.ps1` → PASS；`lifecycle-summary.json` `result=PASS`，11 项 checks 全过（run1 pid 56328 / run2 pid 61068；与 GUI 那轮 daemon pid 不是同一轮，属正常）。
- 安全：未回传任何 `daemon-*.json`，无 token 泄露。
- 遗留说明（不影响 M0 关闭）：`cargo tauri dev`（方式 A）本轮未实际执行，GUI 用编译产物方式 B 验证；`tauri-cli 2.13.1` 已安装，M1-B GUI 联调时可顺带覆盖方式 A。OCR 文案截断为 UI 布局问题，M1-B 前端用省略/tooltip 处理。
- Windows CI（截至 M0 关闭时）：`.github/workflows/ci.yml` 尚未在 GitHub Actions 运行（历史状态；后已实际通过，见 [`../STATUS.md`](../STATUS.md)）；本机 Win11 实测已通过（自动验证 + GUI），CI 的运行记录后来已补齐，不阻塞 M0。

协作方式（已确认）：助手在云端改代码、更新文档/脚本并交付新 zip/补丁；用户在 Win11 执行并回传日志/截图；助手不假设可直接访问用户本机。

## 额外发现与修正（沿用上轮）

- **ort 2.0.0-rc.15 `Session::run(&mut self)` 需要可变借用**：设计为每模型 `Mutex<Session>`（det/rec 独立锁），并发度由调用侧 `ocr.max_concurrency` 限流（计划 §0.1-E 已更新）。
- **ort 静态库与 glibc 2.35 不兼容**：`ort-sys` 默认下载的 Linux 静态库要求 glibc ≥ 2.38；Ubuntu 22.04 用 `vendor/onnxruntime/lib` 动态库绕过（`ORT_LIB_LOCATION` / `ORT_PREFER_DYNAMIC_LINK=1` / `LD_LIBRARY_PATH`）。Windows 上默认 `download-binaries` 静态链路已实测可用。
- **诊断 JSONPath 补齐**：`maa-resource` 全部诊断（含 285 条官方 warning）带 `json_path`；`TaskNodeError` 用 `serde_path_to_error` 给到字段级路径。
- **未做 / 留待后续**：`maa-cabi` 可选 feature（M1 起按需）；`task.append` 未暴露为 RPC（列在 `rpc.discover.not_implemented`）；`OcrEngine` 的 `det_version/rec_version` 字段未从 `version.txt` 填充（版本/哈希由 `maa-resource::OcrAssets` 与 `resource.info` 报告）；M1 的 ADB controller 与 StartUp 实机执行（按门禁可在不依赖 GUI 的范围内先行开发，尚未开始）。

## 复现命令清单

Linux 云主机（已实跑）：

```bash
cd maa-rs && export PATH="$HOME/.cargo/bin:$PATH"
# Ubuntu 22.04 需 ORT 动态链接；仓库默认不带 .cargo/config.toml
mkdir -p .cargo && cp config/ort-linux-glibc235.toml .cargo/config.toml
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace                 # 23 tests
cargo run -p xtask -- schemas --check
cargo run -p xtask -- validate-resource --json
cargo run -p xtask -- ocr-eval
bash scripts/verify-m0-ipc.sh          # 真实 maad/maa：discovery/token/ping/重连
# 重新生成 54 例模板 oracle（需要 cv2 4.11.0）
python3 tools/gen_template_fixtures.py --resource vendor/MaaAssistantArknights/resource --out testdata/template_fixtures
```

Win11（环境见 checklist §1.1；`verify-m0.ps1` 已实测 PASS；GUI 步骤待执行）：

```powershell
cd D:\maa-rs-m0\maa-rs
powershell -ExecutionPolicy Bypass -File scripts\windows\bootstrap-vendor.ps1   # LF 防护 + keys.txt 哈希校验
powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m0.ps1
# 自动部分通过后（第 3 节）：
powershell -ExecutionPolicy Bypass -File scripts\windows\run-daemon.ps1   # 终端 1
cd apps\desktop; cargo tauri dev                                          # 终端 2（方式 A）
# 或方式 B: apps\desktop\src-tauri\target\debug\maa-desktop.exe
```