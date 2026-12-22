# M2：SanityInspect 只读切片

> 状态：**已实现；离线测试、CI 与 Win11 真机只读切片均通过**。对应 ADR-007 P0-1。CI：[`51010459140`](https://github.com/Yi41/maa-rs-community/actions/runs/51010459140)。`maa-agent run` 未在真机执行，Agent 未执行 `FightStart`、未验证 grant 实际审批执行、未做大厅理智读取。

## 范围

- 任务 `SanityInspect`，能力 `sanity:inspect`，默认 AutoAllow，内置预算 64 次 / run，空参数，一次截图，零点击。
- 只在 **1-7 关卡详情页**读取：同一帧上依次确认没有危险弹窗、`StartButton1` 匹配、标题为 1-7，再识别理智区域 `[1080,15,190,55]`（与 `FightStart` 守卫使用同一个 ROI）。
- 大厅及其他界面返回失败。仓库中没有大厅理智的实测坐标，不猜。
- 成功原因 `sanity_inspected`；`SanityOcr` 节点的 `observation.params` 输出 `currentSanity` / `maxSanity`。失败时不输出数值。

## 解析规则

恰好一个 `/`，两侧为纯 ASCII 数字且无多余前导零，`max > 0`，允许 `current > max`，分数 ≥0.80。含 `/` 的行只要有一行不可信、格式错误或互相矛盾，整次读取失败。`FightStart` 原有的守卫解析没有改动。

## Policy

`sanity` 仍是硬红线标记。豁免只针对任务名 `SanityInspect` 本身（与 `FightInspect` 等现有任务相同）；`resource_kind=sanity` 和其他含 sanity 的任务名仍被拒绝。

## 验证记录

| 项 | 结果 |
| --- | --- |
| 1-7 详情页（真机只读） | **PASS**：`run-1797909510422-01`（`completed / sanity_inspected`），`SanityOcr` 输出 `currentSanity=117` / `maxSanity=201`，3 条 trace 全部 `action=null`，零点击；`maa-agent state` 投影 `sanity.current/max` 为 `observed`（带 `source{run_id, seq, frame_id, observed_at}` 与 `confidence≈0.99999`）。 |
| `maa-agent plan`（真机只读） | **PASS**：`plan --goal examples/agent/spend-sanity.json`，`plan_hash=38177872d8daba5a0902ed9a6b1765d6516015fef9aace77d773fe4caaf85336`；`spend_sanity` 不再 blocked，计划为 `StartUp → FightStart`（消耗 6、条件 `sanity>=26`、`needs_approval`）`→ SanityInspect`，注明只规划 1/3 局，`verdict.ok=true`，仅生成 `fight:start` 人工 grant 草案并给出 `consuming_grant_lease_binding` 警告。 |
| 离线/门禁 | `cargo fmt` / `clippy -D warnings` / `cargo test --workspace --locked` / `xtask schemas --check` / `hash-manifest --check` 与 GUI/node 检查通过；CI `51010459140` 的 `linux` / `windows` / `desktop-windows` 全部通过。 |
| 大厅、终端页、其他关卡详情页 | 离线/逻辑 fail-closed（无实测大厅 ROI）；大厅真机未验证。 |
| 理智溢出（`current > max`） | 离线解析单测通过；真机未单独验证溢出读数。 |
| 刷完一局返回详情页后再读 | `maa-agent run` 未在真机执行，Agent 未执行 `FightStart`；离线核验测试覆盖消耗 6 与自然回复差值（含 `84→79`、`60→55`），grant 实际审批执行未验证。 |
