# M1 开工门禁与首批任务拆分（M1-A / M1-B）

> **历史文档提示**：本文件记录 M1 开工时的门禁与任务拆分，正文中的状态、日期与命令均保持当时原样，仅对已过期的 CI 表述加注。当前进度请以 [`STATUS.md`](STATUS.md) 与 [`ROADMAP.md`](ROADMAP.md) 为准。

- 日期：2026-12-18（2026-12-19 更新）；状态：M0 已关闭；**M1-A 已通过 Win11 真机门禁（A0–A6：A2/A3/A4/A5 脚本 PASS，A6 连续 3 次 StartUp 3/3 completed、trace unsupported/error=0，见 `docs/acceptance/m1-a-report.md`）；M1-B 已关闭（最小 GUI 方式 B/方式 A 真机 PASS、基础设置 config.get/patch 真机 PASS、Suite A `m1-b-suite-a.md` 与 Suite B `m1-b-suite-b.md` PASS，见 `docs/acceptance/m1-b-report.md`）；M2 已开始：日常任务覆盖扫描完成（`docs/acceptance/m2-coverage.md`），Award 最小垂直切片 CLI 完整运行 + GUI 勾选/运行/停止真机 PASS（`docs/acceptance/m2-award-slice.md`）。**
- 关联文档：`docs/acceptance/m0-report.md`（M0 关闭证据）、`docs/acceptance/startup-coverage.md`（A0 机器生成报告）、`docs/acceptance/m1-a-report-template.md`（A6 报告模板）、`docs/architecture.md`（计划 v0.3，§0.1-B/C、§4.3、§6 M1）、`docs/acceptance/windows-m0-checklist.md`（Win11 环境与工具链）。

## 1. 进入 M1 的门禁

| 门禁 | 条件 | 状态 |
| --- | --- | --- |
| M0 → M1 | 计划 §6 M0 六条验收全部关闭（含 Windows 本机实机自动验证 + Tauri 2 外壳 Win11 实机 A/B/C/D 验收） | **已满足**（2026-12-18，见 `m0-report.md`） |
| M1-A 开工（不依赖 GUI） | 无需再等任何事项：在云端直接开工 ADB controller、截图/识别链路、StartUp 任务链；每个补丁交付后在 Win11 用 `scripts\windows\verify-m0.ps1` 复核不回归 | **已完成**（A0–A6 全部在 Win11 真机通过） |
| M1-A → M1-B（接 GUI） | 1280×720 模拟器/设备 + 国服客户端（停在“开始唤醒”界面）上，**不启动 GUI**、仅用 `maa` CLI/daemon 跑通 StartUp 完整链路：① 连续 3 次到达主界面成功；② 每条 `NodeTrace` 通过 schema 且字段齐全；③ `frame.get` 可取帧与 ROI；④ `trace.query`/`trace.jsonl`/`log.query` 一致；⑤ 暂停/恢复/停止与运行中断开 ADB 等控制语义符合 §0.1-B；⑥ 外部 AI 仅凭一次 `trace.query` JSON 回答三问 3/3；结果写入 `docs/acceptance/m1-a-report.md`（先复制 `m1-a-report-template.md`） | **已满足**（2026-12-19，`docs/acceptance/m1-a-report.md`：3/3 StartUp、A4 20 checks、A5 27 checks、AI 3/3） |
| M1-B 验收 | Suite A（识别链路，预启动且不重启的 daemon、GUI 不关）与 Suite B（进程与降级，§0.1-B 场景表）分别出报告；GUI 最小闭环见 §3 | **已满足（2026-12-19）**：`docs/acceptance/m1-b-report.md`、`m1-b-suite-a.md`、`m1-b-suite-b.md`；基础设置面板（`config.get/patch` 保存回读与错误可见）已实测，`artifacts\windows-m1-b` 目录名已更正 |

**硬约束**：M1-B 门禁通过前不接 GUI 联调；每次任务链改动不得静默忽略未支持字段（必须 `unsupported_*` 或实现并补测试）；Windows 侧结论一律由用户实机回传日志/截图，CI（`.github/workflows/ci.yml`）当时尚未在 GitHub Actions 运行（后已于 GitHub Actions 实际执行通过，见 [`STATUS.md`](STATUS.md)）；助手无法访问 Win11 本机，按“用户跑并回传日志/截图 → 助手云端改代码出 zip/补丁”协作。

## 2. 用户追加的 M1-A 约束（2026-12-18，全部纳入本文件与验收）

