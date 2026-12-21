# M2-B B0：Mail 邮件领取覆盖扫描与最小计划（归档）

> **归档状态（2026-12-22 更新）**：本文件原为 B0 只读覆盖扫描报告，已纳入 `docs/README.md` 索引归档；下文第 1–3 节保留 2026-12-21 基线扫描事实。**当前实现与实际真机结论以 [`m2-mail-slice.md`](m2-mail-slice.md) 为准**：
> - 已按本方案 A 实现 `MailInspect`（`mail:inspect`，默认 AutoAllow）与 `MailClaim`（`mail:claim`，默认 Ask，仅 human/gui/cli 可显式授权），空参数 `{}`；通用 `Mail` 仍为 `unsupported / task:consuming`；`Mission -> Award` 映射未变。
> - `docs/acceptance/m2-mail-slice.md` 记录离线/回放测试、无红点大厅早退真机 PASS，以及 2026-12-22 复核：当前账号无可领红点邮件，`MailClaim` 按 `MailWithoutAward` 早退、未触发 Ask 拒绝 / 授权领取路径；带红点补验仍待有可领邮件时执行。
> - 本归档文件最初未跟踪不作为“当前状态”依据；后续状态变更只需更新 `STATUS.md` 与 `m2-mail-slice.md`。

> 以下为 2026-12-21 B0 历史扫描内容：**当时尚未实现代码、未执行真机写操作**。仓库基线：`feature/p0-write-consistency` @ `1017ca1`；上游固定快照：MaaAssistantArknights `bf524a20b2c1028940f9fa00aeb46e11de65bde9`。
> 本报告不包含 token / write_key / discovery / `daemon*.json` 内容。

## 1. 扫描口径

- 使用了与 `xtask` 的 `startup_coverage.rs` / `m2_coverage.rs` 相同的静态保守闭包口径：扫描 `next`、`sub`、`exceededNext`、`onErrorNext`，展开 `baseTask`、`@` 模板前缀、`#self` / `#back` / `#next`、表达式与 `reduceOtherTimes`；不静默跳过未解析引用或未归类字段。
- 同一脚本先对照现有 `Award`：得到 `46 executable / 5 inherited / 49 scanned / 475 edges`，与 `docs/acceptance/m2-coverage.md` 完全一致，确认口径一致。
- Mail 资源合并 91 个任务 JSON 后共 4076 个节点，扫描入口为 `MailBegin`、`Mail`；仅 `MailBegin` 也得到相同闭包。

## 2. 上游入口、参数与当前支持状态

### 2.1 资源入口

`vendor/MaaAssistantArknights/resource/tasks/tasks.json` 中 Mail 相关原始节点：

- `MailBegin`：`algorithm=JustReturn`、`action=DoNothing`，`next` 为 `MailReturnToHome`、`MailReturnToHome@QuickSwitch@ToHome#next`、`MailReturnToHome@ReturnButtons#next`、`ReceiveMail`、`Mail@OfflineConfirm`。
- 核心链：`MailBegin` → `MailReturnToHome`（`baseTask=Home`、`action=DoNothing`）→ `Mail`（`ClickSelf`）→ `ReceiveMail`（`ClickSelf`）→ `ReceivedAllMail`（`HSVCount` + `colorScales`）→ `CloseTaskMail` / `CloseTaskMailDouble`（`baseTask=CloseTaskAward*`，`ClickRect`）。
- 模板资产已存在于 `resource/template/Award/Mail/`：`Mail.png`、`MailWithoutAward.png`、`ReceiveMail.png`、`ReceivedAllMail.png`。

### 2.2 上游 TaskType 与默认参数（重要发现）

核对上游固定快照的 `src/MaaCore/Task/Interface/AwardTask.h/.cpp`：

- 上游公开任务类型只有 **`Award`**；`AwardTask::TaskType = "Award"`，没有独立 `TaskType = "Mail"`。
- `AwardTask` 构造时创建多个子 `ProcessTask`，其中 Mail 子任务使用 **`mail_task_ptr->set_tasks({ "MailBegin" })`**。
- `AwardTask::set_params()` 默认值是：
  - `award = true`
  - **`mail = false`**（默认不领取邮件）
  - `recruit = false`、`orundum = false`、`mining = false`、`specialaccess = false`、`signinevent = false`
