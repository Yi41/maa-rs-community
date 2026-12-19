# maa-rs — MaaAssistantArknights 的 Rust 重写（M0 工程骨架）

以 Rust 重写 MAA 的核心（协议兼容 + 新 Rust API），配套新的 Tauri 2 桌面客户端，并面向 **AI 可理解 / 可操控** 设计：强类型 + JSON Schema、结构化 `NodeTrace`、本地 JSON-RPC 控制接口（`maad`）。

> 完整计划、架构与分阶段验收见 [`docs/architecture.md`](docs/architecture.md)（v0.3，含 6 项确认 §0.1 A–F）。

> **非官方社区重写**：本项目与 MaaAssistantArknights 官方无隶属关系，不是官方发行版。许可证 AGPL-3.0-only（[`LICENSE`](LICENSE)、[`NOTICE`](NOTICE)、第三方清单 [`docs/compliance/THIRD_PARTY.md`](docs/compliance/THIRD_PARTY.md)）。与原版的优势和边界见 [`docs/comparison.md`](docs/comparison.md)：**短期功能覆盖远少于原版**（只有 StartUp 和 Award），仍依赖 OpenCV 和 ONNX Runtime，真机只在 Win11 上验证过。

### 授权模型速览

| 客户端 | 默认 | 写操作 |
| --- | --- | --- |
| 任意持有 bearer token 的本地客户端 | **只读**（状态、trace、日志、`observe.screenshot`） | 需要 `control.acquire` 拿租约（写密钥在 `daemon.write.json` 中，只给 GUI 和 CLI） |
| AI（`owner=ai`） | 只读 | 需要单独的 `MAA_RS_AI_WRITE_KEY`；只能用 allowlist 里的方法；**不能接管人类** |
| 直写（tap / swipe） | **关闭** | daemon 带 `--direct-input` 且 MCP 网关带 `--direct-write`；GUI 和 CLI 会醒目提示；kill switch 一键关闭 |

MCP 网关见 [`docs/mcp.md`](docs/mcp.md)。诊断示例：`maa rpc trace.query '{"limit":1,"tail":true}'` 返回的 `diagnostic` 字段能直接回答"在哪失败（`first_failed_node`）、为什么（`reason_code` + `candidates`）、动作是否生效（`last_device_action.verification`）"。离线回放用 `cargo run -p xtask -- replay --trace <state>/runs/<run>/trace.jsonl`，脱敏诊断包用 `cargo run -p xtask -- diag-bundle --state-dir <state> --out <dir>`，构建锁定见 [`docs/release/reproducible-build.md`](docs/release/reproducible-build.md)。
> M0 验收证据见 [`docs/acceptance/m0-report.md`](docs/acceptance/m0-report.md)；Windows 实机步骤见 [`docs/acceptance/windows-m0-checklist.md`](docs/acceptance/windows-m0-checklist.md)。

## 当前状态（严格三态）

**M0：已关闭（2026-12-18）。** 计划 §6 M0 六条验收全部为**关闭**：第 1 条（Linux 云主机实测；Windows 由用户 Win11 两轮实测 `scripts\windows\verify-m0.ps1` PASS，新包覆写复跑 PASS，`lifecycle-summary.json` 11 项全过）、第 2–5 条（Linux 实测）、第 6 条（Win11 实机 GUI 验收：A pid=50220 → C pid=63960 自动重连变化 → D pid=63960 重开 GUI 保持附加；B 显示 `daemon 未运行` 未崩溃；4 张截图与终端 1 日志回传；方式 B 运行 debug `maa-desktop.exe`，`tauri-cli 2.13.1`、WebView2 159.0.4402.55、rustc 1.100.1；OCR 文案 UI 截断经 RPC 确认 `PP-OCRv6_small_rec_infer`；未回传 `daemon-*.json`）。Windows CI `.github/workflows/ci.yml` 仍是 definition only（未在 GitHub Actions 运行），Windows 结论来自本机实机。证据见 [`docs/acceptance/m0-report.md`](docs/acceptance/m0-report.md) 与 [`docs/acceptance/windows-m0-checklist.md`](docs/acceptance/windows-m0-checklist.md)。