| # | 约束 | 落地位置 |
| --- | --- | --- |
| 1 | A0 扫描必须归类 StartUp 闭包内所有算法/字段；冷启动 App、登录弹窗、公告处理等闭包外/边界能力单列决策，不静默忽略、不擅自扩大范围 | `xtask startup-coverage` + `docs/acceptance/startup-coverage.md`（§3.1，D1–D5 决策节） |
| 2 | A1 截图 Windows 二进制安全：`adb exec-out screencap -p` stdout 按原始字节读取/落盘，不经文本管道/CRLF；记录延迟基线；非 1280×720 明确报错或按约定缩放/拒绝 | `crates/maa-controller/src/adb.rs`（`run_process` 直接 argv + `read_to_end` 原始字节；`decode_screenshot`；默认拒绝非 1280×720；`CaptureMetrics` 延迟基线；单测含 CRLF 破坏 PNG 反例） |
| 3 | 触控优先 minitouch/maatouch：校验模拟器 ABI 与 `/data/local/tmp` 推送；失败回退 `adb shell input`；不同模拟器 ADB 端口差异写文档不写死 | `adb.rs`（`TouchMode`/`TouchBackend`/`ensure_touch`/`try_start_minitouch`/`try_start_maatouch`/`adb_input_*`）；§4.2 端口表；代码无任何写死端口 |
| 4 | A2/A5 的 `trace.jsonl`/`trace.query`/`frame.get` 保证外部 AI 仅凭一次 `trace.query` JSON 回答“哪步失败/分支原因/动作结果”；帧引用与 ROI/裁剪路径明确；任何日志/回传不暴露 bearer token | §5.1 验收要求（A2/A5 实现时逐条验证） |
| 5 | A4 降级按 §0.1-B 逐项：暂停在决策边界生效；停止 2s 内回 `connected`；运行中 ADB 断开 5s 内 `error` + `run.finished(failed, DeviceError)`；不能靠 sleep 硬等 | §5.2 降级语义表（A4 实现与测试判据） |
| 6 | A5 完成后先云端/Mock 验证，再给 A6 真机联调命令、环境变量（含 `MAA_TEST_ADB_SERIAL`）、截图/日志回传清单和 `m1-a-report.md` 模板 | §6 A6 门禁 + `docs/acceptance/m1-a-report-template.md`（A5 完成时冻结命令与字段） |

## 3. 第一批任务拆分（M1-A，不依赖 GUI）与当前状态

按依赖顺序：A0 → A1（可并行）→ A2 → A3 → A4 → A5 → A6。状态只使用：`云端完成` / `进行中` / `未开始` / `待 Win11 真机验证`。

