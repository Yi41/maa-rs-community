# M2：AwardInspect 只读切片

> 状态：**骨架，待 Win11 编译和真机只读验证**。编写时没有编译，也没有运行测试。

## 范围

- 任务 `AwardInspect`，能力 `award:inspect`，默认 AutoAllow，内置预算 64 次 / run，空参数，一次截图，零点击。
- **人工先打开任务页**，切片不导航、不滚动、不领取。
- 只回答**当前打开的标签页**。日常标签有没有奖励，不能推断周常标签。

## 判断依据

全部复用锁定资源（`bf524a2`）已有的模板和 ROI，没有新增坐标。

| 节点 | ROI | 用途 |
| --- | --- | --- |
| `WeeklyTask` | `[400,0,880,100]` | “周常任务”标签的未选中样式，说明停在任务页的其他标签 |
| `AwardFinished` | `[400,0,880,100]` | 同一标签的选中样式。名字来自上游用法，**不代表奖励已领完** |
| `ReceiveAward` | `[950,50,330,150]` | “收集全部”按钮，上游会点击，这里只看 |

- 任一标签样式匹配才算确认页面；都不匹配则 `blocked_node / UnknownSurface`。
- 按钮匹配：`claimable=true`。分数比阈值低 0.15 以上：`claimable=false`。介于两者之间：`award_uncertain`，运行失败，不输出结论。
- 0.15 是工程余量，没有经过真机标定。
- 危险弹窗检查与 `InfrastInspect` 相同，命中即零点击失败。

输出在 `AwardClaimState` 节点：`claimable`、`section`（`weekly` / `other` / `unknown`）、`scope=open_tab_only`、`pageScore`、`buttonScore`。上游没有可直接使用的数量识别，因此不输出可领取数量。

## 已知限制

- “不可领取”的依据是**没看到按钮**，资源里没有能证明“已全部领完”的模板。列表还在加载时可能误报 `false`，真机要重点看这一项。
- `Award` 领奖任务的权限没有变：它原本就是默认自动放行，不是 Ask。`AwardInspect` 的结果不会触发或解锁它。

## 待 Win11 验证

| 场景 | 期望 |
| --- | --- |
| 日常标签，有可领取奖励 | `completed / award_inspected`，`claimable=true`，`section=other` |
| 周常标签，有可领取奖励 | `claimable=true`，`section=weekly` |
| 两个标签，都没有可领取奖励 | `claimable=false`，记录 `buttonScore` 用来核对 0.15 余量 |
| 刚进入页面、列表未加载完 | 记录结果，确认是否会误报 `false` |
| 大厅、其他页面、领取弹窗打开时 | `failed`，零点击 |
