# StartUp 闭包覆盖扫描（M1-A0）

> 由 `cargo run -p xtask -- startup-coverage --out docs/acceptance/startup-coverage.md` 生成，请勿手改；`--check` 用于 CI/本地复现校验。

## 扫描口径

- 起点：`StartUp`（client variant `CN`，资源 commit `bf524a20b2c1028940f9fa00aeb46e11de65bde9`）。
- 入口任务列表（取自上游 `StartUpTask.cpp` 的 ProcessTask 参数）：`StartAtHome`、`StartWithSanity`、`SwitchTheme@ToggleSettingsMenu`、`StartUpBegin`。
- 闭包边字段：`next` / `sub` / `exceededNext` / `onErrorNext`（`reduceOtherTimes` 只做字段归类，不当作可达边）。
- 语义：`#next/#sub/...` 展开目标任务的对应列表；`#self` 指当前任务；`#back` 无前缀时是调用栈回返（静态跳过）；`B@A` 隐式模板继承基任务字段，任务列表项按上游规则加 `B@` 前缀（`#` 开头加 `B` 前缀）；显式模板任务/`baseTask` 派生任务保留原名并一并统计其继承基任务；`+`/`^`/`*`/`()` 表达式按静态 over-approx（所有操作数并集），不会静默跳过。
- 不包含（闭包外，见决策节）：`StartGameTaskPlugin`（冷启动/重启）、`AccountSwitchTask`（切号）、登录失败重启循环。
- 隐式模板别名归一化到基任务原始节点，别名列表记录在节点表；闭包内所有算法、动作、语义字段都必须落入分类表，出现未归类项命令非零退出。

## 汇总

- 别名访问 99 个；唯一可执行原始节点 74 个；继承基任务 8 个；合计扫描原始节点 80 个；静态边 736 条。
- 未解析引用 0 个；未归类字段 0 个；表达式 over-approx 1 处。
- 算法分布：`JustReturn`=12，`MatchTemplate`=50，`OcrDetect`=18。
- 动作分布：`ClickRect`=13，`ClickSelf`=35，`DoNothing`=28，`Stop`=3，`Swipe`=1。

> 状态含义：`supported_m0` = M0 引擎已实现该算法/动作/字段的基础语义；`needs_m1_impl` = 在 StartUp 闭包内、A3 必须实现或运行期显式 `unsupported_*`；`decision_required` = 需在 A0 决策确认；`unclassified` = 未归类（不允许，出现即失败）。字段级能力优先于算法级结论。

## 算法归类

| 名称 | 节点数 | 状态 | 说明 | 涉及节点（最多列 12 个） |
|---|---:|---|---|---|
| `JustReturn` | 12 | `supported_m0` | M0 引擎已实现，无条件命中 | ClickCorner, ClickCornerAfterFailure, ClickCornerAfterPRTS, CloseStonePage, CloseStonePageExceeded, LoadingTextPostDelay, StartButton2WaitTime, StartUp@ClickCorner, StartUpBegin, StartUpThemes, SwitchTheme@SwipeToLightTheme, WaitAfterPRTS |
| `MatchTemplate` | 50 | `supported_m0` | M0 引擎已实现 Ccoeff 模板匹配；方法/掩码等字段级能力见字段归类 | AbandonAction, AnnihilationConfirm, AnnihilationPrtsRecordConfirm, BiliBiliNoMorePromptsNextTimeClose, CheckLevelUp, CloseAnno, CloseAnnoBase, CloseAnnoSpecialAccess, CloseAnnoTexas, CloseHomeSanity, EndOfAction, EndOfActionAnnihilation … (+38 更多) |
| `OcrDetect` | 18 | `supported_m0` | M0 引擎已实现 PP-OCRv6 行识别 + 文本包含匹配；fullMatch 等字段级能力见字段归类 | BattleStartPre, BattleStartPreFlag, BiliBiliNoMorePromptsNextTime, FightMissionFailed, FightMissionFailedAndStop, GameStartCheckResourceOCR, GameStartUpdateOCR, LoadingText, PRTS2, PRTS3, SR-TarotClose, SR-TarotClose-AfterStart … (+6 更多) |

## 动作归类

