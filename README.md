# maa-rs — MaaAssistantArknights 的非官方 Rust 重写（StartUp / Award 已真机验证）

**MaaAssistantArknights（MAA）核心能力的 Rust 重写**：保留 MAA 的 `resource/` 任务语义与识别规则，用 Rust 重做引擎与协议层（daemon + JSON-RPC），配套新的 Tauri 2 桌面客户端，并面向 **AI 可理解 / 可操控** 设计：强类型 + JSON Schema、结构化 `NodeTrace`、可回放 trace、本地 JSON-RPC 控制接口（`maad`）。

> **非官方社区重写**：本项目与 MaaAssistantArknights 官方无隶属关系，不是官方发行版，也不代表官方路线。许可证 **AGPL-3.0-only**（见 [`LICENSE`](LICENSE)、[`NOTICE`](NOTICE)、第三方清单 [`docs/compliance/THIRD_PARTY.md`](docs/compliance/THIRD_PARTY.md)）。
>
> **覆盖范围**：当前只验证了 **StartUp** 与 **Award** 两个日常任务，其余任务显式 `unsupported`；远未达到原版功能覆盖，不使用「1:1 复刻」「全功能覆盖」这类说法。与原版的优势与边界见 [`docs/comparison.md`](docs/comparison.md)。
>
> 文档总索引见 [`docs/README.md`](docs/README.md)；计划与架构见 [`docs/architecture.md`](docs/architecture.md)（v0.3，含 §0.1 A–F 六项确认）。

## 1. 项目定位

| 维度 | 说明 |
| --- | --- |
| 是什么 | 非官方社区 Rust 重写：MAA `resource/` 资源 + Rust 引擎 + JSON-RPC 控制面 + Tauri 2 GUI + CLI / MCP / AI 接入 |
| 不是什么 | 不是官方发行版，不附带官方资源（`vendor/` 由 `resource.lock` 固定并 gitignore），不是原版的功能等价替代 |
| 已验证任务 | `StartUp`（含 `StartWithSanity` 等闭包）、`Award`（`Mission` 接口层映射到 `Award`） |
| 未实现任务 | `Fight` / `Recruit` / `Infrast` / `Mall`：接口层显式 `unsupported_*`，不做静默降级 |
| 运行形态 | 无头 daemon（`maad`）为主，GUI 是薄客户端；GUI 关闭不影响任务执行 |
| 真机环境 | Windows 11 + MuMu 模拟器（1280×720） + 国服客户端，`127.0.0.1:16384` |
| 许可 | AGPL-3.0-only；上游资源各自遵循其原始许可（见 `NOTICE`） |

## 2. 架构

```
┌──────────────┐  ┌──────────────┐  ┌──────────────┐  ┌──────────────┐
│  Tauri 2 GUI │  │   maa CLI    │  │   maa-mcp    │  │  任意 AI 客户端│
│ (maa-desktop)│  │  (人类/脚本)  │  │ (MCP 网关)    │  │ (JSON-RPC)   │
└──────┬───────┘  └──────┬───────┘  └──────┬───────┘  └──────┬───────┘
       │  WS + Bearer    │  WS + Bearer    │ stdio JSON-RPC   │
       └─────────────────┴────────┬────────┴──────────────────┘
                                  ▼
                    ┌──────────────────────────────┐
                    │  maa-daemon (maad)           │
                    │  maa-ipc  JSON-RPC 2.0 分发   │
                    │  maa-core 状态机/队列/租约/轨迹 │
                    │  maa-task ProcessTask 引擎    │
                    │  maa-vision 模板匹配 + OCR    │
                    │  maa-controller Surface + ADB/Mock │
                    │  maa-resource 资源加载与校验   │
                    └──────────────┬───────────────┘
                                   ▼
                       模拟器（ADB 127.0.0.1:16384）
```

关键设计取舍（详见 [`docs/architecture.md`](docs/architecture.md) 与 [`docs/adr/`](docs/adr/)）：

