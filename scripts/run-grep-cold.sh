#!/usr/bin/env bash
# Grep cold-cache benchmarks: 3 runs of each of the 3 grep variants
# with `sync; echo 3 > /proc/sys/vm/drop_caches` between every run.
#
# REQUIRES SUDO. The drop_caches write needs root because it affects
# the kernel page cache for every process on the system. This script
# uses `sudo sh -c '...'` per drop; you'll be prompted once or per
# command depending on your sudoers TTL.
#
# Also requires a higher fd ulimit because the iouring variant
# pre-opens every file (10k > the systemd-default 1024). We bump it
# locally inside the script.
#
# Fixture is ~640 MiB. First run materializes it (slow); subsequent
# runs reuse it. Total wall time ~2 minutes.

set -euo pipefail

if [[ "$EUID" -eq 0 ]]; then
  echo "don't run this script as root — it uses sudo per-drop, by design" >&2
  exit 1
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="$ROOT/target/release"

if [[ ! -x "$BIN/grep-iouring" ]]; then
  echo "release build missing — run: cargo build --release --bins" >&2
  exit 1
fi

# Pre-open all 10k files in the iouring variant needs headroom.
ulimit -n 65536

drop() {
  sudo sh -c 'sync; echo 3 > /proc/sys/vm/drop_caches'
}

for run in 1 2 3; do
  echo "== cold grep run $run =="
  drop; "$BIN/grep-rayon-mmap" files=10000 size_kib=64
  drop; "$BIN/grep-rayon-read" files=10000 size_kib=64
  drop; "$BIN/grep-iouring"    files=10000 size_kib=64 depth=64
  drop; "$BIN/grep-iouring"    files=10000 size_kib=64 depth=256
done

echo
echo "fixture left in ${TMPDIR:-/tmp}/iouring-grep — delete manually if you want to free disk"
