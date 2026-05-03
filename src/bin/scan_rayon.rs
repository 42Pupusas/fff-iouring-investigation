//! Parallel sync control: rayon par_iter calling fs::metadata.
//!
//! This is the apples-to-apples baseline for the iouring scan win. The
//! single-threaded sync bin (`scan-sync`) is what `ignore::WalkBuilder`
//! looks like on one core; this is what it looks like with all cores.
//!
//! Walk phase is still sequential (same as the other two bins) so the
//! stat-phase number is the only thing varying between sync, rayon,
//! and iouring.
//!
//! Usage: scan-rayon [files=N] [threads=T]
//!   threads=0 (default) = let rayon use the global pool size
//!   (typically num_cpus).

use std::time::Instant;

use fff_iouring_investigation::scan_harness::{self, Sample, ScanFixture};
use rayon::prelude::*;

fn parse_args() -> (usize, usize) {
    let mut files = 10_000usize;
    let mut threads = 0usize;
    for arg in std::env::args().skip(1) {
        if let Some(v) = arg.strip_prefix("files=") {
            files = v.parse().unwrap_or(files);
        } else if let Some(v) = arg.strip_prefix("threads=") {
            threads = v.parse().unwrap_or(threads);
        }
    }
    (files, threads)
}

fn walk(root: &std::path::Path) -> std::io::Result<Vec<std::path::PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d)? {
            let entry = entry?;
            let ft = entry.file_type()?;
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                out.push(entry.path());
            }
        }
    }
    Ok(out)
}

fn main() -> std::io::Result<()> {
    let (want_files, threads) = parse_args();
    let cfg = ScanFixture {
        want_files,
        ..ScanFixture::default()
    };

    if threads > 0 {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build_global()
            .expect("rayon pool init");
    }
    let used = rayon::current_num_threads();

    let fx = scan_harness::build_fixture(&cfg)?;
    eprintln!(
        "scan-rayon(threads={used}): fixture has {} files in {} dirs",
        fx.files.len(),
        fx.dirs.len(),
    );

    let mut s = Sample::default();

    let t = Instant::now();
    let paths = walk(&fx.root)?;
    s.walk_time = t.elapsed();
    s.files_found = paths.len();

    let t = Instant::now();
    // par_iter().map(...).sum() is the natural shape — every worker
    // does its own metadata() call, accumulates a u64, and rayon
    // tree-reduces the sums. No shared mutex on the hot path.
    let bytes_total: u64 = paths
        .par_iter()
        .map(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
        .sum();
    s.stat_time = t.elapsed();
    s.bytes_total = bytes_total;

    let _ = std::fs::remove_dir_all(&fx.root);
    scan_harness::report(&format!("scan-rayon-t{used}"), &s);
    Ok(())
}
