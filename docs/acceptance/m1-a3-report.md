# M1-A3 验收报告：StartUp 闭包能力（D1–D5 / P0→P1→P2）

- 日期：2026-12-18
- 状态：**云端 Linux 实现与回归验证完成；Win11 真机验证 PASS（2026-12-19 用户回传，`verify-m1-a3.ps1` 15 项 checks 全过）**（截至成文时 Windows CI 尚未在 GitHub Actions 运行；当前已通过，见 [`../STATUS.md`](../STATUS.md)）
- 工具链：rustc 1.100.1 / cargo 1.100.1（云端 Linux，系统 OpenCV 4.5.4，ONNX Runtime 1.31.0 动态链接）
- 关联：`docs/m1-kickoff.md`、`docs/acceptance/startup-coverage.md`、`docs/acceptance/m1-a2-report.md`、`docs/acceptance/windows-m0-checklist.md`

> 本报告只记录实际执行过的验证；Win11 真机 A3 结果已按用户回传归档（§3.1），不把云端 Mock/fixture 结果写成真机结果。

## 1. 交付内容

| 模块 | 实现 |
| --- | --- |
| 任务解析（`crates/maa-task/src/resolve.rs`） | `TaskResolver` / `ResolvedTask` 导出；支持 `baseTask` 显式继承、隐式/显式 `A@B` 模板基任务完整字段继承、`#next/#back/#self`、`B@A` 前缀展开（仅当 `@` 前片段与 prefix 不一致时加前缀）、`+ ^ * ()` 表达式展开；修复了派生任务此前只继承列表、不继承 algorithm/action/roi/templates/thresholds/methods/text 等字段的问题；模板基任务解析出 `template_base_name`，显式 `baseTask` 无 `template` 时按上游默认 `<name>.png` |
| 候选列表 ProcessTask（`crates/maa-task/src/lib.rs`） | 新增 `ProcessTaskOptions{initial_tasks, retry_times, task_delay_ms, times_limits}`、`run_task_list`、`run_startup`；保留旧 `RunStatus/RunOutcome/BoundaryAction/EngineContext/run_chain` API；忠实上游 `ProcessTask.cpp` 候选列表语义：每 retry 轮抓一帧，多候选共享帧/OCR 缓存，按序匹配首个命中；每次候选评估发 `NodeTrace`，`decision.candidates` 为当前轮前缀累积；命中后按 `calc_time_limit`（先完整任务名，再逐级剥 `@` 前缀段）检查次数上限 → 达限 `max_times_exceeded` 不执行动作/不增计数/走 `exceededNext`（空则 Completed）→ 否则增计数 → `preDelay` → action → 发 matched trace → `reduceOtherTimes`（仅 >0 时 -1）→ `postDelay` → `sub` 递归（depth≤8、独立计数，`subErrorIgnored=false` 时传播失败）→ `next` 切换（空则 Completed；`Stop` 直接 Completed）；`retry_times` 用尽最后一候选 `timeout_no_next_matched`，如有上一匹配任务则走 `onErrorNext`（并按上游清空当前任务），否则 Failed；捕获失败 `capture_failed`；50ms 分片 sleep 检查暂停/停止边界；`max_steps` 默认 10000；`max_wall_ms` 保留 |
| `run_startup` | 四入口 `StartAtHome / StartWithSanity / SwitchTheme@ToggleSettingsMenu / StartUpBegin` 均可解析时使用 `initial_tasks=四入口`、`retry_times=50`、`task_delay_ms=1000`、`times_limits={ReturnButton:0, StartButton1:0}`（对应上游 StartUpTask：sanity/theme/loading 等 1000ms task_delay、ReturnButton/StartButton1 禁执行）；若四入口不全都存在（旧 fixture 只有 `StartUp`）回退 `run_chain(ctx, "StartUp")` 兼容既有测试 |
| 识别能力（`crates/maa-task` + `crates/maa-vision`） | `observe_resolved` 支持 MatchTemplate 逐模板 `match_template_ex`：`methods`、`maskRange`、`colorScales`、`colorWithClose`、`pureColor`；trace `observation.params` 记录 templates/explicitTemplateField/thresholds/method 及 methods/maskRange/colorScales/colorWithClose/pureColor；OcrDetect 支持 `fullMatch`（`normalize_ocr_text(line)==normalize_ocr_text(expected)`，否则 contains）；同帧按 region 缓存 OCR 结果；JustReturn 正常；`template.rs` `calc_mask` 闭运算边界改为 `BORDER_REPLICATE`（修复贴边 mask 被腐蚀导致 HSVCount 仅 0.81967），`match_template_ex` 默认快路径条件改为仅 Ccoeff 且无 maskRange/colorScales 时委托旧路径，保证 oracle 精确 |
| 动作能力（`crates/maa-task`） | ClickSelf 支持 `rectMove`（目标点 = `target.x + move.x` / `target.y + move.y`，rect 大小取 move rect，坐标从 1280×720 基线缩放）、ClickRect 使用 `specificRect`、DoNothing/Stop；Swipe 支持起点 `specificRect`、终点 `rectMove`、duration=`specialParams[0]`（默认 0），起点/终点按基线缩放取中心；`highResolutionSwipeFix=true` 或方向/slope 等非默认额外参数显式 `unsupported_feature`；缺失 specificRect/rectMove 返回 `action_failed` 且错误含 `specificRect` |
| P2 与未支持项显式策略 | P2 已实现（HSVCount/RGBCount、colorScales、colorWithClose、pureColor、maskRange、method）；未实现字段仍显式报错：`cache=true`、`nmsDistance!=0`、`withoutDet/isAscii/useRaw/binThreshold/ocrReplace/replaceFull/orderBy(非空且非None)` → `unsupported_feature`；`Input` 及未知动作 → `unsupported_action`；未知识别算法 → `unsupported_algorithm`；OCR 引擎缺失 → `ocr_unavailable`；无模板文件沿用非致命 alternative score 0/error=null（load 错误仍 fatal `recognition_error`）。所有 `unsupported_*` 都写入 trace `decision.reason_code`，不静默跳过 |
| D1–D5 决策落地 | D1：`task.append/update` 对 `start_game_enabled != false`（含缺失/true）拒绝 `InvalidParams` + context `reason_code=unsupported_capability`、`capability=start_game_enabled`；D2：`account_name` 非空或 `account_switch=true` 拒绝 `unsupported_capability`；D3/D4：登录、公告、更新、掉线、主题、PRTS/ClickCorner 可达节点均按资源原样通用识别/点击，不做语义解析、不新增任务类型；D5：P0→P1→P2 全部实现，StartUp 路径不会静默跳过 P2 字段 |
| Core / 任务入口（`crates/maa-core/src/lib.rs`） | `CoreService::resolve_task` 改用 `maa_task::TaskResolver`，区分 NotFound/ResourceError；`resolved` 响应新增 thresholds/methods/mask_range/color_scales/color_with_close/full_match/text/next/sub/exceeded_next/on_error_next/reduce_other_times/roi/specific_rect/rect_move/special_params/max_times/pre_delay/post_delay；StartUp worker 改调用 `maa_task::run_startup`，`max_steps` 2000→8000 |
| Windows 脚本 | `scripts/windows/verify-m1-a2.ps1` 同步 Win11 已验证修复：`Invoke-Rpc` 对 JSON 内双引号 `\\"` 转义、`[Console]::OutputEncoding=UTF8`（`$OutputEncoding` 同步）；检查 `verify-m0.ps1` / `bootstrap-vendor.ps1` / `run-daemon.ps1` 均无原生传 JSON 双引号参数场景并统一 UTF8 初始化；新增 `scripts/windows/verify-m1-a3.ps1`（隔离 discovery、结束后删除 discovery、不保存/打印 token；顺序验证 daemon_ping→resolve P2 字段→core_connect→screenshot→task.append(StartUp, start_game_enabled=false)→task.start→等待完成→trace.query 无 unsupported/error、StartUpBegin 候选列表 4 项、存在成功动作→core.disconnect→daemon.shutdown；写 `artifacts\\windows-m1-a3\\summary.json`/`verify-m1-a3.log`） |
| 文档 | 更新 `docs/m1-kickoff.md`（A2 PASS、A3 云端完成、Windows 构建说明）、`docs/acceptance/windows-m0-checklist.md`（§1.1/§4 增加 ort-sys error 32 规避：开发者模式 `AllowDevelopmentWithoutDevLicense=1` 走符号链接或 `CARGO_BUILD_JOBS=1`、只清理 `target\\debug\\build\\ort-sys`、不删整个 target；UTF8 与 JSON 引号修复；A2 结果）、`.github/workflows/ci.yml` 注释补充同样规避；`docs/acceptance/startup-coverage.md` 由 xtask 生成，未手改 |

