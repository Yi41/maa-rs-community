# M2 日常任务资源覆盖扫描

> 由 `cargo run -p xtask -- m2-coverage` 生成（静态保守闭包；与 M1-A0 使用同一展开器）。
> 状态口径：`supported_m1` = 当前 M1 引擎已实现；`needs_m2_impl` = 当前明确缺项（运行期必须显式 `unsupported_*` 或先实现）；`unclassified` = 需补分类表。

- client variant: `CN`
- resource commit: `bf524a20b2c1028940f9fa00aeb46e11de65bde9`
- 扫描任务数: 6
- 未解析引用: 0
- 未归类项: 0

## 1. 任务入口与闭包规模

| 任务 | 扫描入口 | 可执行节点 | 继承基节点 | 扫描节点 | 边 | 未解析 | 缺项数 | 说明 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| Fight | `FightBegin`, `Fight` | 83 | 6 | 87 | 718 | 0 | 0 | 关卡/终端流程；依赖关卡配置，垂直切片暂不选 |
| Recruit | `RecruitBegin`, `Recruit` | 43 | 5 | 47 | 541 | 0 | 0 | 公开招募/寻访；依赖招募位与许可 |
| Infrast | `InfrastBegin`, `Infrast` | 47 | 6 | 52 | 937 | 0 | 0 | 基建换班；依赖设施/干员/排班配置 |
| Mall | `MallBegin`, `Mall` | 45 | 4 | 48 | 479 | 0 | 0 | 信用商店；不消耗理智 |
| Mission | `AwardBegin`, `Award` | 46 | 5 | 49 | 475 | 0 | 0 | tasks.json 无 Mission 键；MAA 以 Award/AwardBegin 表示任务奖励（需在 M2 接口层映射） |
| Award | `AwardBegin`, `Award` | 46 | 5 | 49 | 475 | 0 | 0 | 任务奖励领取；不消耗理智 |

## 2. 合并归类（算法 / 动作 / 字段）

### 算法

| 名称 | 出现节点数 | 状态 | 说明 | 节点 |
| --- | ---: | --- | --- | --- |
| `JustReturn` | 27 | `supported_m1` | M1 引擎已实现 | `AwardBegin`, `ClickCorner`, `ClickCornerAfterFailure`, `ClickCornerAfterPRTS`, `CloseCollectCredit`, `CloseStonePage` … 等 27 个 |
| `MatchTemplate` | 86 | `supported_m1` | M1 引擎已实现（含 maskRange/method/colorScales/colorWithClose/pureColor） | `AbandonAction`, `AnnihilationConfirm`, `AnnihilationPrtsRecordConfirm`, `Award`, `AwardFinished`, `BiliBiliNoMorePromptsNextTimeClose` … 等 86 个 |
| `OcrDetect` | 24 | `supported_m1` | M1 引擎已实现（contains/fullMatch；ocrReplace 等字段见字段表） | `BattleStartPre`, `BattleStartPreFlag`, `BiliBiliNoMorePromptsNextTime`, `CreditStoreOcr`, `FightMissionFailed`, `FightMissionFailedAndStop` … 等 24 个 |

### 动作

| 名称 | 出现节点数 | 状态 | 说明 | 节点 |
| --- | ---: | --- | --- | --- |
| `ClickRect` | 19 | `supported_m1` | 点击 specificRect 中心 | `ClickCorner`, `ClickCornerAfterFailure`, `ClickCornerAfterPRTS`, `CloseCollectCredit`, `CloseStonePage`, `CloseStonePageExceeded` … 等 19 个 |
| `ClickSelf` | 63 | `supported_m1` | 点击识别结果中心（支持 rectMove） | `AbandonAction`, `AnnihilationConfirm`, `AnnihilationPrtsRecordConfirm`, `BattleStartPre`, `BiliBiliNoMorePromptsNextTime`, `BiliBiliNoMorePromptsNextTimeClose` … 等 63 个 |
| `DoNothing` | 48 | `supported_m1` | 无设备动作 | `Award`, `AwardBegin`, `BattleStartPreFlag`, `CreditStoreFailed`, `EndOfAction`, `EndOfActionAnnihilation` … 等 48 个 |
| `Stop` | 5 | `supported_m1` | 结束任务链 | `AwardFinished`, `GoTerminalStopflag`, `OfflineConfirm`, `OfflineConfirmAfterBattle`, `RecruitFlag` |
| `Swipe` | 2 | `supported_m1` | specificRect→rectMove 滑动（specialParams=时长；highResolutionSwipeFix=true 未实现） | `SwipeToTheLeft`, `SwitchTheme@SwipeToLightTheme` |

