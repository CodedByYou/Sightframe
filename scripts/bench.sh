#!/bin/sh
# Startup benchmark: time from process start to the first frame with the file
# shown (startup), to health check / keys / folds applied (ready), and peak
# memory. Uses the NOTEPADPRO_STARTUP_PROBE hook.
#   scripts/bench.sh [work-dir]
# HUGE=1 also generates and times a 1.5 GB log in the large-file viewer,
# including a search for errors across the whole file.
# COLD=1 clears the OS file cache (sudo purge, asks for your password once)
# before every run, like the first launch after a reboot: the app binary,
# fonts and the file all come from disk.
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
if [ "${HUGE:-}" = 1 ] && [ ! -f "$WORK/huge.log" ]; then python3 -I - "$WORK" <<'PY'
import random, sys
random.seed(7)
levels = ["INF"] * 90 + ["WRN"] * 8 + ["ERR"] * 2
paths = ["/api/orders", "/api/users", "/health", "/api/reports/daily", "/api/auth/token"]
n = size = 0
with open(sys.argv[1] + "/huge.log", "w") as f:
    while size < 1536 << 20:
        buf = []
        for _ in range(100000):
            n += 1
            lv = random.choice(levels)
            msg = ("System.InvalidOperationException: Sequence contains no elements" if lv == "ERR" else
                   "Request finished HTTP/1.1 GET %s?id=%d - 200 %d application/json %.4fms"
                   % (random.choice(paths), n, random.randint(100, 9999), random.random() * 500))
            buf.append("2026-11-24 %02d:%02d:%02d.%03d [%s] (req-%08x) %s\n"
                       % (n // 3600000 % 24, n // 60000 % 60, n // 1000 % 60, n % 1000, lv, n, msg))
        s = "".join(buf); f.write(s); size += len(s)
PY
fi
FILES="small.json big.json big.log"
[ -f "$WORK/huge.log" ] && FILES="$FILES huge.log"
if [ "${COLD:-}" = 1 ]; then sudo -v; fi
printf '%-12s %6s %10s %10s %9s %s\n' file size startup ready peak_mem search
for f in $FILES; do
  size=$(du -h "$WORK/$f" | cut -f1)
  for i in 1 2 3; do
    # Large logs open in the large-file viewer: also time the Errors search.
    case $f in *.log) search='(?i)\b(ERR|ERROR|FATAL|CRIT|CRITICAL|FAIL|FAILED)\b|Exception' ;; *) search= ;; esac
    if [ "${COLD:-}" = 1 ]; then sync; sudo purge; sleep 2; fi
    out=$( { /usr/bin/time -l perl -e 'alarm 120; exec @ARGV' env NOTEPADPRO_STARTUP_PROBE=1 ${search:+NOTEPADPRO_PROBE_SEARCH="$search"} "$BIN" "$WORK/$f"; } 2>&1 ) || true
    sms=$(echo "$out" | sed -n 's/^search_ms=//p')
    ms=$(echo "$out" | sed -n 's/^startup_ms=//p')
    ready=$(echo "$out" | sed -n 's/^ready_ms=//p')
    rss=$(echo "$out" | awk '/maximum resident set size/{printf "%.0f MB", $1/1048576}')
    printf '%-12s %6s %7s ms %7s ms %9s %s\n' "$f" "$size" "${ms:-timeout}" "${ready:-timeout}" "$rss" "${sms:+$sms ms}"
  done
done