## 2. 云端自动验证（实际执行，2026-12-18）

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | **PASS**（exit 0） |
| `cargo clippy --workspace --all-targets -- -D warnings` | **PASS**（exit 0；清理了 A3 引入的 4 类 warning：RangeInclusive、两处 type_complexity、useless vec） |
| `cargo test --workspace --no-fail-fast` | **PASS：69 passed / 0 failed**（exit 0） |
| `cargo test -p maa-desktop-core` | **PASS：5 passed / 0 failed**（exit 0） |
| `cargo run -q -p xtask -- schemas --check` | **PASS：`schemas OK (12 files)`**（exit 0） |
| `cargo run -q -p xtask -- startup-coverage --check` | **PASS**：aliases=99 executable_nodes=74 inherited_bases=8 scanned_nodes=80 edges=736 unresolved=0 unclassified_fields=0（exit 0） |
| `cargo run -q -p xtask -- validate-resource --json` | **PASS**：errors=0 / warnings=285 / nodes=4076 / templates=2918（exit 0） |
| `cargo run -q -p xtask -- ocr-eval` | **PASS**：total=95 matched=95 rate=1.0000 threshold=0.98 sha_errors=0（exit 0） |
| `scripts/verify-m0-ipc.sh`（云端等价 daemon 生命周期回归） | **PASS**（exit 0；token 脱敏、restart-reattach、旧 token 拒绝、discovery 清理） |

