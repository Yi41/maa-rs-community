# PC Window Surface PoC 验收报告（阶段 2）

日期：2026-12-21  
分支：`feature/pc-surface-poc`（从 `review/p2` / `e3e2a05` 创建，未 amend）  
范围：阶段 2 PC Window Surface PoC 与可行性验证；不接入 `maa-core`/daemon，不改默认 ADB 主线，不静默安装驱动/服务，不进入阶段 3。

## 0. 结论摘要

| 能力 | 结果 | 说明 |
| --- | --- | --- |
| 窗口发现 / 客户区 / DPI | **PASS** | 439 个顶层窗口中按进程名/类/标题筛选，匹配到 10 个候选并自动选主窗口；无硬编码 HWND；可选把客户区调整为精确 1280×720。 |
| 抓屏（WGC / PrintWindow / BitBlt） | **WGC PASS，PrintWindow 可用回退，BitBlt 不可靠** | WGC 1280×720 稳定 11–12 ms/帧；PrintWindow 约 22–23 ms/帧且有效；BitBlt 在 1280×720 返回全黑帧，被 `black_frame` 拒绝（1904×1071 时曾偶然有效）。 |
| 帧健康与状态监督 | **PASS** | 最小化触发 `frame_stalled` + `invalid_frame`；80% 遮挡下 WGC 仍输出有效帧；用户态屏幕外窗口仍可被 WGC 抓帧；三组测试均自动恢复并验证。 |
| 现有模板/OCR 复用 | **部分 PASS** | 1280×720 标题页：`WakeUp/GameStart.png` 两次命中（0.8391 / 0.9781）；1904×1071：0/43 命中。OCR 11–15 行高分。仅测未登录标题页，未验证 PC 主界面。 |
| 输入 | **BLOCKED** | `PostMessage` 能到达测试窗口但不被 Unity 客户端响应；`InjectTouchInput` 在本机返回 `E_INVALIDARG`（无原生触控数字仪）。需要用户批准虚拟 HID 驱动/服务或其它方案，本轮未安装任何驱动/服务。 |
| 后台隐藏（抓屏侧） | **部分可行** | 抓屏侧：用户态屏幕外窗口 + WGC 可用，无需 IDD；最小化会停渲染。独立虚拟第二显示器未做（需 IDD 驱动，未安装）。输入侧仍依赖输入阻塞项。 |
| Surface 抽象适配 | **PASS（隔离）** | `PcWindowSurface` 通过阶段 1 的 `SurfaceSession` facet smoke；未注册到 core/daemon，ADB 仍为默认 Provider。 |
| 是否建议直接进入阶段 3 | **有条件，暂不直接接入默认** | 抓屏/监督/发现可进入阶段 3 设计；但必须先解决输入通道并采集登录后真实 PC UI 做资源/布局校准，否则不应把 PC Provider 作为可执行任务的默认后端。 |

## 1. 范围、环境与约束

- 测试主机：Windows 11 专业工作站版 10.0.22631（23H2），Gigabyte Z890M，虚拟桌面 `0,0 3440×1440`，进程 DPI 感知 `PER_MONITOR_AWARE_V2`，窗口 DPI 96，scale 1.0。
- 目标客户端：`D:\Hypergryph Launcher\games\Arknights\Arknights.exe`（明日方舟，Ver2.8.01，进程 `Arknights.exe`，PID 38532，主窗口 `UnityWndClass`，HWND 591974），直接运行至未登录标题轮播页。未点击任何消耗性/不可逆界面、未登录、未进入战斗/领奖/购买/公招。
- 约束遵守情况：
  - ADB/MuMu 默认路径、`maa-core`、daemon、JSON-RPC、`rpc.discover`、NodeTrace/schema、Policy/租约/幂等/kill switch、OCR/视觉栈均未修改。
  - 未修改 hosts/代理/凭据；未安装驱动或管理员服务；未重跑 bootstrap；未删 `vendor/target/artifacts`。
  - 未做多分辨率归一化或额外缩放；固定 1280×720 基线测试。
  - `Cargo.lock` 仅因新增本地 workspace 成员 `maa-pc-surface-poc` 增加一条 package 条目（无第三方版本变化）。
  - 阶段 2 不涉及 Fight/Recruit/Mall/Infrast/肉鸽/Copilot/SSS、反作弊/内存修改。