| 编号 | 任务 | 范围与关键点 | 交付物 | 当前状态（2026-12-18） |
| --- | --- | --- | --- | --- |
| M1-A0 | StartUp 资源覆盖扫描 | `xtask startup-coverage`：按上游 `StartUpTask.cpp` 入口四任务 `StartAtHome / StartWithSanity / SwitchTheme@ToggleSettingsMenu / StartUpBegin` 沿 `next/sub/exceededNext/onErrorNext` 展开，建模 `#next/#back/#self`、`B@A` 模板前缀、显式 `@`、`baseTask` 继承、`+ ^ * ()` 表达式（over-approx 并集）；闭包内所有算法/动作/字段必须归类，0 未归类否则失败；闭包外能力与边界单列决策 | `xtask` 子命令 + 机器生成 `docs/acceptance/startup-coverage.md`（含 JSON `--json`；`--check` 可复现校验） | **云端完成**：99 别名 / 74 可执行原始节点 + 8 继承基任务 = 80 扫描节点 / 736 边 / 0 未解析 / 0 未归类；算法 3 种全部 `supported_m0`（MatchTemplate 50、OcrDetect 18、JustReturn 12）；动作 5 种：ClickSelf 35、DoNothing 28、ClickRect 13、Stop 3 为 `supported_m0`，Swipe 1（`SwitchTheme@SwipeToLightTheme`）为 `needs_m1_impl`；字段 24 个语义字段全部归类（`needs_m1_impl`：baseTask 19、reduceOtherTimes 9、maskRange 3、method 2、colorScales 2、fullMatch 1、colorWithClose 1、rectMove 1、specialParams 1；其余 `supported_m0`）；4 个 xtask 单测通过。**D1–D5 已由用户确认**（并追加约束：D5 P2 未实现前显式 `unsupported_*`，StartUp 真跑触发 HSVCount/RGBCount 或 colorScales/colorWithClose 时即时提级；D3/D4 只按资源原样识别/点击，不自动更新/重启/登录/切号/公告语义解析，不新增 Fight） |
| M1-A1 | ADB 控制器（`maa-controller`） | `AdbConfig{adb_path, serial?, expected_size(默认 1280×720), command_timeout_ms, capture_timeout_ms, touch_mode, minitouch_root?}`；`AdbController::connect()` 用 `adb [-s serial] get-state` 校验 `device`（serial/地址来自配置，不写死端口）；`capture()` 直接 argv 调 `exec-out screencap -p`，stdout 原始字节 → 校验 PNG 签名/IHDR → 解码 RGBA8；默认拒绝非 1280×720（`DeviceError, retriable=false`，context 带 actual/expected）；`CaptureMetrics` 记录 captures/failures/last/min/max/avg ms；触控 `ensure_touch()` 查询 `ro.product.cpu.abi` → 按 ABI 选 `resource/minitouch/<abi>/minitouch` → `adb push` 到 `/data/local/tmp/maa-minitouch` + `chmod 700` → 启动 `/data/local/tmp/maa-minitouch -i` 解析 `^`/`$` banner（横屏 max_x=max(a,b)/max_y=min）→ 失败再试 maatouch（push APK/dex + `app_process ... com.shxyke.MaaTouch.App`）→ 任一步失败回退 `adb shell input tap/swipe`，`touch_backend()`/`touch_fallback_reason()` 可查；命令超时/失败映射 `DeviceError(retriable=true)`；Windows 子进程无 shell 参数拼接并 `CREATE_NO_WINDOW` | `crates/maa-controller/src/adb.rs` + `tests/adb_real.rs`（`MAA_TEST_ADB_SERIAL` 门控真机测试） | **云端完成，Win11 真机冒烟已通过（2026-12-18 用户回传）**：13 个单测云端通过；Win11 MuMu 12 `127.0.0.1:16384`、1280×720 实测 capture 5 帧全成功（rgba_bytes=3686400，samples_ms=[179,174,170,173,171]，avg=173.4 ms，failures=0）；`MAA_TEST_ADB_TOUCH=1` 输出 `backend=Maatouch abi=Some("x86_64") fallback_reason=None`，未回退 AdbInput，前台 Activity 未变；`1 passed; 0 failed; EXITCODE=0` |
| M1-A2 | Core 设备/截图/识别/轨迹/帧/日志链路 | 打通 `core.connect/disconnect/screenshot`、`frame.get`、`trace.query/trace.last`、`log.query`、`events.subscribe`（kinds 过滤 + logs level 过滤 + since_seq 补发）、`task.append/update/remove/list/start/pause/resume/stop`、`config.get/patch`；Core 持 `Arc<dyn Controller>`，视觉引擎懒加载共享；帧落盘 `frames/<run>/<frame_id>.png` + `.json`，`trace.jsonl`/`run.json` 与 `trace.query` 一致；状态迁移按 §4.4；满足 §5.1 trace/frame/token 硬要求 | `maa-core` + `maa-ipc` 实现与集成测试（`core_flow.rs`、`ipc_a2.rs`）；12 schemas；`docs/protocol.md`、`docs/acceptance/m1-a2-report.md`；`scripts/windows/verify-m1-a2.ps1` | **云端完成 + Win11 真机冒烟 PASS（2026-12-18 用户回传）**：云端 `core_flow` 6 tests + `ipc` 6 tests（原 3 + `ipc_a2` 3）；Win11 `verify-m1-a2.ps1` PASS，8 项 checks 全过（`daemon_ping/core_connect/core_status/core_screenshot/frame_get_roi/log_query_redacted/rpc_discover/core_disconnect`），summary `result=PASS`、device=1280x720、capture_ms=176.3、ROI [600,300,80,60] 裁剪成功、`rpc.discover` methods=27 not_implemented=0、未回传 token 文件。脚本修复已同步云端：`Invoke-Rpc` JSON 双引号 `\"` 转义 + `[Console]::OutputEncoding=UTF8`。仍待 A4/A6：真实拔线耗时与阻塞动作取消；`trace.query` 仅内存环形 4096；`trace.keep_frames` 淘汰策略未实现 |
| M1-A3 | StartUp 任务链打通（引擎扩展） | 按 A0 报告实现闭包所需能力：P0 `baseTask` 完整字段/列表继承、`fullMatch`、`maskRange`、`reduceOtherTimes`（含表达式/乘数）、`#next/#back/#self` 与模板前缀展开、`exceededNext`/`onErrorNext`；P1 `Swipe` + `rectMove`/`specialParams`（SwitchTheme）；P2 `method=HSVCount/RGBCount` + `colorScales`/`colorWithClose`；`@` 子任务、`subErrorIgnored`；冷启动/切号（D1/D2）显式 `unsupported_capability`；任何尚未实现字段在 trace 显式 `unsupported_*`，不得静默降级；`postDelay` 注意上游 StartUpTask `task_delay ×2` | `maa-task` 实现 + 离线 fixture；MockController 跑 StartUp 离线段；`scripts/windows/verify-m1-a3.ps1`；`docs/acceptance/m1-a3-report.md` | **云端完成 + Win11 真机 PASS（2026-12-19 用户回传）**：`maa-task` 接入 `TaskResolver` + 候选列表 `run_startup`（4 入口、retry 50、task_delay 1000ms、ReturnButton/StartButton1 times_limit=0）；P0/P1/P2 全部落地（HSVCount/RGBCount、colorScales/colorWithClose、maskRange、fullMatch、ClickSelf `rectMove`、ClickRect、Swipe、reduceOtherTimes、sub 递归、exceededNext/onErrorNext、表达式/前缀继承）；未实现字段/动作显式 `unsupported_feature`/`unsupported_action`；D1/D2 拒绝 `unsupported_capability`。Win11 实测：`verify-m1-a3.ps1` PASS（15 checks 全过，`run_status=completed`，92 trace / 21 unique_nodes，unsupported=0、error 全 null，最终截图到主界面，StartUpBegin matched index=3 / 4 候选）；离线 `maa-types` 1、`core_flow` 6、`maa-ipc` 3+3、`schemas` 12 files、`maa-task a3` 12、`template_ex` 4、`verify-m0.ps1` PASS（OCR 95/95）；详见 `docs/acceptance/m1-a3-report.md` §3.1/§3.2 |
| M1-A4 | 控制语义与降级（无 GUI 部分） | 按 §5.2 逐项实现/验证：暂停在决策边界生效、停止 2s 内回 connected、运行中 ADB 断开 5s 内 error + run.finished(failed, DeviceError, retriable=true)；用取消令牌/事件通道，禁止 sleep 硬等；空闲断开事件与队列保留；M1 不做自动重连 | `maa-controller` 取消钩子/ADB touch_timeout 4s + `maa-task`/`maa-core` 取消链路 + `crates/maa-core/tests/a4.rs` 6 测试 + `scripts/windows/verify-m1-a4.ps1` + `docs/acceptance/m1-a4-report.md` | **Win11 真机 PASS（2026-12-19 本地 `artifacts\windows-m1-a4\summary.json`，20 checks）**：暂停/恢复、停止 36 ms 回 connected、运行中断开 ADB 1184 ms 内 error + `run.finished(failed, DeviceError, retriable=true)`、空闲断开保留队列均通过；离线 `core_flow` 6、`a4` 6、`maa-controller --lib` 14/15 tests PASS |
| M1-A5 | `maa` CLI 子命令 + AI 可读性硬标准（预演） | CLI：`connect/disconnect/screenshot`、`task add/list/start/pause/resume/stop`、`events --follow --json`、`trace last/query`、`frame get`、`log query`、`config get/patch`；冻结故障用例 `testdata/fault_runs/startup_fail_trace.json`；按 §5.1 做 AI 三问预演并写 `docs/acceptance/m1-ai-trace-qa.md`；完成后冻结 A6 命令/环境变量/回传清单并更新 `m1-a-report-template.md` | CLI 实现 + 冻结 trace + AI QA 报告 + A6 冻结包 | **Win11 真机 PASS（2026-12-19 本地 `artifacts\windows-m1-a5\summary.json`，27 checks，method_count=27）**：`maa` CLI 全子命令、`events --follow --json`、冻结故障 trace 三问 3/3、隔离 discovery/token 不落盘均通过；离线 `maa-cli` 3 tests、`maa-ipc --test a5` 2 tests PASS |
| M1-A6 | M1-A 真机联调门禁（Win11 + 模拟器） | A5 云端/Mock 验证通过后才进入；用户在 Win11 用 1280×720 模拟器 + 国服客户端（停在“开始唤醒”界面）执行 A5 冻结的 CLI 路径；采集 `trace.jsonl`、帧、日志、耗时、失败场景（拔 ADB/暂停/停止）；助手据日志修问题直到通过，结果写 `docs/acceptance/m1-a-report.md` | `docs/acceptance/m1-a-report.md`（由模板填写） | **Win11 真机 PASS（2026-12-19，`docs/acceptance/m1-a-report.md`）**：连续 3 次 StartUp 3/3 completed（trace=139/122/122，unique_nodes=21，unsupported=0，error=0，均到主界面大厅）；A4/A5 summary PASS；AI 三问 3/3；门禁结论允许进入 M1-B |
| M1-B | 最小 Tauri 2 GUI 闭环 | 设备连接、StartUp 队列、开始/暂停/恢复/停止、NodeTrace 简要面板、结构化事件/实时日志、基础设置 config.get/patch | `apps/desktop/src-tauri/src/main.rs` + 前端 + `docs/acceptance/m1-b-report.md`、`m1-b-suite-a.md`、`m1-b-suite-b.md` | **本地真机 PASS（方式 B + 方式 A，2026-12-19）**：`maa-desktop.exe` 完成连接、队列、StartUp completed（122 trace）、暂停/恢复/停止；设置面板保存/回读/错误可见；关闭 GUI 不中断任务；纯 CLI 等价路径 StartUp completed；截图 `artifacts\windows-m1-b\gui-*.png`；主 workspace fmt/clippy/test 全 PASS |

