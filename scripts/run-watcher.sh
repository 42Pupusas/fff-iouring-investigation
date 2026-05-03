#!/usr/bin/env bash
# Watcher benchmarks: 3 runs of each of the 3 watcher variants.
# No root needed. Default inotify sysctls are fine.
#
# Output is grep-friendly; one line per variant per run.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="$ROOT/target/release"

if [[ ! -x "$BIN/inotify-baseline" ]]; then
  echo "release build missing — run: cargo build --release --bins" >&2
  exit 1
fi

for run in 1 2 3; do
  echo "== watcher run $run =="
  "$BIN/inotify-baseline"
  "$BIN/inotify-iouring"
  "$BIN/watcher-collapsed"
done
