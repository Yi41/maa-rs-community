# MAA Rust 重写：修订版工程计划与架构设计

- 版本：v0.3（2026-12-17，补充 M0 启动前六项确认，见 §0.1）
- 依据：`MaaAssistantArknights/MaaAssistantArknights` `dev-v2` 分支快照
- 状态：历史计划文档（本文件成文于 M0 前，文中"待评审 / 只定方案"均为当时的写作状态；实际进度见 [`STATUS.md`](STATUS.md)、[`ROADMAP.md`](ROADMAP.md)）
- 仓库名：`maa-rs`（公开仓库 `Yi41/maa-rs-community`，默认分支 `main`）

## 0. 已确认的目标与边界

| 决策项 | 确认结果 | 本设计的落地方式 |
|---|---|---|
| 范围 | Rust 重写核心 + 新桌面客户端（优先 Tauri 2） | 核心独立为 `maad` 后台进程；首版 GUI 只做最小可用闭环 |
| 首版 GUI | 设备连接、任务选择、开始/停止、实时日志、基础设置 | 公告、更新器、复杂设置、多语言全部后置到 M4 |
| 兼容级别 | 协议兼容 + 新 Rust API | 复用任务 JSON、回调协议、`resource/` 目录；C ABI 仅作为可选验证层 |
| 原生库 | 允许 OpenCV / ONNX Runtime（`ort`） | 不强行纯 Rust 重写 CV/OCR，优先保证识别精度与资源复用 |
| 架构目标 | AI 可理解、可操控 | 强类型 + JSON Schema + 结构化决策轨迹 + 本地 JSON-RPC 控制接口 |
| 推进节奏 | 先修订计划与架构，再进入 M0 | M0 → M1 → M2 → M3 → M4，逐阶段验收 |

**非目标（M1 之前不做）**：WPF 页面 1:1 复刻、公告与更新器、托盘通知、多语言/主题、完整设置页、MaaFramework、网站与工具链、原版全部长尾任务。

## 0.1 v0.3 补充确认（M0 启动前，生效）

### A. OCR 模型版本与 MaaTestSet 子集规则（对应确认 1）

**快照锁定**：M0 使用 `MaaAssistantArknights` `dev-v2` 提交 `bf524a20b2c1028940f9fa00aeb46e11de65bde9` 的 `resource/`；MaaTestSet 锁定提交 `dfb2238c3882a396026d9963e0b5c6fcc6c858c4`。两者记录在 `maa-rs/resource.lock`，升级只改锁文件并重跑校验。

**M0 对比使用的 PP-OCR 模型（与当前 resource/ 完全一致，上游已是 PP-OCRv6 + ONNX Runtime）**：

| 用途 | 文件（相对 `resource/`） | 版本清单 `version.txt` | 校验值 |
|---|---|---|---|
| 文本检测 | `PaddleOCR/det/inference.onnx` | `PP-OCRv6_small_det_infer` | — |
| 文本识别 | `PaddleOCR/rec/inference.onnx` | `PP-OCRv6_small_rec_infer` | ONNX SHA-256 `f9439bc49866e39c5403dd73f6807cf1d19800a0c25ef014b4786d39c6bc34e2` |
| 识别字典 | `PaddleOCR/rec/keys.txt` | 同上 | Dictionary SHA-256 `b5f2bfe2bdd9448429e3e82b51c789775d9b42f2403d082b00662eb77e401c5d`；来源 PaddleOCR 提交 `b03f464…`，保留字面撇号与表意空格 |
| OCR 配置 | `ocr_config.json` | `{"equivalence_classes": []}` | — |

- `maa-resource` 在加载/校验时按 `version.txt` 复核 rec ONNX 与字典的 SHA-256，不一致直接报 `ModelDigestMismatch`，禁止静默换模型。
- 推理运行时：`ort` 2.0.0-rc.15 自带 ONNX Runtime 1.31.0（ort-sys `dist.tsv` 固定 `ms@1.31.0`）；本机 Python `onnxruntime` 1.31.1 仅用于开发期探针，不作为验收 oracle。
- `resource/PaddleCharOCR/rec/*`（`PP-OCRv6_small_rec` 的 ASCII 特化微调版，ONNX SHA-256 `27547490…`）**不在 M0 使用**，仅被 `resource.info` 统计。

**MaaTestSet 子集与 98% 门槛的可复现规则**：

1. 语料全集：`depot/screenshots/zh_cn/`（24 张）与 `drops/screenshots/zh_cn/`（54 张），只取 1280×720 的 PNG；按文件 SHA-256 升序排序，取前 24 张作为 M0 子集（脚本 `cargo xtask ocr-fixtures` 固定生成，写入 `testdata/ocr_subset.json`，含 testset commit、每张图的相对路径与 SHA-256）。
2. 标注对象是**文字行区域**：在 1280×720 原图坐标中取单个文本行的矩形（高 24–72 px、宽 ≤ 900 px，覆盖可辨认的 UI 文本：数字、拉丁字母、中文），排除图标、模糊与重复区域；目标 ≥ 50 个区域（本子集 ≥ 20 张图、≥ 50 行）。
3. 标注文件 `testdata/ocr_golden.json` 冻结：`testset_commit`、`resource_commit`、图片路径与 SHA-256、`regions[{id, rect, expected_raw, expected_norm}]`、标注人/日期、脚本版本。标注规则：只录肉眼可确认的文本；同一文本不得重复标注。
4. 比较规则（固定、与实现无关）：对识别结果与 `expected_raw` 均先做 Unicode NFKC 归一化 → 去掉所有空白字符 → 大小写敏感地全串相等，结果记为 `expected_norm`；每个区域输出 `pred_raw`、`normalized`、`matched`。
5. 门槛：`matched / total ≥ 0.98`（50 个区域即至多错 1 个）。验收命令固定为 `cargo xtask ocr-eval --testset vendor/MaaTestSet --golden testdata/ocr_golden.json`，输出逐区域明细与汇总；任何 golden 或规则变更须在 `docs/acceptance/` 留记录并重跑全量。
6. 管线：门槛只评“裁剪行区域 → PP-OCR rec”的识别正确率；另设非门槛冒烟用例：3 张完整截图跑 det+rec，要求不崩溃、至少检出一行且矩形落于图像内、耗时被记录。这样 98% 的统计口径清晰可复现。

### B. daemon 降级语义（对应确认 2）