### 3.1 A0 扫描已识别并单列的决策（须确认，详见 `docs/acceptance/startup-coverage.md`）

- **D1 冷启动 App（闭包外）**：上游 `StartUpTask.cpp` 的 `StartGameTaskPlugin`（`start_game_enabled`）与登录失败重启循环不在 ProcessTask 资源图内；建议 M1-A 显式拒绝 `start_game_enabled=true`（`unsupported_capability`），冷启动留 M1-B/M2。
- **D2 账号切换（闭包外）**：`AccountSwitchTask`（`account_name` 非空）不在闭包内；建议显式拒绝，M1-B 再评估。
- **D3 登录/公告/更新/掉线/主题节点（资源闭包内）**：`StartUpThemes.next` 直接包含登录（`StartLoginBServer`/`StartToWakeUpOCR`）、公告与活动弹层（`CloseAnno*`/`TodaysSupplies`/`NotDownloadVoice`/`BiliBili*`/`LeidianGoogleFrameworkConfirm`）、完整性/更新（`GameStartCheckResourceOCR`/`GameStartUpdateOCR`）、掉线确认（`OfflineConfirm*`）及主题切换（`SwitchTheme@*`）。建议按资源原样支持通用识别/点击（否则无法从“开始唤醒”或遮挡态到达主界面），但不扩大到公告语义解析、账密登录、重启客户端；若用户希望 M1-A 不处理这些弹窗，需在 A3 前确认将其列为 `unsupported` 并调整验收前置条件。
- **D4 PRTS/ClickCorner 静态可达节点**：经 `StartUp@PRTS#next → EndOfAction → ClickCorner` 可达 35 个含开始行动/结算相关节点（`StartButton1/2`、`UseMedicine`、`UseStone`、`NoStone`、`StoneConfirm`、`Annihilation*`、`FightMissionFailed` 等）。它们是 StartUp 闭包一部分，仅按资源通用语义执行；M1-A 不新增 `Fight` 等任何任务类型。
- **D5 A3 实现顺序**：建议 P0→P1→P2（见 A3 行）；P2 的 `HSVCount/RGBCount` 未完成前运行到 `PrtsStillLoading`/`SwitchTheme@ConfirmThemeChange` 必须显式 `unsupported_feature`。

