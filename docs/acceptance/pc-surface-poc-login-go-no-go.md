# PC 客户端 1280×720 兼容度与前台 SendInput 探针（Go/No-Go）

- 日期：2026-12-21
- 分支：`feature/pc-surface-poc`（仅保存本报告；未改业务主线代码、JSON-RPC/schema、Policy/OCR/视觉栈，未装驱动，未改 hosts/代理/凭据）
- 现场状态：PC 客户端账号已登录，但实际停留在标题/“开始唤醒”安全界面（未进入主界面大厅）；探针只操作了“设置”按钮这一非消耗性界面，未触碰抽卡/碎石/商城/公招等任何消耗性界面。
- 原始帧与截图仅保存在被 gitignore 的 `artifacts/windows-pc-surface-login/`，未提交；本报告只含脱敏统计、得分、hash 与结论。

## 1. WGC 抓帧确认

- 窗口：`UnityWndClass` / `Arknights.exe`，前台聚焦、未最小化、未被遮挡（`occluded_points=0`）。
- 客户区：**1280×720**，屏幕原点 `(1178,265)`；窗口外框 `1296×759 @ (1170,234)`；DPI **96**，scale **1.0**；虚拟桌面 `3440×1440`。未启动自动缩放。
- 后端：WGC；`first_frame_ms=181`，8 次连续抓帧耗时（ms）：`147, 10, 11, 11, 10, 11, 10, 10`。
- 帧质量/停滞：8/8 `fresh=true`，全部 `is_black=false`、`is_solid_color=false`，8 个帧 hash 全部不同（实时动画持续更新，无黑帧、无停滞）。
- 帧 SHA-256（RGBA raw）：
  - sample 0：`73f5075061e42fe0eb0e059f88ba541b3b742d5b48f2524f0de990edb3ed682a`
  - sample 1–7：`b2143e36…`、`1e2c36bd…`、`7939b522…`、`b54ab562…`、`c447ffa1…`、`12fc52d6…`、`7ccf0716…`（完整值在忽略产物 `probe-wgc.json`）
- 结论：WGC 在 PC 客户端 1280×720 客户区抓帧可用且稳定，约 10ms/帧。

## 2. 现有 1280×720 resource 离线兼容度（只读）

方法：对抓到的原尺寸帧不做缩放，使用现有 `maa-vision` 模板匹配（默认阈值 0.80）与 PP-OCRv6 全帧识别；CN resource 共 4076 节点 / 2918 模板。标题帧 OCR 15 行、275ms；设置页对照帧 OCR 24 行、386ms，无 OCR 错误。

| 节点（StartUp / Award） | 匹配方式 | 得分 / 识别文本 | 阈值 | 命中 | 差异原因 |
|---|---|---|---:|---|---|
| `StartToWakeUp` | 模板 `WakeUp/StartToWakeUp.png` | 0.9036（rect `540,480,202,65`） | 0.80 | 命中 | 按钮样式/位置一致 |
| `StartToWakeUpOCR` | OCR ROI `373,145,535,430` | `开始唤醒` 0.8809（fullMatch） | OCR 全文匹配 | 命中 | PC 中文文本识别正常 |
| `StartUp` / `Award` 入口 | 模板 `SwitchTheme@ToggleSettingsMenu(-v2).png` | 0.5200 / 0.4231 | 0.80 | 未命中 | 模板假设的大厅设置入口位置/样式与 PC 不一致；PC 标题页齿轮在右下并带“设置”文字，左上为电源图标 |
| `GameStart` | 模板 `WakeUp/GameStart.png` | 0.2518 | 0.70（节点覆盖值） | 未命中 | PC 使用“开始唤醒”长按钮，不是 Android `GameStart` 图形 |
| `StartUpConnectingFlag` | 模板 `WakeUp/StartUpConnectingFlag.png` | 0.6384 | 0.80 | 未命中 | 当前无连接中提示，属状态/样式差异 |
| `StartLoginBServer` | 模板 `WakeUp/StartLoginBServer.png` | 0.1767 | 0.80 | 未命中 | 当前无登录服务器提示状态 |
| `CloseHomeSanity` / `StartWithSanity` | 模板 | 0.5237 / 0.2145 | 0.80 | 未命中 | 尚未进入主界面大厅，节点状态不存在 |
| `ReceiveAward` | 模板 `Award/ReceiveAward.png` | 0.5263 | 0.80 | 未命中 | 标题界面无领奖横幅（状态不存在） |
| `DailyTask` / `WeeklyTask` | 模板 | 0.3951 / 0.4547 | 0.80 | 未命中 | 未进入周常/任务领奖界面 |
| `AwardNeedExpand` / `AwardNotNeedExpand` / `AwardFinished` | 模板 | 0.4322 / 0.5339 / 0.3908 | 0.80 | 未命中 | 任务/奖励面板尚未出现，不能从本帧判断大厅样式 |
| 对照帧：`Return-White` | 模板 `ReturnButton/Return-White.png` | 0.9881（rect `32,25,114,39`） | 0.80 | 命中 | 设置页返回按钮直接命中，证明模板引擎在 PC 原尺寸帧可用 |
| 对照帧：`AccountManager/Settings` | 模板 `WakeUp/AccountManager/Settings.png` | 0.5099（标题帧 0.5459） | 0.80 | 未命中 | PC 设置齿轮图标与旧模板不同 |
| 对照帧 OCR（设置页） | PP-OCRv6 | `设置` 1.0000、`画面设置` 0.9997、`1280*720` 1.0000 等 24 行 | OCR | 命中 | 跨界面文字识别稳定 |

