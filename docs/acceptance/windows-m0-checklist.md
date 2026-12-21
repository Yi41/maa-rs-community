# Windows / Win11 实机验证清单（M0 关闭条件）

本清单覆盖 M0 验收第 1 条（Windows 构建/测试/clippy）与第 6 条（Tauri 2 外壳实机运行 + 自动重连）。
**当前状态（2026-12-18）：M0 已关闭。** 第 1 条 Windows 项（`verify-m0.ps1` 初轮 PASS → 云端同步新包覆写后复跑 PASS）与第 6 条 GUI 实机验收（A/B/C/D 四步 + 4 张截图 + 终端 1 日志）均已通过，详见 `docs/acceptance/m0-report.md`。本清单保留为操作记录与复核手册；截至成文时 Windows CI 尚未在 GitHub Actions 运行（当前三 job 已实际通过，见 [`../STATUS.md`](../STATUS.md)），关闭依据是 Win11 本机实测。下一步 M1 见 `docs/m1-kickoff.md`。

**M1-A 进展（2026-12-19 回传）**：A2 `verify-m1-a2.ps1` Win11 真机 PASS（8 checks 全过，`core_flow` 6 passed、`maa-ipc` 3+3 passed、`schemas --check` 12 files OK、`verify-m0.ps1` PASS / OCR 95/95）；A3 `verify-m1-a3.ps1` Win11 真机 PASS（15 checks 全过，StartUp `run_status=completed`，92 trace / 21 unique nodes，unsupported=0、error 全 null，最终到主界面），详见 `docs/acceptance/m1-a3-report.md` §3.1；A4/A5 云端实现与离线测试完成，待 Win11 用 `verify-m1-a4.ps1` / `verify-m1-a5.ps1` 复核（见 `m1-a4-report.md` / `m1-a5-report.md`）。

**第 6 条实测结果摘要（2026-12-18 回传）**：采用**方式 B** 直接运行 `apps\desktop\src-tauri\target\debug\maa-desktop.exe`（未走 `cargo tauri dev`；`tauri-cli 2.13.1` 已安装、`WebView2 159.0.4402.55`、`rustc 1.100.1`）。A pid=50220 → C pid=63960（自动重连变化）→ D pid=63960（关闭重开 GUI 保持附加）。状态栏文案符合预期；OCR 行因窗口宽度截断显示为 `PP-OCRv6_smal`，RPC `resource.info` 确认为 `PP-OCRv6_small_rec_infer`。B 步骤 `maa.exe rpc daemon.shutdown` 后显示 `daemon 未运行`，未崩溃。终端 1 日志：`D:\maa-rs-m0\maa-rs\artifacts\windows-m0\terminal1-daemon.log`（重启段有 relaunch 标记）。新包复跑 `verify-m0.ps1` PASS，`lifecycle-summary.json` `result=PASS`、11 项 checks 全过（run1 pid 56328 / run2 61068，与 GUI daemon 不同轮属正常）。未回传 `daemon-*.json`，无 token 泄露。

## 1. 前置条件（Win11）

| 项 | 要求 / 检查命令 |
| --- | --- |
| Rust | ≥ 1.92，MSVC 工具链：`rustup show` 应含 `x86_64-pc-windows-msvc (default)`；`rustc --version` |
| C++ 生成工具 | Visual Studio Build Tools（“使用 C++ 的桌面开发”工作负载，含 MSVC 与 Windows SDK） |
| WebView2 Runtime | Win11 通常自带：`Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}' -ErrorAction SilentlyContinue` 或“设置 → 应用”中能看到 Microsoft Edge WebView2 Runtime |
| LLVM / libclang | `C:\Program Files\LLVM\bin`，`LIBCLANG_PATH=C:\Program Files\LLVM\bin`（`opencv` crate 的 bindgen 需要） |
| OpenCV | 预编译包位于 `C:\opencv\build`（`vc16\bin`、`vc16\lib`、`include`），环境变量见 §1.1 |
| Tauri CLI | `cargo install tauri-cli --version "^2" --locked`，之后 `cargo tauri --version`（仅 `cargo tauri dev` 需要；也可直接运行构建产物 `maa-desktop.exe`） |
| Git / 长路径 | `git config --global core.autocrlf false`；`git config --system core.longpaths true`（需管理员） |
| 网络 | 首次构建需要访问 crates.io 与 `cdn.pyke.io`（`ort-sys` 下载 ONNX Runtime 1.31.0 Windows 预编译包） |
| 仓库 | `maa-rs/` 解压到 Win11 本地（如 `D:\maa-rs-m0\maa-rs`） |

