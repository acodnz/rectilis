# Errors and exit codes

Every failure carries a **code**: a short name that says what went wrong and never changes. The
command line, the Python extension and the C API answer from the same table, so `unknown_cell`
means one thing wherever it is met. The message beside it is for a person and may be reworded; a
script or an agent compares the code.

A failure carries three things:

- the **code**, one row of the table below;
- the **exit code** of the code's class, which is the number the command line exits with;
- the **limit**, when the failure is a limit that was passed: its name, its value, and what the
  work needed where the engine knows.

## Exit codes

<!-- exits:begin -->
| Exit | Class | What it says |
|---|---|---|
| 0 | success | The command worked. |
| 1 | usage | The request is wrong: an argument, or something an argument names. |
| 2 | input | The input could not be read or was refused: corrupt, unsupported or over a limit. |
| 3 | io | The system failed: the file system, a lock that is held, the GPU or the window, or the work was interrupted. |
| 4 | verdict | Not a failure: `diff` found a difference, `check` a broken rule, `compare` a new violation, `replay` a call that did not reproduce, `rectilis-view --bench` a script that did not run to its end. |
| 101 | internal | The tool itself failed. On the command line this is a panic. |
<!-- exits:end -->

The table is generated from `ExitClass` in the same file as the codes, and a test fails when this
page and it differ. No code is in the `success` or `verdict` class: those are what a run that
worked exits with.

`diff` also exits 2 with a full report, and no error object, when a layer could not be compared:
that is a verdict about the answer, like 4, and not a failure of the run.

## Codes

A code is never renamed and never reused. New failures get new rows, so a caller should treat a
code it does not know by its exit code.

<!-- codes:begin -->
| Code | Exit | Class | Meaning |
|---|---|---|---|
| `invalid_argument` | 1 | usage | An argument, an option or a combination of them is wrong; the message says which. |
| `null_argument` | 1 | usage | A pointer that must not be null was null (C only). |
| `unknown_cell` | 1 | usage | A cell was asked for by a name the layout does not define. |
| `no_top_cell` | 1 | usage | The layout has no top cell and none was named. |
| `several_top_cells` | 1 | usage | The layout has several top cells and none was named. |
| `rule_too_small` | 1 | usage | A rule measures less than the grid can tell apart, so it would report nothing. |
| `halo_out_of_range` | 1 | usage | A rule cannot be read around a region at the edge of the coordinate range. |
| `rounded_placement` | 1 | usage | A placement puts geometry off the database grid, so the walk asked for cannot be exact. |
| `tables_over_budget` | 1 | usage | Opening the index would hold more of its tables than the memory budget allows. |
| `held_over_budget` | 1 | usage | Walking the layout would hold more instance blocks at once than the memory budget allows. |
| `memory_budget_too_small` | 1 | usage | The memory budget is under the least accepted, or cannot hold the image asked for. |
| `invalid_findings_line` | 1 | usage | A line of a findings or waivers file is not a finding or a waiver; the message names the line. |
| `place_not_found` | 1 | usage | A place asked for by name is no cell placed under the top and no text label there, or none was found within the search's limit; the message says which. |
| `several_places` | 1 | usage | A place asked for names several places and none was picked; the error lists them. |
| `invalid_input` | 2 | input | A file the request names could not be understood; the message says why. |
| `invalid_gds` | 2 | input | The GDSII source is malformed. |
| `invalid_oasis` | 2 | input | The OASIS source is malformed. |
| `input_over_limit` | 2 | input | Reading the source would pass one of the reader's limits. |
| `corrupt_index` | 2 | input | The index file is damaged. |
| `stale_index` | 2 | input | The source has changed since the index was built. |
| `index_format_version` | 2 | input | The index was written to another version of the format. |
| `duplicate_cell` | 2 | input | The source defines one cell twice. |
| `cell_cycle` | 2 | input | A cell places itself, directly or through its children. |
| `coordinate_overflow` | 2 | input | A coordinate is outside what the engine holds. |
| `too_many_instances` | 2 | input | One cell holds more instances than the build allows. |
| `depth_exceeded` | 2 | input | The hierarchy is deeper than the limit. |
| `budget_exceeded` | 2 | input | One piece of the work needs more memory than its share of the budget. |
| `unsupported` | 2 | input | The source uses something the engine does not implement. |
| `unit_mismatch` | 2 | input | Two files measure in database units of different size, so they cannot be compared. |
| `not_rectilinear` | 2 | input | Geometry with an edge that is neither horizontal nor vertical reached the rectilinear engine. |
| `not_octilinear` | 2 | input | Geometry with an edge off the forty-five degree directions reached the octilinear engine. |
| `answer_summarised` | 2 | input | A query answered with a summary where shapes were needed. |
| `io` | 3 | io | The file system failed: a read, a write, a rename or a missing file. |
| `index_locked` | 3 | io | Another process holds the index's lock. |
| `cancelled` | 3 | io | The work was cancelled before it finished. |
| `no_gpu_adapter` | 3 | io | No GPU adapter was found to draw with (the viewer only). |
| `no_window` | 3 | io | The window could not be opened (the viewer only). |
| `internal` | 101 | internal | The library itself failed; the call did nothing. Report it. |
<!-- codes:end -->