**M1：待启动（M1-A 可立即开工）。** 分两段：M1-A 不依赖 GUI（StartUp 覆盖扫描 → ADB controller → Core/IPC 截图·识别·轨迹·帧·日志链路 → StartUp 引擎扩展 → 控制/降级 → `maa` CLI + AI trace 预演）；在 Win11 1280×720 模拟器 + 国服客户端上用 CLI/daemon 联调通过（连续 3 次 StartUp 成功、trace/帧/日志齐全、AI 3/3）后，才进入 M1-B GUI 联调与 Suite A/B 验收。门禁、任务拆分（M1-A0…A6）与本地新增依赖（ADB platform-tools、模拟器、客户端）见 [`docs/m1-kickoff.md`](docs/m1-kickoff.md)。

已实测的离线底座：resource/任务 JSON 加载校验（官方快照 0 error / 285 warning 全带 `json_path`）、模板匹配 54 例对照 cv2 oracle（分数差 ≤ 6e-6）、PP-OCRv6 离线评估 95/95 = 100%（门槛 98%）、最小 ProcessTask 引擎（`NodeTrace` 通过 JSON Schema 校验）、`maad`（stdio + 回环 WS + Bearer token）与 `maa` CLI、`maa-desktop-core` 5 测试、`scripts/verify-m0-ipc.sh` 与 `scripts/windows/verify-m0.ps1` 真实二进制生命周期/重连脚本。

## 目录结构

```
maa-rs/
├── Cargo.toml                 # workspace（不含 apps/desktop）
├── config/ort-linux-glibc235.toml  # Ubuntu 22.04 动态链接模板（不生效；需要时复制到 .cargo/，已 gitignore）
├── .github/workflows/ci.yml   # Linux / Windows / Tauri 编译 CI 定义（未执行，pending first run）
├── scripts/
│   ├── verify-m0-ipc.sh       # 真实 maad/maa 生命周期·token·重连脚本（Linux，已实跑）
│   └── windows/               # bootstrap-vendor.ps1、verify-m0.ps1（Win11 一键验证）、run-daemon.ps1
├── resource.lock              # 上游 resource / MaaTestSet / OCR 摘要锁定
├── crates/
│   ├── maa-types/             # 基础类型：Rect/Frame/TaskNode/NodeTrace/事件/状态/配置/错误
│   ├── maa-schema/            # JSON Schema（draft-07）生成与校验
│   ├── maa-resource/          # resource/ 加载、CN+variant 合并、模板索引、校验诊断（带 JSONPath）
│   ├── maa-vision/            # 模板匹配（OpenCV CCOEFF_NORMED）、PP-OCRv6（ort）、离线评估
│   ├── maa-controller/        # Controller trait + MockController（M1 加 ADB）
│   ├── maa-task/              # 最小 ProcessTask 引擎（MatchTemplate/OcrDetect/JustReturn + 4 动作）
│   ├── maa-core/              # CoreService：状态机、队列、事件/日志/轨迹环形缓冲、广播
│   ├── maa-ipc/               # JSON-RPC 2.0 分发、WS 服务端/客户端、stdio、发现文件
│   ├── maa-daemon/            # `maad` 二进制：校验→加载→绑定 127.0.0.1→发现文件→服务；退出码 2/3/4
│   └── maa-cli/               # `maa` 二进制：status/ping/rpc/resource/task/log/trace/config
├── xtask/                     # schemas / validate-resource / ocr-fixtures / ocr-eval / ocr-probe
├── schemas/                   # 9 个生成的 *.schema.json（与代码同步，`xtask schemas --check` 校验）
├── testdata/                  # 离线 fixture 与 golden（OCR、模板匹配 oracle、OCR 接触表）
├── tools/gen_template_fixtures.py  # 54 例模板 oracle 生成器（cv2 4.11.0）
├── apps/desktop/              # Tauri 2 外壳（独立 workspace，不参与主 workspace 构建；src-tauri 为薄适配，逻辑在 maa-desktop-core）
├── docs/                      # architecture / protocol / schemas / ai-quickstart / acceptance
└── vendor/                    # gitignored：上游 resource 快照、MaaTestSet、onnxruntime 动态库
```

