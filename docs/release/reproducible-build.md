# 可复现构建与发布准备（P2-G）

> 状态：**已实际执行**。`scripts\windows\release-check.ps1` 已在 Win11 本机跑通全流程；CI 已在 GitHub Actions 实际执行通过（`linux` / `windows` / `desktop-windows`，真机与 GUI 交互不纳入 hosted CI），现状见 [`../STATUS.md`](../STATUS.md)。历史记录：本文件成文时 CI 与打包脚本均尚未在 GitHub Actions 或 Win11 上实际运行过。

## 1. 版本锁定

| 组件 | 锁定方式 | 说明 |
| --- | --- | --- |
| Rust 依赖 | `Cargo.lock`（主 workspace）、`apps/desktop/src-tauri/Cargo.lock` | CI 建议加 `--locked`；新增 crate（`maa-mcp`、`maa-replay`）的 lock 条目是手工补的，**首次构建后如果 cargo 改写了 lock，要以 cargo 的结果为准并重新生成哈希清单** |
| ONNX Runtime | `ort = "=2.0.0-rc.15"`，默认 `download-binaries` 下载 **ORT 1.31.0** 并静态链接 | 只用 **CPU 执行器**（`maa-vision` 不注册任何 EP），这就是 CPU 回退策略本身，没有 GPU 分支可以失败 |
| DirectML | Windows 下 `ort-sys` 仍会复制 `DirectML.dll` | 符号链接导致的 os error 5/32 用 `scripts/windows/ort-directml-guard.ps1` 规避（预置真实副本），**不要删整个 target** |
| Linux ORT | `config/ort-linux-glibc235.toml`（动态链接 1.31.x） | 只用于 glibc 2.35 开发机，**不要提交 `.cargo/config.toml`** |
| OpenCV | `opencv = "=0.102.0"`，Windows 用 `opencv_world510` | 环境变量见 `docs/acceptance/windows-m0-checklist.md` §1 |
| 上游资源 | `resource.lock`（固定上游 commit 和文件哈希） | **不追上游最新资源**；升级资源 = 修改 lock + 全量回归（validate-resource / ocr-eval / 回放黄金样例） |
| 哈希清单 | `docs/release/hash-manifest.json`，由 `cargo run -p xtask -- hash-manifest [--check]` 生成或校验 | 覆盖两个 lockfile、`resource.lock`、`schemas/*`、OCR/模板/故障黄金数据 |

## 2. Windows 环境要点

- **长路径**：`git config --global core.longpaths true`；系统层面需要 `HKLM\SYSTEM\CurrentControlSet\Control\FileSystem\LongPathsEnabled=1`（`release-check.ps1` 只检查、提示，不修改注册表）。
- `CARGO_BUILD_JOBS=4`（满并发会触发 `rustc 0xc0000005`）。
- vendor 必须用 `scripts\windows\bootstrap-vendor.ps1` 拉取，或者设置 `core.autocrlf=false`。

## 3. CRLF / BOM

- 本仓库的源码文件是 **CRLF、无 BOM**（与 00cc7d0 基线一致），增量包也保持这一点。
- 新增的 `.gitattributes` 把仓库内容规范为 LF（`* text=auto`），对 `keys.txt` 和二进制资产强制不转换。**合入后第一次执行 `git add --renormalize .` 会产生一次全量换行规范化提交**，建议单独提交，或者暂不 renormalize，只让新文件生效。
- PowerShell 脚本保持 ASCII 和 CRLF（PS 5.1 会把无 BOM 的 UTF-8 当 ANSI 读，中文会乱码）。

## 4. 发布检查脚本

`scripts\windows\release-check.ps1`（已在 Win11 本机跑通全流程）依次执行：环境检查（longpath、LIBCLANG_PATH、OpenCV 变量）→ fmt → clippy → test → `schemas --check` → `hash-manifest --check` → validate-resource → ocr-eval → `replay --trace testdata\fault_runs\startup_fail_trace.json --lint-only` → 桌面端 `cargo build`（可选 `-Bundle` 执行 `cargo tauri build`）。任一步失败就以非零退出码退出，并打印步骤名。

## 5. CI

`.github/workflows/ci.yml` 在 Windows job 末尾追加了 `hash-manifest --check`、回放结构检查、`maa-mcp` / `maa-replay` 测试步骤。**已实际执行**：`linux` / `windows` / `desktop-windows` 三个 job 在 GitHub Actions 上通过（历史记录：本文件成文时这些步骤尚未在 GitHub Actions 运行过）。
