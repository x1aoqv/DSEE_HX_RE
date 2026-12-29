//! Finalize DSP PCM WAV into the user-facing file: prefer source container/codec,
//! copy tags / cover / lyrics, and choose a non-colliding name.

use crate::error::{DseeError, Result};
use crate::media::{ffmpeg_path, soxr_aresample_filter};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

fn source_ext(input: &Path) -> String {
    input
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("wav")
        .to_ascii_lowercase()
}

/// Extension for the export file.
/// `force_codec`: `pcm`→wav, `flac`→flac, `alac`→m4a; `None` follows source
/// (hi-res rates force WAV when source cannot carry >48 kHz).
pub fn export_extension(input: &Path, output_rate: i32) -> String {
    export_extension_for(input, output_rate, None)
}

pub fn export_extension_for(
    input: &Path,
    output_rate: i32,
    force_codec: Option<&str>,
) -> String {
    match force_codec.map(|c| c.trim().to_ascii_lowercase()).as_deref() {
        Some("pcm") | Some("wav") => return "wav".into(),
        Some("flac") => return "flac".into(),
        Some("alac") | Some("m4a") => return "m4a".into(),
        _ => {}
    }
    let ext = source_ext(input);
    match ext.as_str() {
        "mp3" | "aac" | "ogg" | "opus" | "wma" if output_rate > 48_000 => "wav".into(),
        "wave" => "wav".into(),
        "aif" => "aiff".into(),
        other => other.into(),
    }
}

fn dirs_equal(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// Same basename+ext as the source when exporting elsewhere; `_dsee` suffix
/// only when the destination directory is the source directory (or would
/// overwrite the source file).
pub fn default_output_path(input: &Path, out_dir: &Path, output_rate: i32) -> PathBuf {
    default_output_path_for(input, out_dir, output_rate, None)
}

pub fn default_output_path_for(
    input: &Path,
    out_dir: &Path,
    output_rate: i32,
    force_codec: Option<&str>,
) -> PathBuf {
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("out");
    let ext = export_extension_for(input, output_rate, force_codec);
    let same_dir = input
        .parent()
        .map(|p| dirs_equal(p, out_dir))
        .unwrap_or(true);
    let mut name = if same_dir {
        format!("{stem}_dsee.{ext}")
    } else {
        format!("{stem}.{ext}")
    };
    let mut dest = out_dir.join(&name);
    // Never overwrite the source itself.
    if let (Ok(a), Ok(b)) = (fs::canonicalize(input), fs::canonicalize(&dest)) {
        if a == b {
            name = format!("{stem}_dsee.{ext}");
            dest = out_dir.join(&name);
        }
    } else if dest == input {
        name = format!("{stem}_dsee.{ext}");
        dest = out_dir.join(&name);
    }
    let _ = name;
    dest
}

/// ffmpeg `alac` only accepts planar layouts (`s16p` / `s32p`).
fn alac_sample_fmt(bits: &str) -> &'static str {
    match bits.trim() {
        "16" => "s16p",
        _ => "s32p",
    }
}

fn flac_sample_fmt(bits: &str) -> &'static str {
    match bits.trim() {
        "16" => "s16",
        "24" => "s32", // ffmpeg flac encodes 24 in s32 container
        _ => "s32",
    }
}

// Both the seekable and piped WAV inputs must use exactly the same encoder.
pub(crate) fn flac_export_args(bits: &str) -> Vec<&'static str> {
    let mut args = vec![
        "-c:a", "flac", "-sample_fmt", flac_sample_fmt(bits),
        "-c:v", "copy", "-disposition:v", "attached_pic",
    ];
    if bits.trim() == "24" {
        args.extend(["-bits_per_raw_sample", "24"]);
    }
    args
}

/// Resample a PCM WAV to `rate` with soxr at max precision (s32le intermediate).
pub fn resample_wav_soxr(src: &Path, dst: &Path, rate: i32) -> Result<()> {
    if rate <= 0 {
        return Err(DseeError::Msg("invalid resample rate".into()));
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(DseeError::Io)?;
    }
    let ffmpeg = ffmpeg_path()?;
    let filter = soxr_aresample_filter(rate);
    let out = command(&ffmpeg)
        .args([
            "-y",
            "-v",
            "error",
            "-i",
            &src.display().to_string(),
            "-af",
            &filter,
            "-ar",
            &rate.to_string(),
            "-c:a",
            "pcm_s32le",
            &dst.display().to_string(),
        ])
        .output()
        .map_err(|e| DseeError::Ffmpeg(e.to_string()))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(DseeError::Ffmpeg(if err.is_empty() {
            format!("ffmpeg resample exit {}", out.status)
        } else {
            err
        }));
    }
    Ok(())
}

