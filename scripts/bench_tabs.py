#!/usr/bin/env python3
"""Memory with many tabs open, after closing them all, and over repeated cycles.

Opens FILES together, then lets the app's cycle probe (NOTEPADPRO_PROBE_CYCLES)
close every tab and reopen them, N times. At each `open K` / `closed K` line the
footprint of the process is read with macOS `footprint`: the total and the window
buffers (IOSurface). After closing, the probe also reports how many editors are
still alive (should be 0: anything else is a leak).

  python3 scripts/bench_tabs.py [--cycles N] FILE...
"""

import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = os.environ.get("BIN") or os.path.join(ROOT, "target", "release", "notepadpro")


def snapshot(pid):
    fp = subprocess.run(["footprint", str(pid)], capture_output=True, text=True).stdout

    def mb(v, unit):
        v = float(v)
        return v / 1024 if unit == "KB" else v * 1024 if unit == "GB" else v

    total = re.search(r"Footprint:\s+([\d.]+)\s+(KB|MB|GB)", fp)
    cats = {}
    for m in re.finditer(r"^\s*([\d.]+)\s+(KB|MB|GB)\s+\S+\s+\S+\s+\S+\s+\S+\s+\d+\s+(.+?)\s*$", fp, re.M):
        cats[m.group(3)] = cats.get(m.group(3), 0) + mb(m.group(1), m.group(2))
    return {
        "total": mb(total.group(1), total.group(2)) if total else None,
        "buffers": cats.get("IOSurface", 0.0),
    }


def main():
    args = sys.argv[1:]
    cycles = 3
    if "--cycles" in args:
        i = args.index("--cycles")
        cycles = int(args[i + 1])
        del args[i : i + 2]
    files = args
    env = dict(os.environ, NOTEPADPRO_STARTUP_PROBE="1", NOTEPADPRO_PROBE_CYCLES=str(cycles))
    p = subprocess.Popen([BIN, *files], env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    print(f"{len(files)} files, {cycles} open/close cycles\n")
    print("| Phase | Footprint | Window buffers | Editors still alive |")
    print("|---|---|---|---|")
    alive = ""
    for line in p.stdout:
        line = line.strip()
        if line.startswith("live-editors "):
            alive = line.split()[1]
        if re.fullmatch(r"(open|closed) \d+", line):
            s = snapshot(p.pid)
            shown = alive if line.startswith("closed") else ""
            print(f"| {line} | {s['total']:.0f} MB | {s['buffers']:.0f} MB | {shown} |", flush=True)
        if line == "holding":
            break
    p.wait(timeout=60)


if __name__ == "__main__":
    main()