## 2. 目标 PC 窗口发现、客户区与 DPI

- 发现方式：`EnumWindows` 枚举全部顶层窗口（本次扫描 439 个），按查询条件 `process_name`、可选 `class_name`、可选 `title_contains` 过滤；不写死句柄。本次 `--process Arknights.exe` 匹配 10 个同进程顶层候选（含辅助窗口），按可见、非 cloaked、非最小化、有标题、可用、客户区面积、无遮挡综合评分排序选主窗口。
- 选中窗口：HWND 591974、PID 38532、class `UnityWndClass`、title `明日方舟`、visible=true、minimized=false、focused=true、occluded 0/5、style=349044736、ex_style=256（未置顶）。
- 初始客户区：`window_rect=542,133,1920,1110`，`client_rect=550,164,1904,1071`（约 16:9）；通过显式 `resize-client --size 1280x720`（`AdjustWindowRectExForDpi` + `SetWindowPos`，二次校正）后：`window_rect=542,133,1296,759`，`client_rect=550,164,1280,720`，DPI 96 / scale 1.0，精确 1280×720。
- 遮挡检测：对客户区 5 个采样点调用 `WindowFromPoint` 并比较根窗口/目标窗口；`WindowSnapshot` 记录每点命中窗口、`occluded_points`、`occlusion_ratio`。
- 结构化失败验证：`discover --process NoSuchProcessPoc.exe` 返回 exit 1，`ok=false`，`scanned_top_level_windows=439`，`issues=[window_not_found]`。
- DPI/裁剪注意：WGC `CreateForWindow` 返回的是 DWM extended frame（含标题栏/边框）。初始客户区 1904×1071 时原始 WGC 帧为 1906×1103；已通过 `DWMWA_EXTENDED_FRAME_BOUNDS` 与客户区原点裁剪为精确客户区（1904×1071，调整后 1280×720）。这是后续正式 Provider 必须保留的几何边界处理。

产物：`artifacts/windows-pc-surface/discover.json`、`resize-1280x720.json`、`discover-not-found.json`。

## 3. 抓屏后端与有效帧结果

实现：D3D11 + Windows Graphics Capture（`CreateFreeThreaded` frame pool，BGRA→RGBA），超时内轮询 `TryGetNextFrame`；若超时但有旧帧则返回 `fresh=false`。`auto` 顺序为 WGC → PrintWindow → BitBlt，并对黑帧/纯色帧判失败。PrintWindow 使用 `PW_CLIENTONLY | PW_RENDERFULLCONTENT`；BitBlt 使用窗口 DC + 兼容位图读回。所有后端均转为客户区坐标 RGBA 帧。

| 后端（1280×720 客户区） | 首帧 | 采样耗时 | 有效帧 / 新鲜度 | 统计 / 结果 |
| --- | --- | --- | --- | --- |
| WGC（`--backend auto` 选中） | 165 ms（第二次 142 ms） | 131, 11, 11, 12, 11 ms（第二次 107, 11 ms） | 全部 `fresh=true`，5 个样本 SHA 各不相同 | 1280×720，mean_rgb≈[46.61,36.68,34.51]，black_ratio=0.2258，unique=1025，no issues |
| PrintWindow | 58 ms | 23, 22, 23 ms | 全部 `fresh=true`，3 个样本 SHA 各不相同 | 1280×720，black_ratio=0.189，unique=1025，no issues；1904×1071 时 54 ms 亦有效 |
| BitBlt | 6 ms | 6 ms（单次后因 `black_frame` 中止） | 返回了帧但判黑 | mean_rgb=[0,0,0]，black_ratio=1.0，unique=1；attempt `error_code=black_frame`，顶层 issues `black_frame`。1904×1071 时曾一次性返回有效帧（49 ms，black_ratio=0.2107，unique=1025），说明其行为依状态不稳定，不能作为可靠回退 |