The table is generated from `ErrorCode` in `crates/rectilis-index/src/error.rs`, and a test fails
when this page and that table differ.

A cell id the index does not have, passed to a call of Python or C, is `invalid_argument`. The
index checks every id it reads from its own tables against its cell count where it reads it, so an
id out of range has come from the caller; `corrupt_index` is kept for damage the index finds in
itself.

## Limits

A failure that is a limit says which one in `limit.name`:

| Name | Code | What is limited |
|---|---|---|
| `table_bytes` | `tables_over_budget` | Bytes of index tables held in memory under the memory budget. `suggested` is the budget that would hold them. |
| `held_bytes` | `held_over_budget` | Bytes of instance blocks a walk holds at once under the memory budget. |
| `memory_budget` | `memory_budget_too_small` | The memory budget itself: `limit` is the budget given and `need` the least accepted, 64 MiB, the same on the command line, in Python and in C. |
| `image_bytes` | `memory_budget_too_small` | Bytes `render` needs to draw and encode the image, against the whole memory budget. |
| `band_bytes` | `memory_budget_too_small` | Bytes the memory budget leaves `render` after the image and the query caches, against what one band of the query needs. `suggested` is the least budget that draws it. |
| `summary_bytes` | `memory_budget_too_small` | Bytes `render` may hold summarising what is too small to draw, which ran out before the image was done. |
| `image_side` | `invalid_argument` | Pixels on one side of the image `render` draws, asked for or worked out from the box. |
| `search_bytes` | `budget_exceeded` | Bytes a placement search holds - its bitsets of the cells, its stack and the repetitions on it - under its share of the memory budget, a sixteenth of it for a go-to. `need` is a floor: the search stopped where it ran out. |
| `block_bytes` | `budget_exceeded` | Bytes a placement search may decode one instance block into. |
| `instances_per_cell` | `too_many_instances` | Instances in one cell during a build. |
| `depth` | `depth_exceeded`, `input_over_limit` | Levels of hierarchy. |
| `shapes`, `vertices`, `instances` | `input_over_limit` | What flattening a GDSII source may emit or visit. |
| `elements`, `vertices`, `string_bytes`, `model_bytes`, `record_bytes`, `inflated_bytes` | `input_over_limit` | What reading or converting an OASIS source may hold. |

`limit` is the value the limit had. `need` is what the work needed and is left out when the engine
stopped without knowing; `need_at_least` says the need is a floor because the work stopped at the
limit. `budget_exceeded` carries numbers only from a placement search (`search_bytes`,
`block_bytes`); elsewhere the engine refuses before it knows them.

## On each surface

**Command line.** With `--json` a failure is one object on stdout, and the process exits with
`exit_code`:

```json
{"error": "unknown cell \"TOP\"", "code": "unknown_cell", "exit_code": 1}
```

`error` is the message. `limit` is present only for a limit:

```json
{"error": "...", "code": "held_over_budget", "exit_code": 1,
 "limit": {"name": "held_bytes", "limit": 67108864, "need": 209715200, "need_at_least": false}}
```

`several_places` also lists the places a go-to named under `places`, each with the number
`--pick` takes, and says under `truncated` whether more were left out.

Without `--json` the message goes to stderr as `error: ...` and the exit code is the same.

**Python.** The exception is a `ValueError`, or an `OSError` for the code `io`, as it has always
been; `diff` has only ever raised `ValueError`, so it still does, even for `io`. It carries `code`, `exit_code` and `limit` (a dictionary with the keys above, or `None`):

```python
try:
    index.cell_id("TOP")
except ValueError as e:
    if e.code == "unknown_cell":
        ...
```

An exception Python itself raises for an argument of the wrong type (`TypeError`) is not the
engine's and has no code; `getattr(e, "code", None)` tells the two apart.

**Viewer.** `rectilis-view` has no error object, and prints its message to stderr, but it exits
with the same numbers: the class of the failure's code. A layout that does not exist is 3 as it is
for `rectilis`, a bad script or budget is 1, no GPU adapter (`no_gpu_adapter`), a window that
cannot be opened (`no_window`), a report that cannot be written (`io`) and a benchmark stopped past
its time limit (`cancelled`) are 3, and
a report that cannot be serialised is 101. A benchmark whose script did not run to its end exits
4: the run worked, wrote its JSON, and that JSON says why, so it is a verdict and not a failure.

**C.** `rectilis_error_code` gives the code and `rectilis_error_exit_code` the exit code.
`rectilis_error_limit` fills a `rectilis_limit` and returns `true` when the failure is a limit;
`need` and `suggested` are to be read only when `has_need` and `has_suggested` are set. In C++
the same three are `code()`, `exit_code()` and `limit()` of `rectilis::Error`, and `need` and
`suggested` of the limit are `std::optional`.