- **daemon 与 GUI 解耦**：任务由 daemon 承载，GUI 只是持有租约的客户端；GUI 关闭后任务继续跑（已验证）。
- **单写者租约**：写操作必须 `control.acquire` 拿租约，带 `epoch`；`command_id` 幂等重试；旧 epoch 证明一律 `stale_or_missing_lease`。
- **AI 不能接管人类**：`owner=ai` 只能拿空闲租约；人类租约存在时 AI 的 acquire 被拒。kill switch 可撤销 AI 写入。
- **可观测**：每个节点产出 `NodeTrace`（`reason_code`、`candidates`、`last_device_action.verification`），trace 落盘 `.jsonl`，支持离线回放与差分。
- **协议优先**：`rpc.discover` 自描述方法表 + 9 个 JSON Schema，AI 无需读源码即可理解能力边界。

## 3. 授权与安全模型

| 客户端 | 默认 | 写操作 |
| --- | --- | --- |
| 任意持有 bearer token 的本地客户端 | **只读**（状态、trace、日志、`observe.screenshot`） | 需要 `control.acquire` 拿租约（写密钥由 daemon 生成并写入同目录的 `daemon.write.json`，来源为 `MAA_RS_WRITE_KEY`，只给 GUI 和 CLI） |
| AI（`owner=ai`） | 只读 | 需要单独的 `MAA_RS_AI_WRITE_KEY`；只能用 allowlist 里的方法；**不能接管人类** |
| 直写（tap / swipe） | **关闭** | daemon 带 `--direct-input` 且 MCP 网关带 `--direct-write`；GUI 和 CLI 醒目提示直写状态；kill switch 一键关闭 |

**两把钥匙**：受控写需要网关 `--allow-write` **且** AI 写密钥就位（daemon 侧 `MAA_RS_AI_WRITE_KEY`，网关侧同名环境变量或 `--ai-key-file`；`--allow-write` 但网关读不到密钥时启动即返回 `ai_write_key_missing`）；直写在此基础上还要网关 `--direct-write` **且** daemon `--direct-input`。任一侧未开即按层级拒绝（`tool_not_enabled` / `direct_input_disabled` / `write_denied`），已真机逐项验证。

**kill switch**：`control.kill_switch` 无需租约、幂等；CLI 与 GUI 都可触发（GUI 需二次确认）。触发后撤销 AI 租约、AI 写入在 daemon 重启前不可恢复，人类租约与已有运行按语义处理（详见 [`docs/mcp.md`](docs/mcp.md) §4 与 [`docs/protocol.md`](docs/protocol.md)）。

> 安全卫生：仓库与文档不写入 bearer token、`write_key`、`daemon*.json`、discovery 文件或任何个人凭据；`daemon*.json` / `discovery*.json` / `*token*` 均在 `.gitignore` 中。

## 4. 当前已验证范围

以下结论均来自**实际执行过的验证**；证据文档在 `docs/acceptance/`，本机原始日志在 `artifacts/`（gitignored，不随仓库分发）。