测试分布（全部 PASS）：`maa-controller` 13 单测 + `adb_real` 1（无 `MAA_TEST_ADB_SERIAL` 时打印 skip）；`maa-core` lib 1 + `core_flow` 6；`maa-desktop-core` 5；`maa-ipc` `ipc` 3 + `ipc_a2` 3；`maa-resource` negative 1 + validation 6；`maa-task` lib 1（`ocr_text_matches`）+ `a3` 12 + `engine` 6；`maa-types` 1；`maa-vision` oracle 1 + template 1 + `template_ex` 4；`xtask` 4。

### 2.1 新增/更新测试覆盖

- `crates/maa-task/tests/a3.rs`（12）：resolver 继承/前缀/表达式；count method 缺 colorScales 拒绝；真实 vendor 资源 700 raw 节点全部解析及 P2 StartUp 节点字段；候选列表首匹配顺序与 trace 前缀；第二候选命中；retry 用尽后 `onErrorNext` 来自最后匹配任务；times_limit 覆盖走 `exceededNext`/空则 Completed；retry 用尽失败 `timeout_no_next_matched`；`reduceOtherTimes` 递减；Swipe 参数与 `unsupported_feature`；ClickSelf `rectMove` 偏移与中心点击；不支持 P2 字段显式报错。
- `crates/maa-vision/tests/template_ex.rs`（4）：默认参数与 legacy Ccoeff 精确一致；`maskRange` 仅匹配亮区；HSVCount 使用 colorScales 与 pureColor；RGBCount F1 对图像活跃区超出模板的下降。
- `crates/maa-core/tests/core_flow.rs`（6）更新 Swipe 缺失参数断言为错误含 `specificRect`；其余 6 项全过。
- `crates/maa-task` lib 单测：`ocr_text_matches` 覆盖 fullMatch 归一化/匹配与 contains 回退。

### 2.2 真实 vendor 资源核对事实（供 A6/Win11 复核）