## 环境与依赖

- Rust **1.92+**（workspace `rust-version = "1.92"`；Linux 本机实测 1.100.1，Windows 实测 MSVC 工具链）
- 系统库（Linux 开发机）：`libopencv-dev`（本机 4.5.4）、`libclang-dev`、`clang`
- 锁定版本：`opencv = "=0.102.0"`（`default-features = false, features = ["imgproc"]`）、`ort = "=2.0.0-rc.15"`（默认 features，内置 ONNX Runtime 1.31.0），详见计划 §0.1-E。

### Windows（Win11）环境（已实测通过，2026-12-18）

| 变量 | 值（用户 Win11 实测环境） |
| --- | --- |
| `PATH`（追加） | `C:\Users\Yi41\.cargo\bin`、`C:\Program Files\LLVM\bin`、`C:\opencv\build\x64\vc16\bin` |
| `LIBCLANG_PATH` | `C:\Program Files\LLVM\bin` |
| `OPENCV_INCLUDE_PATHS` | `C:\opencv\build\include`（按实际安装目录核对） |
| `OPENCV_LINK_PATHS` | `C:\opencv\build\x64\vc16\lib`（按实际安装目录核对） |
| `OPENCV_LINK_LIBS` | `opencv_world510` |
| `CARGO_BUILD_JOBS` | `4` |

- **构建稳定性规避（实测）**：Windows 下 cargo 满并发构建 + link 后立即读取产物会触发 `rustc 0xc0000005`（access violation）；设置 `CARGO_BUILD_JOBS=4`（或 `cargo build -j 4`）后 66 个 crate 全部编译通过。CI 的 Windows job 同样设置 `CARGO_BUILD_JOBS: "4"`。
- **PowerShell 5.1**：`scripts\windows\verify-m0.ps1` 已用 `Invoke-Native` / `Run-ToFile` 包装原生命令（执行期间临时 `$ErrorActionPreference = "Continue"`），cargo 写到 stderr 的进度不会再被当成终止性 `NativeCommandError`，只看退出码。
- 详细前置条件、`setx` 示例与排障见 [`docs/acceptance/windows-m0-checklist.md`](docs/acceptance/windows-m0-checklist.md) §1。

### vendor 目录准备（gitignored，需本地拉取）

**Windows 必须用 `scripts\windows\bootstrap-vendor.ps1`（或按清单 §1.2 手动带 `core.autocrlf=false` / `core.eol=lf`）**：Git for Windows 默认 `core.autocrlf=true` 会把 `resource\PaddleOCR\rec\keys.txt` 检出为 CRLF（SHA-256 `769e7f…` ≠ `resource.lock` 的 `b5f2bf…`），导致 `maa-ipc` 集成测试失败。`bootstrap-vendor.ps1` 会在 clone/checkout 前写入 `core.autocrlf=false`、`core.eol=lf`，并用 `Get-FileHash` 校验 keys.txt 哈希；若旧检出已被 CRLF 污染会按字节转回 LF 并复验（18708 行、74947 字节）。

```powershell
# Windows (Win11)
cd maa-rs
powershell -ExecutionPolicy Bypass -File scripts\windows\bootstrap-vendor.ps1
```

```bash
# Linux
cd maa-rs && mkdir -p vendor
# 1) 上游 resource 快照（resource.lock 锁定 commit）
git clone -c core.autocrlf=false -c core.eol=lf --filter=blob:none --no-checkout https://github.com/MaaAssistantArknights/MaaAssistantArknights vendor/MaaAssistantArknights
git -C vendor/MaaAssistantArknights config core.autocrlf false && git -C vendor/MaaAssistantArknights config core.eol lf
git -C vendor/MaaAssistantArknights checkout bf524a20b2c1028940f9fa00aeb46e11de65bde9 -- resource
# 2) MaaTestSet（OCR 评估子集来源）
git clone -c core.autocrlf=false -c core.eol=lf https://github.com/MaaAssistantArknights/MaaTestSet vendor/MaaTestSet
git -C vendor/MaaTestSet config core.autocrlf false && git -C vendor/MaaTestSet config core.eol lf
git -C vendor/MaaTestSet checkout dfb2238c3882a396026d9963e0b5c6fcc6c858c4
```