- 因此上游语义是：通过 `Award` 参数中的 `mail: true` 开启 Mail 子任务；`Mail` 本身只是资源节点/子任务入口，不是独立公开任务类型。

当前 `maa-rs` 状态（B0 基线事实；**2026-12-22 已由 B1 实现更新**，见本文件顶部归档说明与 [`m2-mail-slice.md`](m2-mail-slice.md)）：

- 基线 B0 时 `task.catalog` 只有 `StartUp`、`Award`；`Award` 只接受空对象 `{}`（此点仍成立），对 `Mail` 任务类型按未支持任务拒绝。
- B0 时 `Mail` 任务类型属于 `Unsupported`，`MailBegin` 闭包没有执行入口；`Award` 当前仍不执行 Mail 子任务。
- 现已按方案 A 实现 `MailInspect` / `MailClaim`（空参数 `{}`）；`Mission → Award` 映射保持不变：`validate_task_params("Mission")` 仍显式返回 `alias_of="Award"`，不得改成 Mail。

### 2.3 B1 入口/参数建议（待用户确认）

- **推荐方案 A（最小垂直切片）**：新增 maa-rs 显式任务类型 `Mail`，参数只接受 `{}`；执行入口 `initial_tasks=["MailBegin"]`，`retry_times=20`、`task_delay_ms=500`（与当前 `Award` 包装器一致）。在协议/ADR 中明确标注：这是 maa-rs 对上游 `Award.params.mail` 子开关的显式拆分，并非上游原生独立 TaskType；`Mission` 仍映射 `Award`，不改映射。
- **方案 B（严格上游单一 TaskType）**：扩展 `Award` 参数支持 `{"mail": true}`（或 `{"award": false, "mail": true}`）并让一个 run 执行多个子任务。该方案会改变现有 `Award` 只接受 `{}` 的已验证契约，且需要重做 Award 真机/离线回归，不建议作为 M2-B 最小切片。
- 结论：若确认采用方案 A，必须在 `docs/adr/ADR-005-policy-diagnosis-automation.md` 或新增 ADR 记录此偏差，避免后续误认为上游存在独立 `Mail` 任务类型。

## 3. 静态闭包覆盖结果

### 3.1 闭包规模

| 任务 | 扫描入口 | 可执行节点 | 继承基节点 | 扫描节点并集 | 边 | 未解析 | 未归类 | 缺项 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Mail | `MailBegin`, `Mail` | 45 | 7 | 50 | 602 | 0 | 0 | 0 |

`unresolved=[]`、`unclassified=[]`、`dynamic_expressions=[]`。闭包内所有算法/动作/字段都被现有 M1 引擎标记为 `supported_m1`；**资源层没有 `Unsupported`/`Unknown` 缺项**。但这只说明静态识别/动作/字段已被引擎实现，不代表 Mail 任务入口或真机路径已经验证。

### 3.2 支持状态总览

| 维度 | Verified | Implemented | Unsupported | Unknown |
| --- | --- | --- | --- | --- |
| 资源闭包识别/动作/字段 | 现有证据覆盖的 `ClickRect` 动作、7 个字段（见下表） | 其余 14 个字段、4 个动作、3 个算法，全部节点 `supported_m1` | 0 | 0（静态闭包无未解析/未归类） |
| `Mail` 任务入口与执行器 | 0（尚未实现） | 0 | **是**：`task.append` 当前按未知任务拒绝，`Award` 只接受 `{}` 不执行 Mail | 真机行为未验证；B1 实现前不可宣称已支持 |

### 3.3 算法 / 动作 / 字段分类

口径：`Verified` = 现有 `m2_coverage.rs` 证据表中被具名离线段/夹具覆盖的项；`Implemented` = 引擎已实现、Mail 路径尚未做专项离线/真机验证；`Unsupported`/`Unknown` 为资源闭包缺项（本闭包均为 0）。

**算法（3 类，共 50 节点）**

| 算法 | 节点数 | 状态 | 说明 |
| --- | ---: | --- | --- |
| `JustReturn` | 7 | Implemented | 无条件命中 |
| `MatchTemplate` | 35 | Implemented | 含 `maskRange`、`method`、`colorScales`、`colorWithClose`、模板数组等 |
| `OcrDetect` | 8 | Implemented | 含 `fullMatch` 等 |

