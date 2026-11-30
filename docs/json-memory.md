# Big JSON in the editor: where the memory went and what changed

Test file: a generated 26 MB, 1.54 M-line JSON (`scripts/bench.sh` makes it).
Apple-silicon Mac, release build. Reproduce:

```
python3 scripts/bench_json.py [work-dir]          # the tables below
scripts/alloc_profile.sh FILE [out-dir]            # call-stack profiles
```

## Allocation profile by call stack (before)

macOS malloc stack logging (`malloc_history -allBySize`), grouped by call stack
with `scripts/alloc_summary.py`. Retained = still live once the file is open
and analysed (26 MB file); peak = live at the high-water mark (full logging is
too slow for 26 MB, so the peak profile uses a 2.6 MB file of the same shape;
allocations scale with line count).

| Retained, 26 MB, before | MB | Call stack (innermost frames) |
|---|---|---|
| Editor per-line wrap index | 157 + 14 | `gpui_base::…::TextWrapper::update_wrapped_ranges` → `SumTree<LineItem>` (128 k blocks of 1.25 KB) |
| Syntax colours | 128 | `gpui_component::highlighter::syntect_backend::parse` (one run per token, whole file) |
| Key list | 96 + 59 + 15 + 13 | `np_formats::json::flatten` → `walk` → `Vec<Entry>`, per-key `String`s, `unquote` |
| The text | 32 | `ropey::RopeBuilder::build_at_once` |
| Window buffers | 82 | `IOSurfaceClientCreateChild` (drawing surfaces, same for any file) |
| System files | 265 | `mmap` from CoreUI theme catalog, ICU data, Metal caches, fonts: file-backed and shared, not ours |

| Peak extras, 2.6 MB, before | MB | Call stack |
|---|---|---|
| Token list | 12 | `np_formats::json::parse` → `lex` → `Vec<Token>` |
| Syntax trees | 11 | `json::fold_ranges` → `parse` → `Parser::value` (a second full parse just for folds) |
| Key entries | 12 + 3 | `json::flatten` → `walk` (a third full parse) |
| Text copies | 4 + 4 | `Rope::to_string` in our analysis and in syntect's `update` |

Also: syntect has no incremental mode and re-parses the whole file on every edit.

## The three changes (each behind a switch for benchmarking)

`NOTEPADPRO_OPT_OFF=lexer,stream,lazykeys` turns them off (`app/src/opts.rs`).

1. **lexer**: lazy JSON colouring (`app/src/json_highlight.rs`). The editor
   asks only for the visible lines; each is tokenized from its line start on
   demand. Nothing is stored per token, edits cost nothing, `/* */` comments
   across lines are handled with a bounded look-back. Keys use the theme's
   "property" colour (syntect showed them like values).
2. **stream**: one streaming pass for the health check and folds
   (`crates/np-formats/src/json_stream.rs`), reading the editor's rope chunk
   by chunk: no copy of the text, no token list, no syntax tree. It reports
   exactly what the tree parser reports (same messages, ranges, lines,
   columns, order), checked by tests that also split the text into 1-, 2-, 3-
   and 7-byte chunks.
3. **lazykeys**: for files of 1 MB and up, the key list (a string per
   setting) is built only while the Keys panel is open and freed when it
   closes. Smaller files always have it (the status bar shows "Keys N").

## Benchmarks (median of 3)

