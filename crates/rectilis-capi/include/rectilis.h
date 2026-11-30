/* SPDX-License-Identifier: MIT OR Apache-2.0 */
/* Generated from crates/rectilis-capi by scripts/gen-capi-header.sh. Do not edit by hand:
 * `scripts/check.sh` regenerates it and fails if it differs. Edit the Rust source instead, where
 * the documentation below comes from. */

#ifndef RECTILIS_H
#define RECTILIS_H

#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>


/**
 * A cell list sorted by name.
 */
#define RECTILIS_CELL_ORDER_NAME 0

/**
 * A cell list sorted by box area, the largest first.
 */
#define RECTILIS_CELL_ORDER_AREA 1

/**
 * A cell list sorted by placements under the top, the most first.
 */
#define RECTILIS_CELL_ORDER_PLACEMENTS 2

/**
 * A cell list sorted by own shapes, the most first.
 */
#define RECTILIS_CELL_ORDER_SHAPES 3

/**
 * A [`RectilisPropertyValue`] that is a real, in `real`.
 */
#define RECTILIS_PROPERTY_REAL 0

/**
 * An unsigned integer, in `uint`.
 */
#define RECTILIS_PROPERTY_UINT 1

/**
 * A signed integer, in `sint`.
 */
#define RECTILIS_PROPERTY_SINT 2

/**
 * Text, UTF-8, in `bytes` and `len`.
 */
#define RECTILIS_PROPERTY_STRING 3

/**
 * Bytes that need not be text, in `bytes` and `len`.
 */
#define RECTILIS_PROPERTY_BYTES 4

/**
 * Which boolean operation. Each operand is the union of its polygons, which is what a layer of a
 * layout means.
 */
typedef enum {
    /**
     * Where both cover.
     */
    RECTILIS_BOOL_OP_AND = 0,
    /**
     * Where either covers.
     */
    RECTILIS_BOOL_OP_OR = 1,
    /**
     * Where the first covers and the second does not.
     */
    RECTILIS_BOOL_OP_NOT = 2,
    /**
     * Where one covers and the other does not.
     */
    RECTILIS_BOOL_OP_XOR = 3,
} rectilis_bool_op;

/**
 * Which rule a `RectilisRule` carries. A tag and not a union, so a language that is not C can
 * declare the struct without having to model one.
 */
typedef enum {
    /**
     * How far apart two separate shapes on a layer must be.
     */
    RECTILIS_RULE_KIND_SPACE = 0,
    /**
     * How wide a shape on a layer must be everywhere.
     */
    RECTILIS_RULE_KIND_WIDTH = 1,
    /**
     * How far inside `by_layer` a shape on `layer` must sit.
     */
    RECTILIS_RULE_KIND_ENCLOSURE = 2,
    /**
     * How much area a merged shape on a layer must hold, in **square** database units.
     */
    RECTILIS_RULE_KIND_AREA = 3,
    /**
     * How much area a **hole** in a layer must hold, in **square** database units. A hole is a
     * void the merged layer encloses: an island inside one is layer rather than void, and a notch
     * open to the outside is not a hole.
     */
    RECTILIS_RULE_KIND_ENCLOSED_AREA = 4,
    /**
     * How long the boundary of a merged shape on a layer must be, in database units, holes
     * counted. Not a foundry constraint and not the area rule in other units: a boundary goes by
     * a shape's extent where an area goes by extent times width, so it clears a long thin sliver
     * and reports a short stub however wide.
     */
    RECTILIS_RULE_KIND_PERIMETER = 5,
} rectilis_rule_kind;

/**
 * What became of one place between two runs of the checks.
 *
 * Reported per place and never per row of either run, because this field has no identity for a
 * violation that survives an edit: a checker numbers its findings per run and the numbers move
 * when anything moves. Matching the geometry needs no identity at all - see
 * `rectilis_findings_compare`.
 */
typedef enum {
    /**
     * Broken in both runs, and the geometry is identical.
     */
    RECTILIS_CHANGE_UNCHANGED = 0,
    /**
     * Broken in both runs, and the geometry differs: worked on and still broken.
     */
    RECTILIS_CHANGE_CHANGED = 1,
    /**
     * Broken in the earlier run only: what the edit fixed.
     */
    RECTILIS_CHANGE_FIXED = 2,
    /**
     * Broken in the later run only: what the edit introduced.
     */
    RECTILIS_CHANGE_NEW = 3,
} rectilis_change;

/**
 * What kind of place a go-to found.
 */
typedef enum {
    /**
     * The point typed.
     */
    RECTILIS_FOUND_KIND_POINT,
    /**
     * The box typed.
     */
    RECTILIS_FOUND_KIND_BOX,
    /**
     * A placement of the cell named.
     */
    RECTILIS_FOUND_KIND_CELL,
    /**
     * A text label whose string matched.
     */
    RECTILIS_FOUND_KIND_TEXT,
} rectilis_found_kind;

/**
 * Which side of a layer's edges the point is on.
 */
typedef enum {
    /**
     * Inside a shape: the distance is the layer's width there.
     */
    RECTILIS_PAIR_KIND_WIDTH,
    /**
     * Outside every shape: the distance is the gap.
     */
    RECTILIS_PAIR_KIND_GAP,
} rectilis_pair_kind;

/**
 * Why a layer asked for was not measured.
 */
typedef enum {
    /**
     * A shape near the point has an edge that is neither horizontal nor vertical.
     */
    RECTILIS_UNMEASURED_WHY_OFF_AXIS,
    /**
     * The width or the gap is wider than the reach, or nothing near enough bounds it.
     */
    RECTILIS_UNMEASURED_WHY_BEYOND_REACH,
} rectilis_unmeasured_why;

/**
 * Every connected piece of an `RectilisRegion`, released with `rectilis_components_free`.
 *
 * Held rather than walked, because the search settles every piece at once and there is nothing
 * to stream. `rectilis_components_at` hands back a borrowed region that lives exactly as long as
 * this handle, so a caller frees this and not the pieces.
 */
typedef struct rectilis_components rectilis_components;

/**
 * Why a call failed. Released with `rectilis_error_free`.
 */
typedef struct rectilis_error rectilis_error;

/**
 * Every violation one check found, released with `rectilis_findings_free`.
 *
 * Held rather than streamed, which is what the `limit` on `rectilis_check` bounds: a die with a
 * million violations is `rectilis check --findings` on the command line, which writes a line per
 * finding as it goes.
 */
typedef struct rectilis_findings rectilis_findings;

/**
 * An opened index. Released with `rectilis_index_close`.
 */
typedef struct rectilis_index rectilis_index;

/**
 * The places a go-to found. Released with `rectilis_located_free`.
 */
typedef struct rectilis_located rectilis_located;

/**
 * What a measure found. Released with `rectilis_measured_free`.
 */
typedef struct rectilis_measured rectilis_measured;

/**
 * Every connected piece of an `RectilisOctRegion`, released with `rectilis_oct_components_free`.
 *
 * As `RectilisComponents` is, and borrowed the same way.
 */
typedef struct rectilis_oct_components rectilis_oct_components;

/**
 * An area of the plane whose edges may be at forty-five degrees, which `RectilisRegion` cannot
 * hold.
 *
 * Held as trapezoids with vertical sides, and measured in halves and eighths of a database unit
 * rather than whole ones, which is what keeps it exact: a vertex where two diagonal edges cross
 * sits at a half unit and no whole-unit answer could place it. Free it with
 * `rectilis_oct_region_free`.
 */
typedef struct rectilis_oct_region rectilis_oct_region;

/**
 * Every place two runs of the checks disagree or agree about, released with
 * `rectilis_places_free`.
 *
 * Holds no geometry of its own: a place names its findings by their position in the two handles
 * given to `rectilis_findings_compare`, so reading one of those findings needs that handle still
 * live. Freeing this handle frees neither of them.
 */
typedef struct rectilis_places rectilis_places;

/**
 * An area of the plane: what a merge or a boolean operation comes to. Released with
 * `rectilis_region_free`.
 *
 * Held as rectangles that tile the area without overlapping, so its area and perimeter are exact
 * however it was arrived at. `rectilis_region_rings` is how it becomes shapes again.
 */
typedef struct rectilis_region rectilis_region;

/**
 * A view document: one place in one layout, which `rectilis-view` opens and `rectilis render
 * --view` draws. Released with `rectilis_view_free`.
 */
typedef struct rectilis_view rectilis_view;

/**
 * An ordered list of views, each with a name and a line of note. Released with
 * `rectilis_view_list_free`.
 */
typedef struct rectilis_view_list rectilis_view_list;

/**
 * The limit a failure hit, as `rectilis_error_limit` fills it.
 */
typedef struct {
    /**
     * Which limit, by a stable name. The string is the error's, valid until the error is freed.
     */
    const char *name;
    /**
     * The value the limit had.
     */
    uint64_t limit;
    /**
     * What the work needed. Read it only when `has_need` is set.
     */
    uint64_t need;
    /**
     * Whether the engine knows the need. A flag and not a 0, because a caller that compared
     * with 0 would take an unknown need for one the limit holds.
     */
    bool has_need;
    /**
     * Set when the work stopped at the limit, so `need` is a floor and not the whole need.
     */
    bool need_at_least;
    /**
     * The memory budget to pass instead. Read it only when `has_suggested` is set.
     */
    uint64_t suggested;
    /**
     * Whether raising the memory budget is the remedy, and `suggested` the budget to pass.
     */
    bool has_suggested;
} rectilis_limit;

/**
 * What a file says about itself.
 */
typedef struct {
    /**
     * Metres per database unit: the physical size of one coordinate step.
     */
    double meters_per_dbu;
    /**
     * User units per database unit, as the file declares them.
     */
    double user_units_per_dbu;
    /**
     * Cells the index holds, ghosts included.
     */
    uint32_t cell_count;
    /**
     * 1 for GDSII, 2 for OASIS.
     */
    uint32_t format;
} rectilis_info;

/**
 * Called once for each of a file's top cells, in the order the index holds them. Return `false`
 * to stop.
 *
 * A list and not a count with an index, for the reason `RectilisLayerKeyFn` gives: these come
 * from a section of the index that is read whole. Nothing here is owned by the caller - a cell
 * is a number - which is why this is a walk rather than the handle `rectilis_region_components`
 * hands back for pieces that have to be freed.
 */
typedef bool (*rectilis_cell_fn)(void *user, uint32_t cell);

/**
 * Called once for each layer one cell's own definition holds, ascending. Return `false` to stop.
 *
 * `records` is how many records the definition holds and `expanded` how many that is once every
 * **repetition** inside it is counted separately. Neither looks below the cell, so these added up
 * over `rectilis_cells` give the file's size in records rather than what the hierarchy holds -
 * `rectilis_cell_layer_totals` answers that. `text` says the count is of texts and not shapes.
 */
typedef bool (*rectilis_layer_count_fn)(void *user,
                                        uint64_t layer,
                                        uint64_t datatype,
                                        bool text,
                                        uint64_t records,
                                        uint64_t expanded);

/**
 * Called once for each layer the hierarchy at a cell holds, ascending. Return `false` to stop.
 *
 * One number and not two, because a hierarchy total has no stored form to report: `expanded`
 * counts a placed cell once per placement, and a repetition inside it once per copy.
 */