### 1.1 Win11 已实测通过的环境配置（用户本机，全局环境变量）

| 变量 | 值 |
| --- | --- |
| `PATH`（追加） | `C:\Users\Yi41\.cargo\bin`、`C:\Program Files\LLVM\bin`、`C:\opencv\build\x64\vc16\bin` |
| `LIBCLANG_PATH` | `C:\Program Files\LLVM\bin` |
| `OPENCV_INCLUDE_PATHS` | `C:\opencv\build\include`（按实际安装目录核对） |
| `OPENCV_LINK_PATHS` | `C:\opencv\build\x64\vc16\lib`（按实际安装目录核对） |
| `OPENCV_LINK_LIBS` | `opencv_world510` |
| `CARGO_BUILD_JOBS` | `4`（正常构建保留；遇 `ort-sys` 复制 DLL 锁时临时降为 `1`，见下方规避说明） |

上述环境变量可在“系统属性 → 环境变量”或用 `setx` 写入（`setx` 后需新开终端；`PATH` 建议在系统设置里追加，避免覆盖），例如：

```powershell
setx LIBCLANG_PATH "C:\Program Files\LLVM\bin"
setx OPENCV_INCLUDE_PATHS "C:\opencv\build\include"
setx OPENCV_LINK_PATHS "C:\opencv\build\x64\vc16\lib"
setx OPENCV_LINK_LIBS "opencv_world510"
setx CARGO_BUILD_JOBS "4"
```

**Windows 构建稳定性规避（实测）**：`CARGO_BUILD_JOBS` 未限制（满并发）时，cargo 构建 + link 后立即读取产物会触发 `rustc` 以 `0xc0000005`（access violation）崩溃；降到 `-j 4` / `CARGO_BUILD_JOBS=4` 后 66 个 crate 全部编译通过。Windows 上请保留该变量（或 `cargo build -j 4`）。

**`ort-sys` Windows 复制 DLL 被占用（error 32）规避**：`ort-sys` 在 Windows 构建时会把 ONNX Runtime 的 `DirectML.dll` / `onnxruntime*.dll` 复制到 `target\debug\build\ort-sys\...` 及测试/可执行文件目录；若并行构建或其他进程正在读取/扫描该 DLL，会报 `The process cannot access the file because it is being used by another process. (os error 32)`。处理顺序（不改源码、不删整个 `target`）：
1. 开启 Windows 开发者模式（管理员 PowerShell，或“设置 → 隐私和安全性 → 开发者选项”）：
   ```powershell
   reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock" /t REG_DWORD /f /v AllowDevelopmentWithoutDevLicense /d 1
   ```
   开启后 `ort-sys v2.0.0-rc.15` 复制 DLL 可走 `std::os::windows::fs::symlink_file`，error 32 消失（Win11 实测有效）。**但后续构建可能在 `fs::remove_file(&out_path).unwrap()` 报 `OS error 5`（拒绝访问，即使 ACL 正常、无进程占用）**（A3 轮 Win11 实测）。
