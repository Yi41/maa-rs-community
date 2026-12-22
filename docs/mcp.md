# maa-mcp：MCP 网关（可选组件）

`maa-mcp` 是一个**可选的薄网关**，把 `maad` 的本地 JSON-RPC 包装成 MCP（Model Context Protocol）工具，供 AI 客户端使用。除三个只读的 `maa_agent_*` 工具外，每个工具都对应一个现有的 daemon 方法；租约、epoch、写密钥、AI allowlist、command_id 幂等和 kill switch 全部由 daemon 执行。

> 非官方社区重写（AGPL-3.0），不是官方 MAA。

## 1. 三种模式

| 模式 | 网关参数 | daemon 参数 | 暴露的工具 |
| --- | --- | --- | --- |
| **只读（默认）** | 无 | 无 | `maa_status` `maa_resource_info` `maa_policy_status` `maa_automation_status` `maa_diagnosis_export` `maa_task_catalog` `maa_trace_runs` `maa_trace_query` `maa_log_query` `maa_frame_get` `maa_observe_screenshot` `maa_agent_state` `maa_agent_plan` `maa_agent_diagnose` `maa_kill_switch` |
| 受控写 | `--allow-write` | 设置 `MAA_RS_AI_WRITE_KEY` | 只读工具，加上 `maa_task_append/start/pause/resume/stop` `maa_screenshot` `maa_release_control` |
| **直写** | `--allow-write --direct-write` | `--direct-input`，加上 AI 写密钥 | 受控写工具，加上 `maa_tap` `maa_swipe` |
| 附加：配置修改 | `--allow-config-patch` | `--ai-allow-config-patch` | 加上 `maa_config_patch` |
| 附加：消耗型任务 | `--allow-consuming` | —— | 不新增工具，只是 `maa_task_append` 不再在网关这一层拒绝 `Fight` / `Recruit` / `Mall` / `Infrast` 等旧聚合名及 `FightStart` / `RecruitStart` / `MallBuyCredit` 等消耗型任务；daemon 的 Ask、预算与 lease/epoch 绑定仍会拦截实际执行 |

**两把钥匙**：直写和配置修改都必须让网关进程和 daemon 进程**各自用启动参数**开启。只开一边，daemon 会返回 `direct_input_disabled` 或 `write_denied`。

**不能自我提权**：权限只来自进程启动参数。没有任何工具、资源或请求能修改策略。模型调用未开启的工具时，得到的是 `tool_not_enabled` 以及"需要人类重启并带上某个参数"的说明。

**AI 永远不接管人类**：网关获取租约时从不发送 `expected_epoch`。人类持有控制权时，AI 得到 `lease_held`；人类接管之后，AI 手里的旧租约得到 `stale_or_missing_lease`。

## 2. 启动

```powershell
# 终端 1：daemon（只读场景不需要任何额外参数）
$env:MAA_RS_AI_WRITE_KEY = "<32..128 位随机串，只给 maad 和 maa-mcp>"
cargo run -p maa-daemon -- --resource vendor\MaaAssistantArknights\resource            # 受控写
cargo run -p maa-daemon -- --resource vendor\MaaAssistantArknights\resource --direct-input   # 直写

# 终端 2：网关（通常由 MCP 客户端负责拉起）
cargo run -p maa-mcp                                     # 只读
cargo run -p maa-mcp -- --allow-write                    # 受控写
cargo run -p maa-mcp -- --allow-write --direct-write     # 直写
```

MCP 客户端配置示例（stdio）：

```json
{
  "mcpServers": {
    "maa-rs": {
      "command": "D:\\maa-rs-m1\\maa-rs\\target\\debug\\maa-mcp.exe",
      "args": [],
      "env": {}
    }
  }
}
```

- bearer token 从 daemon 的发现文件读取，网关只在进程内使用。
- AI 写密钥只从 `MAA_RS_AI_WRITE_KEY` 或 `--ai-key-file` 读取，**不接受命令行明文值**（避免出现在进程列表里）。
- stdout 只输出协议消息，警告和横幅一律写到 stderr。

## 3. 安全机制

