# Contributing to DSEE HX RE

Reports and pull requests are welcome in English, 简体中文 or 日本語. Please follow the [code of conduct](CODE_OF_CONDUCT.md). For a possible vulnerability, use [private reporting](SECURITY.md), not a public issue.

## Report a problem

[Search existing issues](https://github.com/x1aoqv/DSEE_HX_RE/issues) first. Add new evidence to an existing thread or [open a report](https://github.com/x1aoqv/DSEE_HX_RE/issues/new/choose). The desktop app is distributed through Releases; this repository builds the kernel only.

- **Output mismatch:** give the input format, DSP settings, reference version and first differing channel and frame if known. Distinguish raw PCM differences from container metadata. For gaps, say whether **Gapless album (WAV)** was enabled and which track boundary is affected.
- **Desktop problem:** include the ZIP filename, OS and steps to reproduce. For a reissued build, identify it with `Get-FileHash .\DSEE_HX_RE_v2.0.0.zip -Algorithm SHA256` in PowerShell.
- **Attachments:** prefer a short synthetic signal or a generator. Do not upload commercial tracks, Sony binaries, private captures or unredacted logs. Remove usernames, absolute paths and credentials.

## Licensing

Submit only code and documentation you have the right to contribute under the [MIT License](LICENSE). For new DSP tables or coefficients, describe how you generated them and include the derivation or generator when possible. Identify any third-party material and its license in your pull request.

## Build a change

Use the [Windows x64 build instructions](README.md#build) and work on a branch from `main`. Keep the change focused. Include a regression test for fixes when possible.

```powershell
cargo build --locked --release --examples
cargo test --locked --release -- --test-threads=1
```

The default suite uses synthetic data. To exercise file and gapless export, put FFmpeg and FFprobe on `PATH` and run:

```powershell
cargo test --locked --release --test album --test queue -- --ignored --test-threads=1
```

Music Center capture tests require separate local fixtures. See [BIT_EXACT.md](crates/dsee-kern/BIT_EXACT.md) for their scope and limitations. Do not commit the fixtures.

## DSP review criteria

1. Preserve every output bit and the state used by subsequent blocks. A small numerical error or an inaudible change still counts as a mismatch. Never regenerate golden values from the implementation under test.
2. Explain changes to rounding, evaluation order, signed zero, subnormals, saturation and block boundaries where relevant. Do not enable fast-math or implicit FMA contraction. Keep a correct fallback when a fast path cannot prove its preconditions.
3. For file changes, compare complete output bytes using the same encoder and settings. For gapless export, also compare rejoined PCM against one continuous album render and verify each track length.
4. For performance claims, report the reference commit, CPU, compiler, input, settings and repeated timings. Separate kernel time from end-to-end export time. Passing a test set is not a proof for every input.

Open a pull request with the commands you ran, what passed, and any cases you could not check. If you change user-facing instructions, update the [English](README.md), [Chinese](README.zh-CN.md) and [Japanese](README.ja.md) READMEs together.