- 抓帧延迟结论：WGC 稳态约 11–12 ms/帧（含 D3D staging 读回与客户端裁剪）；首帧约 140–165 ms 包含初始化/首个新帧等待。PrintWindow 约 22–23 ms/帧。二者均可满足当前 1280×720 任务轮询节奏；尚未做长时间 CPU/GPU 占用测试。
- 帧健康检测（`crates/maa-pc-surface-poc/src/model.rs`）：
  - 黑帧：`mean_luma ≤ 2.0` 且 `black_ratio ≥ 0.99`；
  - 纯色帧：采样 distinct colors ≤ 4 且最大通道差 ≤ 2；
  - 尺寸变化/非基线：`size_changed`、`size_not_baseline_1280x720`（1904×1071 探针已触发 `size_not_baseline`）；
  - 新鲜度/停滞：`frame_not_fresh` / `frame_stalled`；无效 RGBA 长度或空客户区：`invalid_frame`。
  - 单测覆盖黑帧、非黑纯色帧、丰富渐变帧、无效帧、尺寸告警、像素 diff、坐标换算；真实 BitBlt 黑帧被结构化拒绝。
- 说明：WGC 主路径在标题页持续动画下每次都有新帧；静态页面/窗口长期无更新时 WGC 可能返回缓存帧，PoC 以 `fresh=false` + `frame_not_fresh`/`frame_stalled` 表达，不会伪装新鲜。

产物：`probe-1280x720-auto.json`、`pc-1280x720-wgc.png`、`probe-1280x720-auto-2.json`、`pc-1280x720-wgc-2.png`、`probe-1280x720-printwindow.json`、`pc-1280x720-printwindow.png`、`probe-1280x720-bitblt.json`、`pc-1280x720-bitblt.png`；调整前/1904×1071 对照：`probe-before-resize-auto.json/png`、`probe-wgc-cropped.json/png`、`probe-printwindow.json/png`、`probe-bitblt.json/png`；黑帧/纯色/尺寸/无效帧判定由 `model.rs` 单测覆盖。

## 4. 最小化 / 遮挡 / 屏幕外行为

`state-test` 只操作目标窗口或 PoC 自建临时覆盖窗口，退出前通过 RAII guard 无条件恢复原位置/可见状态；每一步都验证恢复后的窗口几何与可见性。

| 模式 | 变化期间观测 | WGC 抓帧结果 | 结构化 issues | 恢复验证 |
| --- | --- | --- | --- | --- |
| `minimize` | `window_rect=-32000,-32000,160,28`，`client=0×0`，visible=true，minimized=true，focused=false | 无新帧；裁剪阶段因客户区 0×0 返回错误，`fresh_frame_during_change=false` | warning `frame_stalled`（最小化期间渲染暂停）+ warning `invalid_frame`（客户区 0×0） | 恢复为 542,133,1296,759 / 1280×720，focused=true；前后帧均有效 |
| `occlude`（PoC 置顶覆盖窗覆盖客户区 70%） | 5 个采样点中 4 个被覆盖（occluded_points=4/5，ratio=0.8），目标仍 visible/focused/未最小化 | 仍收到 `fresh=true` 的有效帧，非黑非纯色；`state-occlude-during.png` 中目标内容完整，不含覆盖窗 | 无 | 覆盖窗销毁后 occluded_points=0/5，窗口几何恢复，前后帧有效 |
| `offscreen`（移到虚拟桌面右侧外 x=3440+200） | `window_rect=3640,120,1296,759`，visible=true，minimized=false，focused=true | 仍收到 `fresh=true` 的有效帧，非黑非纯色，`state-offscreen-during.png` 有效 | 无 | 恢复为 542,133,1296,759 / 1280×720，focused=true；前后帧有效 |

结论：
- 最小化会停止客户区渲染，当前实现将其明确表达为 `frame_stalled` + `invalid_frame`，不会返回伪成功帧。
- WGC 对窗口遮挡不敏感（80% 遮挡仍输出无覆盖的完整窗口帧），这是相对桌面/屏幕抓图的关键优势；遮挡状态由 `WindowFromPoint` 采样单独感知，可用于健康监督和提示。
- 无 IDD/虚拟显示驱动时，用户态把窗口移到当前虚拟桌面外的屏幕外位置，在本次 Win11 + WGC 上仍能持续渲染并被抓帧。该结论仅限本次主机/窗口化场景；尚未验证不同 DWM、多显示器负坐标、电源/远程会话、长时间运行和输入行为。

产物：`state-minimize.json`、`state-minimize/state-minimize-before.png`、`state-minimize/state-minimize-after.png`（最小化期间无帧，故无 during PNG）；`state-occlude.json` + `state-occlude/state-occlude-{before,during,after}.png`；`state-offscreen.json` + `state-offscreen/state-offscreen-{before,during,after}.png`。

