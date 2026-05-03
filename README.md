# fff-iouring-investigation

Empirical answer to the question: **would `io_uring` improve any of the IO paths in
[fff-core](https://github.com/dmtrKovalenko/fff.nvim)?**

> **TL;DR — no.** I tested four IO sites against `io_uring` (via the zero-dep
> [`ququmatz`](https://crates.io/crates/ququmatz) crate). The current
> rayon + mmap + sync-syscall design wins on every workload measured.
> The structural complexity of `background_watcher.rs` is also unrelated
> to the syscall API, so iouring would not simplify it either.

## Headline numbers

All measured on an AMD Ryzen 7 7730U (8 cores, 16 threads), Linux 6.18,
ext4 on NVMe. Median of 3 runs each. Full tables, methodology, and
caveats in [FINDINGS.md](FINDINGS.md). Raw output for the run in
[results/](results/).

| IO site | current design | iouring variant | winner |
|---|---|---|---|
| Inotify watcher | blocking `read()`, p50 ≈ **5 µs** | OP_READ, p50 ≈ **94 µs** | **current, by 20×** |
| Initial scan (10k files, statx) | rayon t=16, **~16 ms** | OP_STATX d=64, **~24 ms** | **current, by 1.5×** |
| Grep cold-cache (10k × 64 KiB) | rayon + mmap, **~48 ms** | OP_READ d=64, **~292 ms** | **current, by 6×** |
| Frecency LMDB | mmap-backed `heed` txns | (not retrofittable) | n/a |

## Why iouring loses each time

- **Watcher** has one fd at low rate. Deep queues add submit-overhead with no parallelism to gain.
- **Scan** is metadata-bound but the kernel handles parallel `statx` natively — rayon workers saturate it as well as a single-thread iouring submitter.
- **Grep** is bound by block-layer IO on cold cache, but mmap engages the kernel's readahead daemon, which fans out *more* concurrent block reads than a depth-64 ring can issue.
- **LMDB** sits inside `heed`, which has its own mmap-based access pattern. Not retrofittable without forking the dependency.

The detailed mechanism for each is in [FINDINGS.md](FINDINGS.md).

## What *would* help fff-core

One actionable insight survived: **`background_watcher.rs` could collapse its
two-thread split into one thread without iouring.** Today the debouncer's
internal callback thread + the `fff-watcher-own` thread both exist
because `notify-debouncer-full` doesn't expose its inotify fd. Owning
the fd directly + using `epoll_wait` with a 25 ms timeout combines
"wait for events" and "drain the debounce buffer" into one syscall. A
control sketch (`watcher-collapsed`) shows zero latency cost.

That refactor is a fff-core PR; this repo is just the data behind the
recommendation.

## Reproduce on your machine

```bash
# build (release for honest numbers; debug=true is on for perf)
cargo build --release --bins

# watcher: no root needed, default sysctl is fine
./scripts/run-watcher.sh

# scan: no root needed
./scripts/run-scan.sh

# grep cold-cache: needs sudo for echo 3 > /proc/sys/vm/drop_caches
./scripts/run-grep-cold.sh
```

Each script does 3 runs and prints one line per variant per run. See
[results/](results/) for the format.

### Hardware sensitivity

- The grep result is the most hardware-sensitive: a slower disk would
  flatten all variants toward the disk's max throughput, narrowing the
  6× gap. Try it on your laptop SSD before drawing conclusions.
- The scan result depends on core count: with fewer cores, rayon's
  margin over iouring shrinks. On a 4-core box rayon t=4 likely *loses*
  to iouring d=64.
- The watcher result is kernel-side and stable across hardware.

## Why this is a repo and not a PR

There is no code change to land. This is a research note: a hypothesis,
four experiments, four falsifications. The right home is a
[GitHub Discussion](https://github.com/dmtrKovalenko/fff.nvim/discussions)
linking to this repo as the source.

## Crates used

- [`ququmatz`](https://crates.io/crates/ququmatz) — zero-dep io_uring bindings via raw syscalls
- [`rayon`](https://crates.io/crates/rayon) — work-stealing parallelism for the controls

No `libc`, no `nix`, no `tokio`. Linux-only, x86_64-only (ququmatz
constraint). The whole repo is ~900 lines of Rust.

## License

MIT. See [LICENSE](LICENSE).