- vendor raw_nodes 显式节点数 = 700；TaskNode 合并后 4076。
- `StartToWakeUpOCR`：`baseTask=StartToWakeUp`，algorithm=OcrDetect，action 继承 ClickSelf，text=["开始唤醒","登录","登","录"]，fullMatch=true，roi=[373,145,535,430]。
- `PrtsStillLoading`：template=["PageLoading-Black.png"]，roi=[1155,0,125,100]，method=HSVCount，colorScales=[[0,10]]（Gray 0..10），maxTimes=70，postDelay=3000。
- `SwitchTheme@SwipeToLightTheme`：action=Swipe，specificRect=[200,170,10,10]，rectMove=[200,600,10,10]，specialParams=[150]，postDelay=500，maxTimes=10。
- `SwitchTheme@ConfirmThemeChange`：2 个 templates，methods=["Ccoeff","HSVCount"]，1 个 colorScales Color [95,150,185]..[105,255,255]，colorWithClose=false。
- `StartUpBegin` JustReturn，next=["StartUp@StartUpThemes#next","StartUpBegin@LoadingIcon","StartUp@ReturnButtons#next","StartUp@EndOfAction","StartUp@PRTS#next"]；`StartButton1.exceededNext=["StageSNReturnFlag","Stop"]`；`ReturnButton.onErrorNext=["SwitchTheme@ToggleSettingsMenu"]`；`tasks.json` 存在 `"Stop":{"algorithm":"JustReturn","action":"Stop"}` 节点。

## 3. Win11 本地复跑步骤（A3；不启动 GUI）

前置：`adb devices` 中 `127.0.0.1:16384` 为 `device`；模拟器 1280×720 横屏；国服客户端停在“开始唤醒”界面；环境变量沿用 M0（`CARGO_BUILD_JOBS=4`、`LIBCLANG_PATH`、`OPENCV_*`、`PATH` 含 cargo）；若 `ort-sys` 报 error 32，按 `docs/acceptance/windows-m0-checklist.md` §1.1 开启开发者模式或临时 `$env:CARGO_BUILD_JOBS="1"`，只清理 `target\debug\build\ort-sys`，不删整个 target。

在仓库根目录（如 `D:\maa-rs-m1\maa-rs`）：

```powershell
$env:CARGO_BUILD_JOBS = "4"   # 遇 ort-sys copy error 32 时临时改为 "1" 重试一次

# 1) 云端同口径离线测试（无需模拟器）
cargo test -p maa-types --lib
cargo test -p maa-core --test core_flow -- --nocapture
cargo test -p maa-ipc -- --nocapture
cargo run -q -p xtask -- schemas --check
cargo test -p maa-task --test a3
cargo test -p maa-vision --test template_ex

# 2) M0 防回归（含 clippy -D warnings、workspace test、schemas、OCR 95/95、desktop build、daemon 生命周期）
powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m0.ps1

# 3) A3 真机冒烟（只跑一次；失败不反复重试，保留 artifacts\windows-m1-a3 下 summary.json、verify-m1-a3.log、daemon.stdout.log、daemon.stderr.log）
powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m1-a3.ps1 -AdbPath "D:\MuMuPlayer\nx_main\adb.exe" -Serial "127.0.0.1:16384"

# 可选：A2 回归（验证同步后的 UTF8/JSON 修复未回退）
powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m1-a2.ps1 -AdbPath "D:\MuMuPlayer\nx_main\adb.exe" -Serial "127.0.0.1:16384"
```

A3 真机通过判据（脚本写入 `artifacts\windows-m1-a3\summary.json`，`result=PASS`）：
- 15 项 checks：`daemon_ping`、`resolve_fullmatch`、`resolve_hsvcount`、`resolve_color_ranges`、`core_connect`、`core_screenshot`、`task_append`、`task_start`、`startup_run_completed`、`trace_no_unsupported`、`trace_no_error`、`candidate_list_semantics`、`trace_actions_present`、`core_disconnect`、`daemon_shutdown`（实际以脚本输出的 checks 列表为准）；
- `run_summary.status=completed`、`trace_count>0`；`StartUpBegin` 的 matched trace 中 `decision.candidates` 含 4 个入口（StartAtHome/StartWithSanity/SwitchTheme@ToggleSettingsMenu/StartUpBegin）；无任何 `unsupported_*` / `error` trace；至少一次成功动作；`core.disconnect` 回 idle；脚本不保留 discovery 文件、不回传 token。