typedef bool (*rectilis_layer_total_fn)(void *user,
                                        uint64_t layer,
                                        uint64_t datatype,
                                        bool text,
                                        uint64_t expanded);

/**
 * Called once for each row of a cell list, in the order asked for. Return `false` to stop.
 *
 * `name` is zero-terminated UTF-8, valid only for the call. `area` is the cell's box's area in
 * square database units, 0 for a cell with no box: a `double`, exact up to 2^53, since a box area
 * can pass what 64 bits hold. `placements` is how many times the cell is placed under the top,
 * repetitions counted, and `shapes` what its own definition holds, repetitions expanded, texts
 * not counted.
 */
typedef bool (*RectilisCellRowFn)(void *user,
                                  uint32_t cell,
                                  const char *name,
                                  double area,
                                  uint64_t placements,
                                  uint64_t shapes);

/**
 * A box in database units, `x1 <= x2` and `y1 <= y2`.
 */
typedef struct {
    /**
     * The lower x bound.
     */
    int64_t x1;
    /**
     * The lower y bound.
     */
    int64_t y1;
    /**
     * The upper x bound, inside the box rather than one past it.
     */
    int64_t x2;
    /**
     * The upper y bound, inside the box rather than one past it.
     */
    int64_t y2;
} rectilis_rect;

/**
 * What the index stores about one cell, without reading any of the cell.
 *
 * `rectilis_index_info` is this for the file; the figures here are the ones `rectilis stats` reported
 * per cell and no library call could reach. The name and the box have calls of their own
 * (`rectilis_cell_name`, `rectilis_cell_bbox`) and are not repeated here. The struct is named apart
 * from the call that fills it because C has one namespace for both, and `rectilis_cell_info` is the
 * better name for the call.
 *
 * Whether the index chose to tile the cell is deliberately not here: it is a property of how the
 * index stored the cell rather than of what the file holds, and a caller cannot act on it - every
 * windowed read already uses the tiles where they exist.
 */
typedef struct {
    /**
     * How many shape records the cell's own definition holds, a repetition counted once.
     */
    uint64_t shape_records;
    /**
     * How many text records it holds, a repetition counted once.
     */
    uint64_t text_records;
    /**
     * How many placements it holds, repetitions counted per copy.
     */
    uint64_t instance_count;
    /**
     * How far the hierarchy goes below it: 0 for a cell that places nothing.
     */
    uint32_t depth_below;
    /**
     * It is placed somewhere and never defined, so it holds nothing.
     */
    bool ghost;
} rectilis_cell_figures;

/**
 * Called once for each polygon of a query. Return `false` to stop the walk.
 *
 * `xy` holds `points * 2` coordinates, x then y, and is valid only for the call.
 */
typedef bool (*rectilis_polygon_fn)(void *user,
                                    uint64_t layer,
                                    uint64_t datatype,
                                    const int64_t *xy,
                                    uintptr_t points);

/**
 * Called once for each layer a file uses, ascending. Return `false` to stop.
 *
 * A list and not a count with an index, because the layers come from a section of the index that
 * is read whole: a count and a per-index call would read it once for each layer.
 */
typedef bool (*rectilis_layer_key_fn)(void *user, uint64_t layer, uint64_t datatype);

/**
 * Called once for each layer name a file carries, in file order. Return `false` to stop.
 *
 * `name` is zero-terminated UTF-8, valid only for the call. The ranges are inclusive, and `text`
 * says which table they belong to: with it set they are a textlayer and texttype range rather
 * than a layer and datatype one, so a caller mapping a name onto geometry has to skip those or
 * it will read a layer no shape is on.
 */
typedef bool (*rectilis_layer_name_fn)(void *user,
                                       const char *name,
                                       uint64_t layer_lo,
                                       uint64_t layer_hi,
                                       uint64_t datatype_lo,
                                       uint64_t datatype_hi,
                                       bool text);

/**
 * One value of a property. `kind` is one of the `RECTILIS_PROPERTY_` constants and says which
 * field holds it; the others are zero. `bytes` is valid only for the call it is handed to and is
 * not zero-terminated.
 */
typedef struct {
    /**
     * Which field holds the value.
     */
    uint32_t kind;
    /**
     * A real.
     */
    double real;
    /**
     * An unsigned integer.
     */
    uint64_t uint;
    /**
     * A signed integer.
     */
    int64_t sint;
    /**
     * Text or bytes.
     */
    const uint8_t *bytes;
    /**
     * How many bytes `bytes` points at.
     */
    uintptr_t len;
} rectilis_property_value;

/**
 * Called once for each property. Return `false` to stop.
 *
 * `element` is -1 for a property of the cell itself (or of the file), else the element's place
 * among its cell's shapes, texts and instances in the order the file holds them. `name` is
 * zero-terminated UTF-8 and it and `values` are valid only for the call. A GDSII property is
 * named `S_GDS_PROPERTY`, as OASIS names one: the attribute number, then the value's bytes.
 */
typedef bool (*rectilis_property_fn)(void *user,
                                     int64_t element,
                                     const char *name,
                                     const rectilis_property_value *values,
                                     uintptr_t count);

/**
 * Called once for each text label of a query. Return `false` to stop.
 *
 * `text` is zero-terminated UTF-8, valid only for the call, and `x` and `y` are in output
 * coordinates.
 */
typedef bool (*rectilis_label_fn)(void *user,
                                  uint64_t layer,
                                  uint64_t datatype,
                                  const char *text,
                                  int64_t x,
                                  int64_t y);

/**
 * Called once for each ring of a region's outline. Return `false` to stop.
 *
 * `xy` holds `points * 2` coordinates, x then y, and is valid only for the call. A ring runs
 * anticlockwise for an outer boundary and clockwise for a hole.
 */
typedef bool (*rectilis_ring_fn)(void *user, const int64_t *xy, uintptr_t points);

/**
 * How two files are compared. Zero for each field is the default: a region side chosen from the
 * area, every difference reported, and a pair that fingerprints alike answered at once.
 */
typedef struct {
    /**
     * The side of the square regions the area is walked in, or 0 to choose one.
     */
    uint64_t region_side;
    /**
     * Ignore a difference that vanishes when shrunk by this much on every side.
     */
    uint64_t sliver;
    /**
     * Non-zero compares region by region even when the two cells fingerprint alike.
     */
    uint8_t no_skip_identical;
    /**
     * Non-zero compares every region, instead of reading both hierarchies first and comparing
     * only the regions where they do not already agree.
     */
    uint8_t no_skip_shared;
    /**
     * Layers to compare, as `layer_count` pairs of `layer, datatype`, or null for every layer
     * either file holds.
     *
     * The layers left out are never read, so comparing the metals costs the metals rather than
     * trimming a whole-file answer. A zeroed options struct therefore asks for every layer,
     * which is what a caller that does not know about this field gets.
     */
    const uint64_t *layers;
    /**
     * How many pairs `layers` holds. Ignored when `layers` is null. A list of none is refused,
     * as on every surface: it would compare nothing and report clean.
     */
    uintptr_t layer_count;
} rectilis_diff_options;

/**
 * Called once for each layer a comparison found a difference on. Return `false` to stop.
 *
 * `area` is in square database units, and `at` is the box that layer's difference fits in, in
 * whole database units too.
 */
typedef bool (*rectilis_layer_fn)(void *user,
                                  uint64_t layer,
                                  uint64_t datatype,
                                  uint64_t area,
                                  rectilis_rect at);

/**
 * What a comparison came to.
 */
typedef struct {
    /**
     * The area the difference covers over every layer, in square database units.
     *
     * `UINT64_MAX` means the area is past what 64 bits hold, which needs a difference more than
     * four billion database units on a side.
     */
    uint64_t area;
    /**
     * Layers that differ.
     */
    uint64_t layers;
    /**
     * Regions compared; 0 when the two fingerprinted alike.
     */
    uint64_t regions_compared;
    /**
     * Regions the two hierarchies were shown to share, so nothing in them was read.
     */
    uint64_t regions_skipped;
    /**
     * Non-zero when every layer was compared exactly. Zero means a layer could not be, or a cell's
     * geometry had to be rounded, so the answer is not a verdict on the whole layout.
     */
    uint8_t complete;
    /**
     * Non-zero when the two fingerprinted alike and nothing was compared.
     */
    uint8_t skipped_identical;
    /**
     * Cells whose geometry had to be rounded onto the database grid to be read, which happens
     * under a placement turned by anything but a right angle. Non-zero means the area is wrong
     * by up to a unit on each coordinate where those cells reach, and `complete` is zero.
     */
    uint64_t rounded_cells;
} rectilis_diff_summary;

/**
 * Called once for each layer an octilinear comparison found a difference on. Return `false` to
 * stop.
 *
 * The same shape as `rectilis_layer_fn` and a type of its own because `area_eighths` is in eighths
 * of a square database unit, which is eight times the number the other one is handed. C has no
 * way to keep the two apart but the name, so the name is where the unit is kept.
 *
 * **`at` is in whole database units**, unlike everything else octilinear, and it is the one thing
 * here whose name cannot say so. An octilinear region's own box is in half units, because its
 * extreme can be where two diagonals cross; this one is that box rounded *outward* to whole
 * units, which keeps it a box the difference fits in. Rounding inward would not, which is why the
 * rounding is done here rather than left to a caller.
 */
typedef bool (*rectilis_oct_layer_fn)(void *user,
                                      uint64_t layer,
                                      uint64_t datatype,
                                      uint64_t area_eighths,
                                      rectilis_rect at);

/**
 * What an octilinear comparison came to.
 *
 * The same as `rectilis_diff_summary` but for the unit of its area, and a type of its own for that
 * reason: a field called `area` holding eighths would be eight times what every reader of the
 * other struct expects, and nothing in the struct would say so.
 */
typedef struct {
    /**
     * The area the difference covers over every layer, in eighths of a square database unit.
     *
     * `UINT64_MAX` means the area is past what 64 bits hold, which needs a difference covering
     * more than two billion database units on a side. It is saturated rather than rounded,
     * because a rounded area in a field that says it is exact is the mistake this engine exists
     * to stop - and it cannot mean anything else, since an octilinear area is always a whole
     * number of eighths.
     */
    uint64_t area_eighths;
    /**
     * Layers that differ.
     */
    uint64_t layers;
    /**
     * Regions compared; 0 when the two fingerprinted alike.
     */
    uint64_t regions_compared;
    /**
     * Regions the two hierarchies were shown to share, so nothing in them was read.
     */
    uint64_t regions_skipped;
    /**
     * Non-zero when every layer was compared exactly. Zero means a layer could not be, or a
     * cell's geometry had to be rounded, so the answer is not a verdict on the whole layout.
     */
    uint8_t complete;
    /**
     * Non-zero when the two fingerprinted alike and nothing was compared.
     */
    uint8_t skipped_identical;
    /**
     * Cells whose geometry had to be rounded onto the database grid to be read, which happens
     * under a placement turned by anything but a right angle. Non-zero means the area is wrong by
     * up to a unit on each coordinate where those cells reach, and `complete` is zero.
     *
     * Choosing the octilinear engine does **not** help with this. The rounding happens in the
     * query, before either engine sees a polygon: a shape whose own edges are diagonal comes out
     * of such a placement axis-aligned, so there is nothing left for an engine to refuse or to
     * take exactly.
     */
    uint64_t rounded_cells;
} rectilis_oct_diff_summary;

