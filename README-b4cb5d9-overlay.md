# maa-rs 单设备与桌面增量包（非官方，沿用 AGPL-3.0）

只含相对 b4cb5d9 的完整替换文件与两个新增模块。提交号来自上传方，压缩包没有 Git 元数据。原 zip SHA-256 为 070ee2dab121397569c530ab23f9bedeff43c3bbd931b93dba15373fc38225fd。需要已有工程、工具链及原资源。不要把此包当独立工程或发布版。

## 应用与回退
先用旧客户端正常停任务并退出旧 maad、桌面与 CLI。不要用新客户端直接接管旧 daemon。备份本地修改。PowerShell 在仓库根执行，压缩包假定放在 D 盘根目录。
```powershell
Set-Location D:\maa-rs-m1
git rev-parse --short HEAD
git status --short
```
确认 b4cb5d9 且工作树干净后再执行。若已分叉，解压到其他目录逐文件合并。
```powershell
git switch -c review/single-device
Expand-Archive -LiteralPath D:\maa-rs-b4cb5d9-overlay.zip -DestinationPath D:\maa-rs-m1 -Force
git status --short
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo run -p xtask -- schemas --check
cargo run -p xtask -- startup-coverage --check
cargo run -p xtask -- m2-coverage --check
cargo run -p xtask -- validate-resource
cargo run -p xtask -- ocr-eval
cargo build --workspace --locked
Set-Location apps\desktop\src-tauri
node --check ../src/main.js
cargo check --locked
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked
```
按原工程方式重启新 maad，再开新桌面。若要回退，先停新进程，保存分支上的变更及新增文件，再切回原干净分支，同时恢复旧客户端与 daemon。

## 接入约定
- 一个 maad 对应一个运行时。设备操作拒绝并发写，不为等待者排队。Busy 可稍后重试。没有跨 daemon 设备锁，请勿同时启动多个进程控制同一模拟器。
- Bearer 仅提供基础访问。写权限用同目录独立私密文件 daemon.write.json。请用仅本人可读的运行目录，Windows 依赖继承的 ACL。限制 AI 读取此文件或执行本机特权 CLI 的权限。同一系统账号下能读文件的进程不受角色隔离保护。只读访问仍可读截图、OCR、路径及日志，勿共享给不可信方。
- GUI 在原生层获取租约，前端只见 epoch。点击获取控制权，跨角色接管或重置会停止旧运行并清空待执行队列。关窗不释放或停止。CLI 本机写命令自动取 cli 租约，跨角色加 --take-control，重试同一请求使用 --command-id 固定值。显式释放可用 maa rpc control.release 加空对象参数（见 maa rpc --help）。同角色持相同写密钥的客户端共享租约，未按进程分区。租约无定时过期。
- 外部 AI 默认只读。显式启用时只向 maad 与获准客户端安全注入独立高熵 MAA_RS_AI_WRITE_KEY（32–128 字节，推荐 64 位随机十六进制文本），不要传给网页或记录请求原文。stdio 本地写密钥由 MAA_RS_WRITE_KEY 提供。撤销 AI 授权需去掉对应环境变量并重启。AI 不能强抢其他角色、修改配置、连接设备或关闭 daemon，先由本机连接再释放。
- 读 rpc.discover 和 control.status。control.acquire 参数 owner 为 ai，write_key 由客户端从安全存储取。用响应的 lease_id、epoch 与每个逻辑操作唯一的 command_id 构造 params._control。允许 task.append/start/pause/resume/stop、core.screenshot 和 control.release。命令 ID 在单个租约内生效，冲突报错。缓存含业务失败，普通写到 4096 条后需换租，停止、释放、关机保留通路。释放后旧证明失效。无跨重启去重，不要跨 epoch 重放有副作用操作。
- task.stop 等待执行退出及结束处理，2 秒超时返回错误。已发给设备的输入无法撤回，停止后读取 core.status，重新截图，人工确认再继续。断开设备保持原待执行队列，主动停止清空。停止后新提交的合法命令仍可执行。
- 任务沿用原解析器，逐轮把继承与表达式解析后的有序候选编译为 NormalizedTaskIr，按首次出现去重。先解析整个当前候选列表，再逐个识别，首个命中即停。较后候选引用无效也会提前失败。并非整图预编译。m2-coverage 的 JSON 行增加 evidence，Verified 表示离线夹具覆盖，不代表所有上游节点或真机通过。
- trace.query 推荐指定 run_id，limit 只限制明细。diagnostic 取内存保留的运行证据，检查 history_truncated、evidence_missing、first_failed_node、branch_reason、candidates、last_device_action、recovery。原始记录 append-only，stages.revision=2，后继记录通过 follows_dispatch / verifies_seq 指向原动作。仅新帧命中明确指定的不同视觉后继才标 verified，含义是观察到预期界面，无法证明服务器交易成功。无证据即 unknown，取消可能没有动作记录。decision_ms 是该观察耗时。未实现重启后的历史重建。字段、动作与测试边界见测试摘要。

## 覆盖文件（相对仓库根）
```text
apps/desktop/src-tauri/src/main.rs
apps/desktop/src-tauri/tauri.conf.json
apps/desktop/src/index.html
apps/desktop/src/main.js
apps/desktop/src/styles.css
crates/maa-cli/src/main.rs
crates/maa-core/src/control.rs
crates/maa-core/src/diagnosis.rs
crates/maa-core/src/lib.rs
crates/maa-core/tests/a4.rs
crates/maa-daemon/src/main.rs
crates/maa-ipc/src/client.rs
crates/maa-ipc/src/server.rs
crates/maa-ipc/tests/a5.rs
crates/maa-ipc/tests/ipc.rs
crates/maa-ipc/tests/ipc_a2.rs
crates/maa-task/src/lib.rs
crates/maa-task/src/resolve.rs
crates/maa-task/tests/a3.rs
crates/maa-types/src/redact.rs
crates/maa-types/src/trace.rs
schemas/trace-query-result.schema.json
schemas/trace-record.schema.json
xtask/src/m2_coverage.rs
xtask/src/main.rs
```
