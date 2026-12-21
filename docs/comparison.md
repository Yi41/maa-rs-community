# maa-rs 与原版 MAA：优势与边界

> maa-rs 是**非官方社区重写**（AGPL-3.0），不是官方 MAA 的替代发行版。下面的"优势"指设计目标和已有实现，不代表整体能力超过原版。

## 1. 设计上的优势

| 方向 | maa-rs 做法 | 现状 |
| --- | --- | --- |
| AI 原生操控 | 本地 JSON-RPC 带 `rpc.discover` 自描述和 JSON Schema；MCP 网关默认只读，受控写和直写需要人类分别在 daemon 与网关两侧开启；kill switch | 已实现，MCP 网关已编译并在 Win11 真机验证（现状见 [`STATUS.md`](STATUS.md)） |
| 可观测 | 每个决策一条 `NodeTrace`（观察→决策→下发→验证）；`trace.query` 的诊断一次回答"在哪失败、为什么、动作是否生效" | M1 已在 Win11 验证 |
| 可复现 | 离线回放加决策差分；`resource.lock` 和哈希清单固定资源与依赖；诊断包脱敏 | 已实现：离线回放 / 差分 / lint 与 fixture 测试通过；详见 [`STATUS.md`](STATUS.md) |
| 执行一致性 / 安全边界 | 单写者租约 + epoch + command_id 幂等；动作只报 `accepted/unknown`，不伪造"已验证"；停止屏障；AI 不能接管人类 | 已实现并测试 |
| daemon 解耦、无头运行 | `maad` 独立进程，GUI、CLI、AI 都只是客户端；关闭 GUI 任务照常进行 | Win11 已验证 |
| 跨平台潜力 | Rust 核心 + Tauri；Linux 上已跑通离线测试 | 真机只验证过 Windows |
| 依赖收敛 | 单一 workspace，版本全部锁定 | 仍依赖 OpenCV 与 ONNX Runtime |
| 现代 GUI | Tauri 2 + 原生 JS，深色单页控制台，诊断条和 trace 视图 | 已在 Win11 + WebView2 真机验证（M1-B / M2-UX，见 [`STATUS.md`](STATUS.md)） |

## 2. 明确的边界（短期不如原版）

- **功能覆盖远少于原版**：只支持 StartUp 和 Award；Fight、公招、基建、商店、肉鸽、Copilot、SSS 都不支持，并会显式拒绝。
- 仍然依赖 **OpenCV** 和 **ONNX Runtime**，Windows 环境搭建门槛不低（LLVM、OpenCV 变量、DirectML 规避）。
- **真机验证只在维护者的 Win11 + MuMu 12 上做过**；CI 能跑离线测试并已在 GitHub Actions 实际执行通过（`linux` / `windows` / `desktop-windows`），但真机、GUI 交互与 PC 窗口不纳入 hosted CI。
- 资源与原版共享（`resource.lock` 固定版本），不追上游更新，新活动和新界面需要人工升级资源并回归。
- 没有自动更新、没有多设备调度，也不提供 C ABI 或插件接口（这是刻意不做）。
