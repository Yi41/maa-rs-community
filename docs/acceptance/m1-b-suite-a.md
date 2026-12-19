# M1-B Suite A：识别链路 + 预启动不重启 daemon + GUI 不关（真机验证）

> 状态：**PASS（2026-12-19，Win11 本地真机）**。不包含 bearer token、不包含 `daemon*.json` / discovery 文件内容。

## 1. 验收目标

- daemon 预先启动且全程不重启；GUI 保持打开。
- 通过纯 CLI 等价路径追加并启动 StartUp；GUI 自动附着并实时显示事件/NodeTrace。
- 任务完成后核对 run 状态、trace 完整性与最终画面。

## 2. 环境

| 项 | 值 |
| --- | --- |
| 模拟器 | MuMu 12，`D:\MuMuPlayer\nx_main\adb.exe`，serial `127.0.0.1:16384`，1280×720，国服 |
| daemon | `maad.exe` pid **45732**（全程未重启），version 0.1.0，state-dir `artifacts\windows-m1-b\state` |
| GUI | `maa-desktop.exe` pid **75624**，保持打开 |
| 初始界面 | 国服《明日方舟》“开始唤醒”界面（`artifacts\windows-m1-b\suite-a-reset.png`） |

## 3. 执行步骤与结果

1. **重置游戏**：重启国服客户端并回到“开始唤醒”，截图 `suite-a-reset.png`；daemon 仍为 `connected`，GUI 自动附着。
2. **CLI 追加任务**：
   - 直接 `maa task append --type StartUp`（默认 `{}`）被拒绝：`unsupported_capability: start_game_enabled=true is rejected in M1-A ... pass start_game_enabled=false`（符合 M1-A 约束）。
   - 改为 `maa task append --type StartUp --params '{"start_game_enabled":false}'` 成功：task `#2` `pending`。
3. **CLI 启动任务**：`maa task start` 返回 run_id `run-1797672860907-02`。
4. **运行中观察**：4 s 时 GUI 截图 `gui-13-suite-a-cli-running.png`，显示 CLI 触发的实时事件与 NodeTrace（说明 GUI 与 CLI 共用同一 daemon，真实附着）。
5. **完成核对**（约 20.2 s）：
   - `run_summary.status=completed`，`steps=122`，`trace_count=122`
   - trace 总数 122，`unique_nodes=21`，`unsupported=0`，`decision_errors=0`
   - task `#2` 状态 `done`
   - 最终截图 `suite-a-final.png` 为主界面大厅；GUI 完成截图 `gui-14-suite-a-cli-completed.png` 显示 `completed`（GUI trace 面板跨 run 累计 244 条 = 前一轮 122 + 本轮 122；单 run `trace.query` 为 122）
   - GUI pid 75624 与 daemon pid 45732 均存活

## 4. 归档

`artifacts\windows-m1-b\`：`suite-a-reset.png`、`gui-13-suite-a-cli-running.png`、`gui-14-suite-a-cli-completed.png`、`suite-a-final.png`、`suite-a-status.json`、`suite-a-tasks.json`、`suite-a-trace.json`。

结论：**Suite A PASS**。