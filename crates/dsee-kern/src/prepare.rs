//! Import caches immutable decisions only. Workers own the mutable DSP state.

use crate::error::{DseeError, Result};
use crate::ffi::dsee_set_heq_enabled;
use crate::media::{self, MediaInfo};
use crate::process::{self, ProcessReport, ProcessRequest};
use crate::wav;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicU8, Ordering};
use std::sync::Mutex;

/// 0 = auto; 1 = force F80 off; 2/4 = force that upsample.
static F80_FORCE: AtomicI32 = AtomicI32::new(0);

/// Post-DSEE file sample rate. 0 = keep DSP `cfg.dst` (no extra resample).
static FILE_RESAMPLE_RATE: AtomicI32 = AtomicI32::new(0);

/// Export bit depth override. 0 = use per-request bits; 16/24/32 when advanced.
static FILE_OUTPUT_BITS: AtomicI32 = AtomicI32::new(0);

/// Export codec: 0 = follow source; 1 = PCM/WAV; 2 = FLAC; 3 = ALAC.
static FILE_OUTPUT_CODEC: AtomicU8 = AtomicU8::new(0);

fn normalize_file_rate(hz: i32) -> i32 {
    match hz {
        44_100 | 48_000 | 88_200 | 96_000 | 176_400 | 192_000 => hz,
        _ => 0,
    }
}

fn normalize_file_bits(bits: i32) -> i32 {
    match bits {
        16 | 24 | 32 => bits,
        _ => 0,
    }
}

fn normalize_file_codec(codec: &str) -> u8 {
    match codec.trim().to_ascii_lowercase().as_str() {
        "pcm" | "wav" => 1,
        "flac" => 2,
        "alac" | "m4a" => 3,
        _ => 0,
    }
}

/// Apply advanced DSP / export overrides. Level is per analyze.
pub fn set_advanced_dsp(
    heq: bool,
    f80: Option<i32>,
    file_rate: i32,
    file_bits: i32,
    file_codec: &str,
) {
    let f80v = match f80 {
        Some(1) | Some(2) | Some(4) => f80.unwrap(),
        _ => 0,
    };
    F80_FORCE.store(f80v, Ordering::SeqCst);
    FILE_RESAMPLE_RATE.store(normalize_file_rate(file_rate), Ordering::SeqCst);
    FILE_OUTPUT_BITS.store(normalize_file_bits(file_bits), Ordering::SeqCst);
    FILE_OUTPUT_CODEC.store(normalize_file_codec(file_codec), Ordering::SeqCst);
    unsafe {
        dsee_set_heq_enabled(if heq { 1 } else { 0 });
    }
}

/// Target rate for the exported file after DSEE; 0 = same as DSP output.
pub fn file_resample_rate() -> i32 {
    FILE_RESAMPLE_RATE.load(Ordering::SeqCst)
}

/// Export bit depth; 0 = use request bits.
pub fn file_output_bits() -> i32 {
    FILE_OUTPUT_BITS.load(Ordering::SeqCst)
}

