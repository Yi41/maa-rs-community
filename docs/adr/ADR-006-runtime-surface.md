# ADR-006：Runtime Surface 抽象（阶段 0 + 阶段 1）

- 状态：阶段 1 已实现（ADB/MuMu 内部迁移）；PC Window / 虚拟显示 / 视频等后端**未实现**
- 日期：2026-12-21
- 基线：`9958465`（`review/p2`）
- 相关：ADR-002（observe/只读语义）、ADR-003（MCP/直写/kill switch）、ADR-004（回放/session 降级）、ADR-005（Policy/诊断/自动化）

## 1. 背景与问题

在阶段 1 之前，`maa-core` 直接持有 `Arc<dyn Controller>`，`maa-controller` 只有 `Controller` trait +
`AdbController`/`MockController` 两个实现。`Controller` 把「抓帧 / 点击 / 滑动 / 连接 / 取消」混在一个
接口里，没有位置放这些内容：

- 运行画面本身的元数据（几何尺寸、DPI、能力集、provider 描述）；
- 帧采集健康度（连续失败、最近成功帧年龄、帧停滞）；
- 未来窗口/视频表面必需的监督信息（可见性、焦点、最小化、黑帧）；
- 「发现 / 启动 / 关闭底层环境」的运行时生命周期（模拟器、PC 窗口、虚拟显示器、云游戏、视频）。

本轮把底层抽象为统一的 **Runtime Surface**：`RuntimeProvider` 负责发现/打开/关闭环境，
`SurfaceSession` 是核心真正托管的对象，向上统一暴露 `FrameSource`、`InputSink`、`Supervisor` 与
`SurfaceLifecycle`。任务引擎、Policy/Trace/诊断/GUI/CLI/MCP/AI 不再感知底层是 ADB 还是其他。

## 2. 阶段 0 审计结论（只读）

| 审计项 | 现状（阶段 1 之前） | 对设计的影响 |
| --- | --- | --- |
| Controller trait | `maa-controller/src/lib.rs`：`is_connected/connect/disconnect/capture/click/swipe/cancel_inflight/clear_cancel` | 保留为兼容 trait；新代码不直接依赖；注入式 mock/replay 控制器通过适配器进入 Surface |
| 抓帧/错误模型 | `Frame { id,width,height,rgba,timestamp,capture_ms }`；失败统一 `MaaError { code, message, retriable, context }`，ADB 断线/尺寸错误映射 `DeviceError` 且 `retriable=false`（尺寸） | `FrameSource::capture` 沿用 `Result<Frame, MaaError>`，不改变错误码/诊断分类 |
| 输入模型 | `click(x,y)` / `swipe(from,to,duration_ms)`；ADB 在 `AdbController` 内部做 clamp、minitouch/maatouch 坐标缩放、fallback 到 `adb shell input` | `InputSink::{tap,swipe,key}`；ADB 的坐标映射/回退原样保留在 `AdbController` 内 |
| 1280×720 假设 | `AdbConfig.expected_size` 默认 `Some((1280,720))`；core 固定构造 1280×720；任务 ROI 由 `maa-types::geometry` 按 `frame.w/h` 从 1280×720 基线缩放；`failure.rs` 文案含 1280×720 | 本轮不取消 1280×720 约束、不做多分辨率归一化；`SurfaceGeometry` 如实记录后端尺寸/DPI（ADB DPI 为 `None`） |
| 资源加载 | `ResourceSet::load` 产出 `templates/ocr` 与 `root`；`core.connect` 用 `<resource>/minitouch` 作为 ADB 触摸资源回退 | 资源仍由 core 持有；Surface 不加载资源，只接收 provider 选项 |
| GUI/CLI/MCP 设备配置 | GUI 发送 `core.connect {adb_path, serial, touch_mode}`；CLI `maa connect --adb-path/--serial/--touch-mode/--minitouch-root`；MCP 不暴露 connect；`config.connection` 存 `adb_path/address/config` | 不破坏这些字段；新增可选 `provider`（默认 `adb`）与结果中的只读 `surface` 描述；GUI 表单本轮不改 |
| Policy 入口 | `control.rs::Admission` 在 RPC 层按方法名/owner/epoch/budget 准入；任务内由 `RecordingSurface`（原 `RecordingController`）对 `capture` / `input:tap` / `input:swipe`（消耗型任务映射 `task:consuming`）逐个 enforce | 包装点改为 Surface 的 `FrameSource`/`InputSink`，Policy 顺序、capability 名称、trace/审计字段保持完全一致 |
| NodeTrace / 诊断 | `maa-task` 调 `ctx.controller.capture/click/swipe` 并产出 `NodeTrace`；`failure.rs` 仍按错误文本/原因码分类 `adb_disconnected` 等 | `EngineContext.surface: SurfaceRef`（统一 `capture/tap/swipe/supervise`），trace/reason_code/动作证据不变；本轮错误消息不改，诊断分类不受影响 |