## 4. Win11 真机环境、ADB 端口与 A1 冒烟

### 4.1 新增依赖（Win11）

| 依赖 | 要求 | 检查 / 配置 |
| --- | --- | --- |
| ADB（Android Platform Tools） | 最新稳定版（含 `adb.exe`、`AdbWinApi.dll`、`AdbWinUsbApi.dll`）；放固定目录并加 PATH，或用 `MAA_ADB_PATH`/`AdbConfig.adb_path` 指定完整路径 | `adb version`；`adb devices` 列出设备且状态为 `device` |
| 安卓模拟器 / 设备 | MuMu 12、雷电或 Android Studio AVD 任一；Android 7.0+（推荐 12/13）；**分辨率固定 1280×720 横屏**，关闭自动/智能分辨率；开启 ADB 调试；`/data/local/tmp` 可写（minitouch push；失败会自动回退 adb input，不阻塞） | `adb shell wm size` 输出 `Physical size: 1280x720`；`adb shell getprop ro.product.cpu.abi` 记录 ABI；截图测试 1280×720 |
| 游戏客户端（国服 CN） | 已安装已登录，人工停在“开始唤醒”界面；M1-A 不含冷启动/切号/登录失败重启 | 画面 1280×720 横屏，无锁屏/系统弹窗/自动更新提示 |
| 屏幕环境 | 关闭锁屏/休眠/系统通知/悬浮球；游戏保持前台；录屏或多开会改分辨率者不要用 | 连续 3 次 StartUp 运行期间无遮挡 |
| minitouch/maatouch 资源 | 直接复用 `vendor\MaaAssistantArknights\resource\minitouch`（ABI：arm64-v8a / armeabi-v7a / armeabi / x86 / x86_64 的 ELF + `maatouch/minitouch` APK/dex），无需系统安装 | 通过 `MAA_MINITOUCH_ROOT` 或 `AdbConfig.minitouch_root` 指向该目录；已用 resource commit `bf524a20…` 快照 |
| 调试可选 | `scrcpy` 人工观察画面；环境变量仅测试/联调用，daemon 运行不依赖 | — |

- **无需新增原生 SDK**：M1 继续复用 OpenCV / ONNX Runtime 1.31.0；ADB 走子进程 + 标准库，无新 C/C++ 依赖。
- **Windows 注意**：`adb.exe` 路径可含空格（argv 数组传递，不拼命令行）；模拟器地址用 `127.0.0.1:<port>`；每次改动先跑 `scripts\windows\verify-m0.ps1` 防回归；`CARGO_BUILD_JOBS=4` 正常构建保留。`ort-sys v2.0.0-rc.15` 的 `DirectML.dll` 在 Windows 可能先报 copy `error 32`（被占用），开启开发者模式（`AllowDevelopmentWithoutDevLicense=1`）走符号链接后又可能在 `fs::remove_file(&out_path).unwrap()` 报 `OS error 5`；**稳定规避**：删除 `target\debug\DirectML.dll` 与 `target\debug\examples\DirectML.dll` 两个符号链接，预置真实 `DirectML.dll` 副本（18,527,776 字节，来自 `%LOCALAPPDATA%\ort.pyke.io\dfbin\...`），不要删整个 `target`；或临时 `$env:CARGO_BUILD_JOBS="1"`。`scripts\windows\ort-directml-guard.ps1` 已接入全部 verify 脚本构建前自动处理（详见 `docs/acceptance/windows-m0-checklist.md` §1.1/§4）。PowerShell 脚本统一 `[Console]::OutputEncoding=UTF8`，原生传入的 JSON 参数需对双引号做 `\"` 转义（见 `verify-m1-a2.ps1`/`verify-m1-a3.ps1`/`verify-m1-a4.ps1`/`verify-m1-a5.ps1`）

