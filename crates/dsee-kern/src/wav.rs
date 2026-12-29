use crate::error::{DseeError, Result};
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

pub fn normalize_bits(bits: &str) -> Result<u16> {
    match bits.trim() {
        "16" => Ok(16),
        "24" => Ok(24),
        "32" => Ok(32),
        other => Err(DseeError::Bits(other.to_string())),
    }
}

/// Pack float PCM the way Music Center `OmgDseeHxFilter` does in `sub_61BE25AB`:
/// cast to Q31 (trunc toward zero), then take the high 16/24/32 bits — not
/// `round(x * (2^n-1))`, which was off by 1 LSB on ~25% of 24-bit samples.
#[inline]
pub(super) fn to_q31(x: f32) -> i32 {
    let x = x.clamp(-1.0, 1.0) as f64;
    if x >= 1.0 {
        return i32::MAX;
    }
    if x < -1.0 {
        return i32::MIN;
    }
    (x * 2147483648.0) as i32
}

// Dispatch once per block. MC writes only the high bytes of each Q31 word,
// in little-endian order. Do not round when reducing the bit depth.
fn pack<const N: usize, T: Copy>(out: &mut [u8], samples: &[T], q31: impl Fn(T) -> i32) {
    debug_assert_eq!(out.len(), samples.len() * N);
    for (dst, &sample) in out.chunks_exact_mut(N).zip(samples) {
        dst.copy_from_slice(&q31(sample).to_le_bytes()[4 - N..]);
    }
}

fn pack_block<T: Copy>(out: &mut Vec<u8>, bps: u16, samples: &[T], q31: impl Fn(T) -> i32) {
    out.resize(samples.len() * bytes_per_sample(bps), 0);
    match bps {
        16 => pack::<2, _>(out, samples, q31),
        24 => pack::<3, _>(out, samples, q31),
        32 => pack::<4, _>(out, samples, q31),
        _ => unreachable!(),
    }
}

