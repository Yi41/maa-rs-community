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

## M2-UX：避免误测旧 `maa-desktop.exe`

`apps/desktop/src/*` 是 `frontendDist`，**在编译期嵌入 exe**。只改了 `main.js/index.html/styles.css` 却没重新 `cargo build`，运行的仍是旧前端。三种做法任选：

1. **推荐**：`powershell -ExecutionPolicy Bypass -File scripts\windows\build-desktop.ps1`。它会比较 `src/` 与 `src-tauri/src/` 的最新修改时间和 exe 时间，过旧就执行 `cargo build`（失败时以非零退出码退出），最后打印 exe 路径、时间戳，以及前端 `main.js` 的 SHA-256 前 12 位。加 `-Run` 构建后直接启动。
2. `cargo tauri dev`：每次都从源码热加载前端，不会误用旧 exe。
3. 手动：`cd apps\desktop\src-tauri; cargo build`，再运行 `.\target\debug\maa-desktop.exe`。

验收截图时请在 README/报告里附上脚本打印的 `main.js sha256` 前缀，以便和交付包对照。

## M2-UX：GUI 区块与状态表

| 区块 | 位置 | 内容 |
| --- | --- | --- |
| 运行卡（固定） | 左栏顶部，不随下方滚动 | 控制权徽章（可写/只读）+ 人类可读说明 + 接管/接回/释放；开始/暂停/恢复/停止；截图按钮与**就地结果**（帧 ID/尺寸，失败原因）；当前运行、当前节点、**最近动作（下发状态 + 验证状态）**、最近事件 |
| 设备连接（可折叠） | 左栏 | ADB 参数、连接/断开；core 状态徽章在折叠标题上；**ADB 断开后显示「daemon 不会自动重连，恢复后点连接」提示** |
| 任务（可折叠） | 左栏 | catalog 勾选；队列分「待执行 / 历史 / 全部」；移除全部待执行（逐个 `task.remove`）；隐藏已结束（仅视图） |
| 基础设置（默认折叠） | 左栏 | 「可编辑」与「只读」两组；字段级校验、**未保存**标记、撤销修改；无修改或输入非法时保存按钮禁用 |
| 诊断条 | 右上 | 标签化：任务/状态/run/最后命中/首个失败/原因码/证据不完整/历史截断；证据、动作（下发→验证、前后帧）、建议恢复动作；候选列表折叠；**复制原文 / 复制 JSON** |
| Trace 表 | 右上 | 视图：当前 run（自动跟随）/ 本会话全部 / 指定 run（来自 `trace.runs`）；锁定；清空视图（仅视图）；新增 run 列与验证列；当前运行行左侧高亮 |
| 事件 / 日志 | 右下 | 搜索、最低级别、保留条数（200–2000，记住选择）、暂停滚动、复制可见行、清屏（仅视图） |

控制权状态与按钮：

| `control.status` | 本窗口 | 显示 | 按钮行为 |
| --- | --- | --- | --- |
| `owner=""` | — | 只读 · 无人持有控制权 | 「获取控制权」直接获取 |
| `owner=gui` 且 epoch 与本窗口一致 | 持有 | **可写** · 本窗口持有控制权 · epoch N | 「重置租约」需**二次点击**（轮换 epoch 会停止任务、清空待执行）；「停止、清空并释放」也需二次点击 |
| `owner=gui` 但本窗口未持有（重开 GUI） | 不持有 | 只读 · 已有 GUI 租约 · epoch N（本窗口未持有） | 「接回 GUI 租约」：同 owner 重新 `control.acquire`，**沿用现有租约，不停止任务、不清队列** |
| `owner=cli/ai` | 不持有 | 只读 · 由 命令行 CLI / AI 客户端 控制 · epoch N | 「接管（停止对方任务）」需**二次点击** |

内部码到人类标签的映射集中在 `src/main.js` 的 `LABELS / ACTION_LABELS / RECOVERY_LABELS`；界面上每个标签的 `title` 仍是原始机器字段，复制 JSON 拿到的是未改写的 RPC 原文。
