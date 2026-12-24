# Development & Local Build Guide

This guide covers local build prerequisites, ONNX Runtime linking on older Linux distributions (glibc < 2.38), and the standard verification commands used in CI.

## Prerequisites

- **Rust**: Toolchain matching `rust-version` in root `Cargo.toml` (with `rustfmt` and `clippy` components).
- **OpenCV 4.x + libclang**: Required by `maa-vision` (`opencv = "=0.102.0"`).
  - Debian / Ubuntu: `sudo apt-get install libopencv-dev clang libclang-dev pkg-config`
  - Windows: See `scripts/windows/` and `.github/workflows/ci.yml` (`opencv_world510`).
- **ONNX Runtime 1.31.x**: Required by `maa-vision` (`ort = "=2.0.0-rc.15"`).

## Linux Build on Debian 12 / Ubuntu 22.04 (glibc 2.35–2.37)

By default, `ort-sys` downloads a prebuilt static `libonnxruntime.a` compiled against newer glibc (`>= 2.38`) and GCC 13 `libstdc++`. On Ubuntu 24.04+ this links out of the box.

On **Debian 12 (glibc 2.36)** or **Ubuntu 22.04 (glibc 2.35)**, link dynamically against the official ONNX Runtime `1.31.0` Linux x64 shared library instead:

1. Download and extract `onnxruntime-linux-x64-1.31.0.tgz` into `vendor/onnxruntime` (or any local directory, e.g. `/tmp/ort/onnxruntime-linux-x64-1.31.0`).
2. Either copy `config/ort-linux-glibc235.toml` to `.cargo/config.toml`, or export the environment variables directly:

```bash
export ORT_LIB_LOCATION=/path/to/onnxruntime-linux-x64-1.31.0/lib
export ORT_PREFER_DYNAMIC_LINK=1
export LD_LIBRARY_PATH="$ORT_LIB_LOCATION${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
```

3. Build and test normally with `--locked`.

## Standard Verification Gates

Run these checks before opening a PR (all enforced by `.github/workflows/ci.yml`):

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked --no-fail-fast -- --test-threads=1
cargo run -q --locked -p xtask -- schemas --check
cargo run -q --locked -p xtask -- hash-manifest --check
```

Do not modify `Cargo.lock` or `docs/release/hash-manifest.json` unless intentionally adding/updating dependencies or tracked release artifacts.