| 场景 | 定义行为 | 验收方式（M1 Suite B） |
|---|---|---|
| daemon 启动失败（配置/resource 校验失败、端口或锁占用、内部错误） | `maad` 退出码：`2`=ValidationFailed、`3`=AlreadyRunning/端口占用、`4`=Internal；stderr 输出单行结构化 JSON 错误并写 `<runtime>/maa-rs/last_error.json`。GUI 拉起 sidecar 后最多等待 10 s（100 ms 轮询发现文件）：子进程退出即显示错误页（退出码、stderr 末 20 行、日志路径、“重试”按钮），不进入“已连接”，不无限转圈 | 注入坏 resource 路径 / 占用发现文件 / 伪造已退出 pid，GUI 均显示错误页且可重试 |
| 过期发现文件 | 启动时若 `daemon.json` 存在：先 connect+`system.ping`（1 s 超时）；探测失败视为过期并删除后继续启动；探测成功时 GUI 直接附加、手动 `maad` 返回退出码 3（`--replace` 可接管） | 伪造过期文件可正常启动；存活 daemon 时第二个 `maad` 退出码 3 |
| 设备断开（空闲态） | 发 `connection.changed{state:"disconnected"}`；`core.status.state → error`，`last_error=DeviceError(retriable=true)`；队列保留；GUI 顶部横幅提示并提供“重新连接”按钮 | 断开后状态/横幅正确；重连后恢复 `connected` |
| 设备断开（运行中） | 当前截图/触控操作失败即中止本次 run：`run.finished{status:"failed", error:{maa_code:"DeviceError", retriable:true}}`；`NodeTrace` 记录出错节点与动作结果；队列保留；`state → error`；M1 不做自动重连 | 运行中断开 ADB：5 s 内进入 `error`，run 状态 failed，trace 可读到失败节点 |
| 运行中 `core.disconnect` | 等价于先 `task.stop` 再断开：`run.finished(status:"stopped")` → 断开 → `idle`，状态可确定复现 | 调用后 2 s 内 `idle`，事件顺序为 stopped→disconnected→state |
| GUI 关闭（运行中） | 默认 `daemon.keep_alive_on_gui_exit=true`：daemon 与 run 不受影响；GUI 只是客户端 | 杀 GUI 进程后任务继续完成，trace 完整 |
| GUI 重开 | 读发现文件 → 附加 → `core.status` → `events.subscribe{since_seq: status.seq}` 补发事件 → 渲染当前节点、队列、最近日志与 trace；窗口就绪后 ≤ 1 s 恢复显示 | 重开后状态、当前节点与最近 trace 和关闭前一致 |
| GUI 关闭期间 daemon 退出 | GUI 重开发现探测失败：显示“daemon 未运行”错误页与“启动”按钮，不崩溃 | 杀掉 daemon 后重开 GUI 验证 |

**M1 验收拆成两套独立判定**：Suite A「StartUp 识别链路」使用测试脚本预启动且全程不重启的 daemon、GUI 全程不关，只判识别/动作/轨迹/时延/CLI 等价与 AI 可读性；Suite B「进程与降级」判本节场景表与暂停/停止控制语义。两套分别出报告，B 的进程管理问题不得污染或掩盖 A 对识别链路的结论。

### C. AI 可操控硬标准（对应确认 3，M1 验收第 8 条）

- 外部 AI 客户端在**不读源码、不读 GUI 日志、不订阅事件流**的前提下，仅调用一次 `trace.query`（或 `trace.last`）拿到某次 `StartUp` run 的 `NodeTrace` JSON，必须正确回答三问：**哪一步失败**（节点名 + attempt）、**分支原因**（`reason_code` 与依据/候选求值）、**动作结果**（`ok`/错误信息）。
- 冻结用例：`testdata/fault_runs/startup_fail_trace.json`（由同一套引擎与真实 trace 结构产生、故障注入的 StartUp 失败 run）。评测流程：把 trace JSON 与固定问答题面交给一个全新 AI 会话（无仓库访问），答案按 `{failed_node, attempt, reason_code, action_result}` 结构比对 ground truth，3/3 命中为通过；真实设备上的失败运行（如断开 ADB/画面异常）有则加测，同样记分。过程与原始问答存档 `docs/acceptance/m1-ai-trace-qa.md`。
- 配套约束：`reason_code` 为稳定枚举，`candidates` 必须列出被否候选及原因，`action` 必须带 `ok` 与错误上下文——否则视为 trace 不合格而非评测失败。

### D. Tauri WebView2 打包策略（对应确认 4，ADR-001）

- 决策：M4 默认安装器采用 **`embedBootstrapper`**（Tauri 2 `bundle.windows.webviewInstallMode`），即安装包内置 WebView2 Bootstrapper，目标机缺少运行时且联网时自动安装；Windows 11 与已更新的 Windows 10 通常无需联网。另保留 `offlineInstaller` 作为离线完整包的备选变体，M4 实测后定最终取舍。
- 记录：本条仅作决策留档，不阻塞 M0/M1；M1 验收机为已装 WebView2 的 Windows 环境。

### E. CV / 推理依赖与并发（对应确认 5）

- **版本锁定**：`opencv = "=0.102.0"`（`default-features = false`，M0 只启 `imgproc`，`core` 为必需基础模块；crate MSRV 1.88，支持 OpenCV 3.4/4/5 分支）；`ort = "=2.0.0-rc.15"`（workspace 用默认 features：`api-31`、`download-binaries`、`copy-dylibs`、`ndarray`；crate MSRV 1.92；内置 ONNX Runtime 1.31.0）。workspace `rust-version = "1.92"`，CI 同时跑 MSRV 1.92 与最新 stable；`ort` 为预发布版本，升级必须重跑全部视觉 golden。
- **本地（Ubuntu 22.04 / glibc 2.35）链接实测**：`ort-sys` 默认下载的静态库要求 glibc ≥ 2.38 / GCC 13，本机链接报 `__isoc23_strtoull`、`_M_replace_cold` 未定义。M0 采用**动态链接**绕过：把 Python wheel 的 `libonnxruntime.so.1.31.1` + `libonnxruntime_providers_shared.so` 放到 `maa-rs/vendor/onnxruntime/lib/` 并建 `libonnxruntime.so` / `.so.1` 符号链接，设置 `ORT_LIB_LOCATION`（相对路径）、`ORT_PREFER_DYNAMIC_LINK=1`、`LD_LIBRARY_PATH`。该配置**不随仓库提交**（仓库只保存模板 `maa-rs/config/ort-linux-glibc235.toml`，`.cargo/` 已 gitignore；需要时 `cp config/ort-linux-glibc235.toml .cargo/config.toml`），以免 Windows 构建继承 Linux 动态链接环境。Windows 上直接用默认 `download-binaries` 静态链接（预期：`ort-sys` 从官方 CDN 下载 ONNX Runtime 1.31.0 Windows 预编译包并静态链接，`copy-dylibs` 把运行时 DLL 复制到测试/可执行产物旁；**该链路已在 Windows 本机与 GitHub Actions CI 实测通过，见 [`STATUS.md`](STATUS.md)**）；该 vendor 目录已 gitignore。
- **OpenCV 库版本**：目标与 oracle 统一为 4.11.x（本机 `cv2` oracle 为 4.11.0；Windows 发布包固定 4.11.x DLL）。开发虚拟机 apt 提供 4.5.4，落在 opencv crate 支持的 4.x 分支内；跨小版本模板匹配分数差按 ≤ 1e-3 容差验收，命中矩形要求完全一致。
- **并发 session 设计**：
  - ORT 环境进程内只初始化一次（`OnceLock`）；`OcrEngine` 持有 det/rec 两个 `Session` 与字典，创建一次、全进程共享（`Arc<OcrEngine>`）。**实测 `ort 2.0.0-rc.15` 的 `Session::run(&mut self)` 需要可变借用**，并非 `&self`：M0 实现为每个模型一个 `Mutex<Session>`（det、rec 各自独立锁，det 与 rec 不互相阻塞），并发度由 `ocr.max_concurrency` 在调用侧（M1 Core）限流；绝不每帧新建 session。
  - 所有 CPU 推理与模板匹配都放在阻塞线程池（`spawn_blocking`，M1 接入）或同步调用方线程，不占用 async 运行时 worker；`ocr.max_concurrency` 默认 1（信号量限流，防 CPU 过载）、`vision.max_concurrency` 默认 2；session 选项：`intra_threads = clamp(物理核数, 1, 4)`（M0 实现 `max(1, 物理核数 - 1)` 且上限 4，2 核机实测 1–4 均可），`inter_threads = 1`，图优化级别 `Level3`。
  - 模板图按规范路径懒加载进 `Arc<TemplateImage>` 缓存，单次匹配各用独立 `Mat`，不共享可变状态；模型加载失败返回 `ModelLoadFailed`，不静默回退。
  - DirectML 执行提供者作为 Windows 可选 Cargo feature 后置（不在 M0）。