**动作（5 类，共 50 节点）**

| 动作 | 节点数 | 状态 | 说明 |
| --- | ---: | --- | --- |
| `ClickRect` | 7 | Verified | 点击 `specificRect` 中心（含 `CloseTaskAward*` 相关） |
| `ClickSelf` | 29 | Implemented | 点击识别结果中心 |
| `DoNothing` | 11 | Implemented | 无设备动作 |
| `Stop` | 2 | Implemented | 结束任务链 |
| `Swipe` | 1 | Implemented | `SwitchTheme@SwipeToLightTheme` |

**字段（21 类，按出现节点数统计）**

| 字段 | 出现节点数 | 状态 | 说明 |
| --- | ---: | --- | --- |
| `action` | 30 | Implemented | 命中动作 |
| `algorithm` | 12 | Implemented | 识别算法选择 |
| `baseTask` | 13 | Verified | 字段/列表继承 |
| `colorScales` | 2 | Implemented | 色域计数 |
| `colorWithClose` | 1 | Implemented | 色域闭运算 |
| `exceededNext` | 1 | Verified | 超过 `maxTimes` 跳转 |
| `fullMatch` | 1 | Verified | OCR 整行匹配 |
| `maskRange` | 2 | Verified | 模板灰度掩码 |
| `maxTimes` | 7 | Implemented | 最大尝试次数 |
| `method` | 2 | Implemented | `Ccoeff` / `HSVCount` |
| `next` | 41 | Verified | 候选列表/模板展开 |
| `onErrorNext` | 2 | Verified | 超时跳转 |
| `postDelay` | 13 | Implemented | 动作后延迟 |
| `rectMove` | 1 | Implemented | 目标偏移 |
| `reduceOtherTimes` | 2 | Verified | 跨节点次数削减 |
| `roi` | 38 | Implemented | 1280×720 基准 ROI |
| `specialParams` | 1 | Implemented | Swipe 时长 |
| `specificRect` | 6 | Implemented | ClickRect/Swipe 起点 |
| `templThreshold` | 4 | Implemented | 模板阈值 |
| `template` | 17 | Implemented | 模板文件（单值/数组） |
| `text` | 7 | Implemented | OCR 期望文本 |

### 3.4 闭包节点分组（全部 50 个）

| 组别 | 数量 | 节点 |
| --- | ---: | --- |
| Mail 核心链 | 10 | `MailBegin`、`MailReturnToHome`、`Mail`、`MailWithoutAward`、`ReceiveMail`、`ReceivedAllMail`、`CloseTaskMail`、`CloseTaskMailDouble`、`CloseTaskAward`、`CloseTaskAwardDouble` |
| 加载态辅助 | 3 | `LoadingIcon`、`LoadingText`、`LoadingTextPostDelay`（以及 `Mail@LoadingText`、`ReceiveMail@LoadingText`、`ReceivedAllMail@LoadingText` 等别名） |
| Home/QuickSwitch/返回 | 9 | `Home`、`QuickSwitch@Base`、`QuickSwitch@Confirm`、`QuickSwitch@ToHome@Entry`、`QuickSwitch@ToHome@Open`、`ReturnButton`、`ReturnConfirm`、`FromAnnihilation`、`FromStageSN` |
| 公告/关闭浮层 | 6 | `CloseAnnoBase`、`CloseAnno`、`CloseAnnoSpecialAccess`、`CloseAnnoTexas`、`NotDownloadVoice`、`TodaysSupplies` |
| 主题切换回退 | 10 | `SwitchTheme@AlreadySet`、`SwitchTheme@CancelThemeChange`、`SwitchTheme@ChangeTheme`、`SwitchTheme@ChangeThemeSidePanel`、`SwitchTheme@ConfirmThemeChange`、`SwitchTheme@ReturnTheme`、`SwitchTheme@SelectLightTheme`、`SwitchTheme@SwipeToLightTheme`、`SwitchTheme@ToggleSettingsMenu`、`SwitchThemeByNameAlreadySet` |
| 启动/登录/离线确认回退 | 12 | `OfflineConfirm`、`OfflineConfirmImpl`、`GameStart`、`GameStartCheckResourceOCR`、`GameStartUpdateOCR`、`StartLoginBServer`、`StartToWakeUp`、`StartToWakeUpOCR`、`StartUpConnectingFlag`、`BiliBiliNoMorePromptsNextTime`、`BiliBiliNoMorePromptsNextTimeClose`、`LeidianGoogleFrameworkConfirm` |