| 机制 | 位置 | 行为 |
| --- | --- | --- |
| 串行执行器 | 网关 + daemon | 网关内同一时间最多一个写操作；daemon 的设备操作锁让 `input.*` 和截图、配置修改互斥；运行中禁止直写（`direct_input_owned_by_task`） |
| kill switch（daemon） | `control.kill_switch` | 不需要租约。关闭直写；如果 AI 持有租约，就停止它的运行、清空待执行任务、撤销租约；之后 AI 无法再获取租约，直到 daemon 重启。人类的租约不受影响 |
| kill switch（网关） | `maa_kill_switch`、kill 文件 | 本网关的写工具永久拒绝；kill 文件（默认在运行时目录下的 `maa-mcp.kill`）只要存在就拒绝写入 |
| 一键关闭 | GUI / CLI | GUI 顶部红色条纹横幅「⚠ 直写已开启」，按钮「关闭直写」点两次确认；CLI 用 `maa kill-switch`；`maa status` 会打印 `!!! DIRECT WRITE ENABLED` |
| 审计 | 网关 | 每次工具调用记一行 JSONL（默认 `maa-mcp-audit.jsonl`）：工具、类别、脱敏后的参数、command_id、epoch、结果或 reason_code、耗时。永不包含密钥或 lease_id |
| 参数卫生 | 网关 | 只接受 schema 里声明过的键；拒绝任何以 `_` 开头的键（不能夹带 `_control`） |
| 结构化错误 | 网关 | `isError:true`，`structuredContent.error = {code, message, reason_code, data}`；P0-SEC 起 `data.error_code` 为规范码（如 `ERR_HUMAN_LEASE_ACTIVE`、`ERR_STALE_EPOCH`、`ERR_POLICY_DENY_HARD_REDLINE`、`ERR_COMMAND_ID_CONFLICT`、`ERR_ACTION_OUTCOME_UNKNOWN`），旧 `reason_code` 保留兼容 |
| 单写 executor / CoopGrant（P0-SEC） | daemon `DeviceWriteExecutor` + `CoopStore` | 直写与任务动作经同一个 `DeviceWriteExecutor` 线性化点（ledger/stop barrier/kill latch/Policy 两阶段预算）；人类 GUI 持 active lease 时 AI 直写直接 `ERR_HUMAN_LEASE_ACTIVE`。CoopGrant 只能人类 GUI 在 GUI/`control.coop_grant` 显式开启（短 TTL、绑定 lease/epoch、最多 `max_actions`），MCP 网关不暴露 `control.coop_grant/coop_revoke` 给 AI；`maa_kill_switch`/daemon kill switch 会清除 CoopGrant 并锁存 executor。`input.*` 仍只返回 `dispatch_status`（`accepted`/`unknown`）+ `verification:"unknown"`，不伪造效果确认 |
| 不伪造验证 | daemon | `input.*` 只返回 `dispatch_status:"accepted"` 和 `verification:"unknown"`，需要模型自行 observe 确认效果 |
| Policy / 能力内核（daemon） | `PolicyStore` + `Admission::admit` | 默认 `input:tap/swipe`、`task:consuming`、`config:write`、`device:reconnect` 为 `ask`（`policy_approval_required`）；只读/安全任务控制为有界 `auto_allow`。**`Award` 是低风险奖励领取（非消耗型），`source=task_engine` 且 `task_type` 为 `StartUp` 或 `Award` 的 `input:tap/swipe` 保持 AutoAllow；`FightStart` / `RecruitStart` / `MallBuyCredit` 等消耗型任务仍必须 Ask，授权绑定当前 lease/epoch，不能使用 `any` / `persistent`。** 只有人类租约能 `policy.grant/revoke`，AI 调用一律 `write_denied`；`control.kill_switch` 同时撤销 `ai/client/automation/any` 授权。网关**不**暴露 `policy.grant/revoke`、`automation.configure`；只暴露只读 `maa_policy_status`、`maa_automation_status`、`maa_diagnosis_export`（导出脱敏诊断包，不含像素与凭据） |

## 4. 资源

`maa://status`、`maa://trace/latest`（最近 50 条 trace + 诊断）、`maa://trace/runs`、`maa://catalog`、`maa://resource`。

## 5. 只读 Agent 工具

> 状态：**已实现，通过离线/门禁测试与 Win11 真实 stdio 只读冒烟**。默认只读模式列出 15 个工具，其中 `maa_agent_state` / `maa_agent_plan` / `maa_agent_diagnose` 均标 `readOnlyHint=true`、`destructiveHint=false`，无 `maa_agent_run`；三工具调用成功且 `plan.executed=false`，调用前后任务队列、current_run、grants、policy_version、lease/epoch、`direct_input=false`、`kill_switch=false` 均未变化。