### F. M0 资源与模型复用边界（对应确认 6）

| 范围 | 内容 |
|---|---|
| **M0 直接复用** | ① `resource/tasks/**/*.json` 全部：解析、CN 基础 + `global/<variant>` 覆盖合并、schema 校验、`next`/`sub` 引用与模板存在性交叉检查、`resource.resolve_task` 查询（**不执行**线上任务链，唯一执行的是 `testdata/` 的 fixture 链）；② `resource/template/**/*.png`：建模板索引，模板匹配测试用真实模板；③ `resource/PaddleOCR/{det,rec}/inference.onnx`、`rec/keys.txt`、`det|rec/version.txt`、`resource/ocr_config.json`：加载并推理；④ `global/<variant>/resource/**` 内上述任务的覆盖（M0 至少验证 `YoStarEN` 与 `txwy` 之一）；⑤ `tasks/hotfix/*.json` 作为合并层读取；⑥ 模板解析规则：`template` 缺省取“任务名 + `.png`”，支持相对 `template/` 路径或唯一 basename。 |
| **M0 明确不支持**（不加载、不推理、不承诺语义校验深度，`resource.info` 仅计数） | `PaddleCharOCR/**`（ASCII 特化模型）；`resource/onnx/*.onnx`（`BlackFlow_corridor_net`、`deploy_direction_cls`、`operators_det`、`skill_ready_cls`）；`resource/copilot/**`、`resource/roguelike/**`、`resource/custom_infrast/**`、`resource/stronghold_protocol/**`、`resource/Arknights-Tile-Pos/**`、`resource/arps/**`、`resource/minitouch/**`、`resource/platform_diff/**`、`resource/stronghold_protocol` 等数据语义；`resource_android/**`；`interface.json`、`package-definition.json`。 |
| **M0 引擎/视觉不执行的字段与算法**（可被 schema 接受并保留，但不运行） | `FeatureMatch`、`HSVCount`/`RGBCount`/`colorScales`/`pureColor`/`colorWithClose`/`nmsDistance`、`OcrDetect` 的 `withoutDet`/`isAscii`/`orderBy`/`useRaw`/`binThreshold`、`JustReturn`+`Input`、`swipe` 相关、表达式与 `sub`、`preWaitFreezes`/`postWaitFreezes`、`reduceOtherTimes`、`cache`、`maskRange`。M0 运行期支持：`MatchTemplate`（仅 `method=Ccoeff`、`templThreshold` 数值、`template` 单/列表、`roi` 1280×720 缩放）、`OcrDetect`（默认 det+rec、`text` 任一命中、默认子串匹配）、`JustReturn`；动作 `ClickSelf`/`ClickRect`/`DoNothing`/`Stop`。 |

## 1. 总体架构

### 1.1 运行形态：Core 作为独立守护进程

核心不嵌入 GUI，而是以一个每用户唯一的守护进程 `maad` 运行，GUI、CLI、外部 AI/脚本是平等的 IPC 客户端：

```
┌──────────────────────┐   ┌────────────┐   ┌──────────────────────┐
│ apps/desktop (Tauri) │   │  maa (CLI) │   │ 外部 AI / 自动化脚本 │
└──────────┬───────────┘   └─────┬──────┘   └──────────┬───────────┘
           │   JSON-RPC 2.0 (WebSocket / stdio)        │
           └───────────────┬─────┴─────────────────────┘
                    ┌──────┴───────┐
                    │  maa-daemon  │  maad（唯一状态写入者）
                    └──────┬───────┘
                    ┌──────┴───────┐
                    │   maa-core   │  门面：状态机/任务队列/事件总线/Trace/配置
                    └──┬────┬───┬──┘
              ┌────────┘    │   └─────────┐
        ┌─────┴────┐  ┌────┴─────┐  ┌────┴─────────┐
        │ maa-task │  │maa-resrc │  │ maa-controller│
        └─────┬────┘  └────┬─────┘  └──────────────┘
        ┌─────┴────┐  ┌────┴─────┐
        │maa-vision│  │ maa-types│ ← maa-schema / maa-ipc 共用
        └──────────┘  └──────────┘
```

- **`maad`**：持有 resource、控制器、任务队列、事件总线、Trace/Artifact 存储、日志与配置。同时提供两种传输：回环 WebSocket（默认）与 stdio（供 CLI/Agent 作为子进程拉起）。启动后写发现文件供客户端接入。
- **桌面客户端**：Tauri 2 应用，Rust 侧持有 IPC 客户端并负责拉起/复用 `maad`（sidecar）；WebView 只与 Tauri 命令和事件交互，不直接连 WebSocket、不接触 token。GUI 退出不打断任务（daemon 默认常驻，可在设置中改为随 GUI 退出）。
- **`maa` CLI**：同一套 RPC 的命令行映射，所有子命令支持 `--json`。既是调试工具，也是 AI 的第一驱动面。
- **AI / 脚本**：读取发现文件 → 建立 WS 连接 → `rpc.discover` 自描述 → 调用方法、订阅事件、查询轨迹。

### 1.2 设计原则

1. **核心不依赖界面与传输**：`maa-core` 及以下 crate 不依赖 Tauri、不依赖具体 IPC 传输；`maad` 只做装配。
2. **协议即类型**：所有跨边界数据（任务节点、事件、轨迹、配置、RPC 参数与结果）在 `maa-types` / `maa-ipc` 用 serde 强类型定义，并由 `schemars` 生成 JSON Schema 入库为 `schemas/`。
3. **决策可解释**：视觉原语返回结构化证据（分数、阈值、矩形、OCR 文本与置信度、备选项）；引擎把每次节点判定的观察、决策、动作合成一条 `NodeTrace`。
4. **资源只读复用**：`resource/` 不修改、不迁移格式；加载器按原版语义合并出“有效视图”，并可通过 RPC 查询。
5. **状态单一写入者**：只有 `maad` 内的 `maa-core` 修改运行状态，客户端不保存权威状态，随时可用 `core.status` 对账。
6. **错误可诊断**：所有错误带稳定 `maa_code`、分类、是否可重试、上下文，便于 AI 判断下一步。

## 2. Crate 划分

### 2.1 Workspace 布局

```
maa-rs/
├── Cargo.toml                 # [workspace]，所有内部 crate publish = false
├── crates/
│   ├── maa-types/             # 数据模型与协议类型（serde + schemars）
│   ├── maa-schema/            # JSON Schema 生成与校验
│   ├── maa-resource/          # resource/ 加载、合并、定位、交叉引用校验
│   ├── maa-vision/            # 识别原语（OpenCV 模板匹配 + ort PP-OCR）
│   ├── maa-controller/        # Runtime Surface（ADR-006）+ 控制器 trait + ADB/Mock 后端
│   ├── maa-task/              # ProcessTask 引擎、Task trait、决策轨迹
│   ├── maa-core/              # 门面：生命周期、任务队列、事件总线、存储
│   ├── maa-ipc/               # JSON-RPC 2.0 协议类型、服务端、客户端
│   ├── maa-daemon/            # bin: maad
│   ├── maa-cli/               # bin: maa
│   └── maa-cabi/              # 可选 cdylib：C ABI 兼容层（默认不构建）
├── apps/desktop/              # Tauri 2 应用（src-tauri/ + 前端 src/）
├── schemas/                   # 生成产物：task-node / event / trace / config / rpc 等
├── testdata/                  # 离线 fixture、golden 标注、测试用任务链
├── docs/                      # 架构、协议、ai/quickstart.md、toolchain.md
└── xtask/                     # schemas 生成与校验、fixture 工具、CI 辅助
```