## 5. 现有模板匹配与 OCR 在 PC 帧上的评估

- 资源：`vendor/MaaAssistantArknights/resource`，CN，`ResourceSet::load` 实测 **4076 节点 / 2918 模板**；`maa-vision` 未改动，无缩放。
- 选取与现有 StartUp/Award 入口相关的 43 个模板评估（`WakeUp/*`、`Award/*`、`ReturnButton/*`、`Battle/StartButton/StartButton1.png|2.png`），阈值 0.8；OCR 使用现有 PP-OCRv6 引擎（det/rec/keys），对整帧推理。

| 帧 | 尺寸 / SHA-256 前缀 | 模板结果（0.8 阈值） | 次优分数 | OCR 结果 |
| --- | --- | --- | --- | --- |
| `pc-1280x720-wgc.png` | 1280×720 / `c5f6025008e892e1` | 命中 1/43：`WakeUp/GameStart.png` score **0.8391**，rect `[611,652,58,58]` | `WakeUp/CloseHomeSanity.png` 0.6896；`UserCenter.png` 0.6412 | 11 行，402 ms；如 `12+` 0.9997、`清除缓存` 0.9985、`网络检测` 0.9999、`Ver:2.8.01` 1.0、正文多行 ≥0.99 |
| `pc-1280x720-wgc-2.png` | 1280×720 / `d0a92636c7ef8191` | 命中 1/43：`WakeUp/GameStart.png` score **0.9781**，rect `[611,652,58,58]` | — | 15 行，433 ms |
| `probe-wgc-cropped.png` | 1904×1071 / `7f87c1bfd33f39be` | 命中 **0/43**；最好 `WakeUp/AccountManager/UserCenter.png` 0.7011 | `CloseHomeSanity.png` 0.6508；`Award/ReceiveAward.png` 0.6240 | 12 行，384 ms；文字识别仍准确 |

解释与限制：
- 1280×720 下 `GameStart.png` 命中位置 `[611,652,58,58]` 正是 PC 标题页底部中央的黄色 START 菱形按钮；两次帧分数差异来自标题轮播淡入/动画状态，第二次 0.9781 更稳。这是现有 Android 模板在 PC 1280×720 帧上真实可复用的直接证据。
- 1904×1071 时同一模板 0/43 命中（分数显著下降），说明当前无误放的证据仅支持 **1280×720 客户区**，不能声称兼容其它分辨率；阶段 3 要么强制 1280×720 客户区，要么做多分辨率归一化/PC 专用资源（本轮明确不做）。
- 仅验证了未登录标题页，PC 客户端与 Android 的 UI 布局/入口存在明显差异（标题页布局不同，且未到登录后主界面）。因此不能推断 StartUp/Award 的登录后页面、按钮与流程节点在 PC 上可直接复用；OCR 的中文识别在 1280×720 上表现很好、预计可跨布局复用，但模板节点需要登录后 PC 实机画面重新采样/校准。

产物：`vision-eval-1280x720.json`、`vision-eval-1280x720-2.json`、`vision-eval-1904x1071.json`、`pc-1280x720-wgc.png`、`pc-1280x720-wgc-2.png`、`probe-wgc-cropped.png`。

## 6. 输入 PoC 与阻塞结论

安全门与防护：
- 默认 dry-run；只有显式 `--allow-send` 才发送。
- 发送前验证目标点位于客户区、`WindowFromPoint` 根窗口等于目标窗口（被其它窗口遮挡则 `input_blocked` 拒绝）。
- 每轮记录真实鼠标光标 before/after 与 `cursor_moved`；帧前后差异只作为响应推断（`target_responded`），不把“PostMessage 返回成功”伪报为游戏已接受。
- 未点击 START/登录、未点击任何消耗/奖励/购买/公招/战斗界面；只测了背景安全点和标题页可逆的 `网络检测` 按钮。

### 6.1 自建临时窗口自测（不触碰游戏）

