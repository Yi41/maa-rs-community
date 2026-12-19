# maa-rs M2-UX 增量覆盖包（基线 `00cc7d0`）

> 非官方社区重写，AGPL-3.0，不冒充官方 MAA。本包**只含改动/新增文件**，不含 vendor / target / artifacts / daemon*.json / daemon.write.json / discovery / token / exe / dll。

## ⚠️ 验证状态（先读）

本轮在**没有 Rust 工具链**的环境里完成（只改代码，未编译）。所以：

- **Rust 改动未编译、未跑测试**：`maa-core`、`maa-ipc`、`src-tauri/main.rs` 与新测试 `observe_ux.rs`。可能有编译错误或 `cargo fmt` 格式差异，必须在你本地跑一遍。
- **已实际验证的**只有前端：`node --check main.js` 通过；用 jsdom + 假 daemon 跑了冒烟测试，覆盖接回租约、二次确认接管、只读截图、run 视图、队列筛选、日志级别和搜索、设置校验、ADB 断开提示和复制诊断，无运行时错误；Chrome headless 在 1280×840 下截图检查了布局。
- **未验证**：真实 WebView2 / Tauri、模拟器、游戏客户端、Win11 真机、PowerShell 脚本。

## 1. 文件树

```
apps/desktop/src/index.html            # 重排：固定运行卡 + 可折叠分区；trace/日志工具栏；toast
apps/desktop/src/main.js               # 重写：控制权人类可读、run 视图、诊断结构化、队列过滤、日志工具、设置校验
apps/desktop/src/styles.css            # 新增布局/标签/工具栏/toast 样式（深色，无横向溢出）
apps/desktop/src-tauri/src/main.rs     # 只读白名单 + trace.runs / observe.screenshot（2 行）
apps/desktop/README.md                 # 追加：防旧 exe、GUI 区块表、控制权状态表
crates/maa-core/src/lib.rs             # observe_screenshot / trace_runs / trace_query_page(tail+分页)
crates/maa-ipc/src/server.rs           # 新方法分发、opt_bool、rpc.discover 自描述
crates/maa-ipc/tests/observe_ux.rs     # 新：6 个测试（只读观测/限流/失败不改状态/未连接/run 过滤分页/discover）
docs/protocol.md                       # 方法表 27→29，trace.query 分页说明，§4.2a 只读方法
docs/adr/ADR-002-m2-ux-gui-ai-observe.md  # 采纳/后置/不做 + 协议/schema 版本说明
scripts/windows/build-desktop.ps1      # 新：按时间戳判定并重建 maa-desktop.exe，打印 main.js 哈希
README-m2ux-overlay.md                 # 本文件
```

`maa-types` 和 `schemas/` **没改**，所以不需要重新生成 schema。

## 2. Diff 摘要

| 模块 | 改动 |
| --- | --- |
| A 布局 | 左栏拆成固定的「运行卡」（控制权、运行控制、截图结果、当前运行/节点/最近动作/事件）和独立滚动的折叠区（设备 / 任务 / 设置，设置默认折叠），1280×840 首屏不再被挤出 |
| A 截图反馈 | 截图结果直接显示在按钮旁边（✓ 帧 ID·尺寸 / ✗ 原因），同时弹 toast |
| A 诊断 | 标签化（状态、最后命中、首个失败、原因码、证据不完整、历史截断），证据/动作/建议各占一行，候选列表折叠，可「复制原文 / 复制 JSON」 |
| B Trace | 新增 run 列和验证列；视图可选「当前 run（自动跟随）/ 本会话全部 / 指定 run」；可锁定、清空视图；当前运行行高亮 |
| B 队列 | 待执行 / 历史 / 全部；移除全部待执行；隐藏已结束（只影响视图） |
| C 控制权 | 文案改为可写/只读 + owner + epoch + 怎么做；重开 GUI 时「接回 GUI 租约」不停任务；轮换或跨 owner 接管、释放都要二次点击 |
| C ADB | daemon 在 error 时，设备区明确提示「不会自动重连，恢复后点连接」 |
| D 日志 | 搜索、最低级别、保留条数、暂停滚动、复制可见行、清屏（只影响视图） |
| D 设置 | 分「可编辑 / 只读」两组；字段校验；「未保存」标记；撤销修改；无修改或输入非法时不能保存 |
| AI 观测 | 新增只读 `observe.screenshot`：无需租约，限流 2 s，运行中拒绝，失败不改 core 状态 |
| AI Trace | 新增 `trace.runs`；`trace.query` 增加 `tail` 和分页元数据（放在 `query` 里，schema 不变） |
| 构建 | 新增 `build-desktop.ps1`，并说明前端是编译期嵌入 exe 的 |

