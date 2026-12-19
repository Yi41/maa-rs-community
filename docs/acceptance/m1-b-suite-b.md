# M1-B Suite B：关闭 GUI 不中断任务（真机验证）

> 状态：**PASS（2026-12-19，Win11 本地真机）**。不包含 bearer token、不包含 `daemon*.json` / discovery 文件内容。

## 1. 验收目标

- GUI 运行 StartUp 期间正常关闭窗口（`CloseMainWindow()`），任务不由 GUI 进程承载。
- daemon 继续运行，任务在后台完成并归档完整 trace/最终画面。

## 2. 环境

| 项 | 值 |
| --- | --- |
| 模拟器 | MuMu 12，`D:\MuMuPlayer\nx_main\adb.exe`，serial `127.0.0.1:16384`，1280×720，国服 |
| daemon | `maad.exe` pid **45732**，state-dir `artifacts\windows-m1-b\state` |
| GUI | `maa-desktop.exe` pid **75356** |
| 初始界面 | 重置到“开始唤醒”（`artifacts\windows-m1-b\suite-b-reset.png`） |

## 3. 执行步骤与结果

1. 重置游戏回“开始唤醒”，截图 `suite-b-reset.png`。
2. GUI 添加 StartUp 到队列并点击开始。
3. 运行约 4 s 时记录：`state=running`，trace 7 条，截图 `gui-12-running-before-close.png`。
4. 用 `CloseMainWindow()` 正常关闭 GUI：pid 75356 退出（`gui_closed_normally=true`）；daemon pid 45732 仍存活，`maa ping` 正常。
5. CLI 轮询约 **6.07 s** 后回到 `state=connected`：
   - run_id `run-1797672738776-01`
   - `run_summary.status=completed`，`steps=122`，`trace_count=122`
   - trace 122 条，`unique_nodes=21`，`unsupported=0`，`decision_errors=0`
   - task `#1` 状态 `done`
   - 最终截图 `suite-b-close-gui-final.png` 为主界面大厅

## 4. 归档

`artifacts\windows-m1-b\`：`suite-b-reset.png`、`gui-12-running-before-close.png`、`suite-b-close-gui-status.json`、`suite-b-close-gui-tasks.json`、`suite-b-close-gui-trace.json`、`suite-b-close-gui-final.png`。

结论：**Suite B PASS**（GUI 仅作为客户端，关闭窗口不中断 daemon 内任务）。