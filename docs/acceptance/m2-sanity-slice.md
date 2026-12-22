# M2：SanityInspect 只读切片

> 状态：**已实现；离线测试、CI 与 Win11 真机只读切片（1-7 详情页 + 大厅）均通过**。对应 ADR-007 P0-1。CI：[`51079866733`](https://github.com/Yi41/maa-rs-community/actions/runs/51079866733)（`main` @ `5a1341a`；后续文档/测试提交的 CI 见 [`STATUS.md`](../STATUS.md) §1）。人类 CLI 单次 grant 驱动 `FightStart` 已真机验证（`run-1797933103665-03`）；`maa-agent run` 未在真机执行，Agent 未执行 `FightStart`，且 Agent 的 `ai` 租约不能复用人类 grant。

## 范围

- 任务 `SanityInspect`，能力 `sanity:inspect`，默认 AutoAllow，内置预算 64 次 / run，空参数，一次截图，零点击。
- 只读取两个已实测安全界面，且同一帧上先确认没有危险弹窗：
  - **1-7 关卡详情页**：`StartButton1` 匹配、标题为 1-7，再识别理智区域 `[1080,15,190,55]`（与 `FightStart` 守卫使用同一个 ROI）。
  - **大厅**：两个独立锚点同时匹配且分数 ≥0.80——`UiTheme/Default/Terminal.png`（ROI `[844,58,268,272]`）与 `UiTheme/Default/EnterInfrast.png`（ROI `[930,540,230,180]`），再识别大厅理智区域 `[700,125,200,150]`；模板按精确资源路径绑定，避免 basename 冲突。
- 其他界面返回失败，不猜坐标。
- 成功原因 `sanity_inspected`；`SanityOcr` 节点的 `observation.params` 输出 `currentSanity` / `maxSanity`。失败时不输出数值。

## 解析规则

- 详情页格式：单行 `current/max`（如 `177/201`）。
- 大厅格式：`current` 位于 `理智/max` 上方且同 ROI 内水平重叠；当前值必须是唯一、置信度 ≥0.80 的纯数字行；缺失、歧义、低置信度、错误前缀都失败。
- 两种格式共同规则：恰好一个 `/`，数字为纯 ASCII 且无多余前导零，`max > 0`，允许 `current > max`，分数 ≥0.80。含 `/` 的行只要有一行不可信、格式错误或互相矛盾，整次读取失败；不从任意标签中刮数字。`FightStart` 原有的守卫解析没有改动。

## Policy

`sanity` 仍是硬红线标记。豁免只针对任务名 `SanityInspect` 本身（与 `FightInspect` 等现有任务相同）；`resource_kind=sanity` 和其他含 sanity 的任务名仍被拒绝。

## 验证记录

| 项 | 结果 |
| --- | --- |
| 1-7 详情页（真机只读） | **PASS**：`run-1797909510422-01`（`completed / sanity_inspected`），`SanityOcr` 输出 `currentSanity=117` / `maxSanity=201`，3 条 trace 全部 `action=null`，零点击；`maa-agent state` 投影 `sanity.current/max` 为 `observed`（带 `source{run_id, seq, frame_id, observed_at}` 与 `confidence≈0.99999`）。 |
| 大厅（真机只读，2026-12-22） | **PASS**：`run-1797947120868-01`（`completed / sanity_inspected`），3 条 trace 全部 `action=null`，零点击：`TerminalDefault` `0.99738` → `InfrastDefault` `0.99611` → `SanityOcr` `0.99994`，输出 `currentSanity=201` / `maxSanity=201`、`sanityLayout=lobby`（OCR `201 | 十 | 理智/201`）；`maa-agent state` 投影 `sanity.current/max` 为 `observed`（source run/seq=3/frame `adb-1`），`plan --goal examples/agent/spend-sanity.json` 解除阻塞（`plan_hash=12edc922b2803ec96801aaa6463ccd387c6ab5134248e64371da94bd76ccdbe4`，仍只规划 1 局并生成人工 grant 草案）。遮 UID 的 1280×720 大厅原图保存在 gitignored `artifacts/windows-m2-batch3-real/lobby-masked-uid.png`；仓库夹具 `testdata/lobby_sanity_roi.png` 来自该图的理智 ROI。 |
| `maa-agent plan`（真机只读） | **PASS**：`plan --goal examples/agent/spend-sanity.json`，`plan_hash=38177872d8daba5a0902ed9a6b1765d6516015fef9aace77d773fe4caaf85336`；`spend_sanity` 不再 blocked，计划为 `StartUp → FightStart`（消耗 6、条件 `sanity>=26`、`needs_approval`）`→ SanityInspect`，注明只规划 1/3 局，`verdict.ok=true`，仅生成 `fight:start` 人工 grant 草案并给出 `consuming_grant_lease_binding` 警告。 |
| 离线/门禁 | `cargo fmt` / `clippy -D warnings` / `cargo test --workspace --locked` / `xtask schemas --check` / `hash-manifest --check` 与 GUI/node 检查通过；CI `51079866733` 的 `linux` / `windows` / `desktop-windows` 全部通过（最新提交见 `STATUS.md` §1）。 |
| 终端页、其他关卡详情页、缺任一锚点的假大厅 | 离线/逻辑 fail-closed（大厅需两个锚点同时匹配；单锚点或低置信度 OCR 均失败关闭、不发布数值）。 |
| 理智溢出（`current > max`） | 离线解析单测通过；真机未单独验证溢出读数。 |
| 刷完一局返回详情页后再读 | `maa-agent run` 未在真机执行，Agent 未执行 `FightStart`；人类 CLI 单次 grant 驱动 `FightStart` 真机复验使用了独立的战前/战后 `SanityInspect`（`run-1797933009347-02` `182/201` → `run-1797933258034-04` `177/201`）；离线核验测试覆盖消耗 6 与自然回复差值（含 `84→79`、`60→55`）。 |

