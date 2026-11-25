# NotePad Pro patches to gpui-base 0.11.0

This is gpui-base 0.11.0 from crates.io (Apache-2.0, see LICENSE-APACHE),
used through `[patch.crates-io]` in the workspace `Cargo.toml`, with these
changes. Search for "NotePad Pro patch" to find them.

1. **Accessibility on large documents** (`src/input/base/state.rs`). While an
   accessibility client is connected (VoiceOver, UI automation, many
   utilities), the editor copied its whole text and split it into
   accessibility text runs on every frame. A 26 MB file went past 3–5 GB
   within seconds at 100 % CPU. Documents over `A11Y_MAX_TEXT_BYTES` (1 MB)
   no longer expose their value; smaller ones are unchanged.

3. **One-row lines store no row list** (`text_wrapper.rs`, plus the call
   sites in `input/base/element.rs` and `input/base/state.rs`). Each line's
   soft-wrap rows were a `SmallVec<[Range<usize>; 1]>` (24 bytes) even when
   the line is a single row covering the whole line, which is every line with
   wrap off and nearly every line with it on. They are now
   `Option<Box<Vec<Range<u32>>>>` (8 bytes, `None` for that case), read
   through `LineItem::wrap_rows`, `wrap_row` and `last_wrap_row`. The unused
   `bytes` total in `LineSummary` is removed. On a 1.5 M-line file the index
   went from 119.6 MB to 85.5 MB of live allocations (170.9 MB before both
   patches). The library's tests that build `LineItem`s were updated to the
   new constructor; checked in the app with wrap off and on (loading, typing,
   re-check, wrapped long lines on screen).

4. **Selection boxes on right-to-left text** (`src/input/base/element.rs`).
   A selection inside Arabic ends to the left of where it starts; the box's
   left and right edges are now put in screen order. Goes with the
   right-to-left caret mapping patched in vendor/gpui-pre.

5. **Squiggle colours default to the theme** (`src/input/editor/highlighting.rs`,
   `InputEditorStyle::resolved`). The colours of diagnostic underlines stayed
   transparent unless the app set them, so problems were never underlined.
   They now default to the theme's semantic tokens, like the other editor
   colours do: error to `destructive`, info to `primary`, hint to
   `muted_foreground`, warning to amber (there is no warning token).

6. **Hovered diagnostics for the application** (`src/input/base/state.rs`).
   The editor tracks the diagnostic under the pointer and offers it to a
   built-in popover that renders the message as markdown (so `<modules>` in
   a message disappears as an HTML tag) over the line. A builder switch
   `builtin_diagnostic_popover(false)` keeps it from that popover, and
   `hovered_diagnostic()` returns it regardless, so the application can show
   it its own way. Default unchanged (on).

To move to a newer gpui-base: re-apply these changes to the new version (or
drop them if upstream fixed the problem) and update this file.

2. **Per-line layout records** (`src/input/editor/display_map/text_wrapper.rs`).
   The editor keeps one `LineItem` and one `LineSummary` per line of the
   document, for the whole document. `LineItem::len` and the five
   `LineSummary` counters are now `u32` instead of `usize`. On a 1.5 M-line
   file the index went from 170.9 MB to 119.7 MB of live allocations (−30 %).
   Limits: 4 GB per line, 4 G lines/bytes per document (NotePad Pro opens
   files over 48 MB in its own large-file viewer, never in this editor).
   The library's own tests need test-only crates that were not downloaded,
   so they were not run; the changes were checked in the app with wrap off
   and on (load, type, re-check) and by allocation profile.

## Tests

`scripts/vendor_tests.sh` runs this crate's full suite (and gpui-pre's). With
all four patches: 1,804 passed, 0 failed (cursor and selection across wrapped
lines, folding, undo/redo, resizing with wrap, and the new tests for compact
per-line records, including lengths past 32 bits saturating).