/// Re-encode / remux `pcm_wav` to `dest`, copying metadata (and cover) from `source`.
pub fn finalize_export(
    source: &Path,
    pcm_wav: &Path,
    dest: &Path,
    output_rate: i32,
    output_bits: &str,
) -> Result<()> {
    finalize_pcm(source, pcm_wav, dest, output_rate, output_bits, None)
}

// Only our own writer can vouch for the format of a temporary PCM file.
// An arbitrary input to the public finalize_export still needs conversion.
pub(crate) fn finalize_pcm(
    source: &Path,
    pcm_wav: &Path,
    dest: &Path,
    output_rate: i32,
    output_bits: &str,
    pcm_bits: Option<u16>,
) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(DseeError::Io)?;
    }
    let ffmpeg = ffmpeg_path()?;
    let ext = dest
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("wav")
        .to_ascii_lowercase();

    // Always take audio from processed WAV; metadata / attached pics from source.
    let mut args: Vec<String> = vec![
        "-y".into(),
        "-v".into(),
        "error".into(),
        "-i".into(),
        pcm_wav.display().to_string(),
        "-i".into(),
        source.display().to_string(),
        "-map".into(),
        "0:a:0".into(),
        "-map".into(),
        "1:v?".into(),
        "-map_metadata".into(),
        "1".into(),
        "-map_chapters".into(),
        "1".into(),
    ];

    match ext.as_str() {
        "wav" | "wave" if pcm_bits.is_some() && pcm_bits == output_bits.trim().parse().ok() => {
            // Q31 has already been truncated and packed to the requested depth.
            args.extend(["-c:a".into(), "copy".into(), "-c:v".into(), "copy".into()]);
        }
        "wav" | "wave" => {
            let codec = match output_bits.trim() {
                "16" => "pcm_s16le",
                "32" => "pcm_s32le",
                _ => "pcm_s24le",
            };
            args.extend(["-c:a".into(), codec.into(), "-c:v".into(), "copy".into()]);
        }
        "flac" => args.extend(flac_export_args(output_bits).into_iter().map(String::from)),
        "aiff" | "aif" => {
            let codec = match output_bits.trim() {
                "16" => "pcm_s16be",
                "32" => "pcm_s32be",
                _ => "pcm_s24be",
            };
            args.extend(["-c:a".into(), codec.into(), "-c:v".into(), "copy".into()]);
        }
        "m4a" | "mp4" | "alac" => {
            // Hi-res / lossless m4a → ALAC (planar sample formats only).
            args.extend([
                "-c:a".into(),
                "alac".into(),
                "-sample_fmt".into(),
                alac_sample_fmt(output_bits).into(),
                "-c:v".into(),
                "copy".into(),
                "-disposition:v".into(),
                "attached_pic".into(),
            ]);
            if output_bits.trim() == "24" {
                args.extend(["-bits_per_raw_sample".into(), "24".into()]);
            }
        }
        "mp3" if output_rate <= 48_000 => {
            args.extend([
                "-c:a".into(),
                "libmp3lame".into(),
                "-b:a".into(),
                "320k".into(),
                "-write_id3v2".into(),
                "1".into(),
                "-id3v2_version".into(),
                "3".into(),
                "-c:v".into(),
                "copy".into(),
                "-disposition:v".into(),
                "attached_pic".into(),
            ]);
        }
        "ogg" | "opus" if output_rate <= 48_000 => {
            let codec = if ext == "opus" { "libopus" } else { "libvorbis" };
            args.extend([
                "-c:a".into(),
                codec.into(),
                "-c:v".into(),
                "copy".into(),
            ]);
        }
        // Fallback: WAV (should not happen if export_extension matched).
        _ => {
            let codec = match output_bits.trim() {
                "16" => "pcm_s16le",
                "32" => "pcm_s32le",
                _ => "pcm_s24le",
            };
            args.extend(["-c:a".into(), codec.into(), "-c:v".into(), "copy".into()]);
        }
    }

    args.push(dest.display().to_string());

    let out = command(&ffmpeg)
        .args(&args)
        .output()
        .map_err(|e| DseeError::Ffmpeg(e.to_string()))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        // Retry without video map if cover stream mapping failed.
        if err.contains("Stream map") || err.contains("matches no streams") || err.contains("Video")
            || (matches!(ext.as_str(), "wav" | "wave")
                && err.contains("wav muxer does not support any stream of type video"))
        {
            return finalize_export_audio_only(source, pcm_wav, dest, output_rate, output_bits);
        }
        return Err(DseeError::Ffmpeg(if err.is_empty() {
            format!("ffmpeg export exit {}", out.status)
        } else {
            err
        }));
    }
    Ok(())
}