### 字段

| 名称 | 出现节点数 | 状态 | 说明 | 节点 |
| --- | ---: | --- | --- | --- |
| `action` | 82 | `supported_m1` | 命中动作 | `AbandonAction`, `AnnihilationConfirm`, `AnnihilationPrtsRecordConfirm`, `Award`, `AwardFinished`, `BattleStartPre` … 等 82 个 |
| `algorithm` | 43 | `supported_m1` | 识别算法选择 | `AwardBegin`, `BattleStartPre`, `BiliBiliNoMorePromptsNextTime`, `ClickCorner`, `ClickCornerAfterPRTS`, `CloseCollectCredit` … 等 43 个 |
| `baseTask` | 30 | `supported_m1` | 完整字段/列表继承 | `BattleStartPreFlag`, `ClickCornerAfterFailure`, `CloseAnno`, `CloseAnnoSpecialAccess`, `CloseAnnoTexas`, `CloseStonePageExceeded` … 等 30 个 |
| `colorScales` | 2 | `supported_m1` | RGB/HSVCount 色域计数 | `PrtsStillLoading`, `SwitchTheme@ConfirmThemeChange` |
| `colorWithClose` | 1 | `supported_m1` | 色域计数闭运算 | `SwitchTheme@ConfirmThemeChange` |
| `exceededNext` | 11 | `supported_m1` | 超过 maxTimes 跳转 | `ClickCorner`, `ClickCornerAfterPRTS`, `CloseStonePage`, `FightMissionFailed`, `PrtsStillLoading`, `StartButton1` … 等 11 个 |
| `fullMatch` | 1 | `supported_m1` | OCR 整行精确匹配 | `StartToWakeUpOCR` |
| `maskRange` | 10 | `supported_m1` | 模板灰度掩码 | `AwardFinished`, `CreditShop-Bought`, `GameStart`, `InfrastDefault`, `MallDefault`, `PRTS1` … 等 10 个 |
| `maxTimes` | 18 | `supported_m1` | 节点最大尝试次数 | `BiliBiliNoMorePromptsNextTime`, `BiliBiliNoMorePromptsNextTimeClose`, `ClickCorner`, `ClickCornerAfterPRTS`, `CloseStonePage`, `CloseTaskAwardDouble` … 等 18 个 |
| `method` | 2 | `supported_m1` | 模板匹配方法（Ccoeff/HSVCount/RGBCount） | `PrtsStillLoading`, `SwitchTheme@ConfirmThemeChange` |
| `next` | 117 | `supported_m1` | 候选列表与表达式/前缀/模板展开 | `AbandonAction`, `AnnihilationConfirm`, `AnnihilationPrtsRecordConfirm`, `Award`, `AwardBegin`, `BiliBiliNoMorePromptsNextTime` … 等 117 个 |
| `onErrorNext` | 9 | `supported_m1` | 超时跳转 | `AnnihilationConfirm`, `FightMissionFailed`, `Infrast-Entry`, `Mall-Entry`, `Recruit-Entry`, `ReturnButton` … 等 9 个 |
| `postDelay` | 35 | `supported_m1` | 动作后延迟（可取消） | `BattleStartPre`, `ClickCornerAfterFailure`, `ClickCornerAfterPRTS`, `CloseTaskAward`, `CloseTaskAwardDouble`, `CollectCredit` … 等 35 个 |
| `preDelay` | 8 | `supported_m1` | 识别前延迟（可取消） | `AnnihilationPrtsRecordConfirm`, `BattleStartPre`, `EndOfActionThenStop`, `FightMissionFailed`, `FightMissionFailedAndStop`, `ReceiveAward`, `StartButton2`, `StartButton2TryAgain` |
| `rectMove` | 3 | `supported_m1` | ClickSelf/Swipe 目标偏移 | `DailyTask`, `SwipeToTheLeft`, `SwitchTheme@SwipeToLightTheme` |
| `reduceOtherTimes` | 9 | `supported_m1` | 跨节点次数削减（含表达式/乘数） | `AbandonAction`, `GameStart`, `OfflineConfirm`, `SR-TarotClose-AfterStart`, `StartButton1`, `StartButton2` … 等 9 个 |
| `roi` | 95 | `supported_m1` | ROI（1280×720 基准缩放） | `AbandonAction`, `AnnihilationConfirm`, `AnnihilationPrtsRecordConfirm`, `Award`, `AwardFinished`, `BattleStartPre` … 等 95 个 |
| `specialParams` | 2 | `supported_m1` | Swipe 时长；其他扩展参数运行期显式 unsupported | `SwipeToTheLeft`, `SwitchTheme@SwipeToLightTheme` |
| `specificRect` | 18 | `supported_m1` | ClickRect/Swipe 起点 | `ClickCorner`, `ClickCornerAfterPRTS`, `CloseCollectCredit`, `CloseStonePage`, `CloseTaskAward`, `CloseTaskAwardDouble` … 等 18 个 |
| `sub` | 5 | `supported_m1` | 子任务链递归；支持 subErrorIgnored | `Award`, `Fight`, `Infrast`, `Mall`, `Recruit` |
| `templThreshold` | 9 | `supported_m1` | 模板阈值（单值/数组） | `CreditShop-Bought`, `FromRecruitTagsPage@Return`, `GameStart`, `GoTerminalStopflag`, `InfrastEnteredFlag`, `QuickSwitch@Base` … 等 9 个 |
| `template` | 48 | `supported_m1` | 模板文件（单值/数组） | `Award`, `CloseAnnoBase`, `CreditShop-Bought`, `DailyTask`, `EndOfActionThenStop`, `Fight` … 等 48 个 |
| `text` | 19 | `supported_m1` | OCR 期望文本列表 | `BattleStartPre`, `BiliBiliNoMorePromptsNextTime`, `CreditStoreOcr`, `FightMissionFailed`, `FightMissionFailedAndStop`, `FromRecruitTagsPage` … 等 19 个 |

