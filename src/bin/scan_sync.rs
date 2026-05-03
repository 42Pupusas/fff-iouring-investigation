//! Control: sequential walk + sync `fs::metadata` per file.
//!
//! Mimics what `ignore::WalkBuilder` does on a single thread, minus
//! the gitignore filtering (which is pure CPU and identical across
//! both bins, so excluding it sharpens the IO-vs-IO comparison).
//!
//! Usage: scan-sync [files=N]

use std::time::Instant;

use fff_iouring_investigation::scan_harness::{self, Sample, ScanFixture};

fn parse_files() -> usize {
    for arg in std::env::args().skip(1) {
        if let Some(v) = arg.strip_prefix("files=") {
            return v.parse().unwrap_or(10_000);
        }
    }
    10_000
}

fn walk(root: &std::path::Path) -> std::io::Result<Vec<std::path::PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d)? {
            let entry = entry?;
            // file_type() reads from the directory entry, not stat — same
            // info readdir already gave us, so no extra syscall.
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
    let cfg = ScanFixture {
        want_files: parse_files(),
        ..ScanFixture::default()
    };
    let fx = scan_harness::build_fixture(&cfg)?;
    eprintln!(
        "scan-sync: fixture has {} files in {} dirs",
        fx.files.len(),
        fx.dirs.len()
    );

    let mut s = Sample::default();

    let t = Instant::now();
    let paths = walk(&fx.root)?;
    s.walk_time = t.elapsed();
    s.files_found = paths.len();

    let t = Instant::now();
    let mut bytes_total = 0u64;
    for p in &paths {
        let m = std::fs::metadata(p)?;
        bytes_total += m.len();
    }
    s.stat_time = t.elapsed();
    s.bytes_total = bytes_total;

    let _ = std::fs::remove_dir_all(&fx.root);
    scan_harness::report("scan-sync", &s);
    Ok(())
}
