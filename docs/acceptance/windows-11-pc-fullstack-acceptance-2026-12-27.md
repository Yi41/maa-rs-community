# Windows 11 PC 原生客户端全栈验收报告（2026-12-27）

> 状态：**Windows 11 PC 原生客户端全栈验收 PASS**（2026-12-27，基线 `origin/main @ 2c6bdd2`，缺陷基线 `0 P0 / 0 P1 / 0 P2`）。覆盖 daemon / 视觉基准测试、Phase 2A / 2B 全链路真机验证（`Award`、`InfrastCollect`、`MallInspect`、`FightInspect`、1-7 单次 `FightStart` 与战前/战后 `SanityInspect`）、默认只读红线与 `foreground_only` 聚焦守卫拦截、以及 `maa-desktop`（Tauri 2）7/7 只读 UI 验收。本报告不包含任何 GitHub PAT、bearer token、`daemon*.json` / discovery 文件内容或账号凭据。

## 1. 基线与测试环境

| 项 | 值 |
| --- | --- |
| 日期 / 基线 | `2026-12-27` / `origin/main @ 2c6bdd2`（`2c6bdd2bd38c61b3d4373b82b0e698798c357bce`） |
| 缺陷收敛基线 | `0 P0 / 0 P1 / 0 P2`（W1–W9 缺陷清零后基线） |
| 操作系统 / 工具链 | Windows 11（`Microsoft Windows NT 10.0.22631.0`），`rustc 1.100.1`，`cargo 1.100.1`，`node v24.18.0` |
| 游戏目标窗口 | 《明日方舟》PC 原生客户端（国服，`pc_window:明日方舟`），客户区 `1269×713`，`foreground_only` 模式，`hwnd:0x1e1e0a`（上一实例 `0x2e0ee2`） |
| daemon | Release `maad.exe` `0.1.0`（协议 `v1`，桌面验收时在线 PID `64072`） |
| 资源与 OCR | `CN · 4076 节点 / 2918 模板 · 285 警告`，OCR `PP-OCRv6_small_rec_infer / PP-OCRv6_small_det_infer` |

## 2. 缺陷收敛与真机关键修复

在 `0 P0 / 0 P1 / 0 P2` 收敛基线上，本轮 Win11 PC 原生客户端真机测试定位并合入 3 项关键修复：

