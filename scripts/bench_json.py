#!/usr/bin/env python3
"""Benchmark the editor on a big JSON file, one optimization at a time.

For each configuration (baseline = all optimizations off, each one alone,
all on) it reports the median of several runs of:

  peak      peak memory footprint of the process (/usr/bin/time -l)
  retained  memory footprint after the file is open and analysed, measured
            SETTLE seconds (default 6) after the app settles (macOS
            `footprint`, which unlike RSS leaves out memory the allocator
            could give back)
  first     process start to the first frame showing the text
  ready     process start to health check, folds and keys done
  edit      one typed character until the health check etc. are redone
            (includes the 300 ms pause before re-checking while typing)

Edit and search are timed when the work finishes, not on the next frame:
macOS throttles frames of a covered background window (App Nap).
BIN=path/to/notepadpro benchmarks another build (e.g. the last commit).

The large-log rows (all optimizations on) guard against regressions in the
large-file viewer.

  python3 scripts/bench_json.py [work-dir] [--runs N]
"""

import os
import re
import statistics
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = os.environ.get("BIN") or os.path.join(ROOT, "target", "release", "notepadpro")
# Seconds to wait after the app settles before reading retained memory:
# background work (syntect colouring) must have finished.
SETTLE = float(os.environ.get("SETTLE", "6"))
OPTS = ["lexer", "stream", "lazykeys"]
# Every switch in app/src/opts.rs: all off = the behaviour before today.
ALL_OPTS = OPTS + ["plainlarge"]


def run(path, env_extra, hold_ms=None):
    hold_ms = hold_ms or int((SETTLE + 3) * 1000)
    env = dict(os.environ, NOTEPADPRO_STARTUP_PROBE="1", NOTEPADPRO_PROBE_HOLD_MS=str(hold_ms))
    env.update(env_extra)
    # stderr goes to a file: an undrained pipe fills up and stalls the app
    # whenever it logs, which inflated timings.
    import tempfile
    errf = tempfile.TemporaryFile(mode="w+")
    p = subprocess.Popen(
        ["/usr/bin/time", "-l", BIN, path],
        env=env, stdout=subprocess.PIPE, stderr=errf, text=True,
    )
    # A run whose window gets no frames (hidden/occluded) can stall: kill it.
    import threading
    def kill():
        subprocess.run(["pkill", "-P", str(p.pid)])
        p.kill()
    timer = threading.Timer(150, kill)
    timer.start()
    out_lines = []
    retained = None
    buffers = None
    deadline = time.time() + 180
    # Read stdout until the app says it is holding, then measure footprint.
    while time.time() < deadline:
        line = p.stdout.readline()
        if not line:
            break
        out_lines.append(line.strip())
        if line.strip() == "holding":
            time.sleep(SETTLE)
            child = subprocess.run(["pgrep", "-P", str(p.pid)], capture_output=True, text=True).stdout.split()
            if child:
                fp = subprocess.run(["footprint", child[0]], capture_output=True, text=True).stdout
                b = re.search(r"^\s*([\d.]+)\s+(KB|MB)\s+\S+\s+\S+\s+\S+\s+\S+\s+\d+\s+IOSurface\s*$", fp, re.M)
                if b:
                    buffers = float(b.group(1)) / (1024 if b.group(2) == "KB" else 1)
                m = re.search(r"Footprint:\s+([\d.]+)\s+(KB|MB|GB)", fp)
                if m:
                    v = float(m.group(1))
                    retained = v / 1024 if m.group(2) == "KB" else v * 1024 if m.group(2) == "GB" else v
    rest, _ = p.communicate(timeout=180)
    timer.cancel()
    errf.seek(0)
    err = errf.read()
    out_lines += rest.split("\n")
    out = {}
    for l in out_lines:
        if "=" in l:
            k, v = l.split("=", 1)
            out[k] = v
    m = re.search(r"(\d+)\s+peak memory footprint", err)
    peak = int(m.group(1)) / 1048576 if m else None
    num = lambda k: float(out[k]) if k in out else None
    return {
        "peak": peak,
        "retained": retained,
        "buffers": buffers,
        "first": num("startup_ms"),
        "ready": num("ready_ms"),
        "edit": num("edit_ms"),
        "key": num("key_ms"),
        "search": num("search_ms"),
        "view": out.get("view", "?"),
    }


def median(rows, key):
    vals = [r[key] for r in rows if r.get(key) is not None]
    return statistics.median(vals) if vals else None


def fmt(v, unit):
    if v is None:
        return "–"
    return f"{v:.0f} {unit}" if unit != "s" else f"{v / 1000:.2f} s"


def measure(label, path, off, runs, edit=True, search=None):
    env = {"NOTEPADPRO_OPT_OFF": ",".join(off)} if off else {}
    if search:
        env["NOTEPADPRO_PROBE_SEARCH"] = search
    rows = [run(path, env) for _ in range(runs)]
    if os.environ.get("VERBOSE"):
        for r in rows:
            print("   ", {k: round(v) if isinstance(v, float) else v for k, v in r.items()}, file=sys.stderr)
    if edit:
        e = run(path, dict(env, NOTEPADPRO_PROBE_EDIT="1"))
        for r in rows:
            r["edit"] = e["edit"]
    views = {r["view"] for r in rows}
    print(
        f"| {label} | {fmt(median(rows, 'peak'), 'MB')} | {fmt(median(rows, 'retained'), 'MB')} "
        f"| {fmt(median(rows, 'first'), 'ms')} | {fmt(median(rows, 'ready'), 'ms')} "
        f"| {fmt(median(rows, 'edit'), 'ms') if edit else fmt(median(rows, 'search'), 'ms')} | {'/'.join(sorted(views))} |",
        flush=True,
    )


