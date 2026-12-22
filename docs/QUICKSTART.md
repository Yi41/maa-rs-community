# QUICKSTART：从零到跑通

目标：在 30 分钟内把仓库跑起来——先跑离线质量门（不需要模拟器），再接模拟器跑真机任务，最后可选接 GUI / MCP。

> 所有命令都来自仓库现有脚本与源码（`xtask/src/main.rs` 的 clap 定义、`scripts/`、`crates/maa-cli`），可直接复制执行。参数不确定时用 `cargo run -p xtask -- <subcommand> --help` 查看。

## 0. 前置条件

| 项 | 要求 |
| --- | --- |
| Rust | **1.92+**（workspace `rust-version = "1.92"`；本机实测 1.100.1） |
| C++ 工具链 | Windows：MSVC（Visual Studio Build Tools）；Linux：`build-essential` + `libclang-dev` + `clang` |
| OpenCV | 系统安装 4.x（Windows 用 `opencv_world510`）；Linux `libopencv-dev` |
| 磁盘 | `vendor/` 与 `target/` 合计数 GB，首次构建较慢 |
| 真机（可选） | MuMu 模拟器 + 国服客户端，分辨率固定 **1280×720**，ADB `127.0.0.1:16384` |

不需要真机也能完成第 1–3 步（离线门禁、daemon、CLI 只读查询）。

## 1. 环境准备

### Windows 11（已实测通过）

```powershell
# 1) Rust 工具链（MSVC）
rustup default stable-x86_64-pc-windows-msvc

# 2) 环境变量（按你的实际安装路径改；setx 需重开终端生效）
setx PATH "%PATH%;C:\Users\<你>\.cargo\bin;C:\Program Files\LLVM\bin;C:\opencv\build\x64\vc16\bin"
setx LIBCLANG_PATH "C:\Program Files\LLVM\bin"
setx OPENCV_INCLUDE_PATHS "C:\opencv\build\include"
setx OPENCV_LINK_PATHS "C:\opencv\build\x64\vc16\lib"
setx OPENCV_LINK_LIBS "opencv_world510"

# 3) 构建稳定性：满并发会触发 rustc 0xc0000005，固定 4 个 job
setx CARGO_BUILD_JOBS "4"

# 4) 长路径（仓库路径较深）
git config --global core.longpaths true
```

**不要**在 Windows 上放 `.cargo/config.toml`：`ort` 走默认 `download-binaries` 静态链接即可（`.cargo/` 已 gitignore）。如果 `ort-sys` 复制 `DirectML.dll` 时出现符号链接错误（os error 5/32），运行：

```powershell
powershell -ExecutionPolicy Bypass -File scripts\windows\ort-directml-guard.ps1
```

### Linux（Ubuntu 22.04 / 24.04）

```bash
sudo apt-get install -y build-essential pkg-config libclang-dev clang libopencv-dev
```

Ubuntu 22.04（glibc 2.35）需要动态链接 ONNX Runtime，模板在 `config/ort-linux-glibc235.toml`：

```bash
mkdir -p .cargo && cp config/ort-linux-glibc235.toml .cargo/config.toml
# 或者不用 config.toml，直接：
export ORT_LIB_LOCATION="$PWD/vendor/onnxruntime/lib"
export ORT_PREFER_DYNAMIC_LINK=1
export LD_LIBRARY_PATH="$PWD/vendor/onnxruntime/lib:$LD_LIBRARY_PATH"
```

Ubuntu 24.04 及以上（glibc ≥ 2.38）用默认静态链接，无需上述设置。

## 2. 获取代码与 vendor

`vendor/` 不进仓库（gitignored），需要本地按 `resource.lock` 拉取。

```powershell
# Windows：必须用脚本（会写 core.autocrlf=false / core.eol=lf 并校验 keys.txt 哈希）
cd D:\maa-rs-m1\maa-rs
powershell -ExecutionPolicy Bypass -File scripts\windows\bootstrap-vendor.ps1
```

