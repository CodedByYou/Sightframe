#!/usr/bin/env python3
"""Summarise `malloc_history -allBySize` output (see scripts/alloc_profile.sh).

Prints:
  1. bytes by owner: the innermost frame from our code or a library we chose
     (gpui editor, tree-sitter, ropey, ...), so "who asked for the memory";
  2. the top call stacks by bytes, each shortened to its meaningful frames.

  python3 scripts/alloc_summary.py STACKS.txt [--top N]
"""

import re
import sys
from collections import defaultdict

# Frames from these crates/modules are "owners"; checked innermost first.
OWNERS = [
    "np_formats", "np_core", "np_diff", "np_search", "np_bigfile", "np_track",
    "np_history", "np_iis", "notepadpro",
    "tree_sitter", "gpui_component", "gpui_base", "sum_tree", "ropey",
    "gpui_macos", "gpui",
]
# Frames that say nothing about who allocated.
NOISE = re.compile(
    r"^(alloc|core|std|hashbrown|smallvec|arrayvec|__rust|_rust|rust_|"
    r"<alloc|<core|<std)|::(clone|clone_from|to_owned|to_string|collect|"
    r"from_iter|extend|push|reserve|grow|with_capacity|spec_|fmt)$"
)


def demangle(sym):
    """Readable path from a Rust v0 (`_R...`) or legacy (`_ZN...E`) symbol."""
    if sym.startswith("_ZN"):
        parts, i, s = [], 3, sym
        while i < len(s) and s[i].isdigit():
            j = i
            while s[j].isdigit():
                j += 1
            n = int(s[i:j])
            parts.append(s[j:j + n])
            i = j + n
        parts = [p for p in parts if not re.fullmatch(r"h[0-9a-f]{16}", p)]
        return "::".join(parts)
    if not sym.startswith("_R"):
        return sym
    # v0: pull out the length-prefixed identifiers in order.
    out, i = [], 2
    while i < len(sym):
        if sym[i].isdigit():
            j = i
            while j < len(sym) and sym[j].isdigit():
                j += 1
            n = int(sym[i:j])
            ident = sym[j:j + n]
            if ident and re.fullmatch(r"_?[A-Za-z][A-Za-z0-9_]*", ident):
                out.append(ident.lstrip("_") if ident.startswith("_") and len(ident) > 1 and ident[1].isdigit() is False and False else ident)
                i = j + n
                continue
            i = j
        else:
            i += 1
    # Drop crate-hash-ish leftovers.
    out = [o for o in out if not re.fullmatch(r"[A-Za-z0-9]{12,}", o) or "_" in o]
    return "::".join(out)


def frames(stack):
    res = []
    for f in stack.split(" | "):
        m = re.match(r"0x[0-9a-f]+ \(([^)]*)\) (\S+)(?:\s+(\S+:\d+))?", f.strip())
        if not m:
            continue
        lib, sym, loc = m.group(1), m.group(2), m.group(3) or ""
        name = demangle(sym) if lib == "notepadpro" else f"{sym} [{lib}]"
        res.append((name, loc))
    return res


def owner(fr):
    for name, loc in reversed(fr):
        for o in OWNERS:
            if name.startswith(o + "::") or f"::{o}::" in name or name == o:
                if NOISE.search(name.split("<")[0]):
                    continue
                return o, name, loc
    for name, loc in reversed(fr):
        if "[" in name and not name.startswith(("malloc", "_malloc", "_xzm", "calloc", "realloc")):
            return "system", name, loc
    return "other", fr[-1][0] if fr else "?", ""


def main():
    path = sys.argv[1]
    top = int(sys.argv[sys.argv.index("--top") + 1]) if "--top" in sys.argv else 25
    by_owner = defaultdict(lambda: [0, 0])
    by_site = defaultdict(lambda: [0, 0])
    stacks = []
    total = 0
    head = re.compile(r"^(\d+) calls? for (\d+) bytes: (.*)$")
    for line in open(path, errors="replace"):
        m = head.match(line)
        if not m:
            continue
        calls, size, stack = int(m.group(1)), int(m.group(2)), m.group(3)
        fr = frames(stack)
        o, site, loc = owner(fr)
        total += size
        by_owner[o][0] += size
        by_owner[o][1] += calls
        key = f"{site}  {loc}".strip()
        by_site[key][0] += size
        by_site[key][1] += calls
        stacks.append((size, calls, fr))
    mb = lambda b: f"{b / 1048576:8.1f} MB"
    print(f"Total live malloc/VM: {mb(total)}\n")
    print("By owner (innermost frame from our code or a chosen library):")
    for o, (b, c) in sorted(by_owner.items(), key=lambda x: -x[1][0]):
        print(f"  {mb(b)}  {c:>9} allocs  {o}")
    print(f"\nTop {top} allocation sites:")
    for k, (b, c) in sorted(by_site.items(), key=lambda x: -x[1][0])[:top]:
        print(f"  {mb(b)}  {c:>9} allocs  {k}")
    print(f"\nTop {min(top, 12)} call stacks (meaningful frames, innermost last):")
    for size, calls, fr in sorted(stacks, key=lambda x: -x[0])[: min(top, 12)]:
        keep = [f"{n}  {l}".strip() for n, l in fr if any(n.startswith(o + "::") or f"::{o}::" in n for o in OWNERS)]
        keep = keep[-8:] or [fr[-1][0]]
        print(f"\n  {mb(size)} in {calls} allocs")
        for k in keep:
            print(f"      {k[:160]}")


if __name__ == "__main__":
    main()