pub(super) fn pack_q31_block(out: &mut Vec<u8>, bps: u16, samples: &[i32]) {
    #[cfg(target_arch = "x86_64")]
    if bps == 24 && samples.len() >= 16 && std::is_x86_feature_detected!("ssse3") {
        out.resize(3 * samples.len(), 0);
        // SAFETY: checked SSSE3 above. The slices are disjoint and sized 3:1.
        unsafe { pack24_ssse3(out, samples) };
        return;
    }
    pack_block(out, bps, samples, |q| q);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn pack24_ssse3(out: &mut [u8], samples: &[i32]) {
    use std::arch::x86_64::*;
    // Four Q31 words -> 12 high bytes + 4 zero bytes. Concatenate four
    // such groups into exactly three stores, without writing past the end.
    let mask = _mm_setr_epi8(1, 2, 3, 5, 6, 7, 9, 10, 11, 13, 14, 15, -1, -1, -1, -1);
    let mut src = samples.chunks_exact(16);
    let mut dst = out.chunks_exact_mut(48);
    for (x, y) in src.by_ref().zip(dst.by_ref()) {
        let p = x.as_ptr().cast::<__m128i>();
        let q = y.as_mut_ptr().cast::<__m128i>();
        // SAFETY: each chunk has 64 readable / 48 writable bytes, and
        // all loads and stores accept unaligned pointers.
        unsafe {
            let a = _mm_shuffle_epi8(_mm_loadu_si128(p), mask);
            let b = _mm_shuffle_epi8(_mm_loadu_si128(p.add(1)), mask);
            let c = _mm_shuffle_epi8(_mm_loadu_si128(p.add(2)), mask);
            let d = _mm_shuffle_epi8(_mm_loadu_si128(p.add(3)), mask);
            _mm_storeu_si128(q, _mm_or_si128(a, _mm_slli_si128::<12>(b)));
            _mm_storeu_si128(
                q.add(1),
                _mm_or_si128(_mm_srli_si128::<4>(b), _mm_slli_si128::<8>(c)),
            );
            _mm_storeu_si128(
                q.add(2),
                _mm_or_si128(_mm_srli_si128::<8>(c), _mm_slli_si128::<4>(d)),
            );
        }
    }
    pack::<3, _>(dst.into_remainder(), src.remainder(), |q| q);
}

fn bytes_per_sample(bps: u16) -> usize {
    match bps {
        16 => 2,
        24 => 3,
        32 => 4,
        _ => unreachable!(),
    }
}

pub(super) fn write_header(w: &mut impl Write, rate: u32, bps: u16, data_len: u32) -> Result<()> {
    let nch = 2u16;
    let block = nch as u32 * bytes_per_sample(bps) as u32;
    w.write_all(b"RIFF")?;
    w.write_all(&(36 + data_len).to_le_bytes())?;
    w.write_all(b"WAVE")?;
    w.write_all(b"fmt ")?;
    w.write_all(&16u32.to_le_bytes())?;
    w.write_all(&1u16.to_le_bytes())?;
    w.write_all(&nch.to_le_bytes())?;
    w.write_all(&rate.to_le_bytes())?;
    w.write_all(&(rate * block).to_le_bytes())?;
    w.write_all(&(block as u16).to_le_bytes())?;
    w.write_all(&bps.to_le_bytes())?;
    w.write_all(b"data")?;
    w.write_all(&data_len.to_le_bytes())?;
    Ok(())
}

// The pipe and the intermediate WAV must reject the same RIFF overflow.
pub(super) fn next_data_len(current: u32, need: usize) -> Result<u32> {
    u32::try_from(need)
        .ok()
        .and_then(|n| current.checked_add(n))
        .filter(|&n| n <= u32::MAX - 36)
        .ok_or_else(|| DseeError::Msg("WAV data too large".into()))
}

/// Streaming WAV writer: header with placeholder size, patch on finish.
pub struct WavWriter {
    file: BufWriter<File>,
    bps: u16,
    data_len: u32,
    scratch: Vec<u8>,
}

impl WavWriter {
    pub fn create(path: &Path, rate: u32, bits: &str) -> Result<Self> {
        let bps = normalize_bits(bits)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = BufWriter::with_capacity(256 * 1024, File::create(path)?);
        write_header(&mut file, rate, bps, 0)?;
        Ok(Self {
            file,
            bps,
            data_len: 0,
            scratch: Vec::with_capacity(64 * 1024),
        })
    }

    /// Append interleaved float samples (same quantization as `write_wav`).
    pub fn write_samples(&mut self, samples: &[f32]) -> Result<()> {
        self.write_block(samples, |out, bps, x| pack_block(out, bps, x, to_q31))
    }

    /// File DSP path: preserve the full Q31 word without a float round-trip.
    pub fn write_q31_samples(&mut self, samples: &[i32]) -> Result<()> {
        self.write_block(samples, pack_q31_block)
    }

    // After write_all the scratch allocation is free to travel to the
    // encoder. Swap in its recycled buffer rather than repacking or copying.
    pub(super) fn swap_last_block(&mut self, recycled: &mut Vec<u8>) {
        std::mem::swap(&mut self.scratch, recycled);
    }

    fn write_block<T>(
        &mut self,
        samples: &[T],
        encode: impl FnOnce(&mut Vec<u8>, u16, &[T]),
    ) -> Result<()> {
        let need = samples.len() * bytes_per_sample(self.bps);
        let next = next_data_len(self.data_len, need)?;
        encode(&mut self.scratch, self.bps, samples);
        self.file.write_all(&self.scratch)?;
        self.data_len = next;
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        self.file.flush()?;
        let mut f = self
            .file
            .into_inner()
            .map_err(|e| DseeError::Io(e.into_error()))?;
        f.seek(SeekFrom::Start(4))?;
        f.write_all(&(36 + self.data_len).to_le_bytes())?;
        f.seek(SeekFrom::Start(40))?;
        f.write_all(&self.data_len.to_le_bytes())?;
        Ok(())
    }
}

/// `samples`: interleaved stereo, float in [-1, 1]
pub fn write_wav(path: &Path, rate: u32, samples: &[f32], bits: &str) -> Result<()> {
    let mut w = WavWriter::create(path, rate, bits)?;
    w.write_samples(samples)?;
    w.finish()
}

#[test]
fn q31_packing_matches_high_bytes_for_all_tails() {
    let mut pcm = [0i32; 136];
    for (i, v) in pcm.iter_mut().enumerate() {
        *v = (i as i32).wrapping_mul(0x7157_dbee);
    }
    pcm[8..16].copy_from_slice(&[i32::MIN, i32::MAX, -1, 1, -256, 255, 256, -257]);
    let mut packed = Vec::new();
    for bps in [16, 24, 32] {
        for start in 0..4 {
            for n in (0..=129).rev() {
                let x = &pcm[start..start + n];
                pack_q31_block(&mut packed, bps, x);
                let size = bytes_per_sample(bps);
                assert_eq!(packed.len(), size * n);
                for (bytes, q) in packed.chunks_exact(size).zip(x) {
                    assert_eq!(bytes, &q.to_le_bytes()[4 - size..]);
                }
            }
        }
    }
}

#[test]
#[ignore = "requires Music Center captures"]
fn mc_q31_to_24bit_wire() {
    let dir = std::path::PathBuf::from(std::env::var_os("DSEE_MC_FIXTURES").unwrap())
        .join("test/mc_f80_cap");
    let input = std::fs::read(dir.join("pack_in.i32")).unwrap();
    let wire = std::fs::read(dir.join("final_wire.bin")).unwrap();
    assert!(!wire.is_empty());
    assert_eq!(input.len() % 4, 0);
    assert_eq!(wire.len(), input.len() / 4 * 3);
    let pcm: Vec<_> = input
        .chunks_exact(4)
        .map(|q| i32::from_le_bytes(q.try_into().unwrap()))
        .collect();
    let mut packed = Vec::new();
    pack_q31_block(&mut packed, 24, &pcm);
    for (i, (got, expected)) in packed.chunks_exact(3).zip(wire.chunks_exact(3)).enumerate() {
        assert_eq!(got, expected, "Q31 sample {i}");
    }
    assert_eq!(packed.len(), wire.len());
}