| 名称 | 节点数 | 状态 | 说明 | 涉及节点（最多列 12 个） |
|---|---:|---|---|---|
| `ClickRect` | 13 | `supported_m0` | 点击 specificRect 中心 | ClickCorner, ClickCornerAfterFailure, ClickCornerAfterPRTS, CloseStonePage, CloseStonePageExceeded, FromAnnihilation, FromStageSN, SR-TarotClose, SR-TarotClose-AfterStart, StageSNReturnFlag, StartButton1TryAgain, StartUp@ClickCorner … (+1 更多) |
| `ClickSelf` | 35 | `supported_m0` | 点击识别结果矩形中心 | AbandonAction, AnnihilationConfirm, AnnihilationPrtsRecordConfirm, BattleStartPre, BiliBiliNoMorePromptsNextTime, BiliBiliNoMorePromptsNextTimeClose, CheckLevelUp, CloseAnno, CloseAnnoBase, CloseAnnoSpecialAccess, CloseAnnoTexas, CloseHomeSanity … (+23 更多) |
| `DoNothing` | 28 | `supported_m0` | 不产生设备动作 | BattleStartPreFlag, EndOfAction, EndOfActionAnnihilation, EndOfActionThenStop, GameStartCheckResourceOCR, GameStartUpdateOCR, LoadingIcon, LoadingText, LoadingTextPostDelay, NoStone, PRTS1, PRTS2 … (+16 更多) |
| `Stop` | 3 | `supported_m0` | 结束任务链 | Home, OfflineConfirm, OfflineConfirmAfterBattle |
| `Swipe` | 1 | `needs_m1_impl` | 闭包内仅 SwitchTheme@SwipeToLightTheme；A3 需用 rectMove + specialParams 实现滑动，另需字段 highResolutionSwipeFix；未实现前必须显式 unsupported_action，不可静默 | SwitchTheme@SwipeToLightTheme |

## 字段归类