fn finalize_export_audio_only(
    source: &Path,
    pcm_wav: &Path,
    dest: &Path,
    output_rate: i32,
    output_bits: &str,
) -> Result<()> {
    let ffmpeg = ffmpeg_path()?;
    let ext = dest
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("wav")
        .to_ascii_lowercase();
    let mut args: Vec<String> = vec![
        "-y".into(),
        "-v".into(),
        "error".into(),
        "-i".into(),
        pcm_wav.display().to_string(),
        "-i".into(),
        source.display().to_string(),
        "-map".into(),
        "0:a:0".into(),
        "-map_metadata".into(),
        "1".into(),
        "-map_chapters".into(),
        "1".into(),
        "-vn".into(),
    ];
    match ext.as_str() {
        "wav" | "wave" => {
            let codec = match output_bits.trim() {
                "16" => "pcm_s16le",
                "32" => "pcm_s32le",
                _ => "pcm_s24le",
            };
            args.extend(["-c:a".into(), codec.into()]);
        }
        "flac" => {
            args.extend([
                "-c:a".into(),
                "flac".into(),
                "-sample_fmt".into(),
                flac_sample_fmt(output_bits).into(),
            ]);
            if output_bits.trim() == "24" {
                args.extend(["-bits_per_raw_sample".into(), "24".into()]);
            }
        }
        "aiff" | "aif" => {
            let codec = match output_bits.trim() {
                "16" => "pcm_s16be",
                "32" => "pcm_s32be",
                _ => "pcm_s24be",
            };
            args.extend(["-c:a".into(), codec.into()]);
        }
        "m4a" | "mp4" | "alac" => {
            args.extend([
                "-c:a".into(),
                "alac".into(),
                "-sample_fmt".into(),
                alac_sample_fmt(output_bits).into(),
            ]);
            if output_bits.trim() == "24" {
                args.extend(["-bits_per_raw_sample".into(), "24".into()]);
            }
        }
        "mp3" if output_rate <= 48_000 => {
            args.extend([
                "-c:a".into(),
                "libmp3lame".into(),
                "-b:a".into(),
                "320k".into(),
                "-write_id3v2".into(),
                "1".into(),
                "-id3v2_version".into(),
                "3".into(),
            ]);
        }
        _ => {
            let codec = match output_bits.trim() {
                "16" => "pcm_s16le",
                "32" => "pcm_s32le",
                _ => "pcm_s24le",
            };
            args.extend(["-c:a".into(), codec.into()]);
        }
    }
    args.push(dest.display().to_string());
    let out = command(&ffmpeg)
        .args(&args)
        .output()
        .map_err(|e| DseeError::Ffmpeg(e.to_string()))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(DseeError::Ffmpeg(if err.is_empty() {
            format!("ffmpeg export exit {}", out.status)
        } else {
            err
        }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn hi_res_mp3_becomes_wav() {
        assert_eq!(
            export_extension(Path::new(r"C:\a\song.mp3"), 176_400),
            "wav"
        );
        assert_eq!(export_extension(Path::new(r"C:\a\song.mp3"), 48_000), "mp3");
        assert_eq!(
            export_extension(Path::new(r"C:\a\song.flac"), 176_400),
            "flac"
        );
        assert_eq!(
            export_extension_for(Path::new(r"C:\a\song.mp3"), 176_400, Some("flac")),
            "flac"
        );
        assert_eq!(
            export_extension_for(Path::new(r"C:\a\song.flac"), 96_000, Some("alac")),
            "m4a"
        );
        assert_eq!(
            export_extension_for(Path::new(r"C:\a\song.flac"), 96_000, Some("pcm")),
            "wav"
        );
    }

    #[test]
    fn naming_same_dir_gets_dsee_suffix() {
        let input = PathBuf::from(r"C:\music\track.flac");
        let out = default_output_path(&input, Path::new(r"C:\music"), 88200);
        assert_eq!(out.file_name().unwrap(), "track_dsee.flac");
    }
}