| 能力 | 状态 | 证据 |
| --- | --- | --- |
| `StartUp` 全流程（CLI） | Win11 真机 PASS：`run_status=completed`，92 条 trace / 21 个 unique 节点，`unsupported=0`、error 全 null | [`m1-a3-report.md`](docs/acceptance/m1-a3-report.md) §3.1 |
| `StartUp` 连续 3 次重置后重跑 | Win11 PASS（A6，三次运行归档） | [`m1-a-report.md`](docs/acceptance/m1-a-report.md) |
| `StartUp`（GUI 勾选/运行/trace 实时） | Win11 PASS：122 条 trace，磁盘与内存一致 | [`m1-b-report.md`](docs/acceptance/m1-b-report.md) |
| `Award` 垂直切片 | Win11 PASS：CLI 43 条 trace + GUI 勾选/运行/停止 | [`m2-award-slice.md`](docs/acceptance/m2-award-slice.md) |
| 任务矩阵与 `unsupported` 语义 | 静态矩阵与 `task.append` / `task.catalog` 行为由测试核对；`Fight/Recruit/Infrast/Mall` 显式 `unsupported` | [`m2-matrix.md`](docs/acceptance/m2-matrix.md)、[`m2-coverage.md`](docs/acceptance/m2-coverage.md) |
| 控制权 / 租约 | 真机 PASS：`epoch` 递增、`command_id` 重试同 task、重启后旧租约证明被拒（`pending_after_old_proof=0`）、GUI 重开接回既有租约、GUI 关闭任务不中断 | `m1-a4-report.md`、`m1-b-report.md`、[`m1-b-suite-b.md`](docs/acceptance/m1-b-suite-b.md) |
| P0-SEC 写一致性 / CoopGrant | 离线 170 tests + Win11 真机 PASS：人类 lease 拒 AI 直写、CoopGrant 短 TTL 单次安全空白区真实下发且真实鼠标不动、幂等/预算/硬红线/停止屏障/旧 epoch 拒绝/kill switch/ADB 断线重连回归 | [`p0-write-consistency.md`](docs/acceptance/p0-write-consistency.md) |
| `observe.screenshot`（只读截图） | 真机 PASS：只读可用、2s 限流（`observe_rate_limited`）、任务运行时由任务持有（`observe_capture_owned_by_task`） | `docs/adr/ADR-002`、`docs/mcp.md` |
| MCP 只读模式 | 真机 PASS：9 个只读工具可用，写工具 `tool_not_enabled` | [`docs/mcp.md`](docs/mcp.md) |
| MCP 受控写 / 直写两钥匙 | 真机 PASS：单边开启被拒、两把钥匙齐开才生效、消耗型动作仍 `consuming_action_disabled`、越界点被拒（`point_out_of_bounds`） | 同上，`docs/adr/ADR-003` |
| kill switch | 真机 PASS：CLI 与 GUI 均可触发，停止运行 + 撤销 AI 租约 + `already_engaged` 幂等；engaged 后 AI `kill_switch_engaged` | `docs/adr/ADR-003`、`m1-b-report.md` |
| 断连与恢复 | 真机 PASS：ADB 断连 → `state=error` + GUI 横幅；重连 → `state=connected` | `m1-a-report.md`、`m1-b-report.md` |
| 会话持久化与重启降级 | 真机 PASS：`session.json`（`maa-rs/session/1`）标记 running/pid，重启后旧租约拒绝、新会话重新获取 | `docs/adr/ADR-004` |
| 离线回放 / 差分 / lint | 已实现并跑通：fixture 回放一致、`replay --diff` 输出首个分叉、`replay-lint` 无告警；真实 trace 因 OCR 引擎缺失显式分叉（见 §5） | `docs/adr/ADR-004`、`xtask replay` |
| 资源校验底座 | 官方快照 `bf524a2`（CN）：91 文件 / **4076 节点** / **2918 模板**，校验 0 error / 285 warning（warning 全带 `json_path`） | [`docs/schemas.md`](docs/schemas.md)、`docs/acceptance/*` |
| 识别底座回归 | 模板匹配 54 例对照 cv2 4.11.0 oracle（分数差 ≤ 6e-6）；PP-OCRv6 离线评估 95/95 = 100%（门槛 98%） | `m0-report.md`、`xtask ocr-eval` |
| 可复现构建检查 | `xtask hash-manifest --check` 通过（19 个受控文件）；`scripts\windows\release-check.ps1` 全流程 PASS | [`docs/release/reproducible-build.md`](docs/release/reproducible-build.md)、[`docs/release/hash-manifest.json`](docs/release/hash-manifest.json) |
| 静态质量门 | `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`xtask schemas --check`、`xtask m2-coverage --check` 本机全 PASS | `docs/acceptance/*`、`artifacts/` 日志 |

## 5. 明确未验证 / 边界

**这一节比上一节更重要：下列内容尚未验证，不要据此做承诺。**

| 未验证项 | 当前真实情况 |
| --- | --- |
| GitHub Windows CI | `.github/workflows/ci.yml` 只是 **definition only**：从未在 GitHub Actions 上跑过，Windows 结论全部来自本机真机；CI 首次运行结果未知 |
| 真实直写点击 | 直写通路的**权限闸门**已真机验证（单边开启被拒、两把钥匙齐开、点越界被拒），但**没有在真机上真正下发过一次点击/滑动动作**；直写链路的实际点击效果未验证 |
| vendor OCR 黄金样例 | 真实 StartUp trace（123 条）回放在 `ocr=None` 下于第 5 条分叉：`ocr_mismatch` → `ocr_unavailable`，回放提前结束。OCR 节点回放的可复现性依赖「真机录像固化黄金样例」，该样例**尚未固化**；当前只有 OCR 离线评估 95/95 与 fixture 级回放 |
| 第三方许可证 | [`docs/compliance/THIRD_PARTY.md`](docs/compliance/THIRD_PARTY.md) 的许可证一栏**统一标注「待核对」**，尚未用 `cargo about` / `cargo deny check licenses` 产出权威结论；模板图含游戏美术，再分发前需单独评估 |
| 跨平台 | 只有 **Windows 11 + MuMu** 真机验证；Linux 只有 Mock/fixture 与离线验收；macOS 未验证；跨平台 controller / 打包为预留设计，不是已实现能力 |
| 传输层 | stdio JSON-RPC 已实现；loopback HTTP/SSE **未实现**（ADR-003 后置项） |
| 任务参数 | `Award` 只支持空参数 `{}`，非空参数显式 `unsupported`；`StartUp` 的冷启动（`start_game_enabled=true`）与切换账号未验证 |
| GUI 范围 | 仅最小闭环：连接/租约/任务勾选/运行停止/trace 浏览/直写与 kill switch 提示；不是完整 MAA GUI 的等价实现 |
| 平台与账号 | 仅 CN 客户端与官方 resource 快照 `bf524a2`；其它 client variant 未真机验证 |

## 6. 目录结构

```
maa-rs/
├── Cargo.toml                 # workspace（不含 apps/desktop）
├── config/ort-linux-glibc235.toml  # Ubuntu 22.04 动态链接模板（不生效；需要时复制到 .cargo/，已 gitignore）
├── .github/workflows/ci.yml   # Linux / Windows / Tauri 编译 CI 定义（definition only，未执行）
├── scripts/
│   ├── verify-m0-ipc.sh       # 真实 maad/maa 生命周期·token·重连脚本（Linux，已实跑）
│   └── windows/               # bootstrap-vendor / verify-m0 / verify-m1-a2..a5 / run-daemon / build-desktop / ort-directml-guard / release-check
├── resource.lock              # 上游 resource / MaaTestSet / OCR 摘要锁定
├── crates/
│   ├── maa-types/             # 基础类型：Rect/Frame/TaskNode/NodeTrace/事件/状态/配置/错误
│   ├── maa-schema/            # JSON Schema（draft-07）生成与校验
│   ├── maa-resource/          # resource/ 加载、CN+variant 合并、模板索引、校验诊断（带 JSONPath）
│   ├── maa-vision/            # 模板匹配（OpenCV CCOEFF_NORMED）、PP-OCRv6（ort）、离线评估
│   ├── maa-controller/        # Runtime Surface（RuntimeProvider/FrameSource/InputSink/Supervisor）+ ADB/Mock
│   ├── maa-task/              # ProcessTask 引擎（MatchTemplate/OcrDetect/JustReturn + Click*/Swipe/Stop）
│   ├── maa-core/              # CoreService：状态机、队列、租约、事件/日志/轨迹环形缓冲、会话持久化
│   ├── maa-ipc/               # JSON-RPC 2.0 分发、WS 服务端/客户端、stdio、发现文件
│   ├── maa-daemon/            # `maad` 二进制：校验→加载→绑定 127.0.0.1→发现文件→服务；退出码 2/3/4
│   ├── maa-cli/               # `maa` 二进制：status/ping/rpc/resource/task/log/trace/config/control
│   ├── maa-mcp/               # 可选 MCP 薄网关（只读 / 受控写 / 直写）
│   ├── maa-replay/            # 离线回放、trace 差分、回放 lint
│   └── maa-desktop-core/      # GUI 侧逻辑核心（Tauri 壳只做薄适配）
├── xtask/                     # schemas / validate-resource / ocr-* / m2-coverage / startup-coverage / replay / diag-bundle / hash-manifest
├── schemas/                   # 生成的 *.schema.json（与代码同步，`xtask schemas --check` 校验）
├── testdata/                  # 离线 fixture 与 golden（OCR、模板匹配 oracle、故障 trace、M2 矩阵）
├── tools/gen_template_fixtures.py  # 54 例模板 oracle 生成器（cv2 4.11.0）
├── apps/desktop/              # Tauri 2 外壳（独立 workspace，不参与主 workspace 构建）
├── docs/                      # 架构 / 协议 / schema / ADR / 验收 / 合规 / 发布（索引见 docs/README.md）
└── vendor/                    # gitignored：上游 resource 快照、MaaTestSet、onnxruntime 动态库
```

## 7. 环境与依赖

- Rust **1.92+**（workspace `rust-version = "1.92"`；Linux 本机实测 1.100.1，Windows 实测 MSVC 工具链）
- 系统库（Linux 开发机）：`libopencv-dev`（本机 4.5.4）、`libclang-dev`、`clang`
- 锁定版本：`opencv = "=0.102.0"`（`default-features = false, features = ["imgproc"]`）、`ort = "=2.0.0-rc.15"`（默认 features，内置 ONNX Runtime 1.31.0），详见 [`docs/architecture.md`](docs/architecture.md) §0.1-E。

### Windows（Win11）环境（已实测通过，2026-12-18）

| 变量 | 值（用户 Win11 实测环境） |
| --- | --- |
| `PATH`（追加） | `C:\Users\Yi41\.cargo\bin`、`C:\Program Files\LLVM\bin`、`C:\opencv\build\x64\vc16\bin` |
| `LIBCLANG_PATH` | `C:\Program Files\LLVM\bin` |
| `OPENCV_INCLUDE_PATHS` | `C:\opencv\build\include`（按实际安装目录核对） |
| `OPENCV_LINK_PATHS` | `C:\opencv\build\x64\vc16\lib`（按实际安装目录核对） |
| `OPENCV_LINK_LIBS` | `opencv_world510` |
| `CARGO_BUILD_JOBS` | `4` |

- **构建稳定性规避（实测）**：Windows 下 cargo 满并发构建 + link 后立即读取产物会触发 `rustc 0xc0000005`（access violation）；设置 `CARGO_BUILD_JOBS=4`（或 `cargo build -j 4`）后编译稳定通过。CI 的 Windows job 同样设置 `CARGO_BUILD_JOBS: "4"`。
- **DirectML 规避**：`ort-sys` 在 Windows 会复制 `DirectML.dll` 并可能触发符号链接权限问题（os error 5/32），用 `scripts\windows\ort-directml-guard.ps1` 规避；**不要为了绕过它删除整个 `target`**。
- **PowerShell 5.1**：`scripts\windows\*.ps1` 已用 `Invoke-Native` / `Run-ToFile` 包装原生命令（执行期间临时 `$ErrorActionPreference = "Continue"`），cargo 写到 stderr 的进度不会被当成终止性 `NativeCommandError`，只看退出码。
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

## 8. 常用命令（在 `maa-rs/` 下，`export PATH="$HOME/.cargo/bin:$PATH"`）

```bash
cargo build --workspace                       # 构建全部 crate
cargo test --workspace                        # 含 M0/M1/M2/P1/P2 全部测试（数量随开发变化，以输出为准）
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings

