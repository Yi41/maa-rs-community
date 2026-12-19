# 离线测试摘要
- 根工作区 cargo fmt --all -- --check、clippy --locked --workspace --all-targets -- -D warnings、build --workspace --locked 均通过。
- cargo test --workspace --locked --no-fail-fast -- --nocapture 共 90 项。首次 81 项返回 ok，含 adb_real 因缺设备提前返回。沙箱阻止 7 项本地回环监听、2 项 OCR 临时工作目录。单独重跑相同测试产物全部通过，合并实际 89 项通过，1 项未执行真机逻辑。换行比较修复后重跑 xtask 5 项全部通过。没有删除或禁用测试。
- 在途点击阻塞后停止 100 轮，每轮检查排队项清空、停止后无新增动作和没有活动运行，最后重新截图成功。并发写与接管 Busy、AI 越权拒绝、旧 epoch 拒绝、相同命令去重与冲突、释放失效、后继帧关联、诊断、WS 鉴权及重连均有离线测试。未模拟真实 ADB 传输延迟。
- StartUp 与 Award 离线链、候选顺序、继承与 @ 表达式、onErrorNext、exceededNext、reduceOtherTimes、fullMatch、maskRange、ClickRect 均有离线用例。原有非目标任务只参加静态扫描。
- xtask schemas --check 12 个通过。startup-coverage --check 扫描 80 节点 736 边，未解析及未分类均为零。m2-coverage --check 通过，Award 扫描 49 节点。schema 与报告比较仅归一化 CRLF，不忽略实际内容差异。
- 按 resource.lock 的上游提交 bf524a20 和测试集 dfb2238c 取资源，validate-resource 默认 CN 为 0 errors、285 warnings，含 UnresolvedRef 和 MissingDefaultTemplate，未消除上游警告。检测模型、识别模型、字典 SHA-256 均匹配。xtask ocr-eval 95/95，sha_errors=0。测试 ONNX Runtime 1.32.0，锁定目标 1.31.0 未复验。
- 桌面独立工作区 node --check、fmt --check、check、clippy -D warnings、build 通过，cargo test 成功但 0 个测试。未运行桌面窗口，未构建 Windows 安装包。
- Win11 验收建议：检查 DirectML.dll 装载、keys.txt 摘要、私密目录 ACL。启动 MuMu 12 1280×720，验证授权、连接、StartUp、Award 默认领奖、暂停恢复、停止后重截图、拔断 ADB、关窗不停止、重连旧租约拒绝、CLI 接管、AI 只读及授权、设置保存回读、日志和诊断与 trace.jsonl 对照。检查真实 WebView2 中无凭据泄漏。对已领取奖励不要为测试重复提交。无真机或 GUI 运行结论。