| 名称 | 节点数 | 状态 | 说明 | 涉及节点（最多列 12 个） |
|---|---:|---|---|---|
| `action` | 46 | `supported_m0` | 命中后的动作选择 | AbandonAction, AnnihilationConfirm, AnnihilationPrtsRecordConfirm, BattleStartPre, BattleStartPreFlag, BiliBiliNoMorePromptsNextTime, BiliBiliNoMorePromptsNextTimeClose, CheckLevelUp, ClickCorner, ClickCornerAfterPRTS, CloseAnnoBase, CloseHomeSanity … (+34 更多) |
| `algorithm` | 23 | `supported_m0` | 识别算法选择 | BattleStartPre, BiliBiliNoMorePromptsNextTime, ClickCorner, ClickCornerAfterPRTS, CloseStonePage, FightMissionFailed, FightMissionFailedAndStop, GameStartCheckResourceOCR, GameStartUpdateOCR, LoadingText, LoadingTextPostDelay, PRTS2 … (+11 更多) |
| `baseTask` | 19 | `needs_m1_impl` | 闭包内 19 个派生节点；M0 仅支持 algorithm/template/action 继承，A3 需完整字段/列表继承（含 #none、列表前缀） | BattleStartPreFlag, ClickCornerAfterFailure, CloseAnno, CloseAnnoSpecialAccess, CloseAnnoTexas, CloseStonePageExceeded, EndOfActionThenStop, NotDownloadVoice, PRTS2, PRTS3, SR-TarotClose-AfterStart, StartAtHome … (+7 更多) |
| `colorScales` | 2 | `needs_m1_impl` | 颜色计数匹配参数（PrtsStillLoading / SwitchTheme@ConfirmThemeChange） | PrtsStillLoading, SwitchTheme@ConfirmThemeChange |
| `colorWithClose` | 1 | `needs_m1_impl` | 颜色匹配闭运算参数（SwitchTheme@ConfirmThemeChange） | SwitchTheme@ConfirmThemeChange |
| `exceededNext` | 9 | `supported_m0` | 超过 maxTimes 后的跳转列表；A3 需覆盖 #next/#back 展开 | ClickCorner, ClickCornerAfterPRTS, CloseStonePage, FightMissionFailed, PrtsStillLoading, StartButton1, StoneConfirm, StoneConfirmWait, SwitchTheme@SelectLightTheme |
| `fullMatch` | 1 | `needs_m1_impl` | 整行精确匹配（StartToWakeUpOCR 使用；M0 仅 contains） | StartToWakeUpOCR |
| `maskRange` | 3 | `needs_m1_impl` | 模板匹配灰度掩码 [lo,hi]；影响 GameStart / PRTS1 / StartWithSanity，A3 必做 | GameStart, PRTS1, StartWithSanity |
| `maxTimes` | 14 | `supported_m0` | 节点最多尝试次数 | BiliBiliNoMorePromptsNextTime, BiliBiliNoMorePromptsNextTimeClose, ClickCorner, ClickCornerAfterPRTS, CloseStonePage, FightMissionFailed, LeidianGoogleFrameworkConfirm, OfflineConfirmImpl, PrtsStillLoading, StartUp, StoneConfirm, StoneConfirmWait … (+2 更多) |
| `method` | 2 | `needs_m1_impl` | 模板匹配方法（如 HSVCount/RGBCount）；M0 固定 Ccoeff，A3 需实现或运行期显式 unsupported_feature | PrtsStillLoading, SwitchTheme@ConfirmThemeChange |
| `next` | 65 | `supported_m0` | 命中后候选列表；M0 已支持基础解析（动态/模板展开受限，A3 补齐完整语义） | AbandonAction, AnnihilationConfirm, AnnihilationPrtsRecordConfirm, BiliBiliNoMorePromptsNextTime, BiliBiliNoMorePromptsNextTimeClose, CheckLevelUp, ClickCorner, ClickCornerAfterFailure, ClickCornerAfterPRTS, CloseAnnoBase, CloseHomeSanity, CloseStonePage … (+53 更多) |
| `onErrorNext` | 4 | `supported_m0` | 超时后的跳转列表；A3 需覆盖 #next/#back 展开 | AnnihilationConfirm, FightMissionFailed, ReturnButton, SwitchTheme@ReturnTheme |
| `postDelay` | 20 | `supported_m0` | 动作后延迟；注意上游 StartUpTask 对全链 task_delay x2 属外层配置，A3 需纳入 | BattleStartPre, ClickCornerAfterFailure, ClickCornerAfterPRTS, GameStart, GameStartCheckResourceOCR, GameStartUpdateOCR, LoadingTextPostDelay, PRTS1, PrtsStillLoading, SR-TarotClose, StartAtHome, StartButton1 … (+8 更多) |
| `preDelay` | 7 | `supported_m0` | 识别前延迟 | AnnihilationPrtsRecordConfirm, BattleStartPre, EndOfActionThenStop, FightMissionFailed, FightMissionFailedAndStop, StartButton2, StartButton2TryAgain |
| `rectMove` | 1 | `needs_m1_impl` | Swipe 终点矩形偏移（SwitchTheme@SwipeToLightTheme） | SwitchTheme@SwipeToLightTheme |
| `reduceOtherTimes` | 9 | `needs_m1_impl` | 跨节点次数削减（含 `ClickCornerAfterPRTS*10`、`(ClickCorner+WaitAfterPRTS+StartUpThemes)*10` 等表达式），A3 需计数器表 + 表达式求值 | AbandonAction, GameStart, OfflineConfirm, SR-TarotClose-AfterStart, StartButton1, StartButton2, StoneConfirm, UseMedicine, WaitAfterPRTS |
| `roi` | 57 | `supported_m0` | 识别 ROI（基准 1280x720，按实际帧缩放） | AbandonAction, AnnihilationConfirm, AnnihilationPrtsRecordConfirm, BattleStartPre, BiliBiliNoMorePromptsNextTime, BiliBiliNoMorePromptsNextTimeClose, CheckLevelUp, CloseAnno, CloseAnnoSpecialAccess, CloseAnnoTexas, CloseHomeSanity, EndOfAction … (+45 更多) |
| `specialParams` | 1 | `needs_m1_impl` | 动作附加参数；StartUp 闭包内为 Swipe duration（SwitchTheme@SwipeToLightTheme） | SwitchTheme@SwipeToLightTheme |
| `specificRect` | 10 | `supported_m0` | ClickRect/Swipe 使用的具体矩形 | ClickCorner, ClickCornerAfterPRTS, CloseStonePage, FromAnnihilation, FromStageSN, SR-TarotClose, StageSNReturnFlag, StartButton1TryAgain, SwitchTheme@SwipeToLightTheme, TodaysSupplies |
| `templThreshold` | 3 | `supported_m0` | 模板阈值（支持单值/与 template 等长数组） | GameStart, ReturnButton, UseMedicine |
| `template` | 23 | `supported_m0` | 模板文件名（支持单值/数组） | CloseAnnoBase, EndOfActionThenStop, FromAnnihilation, FromStageSN, Home, OfflineConfirmAfterBattle, OfflineConfirmImpl, PRTS1, PrtsStillLoading, ReturnButton, ReturnConfirm, StartAtHome … (+11 更多) |
| `text` | 14 | `supported_m0` | OcrDetect 期望文本列表 | BattleStartPre, BiliBiliNoMorePromptsNextTime, FightMissionFailed, FightMissionFailedAndStop, GameStartCheckResourceOCR, GameStartUpdateOCR, LoadingText, PRTS2, PRTS3, SR-TarotClose, StartButton1, StartToWakeUpOCR … (+2 更多) |

