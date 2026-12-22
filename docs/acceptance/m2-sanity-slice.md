# M2：SanityInspect 只读切片

> 状态：**源码与测试骨架，未编译、未真机**。对应 ADR-007 P0-1。

## 范围

- 任务 `SanityInspect`，能力 `sanity:inspect`，默认 AutoAllow，内置预算 64 次 / run，空参数，一次截图，零点击。
- 只在 **1-7 关卡详情页**读取：同一帧上依次确认没有危险弹窗、`StartButton1` 匹配、标题为 1-7，再识别理智区域 `[1080,15,190,55]`（与 `FightStart` 守卫使用同一个 ROI）。
- 大厅及其他界面返回失败。仓库中没有大厅理智的实测坐标，不猜。
- 成功原因 `sanity_inspected`；`SanityOcr` 节点的 `observation.params` 输出 `currentSanity` / `maxSanity`。失败时不输出数值。

## 解析规则

恰好一个 `/`，两侧为纯 ASCII 数字且无多余前导零，`max > 0`，允许 `current > max`，分数 ≥0.80。含 `/` 的行只要有一行不可信、格式错误或互相矛盾，整次读取失败。`FightStart` 原有的守卫解析没有改动。

## Policy

`sanity` 仍是硬红线标记。豁免只针对任务名 `SanityInspect` 本身（与 `FightInspect` 等现有任务相同）；`resource_kind=sanity` 和其他含 sanity 的任务名仍被拒绝。

## 待 Win11 验证

| 项 | 期望 |
| --- | --- |
| 1-7 详情页 | `completed / sanity_inspected`，读数与画面一致，`dispatched_total=0` |
| 大厅、终端页、其他关卡详情页 | `failed / blocked_node`，零点击 |
| 理智溢出（`current > max`） | 正常读取 |
| 刷完一局返回详情页后再读 | 数值下降 6，允许自然回复差值 |