### 4.2 模拟器 ADB 端口差异（仅参考，代码不写死；一律以 `adb devices` 为准）

| 模拟器 | 连接方式 / 常见地址（随版本与多开变化） | 备注 |
| --- | --- | --- |
| Android Studio AVD | 自动出现在 `adb devices`（通常 `emulator-5554`，多开 5556…） | 不需手动 `adb connect` |
| MuMu 模拟器 12 | 常见 `127.0.0.1:16384`（不同版本/多开常见 16384 递增；部分旧版/配置为 7555） | 在模拟器“问题诊断/ADB 调试”或 `adb devices` 确认实际端口 |
| 雷电模拟器 | 常见 `127.0.0.1:5555`（多开递增） | 以模拟器设置或 `adb devices` 为准 |
| 夜神模拟器 | 常见 `127.0.0.1:62001`（多开递增） | 仅参考 |
| 逍遥模拟器 | 常见 `127.0.0.1:21503` | 仅参考 |

`AdbConfig.serial` / 环境变量 `MAA_TEST_ADB_SERIAL` 接受 `adb devices` 列出的任意 serial 或 `host:port`；代码不内置默认端口、不自动猜测，也不调用 `adb connect`（连接模拟器由用户按上表执行 `adb connect <addr>` 后确认 `adb devices` 状态为 `device`）。

### 4.3 A1 Win11 真机冒烟（2026-12-18 已通过，命令保留用于回归）

前置：`adb devices` 显示模拟器 `device`；模拟器分辨率 1280×720 横屏；游戏停在“开始唤醒”界面；已 bootstrap vendor。

```powershell
cd D:\maa-rs-m1\maa-rs   # 以你解压的新包目录为准
$env:MAA_TEST_ADB_SERIAL = "127.0.0.1:16384"   # 替换为 adb devices 实际 serial
$env:MAA_ADB_PATH = "C:\Android\platform-tools\adb.exe"   # 可省略，默认 PATH 中 adb
$env:MAA_MINITOUCH_ROOT = "D:\maa-rs-m1\maa-rs\vendor\MaaAssistantArknights\resource\minitouch"
$env:MAA_TEST_ADB_TOUCH = "1"                  # 可选：额外在 (640,360) 点一次以验证触控后端
$env:MAA_TEST_ADB_TOUCH_MODE = "auto"          # 可选：auto | minitouch | maatouch | adbinput
cargo test -p maa-controller --test adb_real -- --nocapture
```

预期输出与判据：
- `connected serial=...`；
- `capture[0..4] ... ms frame_id=adb-N rgba_bytes=3686400`（连续 5 帧 1280×720；`rgba_bytes = 1280*720*4`）；
- `capture_metrics: captures=5 failures=0 ... samples_ms=[...]` —— 这 5 个毫秒值即本机截图延迟基线，写入 A6 报告；
- 打开 `MAA_TEST_ADB_TOUCH=1` 时：`touch_probe: backend=Minitouch { abi: "..." } ... fallback_reason=None`（或 `Maatouch`；若 ABI 不匹配/推送失败则以 `AdbInput` + `fallback_reason=...` 给出原因，属预期降级而非失败）；
- 若截图不是 1280×720：报错 `unsupported screenshot size WxH; expected 1280x720 ...`（带 actual/expected 的 context），需改模拟器分辨率，代码不做隐式缩放；
- 无 `MAA_TEST_ADB_SERIAL` 时测试打印 `skip adb_real` 并返回 0（云端当前即此状态，未声称真机通过）。

## 5. 后续任务的验收硬要求（A2/A4/A5 实现时逐条验证）

### 5.1 trace / frame / token / AI 可读性（用户约束 4）