```bash
# Linux
cd maa-rs && mkdir -p vendor
git clone -c core.autocrlf=false -c core.eol=lf --filter=blob:none --no-checkout https://github.com/MaaAssistantArknights/MaaAssistantArknights vendor/MaaAssistantArknights
git -C vendor/MaaAssistantArknights config core.autocrlf false
git -C vendor/MaaAssistantArknights config core.eol lf
git -C vendor/MaaAssistantArknights checkout bf524a20b2c1028940f9fa00aeb46e11de65bde9 -- resource

git clone -c core.autocrlf=false -c core.eol=lf https://github.com/MaaAssistantArknights/MaaTestSet vendor/MaaTestSet
git -C vendor/MaaTestSet config core.autocrlf false
git -C vendor/MaaTestSet config core.eol lf
git -C vendor/MaaTestSet checkout dfb2238c3882a396026d9963e0b5c6fcc6c858c4
```

**为什么必须关 autocrlf**：`resource/PaddleOCR/rec/keys.txt` 被 CRLF 改写后哈希会从 `b5f2bf…` 变成 `769e7f…`，`resource.lock` 校验与 `maa-ipc` 集成测试会失败。`bootstrap-vendor.ps1` 会在克隆前写配置、克隆后按字节校验，发现污染会转回 LF 并复验（18708 行 / 74947 字节）。

## 3. 离线质量门（不需要模拟器）

按顺序跑，全绿再往下走：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked --no-fail-fast -- --test-threads=1
cargo run -p xtask -- schemas --check
```

依赖 vendor 的检查（需要第 2 步完成）：

```bash
# 资源校验：期望 errors = 0（warning 是上游快照的已知未解析引用，参考值约 285）
cargo run -p xtask -- validate-resource --json

# 生成物一致性（不要手改生成文档）
cargo run -p xtask -- startup-coverage --check
cargo run -p xtask -- m2-coverage --check
cargo run -p xtask -- hash-manifest --check

# OCR 离线评估：期望 95/95 = 100%（门槛 98%）
cargo run -p xtask -- ocr-eval

# 离线回放结构检查（无设备）
cargo run -p xtask -- replay --trace testdata/fault_runs/startup_fail_trace.json --lint-only
```

一条命令跑完所有本地检查（Windows）：

```powershell
powershell -ExecutionPolicy Bypass -File scripts\windows\release-check.ps1 -SkipVendor
```

`release-check.ps1` 依次执行环境检查（长路径 / `LIBCLANG_PATH` / OpenCV 变量）→ fmt → clippy → test → `schemas --check` → `hash-manifest --check` → validate-resource → ocr-eval → replay lint → 桌面端构建；任一步失败即以非零码退出并打印步骤名。加 `-Bundle` 会额外执行 `cargo tauri build`。

Linux 侧还有真实进程级生命周期脚本（起真 daemon + 真 CLI，验证 token、401、重连、退出码）：

```bash
bash scripts/verify-m0-ipc.sh
```

## 4. 启动 daemon 与 CLI

```bash
# 终端 1：daemon（前台运行；默认绑定 127.0.0.1 随机端口，并写发现文件 daemon.json）
cargo run -p maa-daemon -- --resource vendor/MaaAssistantArknights/resource
```

发现文件位置：`MAA_RS_DAEMON` 指定时用它；否则 Windows 为 `%LOCALAPPDATA%\maa-rs\daemon.json`，Linux 为 `$XDG_RUNTIME_DIR/maa-rs/daemon.json`（未设置时 `/tmp/maa-rs-$USER/daemon.json`）。所有 RPC 都需 `Authorization: Bearer <token>`（回环）。

```bash
# 终端 2：只读客户端（自动读发现文件）
cargo run -p maa-cli -- ping                  # 存活：version / protocol_version / uptime_ms
cargo run -p maa-cli -- status                # 人读状态
cargo run -p maa-cli -- status --json         # 机器读（status.schema.json）
cargo run -p maa-cli -- rpc rpc.discover      # 协议自描述：方法表 + 15 个 JSON Schema 引用
cargo run -p maa-cli -- resource info         # resource 根 / variant / 节点数与模板数 / 告警
cargo run -p maa-cli -- task catalog          # 任务目录：哪些 implemented，哪些 unsupported
cargo run -p maa-cli -- rpc daemon.shutdown   # 关闭 daemon
```

Windows 下也可以用脚本起 daemon（自动定位 `target\debug\maad.exe`，支持 `-Resource` / `-Variant`）：

```powershell
cargo build -p maa-daemon
powershell -ExecutionPolicy Bypass -File scripts\windows\run-daemon.ps1
```

## 5. 真机跑任务（StartUp / Award）

真机前置：MuMu 模拟器启动、分辨率 **1280×720**、国服客户端停在「开始唤醒」界面、ADB 已连接（`adb connect 127.0.0.1:16384`）。

**推荐路径：用仓库自带的真机验证脚本**（脚本会起隔离 daemon、跑任务、收日志，不动你的默认状态目录）：

```powershell
# 基础环境与工具链自检（A0）
powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m0.ps1

