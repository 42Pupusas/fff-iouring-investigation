//! iouring variant: same walk, but the per-file metadata fetch is a
//! batch of OP_STATX submissions held depth-deep in the ring.
//!
//! Each in-flight statx needs:
//!   * a stable CString path  (referenced by SQE.addr)
//!   * a stable Statx output  (referenced by SQE.off — yes, the kernel
//!     reuses the off field for the user's output pointer on STATX)
//!
//! We pre-allocate `paths: Vec<CString>` and `outs: Vec<Statx>` of
//! length `depth` and identify completions by user_data == slot index.
//!
//! Usage: scan-iouring [files=N] [depth=D]

use std::ffi::CString;
use std::time::Instant;

use fff_iouring_investigation::scan_harness::{self, Sample, ScanFixture};
use ququmatz::types::{Statx, StatxFlags, StatxMask};
use ququmatz::{IoUring, Sqe};

const AT_FDCWD: i32 = -100;

fn parse_args() -> (usize, usize) {
    let mut files = 10_000usize;
    let mut depth = 64usize;
    for arg in std::env::args().skip(1) {
        if let Some(v) = arg.strip_prefix("files=") {
            files = v.parse().unwrap_or(files);
        } else if let Some(v) = arg.strip_prefix("depth=") {
            depth = v.parse().unwrap_or(depth);
        }
    }
    (files, depth)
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
    let (want_files, depth) = parse_args();
    let cfg = ScanFixture {
        want_files,
        ..ScanFixture::default()
    };
    let fx = scan_harness::build_fixture(&cfg)?;
    eprintln!(
        "scan-iouring(depth={depth}): fixture has {} files in {} dirs",
        fx.files.len(),
        fx.dirs.len()
    );

    let mut s = Sample::default();

    let t = Instant::now();
    let paths = walk(&fx.root)?;
    s.walk_time = t.elapsed();
    s.files_found = paths.len();

    // Convert paths to CStrings up-front. Pure CPU; not part of the
    // stat phase. Keeps the hot loop allocation-free.
    let cstrings: Vec<CString> = paths
        .iter()
        .map(|p| CString::new(p.as_os_str().as_encoded_bytes()).expect("nul-free path"))
        .collect();

    let ring_entries = (depth as u32).next_power_of_two().max(8);
    let mut ring = IoUring::new(ring_entries)
        .map_err(|e| std::io::Error::other(format!("ring setup: {e:?}")))?;

    // Per-slot stable storage. Both `out_bufs[slot]` and
    // `cstrings[idx]` must outlive the SQE referencing them.
    let mut out_bufs: Vec<Statx> = (0..depth).map(|_| unsafe { core::mem::zeroed() }).collect();
    // Which path index is currently in-flight on each slot (None = free)
    let mut slot_path: Vec<Option<usize>> = vec![None; depth];
    let mask = StatxMask::SIZE | StatxMask::MTIME | StatxMask::MODE;
    let flags = StatxFlags::default();

    let t = Instant::now();
    let mut next_path = 0usize;
    let mut completed = 0usize;
    let mut bytes_total = 0u64;

    // Prime
    for slot in 0..depth.min(cstrings.len()) {
        let path_idx = next_path;
        next_path += 1;
        slot_path[slot] = Some(path_idx);
        // SAFETY: cstrings[path_idx] lives for the whole stat phase
        // (Vec is not resized), and out_bufs[slot] lives the same.
        let sqe = Sqe::statx(
            AT_FDCWD,
            &cstrings[path_idx],
            flags,
            mask,
            &mut out_bufs[slot],
        )
        .user_data(slot as u64);
        ring.push(sqe)
            .map_err(|e| std::io::Error::other(format!("push: {e:?}")))?;
    }

    while completed < cstrings.len() {
        ring.submit_and_wait(1)
            .map_err(|e| std::io::Error::other(format!("wait: {e:?}")))?;
        while let Some(cqe) = ring.complete() {
            let slot = cqe.user_data as usize;
            let res = cqe.into_result();
            if res.is_ok() {
                bytes_total += out_bufs[slot].stx_size;
            }
            // Strict re-arm so we never have an empty queue while paths
            // remain — that's the whole point of the deep-queue mode.
            slot_path[slot] = None;
            completed += 1;
            if next_path < cstrings.len() {
                let path_idx = next_path;
                next_path += 1;
                slot_path[slot] = Some(path_idx);
                let sqe = Sqe::statx(
                    AT_FDCWD,
                    &cstrings[path_idx],
                    flags,
                    mask,
                    &mut out_bufs[slot],
                )
                .user_data(slot as u64);
                ring.push(sqe)
                    .map_err(|e| std::io::Error::other(format!("push: {e:?}")))?;
            }
        }
    }

    s.stat_time = t.elapsed();
    s.bytes_total = bytes_total;

    let _ = std::fs::remove_dir_all(&fx.root);
    scan_harness::report(&format!("scan-iouring-d{depth}"), &s);
    Ok(())
}