失败回传：`artifacts\windows-m1-a3\summary.json`、`verify-m1-a3.log`、`trace-query.json`（如生成）、`daemon.stdout.log` / `daemon.stderr.log` 最后 50 行；**不要回传** `daemon*.json` 或任何 discovery 文件（含 bearer token）。若 `cargo build` 在 `ort-sys` 复制 DLL 处失败，先按 checklist §1.1 处理并只重试一次。

## 3.1 Win11 本地真机验收结果（用户回传，2026-12-19，PASS）

- 源码包：`maa-rs-m1a-a3-20261218.zip` 覆盖到 `D:\maa-rs-m1\maa-rs`，保留现有 `vendor`、`target`、`artifacts`。
- 环境：MuMu 12，ADB serial `127.0.0.1:16384`，1280×720，国服《明日方舟》停在“开始唤醒”界面；`CARGO_BUILD_JOBS=4`、`LIBCLANG_PATH=C:\Program Files\LLVM\bin`、`OPENCV_*` 生效。
- 本地离线测试（全部 exit 0）：
  - `cargo test -p maa-types --lib`：1 passed；
  - `cargo test -p maa-core --test core_flow -- --nocapture`：6 passed；
  - `cargo test -p maa-ipc -- --nocapture`：3 + 3 passed；
  - `cargo run -q -p xtask -- schemas --check`：12 files OK；
  - `cargo test -p maa-task --test a3`：12 passed；
  - `cargo test -p maa-vision --test template_ex`：4 passed。
- `powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m0.ps1`：**PASS**（validation errors=0 warnings=285 nodes=4076 templates=2918 OCR=PP-OCRv6_small_det/rec；OCR_EVAL 95/95）。
  - 披露：本地工具 600 s 上限首次中断（`cargo build` 已完成，停在 `cargo test --workspace`），随后后台脱离重跑完成并 PASS；日志无 FAIL，末行为 PASS。属本地工具超时，不是脚本或代码失败。
- `scripts\windows\verify-m1-a3.ps1`：**PASS**，15 项 checks 全过：
  `daemon_ping`、`resolve_fullmatch`、`resolve_hsvcount`、`resolve_color_ranges`、`core_connect`、`core_screenshot`、`task_append`、`task_start`、`startup_run_completed`、`trace_no_unsupported`、`trace_no_error`、`candidate_list_semantics`、`trace_actions_present`、`core_disconnect`、`daemon_shutdown`。
- StartUp 真机运行事实（`artifacts\windows-m1-a3\summary.json` / `verify-m1-a3.log`）：
  - `result=PASS`，timestamp `2026-12-19T00:51:22.1906405+08:00`，run_id `run-1797612688804-01`；daemon pid=68444，version=0.1.0；首帧 capture_ms=176.1771；
  - `run_status=completed`，92 条 trace，unique_nodes=21，action_counts `click_self=2 / click_rect=0 / swipe=0 / stop=0 / other=5`；last_node=StartUp，last_action_kind=DoNothing，last_trace reason_code=max_times_exceeded；error=null；unsupported=0；
  - `StartUpBegin` candidate-list matched index=3（4 个候选：StartAtHome, StartWithSanity, SwitchTheme@ToggleSettingsMenu, StartUpBegin）；
  - 访问节点含 `StartAtHome`、`StartWithSanity`、`SwitchTheme@ToggleSettingsMenu`、`StartUpBegin`、`StartUp@BiliBiliNoMorePromptsNextTime`、`StartUp@LeidianGoogleFrameworkConfirm`、`StartUp@GameStart`、`StartUp@StartToWakeUp`、`StartUp@StartToWakeUpOCR`、`StartUp@StartLoginBServer`、`StartUp@StartUpConnectingFlag`、`StartUp`、`StartUp@CloseAnno`、`StartUp@CloseAnnoTexas`、`StartUp@CloseAnnoSpecialAccess`、`StartUp@TodaysSupplies`、`StartUp@NotDownloadVoice`、`StartUp@OfflineConfirm`、`StartUp@GameStartCheckResourceOCR`、`StartUp@GameStartUpdateOCR`、`StartUp@StartToWakeUp@LoadingIcon`；
  - 最终截图 `adb-12.png` 已到主界面（大厅入口可见）；`trace-query.json` 316,027 字节（本地保存未外发）；未回传任何 `daemon*.json` / discovery 文件（token 未泄露）；
  - `verify-m1-a3.log`：task_id=1，00:51:29 StartUpBegin → … → StartUp，00:51:54 结束，disconnect → idle，daemon.shutdown → ok。

