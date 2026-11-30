---
status: accepted
date: 2026-10-25
---

# Depth and zoom are separate axes, on the screen and on the keys

A view of a layout is simplified for two different reasons. **Depth** is the user's choice of how
far below the top cell to open placements; the **level of detail** follows the zoom and summarises
what is too small to draw. Before this decision the two were mixed: the query emitted the same
`CellBox` for a placement at the depth limit and for one below the level of detail
(`boundary || small` in `crates/rectilis-index/src/query.rs`), the viewer drew both in the same
neutral shade, and `+`/`-` changed the zoom although layout engineers expect them to change depth.
A grey box on the screen could not say whether it was there because of the depth or the zoom.

We keep the axes apart:

- Neither moves the other. Changing the depth keeps the camera; zooming keeps the depth.
- The mouse only zooms and pans. Of the keys, the unmodified `0`-`9`, `=`/`+`, `-` and `*` set the
  depth; with Cmd (Ctrl elsewhere) `=` and `-` zoom, as in a browser. `F`, `Home` and the arrows
  stay on the view. egui's own Cmd `=`/`-` user-interface zoom is turned off so it does not take
  those keys.
- Depth counts levels below the top, `0` being the top's own shapes with outlines of what it
  places, the same number as `Query::depth`, the CLI and later the agent interfaces: one number across
  every client, shown on screen.
- The depth is always on the status bar against the top's real depth (`depth_below` of the index):
  `Levels 3 / 7`, or `Levels all (7)`. `+` stops at the bottom, a number at or past it means all,
  and `-` from all goes one level up from the bottom, so no key press leaves the screen unchanged
  without saying so. A preview, which does not know the depth yet, shows `/ ?`.
- A placement cut by the depth and one summarised by the level of detail are drawn differently:
  the depth cut in its own colour, outlined with its cell's name when large enough; the level of
  detail as now. Where both apply, the depth cut wins, as it is the user's choice. This needs the
  reason on the `CellBox`, a change to the index's public interface, so it lands before M5 freezes
  that interface.

## Considered options

- **Count the top as level `1`** (and `0` as its box only). Rejected: one depth number across the
  viewer, CLI and agents is worth more, and the number is on screen.
- **Keep `+`/`-` on zoom and give depth `[`/`]`.** Rejected: users expect
  depth on `+`/`-`; the wheel, pinch and zoom box make zoom keys the lesser need.
- **`Shift+F`/`Ctrl+F` for depth.** Not taken: `F` is the fit, a view key, and `Ctrl+F` is find
  on Windows. Users who want other keys get rebindable keys (roadmap).
- **Shade a depth cut by coverage like a summary.** Rejected: it is what made the two
  indistinguishable.

## Consequences

- Phase 1 (viewer only): the keys, the status text and the clamping. Phase 2 (index and renderers):
  the cut reason on `CellBox`, its colour and labels, and new golden images.
- Phase 2 found four reasons where this decision names two. A preview also reports a box for a
  cell it holds no shapes for and for a cell that places itself, and neither opens on a zoom, so
  neither is a summary. `Cut` has the four, ordered by what answers them: the depth (a key press),
  a cycle (nothing), the level of detail (a zoom), a preview (it may fill in and may not). The
  decision above is unchanged: the depth cut is drawn apart, and the other three are drawn as a
  summary is now.
- Phase 2 part two draws the depth cut apart on three channels rather than on hue alone, since
  hue is not a channel every reader has. It takes its own colour, which is lighter as well as
  cooler than the neutral one, so the two survive a greyscale print and the commoner forms of
  colour blindness; `a_depth_cut_differs_from_neutral_in_lightness_as_well_as_hue` measures that
  gap rather than asserting it in a comment. It is washed flat and not shaded by coverage, which
  is the option rejected above read at its word: a placement a key press closed is a choice, not a
  density. And it keeps its outline however many copies it stands for, where an array the zoom
  summarised has none, so the edge carries the distinction a second time. The flat wash is light,
  so the shapes the top cell draws itself stay readable beneath a closed placement, which is what
  depth `0` showing "the top's own shapes with outlines of what it places" asks for.
- The depth cut gets a coverage buffer of its own in both renderers rather than a second colour
  over the neutral one. Two reasons sharing a buffer add their coverage, and the neutral colour at
  a higher coverage is the colour a denser summary already has, so a covered depth cut would read
  as a dense summary - the very confusion this decision is about.
- Later, on the roadmap: opening a single placement past the depth, and rebindable key presets.