## 3. 按任务缺项

### Fight

- 缺项：无（当前闭包内算法/动作/字段均为 `supported_m1`）
- 算法：`JustReturn`×13 `supported_m1`；`MatchTemplate`×54 `supported_m1`；`OcrDetect`×20 `supported_m1`
- 动作：`ClickRect`×12 `supported_m1`；`ClickSelf`×40 `supported_m1`；`DoNothing`×30 `supported_m1`；`Stop`×3 `supported_m1`；`Swipe`×2 `supported_m1`
- 字段：`action`×52 `supported_m1`；`algorithm`×26 `supported_m1`；`baseTask`×20 `supported_m1`；`colorScales`×2 `supported_m1`；`colorWithClose`×1 `supported_m1`；`exceededNext`×11 `supported_m1`；`fullMatch`×1 `supported_m1`；`maskRange`×3 `supported_m1`；`maxTimes`×16 `supported_m1`；`method`×2 `supported_m1`；`next`×71 `supported_m1`；`onErrorNext`×5 `supported_m1`；`postDelay`×21 `supported_m1`；`preDelay`×7 `supported_m1`；`rectMove`×2 `supported_m1`；`reduceOtherTimes`×9 `supported_m1`；`roi`×62 `supported_m1`；`specialParams`×2 `supported_m1`；`specificRect`×11 `supported_m1`；`sub`×1 `supported_m1`；`templThreshold`×4 `supported_m1`；`template`×24 `supported_m1`；`text`×15 `supported_m1`

### Recruit