### 2.2 各 crate 职责

| Crate | 职责与关键内容 | 主要依赖 | M0 交付状态 |
|---|---|---|---|
| `maa-types` | ID 与几何类型；`TaskNode` 及任务参数强类型；事件、`NodeTrace`、错误分类；旧回调消息类型 | serde、serde_json、schemars、thiserror | 完整定义并通过 schema 生成 |
| `maa-schema` | 生成 `schemas/*.json` 与 OpenRPC 风格清单；校验任务 JSON 与 resource（含负例报告） | maa-types、jsonschema | 完整，`cargo xtask schemas --check` 稳定 |
| `maa-resource` | resource 根目录加载；CN 基础 + `global/<variant>` 覆盖合并；模板/OCR 模型定位；任务节点解析与交叉引用校验；开发期热重载 | maa-types、maa-schema | 完整，可加载官方快照 |
| `maa-vision` | `RecognizeResult` 可解释结果；模板匹配（`Ccoeff` 等，mask/阈值/ROI 缩放）；PP-OCR（检测+识别，经 `ort` 加载 resource 内 ONNX 模型）；特征匹配等后续扩展 | maa-types、opencv、ort、image | 范围完整（模板匹配 + OCR） |
| `maa-controller` | Runtime Surface（ADR-006）：`RuntimeProvider`（发现/打开/关闭、默认 ADB）、`SurfaceSession` 托管对象、`FrameSource`、`InputSink`、`Supervisor`、`SurfaceLifecycle`；兼容保留 `Controller` trait、`MockController`、`AdbController`（adb 连接、1280×720 截图、minitouch/maatouch 触控可回退 `adb shell input`） | maa-types、serde、image | 阶段 1：ADB 已迁入 Surface，Mock/注入控制器经适配器；PC 窗口/视频等后端未实现 |
| `maa-task` | `ProcessTask` 引擎：`next` 条件求值、动作、重试/超时、暂停/停止；`Task` trait 与任务注册表；事件与 `NodeTrace` 产出 | maa-types、maa-resource、maa-vision、maa-controller | 最小内核，用 fixture 帧 + Mock 控制器跑通 3 节点测试链 |
| `maa-core` | 门面：状态机、任务队列、`Run` 生命周期、事件总线（带 `seq`）、`TraceStore`/`ArtifactStore`（帧环形缓冲）、配置、日志与日志环形缓冲 | 以上全部 | 骨架 + Mock 端到端跑通 |
| `maa-ipc` | JSON-RPC 2.0：请求/响应/通知帧；方法参数与结果 DTO；WebSocket 服务端/客户端；stdio NDJSON 传输；发现文件读写 | maa-types、tokio、tokio-tungstenite | 骨架：ping/status/discover 可用 |
| `maa-daemon` | 装配 core 与 ipc；解析启动参数；写发现文件；单实例检测；stdio / ws 两种模式 | maa-core、maa-ipc | 骨架可运行 |
| `maa-cli` | 面向人与 AI 的命令行；`--json` 输出；`events --follow`、`trace`、`frame` 等 | maa-ipc | `maa status/json` 可用 |
| `maa-cabi` | 导出 `include/AsstCaller.h` 的 C ABI，映射到 `maa-core`，旧回调经投影层输出；仅用于与原版并行验证 | maa-core | 不实现（M2 可选） |
| `xtask` | schema 生成/校验、fixture 与 golden 管理 | maa-schema 等 | 可用 |
| `apps/desktop` | Tauri 2：Rust 侧 IPC 客户端与 sidecar 生命周期，前端最小页面 | maa-ipc | 外壳 + 状态栏显示真实 daemon 状态 |

### 2.3 依赖规则

- 依赖单向：`maa-types` →（`maa-schema` / `maa-resource` / `maa-vision` / `maa-controller`）→ `maa-task` → `maa-core` →（`maa-daemon` / `maa-cabi`）；`maa-ipc` 只依赖 `maa-types`，`maa-schema` 允许依赖 `maa-ipc` 以生成 RPC 清单。
- Tauri、WebView、`maad` 可执行文件、stdio/WS 传输都不出现在 `maa-core` 及以下 crate 中。
- `maa-vision` 不依赖 resource 文件布局（模型与模板路径由调用方注入），可脱离游戏资源做纯算法单测；`maa-task` 只依赖统一 Surface（`SurfaceRef`），不依赖具体 ADB 实现，因此离线测试全部可用 Mock。
- 原生依赖集中在 `maa-vision`：`opencv`（系统 OpenCV 4.x，版本记录在 `docs/toolchain.md`）、`ort`（ONNX Runtime，CPU 优先；DirectML 等执行提供者后置为可选特性）。不引入 FastDeploy、ncnn。

## 3. 协议、Schema 与决策轨迹（AI 可理解的基础）

### 3.1 `resource/` 兼容

- 以只读方式引用官方 `resource/`（git submodule 或本地路径配置）；快照 commit 写入 `resource.lock`，升级资源只改锁文件并重跑校验。
- 加载语义对齐原版：CN 基础 → `global/<Client>/resource` 覆盖（`YoStarEN` / `YoStarJP` / `YoStarKR` / `txwy` 等枚举）；任务 JSON 合并、`baseTask` 继承、`hotfix/ocr_replace`、模板按 `template/` 递归查找、缺省模板名取任务名的规则。
- 不修改 resource 文件；`resource.resolve_task` 返回合并后的“有效任务节点视图”，AI 可据此审查某条链实际生效的定义。

### 3.2 任务 JSON：强类型 + 校验 + Schema

- `maa-types::task::TaskNode` 按 `docs/zh-cn/protocol/task-schema.md` 建模：`algorithm`、`action`、`next`、`roi`、`template`、`templThreshold`、`method`、`maskRange`、`text`、`ocrReplace`、`maxTimes`、`exceededNext`、`onErrorNext`、`preDelay`、`postDelay`、`rectMove`、`specificRect`、`sub` 等；未识别字段保留在 `extra` 映射中，保证对上游新增字段宽容并给出告警。
- 校验分三层，统一返回 `ValidationReport { errors[], warnings[], stats }`（每项带文件与 JSON path）：
  1. 语法解析；
  2. JSON Schema（由 `schemars` 生成，入库 `schemas/task-node.schema.json`，同时可供编辑器与 AI 使用）；
  3. 语义检查：`next`/`sub` 引用存在、模板文件存在、重名节点、虚任务（`#` 型）规则、`JustReturn` 位置等。
- 任务参数（`AsstAppendTask(type, params)` 的 params）同样强类型化，生成 `schemas/task-params.schema.json`（按任务类型 `oneOf`）。`task.catalog` 把每种任务的可支持状态与参数 schema 暴露给 GUI/AI，是“能力清单”的单一事实来源。

### 3.3 事件模型与旧回调

新事件为超集；旧回调作为投影层保留，供 `maa-cabi` 与兼容测试使用。

事件信封（JSON-RPC 通知 `event` 的 `params`）：

