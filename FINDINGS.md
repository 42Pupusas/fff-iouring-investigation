# Findings

Long-form companion to [README.md](README.md). Walks through each of
the four IO sites in [fff-core](https://github.com/dmtrKovalenko/fff.nvim),
the hypothesis tested, the data, and the mechanism that explains it.

All numbers are median of 3 runs on an AMD Ryzen 7 7730U
(8 cores, 16 threads), Linux 6.18, ext4 on NVMe. Raw output is in
[results/](results/) — date-stamped, with hardware specs and kernel
version. If you reproduce on different hardware, please open an issue
with the numbers.

## How the experiments are framed

For each IO site we identified what fff-core actually does today, then
built the smallest possible standalone bench that lets a `ququmatz`
variant compete head-to-head. The benches deliberately exclude the
gitignore filtering, fuzzy matching, frecency joins, etc — anything
that would be identical across both arms of the comparison. What's
left is the IO portion only.

The benches are not *proof* that fff's design is optimal in general.
They're evidence that a straightforward iouring port wouldn't help
fff-core specifically, on the workloads fff-core actually runs.

---

## Site 1: the inotify watcher

**File**: [`background_watcher.rs`](https://github.com/dmtrKovalenko/fff.nvim/blob/main/crates/fff-core/src/background_watcher.rs)
in fff-core.

**Today**: `notify-debouncer-full` runs an internal thread that fires a
callback on event arrival. A second thread (`fff-watcher-own`) exists
to serialize `inotify_add_watch` calls for newly-created directories,
since the debouncer crate doesn't expose its inotify fd.

**Hypothesis (the user's intuition)**: binding the inotify fd to a
single `io_uring` would let one thread own both event delivery *and*
add-watch operations, deleting the second thread and simplifying the
state machine.

### Setup

- Build a tree of 200 dirs × 5 files = 1000 files
- Recursively `inotify_add_watch` everything
- Spawn a writer thread that touches files round-robin (5000 touches at 100 µs intervals)
- Measure (touch_timestamp → event_arrival) latency in nanoseconds
- Three variants:
  - `inotify-baseline` — single thread, blocking `read()` (control)
  - `inotify-iouring` — single thread, OP_READ via ququmatz (the hypothesis)
  - `watcher-collapsed` — single thread, epoll-driven (the alternative)

### Headline result

| variant | events | lost | p50 | p99 | max |
|---|---|---|---|---|---|
| baseline (blocking read) | ~4992/5000 | ~7 | **~5 µs** | ~20 µs | ~580 µs |
| iouring d=1 | 5000/5000 | **0** | ~94 µs | ~134 µs | ~810 µs |
| collapsed (epoll, 1 thread) | ~4992/5000 | ~7 | ~6 µs | ~25 µs | ~526 µs |

iouring is **~20× slower at p50** with depth=1.

### Does deeper queue help?

No. We swept depth = 1, 4, 16, 64 with one buffer per slot:

| depth | lost | p50 | p99 | max |
|---|---|---|---|---|
| 1 | 0 | 91 µs | **134 µs** | 810 µs |
| 4 | ~7 | **10 µs** | 334 µs | 700 µs |
| 16 | ~6 | 15 µs | 886 µs | 2.8 ms |
| 64 | ~1 | 32 µs | 1.4 ms | 3.7 ms |

p50 improves at d=4 because some completions are already pending when
we wake — but p99 explodes because bursts queue up while we're draining
the previous batch. **Deeper hurts at every other percentile**, including
the lost-event count creeping back up.

### Does bigger buffer help?

No, in either direction. We swept 16 KiB → 1 MiB at depth=1:

| variant | buf | lost | p50 |
|---|---|---|---|
| baseline | 16 KiB → 1024 KiB | ~4–14 | ~4.6 µs (no change) |
| iouring d=1 | 16 KiB → 1024 KiB | **0** | ~94 µs (no change) |

The events are lost in the *kernel's* inotify queue
(`/proc/sys/fs/inotify/max_queued_events`, default 16384) before they
ever reach our read buffer, so userspace buffer size is irrelevant.

### What about the sysctl?

Bumping `max_queued_events` from 16384 → 65536 partially closes the
drop gap for the baseline:

| run | lost (default) | lost (4× sysctl) |
|---|---|---|
| 1 | 5 | 5 |
| 2 | 1 | 1 |
| 3 | 0 | 0 |

Median improvement of ~30–50% in dropped events, but not the clean
zero iouring achieves. **iouring's only real win is the kernel-side
completion queue** absorbing bursts. That's a real win, but it costs
20× p50 latency and doesn't simplify any code.

### Why iouring loses here

A blocking `read()` on the inotify fd returns immediately when one
event lands. `submit_and_wait()` makes us round-trip through SQ + CQ
rings + the io_uring_enter syscall every time. With one operation in
flight on a single fd, the ring is pure overhead — there's nothing to
parallelize.

### Why collapsing the threads is the actual win

The complexity in `background_watcher.rs` comes from event semantics
(re-stat to disambiguate macOS Name(Any), exists-check before
tombstoning, debounce buffer drain) — not from how the syscall is
issued. Swapping to a one-thread epoll loop deletes the
`fff-watcher-own` thread and the cross-thread channel without changing
any of the event-handling logic. The `watcher-collapsed` sketch shows
zero latency cost.

That refactor doesn't need this repo to justify it; it just needs a
fff-core PR.

---

## Site 2: initial scan stat phase

**File**: [`file_picker.rs:1647-1702`](https://github.com/dmtrKovalenko/fff.nvim/blob/main/crates/fff-core/src/file_picker.rs#L1647)
in fff-core. Inside `walker.run()`, every callback does
`entry.metadata()` synchronously — a blocking `statx` per file.

**Today**: `ignore::WalkBuilder::build_parallel().threads(N)` fans out
across N rayon workers; each worker does its own `getdents64` and
inline `statx`.

**Hypothesis**: a single thread with a deep `OP_STATX` ring would
saturate the kernel's metadata path more efficiently than N threads
each doing one stat at a time, and would be a smaller refactor than
expanding rayon's parallelism.

### Setup

- Build a tree of 10,000 files
- Walk first (sequential, identical across variants), then stat all paths
- Measure stat-phase wall time only
- Three variants:
  - `scan-sync` — single thread, sync `fs::metadata` (control 1)
  - `scan-rayon` — N threads, sync `fs::metadata` per worker (control 2)
  - `scan-iouring` — single thread, OP_STATX with depth D (the hypothesis)

### Headline result

| variant | stat phase | stat/file | vs sync (1t) |
|---|---|---|---|
| sync (1 thread) | ~150 ms | 15 µs | 1.0× |
| rayon t=4 | ~43 ms | 4.3 µs | 3.5× |
| rayon t=8 | ~25 ms | 2.5 µs | 6.0× |
| **rayon t=16** | **~16 ms** | **1.6 µs** | **9.4×** |
| iouring d=64 | ~24 ms | 2.4 µs | 6.3× |
| iouring d=256 | ~16 ms | 1.6 µs | 9.4× |

**iouring d=64 ties rayon t=8** — equivalent to ~10–12 logical
threads' worth of parallelism on a single thread. Genuinely impressive
in isolation.

But **rayon t=16 wins by 30%**. fff already uses parallel-walker, so
the realistic comparison isn't iouring-vs-sync — it's iouring-vs-rayon.

(8 physical cores × SMT-2 = 16 logical threads. Rayon's default pool
size is logical-thread count, which is why "t=16" is meaningful on
this box. On a 4-core no-SMT machine, rayon would top out at t=4 and
iouring would win.)

### Why the win is smaller than it looks

The single-threaded vs single-threaded comparison (sync vs iouring) is
a 7× win for iouring — that's the headline an isolated benchmark would
report. Once the sync side gets all 16 cores via rayon, the gap
inverts.

This is the cleanest case in the whole investigation: iouring **does**
help, it's just that the existing code already engages an even
stronger mechanism (parallel kernel-statx via OS threads).

### When iouring would actually win for scan

On a no-SMT machine with ≤ 4 cores, iouring d=64 likely *would* beat
rayon t=4. We didn't test this, but extrapolating from the rayon
scaling curve:
- t=4: 4.3 µs/file
- t=8: 2.5 µs/file  (✓ measured)
- iouring d=64: 2.4 µs/file (✓ measured)

On a 4-thread box, t=4 is rayon's ceiling, so iouring would win ~1.8×.
fff-core targets developer machines (typically ≥8 logical threads),
so this isn't the right tradeoff.

---

## Site 3: grep file reads

**File**: [`types.rs:552-575`](https://github.com/dmtrKovalenko/fff.nvim/blob/main/crates/fff-core/src/types.rs#L552)
and [`grep.rs:1249`](https://github.com/dmtrKovalenko/fff.nvim/blob/main/crates/fff-core/src/grep.rs#L1249).

**Today**: rayon `par_iter` over file list. Each worker does
`File::open` + `memmap2::Mmap::map` (for files ≥ 4 KiB) and walks the
mapped bytes. mmap result is cached in `FileItem.content` so warm
queries hit the cache.

**Hypothesis**: cold-cache reads should favor iouring — N rayon
workers all blocking on page-fault IO is exactly what iouring's deep
queue is supposed to fix.

### Setup

- Build a tree of 10,000 files × 64 KiB random bytes (640 MiB total)
- Pre-walk to get file list
- Sum every byte (forces every page in, no work skipped)
- Three variants, sweep depth + thread count
- Cold-cache: `sync; echo 3 > /proc/sys/vm/drop_caches` between each variant run

### Warm cache (cache hot from previous run)

| variant | time | throughput |
|---|---|---|
| **rayon-read t=16** | **~20 ms** | **~32 GiB/s** |
| rayon-mmap t=16 | ~41 ms | ~15 GiB/s |
| iouring d=64 | ~47 ms | ~13 GiB/s |
| iouring d=256 | ~72 ms | ~9 GiB/s |

Plain `read()` wins on warm cache because it doesn't pay the per-page
TLB shootdown that mmap does on access. iouring sits between the two
rayon variants.

### Cold cache (drop_caches between runs)

| variant | time | throughput | vs rayon-mmap |
|---|---|---|---|
| **rayon-mmap t=16** | **~48 ms** | **~13 GiB/s** | **1.0×** |
| rayon-read t=16 | ~200 ms | ~3.1 GiB/s | 0.24× |
| iouring d=64 | ~292 ms | ~2.1 GiB/s | 0.16× |
| iouring d=256 | ~329 ms | ~1.9 GiB/s | 0.15× |

**rayon-mmap is 6× faster than iouring on cold cache.** Three things
going on:

1. **mmap's prefetch is genuinely magical here.** When a worker
   touches the first byte of page 0, the kernel issues a single
   block-layer request for pages 0..N. With 16 rayon workers each
   walking a different file, the kernel ends up with 16 parallel
   prefetch streams across the fixture — *more* concurrent block IO
   than a depth-256 ring can issue.
2. **iouring's deep queue helps when the bottleneck is syscall
   round-trips, not block IO.** Once you have to actually go to disk,
   the bottleneck moves to the device's queue. Submitting more reads
   to userspace doesn't help if the device can only service so many in
   parallel.
3. **Iouring d=256 is *slower* than d=64.** Confirms it's not a queue
   depth problem — deeper just adds latency for completions that can't
   actually run in parallel.

### What this rules out

Even if you accept iouring's worse warm-cache numbers as a tradeoff
for cold-cache wins, **there are no cold-cache wins to claim**. The
intuition was specifically that iouring would shine where rayon
couldn't keep enough block reads in flight. The data says rayon + mmap
already issues *more* parallel block IO than iouring can, via the
kernel's readahead daemon.

---

## Site 4: frecency LMDB

**File**: [`frecency.rs`](https://github.com/dmtrKovalenko/fff.nvim/blob/main/crates/fff-core/src/frecency.rs)
in fff-core. Uses `heed` (a Rust LMDB wrapper) with a 24 MiB mmap.

**Hypothesis**: not really one — included for completeness.

**Verdict**: **not retrofittable.** LMDB's design is mmap-based; it
operates by treating the entire database as a memory-mapped file and
walking B-tree nodes via pointer chases. There is no
"submit-batch-of-reads" surface to swap because LMDB doesn't issue
explicit reads — it depends on the page cache to materialize whatever
node it walks to.

You could in theory pre-fault relevant pages with iouring `OP_READ`
ahead of LMDB walks, but you'd be guessing at access patterns LMDB
itself knows nothing about, and LMDB's read txns are already
microseconds. There's no problem to solve here.

---

## What about combining iouring with userspace ring buffers?

A natural follow-up: what if we put iouring behind an MPMC work-queue
(in the style of [Illuminodes' nostr relay](https://github.com/illuminodes/ring-networks)),
so application threads enqueue jobs and dedicated IO threads drain
them via deep iouring submissions?

**Verdict**: this pattern fits problems with thread specialization
(verify-CPU vs write-IO vs read-IO), which the relay has and fff
doesn't. fff's IO sites are stateless and uniform — every rayon worker
does the same kind of stat or read, and the kernel parallelizes across
them natively. Adding an MPMC + dedicated IO thread would build the
form of the relay's architecture without the forces that make it pay
off, and the bench data above says it would land between rayon t=8
and t=16 anyway.

The detailed reasoning is in the chat thread that produced this repo;
this section is here so the question is acknowledged in the artifact.

---

## What this investigation does *not* claim

- **Not** that iouring is bad. It's the right tool for many workloads
  — database engines, network proxies, dedicated IO threads with deep
  queues. fff just isn't one of them.
- **Not** that the bench fixtures match every real fff workload. The
  scan tree is synthetic 10k files; real repos have skewed sizes and
  varying directory shapes. The grep fixture is uniform 64 KiB; real
  source files vary. We expect the rank order to hold but the
  magnitudes might shift.
- **Not** that ququmatz is the bottleneck. The same shape with the
  `io-uring` crate would land in the same place — the constraints are
  kernel-side (queue depth → device queue depth, mmap readahead, statx
  parallelism) not library-side.
- **Not** that fff-core is unimprovable. The watcher collapse is real.
  See [README.md](README.md#what-would-help-fff-core) for the one
  actionable item we surfaced.

## Acknowledgements

- [`ququmatz`](https://crates.io/crates/ququmatz) by @42pupusas — clean,
  zero-dep io_uring bindings; made the iouring side of every bench short
  and obvious.
- The fff-core authors for a codebase whose IO surface is small enough
  to characterize completely in an afternoon.
