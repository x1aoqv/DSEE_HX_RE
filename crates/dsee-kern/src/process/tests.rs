//! Synthetic baselines run everywhere. The ignored tests additionally replay
//! local Music Center captures without bundling any third-party audio.
use super::*;
use crate::ffi::dsee_open_source;
use std::path::PathBuf;

fn info(rate: i32, bits: i32, codec: &str) -> MediaInfo {
    MediaInfo {
        rate,
        bits,
        channels: 2,
        bit_rate: 128_000,
        codec_name: codec.into(),
        path_has_cbr: false,
        duration: 0.0,
    }
}

fn signal(len: usize) -> Vec<i32> {
    let mut seed = 0x7157_dbeeu32;
    let mut pcm: Vec<_> = (0..len)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed as i32
        })
        .collect();
    pcm[..6].copy_from_slice(&[0, -1, 1, i32::MIN, i32::MAX, i32::MAX - 1]);
    pcm
}

#[test]
fn prefetch_keeps_order_and_reports_failures() {
    let input = signal(1027);
    let mut blocks = input.chunks(32);
    let mut output = Vec::new();
    prefetch_pcm(
        32,
        |buf| {
            let block = blocks.next().unwrap_or_default();
            buf[..block.len()].copy_from_slice(block);
            Ok(block.len())
        },
        |block| {
            output.extend_from_slice(block);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(input, output);
    let mut emitted = 0;
    let mut reads = 0;
    let err = prefetch_pcm(
        8,
        |_| {
            reads += 1;
            if reads == 3 {
                return Err(DseeError::Msg("decode".into()));
            }
            Ok(8)
        },
        |_| {
            emitted += 1;
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(emitted, 2);
    assert_eq!(err.to_string(), "decode");
    // An infinite source must stop even when both buffers are in flight.
    let err = prefetch_pcm(8, |_| Ok(8), |_| Err(DseeError::Msg("write".into()))).unwrap_err();
    assert_eq!(err.to_string(), "write");
}

#[test]
fn heq_profile_boundaries() {
    // Source codec before 101 -> 16 folding; abr is in whole kb/s, not the
    // multiple of 4 carried by the DSX header. Missing abr defaults to 128.
    for (codec, abr, bits, expected) in [
        (2, 64, 16, 0x3d07800c),
        (2, 65, 32, 0x3d0313ba),
        (2, 0, 16, 0x3d01f5c9),
        (2, 132, 16, 0x3d01f5c9),
        (2, 133, 16, 0x3d023fe7),
        (3, 64, 16, 0x3d0702da),
        (4, 64, 16, 0x3d07800c),
        (0, 320, 16, 0x3cff9f96),
        (1, 321, 16, 0x3cfec0cc),
        (5, 64, 16, 0x3d00ed25),
        (16, 64, 16, 0x3701f0c8),
        (101, 64, 32, 0),
    ] {
        let mut gain = 0.;
        assert_eq!(
            unsafe { dsee_heq_source_gain(codec, abr, bits, &mut gain) },
            0
        );
        assert_eq!(gain.to_bits(), expected, "codec {codec}, abr {abr}");
    }
}

#[test]
fn heq_chunks_match_full_lattice() {
    for rate in [44100, 48000, 88200, 96000, 176400, 192000] {
        for bits in [8, 16, 24, 32] {
            let mut s = open_session(&info(rate, bits, "flac"), rate, "32", true).unwrap();
            assert_eq!((s.cfg.f76, s.cfg.f80), (0, 0));
            let n = s.n_in;
            let x = signal(19 * n);
            let mut expected = vec![0; x.len()];
            let mut actual = vec![0; x.len()];
            let mut rings = [[0f32; RING * 2]; 2];
            let mut hist = [[0f32; HIST]; 2];
            let (mut lag, mut idx) = (0, 0);
            // Single stereo frames force the scalar loop, including when
            // the dry/last tap wraps into a later SIMD lane at high rates.
            for (src, dst) in x.chunks_exact(2).zip(expected.chunks_exact_mut(2)) {
                unsafe {
                    dsee_heq(
                        rings[0].as_mut_ptr(),
                        rings[1].as_mut_ptr(),
                        hist[0].as_mut_ptr(),
                        hist[1].as_mut_ptr(),
                        &mut lag,
                        &mut idx,
                        s.delay.as_ptr(),
                        s.gain,
                        src.as_ptr(),
                        dst.as_mut_ptr(),
                        1,
                    );
                }
            }
            let mut start = 0;
            for hops in [1, 11, 2, 5] {
                let end = start + hops * n;
                process_hops_heq_q31(&mut s, &x[start..end], hops, &mut actual[start..end])
                    .unwrap();
                start = end;
            }
            assert_eq!(actual, expected, "{rate} Hz / {bits} bits");
            if s.gain != 0.0 {
                assert_eq!((s.lag, s.hidx), (lag, idx));
                for (a, b) in s.ring0.iter().chain(&s.ring1).zip(rings.iter().flatten()) {
                    assert_eq!(a.to_bits(), b.to_bits());
                }
            }
        }
    }
}

#[test]
fn heq_wraps_match_single_steps_with_distinct_mirrors() {
    let x = signal(2 * 69);
    let init = signal(4 * RING + 2 * HIST);
    for rate in [32000, 44100, 48000, 88200, 96000, 176400, 192000] {
        let mut delay = [0; 7];
        assert_eq!(unsafe { dsee_heq_delays(rate, delay.as_mut_ptr()) }, 0);
        for pos in 0..21 {
            for lag in [0, 3, RING as i32 - delay[0] + 2, RING as i32 - 1] {
                // Deliberately do not assume the caller supplied matching
                // mirrors. Include partial groups after two dry wraps.
                let frames = 66 + (pos as usize % 4);
                let run = |step: usize| {
                    let mut history: Vec<_> = init.iter().map(|&v| v as f32).collect();
                    let mut out = vec![0; 2 * frames];
                    let (mut l, mut i) = (lag, pos);
                    let m = history.as_mut_ptr();
                    for start in (0..frames).step_by(step) {
                        unsafe {
                            dsee_heq(
                                m,
                                m.add(2 * RING),
                                m.add(4 * RING),
                                m.add(4 * RING + HIST),
                                &mut l,
                                &mut i,
                                delay.as_ptr(),
                                0.03125,
                                x[2 * start..].as_ptr(),
                                out[2 * start..].as_mut_ptr(),
                                step.min(frames - start) as i32,
                            );
                        }
                    }
                    (out, history, l, i)
                };
                let (a, ha, la, ia) = run(1);
                let (b, hb, lb, ib) = run(frames);
                assert_eq!((la, ia), (lb, ib));
                assert_eq!(a, b, "{rate} Hz, lag={lag}, pos={pos}");
                assert!(
                    ha.iter().zip(hb).all(|(x, y)| x.to_bits() == y.to_bits()),
                    "history: {rate} Hz, lag={lag}, pos={pos}"
                );
            }
        }
    }
}

#[test]
fn dry_blocks_match_sample_ring_and_saturate() {
    let mut s = open_session(&info(96000, 32, "flac"), 96000, "32", true).unwrap();
    assert_eq!(s.gain, 0.0);
    let mut x = signal(1024);
    for i in 0..256 {
        x[2 * i] = i32::MAX - i as i32;
        x[2 * i + 1] = i32::MIN + i as i32;
    }
    for delay in [4, 5, 6, 9, 10, 18, 20] {
        s.delay[6] = delay as i32;
        let (mut left, mut right) = (s.hist0.clone(), s.hist1.clone());
        let mut pos = s.hidx as usize;
        for frames in (0..=47).chain([512, 511, 3, 20]) {
            let input = &x[..2 * frames];
            let mut out = vec![0; input.len()];
            dry_delay_q31(&mut s, input, &mut out);
            for (src, dst) in input.chunks_exact(2).zip(out.chunks_exact(2)) {
                let tap = (pos + delay) % 21;
                left[pos] = src[0] as f32;
                right[pos] = src[1] as f32;
                assert_eq!(dst, [left[tap] as i32, right[tap] as i32]);
                pos = (pos + 20) % 21;
            }
            assert_eq!(s.hidx as usize, pos);
            assert_eq!(s.hist0, left);
            assert_eq!(s.hist1, right);
        }
    }
}

unsafe extern "C" {
    fn dsee_biquad_df1_section(buf: *mut f32, n: i32, c: *const f32, state: *mut f32);
    fn dsee_biquad_df1_soft(buf: *mut f32, n: i32, c: *const f32, state: *mut f32);
    fn dsee_biquad_df1_stereo(
        left: *mut f32,
        right: *mut f32,
        n: i32,
        c: *const f32,
        ls: *mut f32,
        rs: *mut f32,
    );
    fn dsee_biquad_df1_post(
        left: *mut f32,
        right: *mut f32,
        c: *const f32,
        ls: *mut f32,
        rs: *mut f32,
    );
    fn dsee_biquad_df1_bank(
        audio: *const *mut f32,
        delays: *const *mut f32,
        analysis: *const f32,
        side: *const f32,
    );
    fn dsee_f80_pipeline(mem: *mut u8, pcm: *mut f32, ni: i32, no: i32);
    fn dsx_band_gain_f80(mem: *mut u8, ctx: i32);
    fn dsx_synth_fir22(mem: *mut u8, coef: u32, meta: u32, src: u32, dst: u32);
    fn dsee_fir21(c: *const f32, stride: i32, input: *const f32, out: *mut f32);
    fn dsx_envelope_ms(
        mem: *mut u8,
        slots: i32,
        n: i32,
        coef: u32,
        state: u32,
        bias: f32,
        src: *const u32,
        dst: *const u32,
    );
    fn dsee_upsample(
        h: *const f32,
        n: i32,
        up: i32,
        x: *const f32,
        y: *mut f32,
        add: i32,
        count: i32,
    );
}

#[test]
fn df1_matches_software_including_fallback() {
    fn check(c: [f32; 4], state: [f32; 2], input: &[f32]) {
        let mut actual = input.to_vec();
        let mut expected = input.to_vec();
        let (mut a, mut b) = (state, state);
        unsafe {
            dsee_biquad_df1_section(
                actual.as_mut_ptr(),
                input.len() as i32,
                c.as_ptr(),
                a.as_mut_ptr(),
            );
            dsee_biquad_df1_soft(
                expected.as_mut_ptr(),
                input.len() as i32,
                c.as_ptr(),
                b.as_mut_ptr(),
            );
        }
        for (i, (x, y)) in actual
            .iter()
            .chain(&a)
            .zip(expected.iter().chain(&b))
            .enumerate()
        {
            assert_eq!(
                x.to_bits(),
                y.to_bits(),
                "index {i}, c={c:?}, state={state:?}"
            );
        }
    }
    // At 1.25, 2^-24 is exactly half an f32 step. Adding 2^-56 moves
    // the extended result above the tie, but binary64 loses that term.
    // Exercise both orders in w, then both feed-forward certificates in y.
    let half = 2.0f32.powi(-24);
    let tiny = 2.0f32.powi(-56);
    assert_eq!((1.25 + half as f64 + tiny as f64) as f32, 1.25);
    for sign in [-1.0, 1.0] {
        for exp in [-60, 0, 80] {
            let k = sign * 2.0f32.powi(exp);
            let input = [1.25 * k, -0.31 * k, 0.17 * k];
            let (h, t) = (half * k, tiny * k);
            check([0., 0., -1., -1.], [h, t], &input);
            check([0., 0., -1., -1.], [t, h], &input);
            check([1., 1., 0.015625, 0.], [h, t], &input);
            check([0.5, 1., 0.015625, 0.], [2. * h, t], &input);
        }
    }
    // First sample passes both checks with wf = 1.5; the next w is
    // 1.25 + half + tiny. Replay must start with the last verified delays.
    check(
        [0.5, 1., -0.5, -1.],
        [tiny, 2.0f32.powi(-30)],
        &[1.5, 0.5 + half, 0.3],
    );
    // Severe cancellation: (1.25 + 2^-56) - 1.25.
    check([0.5, 0.25, -1., 1.], [tiny, 1.25], &[1.25, 0.3]);
    for c in [[-1., 0., 0.25, 0.], [-2., 1., -1.4902555, 0.60385007]] {
        check(c, [-0., 0.], &[-0.]);
        check(c, [-0., -0.], &[0., -0., 0., -0.]);
        check(c, [0.125, 0.25], &[0.32, -0.51, 0., 0.4, 0.8]);
    }
    // First-order sections must preserve cancellation to +0, even if
    // the omitted c1*x2 would be negative zero or x2 is much larger.
    for sign in [-1., 1.] {
        check(
            [sign, -0., f32::from_bits(0.015625f32.to_bits() + 1), -0.],
            [-sign * 1.25, f32::MAX],
            &[1.25 - sign * 0.01953125, 0.37, 0.11],
        );
        check([sign, 0., -1., 0.], [tiny, -0.], &[1.25, 0.3]);
    }
    // Rounding across 1.0, signed zeros, gradual underflow and overflow.
    check([0.25, 0.75, 1.0, 0.0], [1.0e-30, 0.0], &[1.0, -0.0, 0.375]);
    check([0.87, 0.32, -0.93, 0.27], [1.4e-38, -9.9e-39], &[0.0; 256]);
    check(
        [0.5, 0.8, -1.1, 0.5],
        [0.0, -0.0],
        &[0.3, f32::MAX, f32::MAX, 0.0],
    );
    let dense = signal(1026);
    // Dense normal inputs exercise long verified prefixes, unlike the
    // arbitrary bit patterns below which usually force an early fallback.
    for c in [
        [-1., 0., -0.03050273, 0.],
        [1., 0., 0.42351815, 0.],
        [-2., 1., -1.4902555, 0.60385007],
        [1.2637508, 1., 0.7776924, 0.77038217],
    ] {
        for exp in [-120, -31, 0, 94] {
            let scale = 2.0f32.powi(exp);
            let sample = |i: usize| (dense[i] as f32 / 2147483648.) * scale;
            let state = [sample(1024), sample(1025)];
            let input: [f32; 1024] = std::array::from_fn(sample);
            check(c, state, &input);
        }
    }
    // Keep the independent random-pattern corpus stable.
    let mut seed = 173u32;
    let mut next = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed
    };
    for i in 0..4096 {
        let c = std::array::from_fn(|_| {
            f32::from_bits((next() & 0x807fffff) | ((122 + next() % 6) << 23))
        });
        let mask = [0xffff_ffff, 0x80ff_ffff, 0xbf7f_ffff, 0xff80_0000][i % 4];
        let mut sample = || f32::from_bits(next() & mask);
        let state = [sample(), sample()];
        let input: [f32; 32] = std::array::from_fn(|_| sample());
        check(c, state, &input);
    }
}

#[test]
fn stereo_df1_matches_two_soft_chains() {
    let x = signal(1024);
    let sample = |i: usize| x[i] as f32 * 2.0f32.powi(-31);
    let half = 2.0f32.powi(-24);
    let tiny = 2.0f32.powi(-56);
    for c in [
        [-1., 0., -0.03050273, 0.],
        [-2., 1., -1.4902555, 0.60385007],
        [1.2637508, 1., 0.7776924, 0.77038217],
        [0.5, 1., -0.5, -1.],
    ] {
        for lane in [0, 1] {
            for cut in [0, 1, 7, 63, 126, 128] {
                let mut l = std::array::from_fn::<_, 128, _>(sample);
                let mut r = std::array::from_fn::<_, 128, _>(|i| sample(128 + i));
                let mut ls = [0.137, -0.218];
                let mut rs = [0.341, 0.231];
                let (buf, state) = if lane == 0 {
                    (&mut l, &mut ls)
                } else {
                    (&mut r, &mut rs)
                };
                if cut == 0 {
                    // For the last coefficient set, the second sample is
                    // just over a half-step only in extended precision.
                    *state = [tiny, 2.0f32.powi(-30)];
                    buf[..2].copy_from_slice(&[1.5, 0.5 + half]);
                } else if cut < 128 {
                    // Force just one lane out of the common prefix.
                    buf[cut] = f32::MAX;
                }
                let (mut el, mut er, mut els, mut ers) = (l, r, ls, rs);
                unsafe {
                    dsee_biquad_df1_soft(el.as_mut_ptr(), 128, c.as_ptr(), els.as_mut_ptr());
                    dsee_biquad_df1_soft(er.as_mut_ptr(), 128, c.as_ptr(), ers.as_mut_ptr());
                    dsee_biquad_df1_stereo(
                        l.as_mut_ptr(),
                        r.as_mut_ptr(),
                        128,
                        c.as_ptr(),
                        ls.as_mut_ptr(),
                        rs.as_mut_ptr(),
                    );
                }
                assert_eq!(l.map(f32::to_bits), el.map(f32::to_bits));
                assert_eq!(r.map(f32::to_bits), er.map(f32::to_bits));
                assert_eq!(ls.map(f32::to_bits), els.map(f32::to_bits));
                assert_eq!(rs.map(f32::to_bits), ers.map(f32::to_bits));
            }
        }
    }
}

fn check_post(c: &[f32; 16], mut x: [[f32; 128]; 2], mut d: [[f32; 8]; 2]) -> [[f32; 8]; 2] {
    let (mut reference, mut history) = (x, d);
    let [l, r] = x.each_mut().map(|v| v.as_mut_ptr());
    let [ls, rs] = d.each_mut().map(|v| v.as_mut_ptr());
    unsafe {
        dsee_biquad_df1_post(l, r, c.as_ptr(), ls, rs);
        for ch in 0..2 {
            for (coef, delay) in c.chunks_exact(4).zip(history[ch].chunks_exact_mut(2)) {
                dsee_biquad_df1_soft(
                    reference[ch].as_mut_ptr(),
                    128,
                    coef.as_ptr(),
                    delay.as_mut_ptr(),
                );
            }
        }
    }
    for ch in 0..2 {
        assert_eq!(x[ch].map(f32::to_bits), reference[ch].map(f32::to_bits));
        assert_eq!(d[ch].map(f32::to_bits), history[ch].map(f32::to_bits));
    }
    d
}

#[test]
fn post_wavefront_matches_serial_ext80_at_span_boundaries() {
    let noise = signal(300);
    let sample = |i: usize| noise[i + 6] as f32 / 2147483648.;
    let audio: [[f32; 128]; 2] =
        std::array::from_fn(|k| std::array::from_fn(|i| sample(128 * k + i)));
    for level in 8..=15 {
        let mem = open_session_with_overrides(&info(48000, 16, "mp3"), 48000, "32", true, level, 1)
            .unwrap()
            .mem;
        let table = 84 + 4344; // POST reuses the analysis coefficients
        let start = u32::from_le_bytes(mem[table..table + 4].try_into().unwrap()) as usize;
        let c = std::array::from_fn(|j| {
            let p = start + 4 * j;
            f32::from_le_bytes(mem[p..p + 4].try_into().unwrap())
        });
        let warm = check_post(&c, audio, [[0.; 8]; 2]);
        check_post(&c, [[-0.; 128]; 2], warm);
        for ch in 0..2 {
            for i in [0, 1, 7, 8, 55, 56, 63, 64, 71, 72, 119, 120, 127] {
                let mut x = audio;
                x[ch][i] = 2.0f32.powi(127);
                check_post(&c, x, warm);
            }
            let mut x = audio;
            x[ch].fill(-0.);
            check_post(&c, x, warm);
        }
    }
}

#[test]
fn post_wavefront_replays_uncertain_suffix_in_dependency_order() {
    // Exact grid points repeatedly reject a lane, exhausting the local
    // repair budget. The other channel must still advance exactly once.
    let c = [
        -1., 0., -0.25, 0., 0.375, 1., -0.5, 0.125,
        0.625, 1., 0.25, 0.5, -0.75, 1., 0.5, 0.25,
    ];
    let noise = signal(128);
    for ch in 0..2 {
        for i in 0..128 {
            let mut x = [[0.375; 128]; 2];
            x[1 - ch] = std::array::from_fn(|j| noise[127 - j] as f32 / 2147483648.);
            x[ch][i..].fill(0.);
            x[ch][i] = f32::from_bits(1);
            check_post(&c, x, [[0.; 8]; 2]);
        }
    }
}

#[test]
fn analysis_bank_matches_four_soft_cascades() {
    let mem = open_session_with_overrides(&info(48000, 16, "mp3"), 48000, "32", true, 10, 1)
        .unwrap()
        .mem;
    let filters = [4344usize, 4328].map(|off| {
        let start = u32::from_le_bytes(mem[84 + off..88 + off].try_into().unwrap()) as usize;
        std::array::from_fn::<_, 16, _>(|j| {
            let pos = start + 4 * j;
            f32::from_le_bytes(mem[pos..pos + 4].try_into().unwrap())
        })
    });
    assert_ne!(filters[0], filters[1]);
    let x = signal(1024);
    let sample = |i: usize| x[i] as f32 / 2147483648.;
    for lane in 0..4 {
        for cut in [0, 1, 37, 96, 127, 128] {
            let mut audio: [[f32; 128]; 4] =
                std::array::from_fn(|k| std::array::from_fn(|i| sample(128 * k + i + 6)));
            let mut delays: [[f32; 8]; 4] =
                std::array::from_fn(|k| std::array::from_fn(|i| sample(600 + 8 * k + i)));
            if cut < 128 {
                // Outside the common certificate, but still a finite input.
                audio[lane][cut] = 2.0f32.powi(127);
            }
            if cut == 0 {
                audio[lane][1..3].copy_from_slice(&[-0., f32::from_bits(1)]);
                delays[lane][2..4].copy_from_slice(&[-0., -f32::from_bits(1)]);
            }
            let (mut expected, mut hist) = (audio, delays);
            let buffers = audio.each_mut().map(|v| v.as_mut_ptr());
            let states = delays.each_mut().map(|v| v.as_mut_ptr());
            unsafe {
                dsee_biquad_df1_bank(
                    buffers.as_ptr(),
                    states.as_ptr(),
                    filters[0].as_ptr(),
                    filters[1].as_ptr(),
                );
                for k in 0..4 {
                    for (c, d) in filters[k / 2]
                        .chunks_exact(4)
                        .zip(hist[k].chunks_exact_mut(2))
                    {
                        dsee_biquad_df1_soft(
                            expected[k].as_mut_ptr(),
                            128,
                            c.as_ptr(),
                            d.as_mut_ptr(),
                        );
                    }
                }
            }
            for k in 0..4 {
                assert_eq!(
                    audio[k].map(f32::to_bits),
                    expected[k].map(f32::to_bits),
                    "lane {lane}, cut {cut}, output {k}"
                );
                assert_eq!(
                    delays[k].map(f32::to_bits),
                    hist[k].map(f32::to_bits),
                    "lane {lane}, cut {cut}, delay {k}"
                );
            }
        }
    }
}

#[test]
fn df1_half_step_replays_in_every_lane() {
    // The low 32 bits of w alone reject this rounded midpoint. A reduction
    // that checks only the sign bit of each f64 lane misses it.
    let mut coef = [0f32; 16];
    coef[0] = 0.37; // keep the feed-forward sum away from a midpoint
    coef[2..4].copy_from_slice(&[-1., -1.]);
    for lane in 0..4 {
        let mut x = [[0.375f32; 128]; 4];
        let mut d = [[0f32; 8]; 4];
        for k in 0..4 {
            d[k][0] = 0.389;
            d[k][1] = 0.11;
        }
        x[lane][0] = 1.25;
        d[lane][0] = 2.0f32.powi(-24);
        d[lane][1] = 2.0f32.powi(-56);
        let audio = x.each_mut().map(|v| v.as_mut_ptr());
        let states = d.each_mut().map(|v| v.as_mut_ptr());
        unsafe {
            dsee_biquad_df1_bank(
                audio.as_ptr(),
                states.as_ptr(),
                coef.as_ptr(),
                coef.as_ptr(),
            )
        };
        assert_eq!(x[lane][0].to_bits(), 1.25f32.to_bits() + 1);
    }
}

fn check_df1_bank(
    coef: [f32; 16],
    mut x: [[f32; 128]; 4],
    mut d: [[f32; 8]; 4],
) -> [[f32; 128]; 4] {
    let (mut expected, mut hist) = (x, d);
    let audio = x.each_mut().map(|v| v.as_mut_ptr());
    let states = d.each_mut().map(|v| v.as_mut_ptr());
    unsafe {
        dsee_biquad_df1_bank(
            audio.as_ptr(),
            states.as_ptr(),
            coef.as_ptr(),
            coef.as_ptr(),
        );
        for k in 0..4 {
            for (c, delay) in coef.chunks_exact(4).zip(hist[k].chunks_exact_mut(2)) {
                dsee_biquad_df1_soft(
                    expected[k].as_mut_ptr(),
                    128,
                    c.as_ptr(),
                    delay.as_mut_ptr(),
                );
            }
        }
    }
    for k in 0..4 {
        assert_eq!(x[k].map(f32::to_bits), expected[k].map(f32::to_bits));
        assert_eq!(d[k].map(f32::to_bits), hist[k].map(f32::to_bits));
    }
    x
}

#[test]
fn df1_first_order_fma_needs_a_midpoint_witness() {
    // The exact product is 2^-24 - 2^-70. Direct RN24 stays below
    // halfway, but RN64 first reaches the tie and RN24 then rounds up.
    let lower = f32::from_bits(1.25f32.to_bits() + 1);
    let factor = 1. + f32::EPSILON;
    let prev = (1. - f32::EPSILON) * 2f32.powi(-24);
    assert_eq!(factor.mul_add(prev, lower), lower);
    let mut coef = [0f32; 16];
    coef[..4].copy_from_slice(&[1., 0., -factor, 0.]);
    for lane in 0..4 {
        let mut x = [[0.375; 128]; 4];
        let mut d = [[0.; 8]; 4];
        for delay in &mut d {
            delay[0] = 0.389;
        }
        x[lane][0] = lower;
        d[lane][0] = prev;
        let y = check_df1_bank(coef, x, d);
        assert_eq!(y[lane][0].to_bits(), lower.to_bits() + 1);
    }
}

#[test]
fn df1_first_order_checks_each_output_power_separately() {
    let mut coef = [0f32; 16];
    coef[..4].copy_from_slice(&[1., 0., 2f32.powi(24), 0.]);
    for lane in 0..4 {
        let mut x = [[0.; 128]; 4];
        let mut d = [[0.; 8]; 4];
        for k in 0..4 {
            // Only the selected lane rounds across a binade in the
            // software normalizer. The second sample clears the delay.
            d[k][0] = -2f32.powi(-70);
            x[k][0] = if lane == k { 1. } else { 0.375 };
            x[k][1] = x[k][0] * coef[2];
        }
        check_df1_bank(coef, x, d);
    }
}

#[test]
fn df1_one_double_ulp_from_midpoint_still_needs_replay() {
    // U = 2^-53, m = 1 - 3*2^-25. First sum 1 + U + 2^-76
    // rounds to 1 + 2U in binary64 and 1 + U in extended precision.
    // 139 * 5793571 = 3*2^28 + 1, so the second sum gives m+U vs m.
    // RN24(m) goes down to even, whereas RN24(m+U) goes up.
    let mut coef = [0f32; 16];
    coef[..4].copy_from_slice(&[0., 0., -1., 139. / 256.]);
    let mut x = [[0.375; 128]; 4];
    let mut d = [[0.; 8]; 4];
    for k in 0..4 {
        let sign = if k < 2 { 1. } else { -1. };
        x[k][0] = sign;
        d[k][0] = sign * (1. + f32::EPSILON) * 2f32.powi(-53);
        d[k][1] = sign * 5793571. * 2f32.powi(-45);
    }
    let naive = (1. + d[0][0] as f64) - coef[3] as f64 * d[0][1] as f64;
    assert_eq!((naive as f32).to_bits(), 1f32.to_bits() - 1);
    let y = check_df1_bank(coef, x, d);
    assert_eq!(y[0][0].to_bits(), 1f32.to_bits() - 2);
}

#[test]
fn df1_cancellation_on_adjacent_lattice_points() {
    let mut coef = [0f32; 16];
    coef[..4].copy_from_slice(&[0., 0., -(1. + f32::EPSILON), 1.]);
    for gap in 6..=27 {
        // Before cancellation the spacing is 2^-52. The last product
        // term j * 2^(-46-gap) places z exactly one such step either
        // side of a binary32 midpoint, even at the largest useful gap.
        let v = 2f32.powi(-gap);
        let mut x = [[0.375; 128]; 4];
        let mut d = [[0.; 8]; 4];
        for k in 0..4 {
            let sign = if k < 2 { 1. } else { -1. };
            let j = if k % 2 == 0 { -1. } else { 1. } * 2f32.powi(gap - 6);
            x[k][0] = sign;
            d[k][0] = sign * (1.5 + j * f32::EPSILON) * v;
            d[k][1] = sign;
        }
        check_df1_bank(coef, x, d);
    }
}

#[test]
fn df1_cancellation_onto_midpoint() {
    let mut coef = [0f32; 16];
    coef[..4].copy_from_slice(&[0., 0., -(1. + f32::EPSILON), 1.]);
    for gap in 10..=14 {
        let v = 2f32.powi(-gap);
        let mut x = [[0.375; 128]; 4];
        let mut d = [[0.; 8]; 4];
        for k in 0..4 {
            // (1 + v + v*2^-24 + delta) - 1: delta starts at v*2^-47.
            // Both perturbations vanish in binary64 but decide the tie.
            let sign = if k < 2 { 1. } else { -1. };
            x[k][0] = sign * (1. + v);
            d[k][0] = sign * v * 2f32.powi(-24);
            d[k][1] = sign;
            if k % 2 == 1 {
                d[k][0] = f32::from_bits(d[k][0].to_bits() + 4);
            }
            let mut buf = x[k];
            let mut state = d[k];
            unsafe {
                dsee_biquad_df1_section(buf.as_mut_ptr(), 128, coef.as_ptr(), state.as_mut_ptr());
            }
            assert_eq!(buf[0].abs().to_bits(), v.to_bits() + 1);
        }
        let y = check_df1_bank(coef, x, d);
        assert_eq!(y[0][0].to_bits(), v.to_bits() + 1);
    }
}

#[test]
fn df1_local_repair_keeps_output_and_feedback_independent() {
    let mut coef = [0f32; 16];
    coef[..4].copy_from_slice(&[1., 1., -0.125, -1.]);
    for lane in 0..4 {
        let mut x = [[0.375f32; 128]; 4];
        let mut d = [[0f32; 8]; 4];
        for k in 0..4 {
            d[k][..2].copy_from_slice(&[0.389, 0.11]);
        }
        // w = 1.25 + 2^-27 + 2^-56 rounds safely to wf = 1.25.
        // Only y is ambiguous: f64 loses the 2^-56 above a halfway value.
        x[lane][0] = 1.25;
        d[lane][..2].copy_from_slice(&[2f32.powi(-24), 2f32.powi(-56)]);
        // Another lane hits the halfway case in w itself in the same step.
        let other = (lane + 1) % 4;
        x[other][0] = 1.25;
        d[other][..2].copy_from_slice(&[2f32.powi(-21), 2f32.powi(-56)]);
        let y = check_df1_bank(coef, x, d);
        assert_eq!(y[lane][0].to_bits(), 1.25f32.to_bits() + 1);
    }
}

#[test]
fn f80_zero_taps_can_change_a_negative_zero() {
    const C: usize = 84;
    let mut mem = open_session_with_overrides(&info(48000, 16, "mp3"), 96000, "32", true, 10, 2)
        .unwrap()
        .mem;
    let table = |j: usize| u32::from_le_bytes(mem[C + j..C + j + 4].try_into().unwrap()) as usize;
    let (src, win) = (table(18924), table(18928));
    mem[C + 19324..C + 19328].copy_from_slice(&2u32.to_le_bytes()); // bypass: mid = 0 + src
    mem[src..src + 400].fill(0);
    mem[src..src + 4].copy_from_slice(&0.25f32.to_le_bytes());
    for flip in [false, true] {
        for x in mem[win..win + 157 * 4].chunks_exact_mut(4) {
            x.copy_from_slice(&(-0.0f32).to_le_bytes());
        }
        // The center product underflows to -0. All later terms are -0
        // except for a possible +0 on the first omitted tap, j=12.
        mem[win + 24 * 4..win + 25 * 4].copy_from_slice(&(-f32::from_bits(1)).to_le_bytes());
        if flip {
            mem[win + 12 * 4..win + 13 * 4].fill(0);
        }
        unsafe { dsx_band_gain_f80(mem.as_mut_ptr(), C as i32) };
        for pos in [C + 1392, C + 3556] {
            let expected = if flip { 0.0f32 } else { -0.0f32 };
            assert_eq!(&mem[pos..pos + 4], &expected.to_le_bytes());
        }
    }
}

#[test]
fn f80_short_window_checks_the_zero_suffix() {
    const C: usize = 84;
    let mut mem = open_session_with_overrides(&info(48000, 16, "mp3"), 96000, "32", true, 10, 2)
        .unwrap()
        .mem;
    let table = |j: usize| u32::from_le_bytes(mem[C + j..C + j + 4].try_into().unwrap()) as usize;
    let (src, win) = (table(18924), table(18928));
    mem[C + 19324..C + 19328].copy_from_slice(&2u32.to_le_bytes());
    mem[src..src + 400].fill(0);
    mem[src..src + 4].copy_from_slice(&0.25f32.to_le_bytes());
    mem[src + 44..src + 48].copy_from_slice(&0.5f32.to_le_bytes());
    mem[win..win + 157 * 4].fill(0);
    // Tap 11 reads win[i + 13]. Moving the last nonzero window word by
    // one makes the first supposedly silent output nonzero.
    for last in [108, 109, 121] {
        mem[win + 4 * last..win + 4 * last + 4].copy_from_slice(&0.25f32.to_le_bytes());
        unsafe { dsx_band_gain_f80(mem.as_mut_ptr(), C as i32) };
        for pos in [C + 1392, C + 3556] {
            for i in 95..109 {
                let expected = if i + 13 == last {
                    0.125f32
                } else if i + 24 == last {
                    0.0625
                } else {
                    0.
                };
                assert_eq!(&mem[pos + i * 4..pos + i * 4 + 4], &expected.to_le_bytes());
            }
        }
        mem[win + 4 * last..win + 4 * last + 4].fill(0);
    }
}

#[test]
fn f80_channel_reuse_requires_the_corresponding_history() {
    const RIGHT_FIR: usize = 84 + 956 + 2164 + 4;
    for up in [2, 4] {
        let mut a =
            open_session_with_overrides(&info(48000, 16, "flac"), 48000 * up, "32", true, 16, up)
                .unwrap()
                .mem;
        let fir = u32::from_le_bytes(a[RIGHT_FIR..RIGHT_FIR + 4].try_into().unwrap()) as usize;
        // Relocate only the right AGC table to force independent processing.
        let mut b = a.clone();
        let extra = b.len();
        b.extend_from_within(fir..fir + 44);
        let data = signal(8 * 256);
        for (step, block) in data.chunks_exact(256).enumerate() {
            let mut x = vec![0f32; 256 * up as usize];
            for (frame, pair) in x.chunks_exact_mut(2).zip(block.chunks_exact(2)) {
                frame[0] = pair[0] as f32 / 2147483648.;
                frame[1] = if step == 2 || step == 6 {
                    pair[1] as f32 / 2147483648.
                } else {
                    frame[0]
                };
            }
            // Identical new samples need not imply identical filter delays.
            if step == 5 {
                for m in [&mut a, &mut b] {
                    m[RIGHT_FIR + 4..RIGHT_FIR + 8].copy_from_slice(&0.25f32.to_le_bytes());
                }
            }
            let mut y = x.clone();
            b[RIGHT_FIR..RIGHT_FIR + 4].copy_from_slice(&(extra as u32).to_le_bytes());
            unsafe {
                dsee_f80_pipeline(a.as_mut_ptr(), x.as_mut_ptr(), 128, 128 * up);
                dsee_f80_pipeline(b.as_mut_ptr(), y.as_mut_ptr(), 128, 128 * up);
            }
            b.copy_within(extra..extra + 44, fir);
            b[RIGHT_FIR..RIGHT_FIR + 4].copy_from_slice(&(fir as u32).to_le_bytes());
            assert!(
                x.iter().zip(&y).all(|(l, r)| l.to_bits() == r.to_bits()),
                "PCM {up}x, step {step}"
            );
            assert!(a == b[..extra], "state {up}x, step {step}");
        }
    }
}

#[test]
fn f80_shared_window_matches_independent_channels() {
    const C: usize = 84;
    const MID: usize = C + 19100;
    for (up, count) in [(2, 109), (4, 189)] {
        let orig =
            open_session_with_overrides(&info(44100, 16, "mp3"), 44100 * up, "32", true, 10, up)
                .unwrap()
                .mem;
        let offset = u32::from_le_bytes(orig[C + 19300..C + 19304].try_into().unwrap()) as usize;
        for (path, equal) in [(0u32, true), (0, false), (2, true)] {
            let mut a = orig.clone();
            a[C + 19324..C + 19328].copy_from_slice(&path.to_le_bytes());
            for k in 0..2 {
                let start = C + 4 * (offset + 241) + 2164 * k;
                let energy = if equal || k == 0 {
                    [0.25f32, 0.03125, 0.002]
                } else {
                    [0.05, 0.2, 0.0001]
                };
                for (dst, v) in a[start..start + 12].chunks_exact_mut(4).zip(energy) {
                    dst.copy_from_slice(&v.to_le_bytes());
                }
            }
            // Relocating just the outputs selects the old two-filter path.
            let mut b = a.clone();
            for (j, out) in [(18960, 32000u32), (18968, 34000u32)] {
                b[C + j..C + j + 4].copy_from_slice(&out.to_le_bytes());
            }
            for m in [&mut a, &mut b] {
                unsafe { dsx_band_gain_f80(m.as_mut_ptr(), C as i32) };
            }
            assert_eq!(a[MID..MID + 100] == a[MID + 100..MID + 200], equal);
            assert_eq!(&a[MID..MID + 200], &b[MID..MID + 200]);
            for (dst, reference) in [(C + 1392, 32000), (C + 3556, 34000)] {
                assert_eq!(
                    &a[dst..dst + 4 * count],
                    &b[reference..reference + 4 * count]
                );
            }
        }
    }
}

#[test]
fn synth_fir_keeps_eight_position_mix_and_tap_order() {
    let data = signal(1024);
    for block in data.chunks_exact(256) {
        let mut m = [0f32; 384];
        for (v, x) in m.iter_mut().zip(block) {
            *v = *x as f32 / 2147483648.;
        }
        // src: 0..168, taps: 168..210, mix: 210..226, header: 226..228.
        m[226] = f32::from_bits(210 * 4);
        m[227] = f32::from_bits(4);
        unsafe { dsx_synth_fir22(m.as_mut_ptr().cast(), 168 * 4, 226 * 4, 0, 256 * 4) };
        for i in 0..128 {
            let x = &m[i..i + 41];
            let mut lo = x[20] * m[168];
            let mut hi = x[20] * m[169];
            for t in 1..=20 {
                let pair = if t == 1 || t == 11 {
                    x[20 - t] + x[20 + t]
                } else {
                    x[20 + t] + x[20 - t]
                };
                lo = m[168 + 2 * t].mul_add(pair, lo);
                hi = m[169 + 2 * t].mul_add(pair, hi);
            }
            let expected = m[218 + i % 8] * hi + m[210 + i % 8] * lo;
            assert_eq!(m[256 + i].to_bits(), expected.to_bits(), "position {i}");
        }
    }
}

#[test]
fn fir21_stride4_keeps_each_rounding() {
    let samples = signal(156 * 64);
    for block in samples.chunks_exact(156) {
        let x: [f32; 145] = std::array::from_fn(|i| {
            let v = block[i] as f32 / 2147483648.;
            match i % 11 {
                0 => -0.,
                1 => v * 2.0f32.powi(-55),
                2 => v * 2.0f32.powi(-127),
                _ => v,
            }
        });
        let c: [f32; 11] = std::array::from_fn(|i| block[145 + i] as f32 / 2147483648.);
        let mut out = [0.; 32];
        unsafe { dsee_fir21(c.as_ptr(), 4, x.as_ptr(), out.as_mut_ptr()) };
        for (k, y) in out.into_iter().enumerate() {
            let r = 4 * k + 10;
            let mut acc = c[0] * x[r];
            for t in 1..=10 {
                let pair = x[r - t] as f64 + x[r + t] as f64;
                acc = (pair * c[t] as f64 + acc as f64) as f32;
            }
            assert_eq!(y.to_bits(), acc.to_bits());
        }
    }
}

#[test]
fn envelope_independent_warm_histories() {
    let mut a = open_session(&info(44100, 16, "mp3"), 44100, "24", true)
        .unwrap()
        .mem;
    let offsets = [84u32 + 208, 84 + 2372];
    const STATE: usize = 84 + 18744;
    for (start, n) in [(STATE + 7 * 4, 20), (292, 128), (2456, 128)] {
        for (i, v) in signal(2 * n).into_iter().skip(n).enumerate() {
            let j = start + i * 4;
            a[j..j + 4].copy_from_slice(&(v as f32 / 2147483648.).to_le_bytes());
        }
    }
    // Relocating just the state selects the original shift-register loop.
    let mut b = a.clone();
    let alt = 32000;
    b.copy_within(STATE..STATE + 136, alt);
    for (m, st) in [(&mut a, STATE), (&mut b, alt)] {
        unsafe {
            dsx_envelope_ms(
                m.as_mut_ptr(),
                2,
                128,
                84 + 18660,
                st as u32,
                -0.37,
                offsets.as_ptr(),
                offsets.as_ptr(),
            );
        }
    }
    assert_eq!(&a[STATE..STATE + 136], &b[alt..alt + 136]);
    for start in offsets.map(|v| v as usize) {
        assert_eq!(&a[start..start + 512], &b[start..start + 512]);
    }
}

#[test]
fn low_phase_widening_preserves_each_group_and_boundary() {
    let values = signal(1024);
    let sample = |i: usize| match i % 13 {
        0 => -0.,
        1 => 0.,
        2 => f32::from_bits(1),
        3 => -f32::MIN_POSITIVE,
        4 => f32::from_bits(0x3f800001),
        5 => 2.0f32.powi(-24),
        _ => values[i] as f32 * 2.0f32.powi(-31),
    };
    for (up, n) in [(2, 16), (4, 12)] {
        for offset in 0..13 {
            let h: Vec<_> = (0..=up * n).map(|i| sample(200 + i + offset)).collect();
            let mut x: Vec<_> = (0..128 + 2 * n).map(|i| sample(i + offset)).collect();
            x[0] = -0.75;
            *x.last_mut().unwrap() = 0.875;
            for add in [0, 1] {
                let mut y: Vec<_> = (0..128 * up).map(|i| sample(400 + i)).collect();
                let mut reference = y.clone();
                unsafe {
                    dsee_upsample(h.as_ptr(), n as i32, up as i32, x.as_ptr(),
                                  y.as_mut_ptr(), add, 128);
                    for (t, group) in reference.chunks_exact_mut(up).enumerate() {
                        dsee_upsample(h.as_ptr(), n as i32, up as i32, x[t..].as_ptr(),
                                      group.as_mut_ptr(), add, 1);
                    }
                }
                assert!(y.iter().zip(reference).all(|(a, b)| a.to_bits() == b.to_bits()));
            }
        }
    }
}

#[test]
fn upsample_phase_order() {
    // For the low branch a one-iteration call forces the scalar fallback.
    // For the high branch spell out each original scalar fused MAC.
    let samples = signal(1024);
    let v: Vec<_> = samples.iter().map(|&x| x as f32 / 2147483648.0).collect();
    for (up, n) in [(2, 16), (4, 12), (8, 14), (16, 12), (8, 2), (16, 2)] {
        let count = if up <= 4 { 128 } else { 32 };
        let h = &v[..up * n + 1];
        let x = &v[200..200 + count + 2 * n];
        for add in [0, 1] {
            let mut actual = v[400..400 + count * up].to_vec();
            let mut expected = actual.clone();
            unsafe {
                dsee_upsample(
                    h.as_ptr(),
                    n as i32,
                    up as i32,
                    x.as_ptr(),
                    actual.as_mut_ptr(),
                    add,
                    count as i32,
                );
            }
            for (t, group) in expected.chunks_exact_mut(up).enumerate() {
                if up <= 4 {
                    unsafe {
                        dsee_upsample(
                            h.as_ptr(),
                            n as i32,
                            up as i32,
                            x[t..].as_ptr(),
                            group.as_mut_ptr(),
                            add,
                            1,
                        );
                    }
                    continue;
                }
                let k = n + t;
                for (r, dst) in group.iter_mut().enumerate() {
                    let mut a = h[r] * x[k];
                    for q in 0..n {
                        a = h[(q + 1) * up - r].mul_add(x[k + 1 + q], a);
                        if q + 1 < n || r == 0 {
                            a = h[(q + 1) * up + r].mul_add(x[k - q - 1], a);
                        }
                    }
                    let scaled = up as f32 * a;
                    *dst = if add == 0 { scaled } else { *dst + scaled };
                }
            }
            for (i, (a, b)) in actual.iter().zip(&expected).enumerate() {
                assert_eq!(a.to_bits(), b.to_bits(), "S={up}, N={n}, add={add}, i={i}");
            }
        }
    }
}

unsafe extern "C" {
    fn dsx_energy_tap22(mem: *mut u8, coef: u32, buf: u32, out: u32, nout: i32);
    fn dsx_energy_f80(c: *const f32, buf: *const f32, out: *mut f32);
    fn dsx_energy4(c: *const f32, buf: *const f32, out: *mut f32);
    fn dsx_energy16(buf: *const f32, out: *mut f32);
    fn dsx_input_decode(mem: *mut u8, ctx: i32);
}

#[test]
fn f76_energy_keeps_decimation_and_sum_order() {
    let data = signal((84 + 161) * 32);
    for block in data.chunks_exact(84 + 161) {
        for scale in [1.0, 2.0f32.powi(-70), 2.0f32.powi(46)] {
            let mut m = [0f32; 250];
            for (i, (v, &q)) in m.iter_mut().zip(block).enumerate() {
                *v = q as f32 / 2147483648.0 * if i < 84 { 1.0 } else { scale };
            }
            let (c, x) = m.split_at(84);
            let mut e = [0f32; 5];
            for r in (20..=140).step_by(8) {
                let mut a: [f32; 4] = std::array::from_fn(|j| c[j] * x[r]);
                for t in 1..=20 {
                    let pair = if t == 1 || t == 11 {
                        x[r - t] + x[r + t]
                    } else {
                        x[r + t] + x[r - t]
                    };
                    for j in 0..4 {
                        a[j] = c[4 * t + j].mul_add(pair, a[j]);
                    }
                }
                for j in 0..4 {
                    e[j] = a[j].mul_add(a[j], e[j]);
                }
                let sum = ((a[0] + a[1]) + a[2]) + a[3];
                e[4] = sum.mul_add(sum, e[4]);
            }
            for n in [4, 5] {
                m[249] = -0.0;
                unsafe { dsx_energy_tap22(m.as_mut_ptr().cast(), 0, 84 * 4, 245 * 4, n) };
                for j in 0..n as usize {
                    assert_eq!(m[245 + j].to_bits(), (e[j] * 0.5).to_bits());
                }
                if n == 4 {
                    assert_eq!(m[249].to_bits(), (-0.0f32).to_bits());
                }
            }
        }
    }
}

#[test]
fn f80_energy_matches_original_stages() {
    let data: Vec<_> = signal(44 + 160)
        .into_iter()
        .map(|v| v as f32 / 2147483648.)
        .collect();
    let (c, buf) = data.split_at(44);
    for scale in [1.0, 2.0f32.powi(-68), 2.0f32.powi(46)] {
        // Include the case where the fifth store feeds energy16's first sample.
        for offset in [148, 16] {
            let mut actual: Vec<_> = buf.iter().map(|x| x * scale).collect();
            let mut expected = actual.clone();
            unsafe {
                let dst = expected.as_mut_ptr().add(offset);
                dsx_energy4(c.as_ptr(), expected.as_ptr(), dst);
                dsx_energy16(expected.as_ptr().add(20), dst.add(4));
                let dst = actual.as_mut_ptr().add(offset);
                dsx_energy_f80(c.as_ptr(), actual.as_ptr(), dst);
            }
            for (a, b) in actual.iter().zip(expected) {
                assert_eq!(a.to_bits(), b.to_bits());
            }
        }
    }
}

#[test]
fn f80_noise_matches_interleaved_recurrence() {
    // Unity gain makes every generated sample observable after decoding.
    const SLOT: usize = 2164 / 4;
    let mut mem = vec![0u32; 19312 / 4];
    mem[18908 / 4] = 2;
    mem[19308 / 4] = 1f32.to_bits();
    for ch in 0..2 {
        mem[(0x560 - 388) / 4 + ch * SLOT] = 1f32.to_bits();
    }
    for mut seed in [0u32, 1, 0x80000000, 0x7157dbee, u32::MAX] {
        mem[19304 / 4] = seed;
        for _ in 0..64 {
            unsafe { dsx_input_decode(mem.as_mut_ptr().cast(), 0) };
            for step in 0..32 {
                for ch in 0..2 {
                    seed = 1103515245u32.wrapping_mul(seed).wrapping_add(12345);
                    let r = ((seed >> 16) & 0x7fff) as f64;
                    let expected = ((r * 2. - 32768.) / 32768.) as f32;
                    assert_eq!(mem[0x4d0 / 4 + ch * SLOT + 4 + step], expected.to_bits());
                }
            }
            assert_eq!(mem[19304 / 4], seed);
        }
    }
}

#[test]
fn frame_q31_rounding_and_saturation() {
    // With both DSX stages disabled the frame path only normalizes and
    // quantizes. Include the last partial SIMD group and both clip limits.
    let mut mem = vec![0u32; 32];
    let mut x = signal(1022);
    for i in 0..256 {
        x[2 * i] = i32::MAX - i as i32;
        x[2 * i + 1] = i32::MIN + i as i32;
    }
    let mut y = vec![0f32; x.len()];
    let n = x.len() as i32;
    unsafe {
        dsee_frame(
            mem.as_mut_ptr().cast(),
            x.as_ptr(),
            n,
            n,
            n / 2,
            n / 2,
            y.as_mut_ptr(),
        );
    }
    for (input, actual) in x.into_iter().zip(y) {
        let normalized = (input as f64 / 2147483648.) as f32;
        let q = (normalized as f64 * 2147483648.).clamp(-2147483648., 2147483520.) as i32;
        assert_eq!(
            actual.to_bits(),
            ((q as f64 / 2147483648.) as f32).to_bits()
        );
    }
}

#[test]
fn dsx_file_sink_matches_float_repack_and_state() {
    for (rate, up, level) in [
        (44100, 1, 10),
        (48000, 2, 16),
        (44100, 4, 8),
        (48000, 4, 16),
        (96000, 2, 16),
    ] {
        let src = info(rate, 16, "mp3");
        let open = || open_session_with_overrides(&src, rate * up, "32", true, level, up).unwrap();
        let (mut a, mut b) = (open(), open());
        assert!(a.cfg.f76 != 0 || a.cfg.f80 != 0);
        let mut x = signal(37 * a.n_in);
        x[a.n_in..3 * a.n_in].fill(0);
        x[3 * a.n_in..4 * a.n_in].fill(i32::MAX);
        let mut f = vec![0.; 37 * a.n_out];
        let mut q = vec![0; f.len()];
        process_hops(&mut a, &x, 37, &mut f).unwrap();
        let (ni, no) = (b.n_in, b.n_out);
        for (input, out) in x.chunks(7 * ni).zip(q.chunks_mut(7 * no)) {
            process_file_hops(&mut b, input, input.len() / ni, out).unwrap();
        }
        assert!(q.iter().copied().eq(f.into_iter().map(wav::to_q31)));
        assert!(a.mem == b.mem);
        assert_eq!((a.lag, a.hidx), (b.lag, b.hidx));
        for (l, r) in [
            (a.ring0, b.ring0),
            (a.ring1, b.ring1),
            (a.hist0, b.hist0),
            (a.hist1, b.hist1),
        ] {
            assert!(l.iter().zip(r).all(|(x, y)| x.to_bits() == y.to_bits()));
        }
    }
}

#[test]
fn parallel_files_keep_independent_settings_and_history() {
    fn render(up: i32, level: i32) -> Vec<u32> {
        let src = info(48000, 16, "mp3");
        let mut s = open_session_with_overrides(&src, 48000 * up, "24", true, level, up).unwrap();
        assert_eq!(s.cfg.f76 != 0, level < 16);
        assert_eq!(s.cfg.f80 != 0, up > 1);
        let x = signal(13 * s.n_in);
        let mut y = vec![0.; 13 * s.n_out];
        process_hops(&mut s, &x, 13, &mut y).unwrap();
        y.into_iter().map(f32::to_bits).collect()
    }
    std::thread::scope(|scope| {
        for (up, level) in [(1, 10), (2, 16), (4, 8), (4, 16)] {
            let reference = render(up, level);
            scope.spawn(move || {
                for _ in 0..8 {
                    assert_eq!(render(up, level), reference);
                }
            });
        }
    });
}

#[test]
fn dsp_bits_and_tail() {
    // FNV-1a of the little-endian f32 words from the pre-optimization C kernel
    // with only the MC initialization, HEQ and dB precision fixes applied.
    let mut x = signal(20 * 256 + 254);
    x[3072..].fill(0);
    for (codec, factor, golden) in [
        ("mp3", 1, 0xf5b8d85236d467f8),
        ("mp3", 2, 0xe5daa778a9734ea3),
        ("mp3", 4, 0x0f6a82d7b2c45e1f),
        ("flac", 4, 0x4b6f710bccc7d1f9),
    ] {
        let src = info(44100, 16, codec);
        let (y, report) = process_pcm(&src, &x, 44100 * factor, "32", true).unwrap();
        assert_eq!(report.hops, 20);
        assert_eq!(y.len(), 20 * 256 * factor as usize);
        let hash = y
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .fold(0xcbf29ce484222325u64, |h, b| {
                (h ^ b as u64).wrapping_mul(0x100000001b3)
            });
        assert_eq!(hash, golden, "{codec} {factor}x");
        let mut s = open_session(&src, 44100 * factor, "32", true).unwrap();
        let (ni, no) = (s.n_in, s.n_out);
        let mut out = vec![f32::NAN; no];
        for (input, expected) in x.chunks_exact(ni).zip(y.chunks_exact(no)) {
            process_hops(&mut s, input, 1, &mut out).unwrap();
            assert!(out
                .iter()
                .zip(expected)
                .all(|(a, b)| a.to_bits() == b.to_bits()));
        }
    }
}

#[test]
fn envelope_warmup() {
    // MC 44.1 kHz snapshot, without needing the external audio files.
    let mut s = open_session(&info(44100, 16, "mp3"), 44100, "24", true).unwrap();
    let word = |mem: &[u8], i: usize| u32::from_le_bytes(mem[i..i + 4].try_into().unwrap());
    assert_eq!(word(&s.mem, 18832), 797579176); // squared amplitude floors
    assert_eq!(word(&s.mem, 18840), 841731190);
    assert_eq!(word(&s.mem, 18960), 132300);
    assert_eq!(word(&s.mem, 18940), 0.99999374f32.to_bits());
    assert_eq!(word(&s.mem, 18944), 0.99998426f32.to_bits());
    // Jump to the last hop before the threshold; switch on the next hop.
    s.mem[18828..18832].copy_from_slice(&132224u32.to_le_bytes());
    let x = vec![0; s.n_in];
    let mut y = vec![0.; s.n_out];
    process_hops(&mut s, &x, 1, &mut y).unwrap();
    assert_eq!(word(&s.mem, 18828), 132352);
    assert_ne!(word(&s.mem, 18940), word(&s.mem, 18944));
    process_hops(&mut s, &x, 1, &mut y).unwrap();
    assert_eq!(word(&s.mem, 18940), word(&s.mem, 18944));
    assert_eq!(word(&s.mem, 18948), word(&s.mem, 18952));
}

fn fixtures() -> PathBuf {
    std::env::var_os("DSEE_MC_FIXTURES")
        .expect("set DSEE_MC_FIXTURES to the parent of live_frame and test")
        .into()
}

fn read_words(path: impl AsRef<Path>) -> Vec<i32> {
    let bytes = fs::read(path).unwrap();
    assert_eq!(bytes.len() % 4, 0);
    bytes
        .chunks_exact(4)
        .map(|b| i32::from_le_bytes(b.try_into().unwrap()))
        .collect()
}

#[test]
#[ignore = "requires Music Center captures"]
fn mc_heq_cold() {
    let dir = fixtures().join("test/mc_heq_cap");
    let x = read_words(dir.join("heq_in.i32"));
    for bits in [16, 24, 32] {
        let mut s = open_session(&info(96000, bits, "flac"), 96000, "24", true).unwrap();
        assert_eq!(x.len(), s.n_in);
        let mut y = vec![0; s.n_out];
        process_hops_heq_q31(&mut s, &x, 1, &mut y).unwrap();
        assert_eq!(y, read_words(dir.join(format!("mc_cold_b{bits}.i32"))));
    }
}

unsafe extern "C" {
    fn dsee_dsp(mem: *mut u8, pcm: *mut f32, ni: i32, no: i32);
    fn dsee_frame(
        mem: *mut u8,
        input: *const i32,
        ni: i32,
        no: i32,
        ni_ch: i32,
        no_ch: i32,
        pcm: *mut f32,
    );
}

#[test]
#[ignore = "requires Music Center captures"]
fn mc_standalone_f80_cold() {
    let dir = fixtures().join("live_frame");
    let mut s = open_session(&info(44100, 16, "flac"), 176400, "24", true).unwrap();
    assert_eq!((s.cfg.f76, s.cfg.f80, s.n_in, s.n_out), (0, 1, 256, 1024));
    // The F80-only snapshot also exposes the unused, still-cold F76 envelope.
    let cold = fs::read(dir.join("dsee-dsx2-ctx.bin")).unwrap();
    for range in [18744..18964, 19108..19120] {
        assert_eq!(&s.mem[range.clone()], &cold[range]);
    }
    for i in 0..4 {
        let x = read_words(dir.join(format!("dsee-dsx2-in-{i}.bin")));
        let expected = read_words(dir.join(format!("dsee-dsx2-out-{i}.bin")));
        assert_eq!(x.len(), 256);
        let mut y = vec![0f32; 1024];
        unsafe {
            dsee_frame(
                s.mem.as_mut_ptr(),
                x.as_ptr(),
                256,
                1024,
                128,
                512,
                y.as_mut_ptr(),
            );
        }
        let q31: Vec<_> = y
            .iter()
            .map(|&f| (f as f64 * 2147483648.0) as i32)
            .collect();
        assert_eq!(q31, expected, "hop {i}");
    }
}

#[test]
#[ignore = "requires Music Center captures"]
fn mc_cascade_warm() {
    for (name, up, codec, vbr, abr, level) in [
        ("mc_cmp_6c80", 4, 2, 0, 128, 10),
        ("mc_cmp_88200", 2, 3, 1, 288, 14),
    ] {
        let dir = fixtures().join("live_frame").join(name);
        let source = DseeSource {
            mode: 3,
            channels: 2,
            codec,
            input_fs: 44100,
            output_fs: 44100 * up,
            input_bits: 16,
            output_bits: 24,
            vbr,
            abr,
            sb: 0,
            head: 0,
            dcr: 0,
            gain: 1,
            offset: 3,
        };
        let size = unsafe { dsee_mem_size() };
        let mut mem = vec![0u8; size as usize];
        let mut cfg = DseeCfg::default();
        assert_eq!(
            unsafe { dsee_open_source(mem.as_mut_ptr(), size, &source, &mut cfg) },
            0
        );
        assert_eq!(
            (cfg.f76, cfg.f80, cfg.rs_in, cfg.rs_out),
            (1, 1, 128, 128 * up)
        );
        let live = fs::read(dir.join("hop00_mem.bin")).unwrap();
        let word =
            |b: &[u8], i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize;
        assert_eq!(word(&mem, 64), level);
        for range in [4480..4524, 18520..18828, 19108..19120, 19120..19184] {
            assert_eq!(&mem[range.clone()], &live[range], "{name} initialization");
        }
        // Restore only running history from the FIRST pre-hop snapshot. Never
        // import process pointers, rates, gain maps or filter coefficients.
        for slot in [84, 2248] {
            for r in [slot..slot + 944, slot + 964..slot + 2164] {
                mem[r.clone()].copy_from_slice(&live[r]);
            }
        }
        for r in [18828..18940, 19184..19384, 19388..19392] {
            mem[r.clone()].copy_from_slice(&live[r]);
        }
        // Both snapshots are past the envelope warm-up. Use the slow pair
        // computed by open_source, not the captured smoothing constants.
        assert!(word(&mem, 18828) > word(&mem, 18960));
        mem.copy_within(18940..18944, 18944);
        mem.copy_within(18948..18952, 18952);
        assert_eq!(&mem[18940..18964], &live[18940..18964]);
        // Captured scratch buffers have different alignment from alloc_buffers.
        for (ptr, src, len) in [
            (1028, 5112, 512),
            (1032, 5624, 1344),
            (3192, 6968, 512),
            (3196, 7480, 1344),
            (1036, 9688, 2992),
            (1040, 12680, 1232),
            (1044, 13912, 44),
            (3200, 13956, 2992),
            (3204, 16948, 1232),
            (3208, 18180, 44),
        ] {
            let dst = word(&mem, ptr);
            mem[dst..dst + len].copy_from_slice(&live[src..src + len]);
        }
        for i in 0..8 {
            let x = read_words(dir.join(format!("hop{i:02}_in_f32.bin")));
            let expected = read_words(dir.join(format!("hop{i:02}_out_f32.bin")));
            assert_eq!(x.len(), 256);
            let mut y = vec![0f32; 256 * up as usize];
            for (dst, v) in y.iter_mut().zip(x) {
                *dst = f32::from_bits(v as u32);
            }
            unsafe {
                dsee_dsp(mem.as_mut_ptr(), y.as_mut_ptr(), 128, 128 * up);
            }
            assert_eq!(y.len(), expected.len());
            for (sample, (a, b)) in y.iter().zip(expected).enumerate() {
                assert_eq!(a.to_bits(), b as u32, "{name} hop {i}, sample {sample}");
            }
        }
    }
}

#[test]
#[ignore = "requires the paired MP3-64 PCM capture"]
fn mp3_64_cold_paired_hops() {
    let dir = fixtures().join("test");
    let x = read_words(dir.join("dsee-mp3-64-in.bin"));
    let expected = read_words(dir.join("dsee-mp3-64-out.bin"));
    // The output capture has one extra hop without a captured input. Check
    // the exact file lengths and compare every sample with a paired input;
    // this is not evidence for padding or flushing at EOF.
    assert_eq!(x.len(), 1024 * 256);
    assert_eq!(expected.len(), 1025 * 1024);
    let mut src = info(44100, 16, "mp3");
    src.bit_rate = 64000;
    src.path_has_cbr = true;
    let (y, report) = process_pcm(&src, &x, 176400, "32", true).unwrap();
    assert!(report.f76 && report.f80);
    assert_eq!(report.hops, 1024);
    assert_eq!(y.len(), 1024 * 1024);
    let mut file = open_session(&src, 176400, "32", true).unwrap();
    let mut q = vec![0; y.len()];
    process_file_hops(&mut file, &x, 1024, &mut q).unwrap();
    assert!(q == expected[..q.len()]);
    for (i, &sample) in y.iter().enumerate() {
        assert_eq!(
            (sample as f64 * 2147483648.0) as i32,
            expected[i],
            "Q31 sample {i}"
        );
    }
}

#[test]
fn album_matches_one_padded_run_at_exact_frame_boundaries() {
    // Reference: one DSP call, one explicit trim. Include consecutive sub-hop
    // tracks, exact hop endpoints and a boundary crossing a decoder block.
    for (rate, up, delay) in [
        (44100, 1, 5),
        (48000, 1, 6),
        (96000, 1, 10),
        (192000, 1, 20),
        (44100, 2, 144),
        (44100, 4, 256),
        (48000, 2, 146),
        (48000, 4, 260),
    ] {
        let mut s =
            open_session_with_overrides(&info(rate, 16, "flac"), rate * up, "32", true, 0, up)
                .unwrap();
        assert_eq!(s.cfg.f76, 0);
        assert_eq!(s.cfg.f80 != 0, up != 1);
        s.hop_chunk = 3;
        let up = up as usize;
        let lengths = [1, 2, 5, 120, 128, 129, 1025, 4099, 1];
        let len = lengths.iter().sum::<usize>() * 2;
        let mut pcm = signal(len);
        pcm[len - 2] = i32::MAX;
        let mut offset = 0;
        let mut index = 0;
        let mut parts = vec![Vec::new(); lengths.len()];
        let mut available = lengths.map(|n| 2 * n);
        album::render(
            s.clone(),
            lengths.len(),
            |i, buf| {
                let n = available[i].min(buf.len());
                buf[..n].copy_from_slice(&pcm[offset..offset + n]);
                offset += n;
                available[i] -= n;
                Ok(n)
            },
            |i, block, end| {
                assert_eq!(i, index);
                parts[i].extend_from_slice(block);
                if end {
                    assert_eq!(parts[i].len(), lengths[i] * 2 * up);
                    index += 1;
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!((index, offset), (lengths.len(), len));
        let hops = len.div_ceil(s.n_in) + 1;
        pcm.resize(hops * s.n_in, 0);
        let mut q = vec![0; hops * s.n_out];
        if up == 1 {
            process_hops_heq_q31(&mut s, &pcm, hops, &mut q).unwrap();
        } else {
            let mut f = vec![0.; q.len()];
            process_hops(&mut s, &pcm, hops, &mut f).unwrap();
            for (v, x) in q.iter_mut().zip(f) {
                *v = wav::to_q31(x);
            }
        }
        assert_eq!(
            parts.concat(),
            &q[2 * delay..2 * delay + len * up],
            "{rate} x{up}"
        );
    }
}

#[test]
fn album_keeps_both_endpoints_of_one_frame_dry_track() {
    let s = open_session_with_overrides(&info(96000, 32, "pcm_s32le"), 96000, "32", true, 0, 1)
        .unwrap();
    assert_eq!(s.gain, 0.);
    let mut read = false;
    let mut output = Vec::new();
    album::render(
        s,
        1,
        |_, buf| {
            if read {
                return Ok(0);
            }
            read = true;
            buf[..2].copy_from_slice(&[i32::MIN, i32::MAX]);
            Ok(2)
        },
        |_, block, _| {
            output.extend_from_slice(block);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(output, [i32::MIN, i32::MAX]);
}

#[test]
fn lightweight_decision_matches_full_open() {
    for rate in [22050, 32000, 44100, 48000, 88200, 96000, 176400, 192000] {
        for (codec, bits) in [
            ("pcm_s16le", 16),
            ("mp3", 16),
            ("flac", 24),
            ("pcm_s32le", 32),
        ] {
            let src = info(rate, bits, codec);
            for up in [0, 1, 2, 4] {
                let out = if up <= 1 {
                    rate
                } else {
                    crate::prepare::output_rate_for_up(rate, up)
                };
                for level in [0, 8, 10, 15, 16] {
                    let plan = plan_session(&src, out, "32", level, up);
                    let full = open_session_with_overrides(&src, out, "32", true, level, up);
                    match (plan, full) {
                        (Ok((c, mode, chosen)), Ok(s)) => {
                            let f = s.cfg;
                            assert_eq!(
                                (c.src, c.dst, c.f76, c.f80, c.active, c.upmode, mode, chosen),
                                (
                                    f.src,
                                    f.dst,
                                    f.f76,
                                    f.f80,
                                    f.active,
                                    f.upmode,
                                    s.source.mode,
                                    i32::from_le_bytes(s.mem[64..68].try_into().unwrap())
                                )
                            );
                        }
                        (Err(a), Err(b)) => assert_eq!(a.to_string(), b.to_string()),
                        _ => panic!("plan mismatch: {rate} {codec} {up} {level}"),
                    }
                }
            }
        }
    }
}

#[test]
fn df1_dyadic_exponent_limit_and_neighbors() {
    // Perturb the feedback off the half-step grid, so the SSE path can
    // actually reach the feedforward test. Keep the high/low significands
    // inside the ratio bound at the limit and outside one exponent later.
    let t = 1.125 * 2f32.powi(-32);
    for c in [[-1., 0., t, 0.], [1., 0., t, 0.], [-2., 1., t, -t]] {
        for gap in [12, 13, 14, 27, 28, 29] {
            for e in [-125, -80, 0, 90] {
                let v = f32::from_bits(1.25f32.to_bits() + 1) * 2f32.powi(e);
                let mut l = [v, -v, v, v];
                let mut r = [-v, v, v, -v];
                let mut ls = [1.125 * 2f32.powi(e + gap), 1.5 * 2f32.powi(e - gap)];
                let mut rs = if c[1] == 0. {
                    [-ls[0], -ls[1]]
                } else {
                    [-ls[1], -ls[0]]
                };
                let (mut scalar, mut state) = (l, ls);
                let (mut a, mut b, mut sa, mut sb) = (l, r, ls, rs);
                unsafe {
                    dsee_biquad_df1_soft(a.as_mut_ptr(), 4, c.as_ptr(), sa.as_mut_ptr());
                    dsee_biquad_df1_soft(b.as_mut_ptr(), 4, c.as_ptr(), sb.as_mut_ptr());
                    dsee_biquad_df1_section(scalar.as_mut_ptr(), 4, c.as_ptr(), state.as_mut_ptr());
                    dsee_biquad_df1_stereo(
                        l.as_mut_ptr(),
                        r.as_mut_ptr(),
                        4,
                        c.as_ptr(),
                        ls.as_mut_ptr(),
                        rs.as_mut_ptr(),
                    );
                }
                assert_eq!(scalar.map(f32::to_bits), a.map(f32::to_bits));
                assert_eq!(state.map(f32::to_bits), sa.map(f32::to_bits));
                assert_eq!(l.map(f32::to_bits), a.map(f32::to_bits));
                assert_eq!(r.map(f32::to_bits), b.map(f32::to_bits));
                assert_eq!(ls.map(f32::to_bits), sa.map(f32::to_bits));
                assert_eq!(rs.map(f32::to_bits), sb.map(f32::to_bits));
            }
        }
    }
}

#[test]
fn df1_first_order_half_step_and_adjacent_doubles() {
    let lower = f32::from_bits(1.25f32.to_bits() + 1);
    let scale = 2f32.powi(-24);
    let k = 2f32.powi(-14);
    // (1+k)(1-k) = 1-2^-28; 17 * 15790321 = 2^28 + 1.
    for (factor, delay, ulps) in [
        (1. + k, (1. - k) * scale, -1),
        (1., scale, 0),
        (17. / 16., 15790321. * 2f32.powi(-48), 1),
    ] {
        let mid = lower as f64 + scale as f64;
        let w = lower as f64 + (factor as f64) * (delay as f64);
        assert_eq!(w.to_bits() as i64 - mid.to_bits() as i64, ulps);
        let c = [-1., 0., -factor, 0.];
        let mut l = lower;
        let mut r = -lower;
        let mut ls = [delay, 0.];
        let mut rs = [-delay, 0.];
        let (mut a, mut b, mut sa, mut sb) = (l, r, ls, rs);
        let (mut scalar, mut state) = (l, ls);
        unsafe {
            dsee_biquad_df1_soft(&mut a, 1, c.as_ptr(), sa.as_mut_ptr());
            dsee_biquad_df1_soft(&mut b, 1, c.as_ptr(), sb.as_mut_ptr());
            dsee_biquad_df1_section(&mut scalar, 1, c.as_ptr(), state.as_mut_ptr());
            dsee_biquad_df1_stereo(
                &mut l,
                &mut r,
                1,
                c.as_ptr(),
                ls.as_mut_ptr(),
                rs.as_mut_ptr(),
            );
        }
        assert_eq!(scalar.to_bits(), a.to_bits());
        assert_eq!(state.map(f32::to_bits), sa.map(f32::to_bits));
        assert_eq!(l.to_bits(), a.to_bits());
        assert_eq!(r.to_bits(), b.to_bits());
        assert_eq!(ls.map(f32::to_bits), sa.map(f32::to_bits));
        assert_eq!(rs.map(f32::to_bits), sb.map(f32::to_bits));
    }
}

#[test]
fn stereo_first_order_fma_replays_the_uncertain_lane_before_commit() {
    // In either lane, native RN24 stays below the midpoint, while rounding
    // to 64 bits first produces an exact tie and then rounds up to even.
    let lower = f32::from_bits(1.25f32.to_bits() + 1);
    let factor = 1. + f32::EPSILON;
    let prev = (1. - f32::EPSILON) * 2f32.powi(-24);
    for sign in [-1., 1.] {
        for lane in 0..2 {
            let coef = [sign, 0., -factor, 0.];
            let mut x = [[0.375, -0.135, 0.625, 1.25]; 2];
            let mut d = [[0.389, -0.]; 2];
            x[lane][0] = lower;
            d[lane][0] = prev;
            let (mut expected, mut delays) = (x, d);
            unsafe {
                for k in 0..2 {
                    dsee_biquad_df1_soft(expected[k].as_mut_ptr(), 4, coef.as_ptr(), delays[k].as_mut_ptr());
                }
                dsee_biquad_df1_stereo(x[0].as_mut_ptr(), x[1].as_mut_ptr(), 4,
                    coef.as_ptr(), d[0].as_mut_ptr(), d[1].as_mut_ptr());
            }
            for k in 0..2 {
                assert_eq!(x[k].map(f32::to_bits), expected[k].map(f32::to_bits));
                assert_eq!(d[k].map(f32::to_bits), delays[k].map(f32::to_bits));
            }
        }
    }
}