```json
{
  "seq": 1042,
  "ts": "2026-12-17T15:42:10.123Z",
  "kind": "node.trace",
  "run_id": "r_01JC8X2Q9Z",
  "task_id": 1,
  "data": {}
}
```

事件类型（`kind`）：

| kind | 触发时机 | 关键字段 |
|---|---|---|
| `state.changed` | 核心状态机迁移 | `from`、`to` |
| `connection.changed` | 设备连接状态变化 | `state`、`address`、`device` |
| `run.started` / `run.finished` | 一次任务队列运行开始/结束 | `run_id`、`status`（success/failed/stopped）、`error` |
| `task.started` / `task.finished` | 单个任务开始/结束 | `task_id`、`task_type`、`status`、`reason` |
| `task.paused` / `task.resumed` | 暂停/恢复生效 | `task_id`、`node` |
| `node.entered` | 进入某个任务节点的一次尝试 | `node`、`attempt` |
| `node.trace` | 一次节点判定完成（观察+决策+动作） | 完整 `NodeTrace`（见 3.4） |
| `log` | 日志记录（也可走独立 `log` 通知流） | `level`、`target`、`message`、`fields` |

- `seq` 在 daemon 生命周期内单调递增，事件环形缓冲保留最近 N 条，`events.subscribe` 带 `since_seq` 可补发，断线重连不丢状态。
- 旧回调投影：把 `run/task/node` 事件映射回原版 `what/why/details`（如 `TaskChainStart`、`TaskChainCompleted`、`SubTaskStart`、`SubTaskCompleted`、`SubTaskError`、`SubTaskExtraInfo`、`TaskChainError`、`TaskChainStopped`、`AllTasksCompleted`），字段约束生成 `schemas/legacy-callback.schema.json`。

### 3.4 决策轨迹 `NodeTrace`

每次“节点的一次尝试”产出一条 `NodeTrace`，实时经 `node.trace` 事件推送，同时追加写入 `runs/<run_id>/trace.jsonl`：

```json
{
  "seq": 1042,
  "ts": "2026-12-17T15:42:10.123Z",
  "run_id": "r_01JC8X2Q9Z",
  "task_id": 1,
  "task_type": "StartUp",
  "chain": "StartUp",
  "node": "StartUp@StartButton",
  "attempt": 2,
  "frame_id": "f_7c1a2b",
  "observation": {
    "algorithm": "MatchTemplate",
    "roi": [560, 300, 400, 140],
    "params": {"templates": ["StartUp/StartButton.png"], "threshold": 0.8, "method": "Ccoeff"},
    "result": {
      "matched": true,
      "score": 0.934,
      "threshold": 0.8,
      "rect": [642, 351, 172, 52],
      "ocr": null,
      "alternatives": []
    },
    "elapsed_ms": 3.8
  },
  "decision": {
    "outcome": "matched",
    "reason_code": "matched",
    "reason": "candidate 0 matched: StartUp/StartButton.png score 0.934 >= 0.8",
    "next": "StartUp@ClickStart",
    "candidates": [
      {"index": 0, "target": "StartUp@ClickStart", "matched": true, "score": 0.934},
      {"index": 1, "target": "StartUp@CloseAd", "matched": false, "reason": "score_below_threshold"}
    ]
  },
  "action": {"kind": "ClickSelf", "point": [728, 377], "ok": true, "elapsed_ms": 18.0}
}
```

- `observation.result` 对 OCR 给出 `ocr: {text, confidence, regions: [{text, score, rect}]}`；模板匹配给出分数、阈值、命中矩形与备选项。
- `decision.reason_code` 为稳定枚举（如 `matched`、`score_below_threshold`、`ocr_mismatch`、`timeout_no_next_matched`、`max_times_exceeded`、`condition_error`），`reason` 是给人看的一句话；`candidates` 记录 `next` 列表中每一项的求值结果。
- 动作失败、异常、等待 `postDelay`/`preWaitFreezes` 的耗时也进入记录，AI 无需读日志即可定位“为什么走了这一步”。

### 3.5 帧与产物

- `FrameStore` 环形缓冲（默认保留最近 32 帧，可配置）保存 `Frame { id, width, height, captured_at, pixel data }`；轨迹只引用 `frame_id`，不内嵌图片。
- 运行产物目录：`<state_dir>/runs/<run_id>/trace.jsonl`；可选 `frames/`（开启全量留存时）与 `screenshots/`（失败现场截图）。保留策略由配置控制。
- `frame.get` 支持按 `frame_id` 取整帧或指定 `roi` 裁剪，返回 `base64` 或落盘路径，供 AI 做视觉诊断。

### 3.6 配置 Schema

`CoreConfig` 为强类型（TOML 或 JSON 文件），包含：resource 根路径与客户端变体、日志级别、trace 与帧留存策略、连接配置档案、daemon 行为（是否随 GUI 退出等）。生成 `schemas/config.schema.json`，`config.patch` 先校验后生效。

## 4. 控制接口设计（`maad`，JSON-RPC 2.0）

### 4.1 传输、发现与鉴权