| 通道 | 结果 | 细节 |
| --- | --- | --- |
| `PostMessage`（WM_MOUSEMOVE/LBUTTONDOWN/LBUTTONUP） | **PASS** | 临时 Win32 窗口（404×281）收到 WM_LBUTTONDOWN=1、WM_LBUTTONUP=1；`delivered=true`，光标 `[1161,130]→[1161,130]`，`cursor_moved=false`。 |
| Windows `InjectTouchInput`（`InitializeTouchInjection(1, TOUCH_FEEDBACK_NONE)`） | **FAIL（环境阻塞）** | `InitializeTouchInjection` 返回成功，但 `InjectTouchInput(down)` 返回 `0x80070057 (E_INVALIDARG)`；结构化 `error_code=driver_or_service_required`，detail `sm_digitizer_before_init=0`、`sm_maximum_touches_before_init=0`、`hresult=0x80070057`。完成初始化后系统指标变为 `SM_DIGITIZER=129, SM_MAXIMUMTOUCHES=1`，但仍无法注入；说明合成的注入会话没有可用触控数字仪/服务。真实光标未移动。`input-selftest` 按真实失败返回 exit 1。 |

### 6.2 真实游戏窗口安全点测试

| 测试 | 通道 | 结果 | 真实光标 | 帧差 / 目标响应 |
| --- | --- | --- | --- | --- |
| 客户端 `(900,250)` 背景安全点（dry-run，无 `--allow-send`） | PostMessage | `input_blocked`（exit 1），未发送 | 不动 | — |
| 客户端 `(900,250)` 背景安全点（`--allow-send`） | PostMessage | `delivered=true`，`window_from_point_is_target=true`，screen=(1450,414) | `[1161,130]→[1161,130]`，不动 | mean_abs_diff=0.1281，changed_ratio=0.00195，`target_responded=false`（未超过 0.002 / 2.0 阈值） |
| 客户端 `(232,48)` 的 `网络检测` 可逆按钮（`--allow-send`） | PostMessage | `delivered=true`，screen=(782,212)，无对话框/界面变化 | 不动 | mean_abs_diff=0.0213，changed_ratio=0.00125，`target_responded=false`；前后截图 `input-netcheck-*.png` 确认没有打开弹窗 |
| 客户端 `(900,250)` 背景安全点（`--allow-send`） | Windows touch inject | `delivered=false`，`InjectTouchInput(down)` `E_INVALIDARG`；report `issues[0].code=driver_or_service_required` | 不动 | 无有效输入；目标未响应 |

结论：
- 独立无驱动输入在本机**未达成**。`PostMessage` 仅对 PoC 自建 Win32 窗口有效；Unity 客户端即使收到窗口消息也未对可逆按钮做出界面响应，说明该路线不能用于控制真实客户端。
- `InjectTouchInput` 在本机缺少原生触控数字仪/Tablet 输入服务（`SM_DIGITIZER=0`、`SM_MAXIMUMTOUCHES=0`，触摸相关服务未安装），OS 在 `InjectTouchInput(down)` 返回 `E_INVALIDARG`，不是本 PoC 参数错误（C# 独立最小调用同样失败）。
- 因此阶段 2 的输入验收为 **BLOCKED**，需要在进入阶段 3 前由用户明确选择并批准以下方向之一（本轮均**未安装/未执行**）：
  1. **虚拟 HID 触控/鼠标设备/驱动或管理员服务**：可能使 `InjectTouchInput` 可用或提供独立 HID；需要管理员安装、驱动签名、系统/安全审查及游戏 ToS 风险评估，不静默安装。
  2. **`SendInput` 绝对鼠标**：无需第三方驱动，但会移动真实鼠标并需要目标在前台/占用用户输入，违反本轮“不移动真实鼠标”的 PoC 约束，未测试；若允许，可作为下一轮受限验证。
  3. 其它输入通道（如经批准的自定义驱动/测试框架）需单独立项评审。
- 未点击 START/登录按钮做“是否能触发登录页”的破坏性较小验证是刻意保守：由于通道在已可逆按钮上已无响应，继续点击登录类界面没有额外证明价值，且可能改变客户端会话状态。

产物：`input-selftest.json`、`input-tap-dryrun.json`、`input-tap-postmessage.json`、`input-postmessage-{before,after}.png`、`input-tap-netcheck.json`、`input-netcheck-{before,after}.png`、`input-tap-touch.json`。

## 7. 虚拟显示器 / 屏幕外隐藏可行性

