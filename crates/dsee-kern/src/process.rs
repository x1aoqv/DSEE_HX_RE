use crate::error::{DseeError, Result};
use crate::ffi::{
    dsee_fill_source, dsee_heq, dsee_heq_delays, dsee_heq_source_gain, dsee_mem_size,
    dsee_open_source_with_overrides, dsee_process_blocks, DseeCfg, DseeSource,
};
use crate::media::{self, MediaInfo};
use crate::wav;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

mod album;
mod input;
mod mux;
use input::Decoder;
pub use album::process_album;

#[cfg(test)]
mod tests;

const RING: usize = 1589;
const HIST: usize = 42;

pub struct ProcessRequest<'a> {
    pub input: &'a Path,
    pub output: &'a Path,
    pub output_rate: i32,
    pub output_bits: &'a str,
    pub enable: bool,
}

/// Wall seconds spent in each e2e stage (streaming pipeline).
#[derive(Clone, Debug, Default)]
pub struct StageTiming {
    pub probe_s: f64,
    pub open_s: f64,
    /// Time waiting for decoded PCM blocks and decoder finish.
    pub decode_s: f64,
    /// Time in `process_file_hops` (HEQ/F76/F80/quant).
    pub dsp_s: f64,
    /// Packing, output backpressure and finalization; excludes overlapping mux work.
    pub write_s: f64,
    pub total_s: f64,
}

#[derive(Clone)]
pub struct ProcessReport {
    pub input_rate: i32,
    pub output_rate: i32,
    pub wav_rate: i32,
    pub hops: usize,
    pub samples_out: usize,
    pub mode: i32,
    pub f76: bool,
    pub f80: bool,
    pub stages: StageTiming,
}

#[derive(Clone)]
pub(crate) struct Session {
    pub(crate) mem: Vec<u8>,
    pub(crate) cfg: DseeCfg,
    pub(crate) source: DseeSource,
    delay: [i32; 7],
    gain: f64,
    ring0: Vec<f32>,
    ring1: Vec<f32>,
    hist0: Vec<f32>,
    hist1: Vec<f32>,
    lag: i32,
    hidx: i32,
    n_in: usize,
    n_out: usize,
    hop_chunk: usize,
}

fn emit_hops<F: FnMut(usize, usize)>(on_hop: &mut Option<F>, done: usize, total: usize) {
    if let Some(f) = on_hop.as_mut() {
        f(done, total);
    }
}

fn temp_pcm_wav_path(final_out: &Path) -> PathBuf {
    temp_pcm_wav_path_suffix(final_out, "pcm")
}

fn temp_pcm_wav_path_suffix(final_out: &Path, tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = final_out
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let stem = final_out
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("dsee");
    // Adjacent workers may get identical system clock ticks.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = std::process::id();
    dir.join(format!(".{stem}.{nanos:x}-{pid:x}-{id:x}.dsee_{tag}.tmp.wav"))
}

fn open_session(info: &MediaInfo, output_rate: i32, output_bits: &str, enable: bool) -> Result<Session> {
    open_session_with_overrides(
        info, output_rate, output_bits, enable, 0, crate::prepare::f80_force(),
    )
}

fn describe_source(info: &MediaInfo, output_rate: i32, output_bits: &str, enable: bool) -> Result<DseeSource> {
    let out_bits_i = wav::normalize_bits(output_bits)? as i32;
    let facts = media::to_facts(info);
    let mut source = DseeSource {
        mode: 0,
        channels: 0,
        codec: 0,
        input_fs: 0,
        output_fs: 0,
        input_bits: 0,
        output_bits: 0,
        vbr: 0,
        abr: 0,
        sb: 0,
        head: 0,
        dcr: 0,
        gain: 0,
        offset: 0,
    };
    let rc = unsafe {
        dsee_fill_source(
            &facts,
            output_rate,
            out_bits_i,
            if enable { 1 } else { 0 },
            &mut source,
        )
    };
    if rc != 0 {
        return Err(DseeError::Msg(format!("fill_source rc={rc}")));
    }

    Ok(source)
}