- **WebSocket（默认）**：仅绑定 `127.0.0.1` 临时端口；握手请求头 `Authorization: Bearer <token>`（由 Rust/Python 客户端设置，浏览器不直连）。
- **stdio**：`maad --stdio`，stdout 只输出 NDJSON 的 JSON-RPC 帧，日志走 stderr；适合 CLI 与 Agent 作为子进程拉起。
- **发现文件**：启动后写入平台运行时目录（Linux `$XDG_RUNTIME_DIR/maa-rs/`，Windows `%LOCALAPPDATA%\maa-rs\`），权限 0600；可用环境变量 `MAA_RS_DAEMON` 指定路径：

```json
{
  "schema_version": 1,
  "pid": 48210,
  "version": "0.1.0",
  "protocol_version": 1,
  "ws_url": "ws://127.0.0.1:51423/rpc",
  "token": "<64 位随机十六进制>",
  "started_at": "2026-12-17T15:40:00Z"
}
```

- 默认每用户一个 daemon：新进程发现存活实例时默认退出并提示复用（`--replace` 可接管）；GUI 发现已有实例就直接附加，因此“AI 先拉起、GUI 后打开”和“GUI 先拉起、AI 接入”都成立。

### 4.2 协议约定与错误

- JSON-RPC 2.0，不支持批量请求；请求/响应之外，服务端主动推送 `event` 与 `log` 两种通知。
- 错误对象的 `data` 固定包含 `{ "maa_code": "...", "category": "...", "retriable": true|false, "context": {...} }`；常用 `maa_code`：`InvalidState`、`NotConnected`、`Busy`、`NotFound`、`ValidationFailed`、`Timeout`、`DeviceError`、`Internal`。
- 每个方法的结果都对应 `schemas/rpc.schema.json` 中的定义；`rpc.discover` 返回 `protocol_version`、方法清单（参数/结果 schema 引用）与内嵌 schema，AI 可先自描述再调用。

### 4.3 方法表

| 方法 | 参数 → 结果（摘要） | 引入阶段 |
|---|---|---|
| `system.ping` | `{}` → `{version, uptime_ms}` | M0 |
| `rpc.discover` | `{}` → `{protocol_version, methods[], schemas{}}` | M0 |
| `core.status` | `{}` → `{state, connection, queue, current_run, seq, last_error?}` | M0 |
| `resource.info` | `{}` → `{root, client_variant, node_count, template_count, validated}` | M0 |
| `resource.validate` | `{root?}` → `ValidationReport` | M0 |
| `resource.resolve_task` | `{name, kind?}` → 合并后的有效任务节点视图 | M0 |
| `task.catalog` | `{}` → `[{type, implemented, params_schema}]` | M0 |
| `events.subscribe` / `events.unsubscribe` | `{kinds?, since_seq?}` → `{subscribed, replay_from}` | M0 骨架 / M1 完整 |
| `core.connect` | `{adb_path?, address, config}` → `{device}` | M1 |
| `core.disconnect` | `{}` → `{}` | M1 |
| `core.screenshot` | `{}` → `{frame_id, width, height, captured_at}` | M1 |
| `task.append` / `task.update` / `task.remove` | `{type, params}` / `{task_id, params}` / `{task_id}` | M1 |
| `task.list` | `{}` → `[TaskEntry]` | M1 |
| `task.start` | `{}` → `{run_id}` | M1 |
| `task.pause` / `task.resume` / `task.stop` | `{}` → `{}` | M1 |
| `trace.query` | `{run_id?, task_id?, node?, since_seq?, limit?}` → `[NodeTrace]` | M1 |
| `trace.last` | `{limit?}` → `[NodeTrace]` | M1 |
| `frame.get` | `{frame_id, roi?, encoding: "png", delivery: "base64"\|"file"}` → `{bytes_base64? file?}` | M1 |
| `log.query` | `{since_seq?, level?, limit?}` → `[LogRecord]` | M1 |
| `config.get` / `config.patch` | `{}` / `{patch}` → `Config` | M1 |
| `daemon.shutdown` | `{}` → `{}`（仅回环 + token） | M1 |

### 4.4 订阅与状态机

- `events.subscribe` 的 `params.kinds` 可指定事件类型过滤，`since_seq` 用于补发；`log` 通知可按级别与 target 过滤订阅（`{logs: {level: "info"}}`）。
- `core.status` 返回的 `state` 枚举：`idle`（未连接）、`connecting`、`connected`（就绪）、`running`、`paused`、`error`。
- 状态迁移约束（违反时返回 `InvalidState`/`Busy`/`NotConnected`）：
  - `core.connect` 仅允许在 `idle`/`error`；连接成功进入 `connected`。
  - `task.start` 仅在 `connected` 且队列非空；返回 `run_id` 进入 `running`。
  - `task.pause` 在 `running` 生效，**在下一个决策边界生效**（当前动作与 `postDelay` 完成后挂起），发出 `task.paused` 后进入 `paused`；`task.resume` 从边界继续。
  - `task.stop` 取消当前运行并在当前动作结束时返回，进入 `connected`，发 `run.finished(status=stopped)`。
  - `core.disconnect` 在运行中会先停止运行再断开；`task.append/update/remove` 仅允许在非运行态。

### 4.5 AI / CLI 使用路径

```bash
maa status --json
maa connect --address 127.0.0.1:5555 --config General
maa resource info --json
maa task append --type StartUp --params '{"client_type":"Official","start_game_enabled":true}' --json
maa task start --json
maa events --follow --json          # 持续输出 event 通知（JSON Lines）
maa trace last --limit 20 --json
maa frame get f_7c1a2b --roi 600,300,300,120 -o roi.png
maa task stop
```

原始 WebSocket 客户端流程：读发现文件 → 连接 `ws_url`（Bearer token）→ `rpc.discover` → `core.connect` → `events.subscribe` → `task.append` → `task.start` → 从 `node.trace`/`trace.query` 读取决策。文档 `docs/ai/quickstart.md` 与仓库根 `AGENTS.md` 将给出同样的步骤和错误码处理建议。

### 4.6 C ABI 兼容层（可选）

`maa-cabi` 为独立 cdylib（不进入默认构建），导出 `include/AsstCaller.h` 中的 `Asst*` 函数并映射到 `maa-core`，回调通过 3.3 的旧回调投影输出。用途仅限：替换原版 `MaaCore.dll` 放进现有 WPF 客户端或既有集成测试做并行验证。不是主线目标，计划在 M2 作为可选项验证 StartUp 链路。

## 5. GUI 页面范围（Tauri 2）

### 5.1 选型评估与形态

- 结论：**优先 Tauri 2**。理由：Rust 后端天然适配 `maa-ipc` 客户端与 sidecar 管理；体积小、跨平台；Web 前端迭代快。风险：Windows 依赖 WebView2（Win10/11 一般已内置，安装器可引导安装）、Linux 需 WebKitGTK——目前不影响 M0/M1（验收在 Windows）。
- 前端建议：TypeScript + React + Vite，不引入重型组件库；后端 Tauri 命令只做两件事：转发 RPC 调用、把 `event`/`log` 通知转成 Tauri 事件；token 与 WebSocket 只存在于 Rust 侧。
- 单主窗口，最小 1024×700：左侧导航（设备 / 任务 / 日志 / 设置），顶部状态栏，下方内容区。若后续 WebView 成为阻塞项，再评估 Slint/egui，不影响核心与 IPC。

### 5.2 M1 页面与控件

| 区域 | M1 内容 | 依赖 RPC | 验收点 |
|---|---|---|---|
| 顶部状态栏（全局） | daemon 连接状态与版本、设备状态、运行状态（当前任务/节点）、错误横幅 | `core.status`、`event`、`system.ping` | 状态变化 1 秒内反映；daemon 重启后自动重连 |
| 设备页 | ADB 路径（自动探测/可手填）、地址输入、连接配置下拉、连接/断开按钮、设备信息卡（分辨率等）、可读的错误提示 | `core.connect` / `core.disconnect` / `core.status` | 错误码映射为中文提示并保留原始 code |
| 任务页 | 任务目录（来自 `task.catalog`，M1 仅 `StartUp` 可用，其余灰置）、StartUp 最简参数表单（客户端类型、是否启动游戏等，由参数 schema 生成）、队列列表（添加/移除）、开始/停止/暂停/继续 | `task.catalog`、`task.append/remove/list/start/pause/resume/stop` | 队列与状态一致；非法操作按状态禁用按钮 |
| 日志 / 事件页 | 实时日志流（级别过滤、自动滚动、清空）；结构化事件时间线（task/node 状态）；点击查看事件 JSON；最近决策卡片（节点、ROI、得分/OCR、分支原因、动作结果） | `events.subscribe`、`log.query`、`trace.last` | 运行中日志与事件持续滚动；决策卡片字段与 trace 一致 |
| 设置页（基础） | resource 目录、日志级别、trace/帧留存开关与条数、状态目录显示 | `config.get` / `config.patch` | 修改即时生效且经 schema 校验 |

### 5.3 M1 明确不做

公告、更新器、托盘与系统通知、多语言与主题、完整设置页、各任务详细参数编辑器、基建排班/肉鸽等复杂配置、模拟器自动检测、多档案配置、自动更新。均在 M4 或对应任务阶段补齐。

### 5.4 后续页面

- M2：日常任务（Fight / Recruit / Infrast / Mall / Mission / Award）的最小参数表单与任务条目；运行历史列表。
- M4：完整设置页、通知、托盘、更新器、公告、i18n（先中英）、主题。

### 5.5 布局示意（M1）

```
┌────────────────────────────────────────────────────────────────────┐
│ ● daemon: 已连接 v0.1.0   │ ● 设备: 未连接 │ 状态: idle │ 当前: —  │
├──────────┬─────────────────────────────────────────────────────────┤
│ 设备     │  (页面内容区)                                           │
│ 任务     │                                                         │
│ 日志     │                                                         │
│ 设置     │                                                         │
├──────────┴─────────────────────────────────────────────────────────┤
│ [开始] [暂停] [继续] [停止]        队列: 1. StartUp  2. …          │
└────────────────────────────────────────────────────────────────────┘
```

## 6. 分阶段计划与验收标准

通用完成定义（每个里程碑都适用）：`schemas/` 与代码同步生成无差异；相关协议/字段写入 `docs/`；`cargo fmt --check`、`cargo clippy --workspace -- -D warnings`、`cargo test --workspace` 通过（Linux 与 Windows CI）；未实现的适配器不得静默降级。

### M0 工程骨架与离线底座（预估 1–2 周）

工作项：workspace 与 CI；`maa-types`/`maa-schema`/`maa-resource` 完整；`maa-vision` 的模板匹配与 PP-OCR；`ProcessTask` 最小内核 + Mock 控制器；`maa-core` 骨架；`maa-ipc`/`maad` 骨架（stdio+WS）；`maa` CLI 的 `status`；Tauri 2 外壳与状态栏；resource 快照锁定与校验；离线 fixture 与 golden。

验收标准：

1. 构建与质量：`cargo build --workspace`、`cargo test --workspace` 在 Linux 与 Windows 通过，clippy 零警告，fmt 无差异；`maa-cabi` 不参与默认构建。
2. Schema 与资源校验：`cargo xtask schemas --check` 通过（`schemas/` 与类型生成一致）；`resource.validate` 对锁定版本的 `resource/` 返回 0 error，报告含节点数、模板引用统计；至少 10 个负例（未知 `next` 引用、缺失模板、类型错误等）全部被准确命中并带 JSON path。
3. 离线视觉（无需设备，可在 CI 运行）：
   - 模板匹配：≥50 个 fixture（resource 真实模板 + 测试截图/合成 1280×720 画布，覆盖 `Ccoeff`、阈值、ROI 缩放），命中矩形与 OpenCV `cv2.matchTemplate`（4.11.0 oracle）完全一致，分数差 ≤ 1e-3；结果包含完整 `RecognizeResult` 字段；依赖版本按 §0.1-E 锁定。
   - OCR：通过 `ort`（ONNX Runtime 1.31.0）加载 `resource/PaddleOCR/{det,rec}/inference.onnx`（版本与 SHA-256 按 §0.1-A 校验）；在按 §0.1-A 规则冻结的 MaaTestSet 子集与 `testdata/ocr_golden.json` 上，按固定归一化规则的完全匹配率 ≥ 98%，每个区域输出 bbox/文本/置信度与匹配结果；门槛命令 `cargo xtask ocr-eval` 可复现。
4. 引擎与轨迹最小闭环：用 fixture 帧 + Mock 控制器跑通一条 3 节点测试任务链，输出至少 3 条 `NodeTrace`（含分支命中与失败回退各一例），`schemas/trace-record.schema.json` 校验通过。
5. 控制接口骨架：`maad --stdio` 与 `--ws` 均能响应 `system.ping`、`core.status`、`rpc.discover`；`maa status --json` 输出校验通过；错误 token 被拒；拒绝非回环绑定。
6. GUI 外壳：Tauri 2 应用在 Windows 启动，状态栏经真实 RPC 显示 daemon 版本与 resource 信息；能附加到外部先启动的 daemon，daemon 重启后自动重连（附运行截图）。**关闭条件**：用户在 Win11 实机执行 `scripts/windows/verify-m0.ps1` 全绿 + `cargo tauri dev` 三张截图/日志回传（见 `docs/acceptance/windows-m0-checklist.md`）；CI 中的 `desktop-windows` job 仅证明编译与 `maa-desktop-core` 握手/重连测试，不替代实机截图。

**M0 状态记录（2026-12-18 关闭）**：计划 §6 M0 六条验收全部为**关闭**——第 1 条（Linux 云主机实测 + Win11 两轮实机自动验证：`verify-m0.ps1` 初轮 PASS、云端同步新包覆写后复跑 PASS，`lifecycle-summary.json` `result=PASS`、11 项 checks 全过，run1 pid 56328 / run2 61068）、第 2–5 条（Linux 实测）、第 6 条（Win11 实机 GUI 验收：A pid 50220 → C pid 63960 自动重连变化 → D pid 63960 重开 GUI 保持附加；B 显示 `daemon 未运行` 未崩溃；4 张截图与终端 1 日志 `D:\maa-rs-m0\maa-rs\artifacts\windows-m0\terminal1-daemon.log` 已回传；方式 B 运行 debug `maa-desktop.exe`，`tauri-cli 2.13.1`、WebView2 159.0.4402.55、rustc 1.100.1；OCR 文案 UI 截断经 RPC 确认实际 `PP-OCRv6_small_rec_infer`；未回传 `daemon-*.json`）。`.github/workflows/ci.yml` 当时尚未在 GitHub Actions 运行（后已于 GitHub Actions 实际执行通过，见 [`STATUS.md`](STATUS.md)）；Windows 结论来自本机 Win11 实测。证据汇总见 `docs/acceptance/m0-report.md`；M1 启动基线见 `docs/m1-kickoff.md`。

### M1 最小闭环：GUI 跑通 StartUp（预估 2–4 周）

**M1 开工门禁（2026-12-18）：M0 已关闭，M1 分两段推进。**
- **M1-A（不依赖 GUI，先行）**：StartUp 资源覆盖扫描 → ADB controller（连接/截图/minitouch·maatouch 触控 + `adb shell input` 回退/断连错误映射）→ Core/IPC 的 connect/screenshot/task.*/trace/frame/log/events 链路 → StartUp 任务链引擎扩展（按覆盖清单实现 `baseTask`、`@` 子任务、`#next/#back/#self`、模板/阈值数组、`onErrorNext`、`reduceOtherTimes`、`fullMatch`、`maskRange` 等，闭包外仍显式 `unsupported_*`）→ 暂停/恢复/停止与断开降级 → `maa` CLI 子命令与 AI trace 预演。
- **接 GUI 门禁（M1-A 完成判据）**：在 Win11 的 1280×720 模拟器 + 国服客户端（停在“开始唤醒”界面）上，仅用 `maa` CLI/daemon 跑通 StartUp：连续 3 次成功到达主界面、每条 `NodeTrace` 通过 schema 且字段齐全、`frame.get`/`trace.query`/`trace.jsonl`/`log.query` 一致、暂停/恢复/停止/运行中断开 ADB 符合 §0.1-B、外部 AI 仅凭一次 `trace.query` JSON 回答三问 3/3；结果存档 `docs/acceptance/m1-a-report.md`。
- **M1-B（门禁通过后）**：Tauri GUI 五区域联调（设备连接、任务选择、开始/停止、实时日志与结构化事件、基础设置）+ Suite A/B 验收 + AI 硬标准正式存档；同时覆盖 `cargo tauri dev`（方式 A）与 `maa-desktop.exe`（方式 B）；修复 M0 实测的 OCR 文案截断（省略/tooltip）。
- 第一批任务拆分（M1-A0…A6）、交付物、完成判据与 Win11 新增依赖（ADB platform-tools、1280×720 模拟器、国服客户端、minitouch 回退）详见 `docs/m1-kickoff.md`。