**资源兼容度结论：需要 PC Resource Overlay 变体。** 不是“直接复用现有 resource”：OCR 与模板引擎在 1280×720 原生帧工作良好，`StartToWakeUp` 和 `Return-White` 可直接复用；但 `StartUp` 设置入口、`GameStart`、PC 设置图标等关键模板已明确失配，且当前未进入主界面大厅，Award 闭包缺少大厅帧证据。差异尚未达到“不建议复用”程度：只需补充 PC 专属入口/图标/文案的轻量 Overlay，而不是重做视觉栈。

## 3. 单次前台 SendInput 安全点击测试

- 安全闸门：仅点击标题页“设置”按钮（非消耗性、可逆）；点击前校验前台窗口、`WindowFromPoint` 根窗口、客户区尺寸与目标点均在安全框内。
- 点击坐标：客户区 `(1084,682)` → 屏幕 `(2262,947)`（180×70 ROI 中心）。
- 鼠标行为：点击前真实光标 `(1263,279)`；SendInput 移动后 `(2262,947)`；点击后仍为 `(2262,947)`，位移 `(+999,+668)`。
- 权限/前台：`SendInput` 移动返回 `1/1`（3ms）、按下/抬起返回 `2/2`（9ms），`last_error=0`；无 UIPI/权限拒绝。前台窗口点击前后均为同一客户端窗口（焦点未变化），未激活/影响其他桌面窗口。
- 帧响应：点击前 raw SHA-256 `4415e0c028430b8487d920fea65d4faffe073f733d5a29304bcb1507c03222e1`，点击后 `13d88d3393362c16647c39a99a2d8a0ab993b041898ec63b793dc97e07b76a5f`；全帧平均绝对像素差 `53.858`，变化像素比例 `75.30%`；点击点附近 180×70 局部平均绝对差 `116.317`，局部变化像素 `99.25%`。设置面板实际打开（OCR 识别到 `设置`、`画面设置`、`1280*720` 等），客户端真实响应。
- 耗时与限制：本次探针总耗时约 `935ms`（含 120ms 移动等待、800ms 界面稳定等待）；仅 1 次点击样本，不能外推连续点击长稳；SendInput 会移动真实光标且依赖窗口前台，后台/失焦场景未验证。

**前台 SendInput 结论：稳定响应。** 本次单次探针全链路成功，无权限拦截；但属于“前台可用”，不是“后台无扰可用”。

## Go / No-Go 结论

1. **资源兼容度**：**需要 PC Resource Overlay 变体**（引擎/OCR 可复用；PC 设置入口、图标与大厅界面需轻量 overlay + 补采大厅帧验证 Award）。
2. **前台 SendInput**：**稳定响应**（单次点击证据；依赖前台焦点并移动系统光标，不支持无人值守后台）。
3. **下一步**：**先搁置完整 PC Provider，立刻切回 ADB 主线做 Mail / 单关 Fight。** 理由：当前只证到标题页与设置页，Award/主界面资源兼容性仍缺大厅帧；且 SendInput 前台限制与无人值守目标冲突。若以后重启 PC 方向，最小可行形态应是“WGC 只读观察 + 现有 OCR + PC Resource Overlay + 显式前台操作通道（焦点/安全区/人工授权闸门）”，不要直接做完整 Provider；启动前先补一张已登录主界面大厅帧做 Award 兼容度复核。