- 未安装任何 IDD（间接显示驱动）/虚拟显示器/虚拟 HID 驱动或管理员服务。
- 用户态屏幕外验证（见第 4 节）：仅移动普通窗口到虚拟桌面右侧外 `x=3640`（桌面范围 0..3440），不隐藏、不最小化，WGC 仍收到新鲜有效帧，且能无覆盖抓取完整客户区；窗口保持 visible。最小化则停渲染（`frame_stalled` + `invalid_frame`）。
- 结论：在本次单显示器/Windows 11 桌面组合下，“用户态屏幕外窗口化 + WGC”可作为后台抓帧的候选方案，不依赖 IDD；但屏幕外仍为用户桌面会话中的可见顶层窗口（`IsWindowVisible=true`），会影响任务栏/Alt-Tab/焦点，且未来 Windows/DWM/多显示器/远程会话行为未验证，不能等同于独立虚拟显示器。真正的独立隐藏虚拟显示器仍需 IDD/虚拟显示驱动（管理员 + 驱动签名 + 风险评估），本轮不做、未安装。
- 若后续需要屏幕外输入：本轮输入通道未解决；`PostMessage` 对 Unity 无效，`InjectTouchInput` 被环境阻塞，因此屏幕外“无光标输入”尚未形成闭环。

## 8. Surface 抽象隔离适配与冒烟

`crates/maa-pc-surface-poc` 内的 `PcWindowSurface` 实现了阶段 1 `maa-controller::surface` 的 `FrameSource` / `InputSink` / `Supervisor` / `SurfaceLifecycle` 并封装为 `SurfaceSession`，仅用于验证接口适配，未把 PC Provider 注册到 `maa-core`/daemon。

`surface-smoke` 真实窗口结果（`surface-smoke.json`）：
- `provider=pc-window-poc`，`surface_id=pc-window-poc:Arknights.exe:591974`，`address=hwnd:0x90866`；
- geometry 1280×720，DPI 96；capabilities：`capture=true`、`input_tap=true`、`supervisor=true`，`input_swipe=false`、`input_key=false`（未实现，不伪造能力）；
- capture 1280×720，3,686,400 bytes；health `connected=true`、`failures=0`、`consecutive_failures=0`、`last_capture_ms≈103`；
- supervisor state=`ready`，window `visibility=visible`、`focus=focused`、`minimized=false`、`black_frame=null`、`frame_stalled=false`；
- 注记明确 “exercised in isolation; not registered with maa-core or the daemon”。ADB 默认路径未改。

## 9. 代码影响面与新增工具

仅新增独立 crate 并在根 `Cargo.toml` 注册 workspace member（未接入 `maa-core`/daemon/CLI/MCP/Policy/NodeTrace/GUI）：

- `crates/maa-pc-surface-poc/Cargo.toml`：PoC crate 清单，继承 workspace 版本/edition/license；依赖 `maa-controller`/`maa-types`/`maa-resource`/`maa-vision`/`serde`/`clap`/`image`/`sha2`/`windows =0.62.2` 等；`windows` 版本已由现有 `Cargo.lock` 的 opencv 依赖锁定，无新增下载版本。
- `crates/maa-pc-surface-poc/src/model.rs`：独立数据模型、阈值、`analyze_rgba`/`frame_issues`/像素 diff/坐标换算、结构化 `IssueCode` 与单测（9 个）。
- `crates/maa-pc-surface-poc/src/win.rs`：Windows 实现（枚举发现与评分、DPI、客户区调整、遮挡采样、WGC/PrintWindow/BitBlt、帧统计健康、PostMessage/InjectTouchInput、临时自测窗口、最小化/遮挡/屏幕外状态测试与 RAII 恢复、`PcWindowSurface` facet 适配），含单测。
- `crates/maa-pc-surface-poc/src/vision.rs`：复用 `maa-resource`/`maa-vision` 对 PNG 帧评测相关模板子集 + OCR；带单测。
- `crates/maa-pc-surface-poc/src/main.rs`：独立 CLI（`discover` / `probe` / `resize-client` / `vision-eval` / `input-selftest` / `input-tap` / `state-test` / `surface-smoke`）。
- `crates/maa-pc-surface-poc/src/lib.rs`：crate 导出。
- 根 `Cargo.toml`：仅新增 workspace member `"crates/maa-pc-surface-poc"`。
- 根 `Cargo.lock`：仅新增本地 `maa-pc-surface-poc` 包条目及其依赖引用，未变第三方版本。
- 新增 `docs/acceptance/pc-surface-poc.md`（本文件）。
- 未修改：`maa-core`、`maa-controller`、`maa-task`、`maa-ipc`、`maa-types`、`maa-vision`、`maa-resource`、`apps/desktop`、`vendor`、现有测试与 schema。

