//! io_uring variant: same shape as the baseline, but reads of the
//! inotify fd are submitted via ququmatz instead of a blocking syscall.
//!
//! This bin lets you sweep the in-flight OP_READ count to test the
//! "deeper queue helps" hypothesis. With a single inotify fd the
//! kernel can fan out completions across multiple outstanding reads
//! when bursts overflow a single buffer.
//!
//! Usage:
//!   inotify-iouring [depth=N] [buf_kib=K]
//!
//! Defaults: depth=1, buf_kib=64. Each in-flight read gets its own
//! disjoint K-KiB buffer; total userspace memory is depth*K KiB.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use fff_iouring_investigation::inotify;
use fff_iouring_investigation::{HarnessConfig, build_tree, record_arrival, report, spawn_touch_storm};
use ququmatz::{IoUring, Sqe};

fn parse_args() -> (usize, usize) {
    let mut depth = 1usize;
    let mut buf_kib = 64usize;
    for arg in std::env::args().skip(1) {
        if let Some(v) = arg.strip_prefix("depth=") {
            depth = v.parse().unwrap_or(depth);
        } else if let Some(v) = arg.strip_prefix("buf_kib=") {
            buf_kib = v.parse().unwrap_or(buf_kib);
        }
    }
    assert!((1..=256).contains(&depth), "depth out of range");
    (depth, buf_kib)
}

fn main() -> std::io::Result<()> {
    let cfg = HarnessConfig::default();
    let (depth, buf_kib) = parse_args();
    let buf_size = buf_kib * 1024;

    let tree = build_tree(&cfg)?;
    let fd = inotify::init(false)?;
    for d in &tree.dirs {
        inotify::add_watch(fd, d, inotify::CORE_MASK | inotify::IN_EXCL_UNLINK)?;
    }
    eprintln!(
        "iouring(depth={depth}, buf={buf_kib}KiB): watching {} dirs, {} files",
        tree.dirs.len(),
        tree.files.len(),
    );

    // Ring sized to hold `depth` SQEs plus a little slack.
    let ring_entries = (depth as u32).next_power_of_two().max(8);
    let mut ring = IoUring::new(ring_entries)
        .map_err(|e| std::io::Error::other(format!("io_uring setup failed: {e:?}")))?;

    // Each in-flight OP_READ owns its own buffer; we identify which
    // buffer a completion belongs to via user_data == slot index.
    let mut buffers: Vec<Vec<u8>> = (0..depth).map(|_| vec![0u8; buf_size]).collect();
    // Tracks whether a slot currently has a SQE in flight (so we don't
    // re-submit before consuming its CQE).
    let mut in_flight = vec![false; depth];

    let start = Instant::now();
    let timestamps: Arc<Vec<AtomicU64>> =
        Arc::new((0..cfg.touches).map(|_| AtomicU64::new(0)).collect());
    let done = Arc::new(AtomicBool::new(false));
    let storm = spawn_touch_storm(
        Arc::new(tree.files.clone()),
        Arc::clone(&timestamps),
        cfg.touches,
        cfg.touch_interval,
        start,
        Arc::clone(&done),
    );

    // Prime the ring: every slot starts with a read pending.
    for slot in 0..depth {
        let sqe = Sqe::read(fd, &mut buffers[slot], u64::MAX).user_data(slot as u64);
        ring.push(sqe)
            .map_err(|e| std::io::Error::other(format!("push: {e:?}")))?;
        in_flight[slot] = true;
    }

    let mut samples = Vec::with_capacity(cfg.touches);
    let mut event_idx = 0usize;

    while event_idx < cfg.touches {
        ring.submit_and_wait(1)
            .map_err(|e| std::io::Error::other(format!("submit_and_wait: {e:?}")))?;

        // Drain every completion currently sitting in the CQ before
        // re-arming. This is what gives the deeper queue a chance to
        // actually pay off — multiple reads can complete in one wake.
        while let Some(cqe) = ring.complete() {
            let slot = cqe.user_data as usize;
            in_flight[slot] = false;
            let n = cqe
                .into_result()
                .map_err(|e| std::io::Error::other(format!("read cqe: {e:?}")))?
                as usize;
            inotify::parse_events(&buffers[slot][..n], |hdr, _name| {
                if hdr.mask & inotify::IN_MODIFY != 0 {
                    record_arrival(event_idx, &timestamps, start, &mut samples);
                    event_idx += 1;
                }
            });
        }

        // Re-arm every drained slot so the queue stays full.
        for slot in 0..depth {
            if !in_flight[slot] && event_idx < cfg.touches {
                let sqe = Sqe::read(fd, &mut buffers[slot], u64::MAX).user_data(slot as u64);
                ring.push(sqe)
                    .map_err(|e| std::io::Error::other(format!("push: {e:?}")))?;
                in_flight[slot] = true;
            }
        }

        if done.load(Ordering::Acquire) && event_idx >= cfg.touches {
            break;
        }
    }

    storm.join().ok();
    inotify::close_fd(fd);
    let _ = std::fs::remove_dir_all(&tree.root);

    report(&format!("iouring-d{depth}"), &mut samples, cfg.touches);
    Ok(())
}