# A2：设备 / 截图 / 识别 / 任务控制 / trace/frame/log/events 链路冒烟（8 checks）
powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m1-a2.ps1 -AdbPath "D:\MuMuPlayer\nx_main\adb.exe" -Serial "127.0.0.1:16384"

# A3：StartUp 闭包真机跑通（15 checks）
powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m1-a3.ps1 -AdbPath "D:\MuMuPlayer\nx_main\adb.exe" -Serial "127.0.0.1:16384"

# A4：控制语义与降级（20 checks）：暂停/恢复/停止/租约/幂等/断连恢复
powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m1-a4.ps1 -AdbPath "D:\MuMuPlayer\nx_main\adb.exe" -Serial "127.0.0.1:16384"

# A5：CLI 全子命令 + AI 可读性预演（27 checks）
powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m1-a5.ps1 -AdbPath "D:\MuMuPlayer\nx_main\adb.exe" -Serial "127.0.0.1:16384"
```

各脚本的完整参数用 `Get-Command .\scripts\windows\verify-m1-a3.ps1 -Syntax`（或直接查看脚本头部 `param(...)`）核对；报告模板见 [`acceptance/m1-a-report-template.md`](acceptance/m1-a-report-template.md)。

**手工路径**（想自己一步步来）：见 [`ai-quickstart.md`](ai-quickstart.md) 与 [`protocol.md`](protocol.md) 的方法表。要点是：先 `task catalog` 确认任务 `implemented`，再经 `control.acquire` 拿租约（写操作必需），之后用 `task.append` / `task.start`，用 `trace.query` 或 `trace.runs` 看结果，用 `control.pause` / `resume` / `stop` 控制。`Award` 只接受空参数 `{}`；`StartUp` 的冷启动（`start_game_enabled=true`）与切号未验证。

任务跑完看什么：

```bash
cargo run -p maa-cli -- trace runs                     # 列出 run
cargo run -p maa-cli -- trace last --limit 20          # 最近 20 条 NodeTrace
cargo run -p maa-cli -- log query --since-seq 0 --limit 50
```

`trace.jsonl`（磁盘）与 `trace.query`（内存）在真机上已验证一致，可按 `run_id` 过滤定位单次运行。

## 6. GUI（可选）

方式 A（`cargo tauri dev`）需先安装 Tauri CLI 2：`cargo install tauri-cli --version "^2"`（见 [`../apps/desktop/README.md`](../apps/desktop/README.md)）。方式 B 可直接用下方脚本构建可执行产物。

```powershell
cd apps\desktop
cargo tauri dev
```

或用脚本构建：

```powershell
powershell -ExecutionPolicy Bypass -File scripts\windows\build-desktop.ps1
```

GUI 是最小闭环：连接 / 租约 / 任务勾选 / 运行停止 / trace 浏览 / 直写与 kill switch 提示。关闭 GUI 不中断运行，重开后同 owner 可接回租约（真机已验证）。细节见 [`../apps/desktop/README.md`](../apps/desktop/README.md)。

## 7. MCP 接入（可选，给 AI 客户端用；以下命令在仓库根目录执行）

```powershell
# daemon 侧：受控写需要 AI 写密钥（32..128 位随机串）
$env:MAA_RS_AI_WRITE_KEY = "<32..128 位随机串>"
cargo run -p maa-daemon -- --resource vendor\MaaAssistantArknights\resource
# 直写才加： --direct-input

