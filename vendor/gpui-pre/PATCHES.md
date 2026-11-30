# NotePad Pro patches to gpui-pre 0.3.15

This is gpui-pre 0.3.15 from crates.io (Apache-2.0, see LICENSE-APACHE), used
through `[patch.crates-io]` in the workspace `Cargo.toml`, with this change.
Search for "NotePad Pro patch" to find it.

1. **Caret and click mapping on right-to-left text**
   (`src/text_system/line_layout.rs`). `LineLayout::x_for_index`,
   `index_for_x` and `closest_index_for_x` assumed text runs left to right
   (glyph text index growing with x). On Arabic and Hebrew lines every caret
   was drawn at one end of the right-to-left text, and clicks landed one
   character off or at the wrong end. Lines with no right-to-left text keep
   the original code. Lines with it work on character clusters built from the
   glyph positions:
   - each cluster's edges on screen, and its direction taken from where its
     neighbours in text order sit (runs group glyphs by font, not direction,
     so a run can hold a number and the Arabic spaces around it);
   - a caret before a character sits at its leading edge (the right edge for
     Arabic); where the direction changes it goes on the side of the more
     deeply embedded run (approximate embedding levels), so in "رقم 123 تم"
     "after 3" is right of the 3 and "before 1" left of the 1;
   - a click picks the nearest caret, and among carets drawn at the same spot
     the one on the clicked half of the character under the mouse.
   Tests: `app/src/probe_bidi.rs` (built layouts) and the probe
   `NOTEPADPRO_PROBE_BIDI=1` (real fonts: English, Arabic, Arabic with digits,
   mixed, Hebrew, emoji). The editor's selection boxes are ordered left/right
   in vendor/gpui-base (its PATCHES.md, patch 4).

To move to a newer gpui-pre: re-apply this change (or drop it if upstream
fixed right-to-left hit-testing) and update this file.

## Tests

The published package cannot run its own tests: they read two fonts and use
the `util_macros` / `perf` crates from the zed monorepo. `scripts/vendor_tests.sh`
fetches just those (sparse, shallow clone of zed-industries/zed), lays them
out as the monorepo does, and runs the full suite: 501 passed, 2 ignored by
upstream, 0 failed, including 4 new right-to-left mapping tests.
