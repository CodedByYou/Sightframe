#!/bin/sh
# Startup benchmark: time from process start to the first frame with the file
# shown (startup), to health check / keys / folds applied (ready), and peak
# memory. Uses the NOTEPADPRO_STARTUP_PROBE hook.
#   scripts/bench.sh [work-dir]
set -eu
cd "$(dirname "$0")/.."
WORK="${1:-${TMPDIR:-/tmp}/notepadpro-bench}"
mkdir -p "$WORK"
BIN=target/release/notepadpro
[ -x "$BIN" ] || cargo build --release -p notepadpro
cp samples/deploy/prod/Api/appsettings.json "$WORK/small.json"
[ -f "$WORK/big.json" ] || python3 -I - "$WORK" <<'PY'
import json, sys, random
w = sys.argv[1]; random.seed(1)
d = {"Items": [{"Id": i, "Name": "item-%d" % i, "Enabled": i % 3 == 0, "Tags": ["a", "b", "c"],
                "Settings": {"Timeout": random.randint(1, 999), "Url": "https://example.test/api/%d" % i}}
               for i in range(110000)]}
open(w + "/big.json", "w").write(json.dumps(d, indent=2))
line = "2026-11-24 16:20:00.123 [INF] Request finished HTTP/1.1 GET /api/orders?id=12345 - 200 1234 application/json 12.3456ms\n"
with open(w + "/big.log", "w") as f:
    for _ in range(900000): f.write(line)
PY
printf '%-12s %6s %10s %10s %9s\n' file size startup ready peak_mem
for f in small.json big.json big.log; do
  size=$(du -h "$WORK/$f" | cut -f1)
  for i in 1 2 3; do
    out=$( { /usr/bin/time -l perl -e 'alarm 120; exec @ARGV' env NOTEPADPRO_STARTUP_PROBE=1 "$BIN" "$WORK/$f"; } 2>&1 ) || true
    ms=$(echo "$out" | sed -n 's/^startup_ms=//p')
    ready=$(echo "$out" | sed -n 's/^ready_ms=//p')
    rss=$(echo "$out" | awk '/maximum resident set size/{printf "%.0f MB", $1/1048576}')
    printf '%-12s %6s %7s ms %7s ms %9s\n' "$f" "$size" "${ms:-timeout}" "${ready:-timeout}" "$rss"
  done
done