**完整节点表见附录 A。**

## 4. 危险节点与副作用核对

### 4.1 直接消耗/购买/账号切换

- **直接购买 / 消耗理智 / 源石 / 公招加急 / 抽卡**：闭包内没有对应动作节点或动作参数；没有 `Mall`/`Store`/`Recruit`/`Orundum` 任务链节点。
- **账号切换**：没有账号切换节点；`StartToWakeUp` / `StartToWakeUpOCR` / `StartLoginBServer` 只是登录/唤醒界面点击（见下），不是切号。
- **客户端更新**：`GameStartUpdateOCR`（OCR 文案“正在释放神经递质”“MB”）与 `GameStartCheckResourceOCR`（资源完整性检查）是 **`DoNothing`** 等待/识别节点，不点击确认更新、不执行下载；但其出现在闭包中，必须显式标注。
- **公告/登录相邻节点**：`StartToWakeUp`、`StartToWakeUpOCR` 可点击“开始唤醒/登录/登/录”；`StartLoginBServer` 可点击登录/服务器确认；`StartUpConnectingFlag`、`LeidianGoogleFrameworkConfirm`、`BiliBiliNoMorePromptsNextTime*` 为启动/模拟器/B 站提示点击。它们属于启动回退分支，不是邮件领取主路径。

### 4.2 需要特别标出的风险节点（不能静默跳过）

| 节点 | 风险类别 | 原始行为 | 处理要求 |
| --- | --- | --- | --- |
| `TodaysSupplies` | 商业/商城入口风险 | `OcrDetect("今日配给")` + `ClickRect`（ROI `[500,50,300,150]`，`specificRect [1000,1,270,340]`） | 不确认是否为纯关闭浮层还是进入礼包/商城页；B1 必须阻断/显式处理，不能作为普通邮件路径静默点击 |
| `StartToWakeUp` / `StartToWakeUpOCR` / `StartLoginBServer` | 登录/账号界面前置交互 | `ClickSelf` 点击“开始唤醒/登录”区域 | 只在异常回退分支可达；B1 应 fail-closed 或显式记录，不得静默把登录页当邮件页 |
| `GameStartUpdateOCR` / `GameStartCheckResourceOCR` | 客户端更新/资源检查 | OCR 识别更新释放/资源完整性文案，`action=DoNothing` | 无更新确认动作；但仍需标为“更新/检查相关”，B1 真机/离线测试覆盖并断言不执行确认更新动作 |
| `SwitchTheme@*`（10 个节点） | 客户端主题设置副作用（非资源消耗） | 可点击设置/主题、滑动/切换主题并确认；`SwitchTheme@ReturnTheme` 结束 | 属于全局返回 Home 的回退分支；应显式列为设置副作用，不静默走过 |
| `OfflineConfirm` | 掉线处理 | 当前资源 `action=Stop`；其 `next` 中 `OfflineConfirmImpl` 仅作为模板展开的防御性分支进入 | 不得静默重连/继续；`Stop` 行为保留，B1 离线矩阵覆盖断线分支 |

### 4.3 为什么静态闭包会出现这些节点

- `Mail@OfflineConfirm` 是模板前缀节点；展开 `OfflineConfirm` → `OfflineConfirmImpl` 的 `next` 中包含 `StartUpThemes#next`，从而静态闭包包含整个启动/登录/更新回退集合（`Mail@StartUpThemes#next` 继续带 `Mail@` 前缀展开）。
- `MailReturnToHome` 基于 `Home`；`Home@QuickSwitch@ToHome#next`、`Home@ReturnButtons#next`、`CloseAnnos#next` 把 QuickSwitch、ReturnButton、CloseAnno 全局回退链带入；`ReturnButton.next` 含 `CloseAnnos#next`，因此 `TodaysSupplies` 可达。
- 这些是静态保守闭包的**可达性包含**，正常主路径不应走到；但“正常主路径不应走到”不能替代运行时保护。B1 必须通过测试/防护确保这些分支不会被当作普通 Mail 奖励领取静默执行。

## 5. Policy 结论与理由

**建议：Mail 若按最小切片实现，应使用 `task:start`，`consuming=false`，`irreversible=false`，不归为 `task:consuming`。**