| 工具 | 参数 | 返回 |
| --- | --- | --- |
| `maa_agent_state` | 无 | `AccountState`：每个事实带值、状态、置信度和来源 |
| `maa_agent_plan` | `goal`（GoalSpec 对象，schema 用 `maa-agent schema` 输出） | `plan_hash`、`steps`、`budget`、`verdict`、`approval_drafts`（供人执行的 `maa policy grant` 文本） |
| `maa_agent_diagnose` | `run_id` 或 `trace_file`，二选一 | 诊断摘要，见 [`trace-diagnosis.md`](trace-diagnosis.md) |

- **只能读**：这三个工具只能调用 `trace.runs` 和 `trace.query`，其他方法在网关内直接拒绝（`agent_tools_read_only`）。即使网关以 `--allow-write` 启动也一样。
- **没有执行工具**：不提供 `run`，也不能签发授权。计划由人审查后，用 `maa-agent run --approve <plan_hash>` 执行。`maa-agent run` 尚未在真机执行；人类通过 CLI/GUI 直接执行任务时，单次 grant 驱动 `FightStart` 已真机验证（`run-1797933103665-03`，理智 `182→177`，`used_count=4/16`，用后立即 revoke）。Agent 使用 `ai` 租约，不能复用人类租约下签发的消耗类 grant。
- **当前只读切片状态**：`maa_agent_state` / `maa_agent_plan` 可投影并规划 `SanityInspect`（1-7 详情页 `117/201` 与大厅 `201/201`，零点击）、`AwardInspect`（日常/周常/大厅/过渡帧/领取弹窗 `run-1797929382399-01` 失败关闭，零点击）、`InfrastInspect`（通知字段有 `true` / 无 `false`）、`MailInspect`（自然红点 `mail_present` 只读）与未授权 `MailClaim` Ask 拒绝（零领奖点击）。`InfrastInspect` / `RecruitInspect` / `MallInspect` / `AwardInspect` 已支持从已确认大厅自动只读导航（仅用各自 `*:inspect`，目标页已在前台时零点击，异常 fail-closed）；计划仍以 `StartUp` 回大厅为前提，`SanityInspect` 仍要求 1-7 详情页或大厅。低价值普通邮件单次授权领取、任务列表未加载完成帧、真机 `Award` 领取与 Agent 真机 `run` 仍未验证。完整状态以 [`STATUS.md`](STATUS.md) 为准。
- **消耗型任务前置拒绝**：网关的 `CONSUMING_TASK_TYPES` 包含 `FightStart` / `RecruitStart` / `MallBuyCredit` 及旧聚合名；仅 `--allow-write` 时 `maa_task_append` 对这些类型返回 `consuming_action_disabled` 且不入队，只读工具与 `maa_agent_*` 不受影响；显式 `--allow-consuming` 也不绕过 daemon 的 Ask、预算和 lease/epoch 绑定。
- **读文件默认关闭**：`trace_file` 需要启动时指定 `--trace-dir <目录>`。只接受该目录下的 `.json` / `.jsonl` 相对路径，拒绝 `..`、绝对路径、指向目录外的符号链接和超过 16 MiB 的文件。
- **不写文件**：MCP 侧不能生成回归样例，需要时用 `maa-agent diagnose --sample-out`。
- **输出上限 48 KiB**：超出时缩短列表和长文本，并标记 `truncated: true`。
- **脱敏**：诊断输出按字段值做一次脱敏；真路径/密钥（`C:\...`、UNC、`/home/`、`/Users/`、`file://`、带空格/前缀贴连路径、`ai_write_key=`、`MAA_RS_AI_WRITE_KEY=`、`access_token=`）被替换，`schema`（`maa-rs/trace-diagnosis/1`）与中文斜杠提示保持不变。
- 自然语言到 GoalSpec 的转换由客户端的模型完成，网关不做。

## 6. 传输

- **stdio**：已实现，这是推荐方式。
- **loopback HTTP/SSE**：本轮**未实现**，见 ADR-003 §3。要做的话，最小要求是：只绑定 `127.0.0.1`、bearer 鉴权、每连接限流、拒绝跨源 `Origin`。

## 7. 手工握手示例

`testdata/mcp/handshake.jsonl` 每行一个请求：

```powershell
Get-Content testdata\mcp\handshake.jsonl | target\debug\maa-mcp.exe
```