2. 仅清理被占用的 `target\debug\build\ort-sys` 子目录（不要删整个 `target`），确认没有残留的项目 `maa-desktop.exe` / `maad.exe` / `maa.exe` / `cargo.exe` / `rustc.exe` 或实时防病毒扫描占用 `onnxruntime*.dll`，必要时把项目目录与 `%USERPROFILE%\.cargo`、`%LOCALAPPDATA%\Temp` 加入 Defender 排除；等待 5 秒后只重试一次。若暂时无法开启开发者模式或遇 copy 锁，可临时设置 `$env:CARGO_BUILD_JOBS = "1"`（仅单次会话；正常构建仍保留 `4`）。
3. **A3 轮最终稳定规避（Win11 实测，`CARGO_BUILD_JOBS=4` 全程通过）**：遇到 `ort-sys` DirectML 符号链接 `error 5` 或 copy `error 32` 时，删除以下两个符号链接并预置真实 `DirectML.dll` 副本（18,527,776 字节；源为 `%LOCALAPPDATA%\ort.pyke.io\dfbin\x86_64-pc-windows-msvc\f99aaef23f12986abb05924c944d8433521263ad756b462df762a5a982c98405\DirectML.dll`），不要删整个 `target`：
   - `target\debug\DirectML.dll`
   - `target\debug\examples\DirectML.dll`
   示例（管理员或普通 PowerShell，先确认无残留 `maa*.exe`/`cargo.exe`/`rustc.exe`）：
   ```powershell
   $src = Get-ChildItem "$env:LOCALAPPDATA\ort.pyke.io\dfbin" -Recurse -Filter DirectML.dll |
          Where-Object { $_.Length -gt 0 } | Sort-Object Length -Descending | Select-Object -First 1
   foreach ($dst in @("target\debug\DirectML.dll", "target\debug\examples\DirectML.dll")) {
       $item = Get-Item -LiteralPath $dst -Force -ErrorAction SilentlyContinue
       if ($item -and (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
           Remove-Item -LiteralPath $dst -Force
       }
       $dir = Split-Path -Parent $dst
       if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
       Copy-Item -LiteralPath $src.FullName -Destination $dst -Force
   }
   ```
   云端已把该检查做成 `scripts\windows\ort-directml-guard.ps1`（dot-source 后 `Invoke-OrtDirectmlGuard -Root $Root -LogPath $Log`），并接入 `verify-m0.ps1` / `verify-m1-a2.ps1` / `verify-m1-a3.ps1` / `verify-m1-a4.ps1` / `verify-m1-a5.ps1` 的构建前步骤；已是真实 DLL 副本时跳过，只有符号链接时自动替换从缓存/另一目标/`ORT_DIRECTML_SOURCE` 复制的真实副本，无源时仅 WARN（首次构建仍走开发者模式或 `CARGO_BUILD_JOBS=1`）。
4. 仍报 error 32/5 时停止重试（最多再等 5 秒重试一次），回传 `ort-sys` 的 `build/dynamic_link.rs` 第 30–55 行、源/目标 DLL 列表与属性、占用进程 `Get-Process` 检查与完整报错日志，不改源码硬绕过、不删整个 `target`。

**PowerShell 编码与 JSON 参数传法（Win11 实测修复，已同步云端）**：
- 脚本开头统一设置 `[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)` 与 `$OutputEncoding`，否则 PowerShell 5.1 按 GBK 解码原生 UTF-8 输出会导致中文乱码或 `ConvertFrom-Json` 失败。
- 原生 `maa.exe rpc <method> <json>` 的 JSON 参数经过 PowerShell/Windows CRT 时，内层双引号会被剥掉，导致 `invalid params JSON`；传参前必须 `$jsonArg = $json -replace '"', '\"'`（`verify-m1-a2.ps1`、`verify-m1-a3.ps1` 已实现）。检查结论：`verify-m0.ps1` / `bootstrap-vendor.ps1` / `run-daemon.ps1` 无原生传 JSON 双引号参数场景，编码初始化已统一补上；`verify-m1-a2.ps1` 修复后 Win11 真机 PASS。

**PowerShell 5.1 兼容**：`verify-m0.ps1` 已通过内部 `Invoke-Native` / `Run-ToFile` 临时把 `$ErrorActionPreference` 降为 `Continue` 再执行原生命令，避免 cargo 写到 stderr 的正常进度（如 `Updating rsproxy-sparse index`）被当成终止性 `NativeCommandError`；是否成功只看退出码。脚本直接调 `maa.exe` 采集 JSON（不再经过 `cmd /c` 引号拼接）。

**重要**：Windows 上不要有 `maa-rs\.cargo\config.toml`（只用于 Ubuntu 22.04 / glibc 2.35 动态链接绕过）。若存在请删除。`ort` 在 Windows 已实测走默认 `download-binaries` 静态链接链路成功（Windows 上 `cargo build --workspace` 与 `ocr-eval` 均通过；此前“预期未实跑”已由用户 Win11 实测确认）。

### 1.2 vendor 准备与 CRLF 防护

