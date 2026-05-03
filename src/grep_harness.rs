//! Fixture + reporting for the grep-style read benchmarks.
//!
//! Each file holds `file_size_kib` KiB of pseudo-random bytes. We
//! deliberately fill with a non-zero, non-uniform pattern so the
//! kernel can't optimise the read away (some filesystems short-circuit
//! all-zero reads).
//!
//! The fixture writes once; the bench then re-uses it across runs. We
//! deliberately do NOT delete the fixture between runs because cold
//! cache is the entire point — drop_caches happens between runs from
//! the test harness shell, and the file mtimes don't change so the
//! page cache state is the only thing varying.

use std::path::PathBuf;
use std::time::Duration;

pub struct GrepFixture {
    pub root: PathBuf,
    pub file_count: usize,
    pub file_size_kib: usize,
    pub fanout: usize,
}

impl Default for GrepFixture {
    fn default() -> Self {
        Self {
            // Stable name (no PID): cold-cache runs reuse the same tree
            // so drop_caches between runs hits the right pages.
            root: std::env::temp_dir().join("iouring-grep"),
            file_count: 10_000,
            file_size_kib: 64,
            fanout: 32,
        }
    }
}

pub struct BuiltGrepFixture {
    pub root: PathBuf,
    pub files: Vec<PathBuf>,
}

/// Idempotent: if the tree already exists with the right shape we
/// skip rebuild. Reduces wall time when iterating on bench code.
pub fn build_fixture(cfg: &GrepFixture) -> std::io::Result<BuiltGrepFixture> {
    let manifest = cfg.root.join(".manifest");
    let want_manifest = format!("{} {}", cfg.file_count, cfg.file_size_kib);
    let already_built = std::fs::read_to_string(&manifest)
        .map(|s| s.trim() == want_manifest)
        .unwrap_or(false);

    if !already_built {
        let _ = std::fs::remove_dir_all(&cfg.root);
        std::fs::create_dir_all(&cfg.root)?;
    }

    let bytes_per_file = cfg.file_size_kib * 1024;
    // Reusable buffer; writes a deterministic pattern derived from the
    // file index so adjacent files differ — defeats kernel-side dedup
    // shortcuts on tmpfs/btrfs.
    let mut payload = vec![0u8; bytes_per_file];

    let mut files = Vec::with_capacity(cfg.file_count);
    let mut next_dir_idx = 0usize;
    for i in 0..cfg.file_count {
        if i % cfg.fanout == 0 {
            let dir = cfg.root.join(format!("d{next_dir_idx:04}"));
            if !already_built {
                std::fs::create_dir_all(&dir)?;
            }
            next_dir_idx += 1;
        }
        let dir_idx = next_dir_idx - 1;
        let path = cfg
            .root
            .join(format!("d{dir_idx:04}"))
            .join(format!("f{i:06}.txt"));
        if !already_built {
            // Cheap RNG: linear congruential — enough entropy that
            // compressed FS doesn't fold it.
            let mut seed = i as u64 ^ 0x9E37_79B9_7F4A_7C15;
            for chunk in payload.chunks_mut(8) {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let bytes = seed.to_le_bytes();
                let n = chunk.len().min(8);
                chunk[..n].copy_from_slice(&bytes[..n]);
            }
            std::fs::write(&path, &payload)?;
        }
        files.push(path);
    }

    if !already_built {
        std::fs::write(&manifest, want_manifest)?;
    }

    Ok(BuiltGrepFixture {
        root: cfg.root.clone(),
        files,
    })
}

#[derive(Default)]
pub struct GrepSample {
    pub files_read: usize,
    pub bytes_read: u64,
    pub read_time: Duration,
}

pub fn report(label: &str, s: &GrepSample) {
    let read_us = s.read_time.as_micros();
    let mb_per_s = if s.read_time.as_secs_f64() > 0.0 {
        (s.bytes_read as f64 / 1_048_576.0) / s.read_time.as_secs_f64()
    } else {
        0.0
    };
    let ns_per_file = if s.files_read > 0 {
        s.read_time.as_nanos() / s.files_read as u128
    } else {
        0
    };
    println!(
        "{label}: files={}, bytes={}, read={}us, throughput={:.1}MiB/s, read/file={}ns",
        s.files_read, s.bytes_read, read_us, mb_per_s, ns_per_file,
    );
}