fn heq_params(info: &MediaInfo, source: &DseeSource, cfg: &DseeCfg) -> Result<([i32; 7], f32)> {
    // cfg.active==0 means F76/F80 off (e.g. mode-2 hi-res same-rate). Music Center
    // still runs HEQ in that case; frame.c already skips DSX when f76/f80 are 0.

    let mut delay = [0i32; 7];
    if unsafe { dsee_heq_delays(cfg.src, delay.as_mut_ptr()) } != 0 {
        return Err(DseeError::Msg(format!("no HEQ delay for {} Hz", cfg.src)));
    }
    let heq_bits = if matches!(info.bits, 8 | 16 | 20 | 24 | 32) {
        info.bits
    } else {
        16
    };
    let mut gain_f = 0f32;
    if unsafe { dsee_heq_source_gain(source.codec, source.abr, heq_bits, &mut gain_f) } != 0 {
        return Err(DseeError::Msg(format!("no HEQ gain for {heq_bits}-bit")));
    }

    Ok((delay, gain_f))
}

/// Check the exact same source and HEQ constraints without allocating stream state.
pub(crate) fn plan_session(
    info: &MediaInfo, output_rate: i32, bits: &str, level: i32, up: i32,
) -> Result<(DseeCfg, i32, i32)> {
    let source = describe_source(info, output_rate, bits, true)?;
    let mut cfg = DseeCfg::default();
    let mut chosen = 0;
    let rc = unsafe { crate::ffi::dsee_plan_source(&source, &mut cfg, level, up, &mut chosen) };
    if rc != 0 {
        return Err(DseeError::OpenSource(rc));
    }
    heq_params(info, &source, &cfg)?;
    Ok((cfg, source.mode, chosen))
}

pub(crate) fn open_session_with_overrides(
    info: &MediaInfo,
    output_rate: i32,
    output_bits: &str,
    enable: bool,
    level: i32,
    up: i32,
) -> Result<Session> {
    let source = describe_source(info, output_rate, output_bits, enable)?;
    let mem_size = unsafe { dsee_mem_size() } as usize;
    let mut mem = vec![0u8; mem_size];
    let mut cfg = DseeCfg::default();
    let rc = unsafe {
        dsee_open_source_with_overrides(
            mem.as_mut_ptr(), mem_size as i32, &source, &mut cfg, level, up,
        )
    };
    if rc != 0 {
        return Err(DseeError::OpenSource(rc));
    }
    let (delay, gain_f) = heq_params(info, &source, &cfg)?;
    let n_in = (cfg.rs_in * 2) as usize;
    let n_out = (cfg.rs_out * 2) as usize;
    let hop_chunk = ((cfg.src as usize / (cfg.rs_in as usize).max(1)) / 2).max(256);

    Ok(Session {
        mem,
        cfg,
        source,
        delay,
        gain: gain_f as f64,
        ring0: vec![0f32; RING * 2],
        ring1: vec![0f32; RING * 2],
        hist0: vec![0f32; HIST],
        hist1: vec![0f32; HIST],
        lag: 0,
        hidx: 0,
        n_in,
        n_out,
        hop_chunk,
    })
}

fn process_hops(sess: &mut Session, pcm: &[i32], hops: usize, out: &mut [f32]) -> Result<()> {
    process_dsx(sess, pcm, hops, DsxOutput::Float(out))
}

fn process_file_hops(sess: &mut Session, pcm: &[i32], hops: usize, out: &mut [i32]) -> Result<()> {
    if sess.cfg.f76 == 0 && sess.cfg.f80 == 0 {
        process_hops_heq_q31(sess, pcm, hops, out)
    } else {
        process_dsx(sess, pcm, hops, DsxOutput::Q31(out))
    }
}