`vendor/` 已 gitignore，不在分发的 zip 里。**必须用带 LF 防护的方式拉取**（Git for Windows 默认 `core.autocrlf=true` 会把 `PaddleOCR\rec\keys.txt` 检出为 CRLF，SHA-256 变成 `769e7f…` 而非 `resource.lock` 的 `b5f2bf…`，导致 `maa-ipc` 集成测试失败）：

```powershell
cd maa-rs
powershell -ExecutionPolicy Bypass -File scripts\windows\bootstrap-vendor.ps1
```

脚本做的事（等价手动版见下）：
- clone 时带 `-c core.autocrlf=false -c core.eol=lf`，并在每个 vendor 仓库 checkout 之前写入 `git config core.autocrlf false` / `git config core.eol lf`；
- checkout 后用 `Get-FileHash` 校验 `resource\PaddleOCR\rec\keys.txt` 的 SHA-256 是否等于 `b5f2bfe2bdd9448429e3e82b51c789775d9b42f2403d082b00662eb77e401c5d`；
- 若已有旧检出被 CRLF 污染（哈希不符），按字节把 `CRLF → LF` 原地转回（18708 行，93655 → 74947 字节）并再次校验哈希，仍不符则报错退出。

手动版：

```powershell
cd maa-rs
git config --global core.autocrlf false
New-Item -ItemType Directory -Force vendor | Out-Null
git clone -c core.autocrlf=false -c core.eol=lf --filter=blob:none --no-checkout https://github.com/MaaAssistantArknights/MaaAssistantArknights vendor/MaaAssistantArknights
git -C vendor/MaaAssistantArknights config core.autocrlf false
git -C vendor/MaaAssistantArknights config core.eol lf
git -C vendor/MaaAssistantArknights checkout bf524a20b2c1028940f9fa00aeb46e11de65bde9 -- resource
git clone -c core.autocrlf=false -c core.eol=lf https://github.com/MaaAssistantArknights/MaaTestSet vendor/MaaTestSet
git -C vendor/MaaTestSet config core.autocrlf false
git -C vendor/MaaTestSet config core.eol lf
git -C vendor/MaaTestSet checkout dfb2238c3882a396026d9963e0b5c6fcc6c858c4
Get-FileHash vendor\MaaAssistantArknights\resource\PaddleOCR\rec\keys.txt -Algorithm SHA256
# 期望 B5F2BFE2BDD9448429E3E82B51C789775D9B42F2403D082B00662EB77E401C5D
```

若 `keys.txt` 已被转成 CRLF 且手边有备份（如 `temp\keys.txt.crlf.bak`），不要直接覆盖原文件，按 §1.2 脚本规范化或：