## 动态表达式静态近似

- `StartUp@(ClickCorner + WaitAfterPRTS + StartUpThemes)#next ^ #self`（按操作数并集纳入闭包）

## 闭包外/边界能力决策（需确认，不静默忽略、不擅自扩范围）

### D1 · 冷启动 App（start_game_enabled / StartGameTaskPlugin）（`closure_external`）

- 证据/位置：
  - 上游 StartUpTask.cpp：m_start_game_task_ptr = StartGameTaskPlugin；仅当 params.start_game_enabled=true 时启用；run() 开始先执行 m_start_game_task_ptr.run()
  - 登录未通过时进入 MaxRestartAttempts 循环调用 restart_game() 并 sleep(3000)
  - 上述插件/重启循环不在 ProcessTask 资源图内，因此不在本次静态闭包
- 待确认：M1-A 默认只支持“客户端已启动并停在开始唤醒界面”。start_game_enabled=true 时应显式返回 unsupported_capability/InvalidParams，还是允许忽略该参数？
- 建议：M1-A：显式拒绝 start_game_enabled=true（unsupported_capability 错误，context 注明 cold_start_out_of_scope），不静默忽略；冷启动/重试循环留到 M1-B 或 M2 单列任务。
- 状态：`open_for_confirmation`

### D2 · 账号切换（account_name / AccountSwitchTask）（`closure_external`）

- 证据/位置：
  - 上游 StartUpTask.cpp：m_account_switch_task_ptr = AccountSwitchTask；当 params.account_name 非空时启用，先切号再跑 m_start_up_task_ptr
  - StartUpParams 当前字段：client_type / start_game_enabled / extra（account_name 落在 extra）
- 待确认：M1-A 是否明确拒绝 account_name 非空请求？
- 建议：M1-A 显式拒绝 account_name（unsupported_capability），避免误走默认账号流程；M1-B 再评估账密/切号依赖。
- 状态：`open_for_confirmation`

### D3 · 登录弹窗 / 公告与活动弹层 / 更新提示 / 掉线确认（资源闭包内，需确认范围）（`closure_internal`）

- 证据/位置：
  - 入口 StartUpThemes.next 直接包含这些节点（经 StartUp@StartUpThemes#next 前缀展开）：登录=["StartLoginBServer", "StartToWakeUpOCR"]
  - 公告/活动/模拟器提示=["BiliBiliNoMorePromptsNextTime", "BiliBiliNoMorePromptsNextTimeClose", "CloseAnno", "CloseAnnoBase", "CloseAnnoSpecialAccess", "CloseAnnoTexas", "LeidianGoogleFrameworkConfirm", "NotDownloadVoice", "TodaysSupplies"]
  - 资源完整性/更新=["GameStartCheckResourceOCR", "GameStartUpdateOCR"]
  - 掉线确认/重连=["OfflineConfirm", "OfflineConfirmAfterBattle", "OfflineConfirmImpl", "StartUp@OfflineConfirm"]
  - 主题切换（SwitchTheme@*）=["SwitchTheme@AlreadySet", "SwitchTheme@CancelThemeChange", "SwitchTheme@ChangeTheme", "SwitchTheme@ChangeThemeSidePanel", "SwitchTheme@ConfirmThemeChange", "SwitchTheme@ReturnTheme", "SwitchTheme@SelectLightTheme", "SwitchTheme@SwipeToLightTheme", "SwitchTheme@ToggleSettingsMenu"]
  - 以上节点除 `SwitchTheme@SwipeToLightTheme`（Swipe，见 D5）外均为通用 MatchTemplate/OcrDetect + ClickSelf/ClickRect/DoNothing，无需新增专用算法；但“登录失败后重启客户端”“公告内容语义处理”不在闭包内