理由：

1. Mail 的正常领取流程是打开邮箱、点击领取、关闭奖励弹窗、返回 Home；不消耗理智/源石/公招加急许可，不执行购买、抽卡、账号切换或不可逆操作。按 `TASK_POLICY_METADATA` 的语义，普通奖励领取与已验证的 `Award` 同类。
2. 上游默认 `Award.params.mail=false`；`mail=true` 只是开启邮件领取子任务，不引入新的消耗资源类型。
3. `is_hard_redline_request` 的 marker 表（`HARD_REDLINE_MARKERS`）目前没有匹配 `"Mail"` 的项，因此 Mail 不会被硬红线误伤；但 `maa-core/src/policy.rs` 的 `safe_task_input` 目前只显式允许 `StartUp | Award`，B1 必须加入 `Mail`，否则 `source=task_engine` 的 `input:tap/swipe` 会降级为默认 `ask`，在无人工授权时失败。
4. **前提条件**：上述分类仅在 B1 对 §4.2 的回退危险节点做显式保护/阻断并验证后成立；若决定无保护地执行完整静态闭包（包括 `TodaysSupplies` 商业入口和登录/主题切换回退），则应重新评估 Policy 分类，至少不能宣称“只领取邮件、不触达商业/登录界面”。不能为了绕过风险直接标成 `task:consuming`，因为实际主路径无消耗。

## 6. 最小垂直切片计划（B1，待确认后再实现）

### 6.1 入口与参数

- 建议新增任务类型 `Mail`，仅接受 `{}`；非空参数返回 `InvalidParams` + `reason_code=unsupported_capability`（与 `Award` 当前空参数契约一致）。
- 引擎入口：`initial_tasks=["MailBegin"]`；`retry_times=20`、`task_delay_ms=500`、`times_limits` 为空（`Mail` 包装器放在 `crates/maa-task/src/lib.rs`，与 `run_award` 并列）。
- 不修改 `Mission → Award`；不做 `Mail` ← `Mission` 别名，不改变现有 Award 结果/trace 格式。

### 6.2 预计改动的 crate / 文件

| crate / 文件 | 改动 |
| --- | --- |
| `crates/maa-types/src/task.rs` | `TASK_POLICY_METADATA` 增加 `Mail: task:start, consuming=false, irreversible=false`；更新策略元数据测试 |
| `crates/maa-types/src/policy.rs` | 明确把 `Mail` 加入安全任务例外列表（不是硬红线）；确认 marker/未知任务仍 fail-closed |
| `crates/maa-core/src/policy.rs` | `safe_task_input` 允许 `task_type=Some("Mail")` 的 `input:tap/swipe`；补充 `Mail` 的在内建预算/auto_allow 测试 |
| `crates/maa-core/src/lib.rs` | `validate_task_params` 接受 `Mail` 且仅接受 `{}`；`task.append` 支持类型列表/错误消息包含 Mail；`execute_run` 分派 `"Mail" => maa_task::run_mail`；`control.rs::automation_start` 保持 StartUp/Award 不变 |
| `crates/maa-task/src/lib.rs` | 新增 `run_mail` 包装器；若确认需要安全防护，增加 `ProcessTaskOptions`/runner 的显式节点阻断/异常回退策略，保证 `TodaysSupplies`/登录/更新/主题回退不会被静默执行 |
| `crates/maa-replay/src/lib.rs` | import/分发 `"Mail" => run_mail`；支持 Mail 的离线回放与差分 |
| `crates/maa-ipc/src/server.rs` | `task.catalog` 增加 Mail 条目（`implemented: true`、空参数 schema、`policy_capability/consuming/irreversible` 来自元数据）；保持 `rpc.discover` 方法集合与 schema 必选字段不变 |
| `apps/desktop/src/main.js`（及必要的 Tauri/冒烟脚本） | `task.catalog` 渲染与 `addSelectedTasks` 已对非 StartUp 任务发送 `{}`，预计只需验证/必要时调整选择状态；GUI 勾选 Mail 能追加 `{"type":"Mail","params":{}}` |
| `crates/maa-mcp/src/policy.rs` | 更新工具描述中的支持任务列表（StartUp/Award/Mail）；不新增加方法，不放开 `--allow-consuming` 默认拒绝 |
| `xtask/src/m2_coverage.rs` | 在 `M2_TASKS` 加入 `Mail`（若纳入生成报告则更新 `tasks.len()` 断言与 `docs/acceptance/m2-coverage.md`）；或保留独立 `m2-mail-coverage.md` |
| `testdata/m2_matrix.json`、`docs/acceptance/m2-matrix.md` | 增加 Mail 行：离线/Mock 通过后标 `Implemented`，不伪造 `Verified`；`m2_matrix_agrees_with_task_append` 自动核对 `task.append`/`task.catalog` |
| `crates/maa-core/tests/core_flow.rs` / `crates/maa-ipc/tests/observe_ux.rs` / `crates/maa-ipc/tests/p0_write_consistency.rs` | 覆盖 task.append/catalog、Mission→Award 不变、Mail 空参数与非法参数、Policy `task:start` 与 input auto_allow、无 consuming、非空参数拒绝 |
| `crates/maa-replay/tests/mail_matrix.rs`（新增） | Mail 离线/Mock 矩阵（见 6.3） |
| `docs/acceptance/m2-mail-slice.md`（B1 后新增） | B1 实现与真机验收记录（真机未跑前不得写 PASS） |