**ONNX Runtime 链接（关键，仅 Ubuntu 22.04 / glibc 2.35 开发机需要）**

`ort-sys 2.0.0-rc.15` 默认下载的静态库要求 glibc ≥ 2.38 / GCC 13，Ubuntu 22.04 链接会报 `__isoc23_strtoull` / `_M_replace_cold` 未定义。本机改用动态链接：

```bash
mkdir -p vendor/onnxruntime/lib
cp /opt/python3.12/lib/python3.12/site-packages/onnxruntime/capi/libonnxruntime.so.1.31.1 vendor/onnxruntime/lib/
cp /opt/python3.12/lib/python3.12/site-packages/onnxruntime/capi/libonnxruntime_providers_shared.so vendor/onnxruntime/lib/
ln -sf libonnxruntime.so.1.31.1 vendor/onnxruntime/lib/libonnxruntime.so
ln -sf libonnxruntime.so.1.31.1 vendor/onnxruntime/lib/libonnxruntime.so.1
```

仓库**不携带** `.cargo/config.toml`（`.cargo/` 已 gitignore），只保存模板 `config/ort-linux-glibc235.toml`（`ORT_LIB_LOCATION = vendor/onnxruntime/lib`、`ORT_PREFER_DYNAMIC_LINK=1`、`LD_LIBRARY_PATH`）。Ubuntu 22.04 开发机需要时：

```bash
mkdir -p .cargo && cp config/ort-linux-glibc235.toml .cargo/config.toml
# 或手动: export ORT_LIB_LOCATION="$PWD/vendor/onnxruntime/lib" ORT_PREFER_DYNAMIC_LINK=1 LD_LIBRARY_PATH="$PWD/vendor/onnxruntime/lib"
```

**Windows 不要有 `.cargo/config.toml`**：直接使用 `ort` 默认 `download-binaries` 静态链接链路——已由用户在 Win11 实测通过（`ort-sys` 下载 ONNX Runtime 1.31.0 Windows 预编译包并静态链接，`ocr-eval` 在该环境跑通，2026-12-18）。

## 常用命令（在 `maa-rs/` 下，`export PATH="$HOME/.cargo/bin:$PATH"`）

```bash
cargo build --workspace
cargo test --workspace                         # 23 个测试（desktop-core 5 / IPC 3 / resource 7 / task 6 / vision 2）
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings

cargo xtask schemas --check                    # schemas/ 与代码同步
cargo xtask validate-resource --json           # 官方 resource 快照校验报告
cargo xtask ocr-eval                           # PP-OCRv6 离线评估（门槛 ≥98%）
python3 tools/gen_template_fixtures.py         # 重新生成 54 例模板 oracle（需要 cv2 4.11.0）
```

### 启动 daemon 与 CLI

```bash
# 启动 maad（默认回环 127.0.0.1 随机端口；写发现文件 daemon.json）
cargo run -p maa-daemon -- --resource vendor/MaaAssistantArknights/resource
# 可选：--stdio（stdio NDJSON，无发现文件）；--replace（接管已运行实例）；--ws-port <p>；--variant CN|YoStarEN|...
# 退出码：2=ValidationFailed，3=AlreadyRunning（端口/已运行），4=Internal；失败写 last_error.json

# 另一个终端
cargo run -p maa-cli -- status            # 人类可读
cargo run -p maa-cli -- status --json     # JSON（对应 schemas/status.schema.json）
cargo run -p maa-cli -- rpc rpc.discover  # 协议自描述（方法表 + 9 个 schema）
cargo run -p maa-cli -- resource info
cargo run -p maa-cli -- resource resolve StartUp
cargo run -p maa-cli -- task catalog
cargo run -p maa-cli -- rpc daemon.shutdown
```

