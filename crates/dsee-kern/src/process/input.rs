//! Direct integer WAV input for a deliberately small, unambiguous subset.
//! Keep ffprobe as the source of DSP metadata and codec identification.
use crate::error::Result;
use crate::media::{MediaInfo, S32leDecodeStream};
use std::{fs::File, io::Read, path::Path};

pub(super) enum Decoder {
    Pcm(PcmWav),
    Pipe(S32leDecodeStream),
}

impl Decoder {
    pub(super) fn open(path: &Path, info: &MediaInfo, resample: Option<i32>) -> Result<Self> {
        if resample.is_none()
            && path.to_str().is_some() // FFmpeg receives path.display().to_string().
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
        {
            if let Some(pcm) = PcmWav::open(path, info) {
                return Ok(Self::Pcm(pcm));
            }
        }
        S32leDecodeStream::spawn_ar(path, resample).map(Self::Pipe)
    }

    // Only the validated direct reader knows the exact frame count. Never
    // estimate an output length from timestamps or a compressed file size.
    pub(super) fn known_samples(&self) -> Option<usize> {
        match self {
            Self::Pcm(pcm) => Some(pcm.remaining),
            Self::Pipe(_) => None,
        }
    }

    pub(super) fn read_samples(&mut self, dst: &mut [i32]) -> Result<usize> {
        match self {
            Self::Pcm(pcm) => pcm.read_samples(dst),
            Self::Pipe(pipe) => pipe.read_samples(dst),
        }
    }

    pub(super) fn finish(self) -> Result<()> {
        match self {
            Self::Pcm(_) => Ok(()),
            Self::Pipe(pipe) => pipe.finish(),
        }
    }
}

pub(super) struct PcmWav {
    file: File,
    remaining: usize,
    width: usize,
    packed: Vec<u8>,
}