- 待确认：M1-A3 是否按上游资源原样支持这些 StartUp 闭包内节点（推荐），还是将登录/公告/更新/掉线弹窗列为本阶段 unsupported 并要求验收截图无这些遮挡？
- 建议：建议按资源原样支持（否则从“开始唤醒”或弹窗遮挡态无法到达主界面）；仅实现通用识别/点击语义，不扩大到公告解析、账密登录、重启客户端。
- 状态：`open_for_confirmation`

### D4 · PRTS/ClickCorner 分支静态可达的开始行动/结算相关节点（`closure_internal`）

- 证据/位置：
  - 路径：StartUpBegin.next → StartUp@PRTS#next → EndOfAction.next → ClickCorner.next（含 PreStartCheck/StartButton2 等）→ StartButton1/2、UseMedicine、UseStone、NoStone、StoneConfirm、Annihilation*、FightMissionFailed 等
  - 闭包内命中节点（35 个）：["AbandonAction", "AnnihilationConfirm", "AnnihilationPrtsRecordConfirm", "BattleStartPre", "BattleStartPreFlag", "CheckLevelUp", "ClickCorner", "ClickCornerAfterFailure", "ClickCornerAfterPRTS", "CloseStonePage", "CloseStonePageExceeded", "EndOfAction", "EndOfActionAnnihilation", "EndOfActionThenStop", "FightMissionFailed", "FightMissionFailedAndStop", "NoStone", "PRTS1", "PRTS2", "PRTS3", "PrtsErrorConfirm", "PrtsStillLoading", "SR-TarotClose", "SR-TarotClose-AfterStart", "StageSNReturnFlag", "StartButton1", "StartButton1TryAgain", "StartButton2", "StartButton2TryAgain", "StartButton2WaitTime", "StoneConfirm", "StoneConfirmWait", "UseMedicine", "UseStone", "WaitAfterPRTS"]
  - 它们由通用算法/字段表达；上游 StartUp 仅按此链滑动/点击，不会调度 Fight 任务
- 待确认：确认 M1-A 只实现闭包内节点语义，不因此开启任何 Fight/Recruit 等任务类型；若模拟器在开始唤醒界面流程中进入这些节点，按资源执行，不额外扩展任务范围。
- 建议：按闭包原样保留并纳入 A3 覆盖；不新增 Fight 等任务入口，M1-A 验收仍只跑 StartUp。
- 状态：`open_for_confirmation`

### D5 · A3 字段/动作实现优先级（含 Swipe、maskRange、fullMatch、method=HSVCount、reduceOtherTimes）（`closure_internal`）

- 证据/位置：
  - needs_m1_impl 字段：baseTask=19, colorScales=2, colorWithClose=1, fullMatch=1, maskRange=3, method=2, rectMove=1, reduceOtherTimes=9, specialParams=1
  - needs_m1_impl 动作：Swipe（节点 SwitchTheme@SwipeToLightTheme 存在=true）
  - 其中 StartToWakeUpOCR.fullMatch、GameStart.maskRange、GameStart.reduceOtherTimes 直接影响最常见启动路径；PrtsStillLoading/SwitchTheme@ConfirmThemeChange 的 HSVCount/RGBCount 依赖颜色计数实现
- 待确认：确认 A3 是否按“P0: baseTask/fullMatch/maskRange/reduceOtherTimes/#next/表达式 → P1: Swipe+rectMove+specialParams → P2: method=HSVCount/RGBCount+colorScales/colorWithClose”推进；P2 未完成前运行到相关节点必须显式 unsupported_feature。
- 建议：按上述 P0→P1→P2 实现；任何尚未实现的字段/动作在 Trace 中返回显式 unsupported_* reason，不得静默降级为 Ccoeff/contains/DoNothing。
- 状态：`open_for_confirmation`

## 闭包节点明细

