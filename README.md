# Sony DSEE HX — Reverse Engineering & Reimplementation

**Sony DSEE HX：逆向与实现**

**DSEE HX RE** is an offline Windows app that reimplements the DSEE HX bandwidth extension in Sony Music Center. FFmpeg decodes the audio, and a C kernel handles HEQ and DSX processing.

**DSEE HX RE** 是一款在 Windows 上离线运行的音频处理工具，复现了 Sony Music Center 中的 DSEE HX 带宽扩展算法。音频由 FFmpeg 解码，HEQ 和 DSX 由 C 内核处理。

---

<a id="technical-analysis"></a>

## Technical Analysis / 技术分析

How does DSEE HX generate high frequencies? The article traces the F76 and F80 processing paths and compares the results with measured spectra.

DSEE HX 如何生成高频成分？文中结合逆向分析与实测频谱，介绍了 F76 的频谱搬移、F80 的频谱镜像及两者串联时的表现。

- **English** · [How Sony DSEE HX works](https://x1aoqu.online/en/p/dsee-hx/)
- **简体中文** · [Sony DSEE HX 的原理、逆向分析与算法复现](https://x1aoqu.online/p/dsee-hx/)
- **日本語** · [Sony DSEE HX の仕組みと解析](https://x1aoqu.online/ja/p/dsee-hx/)

---

## Download / 下载

Download the **Windows x64** build from [GitHub Releases](https://github.com/x1aoqv/DSEE_HX_RE/releases). Add `ffmpeg` and `ffprobe` to your `PATH` or select their executables in **Settings**.

请从 [GitHub Releases](https://github.com/x1aoqv/DSEE_HX_RE/releases) 下载 **Windows x64** 版本。将 `ffmpeg` 和 `ffprobe` 加入 `PATH`，或在 **Settings（设置）** 中指定可执行文件的路径。

---

## Quick start / 快速开始

| Step | English | 简体中文 |
| --- | --- | --- |
| 1 | Open **DSEE HX RE**. Click **Add** or drag audio files into the window. | 打开 **DSEE HX RE**，点击 **添加**，或将音频文件拖入窗口。 |
| 2 | Click **Browse** to choose an output folder. | 点击 **浏览**，选择输出文件夹。 |
| 3 | Keep the suggested settings or adjust **Upsample** for each track or the whole queue. | 保留默认设置，或按曲目调整 **上采样扩展** 倍率，也可在工具栏批量设置。 |
| 4 | Click **Start**. Check the **Status** column for **Done** or **Error**. | 点击 **开始**，在 **状态** 栏查看各曲目是否处理完成。 |

### Input and output / 输入与输出

- **Input / 输入** — Common formats supported by FFmpeg, including WAV, FLAC, MP3 and M4A. 支持 FFmpeg 可解码的常见音频格式，包括 WAV、FLAC、MP3 和 M4A。
- **Export / 导出** — By default, the app keeps the source container where possible and tries to copy tags, cover art and lyrics. FLAC stays FLAC; M4A uses ALAC. 默认尽量保留原容器，并复制标签、封面和歌词。例如，FLAC 仍导出为 FLAC，M4A 使用 ALAC 编码。
- **Fallback / 格式回退** — An MP3 upsampled to 88.2 kHz is saved as WAV because MP3 cannot store that sample rate. 例如，MP3 不支持 88.2 kHz 采样率，上采样至该频率时默认导出为 WAV。
- **File names / 文件名** — Exports normally keep the original base name. The app adds `_dsee` when saving beside the source or when the output path would overwrite the source. 导出到其他目录时通常沿用原文件名；与源文件同目录或输出路径指向源文件时，会加上 `_dsee` 后缀。

---

## Main window / 主界面

| Control / 控件 | English | 简体中文 |
| --- | --- | --- |
| **Add** / 添加 | Add files to the queue. | 将文件加入列表。 |
| **Browse** / 浏览 | Choose the output folder. | 选择输出文件夹。 |
| Track list / 曲目列表 | Check the sample rate, same-rate extension, upsampling factor and status for each track. | 查看各曲目的采样率、同率扩展、上采样倍率和处理状态。 |
| Toolbar / 工具栏 | Apply an upsampling factor to the queue. Enable **Advanced** to set the F76 level manually. | 批量调整上采样倍率。开启 **高级设置** 后可手动指定 F76 Level。 |
| **Start** / 开始 | Process the queue. | 开始处理列表中的曲目。 |
| **Settings** / 设置 | Configure the interface, FFmpeg tools and export options. | 配置界面、FFmpeg 工具和导出选项。 |

DSEE upsampling stays within the source sample-rate family. For example, `2×` takes 44.1 kHz to 88.2 kHz and 48 kHz to 96 kHz. A separate **Output sample rate** in **Advanced** resamples the audio *after* DSEE processing.

DSEE 上采样保持采样率同族。例如，`2×` 会将 44.1 kHz 提升至 88.2 kHz，将 48 kHz 提升至 96 kHz。若在 **高级设置** 中另行指定 **输出采样率**，则会在 DSEE 处理完成后再重采样。

---

## Settings / 设置

| Option / 选项 | English | 简体中文 |
| --- | --- | --- |
| **Language** / 语言 | Chinese or English. | 中文或英文界面。 |
| **Theme** / 主题 | Follow the system or choose a color. | 跟随系统或自选配色。 |
| **FFmpeg / FFprobe** | Detect automatically or set paths manually. | 自动检测或手动指定路径。 |
| **Advanced** / 高级设置 | Set the output sample rate, bit depth (16/24/32-bit) and codec (PCM, FLAC or ALAC). | 指定输出采样率、位深（16/24/32 位）和编码（PCM、FLAC 或 ALAC）。 |
| **About** / 关于 | Version, repository and credits. | 版本、仓库和致谢。 |

**Advanced** also lets you override the F76 level, force the F80 factor (`1×`, `2×` or `4×`) or bypass HEQ. These overrides may produce different results from Music Center.

开启 **高级设置** 后，还可手动指定 F76 Level、强制设置 F80 倍率（`1×`、`2×` 或 `4×`）或绕过 HEQ。结果可能与 Music Center 的默认处理不同。

---

## License / 许可说明

For research / interoperability study. DSEE HX, Music Center, and related marks belong to their owners. Check local law and licenses before your use case.

研究 / 互操作学习用途。DSEE HX、Music Center 等商标归权利人所有。请自行确认当地法律与许可是否允许你的用途。
