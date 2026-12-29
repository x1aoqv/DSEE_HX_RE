# DSEE HX RE

[English](./README.md) · [简体中文](./README.zh-CN.md) · **日本語**

[![カーネルの回帰テスト](https://github.com/x1aoqv/DSEE_HX_RE/actions/workflows/kernel.yml/badge.svg?branch=main)](https://github.com/x1aoqv/DSEE_HX_RE/actions/workflows/kernel.yml)

DSEE HX RE は、Sony Music Center の DSEE HX による音声処理をオフラインで再現するプロジェクトです。このリポジトリには、C で実装した信号処理カーネルと、PCM バッファーや音声ファイルを処理するための Rust API が含まれています。複数ファイルの一括処理にも対応しています。

**[Windows x64 ポータブル版をダウンロード](https://github.com/x1aoqv/DSEE_HX_RE/releases/latest)** · [カーネルのビルド](#build) · [アルゴリズムの解説](#technical-analysis)

## デスクトップアプリ

リリースページから `DSEE_HX_RE_v2.0.0.zip` をダウンロードし、展開してから EXE を実行してください。`WebView2Loader.dll` は EXE と同じフォルダーに置いてください。AVX と FMA に対応した CPU および WebView2 ランタイムが必要です。FFmpeg と FFprobe は付属していません。`PATH` に追加するか、**設定**で実行ファイルを指定してください。

- **表示言語**：「設定 → 言語 / Language」で日本語、英語、中国語（簡体字）を選べます。選択した言語は次回の起動時にも適用されます。
- **書き出し**：ファイルまたはフォルダーをキューにドラッグし、出力先を選んで「書き出し開始」をクリックします。倍率が 2× の場合、44.1 kHz は 88.2 kHz に、48 kHz は 96 kHz になります。「詳細設定」の出力サンプルレートは DSEE の処理後に適用されます。
- **ギャップレス書き出し（WAV）**：有効にすると、前の曲のフィルター状態を次の曲に引き継ぎます。音声仕様が同じステレオ PCM WAV または FLAC を再生順に並べ、F76 と追加のリサンプリングをオフにし、空の出力先フォルダーを指定してください。曲の境目では、各曲を個別に処理した場合と結果が異なります。

カーネルのビルドにはデスクトップアプリのソースコードは含まれません。アプリを使用する場合は、GitHub が自動生成する「Source code」ではなく、ポータブル版の ZIP をダウンロードしてください。

## カーネルのソースコード

| パス | 内容 |
| --- | --- |
| [`native/kern`](native/kern) | HEQ、F76、F80 および [C API](native/kern/include/dsee_kern.h) |
| [`native/config`](native/config) | 処理モードの選択とメディアの設定 |
| [`crates/dsee-kern`](crates/dsee-kern) | [Rust API](crates/dsee-kern/src/lib.rs)、使用例、テスト |

<a id="build"></a>

## ビルドとテスト

Windows x64 環境で rustup を使って Rust をインストールし、MinGW-w64 GCC を `PATH` に追加してください。最適化ビルドでは AVX と FMA を使用します。Node.js や Tauri は不要です。

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
if (!(Test-Path .cargo/config.toml)) { Copy-Item .cargo/config.toml.example .cargo/config.toml }
cargo build --locked --release
cargo test --locked --release
```

次の例では、48 kHz のステレオ音声を読み込み、96 kHz、24 ビットの WAV ファイルに書き出します。ツールが `PATH` にない場合は、`DSEE_FFMPEG` と `DSEE_FFPROBE` を設定してください。

```powershell
cargo run --locked --release --example process_one -- input.wav output.wav 96000 24
```

丸め処理の結果を変えないために、`-ffast-math` や積和演算の自動融合を有効にしないでください。テストの対象範囲、Music Center の出力を用いた追加検証、ベンチマークは[ビット単位の回帰テスト記録](crates/dsee-kern/BIT_EXACT.md)（中国語）をご覧ください。

<a id="technical-analysis"></a>

## 技術解説

[Sony DSEE HX の仕組みと解析](https://x1aoqu.online/ja/p/dsee-hx/) では、実測したスペクトルをもとに、F76 による周波数帯域の移動、F80 によるスペクトルの折り返し、両者を組み合わせた場合の動作を解説しています。

## コミュニティ

[問題を報告](https://github.com/x1aoqv/DSEE_HX_RE/issues/new/choose) · [コントリビューションガイド](CONTRIBUTING.md) · [脆弱性を非公開で報告](SECURITY.md) · [アクセシビリティ](ACCESSIBILITY.md)

## ライセンス

本プロジェクトで独自に作成した C カーネル、Rust API、サンプル、テストおよび関連文書には [MIT ライセンス](LICENSE) が適用されます。非公開のデスクトップアプリの UI コードや配布用 ZIP ファイル全体を対象とするものではありません。

DSEE HX RE はソニーとは無関係の独立したプロジェクトであり、同社の公認を受けたものではありません。DSP のデータテーブル、依存関係、商標については[第三者に関する注記](THIRD_PARTY_NOTICES.md)をご覧ください。