- 缺项：无（当前闭包内算法/动作/字段均为 `supported_m1`）
- 算法：`JustReturn`×4 `supported_m1`；`MatchTemplate`×33 `supported_m1`；`OcrDetect`×10 `supported_m1`
- 动作：`ClickRect`×3 `supported_m1`；`ClickSelf`×30 `supported_m1`；`DoNothing`×11 `supported_m1`；`Stop`×2 `supported_m1`；`Swipe`×1 `supported_m1`
- 字段：`action`×30 `supported_m1`；`algorithm`×13 `supported_m1`；`baseTask`×10 `supported_m1`；`colorScales`×1 `supported_m1`；`colorWithClose`×1 `supported_m1`；`exceededNext`×1 `supported_m1`；`fullMatch`×1 `supported_m1`；`maskRange`×3 `supported_m1`；`maxTimes`×7 `supported_m1`；`method`×1 `supported_m1`；`next`×38 `supported_m1`；`onErrorNext`×3 `supported_m1`；`postDelay`×12 `supported_m1`；`rectMove`×1 `supported_m1`；`reduceOtherTimes`×2 `supported_m1`；`roi`×39 `supported_m1`；`specialParams`×1 `supported_m1`；`specificRect`×4 `supported_m1`；`sub`×1 `supported_m1`；`templThreshold`×5 `supported_m1`；`template`×18 `supported_m1`；`text`×9 `supported_m1`

### Infrast

- 缺项：无（当前闭包内算法/动作/字段均为 `supported_m1`）
- 算法：`JustReturn`×7 `supported_m1`；`MatchTemplate`×36 `supported_m1`；`OcrDetect`×9 `supported_m1`
- 动作：`ClickRect`×6 `supported_m1`；`ClickSelf`×30 `supported_m1`；`DoNothing`×14 `supported_m1`；`Stop`×1 `supported_m1`；`Swipe`×1 `supported_m1`
- 字段：`action`×31 `supported_m1`；`algorithm`×14 `supported_m1`；`baseTask`×11 `supported_m1`；`colorScales`×1 `supported_m1`；`colorWithClose`×1 `supported_m1`；`exceededNext`×1 `supported_m1`；`fullMatch`×1 `supported_m1`；`maskRange`×4 `supported_m1`；`maxTimes`×6 `supported_m1`；`method`×1 `supported_m1`；`next`×45 `supported_m1`；`onErrorNext`×3 `supported_m1`；`postDelay`×14 `supported_m1`；`rectMove`×1 `supported_m1`；`reduceOtherTimes`×2 `supported_m1`；`roi`×40 `supported_m1`；`specialParams`×1 `supported_m1`；`specificRect`×7 `supported_m1`；`sub`×1 `supported_m1`；`templThreshold`×5 `supported_m1`；`template`×21 `supported_m1`；`text`×8 `supported_m1`

### Mall

- 缺项：无（当前闭包内算法/动作/字段均为 `supported_m1`）
- 算法：`JustReturn`×5 `supported_m1`；`MatchTemplate`×34 `supported_m1`；`OcrDetect`×9 `supported_m1`
- 动作：`ClickRect`×5 `supported_m1`；`ClickSelf`×30 `supported_m1`；`DoNothing`×11 `supported_m1`；`Stop`×1 `supported_m1`；`Swipe`×1 `supported_m1`
- 字段：`action`×31 `supported_m1`；`algorithm`×13 `supported_m1`；`baseTask`×10 `supported_m1`；`colorScales`×1 `supported_m1`；`colorWithClose`×1 `supported_m1`；`exceededNext`×1 `supported_m1`；`fullMatch`×1 `supported_m1`；`maskRange`×3 `supported_m1`；`maxTimes`×6 `supported_m1`；`method`×1 `supported_m1`；`next`×41 `supported_m1`；`onErrorNext`×3 `supported_m1`；`postDelay`×11 `supported_m1`；`rectMove`×1 `supported_m1`；`reduceOtherTimes`×2 `supported_m1`；`roi`×39 `supported_m1`；`specialParams`×1 `supported_m1`；`specificRect`×6 `supported_m1`；`sub`×1 `supported_m1`；`templThreshold`×3 `supported_m1`；`template`×17 `supported_m1`；`text`×8 `supported_m1`

### Mission

