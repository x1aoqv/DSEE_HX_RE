//! Feed PCM WAV to a staged WAV or FLAC via the configured FFmpeg. Direct WAV
//! inputs have a known RIFF size; compressed inputs use EOF-delimited WAV.
use super::{temp_pcm_wav_path, temp_pcm_wav_path_suffix, Decoder, ProcessRequest, Session};
use crate::error::{DseeError, Result};
use crate::export::{finalize_pcm, flac_export_args, resample_wav_soxr};
use crate::media;
use crate::prepare::{file_output_bits, file_resample_rate};
use crate::wav::{self, WavWriter};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::{ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::thread::JoinHandle;

pub(super) struct WavPipe {
    pub(super) path: PathBuf,
    bits: u16,
    program: PathBuf,
    input: Option<ChildStdin>,
    worker: Option<JoinHandle<std::io::Result<Output>>>,
}

impl WavPipe {
    pub(super) fn album(item: &crate::BatchItem) -> Result<Self> {
        let path = temp_pcm_wav_path_suffix(&item.output, "album");
        let bits = wav::normalize_bits(&item.output_bits)?;
        let mut cmd = media::command(media::ffmpeg_path()?);
        cmd.args([
            "-nostdin",
            "-v",
            "error",
            "-n",
            "-f",
            &format!("s{bits}le"),
            "-ar",
            &item.output_rate.to_string(),
            "-ac",
            "2",
            "-i",
            "pipe:0",
            "-i",
        ])
        .arg(&item.input)
        .args([
            "-map",
            "0:a:0",
            "-map_metadata",
            "1",
            "-map_chapters",
            "1",
            "-vn",
            "-c:a",
            "copy",
            "-rf64",
            "auto",
        ])
        .arg(&path);
        Self::start(cmd, path, bits)
    }

    fn start(mut cmd: Command, path: PathBuf, bits: u16) -> Result<Self> {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take();
        // Drain stderr while the renderer writes, even on broken pipes.
        let worker = Some(std::thread::spawn(move || child.wait_with_output()));
        Ok(Self {
            path,
            program: cmd.get_program().into(),
            bits,
            input,
            worker,
        })
    }

    pub(super) fn close(&mut self) -> Result<()> {
        drop(self.input.take());
        if let Some(worker) = self.worker.take() {
            let output = worker
                .join()
                .map_err(|_| DseeError::Msg("audio muxer worker failed".into()))??;
            if !output.status.success() {
                return Err(DseeError::Ffmpeg(format!(
                    "audio export {}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                )));
            }
        }
        Ok(())
    }

    pub(super) fn write(&mut self, block: &[i32], scratch: &mut Vec<u8>) -> Result<()> {
        wav::pack_q31_block(scratch, self.bits, block);
        if let Err(e) = self.input.as_mut().unwrap().write_all(scratch) {
            self.close()?;
            return Err(e.into());
        }
        Ok(())
    }
}

impl Drop for WavPipe {
    fn drop(&mut self) {
        let _ = self.close();
        if !self.path.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

// Album mode has a different tail policy, video mapping and RF64 setting.
// Never treat an estimated duration as a sample count.
impl WavPipe {
    fn single(req: &ProcessRequest<'_>, rate: i32, bits: u16, bytes: Option<u32>) -> Result<Self> {
        let mut path = temp_pcm_wav_path_suffix(req.output, "mux");
        let mut cmd = media::command(media::ffmpeg_path()?);
        cmd.args(["-nostdin", "-n", "-v", "error"]);
        if bytes.is_none() {
            // Keep the WAV demuxer and fmt chunk even for compressed sources.
            // This pipe has no footer, so EOF is exactly the end of PCM.
            cmd.args(["-f", "wav", "-ignore_length", "1"]);
        }
        cmd.args(["-i", "pipe:0", "-i"])
            .arg(req.input)
            .args([
                "-map",
                "0:a:0",
                "-map",
                "1:v?",
                "-map_metadata",
                "1",
                "-map_chapters",
                "1",
            ]);
        if is_flac(req) {
            path.set_extension("flac");
            cmd.args(flac_export_args(req.output_bits));
        } else {
            cmd.args(["-c:a", "copy", "-c:v", "copy"]);
        }
        cmd.arg(&path);
        let mut pipe = Self::start(cmd, path, bits)?;
        let mut header = Vec::with_capacity(44);
        wav::write_header(&mut header, rate as u32, bits, bytes.unwrap_or(0))?;
        pipe.input.as_mut().unwrap().write_all(&header)?;
        Ok(pipe)
    }
}

fn is_flac(req: &ProcessRequest<'_>) -> bool {
    req.output.extension().is_some_and(|e| e.eq_ignore_ascii_case("flac"))
}

// The first FLAC metadata block is the 34-byte STREAMINFO. Only accept a
// finalized stereo stream with the exact frame count, never an estimate.
fn check_flac(path: &std::path::Path, bytes: u32, rate: i32, bits: u16) -> Result<()> {
    let mut f = fs::File::open(path)?;
    let mut header = [0u8; 42];
    f.read_exact(&mut header)?;
    let format = u64::from_be_bytes(header[18..26].try_into().unwrap());
    let stride = 2 * u32::from(bits / 8);
    // A 32-bit WAV is still sent as s32, without forcing a new FLAC
    // precision. Some FFmpeg builds encode it as 24 bits, exactly as in
    // finalize_pcm. Count submitted frames using the *input* stride.
    let depth = ((format >> 36) & 31) + 1;
    let valid_depth = depth == u64::from(bits) || (bits == 32 && depth == 24);
    if &header[..4] != b"fLaC" || header[4] & 0x7f != 0 || header[5..8] != [0, 0, 34]
        || format >> 44 != rate as u64 || (format >> 41) & 7 != 1
        || !valid_depth
        || bytes == 0 || bytes % stride != 0
        || format & ((1 << 36) - 1) != u64::from(bytes / stride)
    {
        return Err(DseeError::Msg("unexpected FLAC stream info".into()));
    }
    // Skip the comment/padding blocks. Even a patched STREAMINFO alone
    // does not prove the muxer wrote an audio frame.
    let mut last = header[4] & 0x80 != 0;
    while !last {
        let mut block = [0u8; 4];
        f.read_exact(&mut block)?;
        last = block[0] & 0x80 != 0;
        block[0] = 0;
        f.seek(SeekFrom::Current(i64::from(u32::from_be_bytes(block))))?;
    }
    let mut sync = [0u8; 2];
    f.read_exact(&mut sync)?;
    if sync[0] != 0xff || sync[1] & 0xfe != 0xf8 {
        return Err(DseeError::Msg("missing FLAC audio frame".into()));
    }
    Ok(())
}

fn payload(samples: usize, n_in: usize, n_out: usize, bits: u16) -> Option<u32> {
    let hops = samples.checked_div(n_in)?;
    let bytes = hops
        .checked_mul(n_out)?
        .checked_mul(usize::from(bits / 8))?;
    // Leave room for the muxer's extensible fmt and INFO chunks.
    (1..=u32::MAX as usize - 4096)
        .contains(&bytes)
        .then_some(bytes as u32)
}

// Check the data chunk, not just total file size: a long INFO tag can hide
// a short write. Skip chunks by their declared sizes, never scan PCM for IDs.
fn check_data_size(path: &std::path::Path, expected: u32) -> Result<()> {
    let mut f = fs::File::open(path)?;
    let len = f.metadata()?.len();
    let mut riff = [0; 12];
    f.read_exact(&mut riff)?;
    let mut pos = 12;
    if &riff[..4] == b"RIFF"
        && &riff[8..] == b"WAVE"
        && u64::from(u32::from_le_bytes(riff[4..8].try_into().unwrap())) + 8 == len
    {
        while pos + 8 <= len {
            let mut chunk = [0; 8];
            f.read_exact(&mut chunk)?;
            let size = u32::from_le_bytes(chunk[4..].try_into().unwrap());
            pos += 8 + u64::from(size) + u64::from(size & 1);
            if &chunk[..4] == b"data" {
                if size == expected && pos <= len {
                    return Ok(());
                }
                break;
            }
            if pos > len {
                break;
            }
            f.seek(SeekFrom::Start(pos))?;
        }
    }
    Err(DseeError::Msg("unexpected WAV data length".into()))
}

// A small, bounded FIFO lets DSP run during FFmpeg startup. Only the writer
// touches the pipe. Returning a buffer can never block: both channels have
// capacity for the entire pool. Join on every exit, including read errors.
struct Streaming {
    send: Option<SyncSender<Vec<u8>>>,
    free: Receiver<Vec<u8>>,
    bits: u16,
    worker: Option<JoinHandle<Result<WavPipe>>>,
    submitted: u32,
}

impl Streaming {
    fn open(
        req: &ProcessRequest<'_>,
        decode: &Decoder,
        s: &Session,
        bits: u16,
        single_compressed_audio: bool,
    ) -> Result<Option<Self>> {
        let bytes = match decode.known_samples() {
            Some(n) => match payload(n, s.n_in, s.n_out, bits) {
                Some(size) => Some(size),
                None => return Ok(None),
            },
            // Cover mapping can require a second pass. Retain the seekable
            // intermediate unless the probe ruled out all extra streams.
            None if single_compressed_audio && req.input.to_str().is_some() => None,
            None => return Ok(None),
        };
        let wav = req.output.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav"));
        // The direct WAV reader rejects extra streams and trailing chunks.
        let flac = is_flac(req) && (bytes.is_some() || single_compressed_audio);
        if !(wav || flac)
            || ![0, s.cfg.dst].contains(&file_resample_rate())
            || ![0, i32::from(bits)].contains(&file_output_bits())
            || req.output.to_str().is_none()
            || req.output.is_symlink()
            || req.output.is_dir()
            || req.output == req.input
            || (req.output.exists()
                && fs::canonicalize(req.input)? == fs::canonicalize(req.output)?)
        {
            return Ok(None);
        }
        let mut pipe = WavPipe::single(req, s.cfg.dst, bits, bytes)?;
        let block = s.hop_chunk * s.n_out * usize::from(bits / 8);
        let capacity = (8 * 1024 * 1024 / block)
            .clamp(2, 64)
            .min(bytes.map_or(usize::MAX, |n| (n as usize).div_ceil(block)));
        let (recycle, free) = sync_channel(capacity);
        let (send, ready) = sync_channel::<Vec<u8>>(capacity);
        for _ in 0..capacity {
            recycle.send(Vec::new()).unwrap();
        }
        let worker = std::thread::Builder::new().spawn(move || {
            let mut written = 0u64;
            // Only startup needs the deeper queue. Retire the first C-2
            // buffers as they drain; two remain for steady-state ping-pong.
            let retire = capacity.saturating_sub(2);
            for (index, packed) in ready.into_iter().enumerate() {
                if let Err(e) = pipe.input.as_mut().unwrap().write_all(&packed) {
                    pipe.close()?;
                    return Err(e.into());
                }
                written += packed.len() as u64;
                if index >= retire {
                    let _ = recycle.send(packed);
                }
            }
            pipe.close()?;
            if bytes.is_some_and(|n| written != u64::from(n)) {
                return Err(DseeError::Msg("unexpected WAV length".into()));
            }
            Ok(pipe)
        })?;
        Ok(Some(Self {
            send: Some(send),
            free,
            bits,
            worker: Some(worker),
            submitted: 0,
        }))
    }

    fn write(&mut self, samples: &[i32]) -> Result<()> {
        let bits = self.bits;
        self.submit(|packed| wav::pack_q31_block(packed, bits, samples))
    }

    fn submit(&mut self, fill: impl FnOnce(&mut Vec<u8>)) -> Result<()> {
        if let Ok(mut packed) = self.free.recv() {
            fill(&mut packed);
            let next = wav::next_data_len(self.submitted, packed.len())?;
            if self.send.as_ref().unwrap().send(packed).is_ok() {
                self.submitted = next;
                return Ok(());
            }
        }
        self.join()?;
        Err(DseeError::Msg("WAV writer stopped".into()))
    }

    fn join(&mut self) -> Result<WavPipe> {
        drop(self.send.take());
        self.worker
            .take()
            .unwrap()
            .join()
            .map_err(|_| DseeError::Msg("WAV writer failed".into()))?
    }

    fn commit_flac(mut self, req: &ProcessRequest<'_>, rate: i32) -> Result<()> {
        let mut pipe = self.join()?;
        if pipe.program != media::ffmpeg_path()? {
            return Err(DseeError::Msg("encoder changed during export".into()));
        }
        check_flac(&pipe.path, self.submitted, rate, self.bits)?;
        fs::rename(&pipe.path, req.output)?;
        pipe.path.clear();
        Ok(())
    }

    fn staged(mut self) -> Result<TempWav> {
        let mut pipe = self.join()?;
        check_data_size(&pipe.path, self.submitted)?;
        Ok(TempWav(std::mem::take(&mut pipe.path)))
    }
}

impl Drop for Streaming {
    fn drop(&mut self) {
        if self.worker.is_some() {
            let _ = self.join();
        }
    }
}

// In the fallback path drop the file handle before
// removing its path, even if decoding, processing or writing failed.
struct TempWav(PathBuf);
impl Drop for TempWav {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

enum Sink {
    Stream(Streaming),
    File(WavWriter, TempWav, Option<Streaming>),
}

pub(super) struct FileOutput(Sink);

impl FileOutput {
    pub(super) fn open(
        req: &ProcessRequest<'_>,
        decode: &Decoder,
        s: &Session,
        bits: u16,
        single_compressed_audio: bool,
    ) -> Result<Self> {
        if let Some(parent) = req.output.parent() {
            fs::create_dir_all(parent)?;
        }
        let stream = || Streaming::open(req, decode, s, bits, single_compressed_audio);
        let encoder = if is_flac(req) {
            // Speculative only. Keep the original WAV for a changed export
            // setting or an encoder that cannot consume a non-seekable input.
            stream().unwrap_or(None)
        } else {
            if let Some(pipe) = stream()? {
                return Ok(Self(Sink::Stream(pipe)));
            }
            None
        };
        let tmp = TempWav(temp_pcm_wav_path(req.output));
        let wav = WavWriter::create(&tmp.0, s.cfg.dst as u32, req.output_bits)?;
        Ok(Self(Sink::File(wav, tmp, encoder)))
    }

    pub(super) fn write(&mut self, samples: &[i32]) -> Result<()> {
        match &mut self.0 {
            Sink::Stream(pipe) => pipe.write(samples),
            Sink::File(wav, _, encoder) => {
                wav.write_q31_samples(samples)?;
                if let Some(pipe) = encoder {
                    if pipe.submit(|buf| wav.swap_last_block(buf)).is_err() {
                        *encoder = None;
                    }
                }
                Ok(())
            }
        }
    }

    pub(super) fn finish(
        self,
        req: &ProcessRequest<'_>,
        dsp_rate: i32,
        pcm_bits: u16,
    ) -> Result<i32> {
        let (tmp, already_muxed, encoder) = match self.0 {
            Sink::Stream(pipe) => (pipe.staged()?, true, None),
            Sink::File(wav, tmp, encoder) => {
                wav.finish()?;
                (tmp, false, encoder)
            }
        };
        // Recheck advanced options at the original decision point. If the
        // caller changed them mid-render, the staged PCM is still lossless.
        let want = file_resample_rate();
        let export_rate = if want > 0 { want } else { dsp_rate };
        let export_bits = match file_output_bits() {
            b @ (16 | 24 | 32) => b.to_string(),
            _ => req.output_bits.to_string(),
        };
        if export_rate == dsp_rate && export_bits.trim().parse().ok() == Some(pcm_bits) {
            if already_muxed {
                fs::rename(&tmp.0, req.output)?;
                return Ok(dsp_rate);
            }
            if let Some(stream) = encoder {
                // Failure drops the staged FLAC and retries from the WAV.
                if stream.commit_flac(req, dsp_rate).is_ok() {
                    return Ok(dsp_rate);
                }
            }
        } else {
            drop(encoder);
        }
        let pcm = if export_rate != dsp_rate {
            let rs = TempWav(temp_pcm_wav_path_suffix(req.output, "rs"));
            resample_wav_soxr(&tmp.0, &rs.0, export_rate)?;
            drop(tmp);
            rs
        } else {
            tmp
        };
        finalize_pcm(
            req.input,
            &pcm.0,
            req.output,
            export_rate,
            &export_bits,
            (export_rate == dsp_rate).then_some(pcm_bits),
        )?;
        Ok(export_rate)
    }
}

#[cfg(test)]
mod tests {
    use super::super::open_session;
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_dir(name: &str) -> PathBuf {
        let tools = media::detect_media_tools_in_app_dir();
        assert!(tools.ffmpeg_ok && tools.ffprobe_ok);
        let dir = std::env::temp_dir().join(format!(
            "dsee-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn streaming_and_file_share_the_riff_limit() {
        let limit = u32::MAX - 36;
        assert_eq!(wav::next_data_len(limit - 1, 1).unwrap(), limit);
        assert!(wav::next_data_len(limit, 1).is_err());
        assert!(wav::next_data_len(limit, 64).is_err());
        assert!(wav::next_data_len(0, usize::MAX).is_err());
    }

    #[test]
    fn size_counts_complete_hops_only() {
        for bits in [16, 24, 32] {
            for up in [1, 2, 4] {
                for n in [0, 2, 254, 256, 258, 512, 65534, 65536, 65538] {
                    let want = (n / 256) * 256 * up * usize::from(bits / 8);
                    assert_eq!(
                        payload(n, 256, 256 * up, bits),
                        (want != 0).then_some(want as u32)
                    );
                }
            }
        }
        assert_eq!(payload(usize::MAX, 256, 1024, 32), None);
        assert_eq!(payload(1 << 30, 256, 256, 32), None);
        assert_eq!(payload(256, 0, 512, 24), None);
    }

    #[test]
    #[ignore = "requires ffmpeg and ffprobe"]
    fn compressed_eof_matches_seekable_mux_despite_wrong_duration() {
        let dir = test_dir("eof");
        let input = dir.join("tagged.flac");
        let dest = dir.join("stream.wav");
        let reference = dir.join("original.wav");
        let pcm = dir.join("source.wav");
        let mut w = WavWriter::create(&pcm, 48000, "24").unwrap();
        // 256 complete hops and a 127-frame tail.
        let words: Vec<_> = (0..2 * (32768 + 127))
            .map(|i: i32| i.wrapping_mul(0x789abcdf))
            .collect();
        w.write_q31_samples(&words).unwrap();
        w.finish().unwrap();
        let status = media::command(media::ffmpeg_path().unwrap())
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(&pcm)
            .args(["-metadata", "title=stream-test", "-c:a", "flac"])
            .arg(&input)
            .status()
            .unwrap();
        assert!(status.success());
        let file = media::probe_file(&input).unwrap();
        assert!(file.single_compressed_audio);
        for (rate, depth) in [(48000, "16"), (96000, "24"), (192000, "32")] {
            let render = |output: &std::path::Path, allow_pipe| {
                let mut probe = file.clone();
                probe.info.duration = if allow_pipe { 0.001 } else { 999.0 };
                probe.single_compressed_audio = allow_pipe;
                let req = ProcessRequest {
                    input: &input,
                    output,
                    output_rate: rate,
                    output_bits: depth,
                    enable: true,
                };
                let session = open_session(&probe.info, rate, depth, true).unwrap();
                let report = super::super::process_with_session(
                    &req,
                    probe,
                    session,
                    0.0,
                    0.0,
                    None::<fn(usize, usize)>,
                )
                .unwrap();
                assert_eq!(report.hops, 256);
                report.samples_out as u32 * (depth.parse::<u32>().unwrap() / 8)
            };
            let bytes = render(&reference, false);
            assert_eq!(render(&dest, true), bytes);
            let result = fs::read(&dest).unwrap();
            assert!(result.windows(11).any(|w| w == b"stream-test"));
            assert!(result == fs::read(&reference).unwrap());
            check_data_size(&dest, bytes).unwrap();
            assert!(check_data_size(&dest, bytes + 2).is_err());
            let mut truncated = result;
            truncated.pop();
            fs::write(&dest, truncated).unwrap();
            assert!(check_data_size(&dest, bytes).is_err());
        }
        for file in [input, pcm, dest, reference] {
            fs::remove_file(file).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    #[ignore = "requires ffmpeg and ffprobe"]
    fn piped_flac_matches_seekable_and_retries_invalid_stage() {
        let dir = test_dir("flac");
        let input = dir.join("source.wav");
        let pcm = dir.join("pcm.wav");
        let dest = dir.join("result.FLAC");
        let reference = dir.join("seekable.flac");
        let mut w = WavWriter::create(&input, 48000, "24").unwrap();
        w.write_q31_samples(&vec![0; 65538]).unwrap();
        w.finish().unwrap();
        let info = media::probe(&input).unwrap();
        let decoder = Decoder::open(&input, &info, None).unwrap();
        for (rate, bits) in [(48000, 16u16), (96000, 24), (192000, 32)] {
            let depth = bits.to_string();
            let mut session = open_session(&info, rate, &depth, true).unwrap();
            session.hop_chunk = 2;
            let req = ProcessRequest {
                input: &input,
                output: &dest,
                output_rate: rate,
                output_bits: &depth,
                enable: true,
            };
            let n = decoder.known_samples().unwrap() / session.n_in * session.n_out;
            let words: Vec<i32> = (0..n)
                .map(|i| (i as i32).wrapping_mul(0x789abcdf))
                .collect();
            let mut old = WavWriter::create(&pcm, rate as u32, &depth).unwrap();
            old.write_q31_samples(&words).unwrap();
            old.finish().unwrap();
            finalize_pcm(&input, &pcm, &reference, rate, &depth, Some(bits)).unwrap();
            let expected = fs::read(&reference).unwrap();
            let open = || FileOutput::open(&req, &decoder, &session, bits, false).unwrap();
            for invalidate in [false, true] {
                let mut output = open();
                for block in words.chunks(session.hop_chunk * session.n_out) {
                    output.write(block).unwrap();
                }
                let Sink::File(_, _, Some(stream)) = &mut output.0 else {
                    panic!("FLAC encoder did not stay active");
                };
                if invalidate {
                    // Simulate a rejected length. The fallback must still have
                    // every block, even after recycling its scratch buffer.
                    stream.submitted -= u32::from(bits / 4);
                    fs::write(&dest, b"previous").unwrap();
                    output.finish(&req, rate, bits).unwrap();
                } else {
                    // Require a successful pipe, not a silent seekable retry.
                    let Sink::File(_, _, Some(stream)) = output.0 else { unreachable!() };
                    stream.commit_flac(&req, rate).unwrap();
                }
                assert!(fs::read(&dest).unwrap() == expected);
            }
            let bytes = n as u32 * u32::from(bits / 8);
            check_flac(&dest, bytes, rate, bits).unwrap();
            assert!(check_flac(&dest, bytes, rate / 2, bits).is_err());
            assert!(check_flac(&dest, bytes - u32::from(bits / 4), rate, bits).is_err());
            fs::write(&dest, &expected[..42]).unwrap();
            assert!(check_flac(&dest, bytes, rate, bits).is_err());
            drop(open());
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 4);
        }
        decoder.finish().unwrap();
        for file in [input, pcm, dest, reference] {
            fs::remove_file(file).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    #[ignore = "requires ffmpeg and ffprobe with mjpeg and flac"]
    fn wav_cover_retry_matches_audio_copy_and_keeps_tags() {
        let dir = test_dir("art");
        let src = dir.join("art.flac");
        let pcm = dir.join("pcm.wav");
        let dest = dir.join("output.wav");
        let reference = dir.join("audio-only.wav");
        let ffmpeg = media::ffmpeg_path().unwrap();
        let status = media::command(&ffmpeg)
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:d=0.1",
                "-f",
                "lavfi",
                "-i",
                "color=s=32x32:d=0.04",
                "-map",
                "0:a",
                "-map",
                "1:v",
                "-metadata",
                "title=tag-1",
                "-c:a",
                "flac",
                "-c:v",
                "mjpeg",
                "-disposition:v",
                "attached_pic",
            ])
            .arg(&src)
            .status()
            .unwrap();
        assert!(status.success());
        assert!(!media::probe_file(&src).unwrap().single_compressed_audio);
        let words: Vec<_> = (0..4096).map(|i: i32| i.wrapping_mul(0x789abcdf)).collect();
        for bits in [16, 24, 32] {
            let depth = bits.to_string();
            let mut w = WavWriter::create(&pcm, 96000, &depth).unwrap();
            w.write_q31_samples(&words).unwrap();
            w.finish().unwrap();
            finalize_pcm(&src, &pcm, &dest, 96000, &depth, Some(bits)).unwrap();
            let status = media::command(&ffmpeg)
                .args(["-nostdin", "-v", "error", "-y", "-i"])
                .arg(&pcm)
                .arg("-i")
                .arg(&src)
                .args([
                    "-map",
                    "0:a:0",
                    "-map_metadata",
                    "1",
                    "-map_chapters",
                    "1",
                    "-vn",
                    "-c:a",
                    "copy",
                ])
                .arg(&reference)
                .status()
                .unwrap();
            assert!(status.success());
            let result = fs::read(&dest).unwrap();
            assert!(result.windows(5).any(|w| w == b"tag-1"));
            assert!(result == fs::read(&reference).unwrap());
        }
        for file in [src, pcm, dest, reference] {
            fs::remove_file(file).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    #[ignore = "requires ffmpeg and ffprobe"]
    fn streamed_mux_matches_seekable_remux_and_rejects_short_writes() {
        let dir = test_dir("mux");
        let input = dir.join("source.wav");
        let tmp = dir.join("pcm.wav");
        let dest = dir.join("stream.wav");
        let reference = dir.join("original.wav");
        let mut w = WavWriter::create(&input, 48000, "24").unwrap();
        w.write_q31_samples(&vec![0; 65538]).unwrap();
        w.finish().unwrap();
        let info = media::probe(&input).unwrap();
        let decoder = Decoder::open(&input, &info, None).unwrap();
        for (rate, bits) in [(48000, 16u16), (96000, 24), (192000, 32)] {
            let depth = bits.to_string();
            let mut session = open_session(&info, rate, &depth, true).unwrap();
            // Make the FIFO recycle buffers even on this small fixture.
            session.hop_chunk = 2;
            let req = ProcessRequest {
                input: &input,
                output: &dest,
                output_rate: rate,
                output_bits: &depth,
                enable: true,
            };
            let open = || {
                Streaming::open(&req, &decoder, &session, bits, false)
                    .unwrap()
                    .unwrap()
            };
            let mut stream = open();
            let mut old = WavWriter::create(&tmp, rate as u32, &depth).unwrap();
            let n = decoder.known_samples().unwrap() / session.n_in * session.n_out;
            let words: Vec<i32> = (0..n)
                .map(|i| (i as i32).wrapping_mul(0x789abcdf))
                .collect();
            for block in words.chunks(session.hop_chunk * session.n_out) {
                stream.write(block).unwrap();
                old.write_q31_samples(block).unwrap();
            }
            FileOutput(Sink::Stream(stream))
                .finish(&req, rate, bits)
                .unwrap();
            old.finish().unwrap();
            finalize_pcm(&input, &tmp, &reference, rate, &depth, Some(bits)).unwrap();
            let expected = fs::read(&reference).unwrap();
            assert!(fs::read(&dest).unwrap() == expected);
            let mut short = open();
            short.write(&words[..session.n_out]).unwrap();
            assert!(FileOutput(Sink::Stream(short))
                .finish(&req, rate, bits)
                .is_err());
            assert!(fs::read(&dest).unwrap() == expected);
            // A cancelled producer must also reap the child and clean the stage.
            drop(open());
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 4);
        }
        decoder.finish().unwrap();
        for file in [input, tmp, dest, reference] {
            fs::remove_file(file).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }
}