## 3. AI 诊断示例

先列出 run，再取最近一条 trace 和诊断：

```json
{"jsonrpc":"2.0","id":1,"method":"trace.runs","params":{"limit":3}}
{"jsonrpc":"2.0","id":2,"method":"trace.query","params":{"run_id":"run-20261219-0001","limit":1,"tail":true}}
```

返回示例（字段名与 schema 一致，分页信息在 `query` 中）：

```json
{
  "schema_version": 1,
  "query": {"run_id": "run-20261219-0001", "limit": 1, "tail": true,
            "matched_total": 37, "returned": 1, "has_more": true},
  "run_summary": {"run_id": "run-20261219-0001", "task_id": 2, "task_type": "Award", "status": "failed",
                  "failed_node": "AwardBegin", "failed_reason_code": "timeout_no_next_matched", "trace_count": 37},
  "traces": [{"seq": 412, "node": "AwardBegin", "decision": {"outcome": "unmatched", "reason_code": "timeout_no_next_matched"}}],
  "diagnostic": {
    "last_successful_node": "StartUp",
    "first_failed_node": "AwardBegin",
    "failure_seq": 412,
    "reason_code": "timeout_no_next_matched",
    "evidence": "next candidates not matched before timeout",
    "candidates": [{"index": 0, "target": "Award@ReceiveAll", "matched": false, "score": 0.41, "reason": "below threshold 0.8"}],
    "last_device_action": {"revision": 2, "pre_frame_id": "f-0398", "post_frame_id": null,
                           "dispatch_status": "accepted", "verification": "unknown", "dispatch_ms": 31.0},
    "last_device_node": "StartUp",
    "recovery": "Inspect core.status and recapture; do not replay clicks",
    "evidence_missing": true,
    "history_truncated": false
  }
}
```

能回答诊断三问：失败在哪里（`first_failed_node` + `failure_seq`），为什么走这个分支（`reason_code` + `candidates`），动作结果如何（`last_device_action.dispatch_status/verification`）。需要看现场时，只读客户端调用：

```json
{"jsonrpc":"2.0","id":3,"method":"observe.screenshot","params":{}}
// 限流时：error.data = {"maa_code":"Busy","context":{"reason_code":"observe_rate_limited","retry_after_ms":1430,"min_interval_ms":2000}}
```

## 4. 本地验收命令（Win11，在 `D:\maa-rs-m1\maa-rs` 下）

```powershell
cargo fmt --all                     # 先格式化：本轮未跑 rustfmt
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p maa-ipc --test observe_ux
cargo run -p xtask -- schemas --check     # 预期零差异（未改 maa-types）
cargo run -p xtask -- validate-resource --json
cargo run -p xtask -- ocr-eval
cd apps\desktop\src-tauri; cargo clippy -- -D warnings; cd ..\..\..
node --check apps\desktop\src\main.js
powershell -ExecutionPolicy Bypass -File scripts\windows\build-desktop.ps1 -Run
```

GUI 手工验收要点：1280×840 首屏能看到控制权和运行区；关闭 GUI 时任务继续，重开后显示「已有 GUI 租约」，点「接回」不停任务；只读状态下点「只读截图」能出帧，连点会显示限流；拔掉 ADB 后设备区有恢复提示；多跑几轮后 trace 视图按 run 区分。

## 5. 未验证 / TODO

- 所有 Rust 改动和 6 个新测试：**未编译**。
- Tauri / WebView2 实际渲染和交互（只做了 Chrome headless 静态渲染和 jsdom 逻辑测试）。
- `build-desktop.ps1`：没有在 PowerShell 5.1 下跑过。
- 模块 E / F / I 和 G、H 的大部分：**这轮没做**，原因和最小切片设计见 `docs/adr/ADR-002-m2-ux-gui-ai-observe.md` §2。
- 受控自动重连：没做，保留手动恢复。
- 并发只读 + 单写者互斥、GUI 重开接回的 IPC 级测试：待补。

## 6. 应用与回滚

```powershell
cd D:\maa-rs-m1\maa-rs
git status                                   # 先确认工作区干净
git switch -c m2-ux                          # 建议在新分支上应用
Expand-Archive -Force <下载目录>\maa-rs-m2ux-overlay.zip -DestinationPath .
git status; git diff --stat                  # 应只有上面列出的 12 个文件
```

回滚：`git restore .; git clean -fd docs/adr crates/maa-ipc/tests/observe_ux.rs scripts/windows/build-desktop.ps1 README-m2ux-overlay.md`，或直接 `git switch -` 回原分支后删掉 `m2-ux`。包内文件都是 CRLF、无 BOM，与基线一致。