## 3. 接口草案（`crates/maa-controller/src/surface.rs`）

```rust
pub trait FrameSource: Send + Sync {
    fn capture(&self) -> Result<Frame, MaaError>;      // RGBA + 时间戳 + 尺寸（Frame 自带）
    fn health(&self) -> FrameSourceHealth { .. }       // captures/failures/consecutive/last age/size
}

pub trait InputSink: Send + Sync {
    fn tap(&self, x: f64, y: f64) -> Result<(), MaaError>;
    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError>;
    fn key(&self, key: &str) -> Result<(), MaaError>;  // 默认 unsupported_capability
}

pub trait Supervisor: Send + Sync {
    fn supervise(&self) -> SupervisorReport;
    // SupervisorReport { state, connected, window{visibility,focus,minimized},
    //                    black_frame, frame_stalled, last_frame_age_ms,
    //                    consecutive_capture_failures, cancel_requested }
}

pub trait SurfaceLifecycle: Send + Sync {
    fn is_connected(&self) -> bool;
    fn connect(&self) -> Result<(), MaaError>;
    fn disconnect(&self);
    fn cancel_inflight(&self);
    fn clear_cancel(&self);
}

pub struct SurfaceSession {          // 核心托管的唯一设备对象
    info: SurfaceInfo,               // surface_id/provider/address/geometry{dpi}/capabilities
    frames: Arc<dyn FrameSource>,
    input: Arc<dyn InputSink>,
    supervisor: Arc<dyn Supervisor>,
    lifecycle: Arc<dyn SurfaceLifecycle>,
}

pub trait RuntimeProvider: Send + Sync {
    fn provider(&self) -> &'static str;               // "adb"
    fn discover(&self) -> Result<Vec<SurfaceTarget>, MaaError>;  // 只读，不触碰设备
    fn open(&self) -> Result<SurfaceSession, MaaError>;
    fn close(&self, session: &SurfaceSession) -> Result<(), MaaError>; // 默认仅 disconnect
}
```

说明：

- `SurfaceIo` 是 `FrameSource + InputSink + Supervisor` 的便捷 supertrait（blanket impl）。
  任务引擎的 `EngineContext.surface: SurfaceRef<'a>` 取 `&dyn SurfaceIo` 或旧 `&dyn Controller`，
  因此不再命名任何具体后端；`replay`/`mock` 测试通过 `SurfaceRef::from_controller` 零成本兼容。
- `SurfaceOpenRequest { provider?, address?, path?, options{..} }` 是 provider 无关的打开请求；
  `maa_controller::runtime_provider(&request)` 在改动 core 状态之前解析/校验 provider 与选项
  （例如 `touch_mode` 非法时仍与旧实现一样不改变 core 状态）。
- `SurfaceSession::from_controller` 把旧 `Controller` 适配成四个 facet（用于注入式 `MockController`、
  自定义测试控制器）；ADB 则直接实现 facet，不经过该适配器。
- `Supervisor` 对 ADB 如实报告：`window = {visibility: not_applicable, focus: not_applicable,
  minimized: null}`、`black_frame = null`（阶段 1 不做帧内容启发式），`frame_stalled` 由
  「已连接且最近成功帧年龄 ≥ 5 s」推导，`state` 由连接/取消/连续失败/停滞推导。
  PC 窗口等后端未来在实现 `Supervisor` 时填充可见性/焦点/最小化/黑帧字段，无需改上层。

## 4. ADB 迁移映射（阶段 1）