### 3.2 A3 轮暴露的 ort-sys DirectML.dll 构建规避（已同步云端脚本与文档）

- `ort-sys v2.0.0-rc.15` `build/dynamic_link.rs`（L34 目标路径、L35–36 `remove_file(&out_path).unwrap()`、L40–44 symlink/copy fallback）：在 Windows 上复制/符号链接 `target\debug\DirectML.dll` 与 `target\debug\examples\DirectML.dll`。
- 实测链路：① 先复现 error 32（copy 被占用）；② 开启 Windows 开发者模式（`AllowDevelopmentWithoutDevLicense=1`）改走符号链接后，后续构建在 `remove_file(&out_path).unwrap()` 报 `OS error 5`（拒绝访问，即使 ACL 正常、无进程占用）；③ **最终稳定规避**：删除 `target\debug\DirectML.dll` 与 `target\debug\examples\DirectML.dll` 两个符号链接，预置真实 `DirectML.dll` 副本（18,527,776 字节，来源 `%LOCALAPPDATA%\ort.pyke.io\dfbin\x86_64-pc-windows-msvc\...\DirectML.dll`）；此后全部步骤通过且 `CARGO_BUILD_JOBS` 全程为 4。不要删除整个 `target`，不要改源码。
- 云端新增 `scripts/windows/ort-directml-guard.ps1`（dot-source 后调用 `Invoke-OrtDirectmlGuard -Root $Root -LogPath $Log`）：检测两处目标是否为 reparse point/符号链接，是则删除并从另一目标真实副本 / `ORT_DIRECTML_SOURCE` / `%LOCALAPPDATA%\ort.pyke.io\dfbin\**\DirectML.dll` / `target\debug\build\ort-sys\**\DirectML.dll` 复制真实副本；已是真实文件则跳过；无源时 WARN 不失败。已接入 `verify-m0.ps1`、`verify-m1-a2.ps1`、`verify-m1-a3.ps1`、`verify-m1-a4.ps1`、`verify-m1-a5.ps1` 的构建前检查。
- 文档已写入 `docs/acceptance/windows-m0-checklist.md` §1.1/§4 与 `docs/m1-kickoff.md` §4.1：开启开发者模式，或遇 DirectML 锁时清理两链接并预置真实 DLL 副本（或临时 `CARGO_BUILD_JOBS=1`），不删整个 `target`。

## 4. 尚未验证 / 下一里程碑

- ~~Win11 真机 A3 完整 StartUp 路径~~：已通过（§3.1，用户回传 PASS）。
- A4（云端完成，待 Win11 真机验证）：暂停/恢复/停止 2 s 硬保证（阻塞 adb 子进程取消）、运行中断开 ADB 5 s 内 error + `run.finished(failed, DeviceError)`、空闲断开事件与队列保留；见 `docs/acceptance/m1-a4-report.md` 与 `scripts\windows\verify-m1-a4.ps1`。
- A5（云端完成，待 Win11 真机验证）：`maa` CLI 全子命令、`events --follow --json`、冻结故障 trace 三问、A6 模板冻结；见 `docs/acceptance/m1-a5-report.md`、`docs/acceptance/m1-ai-trace-qa.md` 与 `scripts\windows\verify-m1-a5.ps1`。
- A6：连续 3 次 StartUp 真机门禁、真机降级场景与 `m1-a-report.md`。
- `trace.query` 仅内存环形 4096、`trace.keep_frames` 淘汰策略尚未实现（A6 再评估）。