Peak = peak memory footprint; retained = `footprint` 6 s after settling; edit =
one typed character until the health check, folds and keys are redone
(includes the 300 ms typing pause). "Last commit" is the build before these
changes (it has no hold/edit probe, so retained and edit are blank there; the
"baseline" row is today's build with all three switched off).

| 26 MB JSON | Peak | Retained | First frame | Ready | Edit → re-checked |
|---|---|---|---|---|---|
| last commit | 841 MB | – | 194 ms | 1424 ms | – |
| baseline (all off) | 840 MB | 671 MB | 202 ms | 913 ms | 1038 ms |
| only lexer | 839 MB | 519 MB | 186 ms | 827 ms | 864 ms |
| only stream | 1008 MB | 669 MB | 189 ms | 875 ms | 786 ms |
| only lazykeys | 841 MB | 521 MB | 184 ms | 625 ms | 644 ms |
| **all on** | **553 MB** | **401 MB** | 184 ms | **446 ms** | **495 ms** |

Two things in this table are not explained by live allocations:

- **"Only stream" peaks higher (1008 MB).** The same happens with colouring
  and streaming on but the key list built eagerly (`OPT_OFF=lazykeys`: peak
  ~1000 MB, retained ~575 MB; this is also what opening the Keys panel on a
  26 MB file costs). Yet the call-stack peak at 2.6 MB is *lower* than the
  baseline in both cases (184 and 177 MB live vs 196 MB): the token list is
  gone. So the extra peak at 26 MB is process footprint the allocator holds
  for a while (for example while the key list's vector doubles), not more live
  data. I have not pinned it to a call stack.
- **All on: peak 553 MB vs retained 401 MB.** At the allocation level there
  is no transient (2.6 MB file: 141.7 MB live at the high-water mark vs
  140.9 MB retained). The ~150 MB at 26 MB is footprint released after load,
  likewise not attributed to a call stack.

| Large-log viewer (regression guard) | Peak | Retained | First frame | Indexed | Search all lines |
|---|---|---|---|---|---|
| 102 MB log, last commit | 177 MB | – | 212 ms | 229 ms | 33 ms |
| 102 MB log, now | 175 MB | 132 MB | 212 ms | 228 ms | 27 ms |
| 1.5 GB log, last commit | 181 MB | – | 211 ms | 458 ms | 225 ms |
| 1.5 GB log, now | 181 MB | 137 MB | 217 ms | 452 ms | 221 ms |

## Latest results (all patches), before → now

Same harness, after the gpui-base per-line patches, streamed YAML, the
right-to-left fix and the log-viewer repaint fix. Benchmark windows sat
mostly off-screen and click-through, so nobody using the computer could
disturb them. Median of 3. "Before" is the last commit for peak, first frame,
ready and search; today's build with every switch off for settled memory,
window buffers and keystrokes (the log-viewer and right-to-left fixes have no
switch, so they are on both sides).

| File | Size | Peak memory | Settled memory | Window buffers | First frame | Fully ready | Keystroke → on screen | Keystroke → re-checked / search |
|---|---|---|---|---|---|---|---|---|
| appsettings.json | <1 KB | 118 MB → 113 MB | 114 MB → 112 MB | 33 MB → 33 MB | 0.15 s → 0.13 s | 0.22 s → 0.19 s | 14 ms → 12 ms | 314 ms → 314 ms |
| web.config | 1 KB | 120 MB → 117 MB | 96 MB → 117 MB | 33 MB → 33 MB | 0.13 s → 0.14 s | 0.21 s → 0.20 s | 13 ms → 13 ms | 318 ms → 314 ms |
| serilog.yaml | <1 KB | 118 MB → 115 MB | 115 MB → 114 MB | 33 MB → 33 MB | 0.14 s → 0.12 s | 0.20 s → 0.17 s | 14 ms → 14 ms | 314 ms → 314 ms |
| notes.txt | 2 KB | 100 MB → 113 MB | 114 MB → 113 MB | 33 MB → 33 MB | 0.13 s → 0.12 s | 0.13 s → 0.12 s | 16 ms → 15 ms | 309 ms → 304 ms |
| JSON | 26 MB | 840 MB → 385 MB | 670 MB → 344 MB | 49 MB → 33 MB | 0.18 s → 0.14 s | 1.16 s → 0.38 s | 16 ms → 20 ms | 1092 ms → 516 ms |
| XML | 26 MB | 559 MB → 359 MB | 488 MB → 283 MB | 41 MB → 49 MB | 0.16 s → 0.15 s | 0.89 s → 0.38 s | 16 ms → 16 ms | 374 ms → 374 ms |
| YAML | 26 MB | 694 MB → 377 MB | 488 MB → 377 MB | 49 MB → 49 MB | 0.18 s → 0.16 s | 1.63 s → 0.68 s | 16 ms → 19 ms | 2217 ms → 788 ms |
| text | 5 MB | 129 MB → 139 MB | 140 MB → 139 MB | 33 MB → 33 MB | 0.14 s → 0.14 s | 0.14 s → 0.14 s | 16 ms → 14 ms | 308 ms → 314 ms |
| log | 102 MB | 173 MB → 136 MB | 94 MB → 94 MB | 49 MB → 49 MB | 0.19 s → 0.18 s | 0.20 s → 0.18 s | read-only | search 33 ms → 24 ms |
| log | 1.5 GB | 180 MB → 158 MB | 108 MB → 116 MB | 57 MB → 65 MB | 0.20 s → 0.19 s | 0.42 s → 0.40 s | read-only | search 225 ms → 236 ms |

Window buffers move between 33 and ~65 MB from run to run on their own
(macOS keeps or drops them); settled memory moves with them. The old build
quits the moment it is ready, so its small-file peak is caught early.

## All file types, before → now (earlier run)

`python3 scripts/bench_json.py WORK --all-files` (OLD_BIN = last commit's
build). Peak, first frame, ready and search "before" come from the last
commit; settled memory and keystrokes "before" from today's build with every
switch off (the old build cannot stay open or type). Keystroke → on screen is
until the frame showing it is drawn (one display refresh is ~16.7 ms).

| File | Size | Peak | Settled | First frame | Ready | Keystroke → on screen | Keystroke → re-checked / search |
|---|---|---|---|---|---|---|---|
| appsettings.json | 4 KB | 118 → 116 MB | 117 → 116 MB | 0.16 → 0.16 s | 0.23 → 0.22 s | 16 → 16 ms | 314 → 313 ms |
| web.config | 1 KB | 120 → 120 MB | 120 → 119 MB | 0.16 → 0.16 s | 0.23 → 0.23 s | 17 → 16 ms | 310 → 310 ms |
| serilog.yaml | <1 KB | 118 → 117 MB | 118 → 117 MB | 0.15 → 0.16 s | 0.22 → 0.23 s | 17 → 16 ms | 314 → 311 ms |
| notes.txt | 2 KB | 99 → 117 MB | 117 → 117 MB | 0.16 → 0.16 s | 0.16 → 0.16 s | 13 → 12 ms | 312 → 314 ms |
| JSON | 26 MB | 841 → 552 MB | 848 → 552 MB | 0.17 → 0.18 s | 1.37 → 0.45 s | 17 → 17 ms | 885 → 512 ms |
| XML | 26 MB | 556 → 480 MB | 544 → 360 MB | 0.18 → 0.18 s | 0.89 → 0.41 s | 17 → 17 ms | 371 → 374 ms |
| YAML | 26 MB | 697 → 666 MB | 628 → 510 MB | 0.18 → 0.19 s | 1.61 → 0.81 s | 17 → 17 ms | 2136 → 830 ms |
| text | 5 MB | 128 → 147 MB | 147 → 147 MB | 0.16 → 0.17 s | 0.16 → 0.17 s | 14 → 16 ms | 314 → 313 ms |
| log (viewer) | 102 MB | 177 → 175 MB | 133 → 133 MB | 0.22 → 0.22 s | 0.26 → 0.23 s | read-only | search 33 → 26 ms |
| log (viewer) | 1.5 GB | 182 → 181 MB | 137 → 139 MB | 0.23 → 0.21 s | 0.46 → 0.46 s | read-only | search 233 → 226 ms |

- Settled memory moves between runs when the system has free RAM (the 26 MB
  JSON settled at 401 MB in one run and 552 MB in another).
- The old build quits the moment it is ready, so its peak for small text is
  caught early (99 vs 117 MB); compare the settled column.
- Keystrokes are timed 1 s after the file is ready. An earlier run typed at
  once, and plain text (ready at its first frame, nothing to check) then
  showed 61–72 ms per keystroke: that was the app's own startup work, not
  typing. Typed after startup, every file type takes one or two frames.
- Large XML/YAML (8 MB and up) open without colouring now; that is most of
  their gain.

## Allocation profile after (all on)

| Retained, 26 MB, after | MB |
|---|---|
| Editor per-line wrap index (`SumTree<LineItem>`) | 171 |
| The text (ropey) | 35 |
| Window buffers | 82 |
| Fold list (`json_stream`) | 8 |
| Syntax colours, key list | 0 (gone) |

Peak at 2.6 MB: `np_formats` 44 MB → 1 MB; total live 196 → 142 MB, equal to
what is retained.

## What is left, and the option to go further

The largest remaining item is the editor library's per-line wrap index:
~100–140 bytes for every line, kept for the whole file even with wrap off
(the text itself is already drawn for the visible lines only). It lives in
`gpui-base` (`TextWrapper`, `LineItem`, `LineSummary`: 64-bit lengths and
counts). Narrowing those to 32-bit in a patched copy of `gpui-base` would save
an estimated ~75 MB on this file (not measured); making the index lazy for unwrapped text would save
more but touches every coordinate mapping in the editor. Either means
maintaining our own copy of a 150 k-line dependency pinned to 0.11.0.

## gpui-base patches (vendor/gpui-base, see its PATCHES.md)

Two small changes in a vendored copy of gpui-base (made on 0.11.0, carried to 0.12.0):

| 26 MB JSON, median of 3 | Peak | Settled |
|---|---|---|
| Wrap off: unpatched → patched | 568 → 494 MB | 412 → 494 MB (allocator noise, see below) |
| Wrap on: unpatched → patched | 1116 → 982 MB | 646 → 524 MB |

Live allocations by call stack (more reliable than "settled", which includes
freed memory the allocator has not returned yet): the per-line index
(`SumTree<LineItem>`) went from 170.9 MB to 119.7 MB; total live 619 → 568 MB.
Typing, ready and re-check times are unchanged.

The accessibility blow-up below is fixed by the first patch: with an
accessibility client connected the 26 MB file now stays flat at 553 MB and
1–3 % CPU (before: 3–5 GB at 100 % within seconds). Documents over 1 MB are
not exposed to screen readers as one value; smaller ones are unchanged.

## Per-line index, second patch

One-row lines no longer store a row list (vendor/gpui-base/PATCHES.md, patch
3). Live allocations of the editor's per-line index on the 1.5 M-line JSON:

| | Per-line index | Bytes per line |
|---|---|---|
| gpui-base as published | 170.9 MB | ~111 |
| + 32-bit counters | 119.6 MB | ~78 |
| + no row list for one-row lines | **85.5 MB** | ~55 |

Typing stays at one frame per keystroke (8.3 ms at 120 Hz) with wrap off and
on; ready and re-check times are unchanged.

## YAML: streamed check

The YAML health check used to build the full key list (a path string per
value) only to throw it away, copied the whole text first, built a line index
per reported problem, and computed folds over a list of every line. Now
(`np_formats::yaml::check_chunks`) the parser reads the editor's rope chunk by
chunk, the check keeps only the open maps' keys, and folds come from one pass
over the lines; tests check it gives exactly what `check` and `fold_ranges`
give, at any chunking.

| 26 MB YAML, median of 3 | Peak | Settled | Ready | Keystroke → re-checked |
|---|---|---|---|---|
| before (`OPT_OFF=stream`) | 603 MB | 312 MB | 0.81 s | 0.84 s |
| now | 463 MB | 306 MB | 0.68 s | 0.79 s |

The rest of the time is yaml-rust2's parser itself (one character at a time).

## Log viewer: no repaint storm

While indexing or searching, the viewer asked for a new frame on every
display refresh (120 a second), and its indexing loop repainted after every
32 MB chunk. macOS grew the window's drawable pool during that burst and kept
it: a log open held ~82 MB of window buffers against ~33 MB for the editor.
Now indexing repaints at most every 100 ms (and once at the end), search keeps
its 120 ms progress ticker, and the per-frame request is gone; the benchmark
probe no longer asks for every frame while waiting for "ready" either (it
looks every 50 ms), so it does not inflate what it measures. With a log open
the buffers now usually settle at 49 MB (33–82 MB across runs, as for any
window: macOS keeps or drops buffers on its own). Capping gpui's pool at 2
drawables made no consistent difference again, so gpui-pre-apple stays
unpatched.

## Window buffers (looked at, not changed)

macOS keeps the window's drawing buffers (IOSurface) in the Metal layer's
drawable pool: 16–33 MB in normal runs, up to ~82 MB while frames pile up
(as under allocation profiling, or with the window covered and uncovered).
Capping gpui's pool at 2 drawables instead of 3 made no measurable
difference, so gpui-pre-apple is not patched.

## Benchmark windows

Probe runs (`NOTEPADPRO_STARTUP_PROBE`) open the window as a floating,
non-activating panel and never take focus, so the computer stays usable
while benchmarks run. A window behind others is not drawn by macOS, so an
ordinary unfocused window would never produce the first frame.

## 1 GB JSON

Files over 48 MB open in the large-file viewer, never the editor. A 1 GB JSON
(6.4 M items): 173 MB peak, 131 MB settled, first screen 0.2 s, indexed 0.5 s.
It is read-only there, without colouring or validation.

## Found on the way: accessibility makes big files explode (fixed, was not new)

When any Accessibility client is connected (VoiceOver, screen-reading or
window-management utilities, UI automation), the editor library copies the
whole text and splits all of it into accessibility text runs on **every
frame** (`gpui_base` `EditorState` render: `self.text.to_string()` and
`accessibility_text_runs`; stack seen in `sample`:
`Window::draw_roots → MacWindow::a11y_tree_update →
accesskit_consumer::tree::State::update`). On the 26 MB file memory climbs
past 3–5 GB within seconds at 100 % CPU. The build before these changes does
the same (2.95 GB in about a second), so this is not a regression. The app
cannot switch it off from outside: the `Editor` component resets
`value_exposed` on every render, and only a password content type disables it
(which would make screen readers announce a secure field and offer password
AutoFill). The fix belongs in `gpui-base`: expose only the visible range, or
nothing, above a size limit.

## Closing files, many tabs, long sessions (allocator: mimalloc)

**Problem.** Ten files open together (3 small configs, three 26 MB JSON copies,
26 MB XML and YAML, a 5 MB text, a 102 MB log) took ~460 MB. Closing them all
went back to ~190 MB in the first two cycles, but from the third cycle on
closing freed nothing (462 MB closed, 553 MB on the next open).

**Not a leak.** The cycle probe counts editors still alive after closing: 0
every time. Heap profiles at that point show no ropey, sum_tree or app
allocations. `vmmap` shows where it went: "Malloc Large (empty)" 276 MB and
"Malloc Small (empty)" 178 MB, dirty. The macOS allocator kept the freed
regions. `malloc_zone_pressure_relief` (null zone, the default zone, and each of
the 5 zones) returns 0 bytes on this macOS, so it can't be asked to give them back.

**Fix.** The app's global allocator is now mimalloc (`app/src/main.rs`, on every
platform, Windows included). It purges freed pages on its own shortly after they
are freed. Closing a tab also calls `mi_collect(true)` on the UI thread 500 ms
later (`schedule_memory_release`, `app/src/platform_memory.rs`). The UI thread
matters: called from a background thread, closing a 5 MB text file left 141 MB,
because that thread's heap was not the one holding the freed pages; from the UI
thread it is 83 MB. Collecting on the background threads too changed nothing.

**Closing all 10 files, 4 cycles** (`scripts/bench_tabs.py --cycles 4`):

| Phase | System allocator | mimalloc |
|---|---|---|
| open 1 | 460 MB | 435 MB |
| closed 1 | 204 MB | 162 MB |
| open 2 | 482 MB | 443 MB |
| closed 2 | 185 MB | 186 MB |
| open 3 | 462 MB | 503 MB |
| closed 3 | **462 MB** | **173 MB** |
| open 4 | 553 MB | 446 MB |
| closed 4 | **462 MB** | **174 MB** |

**Long session: 20 cycles of the same 10 files.** After closing, memory stays
between 140 and 203 MB with no upward trend (cycle 1: 164 MB, cycle 20: 141 MB),
and 0 editors are alive every time. With the files open it is 429–603 MB; that
spread is how far the background checks have got when the sample is taken, not a
trend (cycle 20: 469 MB).

**Per tab (one open/close each, footprint):**

| Open | Footprint open | After closing |
|---|---|---|
| 1 small config | 73 MB | 73 MB |
| 3 small configs | 117 MB | 133 MB |
| 1 JSON 26 MB | 274 MB | 136 MB |
| 3 JSON 26 MB | 368 MB | 136 MB |
| XML + YAML 26 MB | 332 MB | 147 MB |
| text 5 MB | 135 MB | 83 MB |
| log 102 MB (viewer) | 89 MB | 98 MB |
| all 10 | 431 MB | 170 MB |

A second big JSON tab costs ~45 MB: tabs lay out only when shown, so a
background tab holds its text (rope) and per-line index, not its layout. After
closing, what stays above the bare app is graphics, not documents: after closing
1 big JSON and after closing 1 small file the footprint is 135 vs 131 MB, the
difference being window surfaces (IOSurface 33–82 MB) and GPU memory
("Owned physical footprint (unmapped) (graphics)", ~41 MB), which varies from
run to run for the same empty screen.

**Single files, system allocator → mimalloc, same build** (median of 3; typing
3 runs):

| File | Peak | Settled | First frame | Ready | Keystroke → on screen | Keystroke → re-checked / search |
|---|---|---|---|---|---|---|
| appsettings.json | 114 → 115 MB | 71 → 72 MB | 0.16 → 0.13 s | 0.21 → 0.18 s | 12 → 13 ms | 314 → 315 ms |
| notes.txt | 115 → 115 MB | 72 → 73 MB | 0.13 → 0.14 s | 0.13 → 0.14 s | 17 → 38 ms* | 314 → 313 ms |
| JSON 26 MB | 368 → 324 MB | 367 → 274 MB | 0.15 → 0.14 s | 0.39 → 0.34 s | 25 → 16 ms | 518 → 472 ms |
| XML 26 MB | 360 → 372 MB | 284 → 233 MB | 0.16 → 0.19 s | 0.40 → 0.37 s | 16 → 16 ms | 370 → 365 ms |
| YAML 26 MB | 378 → 319 MB | 377 → 214 MB | 0.18 → 0.15 s | 0.70 → 0.56 s | 16 → 16 ms | 770 → 683 ms |
| text 5 MB | 139 → 137 MB | 139 → 92 MB | 0.13 → 0.15 s | 0.13 → 0.15 s | 12 → 12 ms | 313 → 313 ms |
| log 102 MB | 137 → 140 MB | 109 → 89 MB | 0.17 → 0.19 s | 0.19 → 0.19 s | read-only | search 24 → 24 ms |
| log 1.5 GB | 142 → 166 MB | 99 → 110 MB | 0.19 → 0.16 s | 0.42 → 0.36 s | read-only | search 234 → 215 ms |

\* Noise: 7 more runs each gave the same spread for both allocators
(10–17 ms, one 37 ms outlier each). The 1.5 GB log's +24 MB peak / +11 MB
settled is mostly window buffers (49 → 65 MB in that run).

## Not yet exercised

- Switching a lazily coloured JSON tab to another language goes through
  `rebuild_editors`; that path compiles but has not been run.

## Benchmarking notes

- macOS throttles frames of a covered background window (App Nap), so the
  probe times edits and searches when the work completes, not on the next
  frame. Using the computer during a run no longer skews those numbers.
- The app's stderr goes to a file: an undrained pipe stalls it.
- RSS overstates memory here (freed pages the allocator keeps); retained uses
  `footprint`.
