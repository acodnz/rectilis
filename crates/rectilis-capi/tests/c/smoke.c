/* SPDX-License-Identifier: MIT OR Apache-2.0 */
/* Proves the C header is usable from C and that the library links: opens a layout, asks what it
 * is, walks a region's polygons and compares the file with itself. Run by
 * scripts/capi-smoke.sh. */
#include "rectilis.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static size_t polygons = 0;
static size_t points_seen = 0;

static bool count(void *user, uint64_t layer, uint64_t datatype, const int64_t *xy, size_t points) {
    (void)user;
    (void)layer;
    (void)datatype;
    if (xy == NULL || points < 3) {
        fprintf(stderr, "a polygon came through with %zu points\n", points);
        return false;
    }
    polygons += 1;
    points_seen += points;
    return true;
}

static bool note(void *user, uint64_t layer, uint64_t datatype, uint64_t area, rectilis_rect at) {
    (void)user;
    (void)datatype;
    (void)at;
    printf("  layer %llu differs by %llu\n", (unsigned long long)layer, (unsigned long long)area);
    return true;
}

/* Counts the rings of an outline, and checks that each closes a shape rather than a line. */
static bool count_ring(void *user, const int64_t *xy, size_t points) {
    if (xy == NULL || points < 3) {
        fprintf(stderr, "a ring came through with %zu points\n", points);
        return false;
    }
    *(int *)user += 1;
    return true;
}

static void fail(const char *what, rectilis_error *err) {
    fprintf(stderr, "%s: %s\n", what, rectilis_error_message(err));
    rectilis_error_free(err);
}

/* The layer callback of an octilinear comparison. The same shape as `note`, and separate because
   the area it is handed is in eighths of a square database unit. */
/* Counts the parts `rectilis_oct_region_rounded` hands over. */
static bool count_parts(void *user, const int64_t *xy, size_t points) {
    (void)xy;
    if (points < 3) {
        return false;
    }
    *(size_t *)user += 1;
    return true;
}

static bool note_eighths(void *user, uint64_t layer, uint64_t datatype, uint64_t area_eighths,
                         rectilis_rect at) {
    (void)user;
    (void)at;
    printf("  layer %llu/%llu: %llu eighths\n", (unsigned long long)layer,
           (unsigned long long)datatype, (unsigned long long)area_eighths);
    return true;
}

/* Counts the layers a file uses and keeps the first, which is what the rest of this needs. */
static bool count_layer(void *user, uint64_t layer, uint64_t datatype) {
    struct seen {
        unsigned count;
        uint64_t first_layer;
        uint64_t first_datatype;
    } *s = user;
    if (s->count == 0) {
        s->first_layer = layer;
        s->first_datatype = datatype;
    }
    s->count += 1;
    return true;
}

struct cells {
    uint32_t ids[8];
    size_t count;
};

static bool gather_cell(void *user, uint32_t cell) {
    struct cells *out = (struct cells *)user;
    if (out->count < sizeof out->ids / sizeof out->ids[0]) {
        out->ids[out->count++] = cell;
    }
    return true;
}

/* Adds up the records a cell's own definition holds, and separately the hierarchy's shapes. */
static bool add_records(void *user, uint64_t layer, uint64_t datatype, bool text, uint64_t records,
                        uint64_t expanded) {
    (void)layer;
    (void)datatype;
    (void)text;
    (void)expanded;
    *(uint64_t *)user += records;
    return true;
}

static bool add_expanded(void *user, uint64_t layer, uint64_t datatype, bool text,
                         uint64_t expanded) {
    (void)layer;
    (void)datatype;
    (void)text;
    *(uint64_t *)user += expanded;
    return true;
}

/* The whole of a small file, or NULL. The caller frees it. */
static char *slurp(const char *path) {
    FILE *f = fopen(path, "rb");
    if (f == NULL) {
        return NULL;
    }
    fseek(f, 0, SEEK_END);
    long size = ftell(f);
    fseek(f, 0, SEEK_SET);
    char *text = malloc((size_t)size + 1);
    if (text != NULL && fread(text, 1, (size_t)size, f) != (size_t)size) {
        free(text);
        text = NULL;
    }
    if (text != NULL) {
        text[size] = '\0';
    }
    fclose(f);
    return text;
}

/* `err` is set and carries `code`; it is freed. */
static bool refused_as(rectilis_error *err, const char *code, const char *what) {
    if (err == NULL || strcmp(rectilis_error_code(err), code) != 0) {
        fprintf(stderr, "%s: wanted %s, got %s\n", what, code,
                err == NULL ? "no error" : rectilis_error_code(err));
        rectilis_error_free(err);
        return false;
    }
    rectilis_error_free(err);
    return true;
}

static const char *const VIEW_A =
    "{\"rectilis_view\":1,\"file\":{\"path\":\"chip.gds\",\"length\":10,\"content_hash\":"
    "\"xxh3-128-chunked:5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a\"},\"box\":[0,0,100,50]}";
static const char *const VIEW_B =
    "{\"rectilis_view\":1,\"file\":{\"path\":\"chip.gds\",\"length\":10,\"content_hash\":"
    "\"xxh3-128-chunked:5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a\"},\"cell\":\"TOP\","
    "\"box\":[-10,-20,30,40]}";

/* Views, lists and go-to: the place a C program finds, handed over as the document every surface
   reads. `cli_view` is the top's view as `rectilis view` wrote it, `golden` the list this builds
   (which the Python tests read back), and `list_path` where a list is added to for `render
   --views` to draw. */