```powershell
$p = "vendor\MaaAssistantArknights\resource\PaddleOCR\rec\keys.txt"
$t = [System.IO.File]::ReadAllText($p)
[System.IO.File]::WriteAllText($p, $t.Replace("`r`n", "`n"), (New-Object System.Text.UTF8Encoding($false)))
```

## 2. 一键自动验证（第 1 条，已实测 PASS）

```powershell
# 在 maa-rs 根目录
powershell -ExecutionPolicy Bypass -File scripts\windows\verify-m0.ps1
```

脚本（全部输出写入 `artifacts\windows-m0\verify-m0.log`）依次执行：

1. 打印 `rustc --version`、`cargo --version`、`cargo tauri --version`、OS 版本与关键环境变量（`CARGO_BUILD_JOBS` / `LIBCLANG_PATH` / `OPENCV_*`）。
2. `cargo fmt --all -- --check` → `cargo clippy --workspace --all-targets -- -D warnings` → `cargo build --workspace` → `cargo test --workspace` → `cargo test -p maa-desktop-core`。
3. `xtask schemas --check`；`xtask validate-resource --json` 写入 `validation-report.json` 并断言 `errors=0`、节点 4076、模板 2918；`xtask ocr-eval` 断言 PP-OCRv6 `rate >= 0.98`。
4. `cargo build --manifest-path apps\desktop\src-tauri\Cargo.toml`，确认生成 `apps\desktop\src-tauri\target\debug\maa-desktop.exe`（编译验证 Tauri 2 + WebView2 SDK）。
5. 在**隔离的发现文件**（`$env:MAA_RS_DAEMON = artifacts\windows-m0\daemon.json`，不影响 `%LOCALAPPDATA%\maa-rs`）下用真实 `maad.exe` / `maa.exe` 跑生命周期：
   - 启动 `maad` 等待 discovery → `maa status --json`（断言 `state=idle`）→ `maa ping` → `maa resource info`（断言 `errors=0 / node_count=4076 / template_count=2918`）→ `maa resource resolve StartUp`；
   - 错误 token 调 `ping` 必须失败（退出码非 0）；
   - `maa rpc daemon.shutdown` 后进程 10 s 内退出且 discovery 文件被删除，随后 `maa status` 必须失败；
   - 重启 `maad`：断言 pid / ws_url / token 全部变化；`maa status`、`maa ping` 通过新 discovery 自动重新连上；用**旧 token** 连新 daemon 必须失败；
   - 结束时写 `lifecycle-summary.json`（`result: "PASS"`）。

脚本末尾打印 `PASS: automated checks completed` 即自动部分通过。可选参数：`-SkipEval`、`-SkipDesktopBuild`。

**Win11 实测记录（2026-12-18，用户执行）**：`PASS / EXIT=0`。已通过：fmt、clippy、build、workspace test、`maa-desktop-core` 5 tests、schemas、validate-resource（`errors=0 / warnings=285 / nodes=4076 / templates=2918 / PP-OCRv6_small / digests_checked=true`）、ocr-eval、`maa-desktop.exe` 产出、daemon 生命周期 11 项。日志：`D:\maa-rs-m0\maa-rs\artifacts\windows-m0\verify-m0.log`。

> 云端同步（2026-12-18）：用户 Win11 暴露的 3 个问题已同步进云端工程——`crates/maa-ipc/src/discovery.rs` Windows 分支 `needless_return`、`verify-m0.ps1` PS5.1 stderr 处理、`bootstrap-vendor.ps1` 的 LF 防护与 keys.txt 哈希校验。同步后的脚本/代码尚未由用户在 Win11 复跑；下一次执行请用新包并回传新的 `verify-m0.log`。
> Linux 等价脚本 `scripts/verify-m0-ipc.sh` 已在云主机用真实二进制跑通（同一套断言）。

### 2.1 Windows CI 说明（无需你操作，仅记录）

`.github/workflows/ci.yml` 定义三个 job：`linux`（ubuntu-24.04）、`windows`（windows-latest：choco 安装 LLVM/OpenCV + 环境变量、`CARGO_BUILD_JOBS=4`、fmt/clippy/build/test/schemas/validate/ocr-eval，并校验 keys.txt 哈希）、`desktop-windows`（windows-latest：`cargo test -p maa-desktop-core` + Tauri 外壳 `cargo build` + 上传 `maa-desktop.exe`）。文件头 `STATUS` 已更新为 **executed on GitHub Actions via push / pull_request / workflow_dispatch**；M0 关闭时该文件尚未在 GitHub Actions 运行，后续 `linux` / `windows` / `desktop-windows` 三个 job 均已实际通过（见 [`../STATUS.md`](../STATUS.md)）。第 1 条已由本地 `verify-m0.ps1` 通过关闭，不依赖 CI。

## 3. 手动步骤：运行 Tauri 2 外壳 + 自动重连（第 6 条，待执行）

先确认 `verify-m0.ps1` 已通过（`target\debug\maad.exe`、`maa.exe`、`apps\desktop\src-tauri\target\debug\maa-desktop.exe` 均存在）。

**终端 1 — 启动 daemon**（默认 discovery：`%LOCALAPPDATA%\maa-rs\daemon.json`；确保未设置 `MAA_RS_DAEMON`）：

```powershell
cd D:\maa-rs-m0\maa-rs
powershell -ExecutionPolicy Bypass -File scripts\windows\run-daemon.ps1
# 等价于: target\debug\maad.exe --resource vendor\MaaAssistantArknights\resource --variant CN
```

**终端 2 — 启动桌面外壳**（二选一）：

```powershell
# 方式 A：Tauri CLI（需要已安装 cargo-tauri 2；cargo tauri --version 有输出）
cd D:\maa-rs-m0\maa-rs\apps\desktop
cargo tauri dev