cargo xtask schemas --check                    # schemas/ 与代码同步
cargo xtask validate-resource --json           # 官方 resource 快照校验报告
cargo xtask ocr-fixtures                       # 从 MaaTestSet 生成 OCR 评估 fixture
cargo xtask ocr-eval                           # PP-OCRv6 离线评估（门槛 ≥98%）
cargo xtask ocr-probe --image <png> [--rect x,y,w,h]  # 单张图 OCR 探针（调参与排障）
cargo xtask m2-coverage --check                # 日常任务覆盖扫描一致性
cargo xtask hash-manifest --check              # 受控文件哈希清单核对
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
cargo run -p maa-cli -- rpc rpc.discover  # 协议自描述（方法表 + schema）
cargo run -p maa-cli -- resource info
cargo run -p maa-cli -- resource resolve StartUp
cargo run -p maa-cli -- task catalog
cargo run -p maa-cli -- rpc daemon.shutdown
```

环境变量：`MAA_RS_RESOURCE`（daemon 默认 resource 目录）、`MAA_RS_DAEMON`（覆盖发现文件路径）、`XDG_RUNTIME_DIR`（Linux 运行时目录；默认 `$XDG_RUNTIME_DIR/maa-rs/daemon.json`，Windows 为 `%LOCALAPPDATA%\maa-rs\daemon.json`）、`MAA_RS_WRITE_KEY`（daemon 控制权写密钥，未设置时随机生成并写入 `daemon.write.json`）、`MAA_RS_AI_WRITE_KEY`（AI 受控写密钥；daemon 侧与 `maa-mcp` 侧同名变量，网关也可改用 `--ai-key-file` 读取文件）。以上密钥均不写入仓库、不打印到日志或错误提示。

### 诊断与回放

```bash
# trace 诊断：直接回答「在哪失败 / 为什么 / 动作是否生效」
cargo run -p maa-cli -- rpc trace.query '{"limit":1,"tail":true}'

