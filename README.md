# DSEE HX RE — DSP kernel / 音频处理内核

This repository contains the C implementation of the HEQ and DSX processing paths and the Rust API for PCM, file and batch processing. The Windows desktop application is available as a [portable download](https://github.com/x1aoqv/DSEE_HX_RE/releases/latest).

本仓库提供 Sony Music Center 中 DSEE HX 的 C 内核与 Rust 接口，支持 PCM、文件和批量处理。桌面端不参与内核构建。需要图形界面请下载 [Windows x64 便携版](https://github.com/x1aoqv/DSEE_HX_RE/releases/latest)。

## Source / 源码

- [`native/kern`](native/kern) — HEQ, F76, F80 and the [C API](native/kern/include/dsee_kern.h) / 信号处理与 C 接口
- [`native/config`](native/config) — mode selection and media configuration / 模式选择与媒体参数配置
- [`crates/dsee-kern`](crates/dsee-kern) — [Rust API](crates/dsee-kern/src/lib.rs), examples and tests / Rust 接口、示例与测试
- [Bit-exact regression notes / 逐位回归、验证范围和性能记录](crates/dsee-kern/BIT_EXACT.md)

## Build and test / 构建与测试

Windows x64: install Rust with the GNU toolchain and put MinGW-w64 GCC on `PATH`. The optimized build uses AVX and FMA. No Node.js or Tauri required.

在 Windows x64 上使用 Rust GNU 工具链，并将 MinGW-w64 GCC 加入 `PATH`。优化构建使用 AVX 和 FMA，不需要 Node.js 或 Tauri。请勿启用 `-ffast-math` 或自动乘加融合。

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
if (!(Test-Path .cargo/config.toml)) { Copy-Item .cargo/config.toml.example .cargo/config.toml }
cargo build --locked --release
cargo test --locked --release
```

For the file example, add `ffmpeg` and `ffprobe` to `PATH` or set `DSEE_FFMPEG` and `DSEE_FFPROBE`. / 文件处理示例需要配置 FFmpeg 和 FFprobe，可使用 `PATH` 或上述环境变量。以下示例使用 48 kHz 双声道输入：

```powershell
cargo run --locked --release --example process_one -- input.wav output.wav 96000 24
```

<a id="technical-analysis"></a>

## Technical Analysis / 技术分析

How does DSEE HX generate high frequencies? The article traces the F76 and F80 processing paths and compares the results with measured spectra.

DSEE HX 如何生成高频成分？文中结合逆向分析与实测频谱，介绍了 F76 的频谱搬移、F80 的频谱镜像及两者串联时的表现。

- **English** · [How Sony DSEE HX works](https://x1aoqu.online/en/p/dsee-hx/)
- **简体中文** · [Sony DSEE HX 的原理、逆向分析与算法复现](https://x1aoqu.online/p/dsee-hx/)
- **日本語** · [Sony DSEE HX の仕組みと解析](https://x1aoqu.online/ja/p/dsee-hx/)

---

## License / 许可说明

For research / interoperability study. DSEE HX, Music Center, and related marks belong to their owners. Check local law and licenses before your use case.

研究 / 互操作学习用途。DSEE HX、Music Center 等商标归权利人所有。请自行确认当地法律与许可是否允许你的用途。
