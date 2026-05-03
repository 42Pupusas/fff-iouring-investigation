//! Collapsed-thread sketch: a single thread owns the inotify fd, the
//! watch-add channel, AND the debounce timer. No iouring.
//!
//! Today's `background_watcher.rs` runs two threads: the
//! notify-debouncer's internal thread (callback fires there) and the
//! `fff-watcher-own` thread which exists only to serialize
//! `inotify_add_watch` for newly-created directories. That split
//! exists because the debouncer crate doesn't expose its inotify fd.
//!
//! Strip the abstraction: own the fd ourselves, multiplex add-watch
//! requests via a `mio`-style strategy *without* mio — we use
//! `epoll_wait` with a small timeout to combine "wait for events" and
//! "wake up to flush debounce buffer" in one syscall.
//!
//! For the harness comparison we don't actually need the debouncer
//! buffer (the touch storm runs without coalescing windows). What we
//! show is that latency is unchanged from the blocking baseline while
//! the structural complexity drops — i.e. the win is shape, not speed.

use std::os::fd::RawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use fff_iouring_investigation::inotify;
use fff_iouring_investigation::{HarnessConfig, build_tree, record_arrival, report, spawn_touch_storm};

const EPOLLIN: u32 = 0x001;
const EPOLL_CTL_ADD: i32 = 1;

#[repr(C, packed)]
struct EpollEvent {
    events: u32,
    data: u64,
}

unsafe extern "C" {
    fn epoll_create1(flags: i32) -> i32;
    fn epoll_ctl(epfd: i32, op: i32, fd: i32, event: *mut EpollEvent) -> i32;
    fn epoll_wait(epfd: i32, events: *mut EpollEvent, maxevents: i32, timeout: i32) -> i32;
    #[link_name = "__errno_location"]
    fn errno_location() -> *mut i32;
}

fn errno() -> i32 {
    unsafe { *errno_location() }
}

fn epoll_setup(inotify_fd: RawFd) -> std::io::Result<RawFd> {
    let ep = unsafe { epoll_create1(0) };
    if ep < 0 {
        return Err(std::io::Error::from_raw_os_error(errno()));
    }
    let mut ev = EpollEvent {
        events: EPOLLIN,
        data: 1,
    };
    let r = unsafe { epoll_ctl(ep, EPOLL_CTL_ADD, inotify_fd, &mut ev) };
    if r < 0 {
        return Err(std::io::Error::from_raw_os_error(errno()));
    }
    Ok(ep)
}

// exists to model the watch-add channel; harness never sends.
enum WatchAdd {
    #[allow(dead_code)]
    Path(std::path::PathBuf),
}

fn main() -> std::io::Result<()> {
    let cfg = HarnessConfig::default();
    let tree = build_tree(&cfg)?;

    // Inotify in non-blocking mode so a spurious epoll wake-up doesn't
    // hang the read.
    let fd = inotify::init(true)?;
    for d in &tree.dirs {
        inotify::add_watch(fd, d, inotify::CORE_MASK | inotify::IN_EXCL_UNLINK)?;
    }
    let ep = epoll_setup(fd)?;
    eprintln!(
        "collapsed: watching {} dirs, {} files (one thread, epoll-driven)",
        tree.dirs.len(),
        tree.files.len()
    );

    // Channel exists only to demonstrate the pattern — under load the
    // owner thread would receive new directory paths from the event
    // handler itself. The harness never sends on it.
    let (_add_tx, add_rx): (mpsc::Sender<WatchAdd>, _) = mpsc::channel();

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
    let mut buf = [0u8; 64 * 1024];
    let mut ev_out = [EpollEvent { events: 0, data: 0 }; 1];

    while event_idx < cfg.touches {
        // 25ms tick — same cadence as today's debouncer. Lets the loop
        // service both inotify reads and (in the real watcher) drain a
        // debounce buffer in one place.
        let n_ready = unsafe { epoll_wait(ep, ev_out.as_mut_ptr(), 1, 25) };
        if n_ready < 0 {
            let e = errno();
            if e == 4 {
                continue;
            }
            return Err(std::io::Error::from_raw_os_error(e));
        }

        if n_ready > 0 {
            // Drain everything available — non-blocking so EAGAIN means done.
            loop {
                match inotify::read_into(fd, &mut buf) {
                    Ok(n) => {
                        inotify::parse_events(&buf[..n], |hdr, _name| {
                            if hdr.mask & inotify::IN_MODIFY != 0 {
                                record_arrival(event_idx, &timestamps, start, &mut samples);
                                event_idx += 1;
                            }
                        });
                    }
                    Err(e) if e.raw_os_error() == Some(11) => break, // EAGAIN
                    Err(e) => return Err(e),
                }
            }
        }

        // In the real watcher this is where we'd drain the debounce
        // buffer + service add-watch requests. The harness keeps it
        // simple by just receiving on a never-sent channel.
        while let Ok(WatchAdd::Path(p)) = add_rx.try_recv() {
            let _ = inotify::add_watch(fd, &p, inotify::CORE_MASK);
        }

        if done.load(Ordering::Acquire) && event_idx >= cfg.touches {
            break;
        }
        // Loop guard: if the storm is finished but events stalled, give
        // up rather than spin forever (timeout in the harness, not real).
        if done.load(Ordering::Acquire) && start.elapsed() > Duration::from_secs(5) {
            break;
        }
    }

    storm.join().ok();
    inotify::close_fd(fd);
    inotify::close_fd(ep);
    let _ = std::fs::remove_dir_all(&tree.root);

    report("collapsed", &mut samples, cfg.touches);
    Ok(())
}