工作项：ADB 控制器（连接、截图、minitouch/maatouch 触控，`adb shell input` 回退）；`maa-task` 完成 StartUp 链所需字段（以资源扫描得到的覆盖清单为准，至少 `MatchTemplate`/`OcrDetect`/`JustReturn`、`ClickSelf`/`ClickRect`/`Stop`、`next` 条件、`maxTimes`/`timeout`/`preDelay`/`postDelay`/`roi`/`rectMove`）；暂停/恢复/停止；Trace/帧/日志存储；完整订阅；`maa` CLI 对应子命令；Tauri 五个页面区域与 daemon 生命周期。

验收标准（1280×720 安卓模拟器 + 国服客户端，通用 ADB 连接）：

1. 端到端：GUI 连接设备 → 添加 `StartUp` → 启动 → 完成“开始唤醒→点击开始”到达游戏主界面；连续 5 次运行 5 次成功。
2. 实时性：GUI 内日志与事件在 daemon 发出后 1 秒内显示；`maa events --follow --json` 同步收到相同 `seq` 的 `node.trace`。
3. 轨迹完整性：运行产生的每条 `NodeTrace` 通过 schema 校验，字段齐全率 100%（`frame_id`、ROI、算法、分数/OCR、阈值、分支原因、动作结果）；`trace.jsonl` 与 `trace.query` 结果一致；`frame.get` 可取到指定帧及 ROI 裁剪 PNG。
4. 控制语义（Suite B）：暂停在下一个决策边界生效并可恢复；停止后 2 秒内回到 `connected` 且 `run.finished(status=stopped)`；GUI 关闭/重开与 daemon 启动失败、连接断开等降级行为按 §0.1-B 场景表验收。运行中关闭 GUI，daemon 继续执行且重开 GUI 能恢复显示当前状态与轨迹。
5. 无界面等价路径：不启动 GUI，仅用 `maa` CLI 完成同一流程并成功。
6. 兼容性：全程使用未经修改的 `resource/` 任务 JSON；旧回调投影具备映射单测（`run/task/node` 事件 → `TaskChain*`/`SubTask*` 字段）。
7. 失败可诊断：拔掉 ADB 连接等错误产生带 `maa_code`/`retriable` 的结构化错误与失败现场截图/轨迹。
8. AI 可读性硬标准（按 §0.1-C 执行）：外部 AI 客户端仅凭一次 `trace.query` 拉取的 StartUp `NodeTrace` JSON（不读源码、不读 GUI 日志、不订阅事件流），正确回答“哪一步失败（节点+attempt）、分支原因（reason_code 与依据）、动作结果”；冻结故障用例与真实失败运行（如有）均 3/3 命中，存档 `docs/acceptance/m1-ai-trace-qa.md`。
9. 验收分套件：Suite A「识别链路」（预启动且不重启的 daemon、GUI 不关，判 1–3、5–7 与第 8 条）与 Suite B「进程与降级」（判第 4 条与 §0.1-B 场景表）分别出报告，Suite B 的问题不得掩盖或污染 Suite A 对 StartUp 链路的结论。