| 节点 | 角色 | 算法 | 动作 | baseTask | 模板基任务 | 归一化别名 | 语义字段 |
|---|---|---|---|---|---|---|---|
| `AbandonAction` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@AbandonAction | action, next, reduceOtherTimes, roi |
| `AnnihilationConfirm` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@AnnihilationConfirm | action, next, onErrorNext, roi |
| `AnnihilationPrtsRecordConfirm` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@AnnihilationPrtsRecordConfirm | action, next, preDelay, roi |
| `BattleStartPre` | inherited_base | `OcrDetect` | `ClickSelf` | - | - | - | action, algorithm, postDelay, preDelay, roi, text |
| `BattleStartPreFlag` | executable | `OcrDetect` | `DoNothing` | `BattleStartPre` | - | StartUp@BattleStartPreFlag | action, baseTask |
| `BiliBiliNoMorePromptsNextTime` | executable | `OcrDetect` | `ClickSelf` | - | - | StartUp@BiliBiliNoMorePromptsNextTime | action, algorithm, maxTimes, next, roi, text |
| `BiliBiliNoMorePromptsNextTimeClose` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@BiliBiliNoMorePromptsNextTimeClose | action, maxTimes, next, roi |
| `CheckLevelUp` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@CheckLevelUp | action, next, roi |
| `ClickCorner` | inherited_base | `JustReturn` | `ClickRect` | - | - | - | action, algorithm, exceededNext, maxTimes, next, specificRect |
| `ClickCornerAfterFailure` | executable | `JustReturn` | `ClickRect` | `ClickCorner` | - | StartUp@ClickCornerAfterFailure | baseTask, next, postDelay |
| `ClickCornerAfterPRTS` | executable | `JustReturn` | `ClickRect` | - | - | StartUp@ClickCornerAfterPRTS | action, algorithm, exceededNext, maxTimes, next, postDelay, specificRect |
| `CloseAnno` | executable | `MatchTemplate` | `ClickSelf` | `CloseAnnoBase` | - | StartUp@CloseAnno | baseTask, roi |
| `CloseAnnoBase` | inherited_base | `MatchTemplate` | `ClickSelf` | - | - | - | action, next, template |
| `CloseAnnoSpecialAccess` | executable | `MatchTemplate` | `ClickSelf` | `CloseAnnoBase` | - | StartUp@CloseAnnoSpecialAccess | baseTask, roi |
| `CloseAnnoTexas` | executable | `MatchTemplate` | `ClickSelf` | `CloseAnnoBase` | - | StartUp@CloseAnnoTexas | baseTask, roi |
| `CloseHomeSanity` | executable | `MatchTemplate` | `ClickSelf` | - | - | - | action, next, roi |
| `CloseStonePage` | executable | `JustReturn` | `ClickRect` | - | - | StartUp@CloseStonePage | action, algorithm, exceededNext, maxTimes, next, specificRect |
| `CloseStonePageExceeded` | executable | `JustReturn` | `ClickRect` | `CloseStonePage` | - | StartUp@CloseStonePageExceeded | baseTask, next |
| `EndOfAction` | executable | `MatchTemplate` | `DoNothing` | - | - | StartUp@EndOfAction | next, roi |
| `EndOfActionAnnihilation` | executable | `MatchTemplate` | `DoNothing` | - | - | StartUp@EndOfActionAnnihilation | next, roi |
| `EndOfActionThenStop` | executable | `MatchTemplate` | `DoNothing` | `EndOfAction` | - | StartUp@EndOfActionThenStop | baseTask, next, preDelay, template |
| `FightMissionFailed` | executable | `OcrDetect` | `ClickSelf` | - | - | StartUp@FightMissionFailed | action, algorithm, exceededNext, maxTimes, next, onErrorNext, preDelay, roi, text |
| `FightMissionFailedAndStop` | executable | `OcrDetect` | `ClickSelf` | - | - | StartUp@FightMissionFailedAndStop | action, algorithm, next, preDelay, roi, text |
| `FromAnnihilation` | executable | `MatchTemplate` | `ClickRect` | - | - | StartUp@FromAnnihilation | action, next, roi, specificRect, template |
| `FromStageSN` | executable | `MatchTemplate` | `ClickRect` | - | - | StartUp@FromStageSN | action, next, roi, specificRect, template |
| `GameStart` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@GameStart | action, maskRange, next, postDelay, reduceOtherTimes, roi, templThreshold |
| `GameStartCheckResourceOCR` | executable | `OcrDetect` | `DoNothing` | - | - | StartUp@GameStartCheckResourceOCR | algorithm, next, postDelay, roi, text |
| `GameStartUpdateOCR` | executable | `OcrDetect` | `DoNothing` | - | - | StartUp@GameStartUpdateOCR | algorithm, next, postDelay, roi, text |
| `Home` | executable | `MatchTemplate` | `Stop` | - | - | - | action, roi, template |
| `LeidianGoogleFrameworkConfirm` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@LeidianGoogleFrameworkConfirm | action, maxTimes, next, roi |
| `LoadingIcon` | executable | `MatchTemplate` | `DoNothing` | - | - | StartUp@GameStart@LoadingIcon<br>StartUp@ReturnButton@LoadingIcon<br>StartUp@ReturnConfirm@LoadingIcon<br>StartUp@StartLoginBServer@LoadingIcon<br>StartUp@StartToWakeUp@LoadingIcon<br>StartUp@StartUpConnectingFlag@LoadingIcon<br>StartUp@WaitAfterPRTS@LoadingIcon<br>StartUpBegin@LoadingIcon | next, roi |
| `LoadingText` | executable | `OcrDetect` | `DoNothing` | - | - | StartUp@AnnihilationConfirm@LoadingText<br>StartUp@LoadingText<br>StartUp@ReturnButton@LoadingText<br>StartUp@StoneConfirmWait@LoadingText<br>StartUp@WaitAfterPRTS@LoadingText | algorithm, next, roi, text |
| `LoadingTextPostDelay` | executable | `JustReturn` | `DoNothing` | - | - | StartUp@AnnihilationConfirm@LoadingTextPostDelay<br>StartUp@LoadingTextPostDelay<br>StartUp@ReturnButton@LoadingTextPostDelay<br>StartUp@StoneConfirmWait@LoadingTextPostDelay<br>StartUp@WaitAfterPRTS@LoadingTextPostDelay | algorithm, next, postDelay |
| `NoStone` | executable | `MatchTemplate` | `DoNothing` | - | - | StartUp@NoStone | next, roi |
| `NotDownloadVoice` | executable | `MatchTemplate` | `ClickSelf` | `CloseAnnoBase` | - | StartUp@NotDownloadVoice | baseTask, roi |
| `OfflineConfirm` | inherited_base | `MatchTemplate` | `Stop` | - | - | - | action, next, reduceOtherTimes, roi |
| `OfflineConfirmAfterBattle` | executable | `MatchTemplate` | `Stop` | - | - | StartUp@OfflineConfirmAfterBattle | action, next, roi, template |
| `OfflineConfirmImpl` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@OfflineConfirmImpl | action, maxTimes, next, roi, template |
| `PRTS1` | executable | `MatchTemplate` | `DoNothing` | - | - | StartUp@PRTS1 | maskRange, next, postDelay, roi, template |
| `PRTS2` | executable | `OcrDetect` | `DoNothing` | `PRTS1` | - | StartUp@PRTS2 | algorithm, baseTask, roi, text |
| `PRTS3` | executable | `OcrDetect` | `DoNothing` | `PRTS1` | - | StartUp@PRTS3 | algorithm, baseTask, roi, text |
| `PrtsErrorConfirm` | executable | `MatchTemplate` | `DoNothing` | - | - | StartUp@PrtsErrorConfirm | next, roi |
| `PrtsStillLoading` | executable | `MatchTemplate` | `DoNothing` | - | - | StartUp@PrtsStillLoading | colorScales, exceededNext, maxTimes, method, next, postDelay, roi, template |
| `ReturnButton` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@ReturnButton | action, next, onErrorNext, roi, templThreshold, template |
| `ReturnConfirm` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@ReturnConfirm | action, next, roi, template |
| `SR-TarotClose` | inherited_base | `OcrDetect` | `ClickRect` | - | - | - | action, algorithm, next, postDelay, roi, specificRect, text |
| `SR-TarotClose-AfterStart` | executable | `OcrDetect` | `ClickRect` | `SR-TarotClose` | - | StartUp@SR-TarotClose-AfterStart | baseTask, reduceOtherTimes |
| `StageSNReturnFlag` | executable | `MatchTemplate` | `ClickRect` | - | - | StartUp@StageSNReturnFlag | action, next, roi, specificRect |
| `StartAtHome` | executable | `MatchTemplate` | `DoNothing` | `Home` | - | - | action, baseTask, next, postDelay, template |
| `StartButton1` | executable | `OcrDetect` | `ClickSelf` | - | - | StartUp@StartButton1 | action, algorithm, exceededNext, next, postDelay, reduceOtherTimes, roi, text |
| `StartButton1TryAgain` | executable | `OcrDetect` | `ClickRect` | `StartButton1` | - | StartUp@StartButton1TryAgain | action, baseTask, postDelay, specificRect |
| `StartButton2` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@StartButton2 | action, next, preDelay, reduceOtherTimes, roi, template |
| `StartButton2TryAgain` | executable | `MatchTemplate` | `ClickSelf` | `StartButton2` | - | StartUp@StartButton2TryAgain | baseTask, preDelay, template |
| `StartButton2WaitTime` | executable | `JustReturn` | `DoNothing` | - | - | StartUp@StartButton2WaitTime | algorithm, next, postDelay |
| `StartLoginBServer` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@StartLoginBServer | action, next, roi |
| `StartToWakeUp` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@StartToWakeUp | action, next, roi |
| `StartToWakeUpOCR` | executable | `OcrDetect` | `ClickSelf` | `StartToWakeUp` | - | StartUp@StartToWakeUpOCR | algorithm, baseTask, fullMatch, roi, text |
| `StartUp` | executable | `MatchTemplate` | `DoNothing` | - | - | - | action, maxTimes, next, postDelay, roi, template |
| `StartUp@ClickCorner` | executable | `JustReturn` | `ClickRect` | - | `ClickCorner` | - | next |
| `StartUp@OfflineConfirm` | executable | `MatchTemplate` | `DoNothing` | - | `OfflineConfirm` | - | action, template |
| `StartUpBegin` | executable | `JustReturn` | `DoNothing` | - | - | - | algorithm, next |
| `StartUpConnectingFlag` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@StartUpConnectingFlag | action, next, roi |
| `StartUpThemes` | executable | `JustReturn` | `DoNothing` | - | - | StartUp@StartUpThemes | algorithm, next |
| `StartWithSanity` | executable | `MatchTemplate` | `DoNothing` | - | - | - | maskRange, next, roi |
| `StoneConfirm` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@StoneConfirm | action, exceededNext, maxTimes, next, reduceOtherTimes, roi, template |
| `StoneConfirmWait` | executable | `MatchTemplate` | `DoNothing` | `StoneConfirm` | - | StartUp@StoneConfirmWait | action, baseTask, exceededNext, maxTimes, next, postDelay, template |
| `SwitchTheme@AlreadySet` | executable | `OcrDetect` | `DoNothing` | `SwitchThemeByNameAlreadySet` | - | StartUp@SwitchTheme@AlreadySet | baseTask, next |
| `SwitchTheme@CancelThemeChange` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@SwitchTheme@CancelThemeChange | action, next, roi, template |
| `SwitchTheme@ChangeTheme` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@SwitchTheme@ChangeTheme | action, next, roi |
| `SwitchTheme@ChangeThemeSidePanel` | executable | `MatchTemplate` | `ClickSelf` | `SwitchTheme@ChangeTheme` | - | StartUp@SwitchTheme@ChangeThemeSidePanel | baseTask, roi, template |
| `SwitchTheme@ConfirmThemeChange` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@SwitchTheme@ConfirmThemeChange | action, colorScales, colorWithClose, method, next, postDelay, roi, template |
| `SwitchTheme@ReturnTheme` | executable | `MatchTemplate` | `ClickSelf` | `ReturnButton` | - | StartUp@SwitchTheme@ReturnTheme | baseTask, next, onErrorNext, postDelay, template |
| `SwitchTheme@SelectLightTheme` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@SwitchTheme@SelectLightTheme | action, exceededNext, maxTimes, next, roi |
| `SwitchTheme@SwipeToLightTheme` | executable | `JustReturn` | `Swipe` | - | - | StartUp@SwitchTheme@SwipeToLightTheme | action, algorithm, maxTimes, next, postDelay, rectMove, specialParams, specificRect |
| `SwitchTheme@ToggleSettingsMenu` | executable | `MatchTemplate` | `ClickSelf` | - | - | StartUp@SwitchTheme@ToggleSettingsMenu | action, next, postDelay, roi, template |
| `SwitchThemeByNameAlreadySet` | inherited_base | `OcrDetect` | `DoNothing` | - | - | - | action, algorithm, next, roi, text |
| `TodaysSupplies` | executable | `OcrDetect` | `ClickRect` | - | - | StartUp@TodaysSupplies | action, algorithm, next, roi, specificRect, text |
| `UseMedicine` | executable | `MatchTemplate` | `DoNothing` | - | - | StartUp@UseMedicine | next, reduceOtherTimes, roi, templThreshold |
| `UseStone` | executable | `MatchTemplate` | `DoNothing` | - | - | StartUp@UseStone | next, roi |
| `WaitAfterPRTS` | executable | `JustReturn` | `DoNothing` | - | - | StartUp@WaitAfterPRTS | algorithm, next, reduceOtherTimes |