/**
 * One geometric rule to check a cell against.
 *
 * `layer` and `datatype` name the layer the rule is about, exactly: nothing is expanded, unlike
 * `rectilis check --space 1:50` on the command line. `by_layer` and `by_datatype` are read only
 * when `kind` is `Enclosure` and are the layer the first must sit inside; leave them zero
 * otherwise. `units` is the distance, in database units, and must be two or more - nothing that
 * is not touching is closer than that, so a smaller rule is kept by every layout there is and is
 * refused rather than answered with nothing.
 *
 * For `Area` and `EnclosedArea`, `units` is an **area** in square database units, held to its
 * own floor of two: the
 * smallest shape this grid can hold is one unit by one. That number is also the rule's **reach**,
 * the halo each region is read with, which is sound because a connected shape spanning `n` units
 * holds at least `n` square units: a shape reaching that far past a region keeps the rule. It
 * makes `region_side` matter in a way it does not for the other three - see `rectilis_check`.
 */
typedef struct {
    /**
     * Which of the six rules this is.
     */
    rectilis_rule_kind kind;
    /**
     * The layer the rule is about.
     */
    uint64_t layer;
    /**
     * The datatype of that layer.
     */
    uint64_t datatype;
    /**
     * For `Enclosure`, the layer the first must sit inside; zero otherwise.
     */
    uint64_t by_layer;
    /**
     * For `Enclosure`, the datatype of that layer; zero otherwise.
     */
    uint64_t by_datatype;
    /**
     * The distance the rule measures, in database units. Two or more.
     */
    uint64_t units;
} rectilis_rule;

/**
 * What a whole check came to. Written by `rectilis_findings_summary`.
 */
typedef struct {
    /**
     * Rules that were walked, which is fewer than were given if a limit stopped the check.
     */
    uint64_t rules;
    /**
     * Violations found, which is what `rectilis_findings_count` holds.
     */
    uint64_t findings;
    /**
     * Regions the area was walked in, summed over the rules.
     */
    uint64_t regions;
    /**
     * Violations that reached a region cut and were joined back into one across it. A bound on
     * the memory the walk took and never on the answer.
     */
    uint64_t fused;
    /**
     * The area that was checked. A clean verdict is only of this box.
     */
    rectilis_rect checked;
    /**
     * Non-zero when a limit stopped the walk, so the answer is of what was reached rather than
     * of the whole area.
     */
    uint8_t stopped;
    /**
     * Non-zero when nothing was found over the area walked.
     */
    uint8_t clean;
} rectilis_check_summary;

/**
 * One place, as `rectilis_place_info` writes it.
 *
 * The two counts are part of the answer rather than a detail of it: an edit can split one
 * violation into two or join two into one, so the runs need not agree on how many violations a
 * place holds, and a place is therefore not a pair. `rectilis_place_before` and
 * `rectilis_place_after` give the findings themselves, as positions in the two handles that were
 * compared.
 */
typedef struct {
    /**
     * What became of the place.
     */
    rectilis_change change;
    /**
     * How many findings the earlier run reported here.
     */
    uintptr_t before;
    /**
     * How many the later run reported here.
     */
    uintptr_t after;
} rectilis_place;

/**
 * One place a go-to found, as `rectilis_located_at` fills it.
 */
typedef struct {
    /**
     * What it is.
     */
    rectilis_found_kind kind;
    /**
     * The place itself: the box typed or placed, or a point or a label as a box with no area.
     */
    rectilis_rect place;
    /**
     * The window it is shown in, which `rectilis_view_of` takes as it is.
     */
    rectilis_rect window;
    /**
     * The cell placed, for a placement; 0 otherwise.
     */
    uint32_t cell;
    /**
     * The label's layer, for a label; 0 otherwise.
     */
    uint64_t layer;
    /**
     * The label's texttype, for a label; 0 otherwise.
     */
    uint64_t datatype;
} rectilis_found;

/**
 * The two edges facing each other across a point on one layer, as `rectilis_measured_at` fills
 * it. Each edge is a box with no area along one axis, its lower end first.
 */
typedef struct {
    /**
     * The edge on the left or below.
     */
    rectilis_rect first;
    /**
     * The edge on the right or above.
     */
    rectilis_rect second;
    /**
     * How far apart they are, in database units, in the metric the width and spacing rules use.
     */
    uint64_t distance;
    /**
     * A width or a gap.
     */
    rectilis_pair_kind kind;
    /**
     * The layer measured.
     */
    uint64_t layer;
    /**
     * Its datatype.
     */
    uint64_t datatype;
} rectilis_edge_pair;

/**
 * A layer asked for that was not measured, as `rectilis_measured_unmeasured_at` fills it.
 */
typedef struct {
    /**
     * The layer.
     */
    uint64_t layer;
    /**
     * Its datatype.
     */
    uint64_t datatype;
    /**
     * Why it was not measured.
     */
    rectilis_unmeasured_why why;
} rectilis_unmeasured;