### 6.3 测试与离线 fixture

1. **资源/静态扫描**：保留或纳入 `xtask m2_coverage`，断言 Mail 闭包 `unresolved=0, unclassified=0, gaps=0`；节点/字段/动作计数与本报告一致；Mail 4 张模板资产存在。
2. **Mail Mock/离线矩阵（`crates/maa-replay/tests/mail_matrix.rs`）**：用最小 fixture resource（`MailBegin` → `Mail` → `ReceiveMail` → `ReceivedAllMail` / `CloseTaskMail` → Stop）和 Mock/Surface 录制帧验证：
   - 有邮件：点击领取并完成，trace `task_type=Mail`、`chain=Mail`；
   - 无邮件/已领取：走 `MailWithoutAward`/`ReceivedAllMail` 不误点领取；
   - 弹窗/关闭奖励：`CloseTaskMail`/`CloseTaskMailDouble` 分支；
   - 重复执行确定性（decision stream 一致）；
   - 暂停/停止边界后不再发送输入；
   - 断线/抓帧失败显式 failed/capture_failed，不伪报 completed；
   - Policy：`task:start` auto-allow、`input:tap/swipe` 计入 run 预算、不要求 consuming grant；
   - 危险回退：构造 `TodaysSupplies`/`StartToWakeUp`/`GameStartUpdateOCR`/`OfflineConfirm` 命中帧，断言按 B1 选定的显式防护策略停止/拒绝/记录，不静默点击；
   - 未知任务/非空 Mail 参数仍 `unsupported_capability`，`Mission` 仍 `alias_of=Award`。
3. **回放**：录制一条 Mail Mock run 的 `trace.jsonl` + frames，使用 `xtask replay --task-type Mail` 验证与原 run decision 一致；不修改 OCR/视觉栈、NodeTrace schema 必填字段。
4. **GUI/CLI**：`task.catalog` 出现 Mail（已实现、空参数 schema）；GUI 勾选 Mail 后队列为 `Mail {}`；CLI `maa task append --type Mail --params '{}'` 正常进入 pending；非空参数和 Mission 行为保持拒绝/别名提示。
5. **真机安全步骤（B1 经确认后才执行，B0 现在不执行）**：
   - 环境：MuMu `127.0.0.1:16384`、1280×720、真实 maad + GUI，先做 CLI/状态确认；
   - 前置：从主界面开始，邮箱至少有 1 封真实未领取邮件；确认当前无更新/登录/公告弹窗；不点击商城/作战/公招/基建；不执行任何消耗性动作；
   - 观察：运行 `Mail`，核对 trace 节点仅走核心邮箱/返回路径且 `trace.jsonl == trace.query`；检查 `input:tap/swipe` 的 Policy 审计计数；结束后核对游戏账号资源未减少（只读记录前后资源界面或日志，不伪造）；若出现 `TodaysSupplies`、`StartToWakeUp`、`GameStartUpdateOCR`、`OfflineConfirm` 或其他回退分支，立即停止并回传，不算通过；
   - GUI：验证关闭 GUI 后 daemon 继续、重开接回租约、停止屏障/command_id 幂等/旧 epoch 等既有 P0 回归不退化（复用已有脚本，不新增消耗性操作）。
