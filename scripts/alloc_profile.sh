#!/bin/sh
# Allocation profile grouped by call stack, at the memory peak and after the
# app settles, using macOS malloc stack logging (no extra tools needed).
#
#   scripts/alloc_profile.sh FILE [OUT-DIR]
#
# Writes to OUT-DIR (default: a temp dir):
#   peak-stacks.txt     allocations live at the high-water mark, grouped by
#                       identical call stack, largest first
#   retained-stacks.txt allocations still live once settled, grouped likewise
#   *-summary.txt       the same by owner and allocation site
#                       (scripts/alloc_summary.py)
# Set NOTEPADPRO_OPT_OFF (see app/src/opts.rs) to profile a configuration.
set -eu
cd "$(dirname "$0")/.."
FILE=$1
OUT=${2:-$(mktemp -d)}
mkdir -p "$OUT"
PATH="$HOME/.cargo/bin:$PATH" cargo build --profile profiling -p notepadpro >/dev/null
BIN=target/profiling/notepadpro
LOG="$OUT/app.out"
# Full mode logs every malloc/free with its stack, so the high-water mark
# (peak) can be reconstructed afterwards; it slows the app a lot, so use it on
# files of a few MB. MODE=lite records live allocations only (retained
# profile, fast enough for big files).
MODE=${MODE:-full}
MallocStackLogging=$MODE MallocStackLoggingDirectory="$OUT" NOTEPADPRO_STARTUP_PROBE=1 NOTEPADPRO_PROBE_HOLD_MS=600000 \
  "$BIN" "$FILE" >"$LOG" 2>&1 &
PID=$!
# Wait until the file is open and analysed.
i=0
until grep -q '^holding' "$LOG" 2>/dev/null; do
  i=$((i + 1))
  [ $i -gt 600 ] && { echo "app did not settle"; kill $PID; exit 1; }
  sleep 0.5
done
sleep 2
if [ "$MODE" = full ]; then
  malloc_history $PID -allBySize -highWaterMark >"$OUT/peak-stacks.txt" 2>"$OUT/peak.err" || true
fi
malloc_history $PID -allBySize >"$OUT/retained-stacks.txt" 2>"$OUT/retained.err" || true
kill $PID 2>/dev/null || true
rm -rf "$OUT"/stack-logs.* 2>/dev/null || true
for f in peak retained; do
  [ -s "$OUT/$f-stacks.txt" ] &&
    python3 -I scripts/alloc_summary.py "$OUT/$f-stacks.txt" --top 15 >"$OUT/$f-summary.txt"
done
grep -E '_ms=|view=' "$LOG" || true
echo "profile written to $OUT"