环境变量：`MAA_RS_RESOURCE`（daemon 默认 resource 目录）、`MAA_RS_DAEMON`（覆盖发现文件路径）、`XDG_RUNTIME_DIR`（Linux 运行时目录；默认 `$XDG_RUNTIME_DIR/maa-rs/daemon.json`，Windows 为 `%LOCALAPPDATA%\maa-rs\daemon.json`）。

### 自动化与桌面外壳（Tauri 2）

```bash
bash scripts/verify-m0-ipc.sh      # Linux：真实 maad/maa 跑 discovery → token → ping → shutdown → 重启重连
```

Windows（Win11 已实测 PASS）：`powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m0.ps1`（fmt/clippy/build/test/schemas/validate/ocr-eval + Tauri 编译 + 同一套 daemon 生命周期断言）；随后按 [`docs/acceptance/windows-m0-checklist.md`](docs/acceptance/windows-m0-checklist.md) 第 3 节用 `scripts\windows\run-daemon.ps1` + `cargo tauri dev`（或直接运行 `apps\desktop\src-tauri\target\debug\maa-desktop.exe`）截图。桌面外壳说明见 [`apps/desktop/README.md`](apps/desktop/README.md)（独立 workspace，不进入 `cargo build --workspace`）。

## M0 边界（必须遵守，来自计划 §0.1-F）

- **直接复用**：`resource/tasks/**/*.json`（解析、CN+variant 合并、校验、`resource.resolve_task` 查询，不执行线上任务链）；`resource/template/**/*.png` 索引与真实模板；`PaddleOCR/{det,rec}/inference.onnx`、`rec/keys.txt`、`version.txt`、`ocr_config.json`；`tasks/hotfix/*.json`。
- **M0 不支持**：`PaddleCharOCR`、`resource/onnx/*.onnx`、`copilot/roguelike/custom_infrast/stronghold_protocol/Arknights-Tile-Pos/arps/minitouch/platform_diff` 等语义、`resource_android`、`interface.json`、`package-definition.json`。
- **引擎只执行**：`MatchTemplate`（Ccoeff、`templThreshold`、单/多 template、1280×720 基线 ROI 缩放）、`OcrDetect`（默认 det+rec、`text` 任一命中、子串匹配）、`JustReturn`；动作 `ClickSelf` / `ClickRect` / `DoNothing` / `Stop`。其它算法在 trace 中显式 `unsupported_algorithm`，不静默降级。

## 文档

| 文档 | 内容 |
| --- | --- |
| [`docs/architecture.md`](docs/architecture.md) | 计划与架构 v0.3（§0.1 A–F 六项确认、crate 划分、控制接口、GUI 范围、分阶段验收） |
| [`docs/protocol.md`](docs/protocol.md) | `maad` JSON-RPC 协议、发现文件、错误码、订阅补发、退出码与降级语义 |
| [`docs/schemas.md`](docs/schemas.md) | 9 个 schema、强类型映射、诊断 JSONPath 约定、NodeTrace 字段与 reason_code |
| [`docs/ai-quickstart.md`](docs/ai-quickstart.md) | AI 客户端如何只靠 RPC/CLI 理解与操控 daemon（含 M1 硬标准说明） |
| [`docs/acceptance/m0-report.md`](docs/acceptance/m0-report.md) | M0 逐条验收结果（关闭 / 未关闭 / 待 Win11 验证）、复现命令、关闭条件 |
| [`docs/acceptance/windows-m0-checklist.md`](docs/acceptance/windows-m0-checklist.md) | Win11 前置条件、`verify-m0.ps1`、`cargo tauri dev` 步骤、截图与回传清单 |
| [`docs/m1-kickoff.md`](docs/m1-kickoff.md) | M1 门禁（M1-A → M1-B）、第一批任务拆分（A0–A6）、Win11 新增依赖（ADB/模拟器/客户端） |
| [`AGENTS.md`](AGENTS.md) | 给 AI 编码助手的仓库约定 |