6. **构建与仓库检查**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --locked --no-fail-fast -- --test-threads=1`、`xtask schemas --check`、`hash-manifest --check`（若 schema/hash 未变应保持通过）；不触碰 `feature/pc-surface-poc`（`9b7a545`）和 `review/p2`（`e3e2a05`）。

### 6.4 风险与阻塞

1. **上游 TaskType 语义阻塞（需确认）**：上游没有独立 `Mail` TaskType，Mail 只是 `Award.params.mail=true` 的子任务；采用方案 A 需在 ADR 明确偏差，采用方案 B 则改动更大且破坏 Award 当前空参数契约。
2. **危险回退节点阻塞**：静态闭包含 `TodaysSupplies`（商业入口风险）、登录/唤醒点击、更新 OCR 等待、主题切换设置副作用；B1 必须先确定“阻断/受限子图/fail-closed”策略，未解决前不得宣称 Mail 真机安全通过，也不能把危险分支静默跳过。
3. **Policy 接线遗漏风险**：`safe_task_input`、`TASK_POLICY_METADATA`、`task.catalog`、`validate_task_params`、`execute_run` 分散在多个 crate；任何一处漏改都会导致输入变成 ask 被拒绝、catalog 与 append 不一致，或 `Mission` 映射被误改。
4. **真机邮箱状态不确定性**：邮件红点/已领取状态、公告浮层、加载 OCR 文案可能受版本影响；B1 必须先离线矩阵覆盖，再由用户确认真机安全步骤；本轮 B0 未执行任何真机写操作。
5. **范围控制**：不把 Mail 加入自动化定时调度（`automation_start`/`automation.configure` 仍只允许 StartUp/Award）；不改 JSON-RPC 方法名、`rpc.discover` 方法集合、NodeTrace/schema 必填字段、1280×720 基准及 OCR/视觉栈。

---

## 附录 A：Mail 闭包完整节点表

| 节点 | 角色 | 算法 | 动作 | baseTask | 字段 |
| --- | --- | --- | --- | --- | --- |
| `BiliBiliNoMorePromptsNextTime` | executable | OcrDetect | ClickSelf | - | action,algorithm,maxTimes,next,roi,text |
| `BiliBiliNoMorePromptsNextTimeClose` | executable | MatchTemplate | ClickSelf | - | action,maxTimes,next,roi |
| `CloseAnno` | executable | MatchTemplate | ClickSelf | `CloseAnnoBase` | baseTask,roi |
| `CloseAnnoBase` | inherited_base | MatchTemplate | ClickSelf | - | action,next,template |
| `CloseAnnoSpecialAccess` | executable | MatchTemplate | ClickSelf | `CloseAnnoBase` | baseTask,roi |
| `CloseAnnoTexas` | executable | MatchTemplate | ClickSelf | `CloseAnnoBase` | baseTask,roi |
| `CloseTaskAward` | inherited_base | JustReturn | ClickRect | - | action,algorithm,next,postDelay,specificRect |
| `CloseTaskAwardDouble` | inherited_base | JustReturn | ClickRect | - | action,algorithm,maxTimes,next,postDelay,specificRect |
| `CloseTaskMail` | executable | JustReturn | ClickRect | `CloseTaskAward` | baseTask,next |
| `CloseTaskMailDouble` | executable | JustReturn | ClickRect | `CloseTaskAwardDouble` | baseTask,next |
| `FromAnnihilation` | executable | MatchTemplate | ClickRect | - | action,next,roi,specificRect,template |
| `FromStageSN` | executable | MatchTemplate | ClickRect | - | action,next,roi,specificRect,template |
| `GameStart` | executable | MatchTemplate | ClickSelf | - | action,maskRange,next,postDelay,reduceOtherTimes,roi,templThreshold |
| `GameStartCheckResourceOCR` | executable | OcrDetect | DoNothing | - | algorithm,next,postDelay,roi,text |
| `GameStartUpdateOCR` | executable | OcrDetect | DoNothing | - | algorithm,next,postDelay,roi,text |
| `Home` | executable | MatchTemplate | Stop | - | action,roi,template |
| `LeidianGoogleFrameworkConfirm` | executable | MatchTemplate | ClickSelf | - | action,maxTimes,next,roi |
| `LoadingIcon` | executable | MatchTemplate | DoNothing | - | next,roi |
| `LoadingText` | executable | OcrDetect | DoNothing | - | algorithm,next,roi,text |
| `LoadingTextPostDelay` | executable | JustReturn | DoNothing | - | algorithm,next,postDelay |
| `Mail` | executable | MatchTemplate | ClickSelf | - | action,next,postDelay,roi |
| `MailBegin` | executable | JustReturn | DoNothing | - | algorithm,next |
| `MailReturnToHome` | executable | MatchTemplate | DoNothing | `Home` | action,baseTask,next,template |
| `MailWithoutAward` | executable | MatchTemplate | DoNothing | - | postDelay,roi,templThreshold |
| `NotDownloadVoice` | executable | MatchTemplate | ClickSelf | `CloseAnnoBase` | baseTask,roi |
| `OfflineConfirm` | executable | MatchTemplate | Stop | - | action,next,reduceOtherTimes,roi |
| `OfflineConfirmImpl` | executable | MatchTemplate | ClickSelf | - | action,maxTimes,next,roi,template |
| `QuickSwitch@Base` | inherited_base | MatchTemplate | ClickSelf | - | action,maskRange,postDelay,templThreshold,template |
| `QuickSwitch@Confirm` | executable | MatchTemplate | ClickSelf | - | action,next,roi,template |
| `QuickSwitch@ToHome@Entry` | executable | MatchTemplate | ClickSelf | `QuickSwitch@Base` | baseTask,next,roi,template |
| `QuickSwitch@ToHome@Open` | executable | MatchTemplate | ClickSelf | `QuickSwitch@Base` | baseTask,next,roi,template |
| `ReceiveMail` | executable | MatchTemplate | ClickSelf | - | action,next,roi |
| `ReceivedAllMail` | executable | MatchTemplate | DoNothing | - | colorScales,method,next,roi |
| `ReturnButton` | executable | MatchTemplate | ClickSelf | - | action,next,onErrorNext,roi,templThreshold,template |
| `ReturnConfirm` | executable | MatchTemplate | ClickSelf | - | action,next,roi,template |
| `StartLoginBServer` | executable | MatchTemplate | ClickSelf | - | action,next,roi |
| `StartToWakeUp` | executable | MatchTemplate | ClickSelf | - | action,next,roi |
| `StartToWakeUpOCR` | executable | OcrDetect | ClickSelf | `StartToWakeUp` | algorithm,baseTask,fullMatch,roi,text |
| `StartUpConnectingFlag` | executable | MatchTemplate | ClickSelf | - | action,next,roi |
| `SwitchTheme@AlreadySet` | executable | OcrDetect | DoNothing | `SwitchThemeByNameAlreadySet` | baseTask,next |
| `SwitchTheme@CancelThemeChange` | executable | MatchTemplate | ClickSelf | - | action,next,roi,template |
| `SwitchTheme@ChangeTheme` | executable | MatchTemplate | ClickSelf | - | action,next,roi |
| `SwitchTheme@ChangeThemeSidePanel` | executable | MatchTemplate | ClickSelf | `SwitchTheme@ChangeTheme` | baseTask,roi,template |
| `SwitchTheme@ConfirmThemeChange` | executable | MatchTemplate | ClickSelf | - | action,colorScales,colorWithClose,method,next,postDelay,roi,template |
| `SwitchTheme@ReturnTheme` | executable | MatchTemplate | ClickSelf | `ReturnButton` | baseTask,next,onErrorNext,postDelay,template |
| `SwitchTheme@SelectLightTheme` | executable | MatchTemplate | ClickSelf | - | action,exceededNext,maxTimes,next,roi |
| `SwitchTheme@SwipeToLightTheme` | executable | JustReturn | Swipe | - | action,algorithm,maxTimes,next,postDelay,rectMove,specialParams,specificRect |
| `SwitchTheme@ToggleSettingsMenu` | executable | MatchTemplate | ClickSelf | - | action,next,postDelay,roi,template |
| `SwitchThemeByNameAlreadySet` | inherited_base | OcrDetect | DoNothing | - | action,algorithm,next,roi,text |
| `TodaysSupplies` | executable | OcrDetect | ClickRect | - | action,algorithm,next,roi,specificRect,text |