回滚方式：本阶段为独立 crate + workspace member + 文档 + artifacts，未接入主链路；回滚只需撤销本阶段 commit（不含 `artifacts/windows-pc-surface/` 若需保留证据），无需数据/数据库/配置迁移，也不影响 ADB 默认行为。

## 10. 离线与构建验证（2026-12-21）

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 格式 | `cargo fmt --all -- --check` | PASS（exit 0） |
| Clippy | `cargo clippy --workspace --all-targets -- -D warnings` | PASS（exit 0） |
| Workspace 测试 | `cargo test --workspace --locked --no-fail-fast` | PASS：**174 passed, 0 failed**；其中 `maa-pc-surface-poc` 14 个单测全过 |
| Schema | `cargo run -q -p xtask -- schemas --check` | PASS：`schemas OK (15 files)` |
| 资源校验 | `cargo run -q -p xtask -- validate-resource` | PASS：files=91、nodes=4076、templates=2918、errors=0（既有 285 warnings 为资源侧既有告警） |
| OCR 回归 | `cargo run -q -p xtask -- ocr-eval` | PASS：`total=95 matched=95 rate=1.0000 threshold=0.98 sha_errors=0`（运行会将 `testdata/ocr_eval_report.json` 的耗时字段写为本次值，已还原该时序副作用，未入库） |
| StartUp 覆盖 | `cargo run -q -p xtask -- startup-coverage --check` | PASS：aliases=99 executable_nodes=74 unresolved=0 unclassified_fields=0 |
| M2 覆盖 | `cargo run -q -p xtask -- m2-coverage --check` | PASS：tasks=6 unresolved=0 unclassified=0 |
| 前端语法 | `node --check apps\desktop\src\main.js` | PASS（GUI 未改动，仅做回归检查） |
| 产物脱敏 | JSON/文本扫描 `daemon/write_key/discovery/bearer/token/authorization/password/secret` | 仅 `surface-smoke.json` 注释性说明含 “daemon” 单词；无凭据/无 daemon*.json；已移除早期全桌面截图（3440×1440）与过时旧截图，只保留目标窗口帧 |

注：本轮未修改 GUI 源码，`node --check` 通过；未构建/运行桌面安装包（与阶段 2 范围无关）。

## 11. 未验证项与风险

- **输入未闭环（最高优先级阻塞）**：真实 PC 客户端没有已生效的无光标输入通道；PostMessage 无效，InjectTouchInput 被环境（无数字仪/服务）拒绝；`SendInput`、虚拟 HID 驱动/服务、管理员安装均未执行，需用户批准方案并单独做安全/合规评审。
- **未登录后 UI 未验证**：只测了标题轮播页；未进入登录后主界面，因此 StartUp/Award 在 PC 上的模板/布局/流程复用性未知，不能把标题页 `GameStart` 单模板命中外推为全任务兼容。
- **分辨率与显示环境单一**：只测 1280×720 客户区（及 1904×1071 对照），DPI 96/scale 1.0、单显示器 3440×1440；未验证 125%/150%/200% 缩放、多显示器、负坐标、HDR、不同 GPU/驱动/混合显卡、远程桌面/锁定屏幕。
- **长时间与性能**：仅短时 5 样本与单次抓帧计时；未做持续数小时的 CPU/GPU/内存占用、DWM 节流、电源策略、帧率稳定性测试。
- **窗口异常路径**：实现含 `window_not_found`/`window_lost`/`window_hidden`/`window_minimized`/`window_occluded`/`permission_denied`/`capture_unavailable`/`capture_timeout`/`size_changed` 等结构化错误，并已真实验证 `window_not_found`、最小化 `frame_stalled`+`invalid_frame`、遮挡、`black_frame` 与 `driver_or_service_required`；受保护/提权/UWP 窗口的 `permission_denied`、真实运行中窗口丢失、运行中动态改分辨率未做真机验证。
- **全屏/独占全屏/无边框**：未验证；当前仅窗口化 16:9 客户区。
- **WGC 裁剪依赖 DWM**：`DWMWA_EXTENDED_FRAME_BOUNDS` + 客户区原点裁剪在本次 96 DPI 窗口有效；高 DPI、自定义边框、不同 Windows 版本需回归。
- **BitBlt/PrintWindow 回退**：PrintWindow 本轮有效但不保证对所有 GPU/Unity 模式有效；BitBlt 已证明会返回全黑帧，应只作为最后回退并强制黑帧拒绝（不得把黑帧当有效帧）。
- **屏幕外窗口副作用**：窗口仍可见于任务栏/Alt-Tab/焦点模型；不能保证 Windows 更新或某些显卡驱动下不节流；输入仍需前台或独立 HID/消息通道（当前未解决）。
- **合规与安全**：任何虚拟 HID/驱动/服务方案需管理员权限、驱动签名、安全扫描、游戏 ToS/反作弊合规确认；本轮没有执行 `SendInput`、驱动安装、系统服务修改或其它侵入式操作。

