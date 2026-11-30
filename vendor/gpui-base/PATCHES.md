# NotePad Pro patches to gpui-base 0.12.0

This is gpui-base 0.12.0 from crates.io (Apache-2.0, see LICENSE-APACHE),
used through `[patch.crates-io]` in the workspace `Cargo.toml`, with these
changes. Search for "NotePad Pro patch" to find them.

1. *(Dropped in 0.12.0.)* **Accessibility on large documents**: upstream
   now exposes only an excerpt around the caret for multi-line documents over
   1 MB (`src/input/base/a11y_text.rs`, upstream #4110), which also keeps
   screen readers working there; our patch exposed nothing above 1 MB.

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

5. **Squiggle colours default to the theme** (upstream 0.12 defaults the
   error colour only; ours also sets warning, info and hint) (`src/input/editor/highlighting.rs`,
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
   it its own way. Default unchanged (on). A pointer past the end of a line
   resolves to the line's last character, so a squiggle there (a trailing
   comma) counted as hovered while the pointer was in empty space far to the
   right: only the squiggle's own bounds count now (lines spanning several
   lines still go by offset), and `hovered_diagnostic_bounds()` gives where it
   is, so the application anchors its card under it.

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

`scripts/vendor_tests.sh` runs this crate's full suite (and gpui-pre's). On
0.12.0 with the nine patches: 1,888 passed, 0 failed (cursor and selection
across wrapped lines, folding, undo/redo, resizing with wrap, the tests for
compact per-line records, including lengths past 32 bits saturating, for fold
ranges across edits, and upstream's new fold merge test).

7. **Typing glow** (new `src/input/base/typing_glow.rs`; hooks in
   `input/base/state.rs`, `input/base/element.rs`, `input/mod.rs`). Optional
   and off unless the application sets the `TypingGlow(true)` global; never
   with reduced motion. A letter typed through the platform input path (not
   a paste, an undo, an IME composition or an edit by the application)
   lights its line: a soft haze, a thin blurred streak and a bright core
   under the text, with a cool fringe on the left and a warm one on the
   right and a short horizontal smear, all fading out over about a third of
   a second (faster typing keeps it brighter). The new letter arrives as a
   pale, wide ghost sliding in from the right over 170 ms while the real
   glyph fades in (its run's colour, `layout_lines`' new `fade` argument),
   and the caret glows. A single caret glides (90 ms) to where it goes, in
   text coordinates so scrolling carries it; jumps of more than 6 lines or
   480 px are not glided. Frames are requested only while one of these is
   moving, so an idle editor does no extra work. With the global off,
   nothing is recorded and rendering is unchanged.

8. **Fold ranges survive typing** (`src/input/editor/display_map/fold_map.rs`,
   `src/input/base/state.rs`). An edit dropped every fold range it touched,
   including all the ranges around it up to the document's root, so the
   fold arrows disappeared while typing. Now ranges around an edit stretch
   with it, and an edit within one line (typing, Enter) keeps the ranges that
   start or end on that line; only an edit over several lines drops the
   ranges starting or ending inside it. A range the highlighter supplies
   for an edit replaces a kept one with the same start (in 0.12.0 upstream's
   own `merge_candidates_for_edit` does this, #4103, and is used as is).
   Folded ranges keep
   the old rule (an edit they touch unfolds them, so an undo or a replace in
   hidden lines shows its result), except typing on a fold's first or last
   line that adds no line. When fold candidates are replaced, a fold that is
   kept takes the new range's end. `set_external_fold_candidates` lets the application supply
   all ranges (NotePad Pro works them out after each edit): edits then only
   shift them and the highlighter is not asked, until the highlighter
   changes. Five new tests. In 0.12.0 the fold map's new `version` counter
   (upstream #4100) is also bumped where these rules change folded ranges.

9. **Tab for the application first** (`src/input/editor/mod.rs`,
   `src/input/base/kind.rs`, exported from `src/input/mod.rs`).
   `EditorState::set_tab_handler` takes a function of the text and the
   selection that may return a `TabEdit` (replace a range, then put the caret
   somewhere), run when Tab is pressed before an inline completion is
   accepted or the line indented; `None` leaves Tab to the editor, and with
   several cursors it is not asked. NotePad Pro uses it for JSON: start the
   next key after a comma, jump from a key to its value. No handler (the
   default): Tab is unchanged.

10. **A key the completion menu takes stops there** (`src/input/editor/mod.rs`,
    `EditorMode::handle_context_menu_action`). gpui-component's completion
    menu calls `propagate()` even for the keys it handles, so Enter on a menu
    item was also typed as a newline after the inserted completion. When the
    menu reports it handled the key, the editor now stops propagation.