| 旧实现（`AdbController` / `core`） | 新位置 | 行为保持 |
| --- | --- | --- |
| `AdbController::capture`（PNG 校验/1280×720/计时/metrics） | `AdbController::capture_frame` → `AdbFrameSource::capture` + `FrameSource::health` | 代码原样搬迁；额外记录 last_success/last_frame_size/consecutive_failures 供 supervisor；`CaptureMetrics` 字段不变 |
| `AdbController::click/swipe`（clamp、minitouch/maatouch、fallback `adb shell input`） | `AdbController::tap` / `swipe_input` → `AdbInputSink::{tap,swipe}` | 完全一致；`Controller for AdbController` 委托到同一方法 |
| 连接/断开/取消 | `AdbLifecycle` → `SurfaceLifecycle`（`AdbController::{connect,disconnect,cancel_inflight,clear_cancel}` 原样） | `adb get-state == device`；取消仍 kill 子进程并拒绝后续调用直到 `clear_cancel` |
| 无监督信息 | `AdbSupervisor::supervise` → `AdbController::supervisor_report` | 新增只读诊断，不参与执行路径、不改变错误/时序 |
| core 直接构造 `AdbConfig/AdbController` | `SurfaceOpenRequest` → `maa_controller::runtime_provider` → `AdbRuntimeProvider::open()` | `adb_path/serial/touch_mode/minitouch_root` 解析与默认值（`MAA_ADB_PATH`/`MAA_MINITOUCH_ROOT`/`<resource>/minitouch`）不变；`provider` 缺省 `adb` |
| `Inner.active_controller: Arc<dyn Controller>` | `Inner.active_surface: Arc<SurfaceSession>` | 连接/断开/截图/observe/direct input/task start/stop/shutdown 都走 `SurfaceSession` facet |
| `RecordingController`（Policy+取消+落帧） | `RecordingSurface` 实现 `FrameSource`/`InputSink`/`Supervisor` | capability 名、policy 顺序、cancel 文案、frame 落盘/计时一致；`EngineContext.surface = SurfaceRef::from_surface(&recording)` |
| `core.connect` 返回值 | 仍返回 `{ok, backend, state, device, connection}`，**新增**只读 `surface` 对象 | 旧字段/类型不变；`backend` 仍为 `"adb"`/`"mock"`；`surface` 含 `surface_id/provider/address/geometry{width,height,dpi?}/capabilities`；`connection.config` 与日志仍保留 `adb_path` 字段 |

显式未迁移/未实现：

- `Controller` trait 与 `AdbController` 公共 API 保留（未删、未改签名），确保既有测试/外部调用兼容。
- 不做 PC Window Surface / WGC / 虚拟显示器 / 虚拟鼠标 / 驱动安装；不做 VideoSurface 与视频逆向；
  不实现多分辨率归一化，ADB 仍固定 1280×720；不新增 RPC 方法、不改变 `rpc.discover`、NodeTrace/schema。

## 5. 涉及文件

- 新增：`crates/maa-controller/src/surface.rs`（trait/类型/适配器 + 单测）；
  `docs/adr/ADR-006-runtime-surface.md`（本文件）。
- 修改：`crates/maa-controller/src/lib.rs`（模块/re-export、`runtime_provider`/`open_surface`、单测）；
  `crates/maa-controller/src/adb.rs`（facet 实现、`AdbRuntimeProvider`、健康字段）；
  `crates/maa-core/src/lib.rs`（`active_surface`、`RecordingSurface`、`core.connect` provider 请求/`surface` 字段、
  其余调用改用 Surface）；`crates/maa-task/src/lib.rs`（`EngineContext.surface: SurfaceRef`）；
  `crates/maa-task/tests/{engine,a3}.rs`、`crates/maa-replay/src/lib.rs`、`crates/maa-replay/tests/{golden,award_matrix}.rs`
  （构造改用 `SurfaceRef::from_controller`）；`crates/maa-cli/src/main.rs`（`connect --provider` 可选参数）；
  `crates/maa-core/tests/core_flow.rs`（`surface` 字段/校验顺序断言）；
  文档：`docs/protocol.md`、`docs/architecture.md`、`docs/README.md`、根 `README.md`（仅相应行更新）。
- **不修改**：`maa-vision`、OCR/模板匹配栈、`maa-types` schema 类型、`rpc.discover`、NodeTrace schema、
  Policy/control/diagnosis/automation 实现、`Cargo.lock`（未新增依赖）。

## 6. 风险与缓解

| 风险 | 说明 | 缓解 |
| --- | --- | --- |
| 行为回归（错误消息/状态机） | `core.connect` 失败路径、`touch_mode` 校验顺序、`direct_input_target` 锁顺序都敏感 | 先解析 provider 再改状态；状态/字段原样；离线 core/ipc/policy 测试 + 真机回归逐项对照 |
| 取消语义被抽象层打断 | `task.stop` 2 s 内必须打断 in-flight ADB 子进程 | `SurfaceLifecycle::cancel_inflight` 直达 `AdbController::cancel_inflight`（同一 `CancelToken`），`RecordingSurface` 不改变 cancel 检查顺序 |
| 适配器遮蔽差异 | 注入式 mock/replay 与 ADB 走不同 facet 实现 | 新增单测覆盖 `SurfaceSession::from_controller` 与 `AdbController::into_surface_session`；core 仅依赖 `SurfaceSession` 公共方法 |
| 监督字段误导上层 | ADB 无窗口概念，若伪造 visible/focused 会产生错误判断 | ADB 明确返回 `not_applicable`/`None`，`black_frame` 在阶段 1 不做启发式；仅有真实采集健康与停滞信号 |
| 未来多分辨率/DPI | 当前固定 1280×720，`SurfaceGeometry.dpi=None` | 本轮明确不做归一化；接口预留 geometry/dpi，后续单独设计并保留 1280×720 基线兼容 |
| 错误分类依赖文本 | `failure.rs` 通过 `adb`/`not_connected`/`capture` 等关键词分类，若改错误文案会影响诊断 | 本轮不改任何错误消息/reason_code；真机诊断回归验证 |