## 12. 是否建议进入阶段 3

- **抓屏/发现/Supervisor/Surface 适配**：可行性证据充分，可在阶段 3 以 feature flag/非默认 Provider 方式接入设计；WGC 主路径 + PrintWindow 回退 + 黑帧/停滞/尺寸/遮挡健康模型建议保留，BitBlt 不作为可靠主回退。
- **完整 PC Provider 接入（可执行任务）**：**暂不建议直接开始**，需先满足两个前置条件：
  1. 用户批准并验证一种真实可用的输入方案（虚拟 HID 驱动/服务或批准的 `SendInput` 受限方案），并完成无危险界面的点击响应验收；
  2. 采集登录后的真实 PC 客户端主界面帧，校核 StartUp/Award 与后续任务所需模板/OCR 布局，明确 1280×720 客户区约束或设计 PC 资源变体/多分辨率策略（不在本轮提前实现）。
- 结论：阶段 2 PoC 在抓屏、窗口状态/健康、现有 OCR/标题页模板复用、屏幕外抓帧与 Surface 抽象适配上成功；输入通道为本轮阻塞项。按用户要求在此停下，不进入阶段 3，不改默认 ADB 主线，等待用户决定输入方案与是否继续。

## 附：复现命令（均在仓库根执行，产物路径见上文）

```powershell
# 发现 / 客户区调整（显式 opt-in）
cargo run -p maa-pc-surface-poc -- discover --process Arknights.exe --json-out artifacts/windows-pc-surface/discover.json
cargo run -p maa-pc-surface-poc -- resize-client --size 1280x720 --json-out artifacts/windows-pc-surface/resize-1280x720.json

# 抓屏（auto=WGC优先；可显式 printwindow/bitblt 对照）
cargo run -p maa-pc-surface-poc -- probe --backend auto --samples 5 --timeout-ms 1000 --frame-out artifacts/windows-pc-surface/pc-1280x720-wgc.png --json-out artifacts/windows-pc-surface/probe-1280x720-auto.json

# 现有模板 + OCR 评估（不缩放）
cargo run -p maa-pc-surface-poc -- vision-eval --frame artifacts/windows-pc-surface/pc-1280x720-wgc.png --resource vendor/MaaAssistantArknights/resource --variant cn --threshold 0.8 --ocr --json-out artifacts/windows-pc-surface/vision-eval-1280x720.json

# 输入自测 / 安全门（dry-run 为默认；真实发送需 --allow-send）
cargo run -p maa-pc-surface-poc -- input-selftest --json-out artifacts/windows-pc-surface/input-selftest.json
cargo run -p maa-pc-surface-poc -- input-tap --x 900 --y 250 --channel postmessage --json-out artifacts/windows-pc-surface/input-tap-dryrun.json

# 状态监督（minimize / occlude / offscreen，均自动恢复）
cargo run -p maa-pc-surface-poc -- state-test --mode minimize --save-dir artifacts/windows-pc-surface/state-minimize --json-out artifacts/windows-pc-surface/state-minimize.json

# SurfaceSession 隔离冒烟
cargo run -p maa-pc-surface-poc -- surface-smoke --channel postmessage --json-out artifacts/windows-pc-surface/surface-smoke.json
```