#ifdef __cplusplus
extern "C" {
#endif // __cplusplus

/**
 * The message of an error, valid until it is freed. Never null.
 *
 * # Safety
 * `err` must be a pointer this library gave out and has not freed.
 */
const char *rectilis_error_message(const rectilis_error *err);

/**
 * The machine code of an error: one of the codes in `docs/errors.md`, such as `unknown_cell`.
 * Valid until the error is freed, and never null. A code is never renamed, so this is what a
 * caller compares; the message is for a person.
 *
 * # Safety
 * `err` must be a pointer this library gave out and has not freed.
 */
const char *rectilis_error_code(const rectilis_error *err);

/**
 * The exit code the command line gives the same failure: 1 for a wrong request, 2 for input that
 * could not be read or was refused, 3 for I/O, 101 when the library itself failed.
 *
 * # Safety
 * `err` must be a pointer this library gave out and has not freed.
 */
int32_t rectilis_error_exit_code(const rectilis_error *err);

/**
 * The limit an error hit. Returns `true` and fills `out` when the failure is a limit, and
 * `false`, leaving `out` alone, when it is not or when either pointer is null.
 *
 * # Safety
 * `err` must be null or a pointer this library gave out and has not freed; `out` must be null
 * or point at a writable `RectilisLimit`.
 */
bool rectilis_error_limit(const rectilis_error *err, rectilis_limit *out);

/**
 * Releases an error. Null is allowed and does nothing.
 *
 * # Safety
 * `err` must be null, or a pointer this library gave out and has not freed.
 */
void rectilis_error_free(rectilis_error *err);

/**
 * Releases a string this library gave out. Null is allowed and does nothing.
 *
 * # Safety
 * `s` must be null, or a string this library gave out and has not freed.
 */
void rectilis_string_free(char *s);

/**
 * The library's version, a static string that is never freed.
 */
const char *rectilis_version(void);

/**
 * Opens `path`, building its index first if there is none or it is stale.
 *
 * `index_path` may be null for the default place beside the layout, or in the directory the
 * environment variable `RECTILIS_INDEX_DIR` names when it is set, so that nothing is written
 * beside the layout. `memory_budget` may be 0 for the default (2 GiB); any other value under
 * 64 MiB is `memory_budget_too_small`, as it is on the command line and in Python, whether or
 * not the index has to be built. Returns null on failure.
 *
 * # Safety
 * `path` must be a valid NUL-terminated string; `index_path` must be null or one. `out_err` must
 * be null or point at a writable pointer.
 */
rectilis_index *rectilis_index_open(const char *path,
                                    const char *index_path,
                                    uint64_t memory_budget,
                                    rectilis_error **out_err);

/**
 * Releases an index. Null is allowed and does nothing.
 *
 * # Safety
 * `handle` must be null, or a pointer `rectilis_index_open` gave out and has not freed.
 */
void rectilis_index_close(rectilis_index *handle);

/**
 * What the file says about itself. Writes `out` and returns true on success.
 *
 * # Safety
 * `handle` must be live and `out` must point at a writable `RectilisInfo`.
 */
bool rectilis_index_info(const rectilis_index *handle,
                         rectilis_info *out,
                         rectilis_error **out_err);

/**
 * The file's one top cell, or an error naming the others when it has several.
 *
 * # Safety
 * `handle` must be live and `out` must point at a writable `uint32_t`.
 */
bool rectilis_top_cell(const rectilis_index *handle, uint32_t *out, rectilis_error **out_err);

/**
 * Every top cell of the file: the cells nothing else places.
 *
 * `rectilis_top_cell` is for the common file with one, and fails on a file with several because
 * there is no one answer. This is how a caller learns what those several are - without it the
 * failure names a count and the error's advice, to name a cell, needs a name the caller has no
 * way to get.
 *
 * # Safety
 * `handle` must be live and `each` must be a valid function pointer.
 */
bool rectilis_top_cells(const rectilis_index *handle,
                        rectilis_cell_fn each,
                        void *user,
                        rectilis_error **out_err);

/**
 * Every cell of the file, in the order the index holds them.
 *
 * `rectilis_top_cells` gives the cells nothing places; this gives all of them, which is what a
 * caller needs to ask something of each. The ids are the index's own and nothing promises they
 * run from zero, so this is a walk rather than a range the caller builds from
 * `rectilis_index_info`'s `cell_count`.
 *
 * # Safety
 * `handle` must be live and `each` must be a valid function pointer.
 */
bool rectilis_cells(const rectilis_index *handle,
                    rectilis_cell_fn each,
                    void *user,
                    rectilis_error **out_err);

/**
 * What one cell's own definition holds, per layer, from the counts the index stores.
 *
 * Nothing is read to answer this, and no query could answer it: `rectilis_query_polygons` flattens
 * the hierarchy, so counting its output gives what the hierarchy holds - after reading every
 * shape in the file - and never what a cell stores.
 *
 * # Safety
 * `handle` must be live and `each` must be a valid function pointer.
 */
bool rectilis_cell_layer_counts(const rectilis_index *handle,
                                uint32_t cell,
                                rectilis_layer_count_fn each,
                                void *user,
                                rectilis_error **out_err);

/**
 * What the hierarchy at `cell` holds, per layer, counting a placed cell once per placement.
 *
 * This is how many shapes a chip has, where `rectilis_cell_layer_counts` is how many a file
 * stores: a cell placed eight times contributes its shapes eight times here and once there. The
 * two are easy to confuse and one of them is always the wrong answer to the question asked.
 *
 * Computed from the stored child counts rather than by walking placements, so the cost is one
 * pass over the cells below `cell`. That pass is per call, so asking for every cell of a deep
 * file costs it once each; the question this answers is usually about a top cell.
 *
 * # Safety
 * `handle` must be live and `each` must be a valid function pointer.
 */
bool rectilis_cell_layer_totals(const rectilis_index *handle,
                                uint32_t cell,
                                rectilis_layer_total_fn each,
                                void *user,
                                rectilis_error **out_err);

/**
 * The cell list under `top`: every cell its hierarchy reaches, `top` included, one call of
 * `each` a row, sorted by `order` (`RECTILIS_CELL_ORDER_*`), ties by name. The viewer's cell list
 * is these rows. Computed from the stored counts, so nothing is read: one pass over the cells
 * below `top`.
 *
 * # Safety
 * `handle` must be live and `each` must be a valid function pointer.
 */
bool rectilis_cell_rows(const rectilis_index *handle,
                        uint32_t top,
                        uint32_t order,
                        RectilisCellRowFn each,
                        void *user,
                        rectilis_error **out_err);

/**
 * The id of the cell called `name`, or an error.
 *
 * # Safety
 * `handle` must be live, `name` a valid NUL-terminated string, `out` writable.
 */
bool rectilis_cell_by_name(const rectilis_index *handle,
                           const char *name,
                           uint32_t *out,
                           rectilis_error **out_err);

/**
 * The name of a cell, as a string the caller releases with `rectilis_string_free`. Null on
 * failure.
 *
 * # Safety
 * `handle` must be live.
 */
char *rectilis_cell_name(const rectilis_index *handle, uint32_t cell, rectilis_error **out_err);

/**
 * A cell's bounding box. False when the cell holds nothing, which is not an error, so `out_err`
 * is left alone and `out` is not written.
 *
 * # Safety
 * `handle` must be live and `out` must point at a writable `RectilisRect`.
 */
bool rectilis_cell_bbox(const rectilis_index *handle,
                        uint32_t cell,
                        rectilis_rect *out,
                        rectilis_error **out_err);

/**
 * The figures the index stores about one cell: records, placements, depth and whether it is a
 * ghost. Writes `out` and returns true on success.
 *
 * Nothing of the cell is read to answer this, and no query can answer it either: a query reads
 * shapes, and a count of what it hands back is the hierarchy total
 * (`rectilis_cell_layer_totals`), never what the cell itself stores. The placement count, the
 * depth and the ghost flag have no other route at all.
 *
 * `out` is left alone when the call fails, as everywhere in this ABI.
 *
 * # Safety
 * `handle` must be live and `out` must point at a writable `RectilisCellFigures`.
 */
bool rectilis_cell_info(const rectilis_index *handle,
                        uint32_t cell,
                        rectilis_cell_figures *out,
                        rectilis_error **out_err);

/**
 * Every polygon of `cell` that meets `region`, flattened, one call of `each` per polygon.
 *
 * `region` may be null for the whole cell. No feature size and no level of detail, so nothing is
 * summarised away.
 *
 * `exact` asks to be **told** when the engine had to round geometry onto the database grid to
 * read it at all, which happens under a placement that does not carry a database unit onto a
 * database unit - a turn that is not a quarter of a circle, a magnification that is not whole, or
 * a displacement that is not whole: the call then fails with a message naming the cells, after
 * the polygons have been delivered. It does not ask for a better answer - there is none to compute, the format having no
 * coordinates between grid points - so a caller drawing a picture passes `false` and a caller
 * measuring passes `true`. `rectilis_diff_summary` carries the same fact as `rounded_cells`.
 *
 * # Safety
 * `handle` must be live, `region` null or a valid `RectilisRect`, and `each` must be a function
 * that does not unwind.
 */
bool rectilis_query_polygons(const rectilis_index *handle,
                             uint32_t cell,
                             const rectilis_rect *region,
                             bool exact,
                             rectilis_polygon_fn each,
                             void *user,
                             rectilis_error **out_err);

/**
 * Every layer and texttype any cell of the file uses, ascending. Writes nothing; calls `each`.
 *
 * Everything else that takes a layer needs numbers, so without this a caller has no way to learn
 * what to pass and has to run the command line to find out - which is what a library is for
 * avoiding.
 *
 * # Safety
 * `handle` must be live and `each` must be a valid function pointer.
 */
bool rectilis_layers(const rectilis_index *handle,
                     rectilis_layer_key_fn each,
                     void *user,
                     rectilis_error **out_err);

/**
 * What the file calls its layers: one call per OASIS LAYERNAME record (19), in file order.
 *
 * No calls at all for GDSII, which carries no layer names, and for an OASIS file with none. That
 * is the answer rather than a failure, which is why this returns true having called nothing.
 *
 * # Safety
 * `handle` must be live and `each` must be a valid function pointer.
 */
bool rectilis_layer_names(const rectilis_index *handle,
                          rectilis_layer_name_fn each,
                          void *user,
                          rectilis_error **out_err);

/**
 * The properties of `cell`: its own first, then each element's in element order, one call per
 * property.
 *
 * No calls at all for a cell with none, which is the answer rather than a failure. They are read
 * only by this call, so a query never pays for them.
 *
 * # Safety
 * `handle` must be live and `each` must be a valid function pointer.
 */
bool rectilis_properties(const rectilis_index *handle,
                         uint32_t cell,
                         rectilis_property_fn each,
                         void *user,
                         rectilis_error **out_err);

/**
 * The file's own properties, in file order, each with `element` -1. None for GDSII.
 *
 * # Safety
 * `handle` must be live and `each` must be a valid function pointer.
 */
bool rectilis_file_properties(const rectilis_index *handle,
                              rectilis_property_fn each,
                              void *user,
                              rectilis_error **out_err);

/**
 * How many properties the file holds in all - its own, every cell's and every element's -
 * written to `out`.
 *
 * # Safety
 * `handle` must be live and `out` must point at a writable `uint64_t`.
 */
bool rectilis_property_count(const rectilis_index *handle, uint64_t *out, rectilis_error **out_err);

/**
 * What the file calls this layer, as a string the caller frees with `rectilis_string_free`.
 *
 * Writes null to `out` and returns true when the file names nothing covering the key: that is an
 * answer and not a failure. `text` picks the table - the geometry names with it clear, the text
 * names with it set - and the first record covering the key wins, which is what the format's own
 * ordering means.
 *
 * # Safety
 * `handle` must be live and `out` must point at a writable `char *`.
 */
bool rectilis_layer_name(const rectilis_index *handle,
                         uint64_t layer,
                         uint64_t datatype,
                         bool text,
                         char **out,
                         rectilis_error **out_err);

/**
 * The text labels of `cell`, one call each. `region` may be null for the whole cell.
 *
 * A label is how a layout says what a net or a pin is called, so a caller that reads the geometry
 * and not the names can describe a shape without being able to say what it is.
 *
 * # Safety
 * `handle` must be live, `each` must be a valid function pointer, and `region` must be null or
 * point at a valid rect.
 */
bool rectilis_labels(const rectilis_index *handle,
                     uint32_t cell,
                     const rectilis_rect *region,
                     rectilis_label_fn each,
                     void *user,
                     rectilis_error **out_err);

/**
 * Releases a region. Null is allowed and does nothing.
 *
 * # Safety
 * `handle` must be null, or a pointer this library gave out and has not freed.
 */
void rectilis_region_free(rectilis_region *handle);

/**
 * One layer of `cell` over `region`, merged into the area it covers. Null on failure.
 *
 * This is where the geometric operations are meant to be used: on a layer of an indexed file,
 * bounded by a region as everything else in the engine is. `region` may be null for the whole
 * cell, which reads all of it.
 *
 * # Safety
 * `handle` must be live and `region` null or a valid rect.
 */
rectilis_region *rectilis_merged_layer(const rectilis_index *handle,
                                       uint32_t cell,
                                       uint64_t layer,
                                       uint64_t datatype,
                                       const rectilis_rect *region,
                                       rectilis_error **out_err);

/**
 * The union of a caller's polygons. Null on failure.
 *
 * # Safety
 * `xy` must hold twice the sum of `ring_points`, which must hold `rings` entries.
 */
rectilis_region *rectilis_merge(const int64_t *xy,
                                const uintptr_t *ring_points,
                                uintptr_t rings,
                                rectilis_error **out_err);

/**
 * `a op b`, each operand the union of its polygons. Null on failure.
 *
 * # Safety
 * Each `xy` must hold twice the sum of its `ring_points`, which must hold its `rings` entries.
 */
rectilis_region *rectilis_boolean(const int64_t *a_xy,
                                  const uintptr_t *a_ring_points,
                                  uintptr_t a_rings,
                                  const int64_t *b_xy,
                                  const uintptr_t *b_ring_points,
                                  uintptr_t b_rings,
                                  rectilis_bool_op op,
                                  rectilis_error **out_err);

/**
 * `a op b` on operands whose edges are at multiples of forty-five degrees, which
 * `rectilis_boolean` refuses. Null on failure.
 *
 * The answer is measured in eighths and halves rather than whole units; see `RectilisOctRegion`.
 * An edge at any other angle is refused, which is curvilinear data and a separate problem.
 *
 * # Safety
 * Each `xy` must hold twice the sum of its `ring_points`, which must hold its `rings` entries.
 */
rectilis_oct_region *rectilis_boolean_oct(const int64_t *a_xy,
                                          const uintptr_t *a_ring_points,
                                          uintptr_t a_rings,
                                          const int64_t *b_xy,
                                          const uintptr_t *b_ring_points,
                                          uintptr_t b_rings,
                                          rectilis_bool_op op,
                                          rectilis_error **out_err);

/**
 * Releases an octilinear region. Null is allowed and does nothing.
 *
 * # Safety
 * `handle` must be null, or a pointer this library gave out and has not freed.
 */
void rectilis_oct_region_free(rectilis_oct_region *handle);

/**
 * The area an octilinear region covers, in **eighths** of a square database unit. Writes `out`
 * and returns true.
 *
 * Eighths and not whole units because a whole number of them cannot hold the answer: two
 * diagonal edges with integer endpoints meet at a half unit, so the smallest area such a shape
 * can have is an eighth. The unit changes; nothing is rounded.
 *
 * # Safety
 * `handle` must be live and `out` must point at a writable `uint64_t`.
 */
bool rectilis_oct_region_area_eighths(const rectilis_oct_region *handle,
                                      uint64_t *out,
                                      rectilis_error **out_err);

/**
 * The length of an octilinear region's boundary, as two numbers in **half** database units:
 * the length is `orthogonal + diagonal * sqrt(2)`.
 *
 * Two out parameters rather than one, because one number cannot hold it. Since 1 and the square
 * root of two are linearly independent over the rationals the pair is unique, so nothing is lost
 * by keeping them apart and only an approximation could put them together - which is the
 * caller's to make, at the edge, where an approximation belongs.
 *
 * # Safety
 * `handle` must be live and both outputs must point at writable `uint64_t`s.
 */
bool rectilis_oct_region_perimeter(const rectilis_oct_region *handle,
                                   uint64_t *out_orthogonal,
                                   uint64_t *out_diagonal,
                                   rectilis_error **out_err);

/**
 * Whether an octilinear region covers nothing. A null handle counts as empty.
 *
 * # Safety
 * `handle` must be null or live.
 */
bool rectilis_oct_region_is_empty(const rectilis_oct_region *handle);

/**
 * How many trapezoids an octilinear region is held as.
 *
 * # Safety
 * `handle` must be null or live.
 */
uintptr_t rectilis_oct_region_trapezoid_count(const rectilis_oct_region *handle);

/**
 * Trapezoid `index` of an octilinear region, in **half** database units. Writes six coordinates
 * to `out` - `x1`, `x2`, `lo1`, `hi1`, `lo2`, `hi2` - and returns true.
 *
 * The sides are vertical, at `x1` and `x2`, and the trapezoid runs from `lo` to `hi` on each.
 * Either side may be degenerate, which is how a triangle is held.
 *
 * # Safety
 * `handle` must be live and `out` must point at six writable `int64_t`s.
 */
bool rectilis_oct_region_trapezoid(const rectilis_oct_region *handle,
                                   uintptr_t index,
                                   int64_t *out,
                                   rectilis_error **out_err);

/**
 * Calls `each` once for every part of an octilinear region put onto the **whole-unit** grid:
 * a superset when `outward`, a subset otherwise.
 *
 * For writing the region to a file. A file's coordinates are integers in its own database unit
 * and a vertex of this region can sit on a half unit, so a file either moves such a vertex or
 * does not hold the region. A caller that writes **both** answers has written the exact region
 * between them, and where the region is already on whole units the two are the same.
 *
 * The parts are polygons and not a merged outline, and the outward ones **overlap** where they
 * grew into each other, so take their union and not their sum. Each part keeps every slope, so
 * what is written is still octilinear and `rectilis_boolean_oct` reads it back.
 *
 * Stop by returning false, as with `rectilis_oct_region_rings`.
 *
 * # Safety
 * `handle` must be live, and `each` must be a function this process can call.
 */
bool rectilis_oct_region_rounded(const rectilis_oct_region *handle,
                                 bool outward,
                                 rectilis_ring_fn each,
                                 void *user,
                                 rectilis_error **out_err);

/**
 * Calls `each` once for every closed ring of an octilinear region's outline, in **half**
 * database units.
 *
 * Anticlockwise for an outer boundary and clockwise for a hole, so twice the signed areas of the
 * rings add up to the area in eighths. The unit is halves because a vertex where two diagonal
 * edges cross is at a half unit and is not a whole-unit point at all.
 *
 * # Safety
 * `handle` must be live, and `each` must be a function this process can call.
 */
bool rectilis_oct_region_rings(const rectilis_oct_region *handle,
                               rectilis_ring_fn each,
                               void *user,
                               rectilis_error **out_err);

/**
 * An octilinear region's connected pieces, each a region of its own. Null on failure.
 *
 * Connected as closed sets, as `rectilis_region_components` is: two parts meeting at a single
 * point are one piece. A piece is not a ring - a ring is a boundary, and two diamonds meeting at
 * their tips are one piece with two of them.
 *
 * Without this an octilinear check could find a violation and have no way to say how many there
 * were. The pieces' areas add up to the region's.
 *
 * # Safety
 * `handle` must be live.
 */
rectilis_oct_components *rectilis_oct_region_components(const rectilis_oct_region *handle,
                                                        rectilis_error **out_err);

/**
 * How many connected pieces a handle holds. Zero for a null handle.
 *
 * # Safety
 * `handle` must be null or live.
 */
uintptr_t rectilis_oct_components_count(const rectilis_oct_components *handle);

/**
 * One connected piece, **borrowed**: valid until `rectilis_oct_components_free` and not to be
 * freed itself. Null on failure, an `index` past the end included.
 *
 * Every `rectilis_oct_region_*` call works on it.
 *
 * # Safety
 * `handle` must be null or live, and the pointer handed back must not be used after `handle` is
 * freed.
 */
const rectilis_oct_region *rectilis_oct_components_at(const rectilis_oct_components *handle,
                                                      uintptr_t index,
                                                      rectilis_error **out_err);

/**
 * Releases a components handle and every piece it handed out. Null is allowed and does nothing.
 *
 * # Safety
 * `handle` must be null, or a pointer this library gave out and has not freed.
 */
void rectilis_oct_components_free(rectilis_oct_components *handle);

/**
 * `handle` grown by `by` database units on every side: the region summed with a box of that
 * reach. Released with `rectilis_oct_region_free`.
 *
 * # Safety
 * `handle` must be live.
 */
rectilis_oct_region *rectilis_oct_region_grown(const rectilis_oct_region *handle,
                                               uint64_t by,
                                               rectilis_error **out_err);

/**
 * The points of `handle` at least `by` from anything outside it, in both axes. Released with
 * `rectilis_oct_region_free`.
 *
 * # Safety
 * `handle` must be live.
 */
rectilis_oct_region *rectilis_oct_region_shrunk(const rectilis_oct_region *handle,
                                                uint64_t by,
                                                rectilis_error **out_err);

/**
 * `handle` shrunk by `by` and grown back: what is more than `2 * by` across in both axes comes
 * back and what is not is gone. Released with `rectilis_oct_region_free`.
 *
 * Not the same as "comes back unchanged": a rectangle does, because shrinking and growing a box
 * are inverse, and a diamond does not, because its tips are genuinely thinner than the rule.
 *
 * # Safety
 * `handle` must be live.
 */
rectilis_oct_region *rectilis_oct_region_opened(const rectilis_oct_region *handle,
                                                uint64_t by,
                                                rectilis_error **out_err);

/**
 * `handle` with `other` taken out of it. Released with `rectilis_oct_region_free`.
 *
 * # Safety
 * Both handles must be live.
 */
rectilis_oct_region *rectilis_oct_region_without(const rectilis_oct_region *handle,
                                                 const rectilis_oct_region *other,
                                                 rectilis_error **out_err);

/**
 * The part of `handle` that can hold a `width` by `width` box: what is at least `width` across in
 * both directions. Released with `rectilis_oct_region_free`.
 *
 * A box and not a radius, deliberately: a radius takes the same amount off each side, so it can
 * only ever express an even width and cannot say "narrower than seven". `width` of 0 or 1 is no
 * rule and returns the region.
 *
 * # Safety
 * `handle` must be live.
 */
rectilis_oct_region *rectilis_oct_region_at_least_wide(const rectilis_oct_region *handle,
                                                       uint64_t width,
                                                       rectilis_error **out_err);

/**
 * Where `handle` is narrower than `width`, which is the width rule: the parts a `width` by
 * `width` box does not fit in. Empty when the rule holds everywhere. Released with
 * `rectilis_oct_region_free`.
 *
 * This is the rule no rectilinear engine can answer on geometry at forty-five degrees, and the
 * answer is not a surprise once seen: a diamond is narrow at its tips however wide it is across
 * the middle, so a width rule finds four pieces there.
 *
 * # Safety
 * `handle` must be live.
 */
rectilis_oct_region *rectilis_oct_region_narrower_than(const rectilis_oct_region *handle,
                                                       uint64_t width,
                                                       rectilis_error **out_err);

/**
 * Where the gaps in `handle` inside `within` are narrower than `space`, which is the spacing
 * rule. Released with `rectilis_oct_region_free`.
 *
 * `within` is in **whole** database units and says where the world ends, which the rule needs:
 * outside any shape the gap is infinite and no spacing rule can be broken there.
 *
 * A box past the engine's bound is clamped to it, and that can change the answer here in a way it
 * cannot for a clip: for this rule the box *is* the universe and its interior is the answer, so a
 * moved side invents a gap at the new one. It is an **error** only when the move can be seen -
 * when the region comes within `space - 1` of a side the clamp moved - because beyond that the
 * gap is wider than the rule in both the box asked about and the box used. So "the whole world",
 * which is how a caller says there is no edge, is answered rather than refused.
 *
 * A box of no area, or one with its corners the wrong way round, asks about nothing and gives an
 * empty region.
 *
 * # Safety
 * `handle` must be live and `within` must point at a valid rect.
 */
rectilis_oct_region *rectilis_oct_region_gaps_narrower_than(const rectilis_oct_region *handle,
                                                            uint64_t space,
                                                            const rectilis_rect *within,
                                                            rectilis_error **out_err);

/**
 * Where `handle` is not covered by `other` with `by` to spare all round, which is the enclosure
 * rule. Empty when every part of it is that far inside `other`. Released with
 * `rectilis_oct_region_free`.
 *
 * # Safety
 * Both handles must be live.
 */
rectilis_oct_region *rectilis_oct_region_not_enclosed_by(const rectilis_oct_region *handle,
                                                         const rectilis_oct_region *other,
                                                         uint64_t by,
                                                         rectilis_error **out_err);

/**
 * `handle` moved by `(dx, dy)` database units, which changes no area and no boundary. Released
 * with `rectilis_oct_region_free`.
 *
 * The transform that needs no re-sweep: a move changes no trapezoid's shape. A quarter turn makes
 * the vertical sides horizontal, so `rectilis_oct_region_transformed` hands the outlines back to the
 * engine instead; it is exact too.
 *
 * A move that would carry the region past the engine's bound is an **error**, not a region at the
 * bound: this is the one call that could manufacture geometry the engine refuses to be given, and
 * clamping would put it somewhere it is not.
 *
 * # Safety
 * `handle` must be live.
 */
rectilis_oct_region *rectilis_oct_region_translated(const rectilis_oct_region *handle,
                                                    int64_t dx,
                                                    int64_t dy,
                                                    rectilis_error **out_err);

/**
 * An octilinear region under an orthogonal transform: `turn_degrees` must be a multiple of 90 and
 * `magnification` a whole number of one or more. Released with `rectilis_oct_region_free`.
 *
 * Exact, and the reason is worth stating because the rest of the engine refuses what is not: a
 * quarter turn, a mirror and a whole magnification each carry a forty-five degree edge onto a
 * forty-five degree edge and a half unit onto a half unit. An eighth of a turn does not, and the
 * nearest octilinear region to the result is not the result, so it is an error rather than an
 * approximation.
 *
 * It is **not** a relabelling of the trapezoids. The region is held as trapezoids with *vertical*
 * sides, and a quarter turn makes those horizontal, so the outlines go back through the sweep and
 * come out decomposed again. That is why this call arrived after `rectilis_region_transformed`
 * rather than with it.
 *
 * A magnification that would carry the region past what the engine can hold doubled is an
 * **error**, not a region at the bound, for the reason `rectilis_oct_region_translated` gives.
 *
 * # Safety
 * `handle` must be live.
 */
rectilis_oct_region *rectilis_oct_region_transformed(const rectilis_oct_region *handle,
                                                     int32_t turn_degrees,
                                                     bool mirror_x,
                                                     uint64_t magnification,
                                                     rectilis_error **out_err);

/**
 * An octilinear region's bounding box, in **half** database units. False when it is empty, which
 * is not an error: `out_err` is left alone and `out` is not written.
 *
 * In halves because the extreme point of such a region can be where two diagonal edges cross,
 * which is at a half unit, so a box in whole units could only be loose or wrong. A caller that
 * needs whole units rounds it outward - down for `x1`/`y1` and up for `x2`/`y2` - which keeps it
 * a box the region fits in. Rounding inward would not.
 *
 * # Safety
 * `handle` must be live and `out` must point at a writable rect.
 */
bool rectilis_oct_region_bbox_halves(const rectilis_oct_region *handle,
                                     rectilis_rect *out,
                                     rectilis_error **out_err);

/**
 * The part of an octilinear region inside `box4`, whose coordinates are **whole** database units.
 *
 * The operands and the box are in whole units; what comes back is held in halves, as every
 * octilinear region is. Cutting rather than sweeping is what a region walked in pieces needs: an
 * answer computed over a window and then cut back to the piece it was asked about.
 *
 * # Safety
 * `handle` must be live and `box4` must point at a valid rect.
 */
rectilis_oct_region *rectilis_oct_region_clipped(const rectilis_oct_region *handle,
                                                 const rectilis_rect *box4,
                                                 rectilis_error **out_err);

/**
 * The area a region covers, in square database units. Writes `out` and returns true.
 *
 * An area is exact in 128 bits and this is 64, which an area more than four billion database
 * units on a side would need; such an area is an error rather than a rounded answer.
 *
 * # Safety
 * `handle` must be live and `out` must point at a writable `uint64_t`.
 */
bool rectilis_region_area(const rectilis_region *handle, uint64_t *out, rectilis_error **out_err);

/**
 * The length of a region's boundary, holes included. Not the sum of its rectangles' perimeters:
 * where two of them abut, the edge they share is inside the region.
 *
 * # Safety
 * `handle` must be live and `out` must point at a writable `uint64_t`.
 */
bool rectilis_region_perimeter(const rectilis_region *handle,
                               uint64_t *out,
                               rectilis_error **out_err);

/**
 * Whether a region covers nothing. A null handle counts as empty, since it covers nothing
 * either and this cannot report an error.
 *
 * # Safety
 * `handle` must be null or live.
 */
bool rectilis_region_is_empty(const rectilis_region *handle);

/**
 * How many disjoint rectangles a region is held as.
 *
 * # Safety
 * `handle` must be null or live.
 */
uintptr_t rectilis_region_rect_count(const rectilis_region *handle);

/**
 * One of a region's rectangles, in column-major order. False when `index` is past the end.
 *
 * # Safety
 * `handle` must be live and `out` must point at a writable rect.
 */
bool rectilis_region_rect(const rectilis_region *handle,
                          uintptr_t index,
                          rectilis_rect *out,
                          rectilis_error **out_err);

/**
 * A region's bounding box. False when it is empty, which is not an error.
 *
 * # Safety
 * `handle` must be live and `out` must point at a writable rect.
 */
bool rectilis_region_bbox(const rectilis_region *handle,
                          rectilis_rect *out,
                          rectilis_error **out_err);

/**
 * A region's outline as closed rings, one call of `each` per ring.
 *
 * # Safety
 * `handle` must be live and `each` must be a function that does not unwind.
 */
bool rectilis_region_rings(const rectilis_region *handle,
                           rectilis_ring_fn each,
                           void *user,
                           rectilis_error **out_err);

/**
 * A region's connected pieces, each a region of its own. Null on failure.
 *
 * This is what turns a rule's answer into a count of violations. A region is held as rectangles
 * that tile an area, which says nothing about how many separate pieces there are, so a report
 * that numbered the rectangles would turn one too-narrow channel into two or three findings and
 * give an engineer no way to tell that from two or three real ones.
 *
 * Connected as closed sets: two parts meeting at a single corner are one piece, though
 * `rectilis_region_rings` gives each part a ring of its own. The pieces' areas add up to the
 * region's.
 *
 * # Safety
 * `handle` must be live.
 */
rectilis_components *rectilis_region_components(const rectilis_region *handle,
                                                rectilis_error **out_err);

/**
 * How many connected pieces a handle holds. Zero for a null handle, which is also what an empty
 * region splits into, so a caller need not tell them apart to iterate.
 *
 * # Safety
 * `handle` must be null or live.
 */
uintptr_t rectilis_components_count(const rectilis_components *handle);

/**
 * One connected piece, **borrowed**: valid until `rectilis_components_free` and not to be freed
 * itself. Null on failure, an `index` past the end included.
 *
 * Every `rectilis_region_*` call works on it, which is the point of handing back a region rather
 * than a list of rectangles: a piece is a region, so it can be measured, outlined and sized.
 *
 * # Safety
 * `handle` must be null or live, and the pointer handed back must not be used after `handle` is
 * freed.
 */
const rectilis_region *rectilis_components_at(const rectilis_components *handle,
                                              uintptr_t index,
                                              rectilis_error **out_err);

/**
 * Releases a components handle and every piece it handed out. Null is allowed and does nothing.
 *
 * # Safety
 * `handle` must be null, or a pointer this library gave out and has not freed.
 */
void rectilis_components_free(rectilis_components *handle);

/**
 * Every point within `by` of the region: each rectangle grown on all four sides, unioned, so two
 * parts closer than twice `by` become one.
 *
 * # Safety
 * `handle` must be live.
 */
rectilis_region *rectilis_region_grown(const rectilis_region *handle,
                                       uint64_t by,
                                       rectilis_error **out_err);

/**
 * The points at least `by` from anything outside the region. What survives is what is more than
 * twice `by` across.
 *
 * # Safety
 * `handle` must be live.
 */
rectilis_region *rectilis_region_shrunk(const rectilis_region *handle,
                                        uint64_t by,
                                        rectilis_error **out_err);

/**
 * Shrunk and then grown by the same amount: what is more than twice `by` across comes back whole
 * and what is thinner is gone. This is how a sliver is told from a shape.
 *
 * # Safety
 * `handle` must be live.
 */
rectilis_region *rectilis_region_opened(const rectilis_region *handle,
                                        uint64_t by,
                                        rectilis_error **out_err);

/**
 * The part that can hold a `width` by `width` box: what is at least that wide in both
 * directions, with everything narrower gone and everything wide enough returned as it was.
 *
 * # Safety
 * `handle` must be live.
 */
rectilis_region *rectilis_region_at_least_wide(const rectilis_region *handle,
                                               uint64_t width,
                                               rectilis_error **out_err);

/**
 * Where the region is narrower than `width`, which is the width rule. Empty when it holds.
 *
 * # Safety
 * `handle` must be live.
 */
rectilis_region *rectilis_region_narrower_than(const rectilis_region *handle,
                                               uint64_t width,
                                               rectilis_error **out_err);

/**
 * Where the gaps inside `within` are narrower than `space`, which is the spacing rule.
 *
 * A gap is part of what the region does not cover, so this has to be told where the world ends:
 * outside any shape the gap is infinite and no spacing rule can be broken there.
 *
 * # Safety
 * `handle` must be live and `within` must point at a valid rect.
 */
rectilis_region *rectilis_region_gaps_narrower_than(const rectilis_region *handle,
                                                    uint64_t space,
                                                    const rectilis_rect *within,
                                                    rectilis_error **out_err);

/**
 * Where this region is not covered by `other` with `by` to spare all round, which is the
 * enclosure rule.
 *
 * # Safety
 * Both handles must be live.
 */
rectilis_region *rectilis_region_not_enclosed_by(const rectilis_region *handle,
                                                 const rectilis_region *other,
                                                 uint64_t by,
                                                 rectilis_error **out_err);

/**
 * This region with `other` taken out of it.
 *
 * # Safety
 * Both handles must be live.
 */
rectilis_region *rectilis_region_without(const rectilis_region *handle,
                                         const rectilis_region *other,
                                         rectilis_error **out_err);

/**
 * The parts of the region that `other` also covers.
 *
 * # Safety
 * Both handles must be live.
 */
rectilis_region *rectilis_region_intersected(const rectilis_region *handle,
                                             const rectilis_region *other,
                                             rectilis_error **out_err);

/**
 * The pieces of the region that touch or overlap `other`, each returned whole.
 *
 * This is how a derived layer is made: the contacts that land on a pad, the tracks that
 * leave their well. An intersection answers with the overlap; this answers with the
 * piece. Touching counts, including at a single corner.
 *
 * # Safety
 * Both handles must be live.
 */
rectilis_region *rectilis_region_interacting(const rectilis_region *handle,
                                             const rectilis_region *other,
                                             rectilis_error **out_err);

/**
 * The pieces of the region that do not touch or overlap `other`.
 *
 * # Safety
 * Both handles must be live.
 */
rectilis_region *rectilis_region_not_interacting(const rectilis_region *handle,
                                                 const rectilis_region *other,
                                                 rectilis_error **out_err);

/**
 * The pieces of the region that share area with `other`, each returned whole. A piece that
 * only meets it along an edge or at a corner is not one.
 *
 * # Safety
 * Both handles must be live.
 */
rectilis_region *rectilis_region_overlapping(const rectilis_region *handle,
                                             const rectilis_region *other,
                                             rectilis_error **out_err);

/**
 * The pieces of the region that share no area with `other`.
 *
 * # Safety
 * Both handles must be live.
 */
rectilis_region *rectilis_region_not_overlapping(const rectilis_region *handle,
                                                 const rectilis_region *other,
                                                 rectilis_error **out_err);

/**
 * The pieces of the region that lie entirely within `other`, each returned whole. A piece
 * covered everywhere but one square unit is not one.
 *
 * # Safety
 * Both handles must be live.
 */
rectilis_region *rectilis_region_inside(const rectilis_region *handle,
                                        const rectilis_region *other,
                                        rectilis_error **out_err);

/**
 * The pieces of the region that `other` does not cover entirely.
 *
 * # Safety
 * Both handles must be live.
 */
rectilis_region *rectilis_region_not_inside(const rectilis_region *handle,
                                            const rectilis_region *other,
                                            rectilis_error **out_err);

/**
 * The part of the region inside `box4`.
 *
 * # Safety
 * `handle` must be live and `box4` must point at a valid rect.
 */
rectilis_region *rectilis_region_clipped(const rectilis_region *handle,
                                         const rectilis_rect *box4,
                                         rectilis_error **out_err);

/**
 * The region moved by `(dx, dy)`, which changes no area and no boundary.
 *
 * # Safety
 * `handle` must be live.
 */
rectilis_region *rectilis_region_translated(const rectilis_region *handle,
                                            int64_t dx,
                                            int64_t dy,
                                            rectilis_error **out_err);

/**
 * The region under an orthogonal transform: `turn_degrees` must be a multiple of 90, and
 * `magnification` a whole number of one or more.
 *
 * An error otherwise rather than an approximation: a quarter of a turn is a region and an eighth
 * is a diamond, and the nearest region to a diamond is not the diamond.
 *
 * # Safety
 * `handle` must be live.
 */
rectilis_region *rectilis_region_transformed(const rectilis_region *handle,
                                             int32_t turn_degrees,
                                             bool mirror_x,
                                             uint64_t magnification,
                                             rectilis_error **out_err);

/**
 * Compares two opened files over `over`, or over the whole of both when it is null.
 *
 * `each` may be null when only the totals are wanted. `options` may be null for the defaults.
 *
 * # Safety
 * Both handles must be live, `over` and `options` null or valid, and `each` must not unwind.
 */
bool rectilis_diff(const rectilis_index *first,
                   uint32_t first_cell,
                   const rectilis_index *second,
                   uint32_t second_cell,
                   const rectilis_rect *over,
                   const rectilis_diff_options *options,
                   rectilis_layer_fn each,
                   void *user,
                   rectilis_diff_summary *out,
                   rectilis_error **out_err);

/**
 * As `rectilis_diff`, by the octilinear engine: a layer whose geometry runs at forty-five degrees
 * is compared instead of refused, and the areas come back in eighths of a square database unit.
 *
 * `each` may be null when only the totals are wanted. `options` may be null for the defaults. A
 * `sliver` above zero is refused: the rule needs a difference shrunk on every side, which this
 * engine cannot do yet, and a rule that quietly did nothing would be worse than one refused.
 *
 * # Safety
 * Both handles must be live, `over` and `options` null or valid, and `each` must not unwind.
 */
bool rectilis_diff_oct(const rectilis_index *first,
                       uint32_t first_cell,
                       const rectilis_index *second,
                       uint32_t second_cell,
                       const rectilis_rect *over,
                       const rectilis_diff_options *options,
                       rectilis_oct_layer_fn each,
                       void *user,
                       rectilis_oct_diff_summary *out,
                       rectilis_error **out_err);

/**
 * Checks `cell` against `rules` and hands back every violation. Null on failure.
 *
 * A `region_side` of zero lets each rule choose one from the area and its own reach, never less
 * than twice that reach: a region narrower than the reach is nearly all halo and the cutting
 * costs more than it saves. That only ever matters for the two rules measured in
 * square units, whose reach is that area; on a real block the choice is 6 s against 150 s for the same answer.
 *
 * `over` may be null for the cell's own box; a clean answer is only of the area walked, and
 * `rectilis_findings_summary` says which box that was. `region_side` is the side of the squares
 * the area is cut into, which bounds the memory the walk takes and never changes the answer; zero
 * chooses one from the area. `limit` stops the walk after that many violations, zero meaning no
 * limit, and the summary's `stopped` then says the answer is partial.
 *
 * A cell that keeps every rule is an empty handle and not null: nothing found is an answer.
 *
 * # Safety
 * `handle` must be live, `rules` must point at `rule_count` readable `RectilisRule`s, and `over`
 * must be null or a valid `RectilisRect`.
 */
rectilis_findings *rectilis_check(const rectilis_index *handle,
                                  uint32_t cell,
                                  const rectilis_rule *rules,
                                  uintptr_t rule_count,
                                  const rectilis_rect *over,
                                  uint64_t region_side,
                                  uint64_t limit,
                                  rectilis_error **out_err);

/**
 * Releases a findings handle. Null is allowed and does nothing.
 *
 * # Safety
 * `handle` must be null, or a pointer this library gave out and has not freed.
 */
void rectilis_findings_free(rectilis_findings *handle);

/**
 * How many violations the check found. Zero for a null handle, which is also what an empty one
 * holds, so a caller need not tell them apart to iterate.
 *
 * # Safety
 * `handle` must be null or live.
 */
uintptr_t rectilis_findings_count(const rectilis_findings *handle);

/**
 * What a whole check came to. False on failure.
 *
 * # Safety
 * `handle` must be null or live, and `out` must point at a writable `RectilisCheckSummary`.
 */
bool rectilis_findings_summary(const rectilis_findings *handle,
                               rectilis_check_summary *out,
                               rectilis_error **out_err);

/**
 * The name of the rule finding `i` breaks, as a string the caller releases with
 * `rectilis_string_free`. Null on failure.
 *
 * # Safety
 * `handle` must be null or live.
 */
char *rectilis_finding_rule(const rectilis_findings *handle, uintptr_t i, rectilis_error **out_err);

/**
 * The area finding `i` covers, in square database units. False on failure.
 *
 * # Safety
 * `handle` must be null or live, and `out` must point at a writable `uint64_t`.
 */
bool rectilis_finding_area(const rectilis_findings *handle,
                           uintptr_t i,
                           uint64_t *out,
                           rectilis_error **out_err);

/**
 * The length of finding `i`'s boundary, in database units, every ring counted. False on failure.
 *
 * A hole's ring is boundary as much as the outline is, so both count - the convention a perimeter
 * rule is measured with. It comes with every finding, whatever rule reported it.
 *
 * # Safety
 * `handle` must be null or live, and `out` must point at a writable `uint64_t`.
 */
bool rectilis_finding_perimeter(const rectilis_findings *handle,
                                uintptr_t i,
                                uint64_t *out,
                                rectilis_error **out_err);

/**
 * The box finding `i` fits in. False when it has no points, which is not an error, so `out_err`
 * is left alone and `out` is not written.
 *
 * # Safety
 * `handle` must be null or live, and `out` must point at a writable `RectilisRect`.
 */
bool rectilis_finding_bbox(const rectilis_findings *handle,
                           uintptr_t i,
                           rectilis_rect *out,
                           rectilis_error **out_err);

/**
 * Finding `i`'s own outline as closed rings, one call of `each` per ring.
 *
 * Anticlockwise for an outer boundary and clockwise for a hole, as `rectilis_region_rings` winds
 * them, so a violation with a hole in it comes back as the shape it is. `xy` is valid only for
 * the call: copy what is wanted out of it.
 *
 * # Safety
 * `handle` must be null or live, and `each` must be a function that does not unwind.
 */
bool rectilis_finding_rings(const rectilis_findings *handle,
                            uintptr_t i,
                            rectilis_ring_fn each,
                            void *user,
                            rectilis_error **out_err);

/**
 * What an edit between two runs of the checks fixed, broke and left alone. Null on failure.
 *
 * The two handles are runs of `rectilis_check` over the same design, earlier first. Neither is
 * consumed and neither is freed: the answer names findings by their position in them, so both
 * must outlive the places handle for those positions to be read. `rectilis check --findings` on
 * the command line writes the same runs to a file, which `rectilis compare` reads; this is that
 * comparison without the files, for a caller that already holds both runs in memory.
 *
 * Two findings are the same place when they are of the same rule and their geometry overlaps -
 * by area, so that two violations sharing only an edge stay two places rather than chaining a
 * whole layer into one. Overlap is not a pairing, so a place is a connected group of what
 * overlaps what and may hold one finding on one side and several on the other.
 *
 * `tolerance` is how far a violation may have moved and still count as the same place, in
 * database units, for a design whose cells shifted between the runs. It is spent once rather
 * than once on each side, and it decides what *matches* and never what counts as unchanged: a
 * place matched only because of the tolerance is `RECTILIS_CHANGE_CHANGED`, because the geometry is
 * not the same.
 *
 * Fails on a finding whose own geometry is not rectilinear, which is the same refusal the rules
 * make.
 *
 * # Safety
 * `before` and `after` must each be null or live.
 */
rectilis_places *rectilis_findings_compare(const rectilis_findings *before,
                                           const rectilis_findings *after,
                                           uint64_t tolerance,
                                           rectilis_error **out_err);

/**
 * Releases a places handle. Null is allowed and does nothing.
 *
 * # Safety
 * `handle` must be null or a places handle this library returned and has not already freed.
 */
void rectilis_places_free(rectilis_places *handle);

/**
 * How many places the comparison found. Zero for a null handle, which is also what an empty one
 * holds, so a caller need not tell them apart to iterate.
 *
 * Two clean runs are zero places, and so are two runs of the same clean design: there is nothing
 * to say about a design with no violations in it.
 *
 * # Safety
 * `handle` must be null or live.
 */
uintptr_t rectilis_places_count(const rectilis_places *handle);

/**
 * What became of place `i`, and how many findings each run reported there. False on failure.
 *
 * # Safety
 * `handle` must be null or live, and `out` must point at a writable `RectilisPlace`.
 */
bool rectilis_place_info(const rectilis_places *handle,
                         uintptr_t i,
                         rectilis_place *out,
                         rectilis_error **out_err);

/**
 * The name of the rule place `i` is of, as a string the caller releases with
 * `rectilis_string_free`. Null on failure.
 *
 * Both runs share it: a place that breaks two rules at once is two places.
 *
 * # Safety
 * `handle` must be null or live.
 */
char *rectilis_place_rule(const rectilis_places *handle, uintptr_t i, rectilis_error **out_err);

/**
 * Finding `k` of what the earlier run reported at place `i`, as its position in the `before`
 * handle that was compared. False on failure.
 *
 * `k` runs to the `before` count `rectilis_place_info` wrote, which is zero for a place the edit
 * introduced. The positions ascend.
 *
 * # Safety
 * `handle` must be null or live, and `out` must point at a writable `size_t`.
 */
bool rectilis_place_before(const rectilis_places *handle,
                           uintptr_t i,
                           uintptr_t k,
                           uintptr_t *out,
                           rectilis_error **out_err);

/**
 * Finding `k` of what the later run reported at place `i`, as its position in the `after` handle
 * that was compared. False on failure.
 *
 * As `rectilis_place_before`, and zero of them for a place the edit fixed.
 *
 * # Safety
 * `handle` must be null or live, and `out` must point at a writable `size_t`.
 */
bool rectilis_place_after(const rectilis_places *handle,
                          uintptr_t i,
                          uintptr_t k,
                          uintptr_t *out,
                          rectilis_error **out_err);

/**
 * Runs a recipe, given as its JSON text (`docs/recipe.md`): reads its layouts, merges them,
 * applies its operations and writes its output. The answer is the report as JSON, which the
 * caller releases with `rectilis_string_free`; the same report the command line's `apply`
 * prints, without its time and memory. Relative paths are taken from the working folder. Each
 * input's index is opened, or built, as `rectilis_index_open` does with a null `index_path`;
 * `memory_budget` may be 0 for the default. Null on failure, and the output is not written: a
 * recipe that cannot be run, an output that would replace an input, or a layout there the recipe
 * does not let it replace, is `invalid_argument`, refused before any index is opened or built; a
 * failure later leaves the index of each input it built beside the input.
 *
 * # Safety
 * `recipe` must be a valid NUL-terminated string; `out_err` must be null or point at a writable
 * pointer.
 */
char *rectilis_apply(const char *recipe, uint64_t memory_budget, rectilis_error **out_err);

/**
 * A view of `window` on the layout `handle` was opened from: a view document a person opens in
 * the viewer and `rectilis render --view` draws. Null on failure.
 *
 * `cell` is the top the view shows, or null for the file's own top, and then the view names no
 * cell. With `frame` set, `window` is the place to show rather than what is shown: it is framed
 * among its neighbours, three times its size each way, as the viewer frames a finding and a
 * go-to a placement, and a point or a line is shown in a square ten micrometres on a side;
 * either way no wider than the top, unless the place itself is, when it is shown as it is. That
 * is how a finding's box (`rectilis_finding_bbox`) becomes a view. A window with no area is
 * `invalid_argument` unless it is framed.
 *
 * # Safety
 * `handle` must be live and `cell` null or readable.
 */
rectilis_view *rectilis_view_of(const rectilis_index *handle,
                                const uint32_t *cell,
                                rectilis_rect window,
                                bool frame,
                                rectilis_error **out_err);

/**
 * Reads the view document at `path`, with a relative path in it read against the document's
 * folder. A list of views is refused as `invalid_input`, said to be one. Null on failure.
 *
 * # Safety
 * `path` must be a valid NUL-terminated string.
 */
rectilis_view *rectilis_view_read(const char *path, rectilis_error **out_err);

/**
 * Reads a view document from its text, refusing what this build does not read and a list of
 * views (`invalid_input`). Null on failure.
 *
 * # Safety
 * `text` must be a valid NUL-terminated string.
 */
rectilis_view *rectilis_view_from_json(const char *text, rectilis_error **out_err);

/**
 * The document, its fields in the schema's order and a final newline, so the same view is the
 * same bytes on every surface; a string the caller releases with `rectilis_string_free`. Null on
 * failure.
 *
 * # Safety
 * `handle` must be null or live.
 */
char *rectilis_view_to_json(const rectilis_view *handle, rectilis_error **out_err);

/**
 * Writes the document to `path`, naming a layout under the document's folder relative to it
 * and any other by its full path. False on failure.
 *
 * # Safety
 * `handle` must be null or live, and `path` a valid NUL-terminated string.
 */
bool rectilis_view_write(const rectilis_view *handle, const char *path, rectilis_error **out_err);

/**
 * The layout's path as the view names it, as a string the caller releases with
 * `rectilis_string_free`. Null on failure.
 *
 * # Safety
 * `handle` must be null or live.
 */
char *rectilis_view_path(const rectilis_view *handle, rectilis_error **out_err);

/**
 * What the layout held when the view was taken, as the document writes it (`xxh3-128-chunked:`
 * and 32 hex digits), as a string the caller releases with `rectilis_string_free`. Null on
 * failure.
 *
 * # Safety
 * `handle` must be null or live.
 */
char *rectilis_view_content_hash(const rectilis_view *handle, rectilis_error **out_err);

/**
 * The top cell the view shows, by name, as a string the caller releases with
 * `rectilis_string_free`. Null with `out_err` left alone when the view names no cell, which
 * means the file's own top; null with an error on failure.
 *
 * # Safety
 * `handle` must be null or live.
 */
char *rectilis_view_cell(const rectilis_view *handle, rectilis_error **out_err);

/**
 * What the view must show, in database units. False on failure.
 *
 * # Safety
 * `handle` must be null or live, and `out` must point at a writable `RectilisRect`.
 */
bool rectilis_view_window(const rectilis_view *handle,
                          rectilis_rect *out,
                          rectilis_error **out_err);

/**
 * Releases a view. Null is allowed and does nothing.
 *
 * # Safety
 * `handle` must be null, or a pointer this library gave out and has not freed.
 */
void rectilis_view_free(rectilis_view *handle);

/**
 * An empty list of views. Null only when the library failed.
 */
rectilis_view_list *rectilis_view_list_new(rectilis_error **out_err);

/**
 * Reads the list at `path`, with every relative path in it read against the list's folder. A
 * single view document is refused as `invalid_input`, said to be one. Null on failure.
 *
 * # Safety
 * `path` must be a valid NUL-terminated string.
 */
rectilis_view_list *rectilis_view_list_read(const char *path, rectilis_error **out_err);

/**
 * Reads a list from its text, refusing what this build does not read (naming the entry) and a
 * single view document (`invalid_input`). Null on failure.
 *
 * # Safety
 * `text` must be a valid NUL-terminated string.
 */
rectilis_view_list *rectilis_view_list_from_json(const char *text, rectilis_error **out_err);

/**
 * The list, every view in its own document's order and a final newline, as a string the caller
 * releases with `rectilis_string_free`. Null on failure.
 *
 * # Safety
 * `handle` must be null or live.
 */
char *rectilis_view_list_to_json(const rectilis_view_list *handle, rectilis_error **out_err);

/**
 * Writes the list to `path`, naming every layout under the list's folder relative to it. False
 * on failure.
 *
 * # Safety
 * `handle` must be null or live, and `path` a valid NUL-terminated string.
 */
bool rectilis_view_list_write(const rectilis_view_list *handle,
                              const char *path,
                              rectilis_error **out_err);

/**
 * Adds a copy of `view` to the end of the list in memory, named `name`, with `note` or null for
 * none. A name that is empty or more than one line, or a note of more than one line, is
 * `invalid_argument` and the list is left as it was. False on failure.
 *
 * # Safety
 * `handle` must be null or live; `view` null or live; `name` a valid NUL-terminated string and
 * `note` null or one.
 */
bool rectilis_view_list_append(rectilis_view_list *handle,
                               const char *name,
                               const char *note,
                               const rectilis_view *view,
                               rectilis_error **out_err);

/**
 * How many views the list holds. Zero for a null handle.
 *
 * # Safety
 * `handle` must be null or live.
 */
uintptr_t rectilis_view_list_count(const rectilis_view_list *handle);

/**
 * A copy of the view of entry `i`, released with `rectilis_view_free` and valid after the list
 * is freed. Null on failure.
 *
 * # Safety
 * `handle` must be null or live.
 */
rectilis_view *rectilis_view_list_at(const rectilis_view_list *handle,
                                     uintptr_t i,
                                     rectilis_error **out_err);

/**
 * The name of entry `i`, as a string the caller releases with `rectilis_string_free`. Null on
 * failure.
 *
 * # Safety
 * `handle` must be null or live.
 */
char *rectilis_view_list_name(const rectilis_view_list *handle,
                              uintptr_t i,
                              rectilis_error **out_err);

/**
 * The note of entry `i`, as a string the caller releases with `rectilis_string_free`. Null with
 * `out_err` left alone when the entry has none; null with an error on failure.
 *
 * # Safety
 * `handle` must be null or live.
 */
char *rectilis_view_list_note(const rectilis_view_list *handle,
                              uintptr_t i,
                              rectilis_error **out_err);

/**
 * Adds `view` to the end of the list at `path`, making the list when there is none, as `rectilis
 * view --add` does: writers adding at once each keep their entry. `name` null names the entry
 * `view N` after its number; `note` may be null. Writes the entry's number from 1 to `out` when
 * it is not null. False on failure, with the list as it was. The writers wait for each other on
 * `.<list name>.lock` beside the list, which an add leaves there for good, even one refused for
 * what it found at `path`.
 *
 * # Safety
 * `path` must be a valid NUL-terminated string, `view` null or live, `name` and `note` null or
 * valid NUL-terminated strings, and `out` null or a writable `size_t`.
 */
bool rectilis_view_list_add(const char *path,
                            const rectilis_view *view,
                            const char *name,
                            const char *note,
                            uintptr_t *out,
                            rectilis_error **out_err);

/**
 * Releases a list. Null is allowed and does nothing.
 *
 * # Safety
 * `handle` must be null, or a pointer this library gave out and has not freed.
 */
void rectilis_view_list_free(rectilis_view_list *handle);

/**
 * Every place `text` names under `cell`, or under the file's one top when `cell` is null, as the
 * viewer's Go to field and `rectilis view --at` read it: `x,y` is a point and `x1,y1,x2,y2` a box,
 * each coordinate in database units or with `nm` or `um`; anything else is a cell's name or a
 * text label's string, and a label ending in `*` matches by prefix. Placements come before
 * labels. Nothing found is a handle with no places, not a failure; a search that stopped at its
 * limit of a hundred of each kind says so (`rectilis_located_truncated`). The queries are sized
 * within the memory budget the index was opened with. Null on failure.
 *
 * # Safety
 * `handle` must be live, `cell` null or readable, and `text` a valid NUL-terminated string.
 */
rectilis_located *rectilis_locate(const rectilis_index *handle,
                                  const uint32_t *cell,
                                  const char *text,
                                  rectilis_error **out_err);

/**
 * How many places the go-to found. Zero for a null handle.
 *
 * # Safety
 * `handle` must be null or live.
 */
uintptr_t rectilis_located_count(const rectilis_located *handle);

/**
 * Whether the search stopped at its limit, so there may be places not listed. False for a null
 * handle.
 *
 * # Safety
 * `handle` must be null or live.
 */
bool rectilis_located_truncated(const rectilis_located *handle);

/**
 * What place `i` is, where, and the window it is shown in. False on failure.
 *
 * # Safety
 * `handle` must be null or live, and `out` must point at a writable `RectilisFound`.
 */
bool rectilis_located_at(const rectilis_located *handle,
                         uintptr_t i,
                         rectilis_found *out,
                         rectilis_error **out_err);

/**
 * The cell's name of a placement or the text of a label, as a string the caller releases
 * with `rectilis_string_free`. Null with `out_err` left alone for a point or a box, which have no
 * name; null with an error on failure.
 *
 * # Safety
 * `handle` must be null or live.
 */
char *rectilis_located_name(const rectilis_located *handle, uintptr_t i, rectilis_error **out_err);

/**
 * Releases a go-to's places. Null is allowed and does nothing.
 *
 * # Safety
 * `handle` must be null, or a pointer this library gave out and has not freed.
 */
void rectilis_located_free(rectilis_located *handle);

/**
 * The width or the gap at `(x, y)` under `cell` (or the file's one top), on each layer asked
 * for, with the two edges facing across it: the engine's `measure_at`, which every surface
 * calls. What is measured is the unit square up and right of the point, in the metric the width
 * and spacing rules use, so a width `d` is where `narrower_than(d + 1)` holds the point and
 * `narrower_than(d)` does not.
 *
 * `layers` is `layer_count` pairs of `layer, datatype`, or null for every layer with a shape
 * within 1,024 database units of the point; a list of none is refused. `depth` is how many
 * levels below the top count, or null for every level. `reach` points at the widest width or
 * gap looked for, at least 1, or is null for the default of 2^17 database units; a reach of 0 is
 * refused as `invalid_argument`, as it is from Python and the command line. Null with an error
 * on failure. The queries are sized within the memory budget the index was opened with, and the
 * polygons one look reads are held to an eighth of it (`budget_exceeded` past that).
 *
 * Each edge reported is cut to the square the answer was read in, which reaches past the point by
 * more than the distance on every side (at least 1,024 database units, or the reach when that is
 * less): an edge that runs on beyond it is reported only as far as that square.
 *
 * # Safety
 * `handle` must be null or live; `cell`, `depth` and `reach` null or readable; `layers` null or
 * pointing at `layer_count * 2` readable `uint64_t`.
 */
rectilis_measured *rectilis_measure_at(const rectilis_index *handle,
                                       const uint32_t *cell,
                                       int64_t x,
                                       int64_t y,
                                       const uint64_t *layers,
                                       uintptr_t layer_count,
                                       const uint32_t *depth,
                                       const uint64_t *reach,
                                       rectilis_error **out_err);

/**
 * How many layers a measure measured. Zero for a null handle.
 *
 * # Safety
 * `handle` must be null or live.
 */
uintptr_t rectilis_measured_count(const rectilis_measured *handle);

/**
 * Pair `i`, widths first, then the nearer, then by layer. False on failure.
 *
 * # Safety
 * `handle` must be null or live, and `out` must point at a writable `RectilisEdgePair`.
 */
bool rectilis_measured_at(const rectilis_measured *handle,
                          uintptr_t i,
                          rectilis_edge_pair *out,
                          rectilis_error **out_err);

/**
 * How many layers asked for were not measured. Zero for a null handle.
 *
 * # Safety
 * `handle` must be null or live.
 */
uintptr_t rectilis_measured_unmeasured_count(const rectilis_measured *handle);

/**
 * The layer `i` that was not measured, and why, by layer. False on failure.
 *
 * # Safety
 * `handle` must be null or live, and `out` must point at a writable `RectilisUnmeasured`.
 */
bool rectilis_measured_unmeasured_at(const rectilis_measured *handle,
                                     uintptr_t i,
                                     rectilis_unmeasured *out,
                                     rectilis_error **out_err);

/**
 * Releases a measure. Null is allowed and does nothing.
 *
 * # Safety
 * `handle` must be null, or a pointer this library gave out and has not freed.
 */
void rectilis_measured_free(rectilis_measured *handle);

#ifdef __cplusplus
}  // extern "C"
#endif  // __cplusplus

#endif  /* RECTILIS_H */
