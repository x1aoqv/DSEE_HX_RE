//! Optional end-to-end check with the installed FFmpeg, no music files needed.
use dsee_kern::{
    decode_s32le_stereo, detect_media_tools_in_app_dir, probe, process_album, process_file,
    write_wav, BatchItem, ProcessRequest,
};
use std::{fs, process::Command, time::SystemTime};

#[test]
#[ignore = "requires ffmpeg and ffprobe"]
fn split_album_equals_unsplit_pcm() {
    let ffmpeg = detect_media_tools_in_app_dir().ffmpeg.unwrap();
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("dsee-album-{}-{nonce}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let frames = [21, 25, 82, 32769, 257];
    let n = frames.iter().sum::<usize>();
    let mut seed = 0x2345667u32;
    let pcm: Vec<f32> = (0..2 * n)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed as i32) as f32 / 2147483648.0
        })
        .collect();
    for (ext, rate, up, bits) in [
        ("wav", 96000, 1, "32"),
        ("flac", 44100, 2, "24"),
        ("wav", 48000, 4, "16"),
    ] {
        let mut pos = 0;
        let mut tracks = Vec::new();
        for (i, size) in frames.into_iter().chain([n]).enumerate() {
            if i == frames.len() {
                pos = 0;
            }
            let wav = dir.join(format!("{rate}-{i}.wav"));
            write_wav(&wav, rate as u32, &pcm[pos..pos + size * 2], "16").unwrap();
            pos += size * 2;
            let input = wav.with_extension(ext);
            if ext == "flac" {
                assert!(Command::new(&ffmpeg)
                    .args(["-v", "error", "-i"])
                    .arg(&wav)
                    .arg(&input)
                    .status()
                    .unwrap()
                    .success());
            }
            tracks.push(BatchItem {
                input,
                output: dir.join(format!("out-{rate}-{i}.wav")),
                output_rate: rate * up,
                output_bits: bits.into(),
                slot_cost: 0,
            });
        }
        let single = tracks.pop().unwrap();
        let mut invalid = tracks.clone();
        invalid[1].output = invalid[0].output.clone();
        assert!(process_album(&invalid, |_| panic!()).is_err());
        assert!(!invalid[0].output.exists());
        let mut mismatch = tracks.clone();
        mismatch[1].output_bits = if bits == "16" { "24" } else { "16" }.into();
        assert!(process_album(&mismatch, |_| panic!()).is_err());
        assert!(!mismatch[0].output.exists());
        let mut done = vec![];
        process_album(&tracks, |i| done.push(i)).unwrap();
        assert_eq!(done, [1, 2, 3, 4, 5]);
        process_album(std::slice::from_ref(&single), |_| {}).unwrap();
        let expected = decode_s32le_stereo(&single.output).unwrap();
        let fmt = probe(&single.output).unwrap();
        assert_eq!(
            (fmt.rate, fmt.bits, fmt.channels),
            (rate * up, bits.parse().unwrap(), 2)
        );
        // Independently pack the same continuous signal using the ordinary
        // file path, with an explicit silence tail and a single frame trim.
        let mut padded = pcm.clone();
        padded.resize(pcm.len() + 2 * 512, 0.);
        let input = dir.join(format!("padded-{rate}.wav"));
        write_wav(&input, rate as u32, &padded, "16").unwrap();
        let input = if ext == "flac" {
            let flac = input.with_extension(ext);
            assert!(Command::new(&ffmpeg)
                .args(["-v", "error", "-i"])
                .arg(&input)
                .arg(&flac)
                .status()
                .unwrap()
                .success());
            flac
        } else {
            input
        };
        let output = dir.join(format!("reference-{rate}.wav"));
        process_file(&ProcessRequest {
            input: &input,
            output: &output,
            output_rate: rate * up,
            output_bits: bits,
            enable: true,
        })
        .unwrap();
        let baseline = decode_s32le_stereo(&output).unwrap();
        let skip = 2 * match rate {
            96000 => 10,
            44100 => 144,
            48000 => 260,
            _ => unreachable!(),
        };
        assert!(expected == baseline[skip..skip + n * 2 * up as usize]);
        let mut joined = vec![];
        for (item, size) in tracks.iter().zip(frames) {
            let q = decode_s32le_stereo(&item.output).unwrap();
            assert_eq!(q.len(), 2 * size * up as usize);
            joined.extend(q);
        }
        assert!(joined == expected, "{rate} x{up} {ext}");
        assert!(process_album(&tracks, |_| panic!()).is_err());
    }
    // Only remove regular test files inside the uniquely created directory.
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        assert!(!path.to_string_lossy().contains(".tmp.wav"));
        fs::remove_file(path).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}