# 离线回放（recorded 动作只记录、不发送到设备）
cargo run -p xtask -- replay --trace <state>/runs/<run>/trace.jsonl
cargo run -p xtask -- replay --trace <file> --diff <baseline.json>
cargo run -p xtask -- replay-lint --trace <file>

# 脱敏诊断包
cargo run -p xtask -- diag-bundle --state-dir <state> --out <dir>
```

### 自动化与桌面外壳（Tauri 2）

```bash
bash scripts/verify-m0-ipc.sh      # Linux：真实 maad/maa 跑 discovery → token → ping → shutdown → 重启重连
```

Windows（Win11 已实测 PASS）：`powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m0.ps1`（fmt/clippy/build/test/schemas/validate/ocr-eval + Tauri 编译 + 同一套 daemon 生命周期断言）；发布前检查用 `scripts\windows\release-check.ps1`。随后按 [`docs/acceptance/windows-m0-checklist.md`](docs/acceptance/windows-m0-checklist.md) 第 3 节用 `scripts\windows\run-daemon.ps1` + `cargo tauri dev`（或直接运行 `apps\desktop\src-tauri\target\debug\maa-desktop.exe`）。桌面外壳说明见 [`apps/desktop/README.md`](apps/desktop/README.md)（独立 workspace，不进入 `cargo build --workspace`）。

## 9. 引擎边界

**边界原则**：不认识的节点、算法、参数、动作一律在 trace 里显式 `unsupported_*`，不静默降级、不猜测。

- **直接复用上游**：`resource/tasks/**/*.json`（解析、CN+variant 合并、校验、`resource.resolve_task` 查询，**不执行**未经实现的线上任务链）；`resource/template/**/*.png` 索引与模板；`PaddleOCR/{det,rec}/inference.onnx`、`rec/keys.txt`、`version.txt`、`ocr_config.json`；`tasks/hotfix/*.json`。
- **不支持的上游部分**：`PaddleCharOCR`、`resource/onnx/*.onnx`、`copilot/roguelike/custom_infrast/stronghold_protocol/Arknights-Tile-Pos/arps/minitouch/platform_diff` 等语义、`resource_android`、`interface.json`、`package-definition.json`。
- **已实现的算法**：`MatchTemplate`（Ccoeff、`templThreshold`、单/多 template、1280×720 基线 ROI 缩放）、`OcrDetect`（默认 det+rec、`text` 任一命中、子串匹配）、`JustReturn`。
- **已实现的动作**：`ClickSelf` / `ClickRect` / `DoNothing` / `Stop` / `Swipe`（`highResolutionSwipeFix=true` 与 `specialParams` 额外值显式 `unsupported_feature`）。
- **任务层**：只实现 `StartUp` 闭包与 `Award`（空参数）；`Mission` 在接口层映射到 `Award`；`Fight` / `Recruit` / `Infrast` / `Mall` 显式 `unsupported`。
- **不可绕过的安全语义**：写操作需租约（`epoch`）、`command_id` 幂等、kill switch 撤销 AI 写入、直写双钥匙。

## 10. 文档

完整文档索引（阅读路径、每份文档的用途与事实口径）见 **[`docs/README.md`](docs/README.md)**。常用入口：

| 文档 | 内容 |
| --- | --- |
| [`docs/README.md`](docs/README.md) | 文档索引：架构 / 协议 / 验收 / ADR / 风险 / 与原版对比 |
| [`docs/architecture.md`](docs/architecture.md) | 计划与架构 v0.3（§0.1 A–F 六项确认、crate 划分、控制接口、GUI 范围、分阶段验收） |
| [`docs/protocol.md`](docs/protocol.md) | `maad` JSON-RPC 协议、发现文件、错误码、订阅补发、退出码与降级语义 |
| [`docs/schemas.md`](docs/schemas.md) | JSON Schema、强类型映射、诊断 JSONPath 约定、NodeTrace 字段与 reason_code |
| [`docs/mcp.md`](docs/mcp.md) | MCP 网关三种模式（只读 / 受控写 / 直写）与两把钥匙、kill switch |
| [`docs/ai-quickstart.md`](docs/ai-quickstart.md) | AI 客户端如何只靠 RPC/CLI 理解与操控 daemon |
| [`docs/comparison.md`](docs/comparison.md) | 与原版 MAA 的优势、边界与不做的事 |
| [`docs/compliance/THIRD_PARTY.md`](docs/compliance/THIRD_PARTY.md) | 第三方依赖与资源来源清单（许可证待核对） |
| [`docs/release/reproducible-build.md`](docs/release/reproducible-build.md) | 版本锁定、可复现构建、发布前检查 |
| [`docs/acceptance/`](docs/acceptance/) | M0 / M1-A / M1-B / M2 / P1 / P2 逐条验收证据 |
| [`docs/adr/`](docs/adr/) | 架构决策记录（ADR-002 观察与 trace、ADR-003 MCP 与直写、ADR-004 P2 工程化） |
| [`docs/m1-kickoff.md`](docs/m1-kickoff.md) | M1 门禁（M1-A → M1-B）、任务拆分 A0–A6、Win11 新增依赖（ADB / 模拟器 / 客户端） |
| [`AGENTS.md`](AGENTS.md) | 给 AI 编码助手的仓库约定 |

## 合规与免责

- 本项目以 AGPL-3.0-only 发布；上游 MaaAssistantArknights 的代码与资源遵循其自身 AGPL-3.0 许可，本项目**不随仓库分发**上游资源（`vendor/` 由 `resource.lock` 固定、gitignore）。
- 模板图来自游戏画面截图，**游戏美术著作权归游戏权利人**；再分发前需单独评估。
- 使用自动化工具可能违反游戏服务条款，账号风险由使用者自担；本项目不提供绕过游戏反作弊或规避服务条款的能力。
- 本项目与 MaaAssistantArknights 官方、鹰角网络（Hypergryph）均无隶属或背书关系。
