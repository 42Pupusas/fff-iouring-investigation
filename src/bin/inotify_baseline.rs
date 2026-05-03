//! Baseline: a single thread blocks on read() of the inotify fd.
//!
//! This is roughly what `notify-debouncer-full` does on the inside,
//! minus the debouncer ring buffer + 50ms timeout. It exists to give
//! the iouring + collapsed-thread variants something to beat.
//!
//! Output (one line, grep-friendly):
//!   baseline: events=N/EXPECTED, lost=L, p50=Xns, p99=Yns, max=Zns

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use fff_iouring_investigation::inotify;
use fff_iouring_investigation::{HarnessConfig, build_tree, record_arrival, report, spawn_touch_storm};

fn parse_buf_kib() -> usize {
    for arg in std::env::args().skip(1) {
        if let Some(v) = arg.strip_prefix("buf_kib=") {
            return v.parse().unwrap_or(64);
        }
    }
    64
}

fn main() -> std::io::Result<()> {
    let cfg = HarnessConfig::default();
    let buf_kib = parse_buf_kib();
    let tree = build_tree(&cfg)?;

    let fd = inotify::init(false)?;
    for d in &tree.dirs {
        inotify::add_watch(fd, d, inotify::CORE_MASK | inotify::IN_EXCL_UNLINK)?;
    }
    eprintln!(
        "baseline(buf={buf_kib}KiB): watching {} dirs, {} files",
        tree.dirs.len(),
        tree.files.len()
    );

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

    let mut samples = Vec::with_capacity(cfg.touches);
    let mut event_idx = 0usize;
    let mut buf = vec![0u8; buf_kib * 1024];

    while event_idx < cfg.touches {
        // Blocking read — kernel parks us until at least one event.
        let n = inotify::read_into(fd, &mut buf)?;
        inotify::parse_events(&buf[..n], |hdr, _name| {
            // Only count Modify so the ordinal arithmetic matches the
            // touch ordinal one-to-one (the touch storm only writes).
            if hdr.mask & inotify::IN_MODIFY != 0 {
                record_arrival(event_idx, &timestamps, start, &mut samples);
                event_idx += 1;
            }
        });
        // Bail if the storm finished and the kernel queue is now empty.
        if done.load(Ordering::Acquire) && event_idx >= cfg.touches {
            break;
        }
    }

    storm.join().ok();
    inotify::close_fd(fd);
    let _ = std::fs::remove_dir_all(&tree.root);

    report(&format!("baseline-b{buf_kib}"), &mut samples, cfg.touches);
    Ok(())
}
