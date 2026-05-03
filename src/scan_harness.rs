//! Shared scaffolding for the scan benchmarks.
//!
//! We deliberately split the scan into two phases so the bench can
//! compare just the metadata-fetch portion (the part we expect iouring
//! to help with):
//!
//!   Phase A: enumerate. read_dir() recursively, collect PathBuf list.
//!            Sequential per-dir, but enumerated dirs are pushed onto a
//!            queue so a parallel walker can pop them.
//!   Phase B: stat each enumerated path. This is the part swapped
//!            between sync `fs::metadata` and uring `OP_STATX`.
//!
//! The bench reports both phase times so we can tell if a measured
//! delta comes from the swap or from variance in the walk.

use std::path::PathBuf;
use std::time::Duration;

pub struct ScanFixture {
    pub root: PathBuf,
    pub want_files: usize,
    pub fanout: usize,
}

impl Default for ScanFixture {
    fn default() -> Self {
        Self {
            root: std::env::temp_dir().join(format!("iouring-scan-{}", std::process::id())),
            want_files: 10_000,
            fanout: 32,
        }
    }
}

pub struct BuiltFixture {
    pub root: PathBuf,
    pub dirs: Vec<PathBuf>,
    pub files: Vec<PathBuf>,
}

/// Build a deterministic tree of approximately `want_files` regular
/// files, distributed across nested directories. Each leaf file holds
/// 64 bytes — enough that statx returns non-zero size, small enough
/// that disk usage stays modest. Returns the full enumerated path list
/// so individual bins don't have to re-walk.
pub fn build_fixture(cfg: &ScanFixture) -> std::io::Result<BuiltFixture> {
    let _ = std::fs::remove_dir_all(&cfg.root);
    std::fs::create_dir_all(&cfg.root)?;

    let mut dirs = vec![cfg.root.clone()];
    let mut files = Vec::with_capacity(cfg.want_files);
    let mut stack = vec![cfg.root.clone()];

    let depth_per_branch = (cfg.want_files / cfg.fanout).max(1);
    let mut created = 0usize;

    while created < cfg.want_files {
        let parent = stack.pop().unwrap_or_else(|| cfg.root.clone());
        for i in 0..cfg.fanout {
            if created >= cfg.want_files {
                break;
            }
            let name = format!("e{i:04}");
            let path = parent.join(&name);
            if i % 4 == 0 && stack.len() < depth_per_branch / 4 {
                std::fs::create_dir(&path)?;
                dirs.push(path.clone());
                stack.push(path);
            } else {
                std::fs::write(&path, b"x".repeat(64))?;
                files.push(path);
                created += 1;
            }
        }
    }

    Ok(BuiltFixture {
        root: cfg.root.clone(),
        dirs,
        files,
    })
}

#[derive(Default)]
pub struct Sample {
    pub files_found: usize,
    pub bytes_total: u64,
    pub walk_time: Duration,
    pub stat_time: Duration,
}

pub fn report(label: &str, s: &Sample) {
    let walk_us = s.walk_time.as_micros();
    let stat_us = s.stat_time.as_micros();
    let total_us = walk_us + stat_us;
    let stat_per_file = if s.files_found > 0 {
        s.stat_time.as_nanos() / s.files_found as u128
    } else {
        0
    };
    println!(
        "{label}: files={}, bytes={}, walk={}us, stat={}us, total={}us, stat/file={}ns",
        s.files_found, s.bytes_total, walk_us, stat_us, total_us, stat_per_file,
    );
}