enum DsxOutput<'a> {
    Float(&'a mut [f32]),
    Q31(&'a mut [i32]),
}

fn process_dsx(sess: &mut Session, pcm: &[i32], hops: usize, out: DsxOutput<'_>) -> Result<()> {
    let (len, float, q31) = match out {
        DsxOutput::Float(y) => (y.len(), y.as_mut_ptr(), std::ptr::null_mut()),
        DsxOutput::Q31(y) => (y.len(), std::ptr::null_mut(), y.as_mut_ptr()),
    };
    assert_eq!(pcm.len(), hops * sess.n_in);
    assert_eq!(len, hops * sess.n_out);
    let rc = unsafe {
        dsee_process_blocks(
            sess.mem.as_mut_ptr(),
            sess.ring0.as_mut_ptr(),
            sess.ring1.as_mut_ptr(),
            sess.hist0.as_mut_ptr(),
            sess.hist1.as_mut_ptr(),
            &mut sess.lag,
            &mut sess.hidx,
            sess.delay.as_ptr(),
            sess.gain,
            pcm.as_ptr(),
            hops as i32,
            sess.n_in as i32,
            sess.n_out as i32,
            sess.cfg.rs_in,
            sess.cfg.rs_out,
            float,
            q31,
        )
    };
    if rc != 0 {
        return Err(DseeError::Msg(format!("process_blocks rc={rc}")));
    }
    Ok(())
}

/// Music Center HEQ-only (F76/F80 off): HEQ → Q31 wire pack, no float/DSX.
fn process_hops_heq_q31(
    sess: &mut Session,
    pcm: &[i32],
    hops: usize,
    out: &mut [i32],
) -> Result<()> {
    debug_assert_eq!(pcm.len(), hops * sess.n_in);
    debug_assert_eq!(out.len(), hops * sess.n_out);
    if out.len() < pcm.len() {
        return Err(DseeError::Msg("HEQ output buffer too short".into()));
    }
    // The file session never changes gain. With zero gain the lattice is
    // unobservable, but the dry delay, f32 rounding and i32 saturation remain.
    // Do not apply this shortcut to the public C HEQ with mutable gain.
    if sess.gain == 0.0 {
        dry_delay_q31(sess, pcm, &mut out[..pcm.len()]);
    } else {
        // HEQ has no hop-boundary operations. DSX still uses the original hop.
        unsafe {
            dsee_heq(
                sess.ring0.as_mut_ptr(),
                sess.ring1.as_mut_ptr(),
                sess.hist0.as_mut_ptr(),
                sess.hist1.as_mut_ptr(),
                &mut sess.lag,
                &mut sess.hidx,
                sess.delay.as_ptr(),
                sess.gain,
                pcm.as_ptr(),
                out.as_mut_ptr(),
                (pcm.len() / 2) as i32,
            );
        }
    }
    Ok(())
}

// Fixed-gain file sessions only. The two history arrays here use just
// their first 21 entries, as in the sample-by-sample dry path.
fn dry_delay_q31(sess: &mut Session, pcm: &[i32], out: &mut [i32]) {
    debug_assert_eq!(pcm.len(), out.len());
    debug_assert_eq!(pcm.len() % 2, 0);
    let frames = pcm.len() / 2;
    let pos = sess.hidx as usize;
    let delay = sess.delay[6] as usize;
    let prefix = frames.min(delay);
    for t in 0..prefix {
        let dry = (pos + delay - t) % 21;
        out[2 * t] = sess.hist0[dry] as i32;
        out[2 * t + 1] = sess.hist1[dry] as i32;
    }
    // Once the delay is filled, sample t reads exactly input t-delay.
    // Keep the f32 round-trip: i32::MAX rounds up and must saturate.
    let delayed = &mut out[2 * prefix..];
    #[cfg(not(target_arch = "x86_64"))]
    let i = 0;
    #[cfg(target_arch = "x86_64")]
    let i = {
        use std::arch::x86_64::*;
        for (src, dst) in pcm.chunks_exact(4).zip(delayed.chunks_exact_mut(4)) {
            // SAFETY: SSE2 is baseline on x86_64. Each chunk covers four
            // words in both slices; neither address needs alignment.
            unsafe {
                let x = _mm_loadu_si128(src.as_ptr().cast());
                let f = _mm_cvtepi32_ps(x);
                // +2^31 is the only out-of-range result. Mask it before
                // conversion and replace the resulting zero with MAX.
                let hi = _mm_cmpeq_ps(f, _mm_set1_ps(2147483648.0));
                let q = _mm_cvttps_epi32(_mm_andnot_ps(hi, f));
                let max = _mm_srli_epi32::<1>(_mm_castps_si128(hi));
                _mm_storeu_si128(dst.as_mut_ptr().cast(), _mm_or_si128(q, max));
            }
        }
        delayed.len() / 4 * 4
    };
    for (dst, &x) in delayed[i..].iter_mut().zip(&pcm[i..]) {
        *dst = x as f32 as i32;
    }
    // Only the last write to each of the 21 history slots survives.
    let next = (pos + 21 - frames % 21) % 21;
    for (i, pair) in pcm.rchunks_exact(2).take(21).enumerate() {
        let slot = (next + 1 + i) % 21;
        sess.hist0[slot] = pair[0] as f32;
        sess.hist1[slot] = pair[1] as f32;
    }
    sess.hidx = next as i32;
}

pub fn process_file(req: &ProcessRequest<'_>) -> Result<ProcessReport> {
    process_file_with_progress(req, None::<fn(usize, usize)>)
}

/// Each file needs one DSP worker, including cascaded F76 + F80.
pub fn pipeline_slot_cost(
    input: &Path,
    output_rate: i32,
    output_bits: &str,
    enable: bool,
) -> Result<(bool, bool, usize)> {
    let _ = wav::normalize_bits(output_bits)?;
    let info = media::probe(input)?;
    let sess = open_session(&info, output_rate, output_bits, enable)?;
    let f76 = sess.cfg.f76 != 0;
    let f80 = sess.cfg.f80 != 0;
    Ok((f76, f80, 1))
}

/// Decode ∥ DSP ∥ export: complete hop chunks to the streaming muxer or a staged WAV.
/// `on_hop(done, total)` — `total` is duration-based estimate (0 if unknown).
pub fn process_file_with_progress<F>(
    req: &ProcessRequest<'_>,
    on_hop: Option<F>,
) -> Result<ProcessReport>
where
    F: FnMut(usize, usize),
{
    let t_all = Instant::now();
    let _ = wav::normalize_bits(req.output_bits)?;
    let t0 = Instant::now();
    let file = media::probe_file(req.input)?;
    let probe_s = t0.elapsed().as_secs_f64();

    let t0 = Instant::now();
    let sess = open_session(&file.info, req.output_rate, req.output_bits, req.enable)?;
    let open_s = t0.elapsed().as_secs_f64();
    process_with_session(req, file, sess, probe_s, open_s, on_hop).map(|mut r| {
        r.stages.total_s = t_all.elapsed().as_secs_f64();
        r
    })
}

/// One reader, two reusable blocks. The caller still owns the only DSP
/// state and processes blocks in FIFO order. Each channel can hold both
/// blocks, so returning a buffer can never block, even at EOF or on error.
fn prefetch_pcm(
    len: usize,
    mut read: impl FnMut(&mut [i32]) -> Result<usize> + Send,
    mut consume: impl FnMut(&[i32]) -> Result<()>,
) -> Result<()> {
    use std::sync::mpsc::sync_channel;
    std::thread::scope(|scope| {
        let (recycle, free) = sync_channel(2);
        let (submit, ready) = sync_channel(2);
        for _ in 0..2 {
            recycle.send(vec![0i32; len]).unwrap();
        }
        let reader = std::thread::Builder::new().spawn_scoped(scope, move || -> Result<()> {
            while let Ok(mut buf) = free.recv() {
                let n = read(&mut buf)?;
                if n == 0 || submit.send((buf, n)).is_err() {
                    break;
                }
            }
            Ok(())
        })?;
        // Drop both endpoints before joining, even on error: the reader
        // may be waiting for a free buffer when the writer fails.
        let result = ready.into_iter().try_for_each(move |(buf, n)| {
            consume(&buf[..n])?;
            let _ = recycle.send(buf); // already disconnected on EOF
            Ok(())
        });
        let input = reader
            .join()
            .map_err(|_| DseeError::Msg("PCM reader failed".into()))?;
        result.and(input)
    })
}

/// Run pipeline with an already-opened session.
pub(crate) fn process_with_session<F>(
    req: &ProcessRequest<'_>,
    file: media::FileProbe,
    mut sess: Session,
    probe_s: f64,
    open_s: f64,
    mut on_hop: Option<F>,
) -> Result<ProcessReport>
where
    F: FnMut(usize, usize),
{
    let t_all = Instant::now();
    let info = file.info;
    let pcm_bits = wav::normalize_bits(req.output_bits)?;
    // MC InputFsconv: content → work_rates src before HEQ/DSX (e.g. 32k→48k).
    // Decode must match cfg.src or playback is fast/sharp (32k into 48→192 ≈ 1.5×).
    let decode_ar = if info.rate != sess.cfg.src && sess.cfg.src > 0 {
        Some(sess.cfg.src)
    } else {
        None
    };
    let mut decode = Decoder::open(req.input, &info, decode_ar)?;

    let mut output = match mux::FileOutput::open(
        req, &decode, &sess, pcm_bits, file.single_compressed_audio,
    ) {
        Ok(output) => output,
        Err(e) => {
            let _ = decode.finish();
            return Err(e);
        }
    };
    let mut out_q = vec![0i32; sess.hop_chunk * sess.n_out];
    let mut hops_done = 0usize;
    let mut dsp_s = 0.0;
    let mut write_s = 0.0;
    let work_rate = if sess.cfg.src > 0 {
        sess.cfg.src
    } else {
        info.rate
    };
    let est_hops = if info.duration > 0.0 && work_rate > 0 && sess.cfg.rs_in > 0 {
        ((info.duration * work_rate as f64) / sess.cfg.rs_in as f64).ceil() as usize
    } else {
        0
    };
    emit_hops(&mut on_hop, 0, est_hops);
    let mut last_emit = Instant::now();

    let mut waiting = Instant::now();
    let mut decode_s = 0.0;
    let processed = prefetch_pcm(
        sess.hop_chunk * sess.n_in,
        |buf| decode.read_samples(buf),
        |pcm_buf| {
            decode_s += waiting.elapsed().as_secs_f64();
            // read_samples fills the entire even-sized buffer unless it hits EOF.
            // Keep only complete hops, exactly as before (no extra tail padding).
            let take = pcm_buf.len() / sess.n_in;
            if take == 0 {
                waiting = Instant::now();
                return Ok(());
            }
            let pcm_n = take * sess.n_in;
            let out_n = take * sess.n_out;
            let t0 = Instant::now();
            process_file_hops(&mut sess, &pcm_buf[..pcm_n], take, &mut out_q[..out_n])?;
            dsp_s += t0.elapsed().as_secs_f64();
            let t0 = Instant::now();
            output.write(&out_q[..out_n])?;
            write_s += t0.elapsed().as_secs_f64();
            hops_done += take;

            if last_emit.elapsed().as_millis() >= 40 || (est_hops > 0 && hops_done >= est_hops) {
                emit_hops(&mut on_hop, hops_done, est_hops);
                last_emit = Instant::now();
            }
            waiting = Instant::now();
            Ok(())
        },
    );
    // Reap the decoder even if DSP or WAV writing failed.
    let finished = decode.finish();
    processed.and(finished)?;
    decode_s += waiting.elapsed().as_secs_f64();
    let t0 = Instant::now();
    if hops_done == 0 {
        return Err(DseeError::Msg("input too short for one hop".into()));
    }
    let export_rate = output.finish(req, sess.cfg.dst, pcm_bits)?;
    write_s += t0.elapsed().as_secs_f64();
    emit_hops(&mut on_hop, hops_done, hops_done.max(1));

    Ok(ProcessReport {
        input_rate: info.rate,
        output_rate: req.output_rate,
        wav_rate: export_rate,
        hops: hops_done,
        samples_out: hops_done * sess.n_out,
        mode: sess.source.mode,
        f76: sess.cfg.f76 != 0,
        f80: sess.cfg.f80 != 0,
        stages: StageTiming {
            probe_s,
            open_s,
            decode_s,
            dsp_s,
            write_s,
            total_s: t_all.elapsed().as_secs_f64() + probe_s + open_s,
        },
    })
}

pub fn process_pcm(
    info: &MediaInfo,
    pcm: &[i32],
    output_rate: i32,
    output_bits: &str,
    enable: bool,
) -> Result<(Vec<f32>, ProcessReport)> {
    process_pcm_with_progress(
        info,
        pcm,
        output_rate,
        output_bits,
        enable,
        None::<&mut dyn FnMut(&str, u32, &str)>,
    )
}

pub fn process_pcm_with_progress<F>(
    info: &MediaInfo,
    pcm: &[i32],
    output_rate: i32,
    output_bits: &str,
    enable: bool,
    mut progress: Option<&mut F>,
) -> Result<(Vec<f32>, ProcessReport)>
where
    F: FnMut(&str, u32, &str) + ?Sized,
{
    let mut sess = open_session(info, output_rate, output_bits, enable)?;
    let hops = pcm.len() / sess.n_in;
    if hops == 0 {
        return Err(DseeError::Msg("input too short for one hop".into()));
    }
    let pcm_use = &pcm[..hops * sess.n_in];
    let mut out = vec![0f32; hops * sess.n_out];

    let n_in = sess.n_in;
    let n_out = sess.n_out;
    let mut done = 0usize;
    while done < hops {
        let count = sess.hop_chunk.min(hops - done);
        let pcm_off = done * n_in;
        let out_off = done * n_out;
        process_hops(
            &mut sess,
            &pcm_use[pcm_off..pcm_off + count * n_in],
            count,
            &mut out[out_off..out_off + count * n_out],
        )?;
        done += count;
        let dsp_pct = 15 + ((done as u64 * 79) / hops.max(1) as u64) as u32;
        if let Some(f) = progress.as_mut() {
            f("dsp", dsp_pct.min(94), &format!("DSP {done}/{hops}"));
        }
    }

    Ok((
        out,
        ProcessReport {
            input_rate: info.rate,
            output_rate,
            wav_rate: sess.cfg.dst,
            hops,
            samples_out: hops * sess.n_out,
            mode: sess.source.mode,
            f76: sess.cfg.f76 != 0,
            f80: sess.cfg.f80 != 0,
            stages: StageTiming::default(),
        },
    ))
}