fn word(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}
fn dword(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

impl PcmWav {
    fn open(path: &Path, info: &MediaInfo) -> Option<Self> {
        if info.channels != 2 {
            return None;
        }
        let width = match (info.codec_name.as_str(), info.bits) {
            ("pcm_s16le", 16) => 2,
            ("pcm_s24le", 24) => 3,
            ("pcm_s32le", 32) => 4,
            _ => return None,
        };
        let mut file = File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        let mut head = [0; 20];
        file.read_exact(&mut head).ok()?;
        if &head[..4] != b"RIFF"
            || dword(&head[4..]) as u64 + 8 != len
            || &head[8..16] != b"WAVEfmt "
        {
            return None;
        }
        let size = dword(&head[16..]);
        if !matches!(size, 16 | 40) {
            return None;
        }
        let mut fmt = [0; 40];
        file.read_exact(&mut fmt[..size as usize]).ok()?;
        let rate = u32::try_from(info.rate).ok()?;
        let block = 2 * width;
        let bytes_sec = rate.checked_mul(block)?;
        if rate == 0
            || word(&fmt[2..]) != 2
            || dword(&fmt[4..]) != rate
            || dword(&fmt[8..]) != bytes_sec
            || word(&fmt[12..]) as u32 != block
            || word(&fmt[14..]) as i32 != info.bits
            || u32::try_from(info.bit_rate).ok()? != bytes_sec.checked_mul(8)?
        {
            return None;
        }
        // Reject reduced valid bit counts, non-FL/FR speaker masks and non-PCM subtypes.
        const PCM: [u8; 16] = [1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113];
        match (word(&fmt), size) {
            (1, 16) => (),
            (0xfffe, 40)
                if word(&fmt[16..]) == 22
                    && word(&fmt[18..]) as i32 == info.bits
                    && dword(&fmt[20..]) == 3
                    && fmt[24..] == PCM =>
            {
                ()
            }
            _ => return None,
        }
        let mut offset = 20 + u64::from(size);
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk).ok()?;
        // The common FFmpeg writer adds one INFO/ISFT software tag.
        // Do not scan blindly past ancillary chunks, edit lists or extra streams.
        if &chunk[..4] == b"LIST" {
            let n = dword(&chunk[4..]) as usize;
            if !(14..=256).contains(&n) || n % 2 != 0 {
                return None;
            }
            let mut tag = [0; 256];
            file.read_exact(&mut tag[..n]).ok()?;
            let field = dword(&tag[8..]) as u64;
            if &tag[..8] != b"INFOISFT" || 12 + field + field % 2 != n as u64 {
                return None;
            }
            offset += 8 + n as u64;
            file.read_exact(&mut chunk).ok()?;
        }
        let bytes = dword(&chunk[4..]);
        if &chunk[..4] != b"data"
            || bytes == 0
            || bytes % block != 0
            || offset + 8 + u64::from(bytes) != len
        {
            return None;
        }
        Some(Self {
            file,
            remaining: (bytes / width) as usize,
            width: width as usize,
            packed: Vec::new(),
        })
    }

    fn read_samples(&mut self, dst: &mut [i32]) -> Result<usize> {
        let n = self.remaining.min(dst.len() & !1);
        let dst = &mut dst[..n];
        if self.width == 4 {
            // SAFETY: exclusive initialized i32 slice, all bit patterns are valid.
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(dst.as_mut_ptr().cast(), std::mem::size_of_val(dst))
            };
            self.file.read_exact(bytes)?;
            #[cfg(target_endian = "big")]
            for v in dst {
                *v = i32::from_le(*v);
            }
        } else {
            self.packed.resize(n * self.width, 0);
            self.file.read_exact(&mut self.packed)?;
            // Exact left alignment into Q31. No sign-dependent scaling or f32 conversion.
            if self.width == 2 {
                for (q, b) in dst.iter_mut().zip(self.packed.chunks_exact(2)) {
                    *q = i32::from_le_bytes([0, 0, b[0], b[1]]);
                }
            } else {
                for (q, b) in dst.iter_mut().zip(self.packed.chunks_exact(3)) {
                    *q = i32::from_le_bytes([0, b[0], b[1], b[2]]);
                }
            }
        }
        self.remaining -= n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{media, wav::WavWriter};
    use std::fs;

    fn source(bits: i32, name: &str) -> (std::path::PathBuf, MediaInfo, Vec<i32>) {
        let path =
            std::env::temp_dir().join(format!("dsee-{name}-{}-{bits}.wav", std::process::id()));
        let mut q: Vec<_> = (0..65536i32).map(|i| i.wrapping_mul(0x10001)).collect();
        q.extend([i32::MAX, i32::MIN, -1, 1, -256, 255]);
        let mut w = WavWriter::create(&path, 48000, &bits.to_string()).unwrap();
        w.write_q31_samples(&q).unwrap();
        w.finish().unwrap();
        let info = MediaInfo {
            rate: 48000,
            bits,
            channels: 2,
            bit_rate: 96000 * bits,
            codec_name: format!("pcm_s{bits}le"),
            path_has_cbr: false,
            duration: 0.0,
        };
        for v in &mut q {
            *v &= -1 << (32 - bits);
        }
        (path, info, q)
    }

    fn direct(path: &Path, info: &MediaInfo) -> Vec<i32> {
        let mut s = Decoder::open(path, info, None).unwrap();
        assert!(matches!(s, Decoder::Pcm(_)));
        let mut result = Vec::new();
        let mut buf = [7; 519];
        loop {
            let n = s.read_samples(&mut buf).unwrap();
            assert_eq!(buf[518], 7);
            if n == 0 {
                break;
            }
            assert_eq!(n % 2, 0);
            result.extend_from_slice(&buf[..n]);
        }
        s.finish().unwrap();
        result
    }

    #[test]
    fn q31_all_word_widths_and_short_final_read() {
        for bits in [16, 24, 32] {
            let (path, info, expected) = source(bits, "q31");
            assert_eq!(direct(&path, &info), expected);
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn rejects_inconsistent_or_ambiguous_layouts() {
        let (path, mut info, _) = source(24, "reject");
        let bytes = fs::read(&path).unwrap();
        for pos in [0, 4, 8, 12, 16, 20, 22, 24, 28, 32, 34, 36, 40] {
            let mut bad = bytes.clone();
            bad[pos] ^= 1;
            fs::write(&path, bad).unwrap();
            assert!(PcmWav::open(&path, &info).is_none(), "byte {pos}");
        }
        fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
        assert!(PcmWav::open(&path, &info).is_none());
        fs::write(&path, bytes).unwrap();
        info.channels = 1;
        assert!(PcmWav::open(&path, &info).is_none());
        info.channels = 2;
        info.codec_name = "dts".into();
        assert!(PcmWav::open(&path, &info).is_none());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn extensible_requires_full_width_stereo_pcm() {
        let (path, info, expected) = source(24, "extensible");
        let mut bytes = fs::read(&path).unwrap();
        bytes[16..20].copy_from_slice(&40u32.to_le_bytes());
        bytes[20..22].copy_from_slice(&0xfffeu16.to_le_bytes());
        bytes.splice(
            36..36,
            [
                22, 0, 24, 0, 3, 0, 0, 0, // cbSize, valid bits, FL/FR
                1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113,
            ],
        );
        let riff_size = (bytes.len() - 8) as u32;
        bytes[4..8].copy_from_slice(&riff_size.to_le_bytes());
        fs::write(&path, &bytes).unwrap();
        assert_eq!(direct(&path, &info), expected);
        for (offset, value) in [(36, 20), (38, 20), (40, 0), (40, 12), (44, 3), (59, 0)] {
            let mut bad = bytes.clone();
            bad[offset] = value;
            fs::write(&path, bad).unwrap();
            assert!(PcmWav::open(&path, &info).is_none(), "byte {offset}");
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    #[ignore = "requires ffmpeg and ffprobe"]
    fn direct_wav_matches_external_decoder() {
        let tools = media::detect_media_tools_in_app_dir();
        for bits in [16, 24, 32] {
            let (path, _, expected) = source(bits, "external");
            let tagged = path.with_extension("tagged.wav");
            assert!(media::command(tools.ffmpeg.as_ref().unwrap())
                .args(["-v", "error", "-i"])
                .arg(&path)
                .args(["-c:a", "copy"])
                .arg(&tagged)
                .status()
                .unwrap()
                .success());
            for input in [&path, &tagged] {
                let info = media::probe(input).unwrap();
                let pcm = direct(input, &info);
                assert_eq!(pcm, expected);
                assert_eq!(pcm, media::decode_s32le_stereo(input).unwrap());
                let mut s = Decoder::open(input, &info, Some(44100)).unwrap();
                assert!(matches!(s, Decoder::Pipe(_)));
                while s.read_samples(&mut [0; 2048]).unwrap() != 0 {}
                s.finish().unwrap();
            }
            fs::remove_file(path).unwrap();
            fs::remove_file(tagged).unwrap();
        }
    }
}