def run_with(binary, path, env):
    global BIN
    saved, BIN = BIN, binary
    try:
        return run(path, env)
    finally:
        BIN = saved


def cell(before, now, unit):
    def f(v):
        if v is None:
            return "–"
        if unit == "s":
            return f"{v / 1000:.2f} s"
        if unit == "ms" and v < 10:
            return f"{v:.1f} ms"
        return f"{v:.0f} {unit}"
    return f"{f(before)} → {f(now)}"


def all_files(work, runs, old_bin):
    """One table, every file, before → now (see the notes printed below)."""
    errors = r"(?i)\b(ERR|ERROR|FATAL|CRIT|CRITICAL|FAIL|FAILED)\b|Exception"
    files = [
        ("appsettings.json", "small.json", "json"),
        ("web.config", "small.config", "xml"),
        ("serilog.yaml", "small.yaml", "yaml"),
        ("notes.txt", "small.txt", "text"),
        ("JSON", "big.json", "json"),
        ("XML", "big.xml", "xml"),
        ("YAML", "big.yaml", "yaml"),
        ("text", "mid.txt", "text"),
        ("log", "big.log", "log"),
        ("log", "huge.log", "log"),
    ]
    off_all = {"NOTEPADPRO_OPT_OFF": ",".join(ALL_OPTS)}
    print("| File | Size | Peak memory | Settled memory | Window buffers | First frame | Fully ready | Keystroke → on screen | Keystroke → re-checked / search |")
    print("|---|---|---|---|---|---|---|---|---|")
    for label, name, kind in files:
        path = os.path.join(work, name)
        if not os.path.exists(path):
            continue
        size = os.path.getsize(path)
        size_s = f"{size / 1024:.0f} KB" if size < 1 << 20 else f"{size / 1048576:.0f} MB" if size < 1 << 30 else f"{size / 1073741824:.1f} GB"
        log = kind == "log"
        extra = {"NOTEPADPRO_PROBE_SEARCH": errors} if log else {}
        old = [run_with(old_bin, path, extra) for _ in range(runs)] if old_bin else []
        # The old build cannot hold or type: settled memory and keystrokes
        # "before" come from today's build with every switch off.
        proxy = [run(path, dict(off_all, **extra)) for _ in range(max(1, runs - 1))]
        now = [run(path, extra) for _ in range(runs)]
        if not log:
            proxy_edit = [run(path, dict(off_all, NOTEPADPRO_PROBE_EDIT="1")) for _ in range(2)]
            now_edit = [run(path, {"NOTEPADPRO_PROBE_EDIT": "1"}) for _ in range(2)]
        m = median
        last = (lambda rows, k: m(rows, k))
        print(
            f"| {label} | {size_s} "
            f"| {cell(m(old, 'peak') if old else m(proxy, 'peak'), m(now, 'peak'), 'MB')} "
            f"| {cell(m(proxy, 'retained'), m(now, 'retained'), 'MB')} "
            f"| {cell(m(proxy, 'buffers'), m(now, 'buffers'), 'MB')} "
            f"| {cell(m(old, 'first') if old else m(proxy, 'first'), m(now, 'first'), 's')} "
            f"| {cell(m(old, 'ready') if old else m(proxy, 'ready'), m(now, 'ready'), 's')} "
            + (
                f"| read-only | search {cell(m(old, 'search') if old else m(proxy, 'search'), m(now, 'search'), 'ms')} |"
                if log
                else f"| {cell(last(proxy_edit, 'key'), last(now_edit, 'key'), 'ms')} "
                f"| {cell(last(proxy_edit, 'edit'), last(now_edit, 'edit'), 'ms')} |"
            ),
            flush=True,
        )


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    runs = 3
    if "--runs" in sys.argv:
        runs = int(sys.argv[sys.argv.index("--runs") + 1])
        args = [a for a in args if a != str(runs)]
    work = args[0] if args else os.path.join(os.environ.get("TMPDIR", "/tmp"), "notepadpro-bench")
    big = os.path.join(work, "big.json")
    if not os.path.exists(big):
        sys.exit(f"{big} missing: run scripts/bench.sh {work} first")
    only = os.environ.get("ONLY")
    if "--all-files" in sys.argv:
        all_files(work, runs, os.environ.get("OLD_BIN"))
        return
    print(f"26 MB JSON ({big}), median of {runs} runs\n")
    print("| Configuration | Peak | Retained | First frame | Ready | Edit → re-checked | View |")
    print("|---|---|---|---|---|---|---|")
    if os.environ.get("OLD_BIN"):
        old = os.environ["OLD_BIN"]
        global BIN
        new = BIN
        BIN = old
        measure("last commit", big, [], runs)
        BIN = new
    configs = [("baseline (all off)", OPTS)]
    configs += [(f"only {o}", [x for x in OPTS if x != o]) for o in OPTS]
    configs += [("all on", [])]
    for label, off in configs:
        if only and only not in label:
            continue
        measure(label, big, off, runs)
    errors = r"(?i)\b(ERR|ERROR|FATAL|CRIT|CRITICAL|FAIL|FAILED)\b|Exception"
    for name in ["big.log", "huge.log"]:
        p = os.path.join(work, name)
        if os.path.exists(p) and not only:
            print(f"\n{name} (large-file viewer, all on) — last column is search time")
            print("| File | Peak | Retained | First frame | Ready | Search | View |")
            print("|---|---|---|---|---|---|---|")
            if os.environ.get("OLD_BIN"):
                global_bin = globals()["BIN"]
                globals()["BIN"] = os.environ["OLD_BIN"]
                measure(f"{name} (last commit)", p, [], runs, edit=False, search=errors)
                globals()["BIN"] = global_bin
            measure(name, p, [], runs, edit=False, search=errors)


if __name__ == "__main__":
    main()
