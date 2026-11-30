---
status: accepted
date: 2026-10-25
---

# Summaries carry what they need to be drawn, and coverage is defined once in the index

A `CellBox` of copies used to leave the area of one copy for the client to look up, so `rectilis
render`, the viewer's scheduler and the still renderer each kept a memo of cell areas, and the
CPU and GPU rasterisers each held their own copy of the coverage formulas, with only the golden
images keeping the two in step. The query already has the child's box in hand where it emits the
summary (and the skeleton has it in its snapshot), so the index now fills in the area of one copy
(`CellBox::child_area`), and `rectilis_index::style` defines coverage for a `Density` and a
`CellBox`, and when a single copy gets an outline. Rasterisers only turn coverage into pixels.

## Considered options

- **A view-query module between the clients and the index**, owning query construction, the
  area memo and the translation of events into draw primitives. Rejected: the two draw sinks differ
  on purpose (the viewer keeps repetitions and draws them instanced, draws texts and charges GPU
  memory; `rectilis render` expands repetitions and drops texts), and the CLI has only one source
  behind it, so the module would have been a pass-through with two shapes of query in it.
- **Filling `CellBox::area` for copies too** instead of adding a field. Rejected: `area` being
  `None` is how a client tells copies from a node summary (a single copy gets an outline, a node
  does not), and every reader of the type would have changed meaning.

## Consequences

- Behaviour is unchanged: the golden images stay as they are. The area of one copy is still the
  child's own box area, without the placement's magnification, exactly as the clients computed it.
  Whether coverage should apply magnification is a separate question, recorded in the handoff.
- `CellBox` is part of the index's public interface, which the C ABI and the Python wheel (M5)
  will freeze; this change lands before them.