## 7. 验证与回滚

- 离线：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、
  `cargo test --workspace --locked --no-fail-fast`、`cargo run -q -p xtask -- schemas --check`、
  `validate-resource` / `ocr-eval` / `startup-coverage` / `m2-coverage`、GUI fmt/check/clippy/build、
  `node --check apps/desktop/src/main.js`（结果见提交说明/验收记录）。
- 真机：Win11 + MuMu 12 (`127.0.0.1:16384`, 1280×720) 真实 `maad` + Tauri/WebView2 回归
  StartUp/Award、暂停/恢复/停止、ADB 断线重连、关闭 GUI 继续任务、重开接回租约、`observe.screenshot`、
  trace 按 run 过滤与 `trace.jsonl` 一致、Policy 默认安全/auto_allow、kill switch、command_id 幂等、
  旧 epoch/旧 lease 拒绝；截图与结果保存在 `artifacts/windows-surface/`（gitignored，不含敏感文件）。
- 回滚：本轮为单独 commit，位于 `9958465` 之后；`git revert <commit>` 即可回到旧 `Controller` 路径
  （无持久化格式、无 schema、无 RPC 方法增删，回滚无数据迁移）。
## 8. P0-SEC 增量：Surface 最小兼容增量（2026-12-21）

为 P0 写一致性提供统一 Surface 语义，只增不改（旧数据/旧 trace 可缺省反序列化），不动默认 ADB 路径、不改 JSON-RPC 方法名/`rpc.discover` 必选字段、不改 OCR/视觉栈、固定 1280×720：

- **Frame 可选字段**（`maa-types/src/frame.rs`，`Frame` 与 `FrameInfo`）：`timebase`（默认 `monotonic`；预留 `media_pts`/`wall_clock` 给未来视频/云游戏表面）、`media_pts_ns`、`frame_index`（Surface 会话内单调帧序号，ADB 抓帧填充）、`dpi_scale`、`health_flags`（结构化健康标记，如 `black_frame`/`minimized`/`occluded`，未来 PC/窗口 Provider 填充）。
- **InputSink 结构化结果**（`maa-controller/src/surface.rs`）：`InputDispatchResult { status: InputDispatchStatus, detail? }`，`InputDispatchStatus = Accepted | Dropped | Unknown | PermissionDenied | Unsupported`，并提供 `from_legacy(Result<(), MaaError>)` 兼容映射；`SurfaceSession` 新增 `dispatch_tap/dispatch_swipe/dispatch_key`，ADB `AdbInputSink` 通过 `dispatch_*` 返回结构化结果；旧 `tap/swipe` 返回 `Result<(), MaaError>` 的行为保留（供 `Controller` 适配）。
- **SurfaceCapabilities 增量**：`writable`（默认 `true`）、`supports_background_input`（默认 `false`）、`timebase`（默认 `monotonic`）。只读 Surface（`SurfaceSession::read_only`）无 InputSink 且 `writable=false`，所有写操作显式返回 `Unsupported`（`surface_not_writable`），绝不静默丢弃。
- **坐标三层说明与校验**：① 1280×720 逻辑基准（资源/任务/JSON-RPC 坐标空间）↔ ② Surface 客户区物理像素（当前仍 1280×720，`Frame.width × Frame.height`；不做多分辨率归一化）↔ ③ 桌面全局坐标（仅未来 PC 窗口/显示器 Provider 映射）。`validate_surface_point` 要求有限且 `0 <= x < width`、`0 <= y < height`，越界/非有限点显式拒绝（`point_out_of_bounds` / `point_not_finite`，RPC 规范码 `ERR_COORDINATE_OUT_OF_BOUNDS`），不静默 clamp。
- **验证**：`crates/maa-controller/tests/p0_surface.rs` 3 项（只读 Surface 写 Unsupported、越界/非有限拒绝、旧 Frame/SurfaceCapabilities 默认反序列化兼容）；真机与离线 P0 写一致性证据见 [`../acceptance/p0-write-consistency.md`](../acceptance/p0-write-consistency.md)。
- **仍明确未实现**：PC Window Surface PoC 接入、WGC/虚拟显示器/虚拟 HID、IDD 驱动、VideoSurface/视频逆向、多分辨率归一化、Fight/Recruit/Mall/Infrast/肉鸽/Copilot/SSS。
