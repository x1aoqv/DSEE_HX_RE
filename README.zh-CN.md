# DSEE HX RE

[English](./README.md) · **简体中文** · [日本語](./README.ja.md)

[![内核回归测试](https://github.com/x1aoqv/DSEE_HX_RE/actions/workflows/kernel.yml/badge.svg?branch=main)](https://github.com/x1aoqv/DSEE_HX_RE/actions/workflows/kernel.yml)

DSEE HX RE 离线复现了 Sony Music Center 中的 DSEE HX 音频处理算法。本仓库提供 C 信号处理内核和 Rust 接口，支持处理 PCM 缓冲区、单个文件和批量任务。

**[下载 Windows x64 便携版](https://github.com/x1aoqv/DSEE_HX_RE/releases/latest)** · [构建内核](#build) · [了解算法原理](#technical-analysis)

## 桌面软件

从发布页下载 `DSEE_HX_RE_v2.0.0.zip`，解压后运行 EXE，保留同目录下的 `WebView2Loader.dll`。需要支持 AVX 和 FMA 的处理器及 WebView2 运行时。软件不附带 FFmpeg 和 FFprobe，请将它们加入 `PATH`，或在**设置**中指定可执行文件。

- **界面语言**：在**设置 → 语言 / Language** 中选择简体中文、英语或日语。软件会记住你的选择。
- **导出**：将文件或文件夹拖入队列，选择输出目录，点击**开始导出**。选择 2× 时，44.1 kHz 会提升至 88.2 kHz，48 kHz 会提升至 96 kHz。高级设置里的输出采样率则在 DSEE 处理完成后生效。
- **连续专辑导出（WAV）**：此选项默认关闭。开启后，滤波器状态会在曲目之间延续。请按播放顺序添加同规格的双声道 PCM WAV 或 FLAC，关闭 F76 和额外重采样，并选择空目录。分轨边界处的结果与逐首独立处理不同。

内核构建不包含桌面端源码。只想使用软件时，请下载便携版 ZIP，不要选 GitHub 自动生成的 Source code 压缩包。

## 内核源码

| 路径 | 内容 |
| --- | --- |
| [`native/kern`](native/kern) | HEQ、F76、F80 与 [C 接口](native/kern/include/dsee_kern.h) |
| [`native/config`](native/config) | 模式选择和媒体参数配置 |
| [`crates/dsee-kern`](crates/dsee-kern) | [Rust 接口](crates/dsee-kern/src/lib.rs)、示例和测试 |

<a id="build"></a>

## 构建与测试

在 Windows x64 上通过 rustup 安装 Rust，并将 MinGW-w64 GCC 加入 `PATH`。优化构建使用 AVX 和 FMA，不需要 Node.js 或 Tauri。

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
if (!(Test-Path .cargo/config.toml)) { Copy-Item .cargo/config.toml.example .cargo/config.toml }
cargo build --locked --release
cargo test --locked --release
```

以下示例读取 48 kHz 双声道音频，输出 96 kHz、24 位 WAV。如果工具不在 `PATH` 中，请设置 `DSEE_FFMPEG` 和 `DSEE_FFPROBE`。

```powershell
cargo run --locked --release --example process_one -- input.wav output.wav 96000 24
```

为保持原有舍入行为，请勿启用 `-ffast-math` 或自动乘加融合。测试覆盖范围、可选的 Music Center 采集对照和性能数据见[逐位回归记录](crates/dsee-kern/BIT_EXACT.md)。

<a id="technical-analysis"></a>

## 技术分析

[Sony DSEE HX 的原理、逆向分析与算法复现](https://x1aoqu.online/p/dsee-hx/)结合实测频谱，介绍 F76 的频谱搬移、F80 的频谱镜像，以及两者串联时的表现。

## 社区与反馈

[反馈问题](https://github.com/x1aoqv/DSEE_HX_RE/issues/new/choose) · [贡献指南](CONTRIBUTING.md) · [私密报告安全漏洞](SECURITY.md) · [无障碍说明](ACCESSIBILITY.md)

## 许可证

本项目原创的 C 内核、Rust 接口、示例、测试及配套文档采用 [MIT 许可证](LICENSE)。该许可不涵盖未公开的桌面端界面代码，也不适用于整个发行压缩包。

DSEE HX RE 是独立项目，与 Sony 无隶属关系，也未获其背书。有关 DSP 数据表、依赖项和商标的说明，见[第三方声明](THIRD_PARTY_NOTICES.md)。
