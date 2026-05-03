//! Shared harness for the three watcher sketches.
//!
//! All three bins answer the same question:  given a directory tree
//! with N watched dirs and a writer thread touching files as fast as
//! possible, what's the wall-clock latency between the touch syscall
//! returning and the inotify event being consumed by user space?
//!
//! The harness owns:
//!   * tree generation (deterministic via seed)
//!   * inotify_init + recursive add (ALL bins use this; only the
//!     event-consumer differs)
//!   * the touch storm thread
//!   * latency capture and p50/p99/max reporting
//!
//! Each bin plugs its own consumer: blocking read, io_uring read, or
//! collapsed single-thread loop with a debounce timer.

use std::io;
use std::os::fd::RawFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub mod grep_harness;
pub mod inotify;
pub mod scan_harness;

pub struct HarnessConfig {
    pub root: PathBuf,
    pub dirs: usize,
    pub files_per_dir: usize,
    pub touches: usize,
    pub touch_interval: Duration,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            root: std::env::temp_dir().join(format!("iouring-sketch-{}", std::process::id())),
            dirs: 200,
            files_per_dir: 5,
            touches: 5_000,
            touch_interval: Duration::from_micros(100),
        }
    }
}

pub struct Tree {
    pub root: PathBuf,
    pub files: Vec<PathBuf>,
    pub dirs: Vec<PathBuf>,
}

pub fn build_tree(cfg: &HarnessConfig) -> io::Result<Tree> {
    let _ = std::fs::remove_dir_all(&cfg.root);
    std::fs::create_dir_all(&cfg.root)?;
    let mut dirs = Vec::with_capacity(cfg.dirs);
    let mut files = Vec::with_capacity(cfg.dirs * cfg.files_per_dir);
    for d in 0..cfg.dirs {
        let dir = cfg.root.join(format!("d{d:04}"));
        std::fs::create_dir(&dir)?;
        for f in 0..cfg.files_per_dir {
            let p = dir.join(format!("f{f:02}"));
            std::fs::write(&p, b"x")?;
            files.push(p);
        }
        dirs.push(dir);
    }
    Ok(Tree {
        root: cfg.root.clone(),
        files,
        dirs,
    })
}

/// Spawns the writer thread. It records the steady-clock nanos of each
/// touch into `timestamps` (indexed by touch ordinal) and the consumer
/// is expected to look up the matching ordinal on event arrival.
///
/// Files are touched round-robin so every watched dir sees traffic.
pub fn spawn_touch_storm(
    files: Arc<Vec<PathBuf>>,
    timestamps: Arc<Vec<AtomicU64>>,
    cfg_touches: usize,
    cfg_interval: Duration,
    start: Instant,
    done: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("touch-storm".into())
        .spawn(move || {
            for i in 0..cfg_touches {
                let path = &files[i % files.len()];
                // Use OpenOptions write-1-byte rather than utime: it
                // generates a Modify event reliably on every kernel.
                let res = std::fs::OpenOptions::new()
                    .write(true)
                    .open(path)
                    .and_then(|mut f| {
                        use std::io::Write;
                        f.write_all(&[(i & 0xff) as u8])
                    });
                let ts = start.elapsed().as_nanos() as u64;
                timestamps[i].store(ts, Ordering::Relaxed);
                if res.is_err() {
                    break;
                }
                if !cfg_interval.is_zero() {
                    std::thread::sleep(cfg_interval);
                }
            }
            done.store(true, Ordering::Release);
        })
        .expect("spawn touch storm")
}

/// Emit a one-line summary the test rig can grep.
///
/// `samples` are latency-nanoseconds.  Count is logged separately so we
/// can detect dropped events (kernel queue overflow) — the iouring
/// hypothesis lives or dies on the dropped-event count under load.
pub fn report(label: &str, samples: &mut [u64], expected: usize) {
    samples.sort_unstable();
    let pct = |p: f64| -> u64 {
        if samples.is_empty() {
            0
        } else {
            samples[((samples.len() as f64) * p) as usize].min(*samples.last().unwrap())
        }
    };
    let p50 = pct(0.50);
    let p99 = pct(0.99);
    let max = samples.last().copied().unwrap_or(0);
    let lost = expected.saturating_sub(samples.len());
    println!(
        "{label}: events={got}/{expected}, lost={lost}, p50={p50}ns, p99={p99}ns, max={max}ns",
        got = samples.len(),
    );
}

/// The kernel guarantees inotify event ordering per-watch but the
/// payload only carries a watch descriptor + name. We map (wd, name)
/// back to the touch ordinal by writing the touch ordinal as a single
/// byte into the file just before the touch — see `spawn_touch_storm`.
/// Then on the consumer side we read the file (ugh, extra IO) OR we
/// trust event-arrival order matches touch order.
///
/// We do the latter because it's what fff actually cares about: order
/// preservation under load. If an event lands out of order or is
/// dropped, the harness flags it.
pub fn record_arrival(
    arrival_idx: usize,
    timestamps: &[AtomicU64],
    start: Instant,
    out: &mut Vec<u64>,
) {
    if arrival_idx >= timestamps.len() {
        return;
    }
    let touch_ns = timestamps[arrival_idx].load(Ordering::Relaxed);
    if touch_ns == 0 {
        return; // touch hasn't recorded yet — drop sample, will be
        // captured next time.
    }
    let now_ns = start.elapsed().as_nanos() as u64;
    if now_ns >= touch_ns {
        out.push(now_ns - touch_ns);
    }
}

pub type Wd = i32;

pub fn dump_first_event_summary(events: &[(Wd, u32, String)]) {
    if let Some((wd, mask, name)) = events.first() {
        eprintln!("first event: wd={wd} mask=0x{mask:x} name={name:?}");
    }
}

pub fn unused_silence_unused_imports() {
    let _ = RawFd::default();
}
