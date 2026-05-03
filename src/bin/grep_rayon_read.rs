//! Control 2: rayon par_iter + File::open + read_to_end.
//!
//! Differentiates between "is mmap the right primitive" and "is
//! parallel sync the right shape". If this is competitive with the
//! mmap variant, then iouring's only real advantage would be against
//! the read-syscall version anyway.
//!
//! Usage: grep-rayon-read [files=N] [size_kib=K] [threads=T]

use std::io::Read;
use std::time::Instant;

use fff_iouring_investigation::grep_harness::{self, GrepFixture, GrepSample};
use rayon::prelude::*;

fn parse_args() -> (usize, usize, usize) {
    let mut files = 10_000usize;
    let mut size_kib = 64usize;
    let mut threads = 0usize;
    for arg in std::env::args().skip(1) {
        if let Some(v) = arg.strip_prefix("files=") {
            files = v.parse().unwrap_or(files);
        } else if let Some(v) = arg.strip_prefix("size_kib=") {
            size_kib = v.parse().unwrap_or(size_kib);
        } else if let Some(v) = arg.strip_prefix("threads=") {
            threads = v.parse().unwrap_or(threads);
        }
    }
    (files, size_kib, threads)
}

fn main() -> std::io::Result<()> {
    let (file_count, file_size_kib, threads) = parse_args();
    if threads > 0 {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build_global()
            .expect("rayon pool init");
    }
    let used = rayon::current_num_threads();

    let cfg = GrepFixture {
        file_count,
        file_size_kib,
        ..GrepFixture::default()
    };
    let fx = grep_harness::build_fixture(&cfg)?;
    eprintln!(
        "grep-rayon-read(threads={used}, size={file_size_kib}KiB): {} files",
        fx.files.len(),
    );

    let mut s = GrepSample {
        files_read: fx.files.len(),
        ..Default::default()
    };

    let buf_capacity = file_size_kib * 1024;

    let t = Instant::now();
    let bytes_total: u64 = fx
        .files
        .par_iter()
        .map(|p| -> u64 {
            // Per-iteration buffer (rayon will reuse worker stacks but
            // not heap allocations across calls — same overhead the
            // mmap variant would pay if it allocated).
            let mut buf = Vec::with_capacity(buf_capacity);
            match std::fs::File::open(p).and_then(|mut f| f.read_to_end(&mut buf)) {
                Ok(n) => n as u64,
                Err(_) => 0,
            }
        })
        .sum();
    s.read_time = t.elapsed();
    s.bytes_read = bytes_total;

    grep_harness::report(&format!("grep-rayon-read-t{used}-s{file_size_kib}"), &s);
    Ok(())
}