static int views(rectilis_index *index, uint32_t top, rectilis_rect bbox, const char *cli_view,
                 const char *golden, const char *list_path) {
    rectilis_error *err = NULL;

    /* The same place written by C is the command line's bytes. */
    rectilis_view *mine = rectilis_view_of(index, NULL, bbox, false, &err);
    if (mine == NULL) {
        fail("view of", err);
        return 1;
    }
    char ours[4096];
    snprintf(ours, sizeof ours, "%s.c.json", cli_view);
    if (!rectilis_view_write(mine, ours, &err)) {
        fail("view write", err);
        return 1;
    }
    char *theirs_text = slurp(cli_view);
    char *ours_text = slurp(ours);
    if (theirs_text == NULL || ours_text == NULL || strcmp(theirs_text, ours_text) != 0) {
        fprintf(stderr, "the view C wrote is not the command line's:\n%s\n---\n%s\n",
                ours_text ? ours_text : "(none)", theirs_text ? theirs_text : "(none)");
        return 1;
    }
    free(ours_text);

    rectilis_view *read = rectilis_view_read(cli_view, &err);
    if (read == NULL) {
        fail("view read", err);
        return 1;
    }
    rectilis_rect window;
    if (!rectilis_view_window(read, &window, &err)) {
        fail("view window", err);
        return 1;
    }
    char *cell = rectilis_view_cell(read, &err);
    char *hash = rectilis_view_content_hash(read, &err);
    char *path = rectilis_view_path(read, &err);
    if (memcmp(&window, &bbox, sizeof window) != 0 || cell != NULL || err != NULL ||
        hash == NULL || strncmp(hash, "xxh3-128-chunked:", 17) != 0 || path == NULL) {
        fprintf(stderr, "the command line's view did not read back as written\n");
        return 1;
    }
    rectilis_string_free(hash);
    rectilis_string_free(path);
    char *again = rectilis_view_to_json(read, &err);
    if (again == NULL || strcmp(again, theirs_text) != 0) {
        fprintf(stderr, "a view read and written again changed\n");
        return 1;
    }
    rectilis_string_free(again);
    free(theirs_text);
    rectilis_view_free(read);

    /* A list built here is the committed one, byte for byte. */
    rectilis_view_list *list = rectilis_view_list_new(&err);
    rectilis_view *a = rectilis_view_from_json(VIEW_A, &err);
    rectilis_view *b = rectilis_view_from_json(VIEW_B, &err);
    if (list == NULL || a == NULL || b == NULL ||
        !rectilis_view_list_append(list, "first", "made in C", a, &err) ||
        !rectilis_view_list_append(list, "second", NULL, b, &err)) {
        fail("list", err);
        return 1;
    }
    if (rectilis_view_list_append(list, "two\nlines", NULL, a, &err) ||
        !refused_as(err, "invalid_argument", "a name of two lines")) {
        return 1;
    }
    err = NULL;
    char *built = rectilis_view_list_to_json(list, &err);
    char *wanted = slurp(golden);
    if (built == NULL || wanted == NULL || strcmp(built, wanted) != 0) {
        fprintf(stderr, "the list C built is not %s:\n%s", golden, built ? built : "(none)");
        return 1;
    }
    free(wanted);
    rectilis_view_list *back = rectilis_view_list_from_json(built, &err);
    char *note = back ? rectilis_view_list_note(back, 1, &err) : NULL;
    char *second = back ? rectilis_view_list_name(back, 1, &err) : NULL;
    rectilis_view *entry = back ? rectilis_view_list_at(back, 1, &err) : NULL;
    char *entry_cell = entry ? rectilis_view_cell(entry, &err) : NULL;
    if (back == NULL || rectilis_view_list_count(back) != 2 || note != NULL || err != NULL ||
        second == NULL || strcmp(second, "second") != 0 || entry_cell == NULL ||
        strcmp(entry_cell, "TOP") != 0) {
        fprintf(stderr, "the list did not read back as built\n");
        return 1;
    }
    rectilis_string_free(second);
    rectilis_string_free(entry_cell);
    rectilis_view_free(entry);
    rectilis_string_free(built);

    /* A view and a list are refused as each other. */
    char listed[4096];
    snprintf(listed, sizeof listed, "%s.list.json", cli_view);
    if (!rectilis_view_list_write(back, listed, &err)) {
        fail("list write", err);
        return 1;
    }
    if (rectilis_view_read(listed, &err) != NULL ||
        !refused_as(err, "invalid_input", "a list read as a view")) {
        return 1;
    }
    err = NULL;
    if (rectilis_view_list_read(cli_view, &err) != NULL ||
        !refused_as(err, "invalid_input", "a view read as a list")) {
        return 1;
    }
    err = NULL;
    rectilis_view_list_free(back);
    rectilis_view_list_free(list);
    rectilis_view_free(a);
    rectilis_view_free(b);

    /* Go to a cell by name: every placement of it, each with the window it is shown in. */
    rectilis_located *found = rectilis_locate(index, NULL, "CELL", &err);
    if (found == NULL) {
        fail("locate", err);
        return 1;
    }
    size_t places = rectilis_located_count(found);
    if (places != 8 || rectilis_located_truncated(found)) {
        fprintf(stderr, "CELL is placed 8 times and go-to found %zu\n", places);
        return 1;
    }
    rectilis_found first;
    char *called = NULL;
    if (!rectilis_located_at(found, 0, &first, &err) ||
        (called = rectilis_located_name(found, 0, &err)) == NULL) {
        fail("located", err);
        return 1;
    }
    int64_t wide = first.place.x2 - first.place.x1;
    if (first.kind != RECTILIS_FOUND_KIND_CELL || strcmp(called, "CELL") != 0 ||
        first.window.x2 - first.window.x1 != 3 * wide) {
        fprintf(stderr, "the first place is not a placement of CELL framed three times across\n");
        return 1;
    }
    rectilis_string_free(called);
    if (rectilis_located_at(found, places, &first, &err) ||
        !refused_as(err, "invalid_argument", "a place past the end")) {
        return 1;
    }
    err = NULL;
    rectilis_located_free(found);

    /* The placement's view, and the same box framed: one window. */
    rectilis_view *placed = rectilis_view_of(index, &top, first.place, true, &err);
    rectilis_rect framed;
    if (placed == NULL || !rectilis_view_window(placed, &framed, &err) ||
        memcmp(&framed, &first.window, sizeof framed) != 0) {
        fprintf(stderr, "a placement framed is not the window go-to gave it\n");
        return 1;
    }

    /* A point has no name, and that is not an error. */
    rectilis_located *point = rectilis_locate(index, &top, "10,20", &err);
    rectilis_found at;
    if (point == NULL || rectilis_located_count(point) != 1 ||
        !rectilis_located_at(point, 0, &at, &err) || at.kind != RECTILIS_FOUND_KIND_POINT ||
        rectilis_located_name(point, 0, &err) != NULL || err != NULL) {
        fprintf(stderr, "a point was not found as a point\n");
        return 1;
    }
    rectilis_located_free(point);

    /* The width at a point of the L on layer 1, with the edges facing across it; and a list of no
     * layers refused rather than answered with nothing. */
    uint64_t metal[2] = {1, 0};
    rectilis_measured *measured =
        rectilis_measure_at(index, &top, 20, 4, metal, 1, NULL, NULL, &err);
    rectilis_edge_pair pair;
    if (measured == NULL || rectilis_measured_count(measured) != 1 ||
        rectilis_measured_unmeasured_count(measured) != 0 ||
        !rectilis_measured_at(measured, 0, &pair, &err)) {
        fail("measure", err);
        return 1;
    }
    if (pair.kind != RECTILIS_PAIR_KIND_WIDTH || pair.distance != 10 || pair.layer != 1 ||
        pair.first.x1 != 0 || pair.first.y1 != 0 || pair.first.x2 != 40 || pair.first.y2 != 0 ||
        pair.second.x1 != 10 || pair.second.y1 != 10 || pair.second.x2 != 40) {
        fprintf(stderr, "the L is not 10 wide at (20, 4) between its bottom and its step\n");
        return 1;
    }
    if (rectilis_measured_at(measured, 1, &pair, &err) ||
        !refused_as(err, "invalid_argument", "a pair past the end")) {
        return 1;
    }
    err = NULL;
    rectilis_measured_free(measured);
    if (rectilis_measure_at(index, &top, 20, 4, metal, 0, NULL, NULL, &err) != NULL ||
        !refused_as(err, "invalid_argument", "a list of no layers")) {
        return 1;
    }
    err = NULL;
    /* A reach of nothing is refused, as from Python and the command line. */
    uint64_t no_reach = 0;
    if (rectilis_measure_at(index, &top, 20, 4, metal, 1, NULL, &no_reach, &err) != NULL ||
        !refused_as(err, "invalid_argument", "a reach of 0")) {
        return 1;
    }
    err = NULL;

    /* Added to a list on disk, for `render --views` to draw. */
    size_t n = 0;
    if (!rectilis_view_list_add(list_path, mine, NULL, NULL, &n, &err) || n != 1 ||
        !rectilis_view_list_add(list_path, placed, "a placement", NULL, &n, &err) || n != 2) {
        fail("list add", err);
        return 1;
    }
    rectilis_view_free(placed);
    rectilis_view_free(mine);
    printf("  a view, a list and go-to agree with the command line\n");
    return 0;
}

