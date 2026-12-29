//! Offline album boundary policy. The ordinary file path deliberately keeps
//! Music Center regression boundaries; this mode compares to one continuous run.
use super::mux::WavPipe;
use super::*;
use crate::prepare::{album_session, file_resample_rate};
use crate::BatchItem;
use std::collections::HashSet;

fn check_format(info: &MediaInfo, s: &Session, item: &BatchItem) -> Result<()> {
    let cfg = s.cfg;
    let pcm = matches!(
        info.codec_name.as_str(),
        "pcm_s16le" | "pcm_s24le" | "pcm_s32le" | "flac"
    );
    let up = cfg.dst / cfg.src;
    // Only the standard HEQ and 128-frame F80 low paths have a known
    // fixed timeline here. F76's phase is not a constant sample offset.
    let supported = if cfg.f80 == 0 {
        up == 1
    } else {
        matches!(cfg.src, 44100 | 48000) && matches!(up, 2 | 4) && cfg.upmode == up && cfg.nblk == 0
    };
    if !pcm
        || info.channels != 2
        || info.rate != cfg.src
        || cfg.f76 != 0
        || !supported
        || cfg.dst != item.output_rate
        || cfg.dst != cfg.src * up
        || cfg.rs_out != cfg.rs_in * up
        || ![0, cfg.dst].contains(&file_resample_rate())
    {
        return Err(DseeError::Msg(format!("Album requires stereo integer PCM/FLAC, HEQ only or 44.1/48 kHz F80 2x/4x, no F76 or resampling: {}", item.input.display())));
    }
    Ok(())
}

fn compatible(a: &Session, b: &Session) -> bool {
    // The descriptor's st[8] is the compressed bitrate (often different
    // between FLAC tracks). Compare its effects, not the unused header word:
    // HEQ gain, level, flags, tables and all initial DSP state must match.
    a.gain.to_bits() == b.gain.to_bits()
        && a.delay == b.delay
        && a.n_in == b.n_in
        && a.n_out == b.n_out
        && a.source.input_bits == b.source.input_bits
        && a.source.output_bits == b.source.output_bits
        && a.mem[..36] == b.mem[..36]
        && a.mem[40..] == b.mem[40..]
}

fn delay_samples(s: &Session) -> usize {
    let up = s.n_out / s.n_in;
    // HEQ-only uses the direct Q31 path even when the DSX HEQ switch is off.
    let heq = if s.cfg.f80 == 0 || unsafe { crate::ffi::dsee_heq_enabled() } != 0 {
        s.delay[6] as usize
    } else {
        0
    };
    // open_source writes the low branch's nominal delay in output frames
    // at byte 68 (off_up + up * FIR half-width). Not a peak estimate.
    let low = if s.cfg.f80 != 0 {
        u32::from_le_bytes(s.mem[68..72].try_into().unwrap()) as usize
    } else {
        0
    };
    2 * (heq * up + low)
}

/// One continuous input stream. Only a decoder EOF establishes a track
/// boundary. `write` gets a final notification even on an exact block edge.
pub(super) fn render(
    mut s: Session,
    count: usize,
    mut read: impl FnMut(usize, &mut [i32]) -> Result<usize>,
    mut write: impl FnMut(usize, &[i32], bool) -> Result<()>,
) -> Result<()> {
    let up = s.n_out / s.n_in;
    let mut skip = delay_samples(&s);
    let mut input = vec![0i32; s.hop_chunk * s.n_in];
    let mut q = vec![0i32; s.hop_chunk * s.n_out];
    let mut remaining = vec![0usize; count];
    let (mut src, mut dst, mut carry) = (0, 0, 0);
    let mut seen = false;
    while dst < count {
        let filled = if src < count {
            let n = read(src, &mut input[carry..])?;
            if n == 0 {
                if !seen {
                    return Err(DseeError::Msg(format!("Empty album track {}", src + 1)));
                }
                src += 1;
                seen = false;
            } else {
                seen = true;
                remaining[src] += n * up;
            }
            carry + n
        } else {
            // Flush only at album EOF, and discard everything beyond the
            // exact decoded quotas. No synthetic samples between tracks.
            input[carry..s.n_in].fill(0);
            s.n_in
        };
        let hops = filled / s.n_in;
        let used = hops * s.n_in;
        let produced = hops * s.n_out;
        if hops != 0 {
            process_file_hops(&mut s, &input[..used], hops, &mut q[..produced])?;
            input.copy_within(used..filled, 0);
        }
        carry = filled - used;
        let mut pos = skip.min(produced);
        skip -= pos;
        while dst < count {
            let n = remaining[dst].min(produced - pos);
            remaining[dst] -= n;
            let end = dst < src && remaining[dst] == 0;
            if n != 0 || end {
                write(dst, &q[pos..pos + n], end)?;
            }
            pos += n;
            if !end {
                break;
            }
            dst += 1;
        }
    }
    Ok(())
}

/// Export in queue order, preserving one DSP history and exact track durations.
/// Requires distinct, new WAV destinations. Do not change DSP settings mid-run.
/// Progress reports the number of fully finalized tracks.
pub fn process_album(items: &[BatchItem], mut progress: impl FnMut(usize)) -> Result<()> {
    let mut names = HashSet::new();
    let mut session = None;
    let mut sources = Vec::with_capacity(items.len());
    for item in items {
        let dest = &item.output;
        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let name = fs::canonicalize(parent)?.join(dest.file_name().unwrap_or_default());
        if !dest
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("wav"))
            || dest.try_exists()?
            || !names.insert(name.to_string_lossy().to_lowercase())
        {
            return Err(DseeError::Msg(format!(
                "Choose a new, unique WAV destination: {}",
                dest.display()
            )));
        }
        let (info, s) = album_session(item)?;
        check_format(&info, &s, item)?;
        sources.push(info);
        if let Some(first) = &session {
            if !compatible(first, &s) {
                return Err(DseeError::Msg(format!(
                    "Album rates, depths and DSP settings must match: {}",
                    item.input.display()
                )));
            }
        } else {
            session = Some(s);
        }
    }
    let s = session.ok_or_else(|| DseeError::Msg("Empty album".into()))?;
    let mut decoder: Option<Decoder> = None;
    let mut current = None;
    let mut scratch = Vec::new();
    render(
        s,
        items.len(),
        |i, buf| {
            if decoder.is_none() {
                decoder = Some(Decoder::open(&items[i].input, &sources[i], None)?);
            }
            let n = decoder.as_mut().unwrap().read_samples(buf)?;
            if n == 0 {
                decoder.take().unwrap().finish()?;
            }
            Ok(n)
        },
        |i, block, end| {
            let item = &items[i];
            if current.is_none() {
                current = Some(WavPipe::album(item)?);
            }
            current.as_mut().unwrap().write(block, &mut scratch)?;
            if end {
                let mut wav = current.take().unwrap();
                wav.close()?;
                if item.output.try_exists()? {
                    return Err(DseeError::Msg(format!(
                        "Destination already exists: {}",
                        item.output.display()
                    )));
                }
                fs::rename(&wav.path, &item.output)?;
                progress(i + 1);
            }
            Ok(())
        },
    )
}
