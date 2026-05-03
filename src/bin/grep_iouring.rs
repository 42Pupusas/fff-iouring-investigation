//! iouring variant: pre-open all fds (sync), then batch OP_READ
//! submissions deep into the ring on a single thread.
//!
//! This is the deep-queue, single-threaded shape iouring is actually
//! designed for. The hypothesis is that the kernel can fire off
//! parallel block-layer reads ahead of userspace consumption,
//! winning on cold cache where rayon workers all serialise on
//! page-fault IO.
//!
//! Caveats baked into this design:
//!   * Pre-open phase (sync openat) is NOT counted in read_time.
//!     fff's real grep would have to amortise this — but mmap doesn't
//!     either, so it's a fair comparison of the IO portion only.
//!   * Each in-flight slot owns a stable Vec<u8> (size = file_size).
//!     Total userspace memory: depth * file_size_kib KiB.
//!   * We assume all files are <= file_size_kib (set up by harness)
//!     so a single OP_READ per file always completes the file.
//!
//! Usage: grep-iouring [files=N] [size_kib=K] [depth=D]

use std::os::fd::{AsRawFd, OwnedFd};
use std::time::Instant;

use fff_iouring_investigation::grep_harness::{self, GrepFixture, GrepSample};
use ququmatz::{IoUring, Sqe};

fn parse_args() -> (usize, usize, usize) {
    let mut files = 10_000usize;
    let mut size_kib = 64usize;
    let mut depth = 64usize;
    for arg in std::env::args().skip(1) {
        if let Some(v) = arg.strip_prefix("files=") {
            files = v.parse().unwrap_or(files);
        } else if let Some(v) = arg.strip_prefix("size_kib=") {
            size_kib = v.parse().unwrap_or(size_kib);
        } else if let Some(v) = arg.strip_prefix("depth=") {
            depth = v.parse().unwrap_or(depth);
        }
    }
    (files, size_kib, depth)
}

fn main() -> std::io::Result<()> {
    let (file_count, file_size_kib, depth) = parse_args();
    let cfg = GrepFixture {
        file_count,
        file_size_kib,
        ..GrepFixture::default()
    };
    let fx = grep_harness::build_fixture(&cfg)?;
    eprintln!(
        "grep-iouring(depth={depth}, size={file_size_kib}KiB): {} files",
        fx.files.len(),
    );

    // Pre-open every fd. Not counted in read_time — see header note.
    // OwnedFd ensures we close on drop.
    let fds: Vec<OwnedFd> = fx
        .files
        .iter()
        .map(|p| -> std::io::Result<OwnedFd> {
            let f = std::fs::File::open(p)?;
            Ok(OwnedFd::from(f))
        })
        .collect::<std::io::Result<_>>()?;

    let buf_size = file_size_kib * 1024;
    let mut buffers: Vec<Vec<u8>> = (0..depth).map(|_| vec![0u8; buf_size]).collect();
    // Which file index is currently in-flight on each ring slot
    let mut slot_file: Vec<Option<usize>> = vec![None; depth];

    let ring_entries = (depth as u32).next_power_of_two().max(8);
    let mut ring = IoUring::new(ring_entries)
        .map_err(|e| std::io::Error::other(format!("ring setup: {e:?}")))?;

    let mut s = GrepSample {
        files_read: fds.len(),
        ..Default::default()
    };

    let t = Instant::now();
    let mut next_file = 0usize;
    let mut completed = 0usize;
    let mut bytes_total = 0u64;

    // Prime
    for slot in 0..depth.min(fds.len()) {
        let fi = next_file;
        next_file += 1;
        slot_file[slot] = Some(fi);
        let sqe = Sqe::read(fds[fi].as_raw_fd(), &mut buffers[slot], 0).user_data(slot as u64);
        ring.push(sqe)
            .map_err(|e| std::io::Error::other(format!("push: {e:?}")))?;
    }

    while completed < fds.len() {
        ring.submit_and_wait(1)
            .map_err(|e| std::io::Error::other(format!("wait: {e:?}")))?;
        while let Some(cqe) = ring.complete() {
            let slot = cqe.user_data as usize;
            if let Ok(n) = cqe.into_result() {
                bytes_total += n as u64;
            }
            slot_file[slot] = None;
            completed += 1;
            if next_file < fds.len() {
                let fi = next_file;
                next_file += 1;
                slot_file[slot] = Some(fi);
                let sqe =
                    Sqe::read(fds[fi].as_raw_fd(), &mut buffers[slot], 0).user_data(slot as u64);
                ring.push(sqe)
                    .map_err(|e| std::io::Error::other(format!("push: {e:?}")))?;
            }
        }
    }

    s.read_time = t.elapsed();
    s.bytes_read = bytes_total;

    grep_harness::report(&format!("grep-iouring-d{depth}-s{file_size_kib}"), &s);
    Ok(())
}