| Commit | 摘要 | 变更范围 | 说明 / CI 验证 |
| --- | --- | --- | --- |
| `b14a825`（`b14a825c85ae32811d712abe8dda941279d835bb`） | `fix(controller): guard PrintWindow against hung windows to avoid wedging daemon` | `crates/maa-controller/src/win32_backend.rs`（`+128 / -12`） | 防护 `PrintWindow` 调用被挂起窗口阻塞导致 daemon 卡死 |
| `8fed018`（`8fed018e25a725c56faf85f67da27c19398ca0d5`） | `fix(task): match upstream MAA rectMove width/height replacement semantics` | `crates/maa-task/src/lib.rs`、`crates/maa-task/tests/a3.rs`（`+55 / -19`） | 对齐上游 MAA `rectMove` 宽高替换语义；修复真机 `Award`（`run-1798363360414-03`）周常页点击偏移超时 |
| `2c6bdd2`（`2c6bdd2bd38c61b3d4373b82b0e698798c357bce`） | `fix(task): widen FightStageTitle ROI left margin for native PC 16:9` | `crates/maa-task/src/slices/fight.rs`（`+27 / -1`） | `FIGHT_STAGE_TITLE_ROI` 由 `[890, 65, 110, 45]` 扩宽左边界至 `[850, 65, 150, 45]`，避免 1269×713 原生 16:9 截断 `OPERATION` 前缀；双路 4/4 全绿 GitHub Actions CI：分支 `fix/fight-stage-title-roi` run [`52112459251`](https://github.com/Yi41/maa-rs-community/actions/runs/52112459251) 与 `main` run [`52112222539`](https://github.com/Yi41/maa-rs-community/actions/runs/52112222539) |

## 3. Daemon 与视觉基准测试（`maa doctor --bench 5`）

| 指标 | 实测结果 |
| --- | --- |
| 总状态 | `ok=true` |
| 抓帧吞吐 | `40.39 FPS` |
| 帧耗时 | `p50 24.67 ms`、`p95 25.16 ms` |
| 异常帧 / 告警 | `0 black frames`、`0 warnings` |
| OCR 引擎 | `PP-OCRv6`（`PP-OCRv6_small_rec_infer`） |

## 4. Phase 2A / 2B 全链路真机验证

### 4.1 红线拦截、聚焦守卫与修复前 fail-closed 记录

所有修复前失败与护栏拦截记录均如实保留，与通过项并列：

- **默认只读红线拦截**：未传 `--direct-input` 的默认只读 `maad` 拒绝直写输入，返回 `-32001: direct_input_disabled`（0 点击）。
- **聚焦守卫与修复前运行记录**：

| Run ID | 任务 | 状态 / 原因 | 步数 / 耗时 | 关键观测与结论 |
| --- | --- | --- | --- | --- |
| `run-1798362570605-01` | `SanityInspect` | `completed` / `sanity_inspected` | `3` / `0.59 s` | 只读基线读取：`SanityOcr` 识别 `"201 \| 理智/201"`（score `0.9986`，`sanityLayout="lobby"`），0 点击 |
| `run-1798362853325-02` | `Award` | `failed` / `action_failed` | `7` / `1.35 s` | 失败节点 `TaskDefault`：`dispatch_dropped: window_not_focused`——验证 `foreground_only` 焦点守卫丢弃失焦点击 |
| `run-1798367993825-02` | `InfrastCollect` | `failed` / `action_failed` | `1` / `0.40 s` | 失败节点 `InfrastDefault`：`dispatch_dropped: window_not_focused`——再次验证 `foreground_only` 焦点守卫 |
| `run-1798363360414-03` | `Award`（`8fed018` 修复前） | `failed` / `timeout_no_next_matched` | `53` / `15.75 s` | 失败节点 `WeeklyTask`（attempt 21，`rectMove: [-150, 0, 100, 30]`）——暴露 `rectMove` 宽高替换语义差异，已在 `8fed018` 修复 |

### 4.2 正式真机任务验证汇总

| 切片 | Run ID | 状态 / 原因 | 步数 / 耗时 | 点击（accepted） | 关键 OCR / 模板证据与授权收尾 |
| --- | --- | --- | --- | --- | --- |
| Task 1：`Award` | `run-1798367565222-01` | `completed` / `completed` | `28` / `8.41 s` | `5/5` | `8fed018` 修复后完整通过：快捷切换回大厅 → 任务页 → 日常/周常领取，末节点 `Stop` |
| Task 2：`InfrastCollect` | `run-1798368846544-01` | `completed` / `infrast_collected` | `5` / `5.76 s` | `4/4` | 临时 `infrast:collect` 授权 `grant-1798368845112793200-3`（`used_count=4`，结束后立即撤销）；基建铃铛红点 `6 → 2`，单轮收取制造后右上角 toast 提示短暂遮挡剩余 2 项贸易站通知（见后置帧 `win32-9.png`） |
| Task 3：`MallInspect` | `run-1798368908378-02` | `completed` / `mall_inspected` | `4` / `2.61 s` | `2/2`（导航） | `CreditShop-CreditOcr` 读取 `creditBalance=14/300`（score `0.8891`），`soldOutVisible=true`、`purchasable=false`、`candidate=none`；因无可买白名单 `≤50` 信用点商品，安全跳过 `MallBuyCredit`（0 购买点击，`daily_ledger` 未变更） |
| Task 4a：`FightInspect`（1-7，代理锁定） | `run-1798369217883-03` | `failed` / `agent_not_ready` | `2` / `0.31 s` | `0` | `UsePrtsSuccess.png` score `0.4914 < 0.8000`——fail-closed，零点击 |
| Task 4a：`FightInspect`（1-7，代理启用） | `run-1798372187223-04` | `completed` / `fight_ready` | `2` / `0.31 s` | `0` | `UsePrtsSuccess.png` score `0.9166`（阈值 `0.8000`）——只读确认就绪 |
| Task 4b：`FightStart`（1-7，`2c6bdd2` 修复前） | `run-1798372198911-05` | `failed` / `blocked_node` | `1` / `0.31 s` | `0` | `FightStageTitle` OCR `"STION 1-7"`（score `0.9038`），触发 `fixed_stage_mismatch` 零点击拦截；临时授权 `grant-1798372198461548400-57` 零写入撤销；已在 `2c6bdd2` 修复 |
| Task 4b：`FightStart`（1-7 单次，不碎石/不吃药） | `run-1798372553282-01` | `completed` / `fight_completed` | `13` / `16.60 s` | `5/5` | 临时 `fight:start` 授权 `grant-1798372552559469100-3`（`used_count=5`，结束后立即撤销）；`FightStageTitle` OCR `"OPERATION 1-7"`（score `0.9762`）；`FightSanityGuard` 战前 `"196/201 \| -6"`（score `0.9998`）；战前 `StartButton1` OCR `"开始行动"`（score `0.9997`，`UsePrtsSuccess.png` score `0.9166`）；返回详情页 `StartButton1` OCR `"开始行动"`（score `0.9998`，`action=null` 只读终止，无二次开战点击） |
| Task 4b 后置：`SanityInspect`（大厅） | `run-1798372613598-02` | `completed` / `sanity_inspected` | `3` / `0.36 s` | `0` | `SanityOcr` 识别 `"190 \| 理智/201"`（score `0.9997`，`sanityLayout="lobby"`）——精确扣减 `-6`（`196 → 190`） |

### 4.3 策略授权收尾

全部临时消耗/写入授权均在对应运行结束后立即撤销，最终确认 `active_grants=0`、`policy_version=2`。

## 5. `maa-desktop`（Tauri 2）只读验收（7/7 PASS）

### 5.1 构建基线

- `node --check apps/desktop/src/main.js`：PASS
- `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --locked`：`1 passed; 0 failed`
- `scripts\windows\build-desktop.ps1`：编译产物 `apps/desktop/src-tauri/target/debug/maa-desktop.exe`（构建时间戳 `2026-12-27T13:30:00.0353073Z`）
- 本节验收对应的前端脚本指纹：`apps/desktop/src/main.js` SHA-256 前缀 `961c40ddb7a0`

### 5.2 只读验收清单（7/7 PASS）

验收方式：通过 Windows UI Automation + Win32 `PrintWindow` 实测连接在线只读 `maad`（PID `64072`，`owner=cli epoch=1`），全程零点击游戏窗口、零 RPC 报错。

| # | 验收项 | 结果 | 实测详情 |
| --- | --- | --- | --- |
| 1 | 顶部状态栏与自动连接 | PASS | 自动连接显示 `已连接`、`daemon 0.1.0 (协议 v1) · pid 64072`、`CN · 4076 节点 / 2918 模板 · 285 警告 · OCR PP-OCRv6_small_rec_infer` 及 `只读` 徽章 |
| 2 | 表面发现（`core.discover_surfaces`） | PASS | 列出 16 个可见窗口，含 `明日方舟 (hwnd:0x1e1e0a)`，状态 `connected · 1269×713 · pc_window` |
| 3 | 只读截图（`observe.screenshot`） | PASS | 返回 `✓ win32-35 · 1269×713`，零点击游戏 |
| 4 | Trace 表与历史回看 | PASS | 正常展示 `FightStart`（13/16）、`SanityInspect`（3/16）、顶部诊断条及选中节点 `SanityOcr` 的完整 JSON 详情 |
| 5 | 事件 / 日志流 | PASS | `事件流 已连接`、`实时日志 (34)`，零连接或 RPC 报错 |
| 6 | P2 W8 策略面板 / 折叠样式 / 草稿防覆写 | PASS | `[hidden]` 折叠态生效无重叠；在 `基础设置` / `策略与自动授权` / `无人值守` 修改共 6 项未保存草稿后失焦等待 4 s（跨越 2 s 轮询周期），草稿均未被后台回读覆写，随后已撤销未保存修改 |
| 7 | 黑匣子导出（`core.dump_blackbox`） | PASS | 导出至 `artifacts/maa-state/blackbox/manual-20261227T133633.203Z/`，含 8 帧缩略图 `frame_00.png`..`frame_07.png`（`320×180`，`total_frames_observed=31`、`keyframes_stored=8`、`black_frame=false`）及 `manifest.json`（`2889 bytes`） |

### 5.3 本地取证截图与 `961c40ddb7a0` 下观察到的轻微 UI 瑕疵

- 本地未入库取证截图（gitignored）：`target/desktop-acceptance-1-overview.png`、`target/desktop-acceptance-2-policy-settings.png`。
- 在 `main.js` SHA-256 `961c40ddb7a0` 基线下记录 3 处轻微非阻塞 UI 瑕疵（不影响功能与只读验收结论，已于本分支 `chore/win11-acceptance-and-ui-polish` 另行打磨至 `25f568fbaa80`）：
  1. **顶部状态栏 `#resource-info` 在 `1280px` 宽度下过早截断**：OCR 信息末尾被省略为 `O...`（完整文本保留在 tooltip `title` 中）。
  2. **固定运行卡 `最近动作` 行右侧截断与验证口径差异**：`ClickCorner · 点击矩形 [已下发] ...` 的右侧验证徽章被省略号截断，且直接读取动作行自身 `verification: unknown`（而主 `#diagnosis` 诊断条汇总 `win32-23 → win32-26` 后显示 `已验证`）。
  3. **窄侧栏排版偏紧**：嵌套 `最近放行 / 拒绝审计` 中的长 `command=<hex>` 字符串贴近右边界；`无人值守` 的多选框文案（如 `完成/失败本地通知`）出现异常折行。

## 6. 已知非阻塞限制与后续可选改进项

- **PC 原生客户端 `foreground_only` 焦点要求**：游戏窗口失焦时驱动按设计返回 `dispatch_dropped: window_not_focused` 并丢弃点击，需保持目标窗口前台聚焦执行主动操作。
- **周常任务页无全局一键领取横幅**：日常页支持一键领取，周常页无同等全局横幅；若后续扩展周常全领需单独处理。
- **`InfrastCollect` 单轮 toast 遮挡**：本次实测单轮收取制造后右上角 toast 短暂遮挡剩余 2 项贸易站通知（红点 `6 → 2`）；可选改进为等待 toast 消散或增加有界的二次通知检查。
- **`MallBuyCredit` 真机购买未触发**：因本轮实测信用点仅 `14/300` 且无可买白名单 `≤50` 信用点商品，安全跳过真实购买点击；离线跨层安全矩阵详见 [`daily-safety-closure.md`](daily-safety-closure.md)。