### M2 日常核心任务（预估 4–8 周）

工作项：`Fight`（选关、代理指挥、按理智刷图）、`Recruit`（公推识别、标签组合、确认）、`Infrast`（基础换班 + 排班 JSON）、`Mall`（信用商店）、`Mission`/`Award`（任务与奖励领取）；引擎按需补全虚任务、表达式求值、`sub`、`exceededNext`/`onErrorNext`、`reduceOtherTimes`、多模板与 OCR 变体、`FeatureMatch` 等 StartUp 未覆盖的特性；GUI 任务条目与最简参数表单；可选 `maa-cabi` 验证。

验收标准：

1. 六个任务各有强类型参数 schema、`task.catalog` 条目、GUI 表单与 CLI 用法示例；resource 中的对应任务 JSON 不改动即可运行。
2. 每个任务在模拟器上按验收清单完成 E2E（每任务 3 次成功），每次运行产出可校验的完整轨迹；已知边界条件（无理智、招募次数用尽、基建缺人）有结构化失败原因与轨迹。
3. 引擎新增特性各有离线单测（fixture 帧 + Mock），覆盖条件求值与特殊节点规则。
4. GUI 队列可编辑多任务并顺序执行；错误横幅区分任务失败与设备错误。
5. （可选）`maa-cabi` 产出 `MaaCore.dll` 兼容产物，原版 WPF 客户端能以 Rust 核心跑通 StartUp。

### M3 长尾功能（预估 8–16+ 周，按模块勾选）

工作项：`Copilot`（抄作业）、`Roguelike` 各主题、`Reclamation`、`SSS`、`MiniGame`、其他任务与视觉方法（`FeatureMatch`、`HSVCount`/`RGBCount`、颜色匹配等）；控制器扩展（Win32 窗口抓屏与输入、MuMu/雷电模拟器 extras、ARPS 等）。

验收标准：每个纳入的模块必须同时交付——schema 与 `task.catalog` 条目、资源覆盖清单（该模块使用的任务节点字段全部支持）、trace 字段覆盖说明、模拟器 E2E 清单与结果；未纳入模块保持 `implemented=false` 并写入缺口文档。每批次回归 M1/M2 验收。

### M4 产品化（预估 3–6 周）

工作项：完整设置页、通知与托盘、更新器与安装包（Windows 安装器 + 便携包，`maad` sidecar 随包）、i18n（先中/英）、公告、性能与资源占用优化、用户文档与 `docs/ai/` 完整化。

验收标准：干净 Windows 机器安装即用；GUI 崩溃或关闭不影响 daemon 任务并可恢复界面；升级流程可用；中英切换生效；M1–M3 回归全部通过。

## 7. 主要风险与应对

| 风险 | 影响 | 应对 |
|---|---|---|
| `ProcessTask` 隐式语义偏差（合并、`baseTask`、虚任务、条件求值） | 任务行为与原版不一致 | 以文档 + C++ 源码为行为规格；resource 全量语义校验；fixture 链单测；M1 只放开实际扫描到的字段 |
| 视觉阈值/预处理差异 | 识别率下降 | 固定 OpenCV 版本与 method 参数；Python `cv2` oracle 对比；OCR 用 resource 自带 ONNX 模型与 golden 集；分数进入 trace 便于回归 |
| 上游与游戏更新漂移 | 资源/任务失效 | resource 快照锁定 + `resource.lock`；校验失败即报；schema 保留 `extra` 宽容字段；定期同步资源 |
| 真机联调依赖 | M1 E2E 无法在无设备环境验收 | M0 全部离线可跑；M1 前需准备可用模拟器；开发与验收环境分离 |
| Tauri/WebView 平台差异 | GUI 构建或显示异常 | M1 仅 Windows 验收；Linux 只要求编译；风险出现时前端可换壳而不动核心/IPC |
| 范围蔓延（长尾任务） | 里程碑失控 | `task.catalog` 的 `implemented` 是硬门；M3 按模块勾选；未实现能力不静默降级 |
| 许可合规 | 法律风险 | 沿用 AGPL-3.0-only 与用户协议；保留原版权声明；不使用原 logo 做商业用途 |

## 8. 下一步

评审本文件并确认无异议后进入 **M0**：创建 workspace、`maa-types`/`maa-schema`/`maa-resource` 与校验器、`maa-vision` 离线测试、`ProcessTask` 最小内核 + fixture 链、`maad` + `maa status` 骨架、Tauri 外壳，逐条对照第 6 节 M0 验收标准。M1 联调前需要确认一台可用的 1280×720 安卓模拟器（含国服或指定客户端）。