int main(int argc, char **argv) {
    if (argc < 7) {
        fprintf(stderr, "usage: smoke <layout> <layout with several top cells> "
                        "<layout whose cell tables pass 64 MiB> <its view by rectilis view> "
                        "<the list views() builds> <a list to add to>\n");
        return 2;
    }
    printf("rectilis %s\n", rectilis_version());

    rectilis_error *err = NULL;
    rectilis_index *index = rectilis_index_open(argv[1], NULL, 0, &err);
    if (index == NULL) {
        fail("open", err);
        return 1;
    }

    rectilis_info info;
    if (!rectilis_index_info(index, &info, &err)) {
        fail("info", err);
        return 1;
    }
    printf("  format %u, %u cells, %g m per dbu\n", info.format, info.cell_count,
           info.meters_per_dbu);

    uint32_t top = 0;
    if (!rectilis_top_cell(index, &top, &err)) {
        fail("top cell", err);
        return 1;
    }
    char *name = rectilis_cell_name(index, top, &err);
    if (name == NULL) {
        fail("cell name", err);
        return 1;
    }
    printf("  top cell %s\n", name);
    rectilis_string_free(name);

    rectilis_rect bbox;
    if (!rectilis_cell_bbox(index, top, &bbox, &err)) {
        fprintf(stderr, "the top cell has no box\n");
        return 1;
    }
    printf("  box %lld,%lld to %lld,%lld\n", (long long)bbox.x1, (long long)bbox.y1,
           (long long)bbox.x2, (long long)bbox.y2);

    if (!rectilis_query_polygons(index, top, &bbox, false, count, NULL, &err)) {
        fail("query", err);
        return 1;
    }
    printf("  %zu polygons, %zu points\n", polygons, points_seen);
    if (polygons == 0) {
        fprintf(stderr, "the query found nothing\n");
        return 1;
    }

    /* A file against itself: no difference, and answered without comparing a region. */
    rectilis_index *again = rectilis_index_open(argv[1], NULL, 0, &err);
    if (again == NULL) {
        fail("second open", err);
        return 1;
    }
    rectilis_diff_summary summary;
    if (!rectilis_diff(index, top, again, top, NULL, NULL, note, NULL, &summary, &err)) {
        fail("diff", err);
        return 1;
    }
    printf("  area %llu, layers %llu, regions %llu, complete %u, skipped %u\n",
           (unsigned long long)summary.area, (unsigned long long)summary.layers,
           (unsigned long long)summary.regions_compared, summary.complete,
           summary.skipped_identical);
    if (summary.area != 0 || summary.layers != 0) {
        fprintf(stderr, "a file differs from itself\n");
        return 1;
    }
    if (!summary.skipped_identical) {
        fprintf(stderr, "the fingerprints did not match\n");
        return 1;
    }

    /* A recipe: the layout flattened into one cell and written beside it as GDSII. */
    {
        char recipe[4096];
        snprintf(recipe, sizeof recipe,
                 "{\"inputs\": [{\"path\": \"%s\"}], \"ops\": [{\"op\": \"flatten\"}], "
                 "\"output\": {\"path\": \"%s.flat.gds\"}}",
                 argv[1], argv[1]);
        char *report = rectilis_apply(recipe, 0, &err);
        if (report == NULL) {
            fail("apply", err);
            return 1;
        }
        if (strstr(report, "\"cells\":1,") == NULL) {
            fprintf(stderr, "flattening did not give one cell: %s\n", report);
            return 1;
        }
        printf("  a recipe flattened the layout to one cell\n");
        rectilis_string_free(report);
        /* The output is there now, and the recipe does not let it be replaced. */
        if (rectilis_apply(recipe, 0, &err) != NULL || err == NULL ||
            strcmp(rectilis_error_code(err), "invalid_argument") != 0) {
            fprintf(stderr, "a recipe over a layout already there was not refused\n");
            return 1;
        }
        rectilis_error_free(err);
        err = NULL;
        if (rectilis_apply("{\"inputs\": []}", 0, &err) != NULL || err == NULL) {
            fprintf(stderr, "a recipe with no input was not refused\n");
            return 1;
        }
        rectilis_error_free(err);
        err = NULL;
    }

    /* The same pair without the whole-file shortcut: the hierarchy still answers it region by
       region, so nothing is compared and the regions it skipped are counted. */
    /* region_side, sliver, no_skip_identical, no_skip_shared, layers, layer_count. A null
     * layer list asks for every layer, which is what a zeroed struct gets too. */
    rectilis_diff_options by_region = {0, 0, 1, 0, NULL, 0};
    rectilis_diff_summary regionwise;
    if (!rectilis_diff(index, top, again, top, NULL, &by_region, note, NULL, &regionwise, &err)) {
        fail("diff by region", err);
        return 1;
    }
    printf("  by hierarchy: compared %llu, skipped %llu\n",
           (unsigned long long)regionwise.regions_compared,
           (unsigned long long)regionwise.regions_skipped);
    if (regionwise.area != 0 || regionwise.regions_compared != 0 ||
        regionwise.regions_skipped == 0) {
        fprintf(stderr, "the hierarchy did not answer for the whole area\n");
        return 1;
    }

    /* The same pair by the octilinear engine, which has a summary of its own because its area is
       in eighths of a square database unit and a field called `area` would be eight times what
       every reader of the other struct expects. */
    rectilis_oct_diff_summary in_eighths;
    if (!rectilis_diff_oct(index, top, again, top, NULL, NULL, note_eighths, NULL, &in_eighths,
                         &err)) {
        fail("octilinear diff", err);
        return 1;
    }
    printf("  octilinear: area %llu eighths, layers %llu, complete %u\n",
           (unsigned long long)in_eighths.area_eighths, (unsigned long long)in_eighths.layers,
           in_eighths.complete);
    if (in_eighths.area_eighths != 0 || in_eighths.layers != 0 || !in_eighths.complete) {
        fprintf(stderr, "a file differs from itself by the octilinear engine\n");
        return 1;
    }

    /* A sliver rule applies to that engine too, now that it can open a region. The pair is
       identical, so the rule has nothing to drop and the answer is still nothing. */
    rectilis_diff_options with_sliver = {0, 3, 0, 0, NULL, 0};
    rectilis_oct_diff_summary slivered;
    if (!rectilis_diff_oct(index, top, again, top, NULL, &with_sliver, NULL, NULL, &slivered,
                         &err)) {
        fail("octilinear diff with a sliver rule", err);
        return 1;
    }
    if (slivered.area_eighths != 0 || !slivered.complete) {
        fprintf(stderr, "a sliver rule changed a file's difference from itself\n");
        return 1;
    }
    printf("  octilinear with a sliver rule: area %llu eighths\n",
           (unsigned long long)slivered.area_eighths);

    /* The geometric operations on a layer of the file. */
    rectilis_region *metal = rectilis_merged_layer(index, top, 1, 0, NULL, &err);
    if (metal == NULL) {
        fail("merged layer", err);
        return 1;
    }
    uint64_t merged_area = 0;
    uint64_t merged_perimeter = 0;
    if (!rectilis_region_area(metal, &merged_area, &err) ||
        !rectilis_region_perimeter(metal, &merged_perimeter, &err)) {
        fail("region measurements", err);
        return 1;
    }
    printf("  layer 1/0 merged: area %llu, perimeter %llu, %zu rectangles\n",
           (unsigned long long)merged_area, (unsigned long long)merged_perimeter,
           rectilis_region_rect_count(metal));
    if (merged_area == 0) {
        fprintf(stderr, "the merged layer covers nothing\n");
        return 1;
    }

    /* Growing adds area; opening by a unit leaves a shape that wide alone. */
    rectilis_region *grown = rectilis_region_grown(metal, 10, &err);
    uint64_t grown_area = 0;
    if (grown == NULL || !rectilis_region_area(grown, &grown_area, &err)) {
        fail("grown", err);
        return 1;
    }
    if (grown_area <= merged_area) {
        fprintf(stderr, "growing did not add area\n");
        return 1;
    }

    /* The pieces of a region, which is what turns a rule's answer into a count of violations
       rather than a count of the rectangles it is held as. Two squares apart are two pieces; two
       sharing only a corner are one, because a region is connected as a closed set, and a search
       for a shared edge would report one pinched channel as two violations. */
    {
        const int64_t apart[] = {0,   0, 100, 0,   100, 100, 0,   100,
                                 200, 0, 300, 0,   300, 100, 200, 100};
        const int64_t corner[] = {0,   0,   100, 0,   100, 100, 0,   100,
                                  100, 100, 200, 100, 200, 200, 100, 200};
        const size_t two[] = {4, 4};
        rectilis_region *split = rectilis_merge(apart, two, 2, &err);
        rectilis_region *joined = rectilis_merge(corner, two, 2, &err);
        if (split == NULL || joined == NULL) {
            fail("merging for the pieces", err);
            return 1;
        }
        rectilis_components *pieces = rectilis_region_components(split, &err);
        rectilis_components *one = rectilis_region_components(joined, &err);
        if (pieces == NULL || one == NULL) {
            fail("the pieces", err);
            return 1;
        }
        uint64_t total = 0;
        size_t i = 0;
        for (i = 0; i < rectilis_components_count(pieces); i++) {
            /* A piece is a region, so every region call works on it. It is borrowed: freeing it
               is the handle's job and not this loop's. */
            const rectilis_region *piece = rectilis_components_at(pieces, i, &err);
            uint64_t piece_area = 0;
            if (piece == NULL || !rectilis_region_area(piece, &piece_area, &err) ||
                rectilis_region_rect_count(piece) != 1) {
                fail("a piece", err);
                return 1;
            }
            total += piece_area;
        }
        printf("  pieces: %zu apart filling %llu, %zu sharing a corner\n",
               rectilis_components_count(pieces), (unsigned long long)total,
               rectilis_components_count(one));
        if (rectilis_components_count(pieces) != 2 || total != 2 * 100 * 100) {
            fprintf(stderr, "two squares apart are not two pieces filling the region\n");
            return 1;
        }
        if (rectilis_components_count(one) != 1) {
            fprintf(stderr, "a shared corner is one piece, not %zu\n",
                    rectilis_components_count(one));
            return 1;
        }
        /* Past the end is an error saying how many there are, not a wrong answer. */
        rectilis_error *past = NULL;
        if (rectilis_components_at(pieces, 2, &past) != NULL) {
            fprintf(stderr, "a third piece was handed out\n");
            return 1;
        }
        if (past == NULL || strstr(rectilis_error_message(past), "splits into 2") == NULL) {
            fprintf(stderr, "asking past the end did not say how many there are\n");
            return 1;
        }
        rectilis_error_free(past);
        rectilis_components_free(pieces);
        rectilis_components_free(one);
        rectilis_region_free(split);
        rectilis_region_free(joined);
    }

    /* A turn keeps the area; forty-five degrees is refused. */
    rectilis_region *turned = rectilis_region_transformed(metal, 90, false, 1, &err);
    uint64_t turned_area = 0;
    if (turned == NULL || !rectilis_region_area(turned, &turned_area, &err)) {
        fail("turned", err);
        return 1;
    }
    if (turned_area != merged_area) {
        fprintf(stderr, "a quarter turn changed the area\n");
        return 1;
    }
    rectilis_error *refused = NULL;
    if (rectilis_region_transformed(metal, 45, false, 1, &refused) != NULL) {
        fprintf(stderr, "a diamond was accepted\n");
        return 1;
    }
    rectilis_error_free(refused);

    rectilis_region_free(turned);
    rectilis_region_free(grown);
    rectilis_region_free(metal);

    /* The octilinear engine: a diamond, which the rectilinear one cannot take at all. Its area is
       two hundred square units, reported in eighths of one so that a half-unit vertex stays
       exact, and the whole of its boundary is diagonal. */
    {
        const int64_t diamond[] = {10, 0, 0, 10, -10, 0, 0, -10};
        const size_t points[] = {4};
        rectilis_error *rectilinear = NULL;
        if (rectilis_merge(diamond, points, 1, &rectilinear) != NULL) {
            fprintf(stderr, "the rectilinear engine took a diamond\n");
            return 1;
        }
        /* The refusal says which it is by a code, which is what a caller compares, and carries
           the exit code the command line gives the same failure. It is not a limit. */
        rectilis_limit hit;
        if (strcmp(rectilis_error_code(rectilinear), "not_rectilinear") != 0 ||
            rectilis_error_exit_code(rectilinear) != 2 ||
            rectilis_error_limit(rectilinear, &hit)) {
            fprintf(stderr, "a diamond was refused as %s\n", rectilis_error_code(rectilinear));
            return 1;
        }
        rectilis_error_free(rectilinear);

        rectilis_oct_region *oct =
            rectilis_boolean_oct(diamond, points, 1, NULL, NULL, 0, RECTILIS_BOOL_OP_OR, &err);
        if (oct == NULL) {
            fail("octilinear boolean", err);
            return 1;
        }
        uint64_t eighths = 0;
        uint64_t orthogonal = 0;
        uint64_t diagonal = 0;
        if (!rectilis_oct_region_area_eighths(oct, &eighths, &err) ||
            !rectilis_oct_region_perimeter(oct, &orthogonal, &diagonal, &err)) {
            fail("octilinear measurements", err);
            return 1;
        }
        printf("  diamond: area %llu eighths, perimeter %llu + %llu * sqrt(2) halves, "
               "%zu trapezoids\n",
               (unsigned long long)eighths, (unsigned long long)orthogonal,
               (unsigned long long)diagonal, rectilis_oct_region_trapezoid_count(oct));
        if (eighths != 200 * 8 || orthogonal != 0 || diagonal != 40 * 2) {
            fprintf(stderr, "the diamond was measured wrongly\n");
            return 1;
        }
        int64_t trapezoid[6] = {0};
        if (rectilis_oct_region_trapezoid_count(oct) != 2 ||
            !rectilis_oct_region_trapezoid(oct, 0, trapezoid, &err)) {
            fail("octilinear trapezoid", err);
            return 1;
        }
        if (trapezoid[0] >= trapezoid[1]) {
            fprintf(stderr, "a trapezoid has no width\n");
            return 1;
        }
        int rings_seen = 0;
        if (!rectilis_oct_region_rings(oct, count_ring, &rings_seen, &err)) {
            fail("octilinear rings", err);
            return 1;
        }
        if (rings_seen != 1) {
            fprintf(stderr, "a diamond is one ring, not %d\n", rings_seen);
            return 1;
        }
        /* The diamond is two trapezoids and one piece: they are joined along the widest line,
           where a trapezoid's right side meets the other's left. Two diamonds meeting at their
           tips are one piece with two rings - a piece is a connected set and a ring is a
           boundary, and at a pinch the two part company. */
        rectilis_oct_components *slabs = rectilis_oct_region_components(oct, &err);
        if (slabs == NULL || rectilis_oct_components_count(slabs) != 1) {
            fail("the octilinear pieces", err);
            return 1;
        }
        const int64_t touching[] = {10, 0,  0,  10, -10, 0,  0,  -10,
                                    30, 0,  20, 10, 10,  0,  20, -10};
        const int64_t away[] = {10, 0,  0,  10, -10, 0,  0,  -10,
                                50, 0,  40, 10, 30,  0,  40, -10};
        const size_t both[] = {4, 4};
        rectilis_oct_region *tips =
            rectilis_boolean_oct(touching, both, 2, NULL, NULL, 0, RECTILIS_BOOL_OP_OR, &err);
        rectilis_oct_region *apart_oct =
            rectilis_boolean_oct(away, both, 2, NULL, NULL, 0, RECTILIS_BOOL_OP_OR, &err);
        if (tips == NULL || apart_oct == NULL) {
            fail("two diamonds", err);
            return 1;
        }
        rectilis_oct_components *at_the_tips = rectilis_oct_region_components(tips, &err);
        rectilis_oct_components *two_pieces = rectilis_oct_region_components(apart_oct, &err);
        if (at_the_tips == NULL || two_pieces == NULL) {
            fail("the pieces of two diamonds", err);
            return 1;
        }
        int tip_rings = 0;
        if (!rectilis_oct_region_rings(tips, count_ring, &tip_rings, &err)) {
            fail("the rings of two diamonds", err);
            return 1;
        }
        uint64_t piece_eighths = 0;
        uint64_t both_eighths = 0;
        size_t j = 0;
        for (j = 0; j < rectilis_oct_components_count(two_pieces); j++) {
            const rectilis_oct_region *piece = rectilis_oct_components_at(two_pieces, j, &err);
            uint64_t one_eighths = 0;
            if (piece == NULL || !rectilis_oct_region_area_eighths(piece, &one_eighths, &err)) {
                fail("an octilinear piece", err);
                return 1;
            }
            piece_eighths += one_eighths;
        }
        rectilis_oct_region_area_eighths(apart_oct, &both_eighths, &err);
        printf("  octilinear pieces: one diamond is %zu, at the tips %zu with %d rings, "
               "apart %zu filling %llu eighths\n",
               rectilis_oct_components_count(slabs), rectilis_oct_components_count(at_the_tips),
               tip_rings, rectilis_oct_components_count(two_pieces),
               (unsigned long long)piece_eighths);
        if (rectilis_oct_components_count(at_the_tips) != 1 || tip_rings != 2) {
            fprintf(stderr, "two diamonds at their tips are one piece with two rings\n");
            return 1;
        }
        if (rectilis_oct_components_count(two_pieces) != 2 || piece_eighths != both_eighths) {
            fprintf(stderr, "two diamonds apart are not two pieces filling the region\n");
            return 1;
        }
        rectilis_oct_components_free(slabs);
        rectilis_oct_components_free(at_the_tips);
        rectilis_oct_components_free(two_pieces);
        rectilis_oct_region_free(tips);
        rectilis_oct_region_free(apart_oct);

        /* The width rule on the diamond, which is the question no rectilinear engine can answer
           on it: a box of side 9 fits inside `|x| + |y| <= 10` with room to move, a box of side
           10 fits in one position of no area, and anything wider does not fit. */
        rectilis_oct_region *wide = rectilis_oct_region_at_least_wide(oct, 10, &err);
        rectilis_oct_region *too_wide = rectilis_oct_region_at_least_wide(oct, 11, &err);
        rectilis_oct_region *narrow = rectilis_oct_region_narrower_than(oct, 10, &err);
        if (wide == NULL || too_wide == NULL || narrow == NULL) {
            fail("the width rule", err);
            return 1;
        }
        uint64_t wide_eighths = 0;
        uint64_t narrow_eighths = 0;
        rectilis_oct_region_area_eighths(wide, &wide_eighths, &err);
        rectilis_oct_region_area_eighths(narrow, &narrow_eighths, &err);
        printf("  diamond width rule: %llu eighths wide enough, %llu too narrow\n",
               (unsigned long long)wide_eighths, (unsigned long long)narrow_eighths);
        if (!rectilis_oct_region_is_empty(too_wide) || rectilis_oct_region_is_empty(narrow)) {
            fprintf(stderr, "the width rule on a diamond came out wrong\n");
            return 1;
        }
        if (wide_eighths + narrow_eighths != 200 * 8) {
            fprintf(stderr, "what a box fits in plus what it does not is %llu, not the whole\n",
                    (unsigned long long)(wide_eighths + narrow_eighths));
            return 1;
        }
        rectilis_oct_region_free(wide);
        rectilis_oct_region_free(too_wide);
        rectilis_oct_region_free(narrow);

        /* A translation changes no area, and there is no turn: a right-angle turn of a trapezoid
           decomposition is a re-sweep rather than a relabelling of corners. */
        rectilis_oct_region *moved = rectilis_oct_region_translated(oct, 1000, -7, &err);
        uint64_t moved_eighths = 0;
        if (moved == NULL || !rectilis_oct_region_area_eighths(moved, &moved_eighths, &err)) {
            fail("translating an octilinear region", err);
            return 1;
        }
        if (moved_eighths != 200 * 8) {
            fprintf(stderr, "a translation changed the area to %llu\n",
                    (unsigned long long)moved_eighths);
            return 1;
        }
        rectilis_oct_region_free(moved);

        /* A move that would carry the region past the engine's bound is an error, not a region at
           the bound: this is the one call that could manufacture geometry the engine refuses to
           be given. */
        rectilis_error *too_far = NULL;
        if (rectilis_oct_region_translated(oct, INT64_MAX / 4, 0, &too_far) != NULL) {
            fprintf(stderr, "a translation past the bound was taken\n");
            return 1;
        }
        if (too_far == NULL || strstr(rectilis_error_message(too_far), "carry it past") == NULL) {
            fprintf(stderr, "the refusal did not say why\n");
            return 1;
        }
        rectilis_error_free(too_far);

        /* A quarter turn is exact and is not a relabelling of the trapezoids: the region is held
           as trapezoids with vertical sides, and after the turn those sides are horizontal, so it
           is re-swept. The area must survive it exactly. */
        rectilis_oct_region *turned = rectilis_oct_region_transformed(oct, 90, false, 1, &err);
        uint64_t turned_eighths = 0;
        if (turned == NULL || !rectilis_oct_region_area_eighths(turned, &turned_eighths, &err)) {
            fail("turning an octilinear region", err);
            return 1;
        }
        if (turned_eighths != eighths) {
            fprintf(stderr, "a quarter turn changed the area\n");
            return 1;
        }
        rectilis_oct_region_free(turned);

        /* Scaling by three multiplies the area by nine, exactly. */
        rectilis_oct_region *thrice = rectilis_oct_region_transformed(oct, 0, false, 3, &err);
        uint64_t thrice_eighths = 0;
        if (thrice == NULL || !rectilis_oct_region_area_eighths(thrice, &thrice_eighths, &err)) {
            fail("scaling an octilinear region", err);
            return 1;
        }
        if (thrice_eighths != eighths * 9) {
            fprintf(stderr, "scaling by three did not multiply the area by nine\n");
            return 1;
        }
        rectilis_oct_region_free(thrice);

        /* The region on the whole-unit grid, for writing to a file. The diamond's vertices are
           all on whole units already, so the two directions give the same parts and the same
           count - which is the common case and must cost nothing. */
        size_t out_parts = 0;
        size_t in_parts = 0;
        if (!rectilis_oct_region_rounded(oct, true, count_parts, &out_parts, &err) ||
            !rectilis_oct_region_rounded(oct, false, count_parts, &in_parts, &err)) {
            fail("rounding an octilinear region", err);
            return 1;
        }
        if (out_parts == 0 || out_parts != in_parts) {
            fprintf(stderr, "rounding gave %zu parts outward and %zu inward\n", out_parts, in_parts);
            return 1;
        }

        /* An eighth of a turn, and a magnification of zero, are errors that say why rather than
           approximations. Zero is not read as one: that would answer a question nobody asked. */
        rectilis_error *odd = NULL;
        if (rectilis_oct_region_transformed(oct, 45, false, 1, &odd) != NULL) {
            fprintf(stderr, "an eighth of a turn was taken\n");
            return 1;
        }
        if (odd == NULL || strstr(rectilis_error_message(odd), "right angle") == NULL) {
            fprintf(stderr, "the refusal did not say why\n");
            return 1;
        }
        rectilis_error_free(odd);
        rectilis_error *nought = NULL;
        if (rectilis_oct_region_transformed(oct, 0, false, 0, &nought) != NULL) {
            fprintf(stderr, "a magnification of zero was taken\n");
            return 1;
        }
        rectilis_error_free(nought);

        /* The spacing rule clamps a universe it cannot hold and answers anyway when the clamp
           cannot be seen - which is the common case, since "the whole world" is how a caller says
           there is no edge. This diamond is ten units across and the clamped side is at 2^60, so
           no gap near it is narrower than the rule in either the box asked about or the box used.
           Refusing here would break the commonest caller to fix the rarest. */
        const rectilis_rect whole_world = {INT64_MIN, INT64_MIN, INT64_MAX, INT64_MAX};
        rectilis_oct_region *no_edge =
            rectilis_oct_region_gaps_narrower_than(oct, 5, &whole_world, &err);
        if (no_edge == NULL) {
            fail("the whole world as a universe", err);
            return 1;
        }
        if (!rectilis_oct_region_is_empty(no_edge)) {
            fprintf(stderr, "a lone diamond has no gap narrower than five\n");
            return 1;
        }
        rectilis_oct_region_free(no_edge);

        rectilis_oct_region_free(oct);

        /* Thirty degrees is curvilinear data and stays refused by both engines. */
        const int64_t slanted[] = {0, 0, 100, 30, 0, 100};
        const size_t slanted_points[] = {3};
        rectilis_error *angle = NULL;
        if (rectilis_boolean_oct(slanted, slanted_points, 1, NULL, NULL, 0, RECTILIS_BOOL_OP_OR,
                               &angle) != NULL) {
            fprintf(stderr, "an arbitrary angle was accepted\n");
            return 1;
        }
        if (strstr(rectilis_error_message(angle), "forty-five") == NULL) {
            fprintf(stderr, "the refusal did not mention forty-five degrees\n");
            return 1;
        }
        rectilis_error_free(angle);
    }

    /* The checks: a fixture generated in this repository is unlikely to break a tight rule, so the
     * rule here is a loose one, and what is proved is that the surface works - a handle comes
     * back, a finding carries its rule, area, box and outline, and the summary agrees with the
     * count. */
    {
        rectilis_rule rules[1];
        rules[0].kind = RECTILIS_RULE_KIND_SPACE;
        rules[0].layer = 1;
        rules[0].datatype = 0;
        rules[0].by_layer = 0;
        rules[0].by_datatype = 0;
        rules[0].units = 400;
        rectilis_findings *found =
            rectilis_check(index, top, rules, 1, NULL, 0, 0, &err);
        if (found == NULL) {
            fail("check", err);
            return 1;
        }
        rectilis_check_summary summary;
        if (!rectilis_findings_summary(found, &summary, &err)) {
            fail("check summary", err);
            return 1;
        }
        if (summary.findings != rectilis_findings_count(found)) {
            fprintf(stderr, "the summary and the handle disagree on how many were found\n");
            return 1;
        }
        printf("  %llu violations of one rule over %llu regions\n",
               (unsigned long long)summary.findings, (unsigned long long)summary.regions);
        for (size_t i = 0; i < rectilis_findings_count(found); ++i) {
            char *rule = rectilis_finding_rule(found, i, &err);
            if (rule == NULL) {
                fail("finding rule", err);
                return 1;
            }
            if (strcmp(rule, "space 1/0:400") != 0) {
                fprintf(stderr, "a finding named the rule %s\n", rule);
                return 1;
            }
            rectilis_string_free(rule);
            uint64_t area = 0;
            if (!rectilis_finding_area(found, i, &area, &err)) {
                fail("finding area", err);
                return 1;
            }
            if (area == 0) {
                fprintf(stderr, "a violation covering nothing\n");
                return 1;
            }
            rectilis_rect at;
            if (!rectilis_finding_bbox(found, i, &at, &err)) {
                fprintf(stderr, "a violation with no box\n");
                return 1;
            }
            if (at.x1 > at.x2 || at.y1 > at.y2) {
                fprintf(stderr, "a violation's box runs backwards\n");
                return 1;
            }
            int rings_seen = 0;
            if (!rectilis_finding_rings(found, i, count_ring, &rings_seen, &err)) {
                fail("finding rings", err);
                return 1;
            }
            if (rings_seen < 1) {
                fprintf(stderr, "a violation with no outline\n");
                return 1;
            }
        }
        rectilis_findings_free(found);

        /* A rule nothing can break is refused rather than answered with nothing. */
        rules[0].units = 1;
        rectilis_error *tiny = NULL;
        if (rectilis_check(index, top, rules, 1, NULL, 0, 0, &tiny) != NULL) {
            fprintf(stderr, "a one-unit rule was accepted\n");
            return 1;
        }
        if (strstr(rectilis_error_message(tiny), "not touching") == NULL) {
            fprintf(stderr, "the refusal did not say why: %s\n", rectilis_error_message(tiny));
            return 1;
        }
        rectilis_error_free(tiny);

        /* An area rule, whose reach is its own area: a shape reaching that far past a region
         * holds at least that much and keeps the rule, so a box short of the cell is answerable
         * like any other. */
        rules[0].kind = RECTILIS_RULE_KIND_AREA;
        rules[0].units = 1000;
        rectilis_findings *areas = rectilis_check(index, top, rules, 1, NULL, 0, 0, &err);
        if (areas == NULL) {
            fail("area check", err);
            return 1;
        }
        printf("  %zu shapes under 1,000 square units\n", rectilis_findings_count(areas));

        rectilis_rect part;
        part.x1 = 0;
        part.y1 = 0;
        part.x2 = 100;
        part.y2 = 100;
        rectilis_findings *windowed = rectilis_check(index, top, rules, 1, &part, 0, 0, &err);
        if (windowed == NULL) {
            fail("area check over a box", err);
            return 1;
        }
        if (rectilis_findings_count(windowed) > rectilis_findings_count(areas)) {
            fprintf(stderr, "a box found more than the whole cell did\n");
            return 1;
        }
        printf("  %zu of them in the corner box\n", rectilis_findings_count(windowed));

        /* What an edit between two runs did, from two runs held in memory and no findings file
         * between them. The corner box stands in for the later run: every place it did not reach
         * is one the comparison has to call fixed, and it can introduce nothing, so a gate
         * reading this pair stays green. */
        rectilis_places *places = rectilis_findings_compare(areas, windowed, 0, &err);
        if (places == NULL) {
            fail("compare", err);
            return 1;
        }
        size_t fixed = 0;
        size_t unchanged = 0;
        size_t introduced = 0;
        for (size_t i = 0; i < rectilis_places_count(places); ++i) {
            rectilis_place said;
            if (!rectilis_place_info(places, i, &said, &err)) {
                fail("place", err);
                return 1;
            }
            if (said.change == RECTILIS_CHANGE_FIXED) {
                ++fixed;
            } else if (said.change == RECTILIS_CHANGE_UNCHANGED) {
                ++unchanged;
            } else if (said.change == RECTILIS_CHANGE_NEW) {
                ++introduced;
            }
            if (said.before + said.after == 0) {
                fprintf(stderr, "a place neither run reported\n");
                return 1;
            }
            /* Every finding a place names is one of the runs that were compared. */
            for (size_t k = 0; k < said.before; ++k) {
                size_t at = 0;
                if (!rectilis_place_before(places, i, k, &at, &err)) {
                    fail("place before", err);
                    return 1;
                }
                if (at >= rectilis_findings_count(areas)) {
                    fprintf(stderr, "a place names finding %zu of a run of %zu\n", at,
                            rectilis_findings_count(areas));
                    return 1;
                }
            }
            for (size_t k = 0; k < said.after; ++k) {
                size_t at = 0;
                if (!rectilis_place_after(places, i, k, &at, &err)) {
                    fail("place after", err);
                    return 1;
                }
                if (at >= rectilis_findings_count(windowed)) {
                    fprintf(stderr, "a place names finding %zu of a run of %zu\n", at,
                            rectilis_findings_count(windowed));
                    return 1;
                }
            }
            char *of = rectilis_place_rule(places, i, &err);
            if (of == NULL) {
                fail("place rule", err);
                return 1;
            }
            if (strcmp(of, "area 1/0:1000") != 0) {
                fprintf(stderr, "a place named the rule %s\n", of);
                return 1;
            }
            rectilis_string_free(of);
        }
        if (introduced != 0) {
            fprintf(stderr, "a run over part of the cell introduced %zu places\n", introduced);
            return 1;
        }
        if (unchanged != rectilis_findings_count(windowed)) {
            fprintf(stderr, "the corner box found %zu and kept %zu of them\n",
                    rectilis_findings_count(windowed), unchanged);
            return 1;
        }
        printf("  the corner box dropped %zu places and kept %zu, introducing none\n", fixed,
               unchanged);
        rectilis_places_free(places);
        rectilis_findings_free(windowed);
        rectilis_findings_free(areas);

        /* And the same number asked about the holes rather than the shapes. */
        rules[0].kind = RECTILIS_RULE_KIND_ENCLOSED_AREA;
        rectilis_findings *holes = rectilis_check(index, top, rules, 1, NULL, 0, 0, &err);
        if (holes == NULL) {
            fail("enclosed area check", err);
            return 1;
        }
        printf("  %zu holes under 1,000 square units\n", rectilis_findings_count(holes));
        rectilis_findings_free(holes);

        /* And a perimeter rule, whose reach is half its own number: a connected shape's boundary
         * is at least twice its box's width plus height. The boundary it was judged on comes back
         * beside the area. */
        rules[0].kind = RECTILIS_RULE_KIND_PERIMETER;
        rules[0].units = 200;
        rectilis_findings *short_boundaries = rectilis_check(index, top, rules, 1, NULL, 0, 0, &err);
        if (short_boundaries == NULL) {
            fail("perimeter check", err);
            return 1;
        }
        printf("  %zu shapes with a boundary under 200\n",
               rectilis_findings_count(short_boundaries));
        if (rectilis_findings_count(short_boundaries) > 0) {
            uint64_t boundary = 0;
            if (!rectilis_finding_perimeter(short_boundaries, 0, &boundary, &err)) {
                fail("finding perimeter", err);
                return 1;
            }
            if (boundary == 0 || boundary >= 200) {
                fprintf(stderr, "a boundary of %llu is not under the rule\n",
                        (unsigned long long)boundary);
                return 1;
            }
            printf("  the first of them has a boundary of %llu\n", (unsigned long long)boundary);
        }
        rectilis_findings_free(short_boundaries);
    }

    /* What the file holds, and what it calls it. A caller with no way to ask this has to run
     * the command line to learn which numbers to pass to everything else here. */
    {
        struct seen {
            unsigned count;
            uint64_t first_layer;
            uint64_t first_datatype;
        } seen = {0, 0, 0};
        if (!rectilis_layers(index, count_layer, &seen, &err)) {
            fail("layers", err);
            return 1;
        }
        if (seen.count == 0) {
            fprintf(stderr, "a file with geometry listed no layers\n");
            return 1;
        }
        printf("  %u layers, the first %llu/%llu\n", seen.count,
               (unsigned long long)seen.first_layer, (unsigned long long)seen.first_datatype);

        /* A name the file does not give is null and success: an answer, not a failure. */
        char *name = NULL;
        if (!rectilis_layer_name(index, seen.first_layer, seen.first_datatype, false, &name, &err)) {
            fail("layer name", err);
            return 1;
        }
        printf("  it calls that layer %s\n", name == NULL ? "nothing" : name);
        rectilis_string_free(name);
    }

    /* A file with several top cells. Asking for *the* top cell has to fail, and the failure
       has to say where to go next: naming a cell is no use to a caller with no names. */
    rectilis_index *several = rectilis_index_open(argv[2], NULL, 0, &err);
    if (several == NULL) {
        fail("open the multi-top fixture", err);
    }
    uint32_t only = 0;
    rectilis_error *no_single = NULL;
    if (rectilis_top_cell(several, &only, &no_single)) {
        fprintf(stderr, "a file with several top cells named one\n");
        return 1;
    }
    if (strstr(rectilis_error_message(no_single), "rectilis_top_cells") == NULL) {
        fprintf(stderr, "the refusal does not name the call that lists them: %s\n",
                rectilis_error_message(no_single));
        return 1;
    }
    rectilis_error_free(no_single);

    struct cells tops = {{0}, 0};
    if (!rectilis_top_cells(several, gather_cell, &tops, &err)) {
        fail("list the top cells", err);
    }
    /* Three, not two: the fixture carries a cell nothing places and nothing is in, which is a
       top cell as much as the two with geometry are. A walk that answered only the cells with
       shapes would miss it, and a caller asking what it may open wants it listed. */
    if (tops.count != 3) {
        fprintf(stderr, "%zu top cells, not three\n", tops.count);
        return 1;
    }
    /* Every id is one the rest of the ABI takes, which is what makes the listing usable. An
       empty cell has no box, and saying so is not an error. */
    size_t with_a_box = 0;
    for (size_t i = 0; i < tops.count; i++) {
        rectilis_rect box4;
        rectilis_error *per_cell = NULL;
        if (rectilis_cell_bbox(several, tops.ids[i], &box4, &per_cell)) {
            if (box4.x2 <= box4.x1) {
                fprintf(stderr, "a top cell's box is empty\n");
                return 1;
            }
            with_a_box++;
        } else if (per_cell != NULL) {
            fail("the bbox of a top cell", per_cell);
        }
    }
    if (with_a_box != 2) {
        fprintf(stderr, "%zu top cells with a box, not two\n", with_a_box);
        return 1;
    }
    printf("  several top cells: %zu, two of them with a box\n", tops.count);
    rectilis_index_close(several);

    /* A limit, with its numbers and a flag for each one the engine may not know, and the budget
       to pass instead. */
    {
        const uint64_t budget = 64u << 20;
        rectilis_error *over = NULL;
        if (rectilis_index_open(argv[3], NULL, budget, &over) != NULL) {
            fprintf(stderr, "100,000 cells fitted in 64 MiB\n");
            return 1;
        }
        rectilis_limit hit;
        if (strcmp(rectilis_error_code(over), "tables_over_budget") != 0 ||
            !rectilis_error_limit(over, &hit)) {
            fprintf(stderr, "a budget too small was refused as %s\n", rectilis_error_code(over));
            return 1;
        }
        if (strcmp(hit.name, "table_bytes") != 0 || !hit.has_need || hit.need <= hit.limit ||
            !hit.has_suggested || hit.suggested <= budget) {
            fprintf(stderr, "the limit %s came back as %llu of %llu, suggesting %llu\n", hit.name,
                    (unsigned long long)hit.need, (unsigned long long)hit.limit,
                    (unsigned long long)hit.suggested);
            return 1;
        }
        printf("  over the budget: %s, use %llu bytes\n", hit.name,
               (unsigned long long)hit.suggested);
        rectilis_error_free(over);
    }

    /* How much the file holds, from the index rather than by reading it. This fixture's top cell
       stores nothing of its own and places one cell eight times, so the two numbers are 2 and
       16 - the confusion the two calls exist to make impossible. */
    struct cells every = {{0}, 0};
    if (!rectilis_cells(index, gather_cell, &every, &err)) {
        fprintf(stderr, "cells: %s\n", rectilis_error_message(err));
        return 1;
    }
    if (every.count != 2) {
        fprintf(stderr, "%zu cells, not two\n", every.count);
        return 1;
    }
    uint64_t stored = 0;
    for (size_t i = 0; i < every.count; i++) {
        if (!rectilis_cell_layer_counts(index, every.ids[i], add_records, &stored, &err)) {
            fprintf(stderr, "layer counts: %s\n", rectilis_error_message(err));
            return 1;
        }
    }
    uint64_t whole = 0;
    if (!rectilis_cell_layer_totals(index, top, add_expanded, &whole, &err)) {
        fprintf(stderr, "layer totals: %s\n", rectilis_error_message(err));
        return 1;
    }
    if (stored != 2 || whole != 16) {
        fprintf(stderr, "%llu stored and %llu in the hierarchy, not 2 and 16\n",
                (unsigned long long)stored, (unsigned long long)whole);
        return 1;
    }
    printf("  %llu records stored, %llu shapes in the hierarchy\n", (unsigned long long)stored,
           (unsigned long long)whole);

    /* The figures the index keeps about each cell, which until now only `rectilis stats` reported:
       the top places the other cell eight times and stores no shape of its own, the other places
       nothing and stores the two records, and one level of hierarchy separates them. The file-wide
       placement count the command prints is these summed, which is how it arrives at it too. */
    uint64_t placements = 0;
    uint32_t ghosts = 0;
    for (size_t i = 0; i < every.count; i++) {
        rectilis_cell_figures f;
        if (!rectilis_cell_info(index, every.ids[i], &f, &err)) {
            fprintf(stderr, "cell info: %s\n", rectilis_error_message(err));
            return 1;
        }
        placements += f.instance_count;
        ghosts += f.ghost ? 1u : 0u;
    }
    rectilis_cell_figures head;
    if (!rectilis_cell_info(index, top, &head, &err)) {
        fprintf(stderr, "cell info: %s\n", rectilis_error_message(err));
        return 1;
    }
    if (placements != 8 || ghosts != 0 || head.depth_below != 1 || head.shape_records != 0) {
        fprintf(stderr, "%llu placements, %u ghosts, depth %u, %llu records in the top\n",
                (unsigned long long)placements, ghosts, head.depth_below,
                (unsigned long long)head.shape_records);
        return 1;
    }
    printf("  %llu placements over %u ghosts, the top %u deep and storing %llu shapes\n",
           (unsigned long long)placements, ghosts, head.depth_below,
           (unsigned long long)head.shape_records);

    /* A null handle is an error and not a crash. */
    rectilis_error *expected = NULL;
    if (rectilis_index_info(NULL, &info, &expected)) {
        fprintf(stderr, "a null handle was accepted\n");
        return 1;
    }
    if (strstr(rectilis_error_message(expected), "null") == NULL) {
        fprintf(stderr, "the refusal did not mention null\n");
        return 1;
    }
    rectilis_error_free(expected);

    if (views(index, top, bbox, argv[4], argv[5], argv[6]) != 0) {
        return 1;
    }

    rectilis_index_close(again);
    rectilis_index_close(index);
    printf("c smoke: ok\n");
    return 0;
}
