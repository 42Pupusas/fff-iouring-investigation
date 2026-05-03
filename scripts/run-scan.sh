#!/usr/bin/env bash
# Scan benchmarks: 3 runs sweeping rayon thread count + iouring depth.
# No root needed.
#
# The sync run is single-threaded (fff with rayon disabled). The rayon
# runs sweep 4/8/16 to show the scaling curve. The iouring run is
# depth=64 (saturation point — see FINDINGS.md).

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="$ROOT/target/release"

if [[ ! -x "$BIN/scan-sync" ]]; then
  echo "release build missing — run: cargo build --release --bins" >&2
  exit 1
fi

FILES=10000

for run in 1 2 3; do
  echo "== scan run $run =="
  "$BIN/scan-sync"  files="$FILES"
  "$BIN/scan-rayon" files="$FILES" threads=4
  "$BIN/scan-rayon" files="$FILES" threads=8
  "$BIN/scan-rayon" files="$FILES" threads=16
  "$BIN/scan-iouring" files="$FILES" depth=64
done
