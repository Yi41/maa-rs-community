# maa-desktop（Tauri 2 桌面外壳）

M1 最小 GUI 闭环：经真实 JSON-RPC 附加到外部启动的 `maad` daemon，保留 M0 顶部状态栏（daemon 版本、协议版本、resource 概要、自动重连），并提供设备连接、StartUp 任务队列、开始/暂停/恢复/停止、NodeTrace 简要面板、结构化事件与实时日志面板；OCR 文案使用省略 + tooltip 避免宽度截断。bearer token 只保留在 Rust 后端，前端与日志均拿不到。

## 为什么不在主 workspace 里

`src-tauri/Cargo.toml` 声明了自己的空 `[workspace]`，因此 `cargo build/test --workspace` 不会构建 GUI（Linux CI 无需安装 GTK/WebKit 依赖）；GUI 单独用 `cargo tauri` 构建或 `cargo build` 构建 `target\debug\maa-desktop.exe`。

## 前置依赖

- Rust ≥ 1.92（与 workspace `rust-version` 一致）
- 平台 GUI 依赖：
  - **Windows**：MSVC 生成工具 + WebView2 Runtime（Win11 自带；Win10 由 `embedBootstrapper` 安装器处理，见计划 §0.1-D ADR-001）
  - **Linux（开发用）**：`libwebkit2gtk-4.1-dev`、`libgtk-3-dev`、`libayatana-appindicator3-dev`、`librsvg2-dev`
  - **macOS**：Xcode Command Line Tools
- Tauri CLI 2：`cargo install tauri-cli --version "^2"`

## 运行（先启动 daemon）

```powershell
# 终端 1：启动 daemon（默认读取 vendor/MaaAssistantArknights/resource，写发现文件 daemon.json）
cd D:\maa-rs-m1\maa-rs
cargo run -p maa-daemon -- --resource vendor\MaaAssistantArknights\resource

# 终端 2（方式 A）：tauri dev
cd D:\maa-rs-m1\maa-rs\apps\desktop
cargo tauri dev

# 或方式 B：先构建再运行可执行产物
cd D:\maa-rs-m1\maa-rs\apps\desktop\src-tauri
cargo build
.\target\debug\maa-desktop.exe
```

- 发现文件路径与 daemon 保持一致：`MAA_RS_DAEMON` > `%LOCALAPPDATA%\maa-rs\daemon.json`（Windows）/ `$XDG_RUNTIME_DIR/maa-rs/daemon.json`（Linux）。
- 顶部状态栏每 2 秒调用后端命令 `daemon_status`（读取发现文件并执行 `system.ping` + `resource.info`，3 s 超时）；daemon 重启换端口/token/pid 后自动重连。
- 事件流由 Rust 后台 `stream_worker` 通过 `events.subscribe{since_seq, logs:true}` 订阅并 `stream_drain` 推给前端；同一 daemon 短暂断线按已见最大 event seq 补发，新 daemon 以 `core.status.seq` 为起点避免历史回放。
- 最小操作顺序：`连接` → `添加 StartUp 到队列` → `开始`；运行中可 `暂停` / `恢复` / `停止`。队列项参数固定 `start_game_enabled=false`（M1 不做冷启动）。

## 后端命令

| 命令 | 说明 |
| --- | --- |
| `daemon_status()` | 返回 `DaemonStatus{phase, connected, daemon_version, protocol_version, pid, ws_url, resource, last_error, checked_at}`；`phase ∈ connected / no_discovery / unreachable` |
| `rpc_call_proxy(method, params?)` | 通用 JSON-RPC 透传（连接、任务、配置、日志/轨迹查询等），每次读取当前发现文件；不向 JS 返回 token |
| `stream_drain()` | 返回 `{connected, last_error, items}`：后台 WS 事件流缓冲队列（上限 4096）中的 `event` / `log` 通知帧 |

`crates/maa-desktop-core` 提供不依赖 Tauri 的客户端逻辑：discovery 读写、Bearer 握手与 401 分类、daemon 重启重连、`follow_events_at` 事件流订阅（`tests/reconnect.rs` 6 tests）。

## 当前状态（如实说明）

- **Win11 本地 M1-B 最小闭环已验证（方式 B：`maa-desktop.exe`）**：真实 daemon + MuMu 12（`127.0.0.1:16384`，1280×720）完成连接、StartUp 队列、开始运行（122 条 NodeTrace 完成）、暂停/恢复/停止、结构化事件与实时日志面板；截图归档在 `artifacts\windows-m1-b\gui-*.png`。详见 `docs/acceptance/m1-b-report.md`。
- **方式 A 启动已验证**：`cargo tauri dev` 在 Win11 上编译并启动窗口成功（无 daemon 时显示未运行/等待提示，截图 `artifacts\windows-m1-b\gui-00-tauri-dev.png`），但完整 StartUp 链路验证使用的是方式 B。
- **未完成项**：M1-B 完整 Suite A / Suite B 报告待补齐；基础设置区域（`config.get/patch` 表单）尚未做进 GUI（可用 CLI/RPC 调用）。
- Windows 构建若遇 `ort-sys` DirectML 符号链接 error 5/32，按 `docs/acceptance/windows-m0-checklist.md` 的 `ort-directml-guard.ps1` 预置真实 `DirectML.dll` 副本，不要删整个 `target`。
- `icons/icon.ico` / `icons/icon.png` 是为 Windows 可执行文件资源生成的最小占位图标。