- 缺项：无（当前闭包内算法/动作/字段均为 `supported_m1`）
- 算法：`JustReturn`×6 `supported_m1`；`MatchTemplate`×35 `supported_m1`；`OcrDetect`×8 `supported_m1`
- 动作：`ClickRect`×5 `supported_m1`；`ClickSelf`×31 `supported_m1`；`DoNothing`×10 `supported_m1`；`Stop`×2 `supported_m1`；`Swipe`×1 `supported_m1`
- 字段：`action`×32 `supported_m1`；`algorithm`×13 `supported_m1`；`baseTask`×11 `supported_m1`；`colorScales`×1 `supported_m1`；`colorWithClose`×1 `supported_m1`；`exceededNext`×1 `supported_m1`；`fullMatch`×1 `supported_m1`；`maskRange`×4 `supported_m1`；`maxTimes`×7 `supported_m1`；`method`×1 `supported_m1`；`next`×41 `supported_m1`；`onErrorNext`×3 `supported_m1`；`postDelay`×12 `supported_m1`；`preDelay`×1 `supported_m1`；`rectMove`×2 `supported_m1`；`reduceOtherTimes`×2 `supported_m1`；`roi`×38 `supported_m1`；`specialParams`×1 `supported_m1`；`specificRect`×6 `supported_m1`；`sub`×1 `supported_m1`；`templThreshold`×3 `supported_m1`；`template`×18 `supported_m1`；`text`×7 `supported_m1`

### Award

- 缺项：无（当前闭包内算法/动作/字段均为 `supported_m1`）
- 算法：`JustReturn`×6 `supported_m1`；`MatchTemplate`×35 `supported_m1`；`OcrDetect`×8 `supported_m1`
- 动作：`ClickRect`×5 `supported_m1`；`ClickSelf`×31 `supported_m1`；`DoNothing`×10 `supported_m1`；`Stop`×2 `supported_m1`；`Swipe`×1 `supported_m1`
- 字段：`action`×32 `supported_m1`；`algorithm`×13 `supported_m1`；`baseTask`×11 `supported_m1`；`colorScales`×1 `supported_m1`；`colorWithClose`×1 `supported_m1`；`exceededNext`×1 `supported_m1`；`fullMatch`×1 `supported_m1`；`maskRange`×4 `supported_m1`；`maxTimes`×7 `supported_m1`；`method`×1 `supported_m1`；`next`×41 `supported_m1`；`onErrorNext`×3 `supported_m1`；`postDelay`×12 `supported_m1`；`preDelay`×1 `supported_m1`；`rectMove`×2 `supported_m1`；`reduceOtherTimes`×2 `supported_m1`；`roi`×38 `supported_m1`；`specialParams`×1 `supported_m1`；`specificRect`×6 `supported_m1`；`sub`×1 `supported_m1`；`templThreshold`×3 `supported_m1`；`template`×18 `supported_m1`；`text`×7 `supported_m1`

## 4. 任务级参数/配置依赖与显式未支持项（人工核对）

静态闭包 0 缺项仅表示 `tasks.json` 图内的算法/动作/字段均已被 M1 引擎覆盖；各日常任务的实际运行仍依赖任务级参数与配置（不在资源闭包内）：

| 任务 | 任务级输入/配置 | 当前 M2 状态 |
| --- | --- | --- |
| Fight | 关卡/终端配置、理智检查、作战参数 | 未实现；`task.append` 显式 `unsupported_capability` |
| Recruit | 招募位/许可/加急许可、公开招募与寻访参数 | 未实现；`task.append` 显式 `unsupported_capability` |
| Infrast | 基建顺序、设施/干员/排班配置 | 未实现；`task.append` 显式 `unsupported_capability` |
| Mall | 信用商店购买策略（shopping/buy_first/blacklist 等） | 未实现；`task.append` 显式 `unsupported_capability` |
| Mission | tasks.json 无 `Mission` 键 | 显式 `unsupported_capability` 并提示使用 `Award`（`alias_of=Award`），不静默跳过 |
| Award | 切片仅接受 `{}`；扩展参数（`award` 等）未实现 | **M2 垂直切片已实现**：CLI 完成 + GUI 勾选/运行/停止真机通过；非空参数显式 `unsupported_capability` |
