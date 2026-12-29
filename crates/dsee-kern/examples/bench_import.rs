//! Compare serial vs four-way queue preparation, including real media probes.
//! Run with a directory containing distinct audio files, e.g. `--example bench_import -- music`.
use dsee_kern::{analyze_track, clear_prepared, list_audio_files};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};

fn run(files: &[PathBuf], threads: usize) -> (f64, Vec<String>) {
    clear_prepared();
    let next = AtomicUsize::new(0);
    let start = Instant::now();
    let mut plans = std::thread::scope(|scope| {
        let jobs: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut out = Vec::new();
                    while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let plan = analyze_track(path, None, "32", None).unwrap();
                        out.push(serde_json::to_string(&plan).unwrap());
                    }
                    out
                })
            })
            .collect();
        jobs.into_iter()
            .flat_map(|j| j.join().unwrap())
            .collect::<Vec<_>>()
    });
    let ms = start.elapsed().as_secs_f64() * 1000.;
    plans.sort_unstable();
    (ms, plans)
}

fn main() {
    assert!(
        dsee_kern::detect_media_tools_in_app_dir().ffprobe_ok,
        "ffprobe not found"
    );
    let dir = std::env::args_os().nth(1).expect("audio directory");
    let files = list_audio_files(Path::new(&dir)).unwrap();
    assert!(!files.is_empty());
    let (_, reference) = run(&files, 1);
    println!(
        "{} files; {} processable",
        files.len(),
        reference
            .iter()
            .filter(|p| p.contains("\"processable\":true"))
            .count()
    );
    let mut timings = [Vec::new(), Vec::new()];
    for i in 0..5 {
        for j in [i % 2, 1 - i % 2] {
            let (ms, plans) = run(&files, [1, 4][j]);
            assert_eq!(reference, plans);
            timings[j].push(ms);
        }
    }
    for (t, times) in [1, 4].into_iter().zip(&mut timings) {
        times.sort_by(f64::total_cmp);
        println!(
            "{t} workers: median {:.2} ms, samples {times:.2?}",
            times[2]
        );
    }
}