# 网关侧：默认只读，暴露 15 个工具
cargo run -p maa-mcp
cargo run -p maa-mcp -- --allow-write                  # 受控写（19 个工具）
cargo run -p maa-mcp -- --allow-write --direct-write   # 直写（21 个工具）
cargo run -p maa-mcp -- --allow-write --allow-config-patch          # 含 config.patch（20 个工具，daemon 需 --ai-allow-config-patch）
cargo run -p maa-mcp -- --allow-write --direct-write --allow-config-patch  # 全部 25 个工具
```

MCP 客户端配置示例（stdio；把 `command` 换成本机仓库构建产物路径，默认只读不需 args）：

```json
{
  "mcpServers": {
    "maa-rs": {
      "command": "D:\\path\\to\\maa-rs\\target\\debug\\maa-mcp.exe",
      "args": [],
      "env": {}
    }
  }
}
```

手工握手自测（先构建网关二进制）：

```powershell
cargo build -p maa-mcp
Get-Content testdata\mcp\handshake.jsonl | target\debug\maa-mcp.exe
```

权限细节（两把钥匙、kill switch、审计、允许的方法清单）见 [`mcp.md`](mcp.md)。

## 8. 常见故障

| 现象 | 原因与处理 |
| --- | --- |
| `rustc 0xc0000005` | Windows 满并发构建导致；设 `CARGO_BUILD_JOBS=4` 或 `cargo build -j 4` |
| 链接报 `__isoc23_strtoull` / `_M_replace_cold` 未定义 | Ubuntu 22.04 用了静态 ORT；按 §1 配 `config/ort-linux-glibc235.toml` 走动态链接 |
| `ort-sys` 报 os error 5/32 | DirectML.dll 符号链接权限问题；跑 `scripts\windows\ort-directml-guard.ps1`，**不要删整个 `target`** |
| `keys.txt` 哈希不匹配 / `maa-ipc` 测试失败 | vendor 被 CRLF 污染；用 `bootstrap-vendor.ps1` 或 `git config core.autocrlf false` 重拉 |
| 找不到发现文件 | daemon 没起；看 `<runtime>/maa-rs/last_error.json`（退出码 2=校验失败，3=已运行，4=内部错误） |
| HTTP 401 | `daemon.json` 的 token 与请求头不一致；daemon 重启后旧 token 失效，重读发现文件 |
| `-32601` | 方法未实现；先 `rpc.discover` 看方法表 |
| `tool_not_enabled` / `direct_input_disabled` | 网关或 daemon 侧缺启动参数；看 [`mcp.md`](mcp.md) §1 两把钥匙 |
| `point_out_of_bounds` | 直写坐标超出 1280×720 帧范围，被参数校验拒绝 |
| 模拟器连不上 | 确认 1280×720、`adb connect 127.0.0.1:16384`、`maa status` 里 `state=connected` |

## 9. 命令速查

| 目的 | 命令 |
| --- | --- |
| 全部本地门禁 | `scripts\windows\release-check.ps1 -SkipVendor`（Linux：分步跑 §3） |
| IPC 生命周期脚本 | `bash scripts/verify-m0-ipc.sh` |
| 起 daemon | `cargo run -p maa-daemon -- --resource vendor/MaaAssistantArknights/resource` |
| 只读状态 | `cargo run -p maa-cli -- status --json` |
| 协议自描述 | `cargo run -p maa-cli -- rpc rpc.discover` |
| 任务目录 | `cargo run -p maa-cli -- task catalog` |
| trace 查询 | `cargo run -p maa-cli -- trace runs` / `trace last --limit 20` |
| 关 daemon | `cargo run -p maa-cli -- rpc daemon.shutdown` |
| 关直写 | `cargo run -p maa-cli -- kill-switch` |
| MCP 网关 | `cargo run -p maa-mcp`（默认只读） |
| GUI | `cd apps\desktop && cargo tauri dev` |
| 诊断包（脱敏） | `cargo run -p xtask -- diag-bundle --state-dir <state> --out <dir>` |
| 哈希清单 | `cargo run -p xtask -- hash-manifest --check` |

## 10. 下一步

- 想知道现在到底做到了哪一步：[`STATUS.md`](STATUS.md)
- 想知道还没做什么、为什么：[`ROADMAP.md`](ROADMAP.md)
- 想理解协议和数据结构：[`protocol.md`](protocol.md)、[`schemas.md`](schemas.md)
- 想让 AI 客户端接管：[`ai-quickstart.md`](ai-quickstart.md)、[`mcp.md`](mcp.md)
- 想给 AI 编码助手交接：[`../AGENTS.md`](../AGENTS.md)