- **一次 `trace.query` 自足**：每个 `NodeTrace`（以及 `trace.query` 的响应 JSON）必须包含：`seq/ts/run_id/task_id/task_type/chain/node/attempt/frame_id`、`observation`（algorithm、roi、params、result：matched/score/threshold/rect/error/alternatives、elapsed_ms）、`decision`（outcome、reason_code、reason、next、candidates：被否候选及原因）、`action`（kind、params、point、ok、error、elapsed_ms）；`trace.query` 响应带 `run_summary`（status、error code/message、failed_node、failed_attempt、failed_reason_code、last_action、steps）与 `schema_version`。目标：外部 AI 不读源码、不读 GUI 日志，仅凭一次 `trace.query` JSON 能答“哪步失败（节点+attempt+seq）/ 分支原因（reason_code+依据，如匹配分低于阈值、OCR 不匹配、unsupported_*）/ 动作结果（kind+point+ok/error+elapsed_ms）”。
- **故障冻结用例**：A5 生成 `testdata/fault_runs/startup_fail_trace.json`（同一引擎/结构产生，注入失败），把三问答案写入 `docs/acceptance/m1-ai-trace-qa.md`，至少覆盖：模板分数低于阈值、OCR 文本不匹配（fullMatch 失败）、未支持字段/动作显式错误三类。
- **帧引用与 ROI/裁剪路径**：`frame_id` 稳定唯一；`core.screenshot` 与 `NodeTrace.frame_id` 指向落盘 `frames/<run_id>/<frame_id>.png` + `<frame_id>.json`（含 width/height/captured_at/capture_ms；不含 token）；`frame.get{frame_id, roi?|crop?}` 返回 `path`（原始或裁剪落盘路径 `frames/<run_id>/<frame_id>.roi-<x>-<y>-<w>-<h>.png`）、`width/height`、`roi`（基准 1280×720 坐标或实际像素，需在字段/schema 写明）、`source_frame_id`、`crop_path`；`trace.query` 的 `frame_id` + `observation.roi` + `result.rect` 可直接组合出裁剪框。禁止只给不透明缓存引用而无路径/可复现元数据。
- **token 安全**：daemon discovery 文件含 bearer token，**不得**出现在任何日志、trace、事件、CLI 输出、错误 context、本文件/A6 报告或用户回传材料中；`log.query`/`trace.query`/`status`/`config.get` 返回前统一脱敏（`token`、`authorization`、`bearer` 字段/模式替换为 `***`）；A2 加单测覆盖“日志/trace/错误/CLI 输出不含 discovery token”；用户回传仅提供 `trace.jsonl`、冻结 trace JSON、`maa` 命令输出、截图/帧文件，不回传 `daemon-*.json`。

### 5.2 A4 降级语义（无 GUI；逐项按 §0.1-B，禁止 sleep 硬等）

| 场景 | 触发 | 期望行为与时序 | 实现约束（不得 sleep 硬等） |
| --- | --- | --- | --- |
| 暂停 | `task.pause`（running 中） | 在**下一个决策边界**生效：当前节点已产出当天 trace/动作完成后，不再进入下一节点/下一次尝试；状态 `paused`；已执行节点 trace 保留，不丢当前节点记录；`task.resume` 从边界继续 | 用 `CancellationToken`/`watch`/`Notify` 通道在循环边界检查；记录 `paused_at_seq`/边界节点；不要轮询 sleep |
| 停止 | `task.stop`（running/paused） | 2 s 内状态回 `connected`；发出 `run.finished(status=stopped)`；不再执行新动作；当前阻塞中的单次 adb 调用受超时上限约束 | 取消令牌立即打断循环；等待阻塞任务通过 `spawn_blocking` + 取消/超时；用事件驱动等待结果，不靠固定 sleep |
| 运行中 ADB 断开 | 运行中拔线/杀 adb/模拟器离线（capture/click/swipe 返回 `DeviceError`） | 5 s 内状态变 `error`；`run.finished(status=failed, error.code=DeviceError, retriable=true)`；trace 记录失败节点、动作结果、`reason_code`（如 `capture_failed`）；保留最后帧/轨迹供 `trace.query` 查询 | ADB 子进程超时 + 读取错误立即传播到引擎/会话任务；会话用 channel 汇总终态并带超时 fence，不允许靠 `thread::sleep` 轮询状态 |
| 空闲断开 | 非运行状态 `core.disconnect` 或设备离线 | `connection.changed{connected:false}`；任务队列保留；显示/记录 `DeviceError` | 事件驱动 |
| 自动重连 | — | M1 不做自动重连（M0 GUI 的 daemon 重连不属于设备层） | — |

验收：以上每项各有自动化测试（Mock/超时注入）并在 A6 真机拔线/暂停/停止场景复现；结果记录 `run.finished`、`state`、耗时、trace seq 顺序。

## 6. A5 完成后的 A6 真机联调门禁与回传清单