/// Forced export codec name (`pcm` / `flac` / `alac`), or `None` = follow source.
pub fn file_output_codec() -> Option<&'static str> {
    match FILE_OUTPUT_CODEC.load(Ordering::SeqCst) {
        1 => Some("pcm"),
        2 => Some("flac"),
        3 => Some("alac"),
        _ => None,
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackAnalysis {
    pub path: String,
    pub input_rate: i32,
    pub input_bits: i32,
    pub duration: f64,
    pub level: i32,
    pub f76: bool,
    pub f80: bool,
    pub mode: i32,
    /// 1 = same-rate F76 repair; 2/4 = F80 upsample factor.
    pub up_factor: i32,
    pub output_rate: i32,
    pub output_bits: String,
    pub same_rate_repair: bool,
    /// Allowed F80 factors (subset of 2,4). Empty when only same-rate repair.
    pub allowed_ups: Vec<i32>,
    pub slot_cost: usize,
    /// DSX path on (F76 and/or F80). False still allows HEQ-only process when `processable`.
    pub active: bool,
    /// Plan cached / batch can run (includes MC-style HEQ-only when DSX inactive).
    pub processable: bool,
    pub error: Option<String>,
}

// The UI has exactly one active plan per source. Key by path so changing
// a setting or removing a row never scans every other session in the queue.
#[derive(Clone)]
struct Prepared {
    probe: media::FileProbe,
    level_override: i32,
    analysis: TrackAnalysis,
}

impl Prepared {
    fn open(&self) -> Result<process::Session> {
        // Auto (0) must not be replaced with the observed F76 level. The
        // explicit override can change routing even for the same level.
        process::open_session_with_overrides(
            &self.probe.info, self.analysis.output_rate, &self.analysis.output_bits,
            true, self.level_override, self.analysis.up_factor,
        )
    }

    fn matches(&self, rate: i32, bits: &str) -> bool {
        self.analysis.output_rate == rate && self.analysis.output_bits == bits
    }
}

static CACHE: std::sync::LazyLock<Mutex<HashMap<PathBuf, Prepared>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

fn cache() -> std::sync::MutexGuard<'static, HashMap<PathBuf, Prepared>> {
    CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

/// MC work_rates family for UI/output selection (≤48k: %4000→48 else→44.1).
fn family_base(in_fs: i32) -> i32 {
    if in_fs == 44100 || in_fs == 88200 || in_fs == 176400 {
        return 44100;
    }
    if in_fs == 48000 || in_fs == 96000 || in_fs == 192000 {
        return 48000;
    }
    // Same rule as open_source.c work_rates for content ≤48 kHz
    // (32 kHz → 48 kHz family → 4× = 192 kHz, matching MC InputFsconv+F80).
    if in_fs <= 48000 {
        if in_fs % 4000 != 0 {
            44100
        } else {
            48000
        }
    } else if in_fs % 4000 != 0 {
        44100
    } else {
        48000
    }
}

/// Map content rate + F80 factor → device/output rate (same family, ×2/×4).
pub fn output_rate_for_up(in_fs: i32, up: i32) -> i32 {
    let up = if up == 4 { 4 } else { 2 };
    let base = family_base(in_fs);
    if in_fs <= 48000 {
        return base * up;
    }
    // Already at 2×/4× work rate: ×2 means go to 4×; ×4 same.
    if in_fs == base * 2 {
        return base * 4;
    }
    if in_fs == base * 4 {
        return base * 4;
    }
    base * up
}

fn same_rate_out(in_fs: i32) -> i32 {
    if in_fs <= 48000 {
        family_base(in_fs)
    } else {
        in_fs
    }
}

#[cfg(test)]
fn level_from_mem(mem: &[u8]) -> i32 {
    let off = 4 + 15 * 4;
    if mem.len() < off + 4 {
        return 16;
    }
    i32::from_le_bytes([mem[off], mem[off + 1], mem[off + 2], mem[off + 3]])
}

pub(crate) fn f80_force() -> i32 {
    F80_FORCE.load(Ordering::SeqCst)
}

fn inactive_analysis(
    path: &Path,
    info: &MediaInfo,
    bits_str: &str,
    allowed_ups: Vec<i32>,
    up_factor: i32,
    output_rate: i32,
) -> TrackAnalysis {
    TrackAnalysis {
        path: path.display().to_string(),
        input_rate: info.rate,
        input_bits: info.bits,
        duration: info.duration,
        level: 16,
        f76: false,
        f80: false,
        mode: 0,
        up_factor,
        output_rate,
        output_bits: bits_str.to_string(),
        same_rate_repair: false,
        allowed_ups,
        slot_cost: 1,
        active: false,
        processable: false,
        error: Some("DSEE HX inactive for these parameters".into()),
    }
}

/// Probe file, discover F76/F80/level/allowed ups, cache only the chosen plan.
pub fn analyze_track(
    path: &Path,
    up_factor: Option<i32>,
    output_bits: &str,
    level_override: Option<i32>,
) -> Result<TrackAnalysis> {
    analyze_impl(path, up_factor, output_bits, level_override, None)
}

fn analyze_impl(
    path: &Path,
    up_factor: Option<i32>,
    output_bits: &str,
    level_override: Option<i32>,
    probed_info: Option<media::FileProbe>,
) -> Result<TrackAnalysis> {
    let bits_str = if output_bits.trim().is_empty() {
        "24".to_string()
    } else {
        output_bits.trim().to_string()
    };
    let _ = wav::normalize_bits(&bits_str)?;
    // Drop prior plans for this path (rate/bits changes).
    drop_prepared(path);

    let file = match probed_info {
        Some(file) => file,
        None => media::probe_file(path)?,
    };
    let info = &file.info;
    let in_fs = info.rate;
    if in_fs <= 0 {
        return Err(DseeError::Msg("invalid input sample rate".into()));
    }

    let f80_force = f80_force();
    let level_override = level_override.unwrap_or(0);
    // Discover allowed F80 ups with minimal opens (×4 then ×2).
    let mut allowed_ups = Vec::new();
    // There are only two candidates; on hi-res sources both can map to
    // the same rate. Share only probe flags, never the forced final session.
    let probe = |out| {
        let (cfg, _, _) = process::plan_session(info, out, &bits_str, level_override, f80_force).ok()?;
        let active = cfg.active != 0;
        Some((active && cfg.f80 != 0, active && cfg.f76 != 0 && cfg.f80 == 0))
    };
    let mut last_probe = None;
    for up in [4i32, 2] {
        let out = output_rate_for_up(in_fs, up);
        let flags = match last_probe {
            Some((rate, flags)) if rate == out => Some(flags),
            _ => probe(out),
        };
        if let Some(flags) = flags {
            last_probe = Some((out, flags));
            if flags.0 {
                allowed_ups.push(up);
            }
        }
    }
    allowed_ups.reverse();
    let same_out = same_rate_out(in_fs);
    // Only the fallback branches below inspect same-rate capability. Avoid
    // even the descriptor-only probe on every other path.
    let same_rate_repair = || match last_probe {
        Some((rate, (_, repair))) if rate == same_out => repair,
        _ => probe(same_out).is_some_and(|(_, repair)| repair),
    };

    // Default (auto) matches Music Center:
    //   ≤48 kHz → prefer max F80; hi-res content → same-rate (often inactive for
    //   lossless mode-2), never auto-pick F80 on already-hi-res sources.
    // Explicit up_factor / F80_FORCE (advanced UI) always wins.
    let (chosen_up, out_rate) = if f80_force == 1 {
        (1, same_out)
    } else if f80_force == 2 || f80_force == 4 {
        (f80_force, output_rate_for_up(in_fs, f80_force))
    } else if let Some(u) = up_factor {
        if u <= 1 {
            (1, same_out)
        } else if u == 2 || u == 4 {
            // User/advanced explicit F80 factor — do not require prior probe hit.
            (u, output_rate_for_up(in_fs, u))
        } else if allowed_ups.contains(&u) {
            (u, output_rate_for_up(in_fs, u))
        } else if same_rate_repair() {
            (1, same_out)
        } else {
            return Ok(inactive_analysis(
                path,
                info,
                &bits_str,
                allowed_ups,
                1,
                same_out,
            ));
        }
    } else if in_fs > 48000 {
        (1, same_out)
    } else if let Some(&u) = allowed_ups.iter().rev().next() {
        (u, output_rate_for_up(in_fs, u))
    } else if same_rate_repair() {
        (1, same_out)
    } else {
        return Ok(inactive_analysis(
            path,
            info,
            &bits_str,
            allowed_ups,
            1,
            same_out,
        ));
    };

    // Advanced F80 force: advertise the forced factor in allowed_ups for UI.
    let allowed_ups = if f80_force == 2 || f80_force == 4 {
        vec![f80_force]
    } else if f80_force == 1 {
        Vec::new()
    } else {
        allowed_ups
    };

    // Never publish this track's hint as a process-wide override. Other
    // workers can probe or open different F76/F80 combinations concurrently.
    let (cfg, mode, level) = {
        let opened = process::plan_session(info, out_rate, &bits_str, level_override, chosen_up);
        match opened {
            Ok(v) => v,
            Err(DseeError::Inactive) => {
                return Ok(inactive_analysis(
                    path,
                    info,
                    &bits_str,
                    allowed_ups,
                    chosen_up,
                    out_rate,
                ));
            }
            Err(e) => return Err(e),
        }
    };
    let f76 = cfg.f76 != 0;
    let f80 = cfg.f80 != 0;
    let dsx_active = cfg.active != 0;
    let analysis = TrackAnalysis {
        path: path.display().to_string(),
        input_rate: in_fs,
        input_bits: info.bits,
        duration: info.duration,
        level,
        f76,
        f80,
        mode,
        up_factor: chosen_up,
        output_rate: out_rate,
        output_bits: bits_str.clone(),
        same_rate_repair: chosen_up <= 1 || (f76 && !f80),
        allowed_ups,
        slot_cost: 1,
        active: dsx_active,
        // HEQ-only when DSX off — matches Music Center for hi-res lossless same-rate.
        processable: true,
        error: None,
    };

    cache().insert(
        path.to_path_buf(),
        Prepared {
            probe: file,
            level_override,
            analysis: analysis.clone(),
        },
    );
    Ok(analysis)
}

pub fn drop_prepared(path: &Path) {
    cache().remove(path);
}

pub fn clear_prepared() {
    cache().clear();
}

/// Album preflight must not consume per-track overrides, even on failure.
pub(crate) fn album_session(item: &crate::BatchItem) -> Result<(MediaInfo, process::Session)> {
    ensure_prepared(&item.input, item.output_rate, &item.output_bits)?;
    let plan = cache().get(&item.input)
        .filter(|p| p.matches(item.output_rate, &item.output_bits))
        .cloned()
        .ok_or_else(|| DseeError::Msg(format!("Re-analyze track: {}", item.input.display())))?;
    let session = plan.open()?;
    Ok((plan.probe.info, session))
}

fn take_prepared(path: &Path, output_rate: i32, output_bits: &str) -> Option<Prepared> {
    let mut plans = cache();
    if !plans.get(path)?.matches(output_rate, output_bits) {
        return None;
    }
    plans.remove(path)
}

/// Open only after admission and outside the cache lock. Never fall back to
/// unrelated default overrides if opening a matched plan fails.
pub fn process_file_cached<F>(
    req: &ProcessRequest<'_>,
    on_hop: Option<F>,
) -> Result<ProcessReport>
where
    F: FnMut(usize, usize),
{
    if let Some(plan) = take_prepared(req.input, req.output_rate, req.output_bits) {
        let start = std::time::Instant::now();
        let sess = plan.open()?;
        let open_s = start.elapsed().as_secs_f64();
        return process::process_with_session(req, plan.probe, sess, 0.0, open_s, on_hop);
    }
    process::process_file_with_progress(req, on_hop)
}

/// Re-open into cache after a previous take (e.g. user re-runs same queue).
pub fn ensure_prepared(path: &Path, output_rate: i32, output_bits: &str) -> Result<TrackAnalysis> {
    if let Some(p) = cache().get(path).filter(|p| p.matches(output_rate, output_bits)) {
        return Ok(p.analysis.clone());
    }
    let file = media::probe_file(path)?;
    let info = &file.info;
    let base = family_base(info.rate);
    let up = if output_rate <= same_rate_out(info.rate) {
        Some(1)
    } else if output_rate >= base * 4 {
        Some(4)
    } else {
        Some(2)
    };
    analyze_impl(path, up, output_bits, None, Some(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_plans_are_isolated_replaced_and_consumed_once() {
        let a = Path::new("queue-test-a.mp3");
        let b = Path::new("queue-test-b.mp3");
        let plan = |path: &Path, up, level| {
            let info = MediaInfo {
                rate: 48_000, channels: 2, bits: 16, bit_rate: 128_000,
                codec_name: "mp3".into(), path_has_cbr: false, duration: 1.0,
            };
            let file = media::FileProbe { info, single_compressed_audio: true };
            analyze_impl(path, Some(up), "32", Some(level), Some(file)).unwrap()
        };
        let first = plan(a, 4, 10);
        let other = plan(b, 4, 11);
        assert!(take_prepared(a, first.output_rate, "24").is_none());
        assert!(take_prepared(a, 96_000, "32").is_none());
        assert_eq!(ensure_prepared(a, first.output_rate, "32").unwrap().level, first.level);
        let second = plan(a, 2, 12);
        assert_ne!(first.output_rate, second.output_rate);
        assert!(take_prepared(a, first.output_rate, "32").is_none());
        let saved = take_prepared(a, second.output_rate, "32").unwrap();
        assert!(saved.probe.single_compressed_audio);
        let session = saved.open().unwrap();
        assert_eq!(level_from_mem(&session.mem), second.level);
        assert!(take_prepared(a, second.output_rate, "32").is_none());
        assert!(take_prepared(b, other.output_rate, "32").is_some());
    }

    #[test]
    fn mc_work_rates_32k_is_48_family() {
        assert_eq!(family_base(32_000), 48_000);
        assert_eq!(output_rate_for_up(32_000, 2), 96_000);
        assert_eq!(output_rate_for_up(32_000, 4), 192_000);
    }

    #[test]
    fn mc_work_rates_22k05_is_441_family() {
        assert_eq!(family_base(22_050), 44_100);
        assert_eq!(output_rate_for_up(22_050, 4), 176_400);
    }
}
