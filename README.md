# DSEE HX RE

**English** · [简体中文](./README.zh-CN.md) · [日本語](./README.ja.md)

[![Kernel regression](https://github.com/x1aoqv/DSEE_HX_RE/actions/workflows/kernel.yml/badge.svg?branch=main)](https://github.com/x1aoqv/DSEE_HX_RE/actions/workflows/kernel.yml)

DSEE HX RE is an offline reimplementation of the DSEE HX audio processing in Sony Music Center. This repository contains the C signal processing kernel and a Rust API for PCM buffers, individual files and batches.

**[Download the Windows x64 app](https://github.com/x1aoqv/DSEE_HX_RE/releases/latest)** · [Build the kernel](#build) · [How DSEE HX works](#technical-analysis)

## Desktop app

Download `DSEE_HX_RE_v2.0.0.zip` from the release assets, extract it and run the EXE. Keep `WebView2Loader.dll` beside it. The app requires an AVX/FMA-capable CPU and the WebView2 Runtime. FFmpeg and FFprobe are not bundled. Add them to `PATH` or select their executables in **Settings**.

- **Language:** Choose **Settings → Language** to switch between English, Simplified Chinese and Japanese. The app remembers your choice.
- **Export:** Drop files or folders into the queue, choose an output folder and click **Start export**. A 2× setting converts 44.1 kHz to 88.2 kHz or 48 kHz to 96 kHz. The separate output sample rate in **Advanced** applies after DSEE processing.
- **Gapless album (WAV):** This optional mode carries filter history across tracks. Use matching stereo PCM WAV or FLAC files in playback order, disable F76 and extra resampling, and choose an empty folder. Track boundaries differ from processing each file separately.

The desktop source is not part of the kernel build. To run the app, download the portable ZIP rather than GitHub’s automatic source archives.

## Kernel source

| Path | Contents |
| --- | --- |
| [`native/kern`](native/kern) | HEQ, F76, F80 and the [C API](native/kern/include/dsee_kern.h) |
| [`native/config`](native/config) | Mode selection and media configuration |
| [`crates/dsee-kern`](crates/dsee-kern) | [Rust API](crates/dsee-kern/src/lib.rs), examples and tests |

<a id="build"></a>

## Build and test

On Windows x64, install Rust via rustup and put MinGW-w64 GCC on `PATH`. The optimized build uses AVX and FMA. You do not need Node.js or Tauri.

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
if (!(Test-Path .cargo/config.toml)) { Copy-Item .cargo/config.toml.example .cargo/config.toml }
cargo build --locked --release
cargo test --locked --release
```

For example, process a 48 kHz stereo input and write a 96 kHz, 24-bit WAV. Set `DSEE_FFMPEG` and `DSEE_FFPROBE` if the tools are not on `PATH`.

```powershell
cargo run --locked --release --example process_one -- input.wav output.wav 96000 24
```

To preserve rounding behavior, do not enable `-ffast-math` or automatic multiply-add contraction. See the [bit-exact regression notes](crates/dsee-kern/BIT_EXACT.md) (in Chinese) for test coverage, optional Music Center captures and benchmarks.

<a id="technical-analysis"></a>

## Technical analysis

[How Sony DSEE HX works](https://x1aoqu.online/en/p/dsee-hx/) compares measured spectra to explain how F76 shifts frequency bands, how F80 mirrors them and what happens when the two stages run in sequence.

## Community

[Report an issue](https://github.com/x1aoqv/DSEE_HX_RE/issues/new/choose) · [Contribute](CONTRIBUTING.md) · [Report a vulnerability privately](SECURITY.md) · [Accessibility](ACCESSIBILITY.md)

## License

The original C kernel, Rust API, examples, tests and accompanying documentation are available under the [MIT License](LICENSE). This license does not cover the unpublished desktop UI or the release ZIP as a whole.

DSEE HX RE is an independent project, not affiliated with or endorsed by Sony. See [third-party notices](THIRD_PARTY_NOTICES.md) for DSP tables, dependencies and trademarks.