A5 已在云端/Mock 跑通全部测试与冻结故障 trace，A6 所需的最终 CLI 命令、环境变量、回传清单已冻结到 `docs/acceptance/m1-a-report-template.md`（§0 冻结命令，复制为 `docs/acceptance/m1-a-report.md` 填写）。摘要：
- 环境变量（至少）：`MAA_TEST_ADB_SERIAL`（必填，`adb devices` 实际 serial）、`MAA_ADB_PATH`、`MAA_MINITOUCH_ROOT`、`MAA_TEST_ADB_TOUCH_MODE`（可选 auto/强制 adbinput）、`MAA_LOG_LEVEL`（如 `debug`）；A6 使用 `maa` CLI/daemon 路径参数（待 A5 冻结）。
- 回传清单（不回传 `daemon-*.json`，避免 token 泄露）：
  1. `maa` CLI 输出或 `events --follow --json` 日志（含 `run.finished`/`state`/`connection.changed`）；
  2. `trace.jsonl`（每次运行）与一次 `trace.query` JSON；
  3. `frames/<run_id>/` 必要截图（至少开始唤醒首帧、每次关键识别节点/失败节点帧、主界面帧）及 `frame.get` 输出；
  4. `log query` 输出（已脱敏）；
  5. A1 冒烟输出（延迟 samples_ms、touch backend/ABI/fallback_reason）；
  6. 失败场景（拔 ADB/暂停/停止）的耗时与事件顺序记录；
  7. 填写后的 `docs/acceptance/m1-a-report.md`（由模板复制）。
- 门禁：连续 3 次 StartUp 成功；A2–A5 判据全部满足；三问 3/3；用户确认后才允许进入 M1-B 接 GUI。
- A6 真机复跑顺序（先离线回归再真机，失败即停，只重试一次）：`cargo test -p maa-types --lib` → `cargo test -p maa-core --test core_flow -- --nocapture` → `cargo test -p maa-ipc -- --nocapture` → `cargo test -p maa-task --test a3` → `cargo test -p maa-vision --test template_ex` → `cargo test -p maa-core --test a4` → `cargo test -p maa-ipc --test a5` → `cargo test -p maa-cli` → `cargo run -q -p xtask -- schemas --check` → `verify-m0.ps1` → `verify-m1-a4.ps1` → `verify-m1-a5.ps1` → 连续 3 次 A6 StartUp（详见模板 §0）。

## 7. M1-B（门禁通过后：GUI 联调与验收）

- **GUI 最小闭环（Tauri 2 + `maa-desktop-core`）五区域**：
  1. 设备连接：`adb_path`/地址/序列号、连接/断开按钮、连接状态与错误横幅（`DeviceError` 可重试）。
  2. 任务选择：`task.catalog` 列表 + 添加/移除队列项（M1 只需 `StartUp`，其它显示未实现）。
  3. 运行控制：开始/暂停/恢复/停止按钮与状态机同步（`running/paused/connected/error`）。
  4. 实时日志与结构化事件：`events.subscribe{since_seq}` 补发 + 实时日志面板 + 节点/决策/动作轨迹（当前节点、分数/OCR 结果、reason_code），1 s 内显示。
  5. 基础设置：`config.get/patch` 最小字段（adb 路径、任务超时/延迟、日志级别）。
  保留 M0 状态栏的 daemon 版本/resource 展示与自动重连；OCR 文案加省略/tooltip 修复 M0 实测的宽度截断。
- **验收**：计划 §6 M1 第 1–9 条；Suite A 与 Suite B 分开出报告（`docs/acceptance/m1-b-suite-a.md`、`m1-b-suite-b.md`）；AI 硬标准 3/3 正式存档 `docs/acceptance/m1-ai-trace-qa.md`；GUI 实时性 ≤1 s；`cargo tauri dev`（方式 A，tauri-cli 2.13.1 已装）与 `maa-desktop.exe`（方式 B）至少各验证一次启动。

## 8. 已知风险与范围边界

1. **StartUp 闭包远大于 M0 引擎能力**：A0 实测闭包 80 个原始节点、24 个语义字段，其中 9 个字段/1 个动作（Swipe）需 A3 实现；P0 未完成前不能用 M0 引擎假跑真机。
2. **A0 静态近似**：`+ ^ * ()` 表达式按操作数并集纳入闭包（保守多纳入，可能包含实际不可达节点）；D4 中 35 个开始行动/结算节点即由 `ClickCorner.next` 静态可达但 StartUp 运行只按资源链流动；A6 需用真实 trace 核对实际访问节点。隐式模板别名归一化到基任务原始节点，别名保留在节点表。
3. **ADB 截图性能**：`adb exec-out screencap -p` 单帧约数百 ms（以 A1 冒烟实测为准）；M1 只要求链路正确与延迟有基线，不追求 60 fps。
4. **设备尺寸/ABI 差异**：非 1280×720 一律拒绝（不隐式缩放）；ABI 不支持/推送失败自动回退 `adb shell input`；MuMu/雷电/AVD 的端口只写文档不写死。
5. **Windows 协作**：助手无法访问 Win11；所有真机步骤由用户执行并回传日志/截图，云端只做离线验证与补丁/zip 交付，不声称未跑过的真机/CI 结果。
6. **不做的事（M1-A 范围外）**：自动重连/守护进程重启策略、多设备并发、冷启动游戏 App（D1）、账号切换（D2）、`FeatureMatch` 等长尾算法、`maa-cabi`、公告语义处理/更新器/多语言/安装包。