# 方式 B：直接运行 verify-m0.ps1 已构建好的调试可执行文件（不需要 tauri-cli）
D:\maa-rs-m0\maa-rs\apps\desktop\src-tauri\target\debug\maa-desktop.exe
```

> 任一方式打开一个标题为 `MAA · Rust 控制台 (M0 外壳)` 的窗口即为 GUI 启动成功。方式 A 若报错（如 `cargo tauri` 未安装、WebView2 加载失败、编译错误），直接回传终端 2 最后 80 行，并先用方式 B 尝试。

### 验收动作与截图（期望状态栏文案）

界面为顶部状态栏（连接圆点 + 阶段 + daemon 版本/协议/pid + resource 概要）与“最近一次 RPC 结果”原始 JSON 面板；前端每 2 秒调用后端 `daemon_status`（后端重新读 discovery → `system.ping` → `resource.info`）。

| 步骤 | 操作 | 预期状态栏文案 | 保存 |
| --- | --- | --- | --- |
| A 初始连接 | 终端 1 已启动 daemon 后打开 GUI，等最多约 2–4 s | 阶段：`已连接`；版本行：`daemon 0.1.0 (协议 v1) · pid <N>`；resource 行：`resource CN · 4076 节点 / 2918 模板 · 285 警告 · OCR PP-OCRv6_small_rec_infer`；圆点为绿色；错误框隐藏；原始 JSON 中 `phase` 为 `connected`、`connected` 为 `true` | 截图 `A-connected.png`（包含窗口标题、状态栏、pid、resource 行，最好连同右侧/下方原始 JSON） |
| B 停掉 daemon | **保持 GUI 打开**，另开终端 3：`cd D:\maa-rs-m0\maa-rs; target\debug\maa.exe rpc daemon.shutdown` | 约 2 s 内阶段变为 `daemon 未运行`，版本行变为 `等待启动 maad…`，resource 行变为 `每 2 秒自动探测发现文件`，圆点变黄，错误框显示“未找到 daemon 发现文件…”之类 `last_error`；页面不崩溃、不白屏；终端 1 的 maad 进程退出 | 截图 `B-disconnected.png` |
| C 重启 daemon 自动重连 | 终端 1 重新执行 `run-daemon.ps1`（新 pid、新随机端口、新 token），**不要动 GUI** | 约 2–4 s 内阶段自动回到 `已连接`，`daemon 0.1.0 (协议 v1) · pid <N2>` 中 **pid 与步骤 A 不同**，resource 行重新出现完整内容 | 截图 `C-reconnected.png`，并记录 A/C 两个 pid |
| D 附加外部 daemon | 关闭 GUI 窗口（daemon 继续运行，终端 3 `maa.exe ping` 应仍成功），再重新打开 GUI（方式 A 或 B 均可） | 新窗口启动后在 2–4 s 内直接显示 `已连接` 及与步骤 C 相同的 pid/resource（证明“先启动 daemon、后开 GUI”的附加链路） | 截图 `D-attach-after-gui-restart.png` |
| E 关闭 GUI 不影响 daemon | 可选：在步骤 D 后再关 GUI，终端 3 执行 `target\debug\maa.exe ping` | ping 仍成功（说明 GUI 只是客户端，daemon 独立运行） | 无需截图 |

若某一步显示 `daemon 不可达`（红点，`daemon 不可达` 文案 = discovery 存在但 WS 连不上），请先等一个轮询周期；仍不行则截“原始 JSON”面板 + 终端 1 的日志回传。

### 回传清单（关闭 M0 第 6 条所需）

1. 截图 `A-connected.png`、`B-disconnected.png`、`C-reconnected.png`、`D-attach-after-gui-restart.png`（4 张；文件名可自定，但请说明哪张对应 A/B/C/D，并注明 A 与 C 的 pid）。
2. 方式 A 的终端 2 输出（最后 30 行即可）或方式 B 的启动方式说明；GUI 运行时终端 1 的 `maad` 日志 `maad-1.out.log` / `maad-1.err.log`（若为手动启动，贴终端 1 输出亦可）。
3. `cargo tauri --version`（若用方式 A）、`rustc --version`、WebView2 Runtime 版本（`Get-AppxPackage *EdgeWebView*` 或 Edge 设置→关于）。
4. 若失败：终端 2 最后 80 行完整报错（`ort-sys` / `tauri` / `webview2` / `link.exe` 关键字优先）+ 截图；若是状态栏不更新，回传窗口内“最近一次 RPC 结果”原始 JSON 与 `maa.exe status --json` 输出。
5. 同步补丁后的复跑（推荐，用于复核第 1 条云端同步无回归）：用新包重跑 `verify-m0.ps1`，回传新的 `verify-m0.log` 末尾 `PASS` 行与 `lifecycle-summary.json`。

> 安全提示：`artifacts\windows-m0\daemon-*.json` 含 bearer token，不要发这两个文件；`lifecycle-summary.json` 与 `verify-m0.log` 不含 token。

## 4. 常见问题

| 现象 | 处理 |
| --- | --- |
| `ort-sys` 下载失败（cdn.pyke.io 超时） | 重试或配置代理后 `cargo build --workspace`；持续失败回传日志 |
| `rustc` 崩溃 `0xc0000005` / `STATUS_ACCESS_VIOLATION` | 满并发构建 + read-after-link 触发；设 `CARGO_BUILD_JOBS=4` 或 `cargo build -j 4`（见 §1.1） |
| `maa-ipc` 测试报 `keys.txt` SHA-256 不匹配（`769e7f…` vs `b5f2bf…`） | vendor 被 CRLF 污染；重跑 `scripts\windows\bootstrap-vendor.ps1`（自动转回 LF 并校验），并给 vendor 仓库设 `core.autocrlf=false` / `core.eol=lf` |
| `verify-m0.ps1` 在 PS5.1 报 `NativeCommandError` / 脚本提前终止 | 确保使用 2026-12-18 之后的新版脚本（内部 `Invoke-Native` 已在原生命令期间把 `$ErrorActionPreference` 设为 `Continue`）；旧版请更新 |
| `verify-m1-a2.ps1` / `verify-m1-a3.ps1` / `verify-m1-a4.ps1` / `verify-m1-a5.ps1` 报 `invalid params JSON` | 原生参数 JSON 双引号被 Windows CRT 剥离；确认脚本对传给 `maa rpc` / `maa task append|update` / `maa config patch` 的 JSON 参数做了 `"` → `\"` 转义（`Invoke-Rpc` / `Escape-JsonArg`） |
| PowerShell 中文输出乱码、`ConvertFrom-Json` 偶发失败 | 脚本未设置 UTF-8 控制台编码；使用已加 `[Console]::OutputEncoding = UTF8` 的脚本，或临时执行 `[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)` |
| Windows 构建报 `ort-sys` copy `os error 32` / `DirectML.dll` 被占用，或符号链接 `remove_file` `OS error 5` | 最终稳定规避：删除 `target\debug\DirectML.dll` 与 `target\debug\examples\DirectML.dll` 两个符号链接，预置真实 `DirectML.dll` 副本（18,527,776 字节，来自 `%LOCALAPPDATA%\ort.pyke.io\dfbin\...`）；`scripts\windows\ort-directml-guard.ps1` 已在各 verify 脚本构建前自动处理。也可临时 `$env:CARGO_BUILD_JOBS="1"` 或开启开发者模式；仅清理 `target\debug\build\ort-sys`，停止残留项目进程，**不删整个 `target`**（详见 §1.1） |
| `cargo tauri` 报未安装 | `cargo install tauri-cli --version "^2" --locked`，或直接用方式 B 运行 `maa-desktop.exe` |
| GUI 启动后一直 `连接中…` | 确认终端 1 已写 discovery（`%LOCALAPPDATA%\maa-rs\daemon.json`）；`target\debug\maa.exe status` 是否成功；确认没有残留的 `MAA_RS_DAEMON` 环境变量指向别处 |
| 状态栏显示 `daemon 不可达` | discovery 文件存在但连接失败：等一次轮询会自动恢复；若持续，检查是否有残留 `maa-rs` 进程或防火墙拦截 `127.0.0.1` 回环 |
| Windows 上出现 `.cargo\config.toml` | 删除该目录后重新构建（否则会继承 Linux 动态库配置导致 `ort-sys` 找 `libonnxruntime.so`） |
| 状态栏 resource 显示 `?` | 回传 `maa.exe resource info` 输出与 `verify-m0.log` 的 `validation` 行 |