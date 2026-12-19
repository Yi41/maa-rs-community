# maa-desktop（Tauri 2 桌面外壳）

M0 阶段只包含**最小外壳**：经真实 JSON-RPC 附加到外部启动的 `maad` daemon，在顶部状态栏显示 daemon 版本、协议版本、resource 概要（variant / 节点数 / 模板数 / OCR 版本）；daemon 重启后自动重连。M1 在此基础上加入任务选择、开始/停止、实时日志与结构化事件面板。

## 为什么不在主 workspace 里

`src-tauri/Cargo.toml` 声明了自己的空 `[workspace]`，因此 `cargo build/test --workspace` 不会构建 GUI（Linux CI 无需安装 GTK/WebKit 依赖）；GUI 单独用 `cargo tauri` 构建。

## 前置依赖

- Rust ≥ 1.92（与 workspace `rust-version` 一致）
- 平台 GUI 依赖：
  - **Windows**：MSVC 生成工具 + WebView2 Runtime（Win11 自带；Win10 由 `embedBootstrapper` 安装器处理，见计划 §0.1-D ADR-001）
  - **Linux（开发用）**：`libwebkit2gtk-4.1-dev`、`libgtk-3-dev`、`libayatana-appindicator3-dev`、`librsvg2-dev`
  - **macOS**：Xcode Command Line Tools
- Tauri CLI 2：`cargo install tauri-cli --version "^2"`

## 运行（先启动 daemon）

```bash
# 终端 1：启动 daemon（默认读取 vendor/MaaAssistantArknights/resource，写发现文件 daemon.json）
cd maa-rs
cargo run -p maa-daemon -- --resource vendor/MaaAssistantArknights/resource

# 终端 2：启动桌面外壳
cd maa-rs/apps/desktop
cargo tauri dev
```

- 发现文件路径与 daemon 保持一致：`MAA_RS_DAEMON` > `%LOCALAPPDATA%\maa-rs\daemon.json`（Windows）/ `$XDG_RUNTIME_DIR/maa-rs/daemon.json`（Linux）。
- 前端每 2 秒调用后端命令 `daemon_status`，后端每次重新读取发现文件并执行 `system.ping` + `resource.info`（3 s 超时）；因此 daemon 重启换了端口/token/pid 后会在下一次轮询自动重连。
- token 只保留在 Rust 后端，前端拿不到。

## 后端命令

| 命令 | 说明 |
| --- | --- |
| `daemon_status()` | 返回 `DaemonStatus{phase, connected, daemon_version, protocol_version, pid, ws_url, resource, last_error, checked_at}`；`phase ∈ connected / no_discovery / unreachable` |
| `rpc_call_proxy(method, params?)` | 通用 JSON-RPC 透传（M1 控件与调试用），每次读取当前发现文件 |

## 当前状态（如实说明）

- 云主机 Linux 环境没有 GTK/WebKit 开发库与桌面会话，**整套 Tauri 外壳从未在真实 Tauri/WebView2 环境编译或运行**。
- 不依赖 GUI 的客户端逻辑在 `crates/maa-desktop-core`（独立于 Tauri 的 workspace crate），其 5 个测试（discovery 读写、Bearer token 握手与 401 分类、token 不进入 status 序列化、daemon 重启后经新 discovery 自动重连）已在 Linux 通过；`apps/desktop/src-tauri/src/main.rs` 只是 `daemon_status` / `rpc_call_proxy` 两个薄命令。
- Windows 实机验证（M0 关闭条件，未关闭）：先运行 `powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m0.ps1`，再按 [`docs/acceptance/windows-m0-checklist.md`](../../docs/acceptance/windows-m0-checklist.md) 执行 `run-daemon.ps1` + `cargo tauri dev` 并回传 4 张截图与日志。若出现编译/链接错误，把终端最后 80 行日志回传即可。
- `icons/icon.ico` / `icons/icon.png` 是为 Windows 可执行文件资源生成的最小占位图标。
