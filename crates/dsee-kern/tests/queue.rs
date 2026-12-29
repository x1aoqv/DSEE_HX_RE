//! Compare the path used by the desktop queue with independent serial plans.
use dsee_kern::{
    analyze_track, clear_prepared, detect_media_tools_in_app_dir, process_batch,
    process_file_cached, write_wav, BatchItem, ProcessRequest, TrackHopProgress,
};
use std::{fs, time::SystemTime};

#[test]
#[ignore = "requires ffmpeg and ffprobe"]
fn parallel_import_and_export_keep_per_track_overrides() {
    let tools = detect_media_tools_in_app_dir();
    assert!(tools.ffprobe_ok && tools.ffmpeg_ok);
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("dsee-queue-{}-{nonce}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut items = Vec::new();
    let mut references = Vec::new();
    let mut seed = 54321u32;
    for (i, (factor, level, bits)) in [(4, 9, "24"), (4, 16, "24"), (2, 12, "16"), (1, 10, "32")]
        .into_iter()
        .enumerate()
    {
        let input = dir.join(format!("source-{i}.wav"));
        let pcm: Vec<_> = (0..(32769 + i) * 2)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                seed as i32 as f32 / 2147483648.0
            })
            .collect();
        write_wav(&input, 48000, &pcm, "16").unwrap();
        let a = analyze_track(&input, Some(factor), bits, Some(level)).unwrap();
        assert!(a.processable);
        let output = dir.join(format!("source-{i}-serial.wav"));
        let req = ProcessRequest {
            input: &input,
            output: &output,
            output_rate: a.output_rate,
            output_bits: bits,
            enable: true,
        };
        let report = process_file_cached(&req, None::<fn(usize, usize)>).unwrap();
        assert_eq!(report.stages.probe_s, 0.0);
        references.push((output, serde_json::to_string(&a).unwrap()));
        items.push((
            BatchItem {
                input,
                output: dir.join(format!("out-{i}.wav")),
                output_rate: a.output_rate,
                output_bits: bits.into(),
                slot_cost: 1,
            },
            factor,
            level,
        ));
    }
    clear_prepared();
    std::thread::scope(|scope| {
        for ((item, up, level), (_, expected)) in items.iter().zip(&references) {
            scope.spawn(move || {
                let a =
                    analyze_track(&item.input, Some(*up), &item.output_bits, Some(*level)).unwrap();
                assert_eq!(&serde_json::to_string(&a).unwrap(), expected);
            });
        }
    });
    let batch: Vec<_> = items.iter().rev().map(|(it, _, _)| it.clone()).collect();
    let result = process_batch(
        &batch,
        Some(4),
        None::<fn(usize, usize)>,
        None::<fn(TrackHopProgress)>,
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.ok.len(), items.len());
    for item in result.ok {
        // Cached media facts still skip ffprobe. Opening is now timed on the worker.
        assert_eq!(item.report.stages.probe_s, 0.0);
    }
    for ((it, _, _), (reference, _)) in items.iter().zip(references) {
        assert!(
            fs::read(&it.output).unwrap() == fs::read(reference).unwrap(),
            "mismatch: {}",
            it.input.display()
        );
    }
    for file in fs::read_dir(&dir).unwrap() {
        fs::remove_file(file.unwrap().path()).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}
