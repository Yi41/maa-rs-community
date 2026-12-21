# ADR-003：MCP 网关、直写模式与 kill switch

- 状态：**采纳（P1，已编译并在 Win11 真机验证）**；依赖 ADR-002（observe / trace.runs / tail）。原成文时的验证状态说明已过期，现状见 [`../STATUS.md`](../STATUS.md)
- 非官方社区重写，AGPL-3.0。

## 1. 决策

| # | 议题 | 结论 | 理由 |
| --- | --- | --- | --- |
| 1 | MCP 放在哪里 | 新增可选 crate `maa-mcp`（单独的二进制），通过本地 JSON-RPC 调用 daemon | 不碰 core 业务逻辑；不用 MCP 的人不受影响 |
| 2 | 权限在哪里执行 | **daemon**（租约、epoch、写密钥、AI allowlist、直写开关、kill switch）；网关只做第二层防护 | 就算网关被绕过或被替换，daemon 侧的约束依然成立 |
| 3 | 直写需要新的 daemon 方法 | 新增写方法 `input.tap` / `input.swipe`（在 `WRITES` 中），并且只有 daemon 以 `--direct-input` 启动时才可用，对所有 owner 都一样 | 设备直写原本不存在；把它做成启动开关、默认关闭，旧行为完全不变 |
| 4 | AI allowlist 的扩展方式 | 基础 allowlist 不变；`--direct-input` 加上 `input.*`，`--ai-allow-config-patch` 加上 `config.patch`；用 `set_ai_policy` 在**首个租约之前**设置一次，之后调用返回 `policy_after_lease` | 不能在运行时提权；没有任何 RPC 能开启这些开关 |
| 5 | kill switch | `control.kill_switch`：不需要租约，只会收回权限；幂等；重启 daemon 前不可逆 | 人在键盘前要能一键拔线；只能降权，所以不需要鉴别"是谁按的" |
| 6 | 显眼显示 | `control.status` 增加 `direct_input/ai_config_patch/kill_switch/ai_write_enabled`；GUI 红色横幅；CLI status 打印醒目行；daemon 和网关启动时都向 stderr 打印 `DIRECT_WRITE_ENABLED` | 需求明确要求"显著显示"；新增的都是附加字段，旧客户端会忽略 |
| 7 | 消耗型 / 不可逆动作 | 网关单独的 `--allow-consuming` 开关，默认拒绝 Fight / Recruit / Mall / Infrast / 肉鸽 / Copilot 等 | M2 根本不支持这些任务，daemon 同样会拒绝；双重拒绝并留下审计记录 |
| 8 | 网关错误格式 | 原样保留 daemon 的 `error.data`；网关自己的拒绝用 `category:"mcp_policy"` 加 `reason_code` | 让模型能根据 reason_code 自行决策，不用解析文字 |

## 2. 兼容性

- 现有 JSON-RPC 方法的名字和语义都没变。`control.status` 只**新增**字段。`WRITES` 新增 `input.tap/input.swipe`；`rpc.discover` 新增方法条目和 `control.ai_optional / control.direct_input` 自描述。
- `NodeTrace`、`schemas/*` 没有修改；直写**不产生** NodeTrace（它不属于任务运行），只写 daemon 日志和网关审计。`trace.jsonl` 不受影响。
- `PROTOCOL_VERSION` 仍是 1（只做了附加）。
- `CoreService::set_ai_policy` 是新的公共 API；`enable_control` 签名不变。

## 3. 后置

- **loopback HTTP/SSE 传输**：后置。stdio 已覆盖本地客户端；HTTP 需要单独的鉴权、Origin 校验和限流，没有编译环境的情况下贸然加 hyper/axum 依赖风险太高。
- **直写动作写进 NodeTrace**：后置。需要一个新的 trace 类型（schema 变更），等 M2 评审后再定。
- **受控自动重连**：仍然后置（见 ADR-002）。
