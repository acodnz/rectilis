// SPDX-License-Identifier: MIT OR Apache-2.0
// Proves the C++ wrapper compiles and behaves: a handle that closes itself, a failure that
// throws, and a lambda as a callback - including one that throws, which must come back out as a
// C++ exception rather than abort the process.
#include "rectilis.hpp"

#include <algorithm>
#include <cstdint>
#include <cstdio>
#include <functional>
#include <optional>
#include <string>
#include <type_traits>
#include <utility>
#include <vector>

// The wrapper calls `detail::check(rectilis_call(..., &err), err)`, and `take` and
// `take_optional` the same way, whose arguments C++ may evaluate in any order. With `err` taken
// by value, GCC on x86-64 copied it before the call wrote it: every failure there became
// `internal` "rectilis failed", and an optional string's failure came back as no string. Clang,
// and GCC on AArch64, read it afterwards, so the checks below of a failure's code caught it on
// one platform only. Held here as types, which every compiler checks alike.
static_assert(std::is_same_v<decltype(&rectilis::detail::check),
                             void (*)(bool, rectilis_error *const &)>,
              "detail::check must read the error after the call that writes it: by reference");
static_assert(std::is_same_v<decltype(&rectilis::detail::take),
                             std::string (*)(char *, rectilis_error *const &)>,
              "detail::take must read the error after the call that writes it: by reference");
static_assert(std::is_same_v<decltype(&rectilis::detail::take_optional),
                             std::optional<std::string> (*)(char *, rectilis_error *const &)>,
              "detail::take_optional must read the error after the call that writes it");

int main(int argc, char **argv) {
    if (argc < 4) {
        std::fprintf(stderr, "usage: smoke <layout> <layout with several top cells> "
                             "<layout whose cell tables pass 64 MiB>\n");
        return 2;
    }
    std::printf("rectilis %s\n", rectilis::version().c_str());

    try {
        rectilis::Index index = rectilis::Index::open(argv[1]);
        const rectilis_info info = index.info();
        const std::uint32_t top = index.top_cell();
        std::printf("  %u cells, top cell %s\n", info.cell_count, index.name_of(top).c_str());

        const auto box = index.bbox(top);
        if (!box.has_value()) {
            std::fprintf(stderr, "the top cell has no box\n");
            return 1;
        }

        std::size_t polygons = 0;
        index.polygons(top, &box.value(),
                       [&](std::uint64_t, std::uint64_t, const std::int64_t *, std::size_t) {
                           polygons += 1;
                           return true;
                       });
        std::printf("  %zu polygons\n", polygons);
        if (polygons == 0) {
            std::fprintf(stderr, "the query found nothing\n");
            return 1;
        }

        // A lambda that stops the walk.
        std::size_t first_only = 0;
        index.polygons(top, nullptr,
                       [&](std::uint64_t, std::uint64_t, const std::int64_t *, std::size_t) {
                           first_only += 1;
                           return false;
                       });
        if (first_only != 1) {
            std::fprintf(stderr, "false did not stop the walk: %zu\n", first_only);
            return 1;
        }

        // A file against itself.
        rectilis::Index again = rectilis::Index::open(argv[1]);
        const rectilis_diff_summary summary = index.diff(top, again, again.top_cell());
        if (summary.area != 0 || summary.skipped_identical == 0) {
            std::fprintf(stderr, "a file differs from itself\n");
            return 1;
        }

        // A move leaves the source safe to destroy.
        rectilis::Index moved = std::move(again);
        (void)moved.info();

        // The geometric operations through the wrapper.
        const rectilis::Region metal = index.merged_layer(top, 1, 0);
        std::printf("  layer 1/0 merged: area %llu over %zu rectangles\n",
                    static_cast<unsigned long long>(metal.area()), metal.rect_count());
        if (metal.area() == 0) {
            std::fprintf(stderr, "the merged layer covers nothing\n");
            return 1;
        }
        if (metal.grown(10).area() <= metal.area()) {
            std::fprintf(stderr, "growing did not add area\n");
            return 1;
        }
        if (metal.transformed(90).area() != metal.area()) {
            std::fprintf(stderr, "a quarter turn changed the area\n");
            return 1;
        }
        const std::vector<rectilis::Points> outline = metal.rings();
        if (outline.empty()) {
            std::fprintf(stderr, "a region with area has no outline\n");
            return 1;
        }

        // From a caller's own polygons, with a hole, and the rings wound to match.
        const rectilis::Points outer{{0, 0}, {100, 0}, {100, 100}, {0, 100}};
        const rectilis::Points hole{{25, 25}, {75, 25}, {75, 75}, {25, 75}};
        const rectilis::Region donut =
            rectilis::Region::boolean({outer}, {hole}, RECTILIS_BOOL_OP_NOT);
        if (donut.area() != 100 * 100 - 50 * 50) {
            std::fprintf(stderr, "the donut's area is %llu\n",
                         static_cast<unsigned long long>(donut.area()));
            return 1;
        }
        if (donut.rings().size() != 2) {
            std::fprintf(stderr, "a donut has two rings, not %zu\n", donut.rings().size());
            return 1;
        }

        // The pieces of a region, borrowed from the object that holds them: a piece is a
        // region, so it measures itself, and the reference says plainly that it is not the
        // caller's to keep.
        const rectilis::Points left{{0, 0}, {100, 0}, {100, 100}, {0, 100}};
        const rectilis::Points right_square{{200, 0}, {300, 0}, {300, 100}, {200, 100}};
        const rectilis::Region apart =
            rectilis::Region::merge({left, right_square});
        const rectilis::Components pieces = apart.components();
        std::uint64_t filled = 0;
        for (const rectilis::Region &piece : pieces) {
            filled += piece.area();
        }
        if (pieces.size() != 2 || filled != apart.area()) {
            std::fprintf(stderr, "%zu pieces filling %llu, not two filling %llu\n", pieces.size(),
                         static_cast<unsigned long long>(filled),
                         static_cast<unsigned long long>(apart.area()));
            return 1;
        }
        // Connected as a closed set: a shared corner is one piece.
        const rectilis::Points above{{100, 100}, {200, 100}, {200, 200}, {100, 200}};
        if (rectilis::Region::merge({left, above}).components().size() != 1) {
            std::fprintf(stderr, "a shared corner is not one piece\n");
            return 1;
        }
        // Past the end throws rather than reading off the end.
        bool past_the_end = false;
        try {
            (void)pieces.at(2).area();
        } catch (const rectilis::Error &e) {
            past_the_end = std::string(e.what()).find("splits into 2") != std::string::npos &&
                           e.code() == "invalid_argument" && e.exit_code() == 1;
        }
        if (!past_the_end) {
            std::fprintf(stderr, "a third piece did not throw\n");
            return 1;
        }


        // Its rectangles, its difference and its clip: three things the octilinear class beside
        // it could already do from C++ and this one could not, though the C ABI carries all
        // three. `rect_count` without `rects` was the worst of it - a caller could learn that
        // the answer is held as seven rectangles and never see one of them.
        const std::vector<rectilis_rect> held = apart.rects();
        std::uint64_t covered = 0;
        for (const rectilis_rect &r : held) {
            covered += static_cast<std::uint64_t>(r.x2 - r.x1) *
                       static_cast<std::uint64_t>(r.y2 - r.y1);
        }
        // The boxes themselves, not only their total: the two squares here have the same area,
        // so a loop that read rectangle zero twice would add up to exactly the right number.
        std::vector<std::int64_t> left_edges;
        for (const rectilis_rect &r : held) {
            left_edges.push_back(r.x1);
        }
        std::sort(left_edges.begin(), left_edges.end());
        if (held.size() != apart.rect_count() || covered != apart.area() ||
            left_edges != std::vector<std::int64_t>{0, 200}) {
            std::fprintf(stderr,
                         "%zu rectangles covering %llu from x %lld and %lld, not two "
                         "covering %llu from 0 and 200\n",
                         held.size(), static_cast<unsigned long long>(covered),
                         static_cast<long long>(left_edges.empty() ? -1 : left_edges.front()),
                         static_cast<long long>(left_edges.size() < 2 ? -1 : left_edges[1]),
                         static_cast<unsigned long long>(apart.area()));
            return 1;
        }

        // A difference, not merely something smaller: what is left is the right-hand square,
        // down to its box.
        const rectilis::Region without_left = apart.without(rectilis::Region::merge({left}));
        const std::optional<rectilis_rect> remains = without_left.bbox();
        if (!remains.has_value() || remains->x1 != 200 || remains->x2 != 300 ||
            without_left.area() != 100 * 100) {
            std::fprintf(stderr, "taking the left square out left area %llu\n",
                         static_cast<unsigned long long>(without_left.area()));
            return 1;
        }

        // Selecting by relation, which answers with whole pieces where everything above answers
        // with an area. A strip laid over the left square and stopping exactly on the right
        // one's edge separates the three questions: `interacting` takes both, `overlapping`
        // takes only the one it shares area with, and `inside` takes neither, because the strip
        // covers no square entirely.
        const rectilis::Points strip{{50, 40}, {200, 40}, {200, 60}, {50, 60}};
        const rectilis::Region probe = rectilis::Region::merge({strip});
        const std::uint64_t one_square = 100 * 100;
        if (apart.interacting(probe).area() != 2 * one_square ||
            apart.overlapping(probe).area() != one_square ||
            apart.not_overlapping(probe).area() != one_square ||
            apart.inside(probe).area() != 0 ||
            apart.not_inside(probe).area() != 2 * one_square ||
            apart.not_interacting(probe).area() != 0) {
            std::fprintf(stderr,
                         "selecting against the strip gave interacting %llu, overlapping %llu, "
                         "inside %llu\n",
                         static_cast<unsigned long long>(apart.interacting(probe).area()),
                         static_cast<unsigned long long>(apart.overlapping(probe).area()),
                         static_cast<unsigned long long>(apart.inside(probe).area()));
            return 1;
        }

        // And the intersection beside them, so the difference is on the record here too: it is
        // the strip over the left square, not the square.
        if (apart.intersected(probe).area() != 50 * 20) {
            std::fprintf(stderr, "the intersection with the strip is %llu, not 1000\n",
                         static_cast<unsigned long long>(apart.intersected(probe).area()));
            return 1;
        }

        // A clip that cuts a rectangle rather than selecting whole ones, so a wrapper that
        // picked the pieces inside the box would answer the whole square here.
        const rectilis_rect half_the_left{0, 0, 50, 100};
        if (apart.clipped(half_the_left).area() != 50 * 100) {
            std::fprintf(stderr, "clipping to half the left square left area %llu\n",
                         static_cast<unsigned long long>(apart.clipped(half_the_left).area()));
            return 1;
        }
        std::printf("  rectilinear from C++: %zu rectangles, a difference and a clip\n",
                    held.size());

        // The octilinear engine, through the wrapper: a diamond the rectilinear one cannot take
        // at all, with an area of two hundred square units that only eighths can state exactly.
        const rectilis::Points diamond{{10, 0}, {0, 10}, {-10, 0}, {0, -10}};
        const rectilis::OctRegion turned =
            rectilis::OctRegion::boolean_oct({diamond}, {}, RECTILIS_BOOL_OP_OR);
        if (turned.area_eighths() != 200 * 8) {
            std::fprintf(stderr, "the diamond's area is %llu eighths\n",
                         static_cast<unsigned long long>(turned.area_eighths()));
            return 1;
        }
        const rectilis::Perimeter edge = turned.perimeter();
        if (edge.orthogonal != 0 || edge.diagonal != 80) {
            std::fprintf(stderr, "the diamond's perimeter is %llu + %llu * sqrt(2)\n",
                         static_cast<unsigned long long>(edge.orthogonal),
                         static_cast<unsigned long long>(edge.diagonal));
            return 1;
        }
        const std::optional<rectilis_rect> halves = turned.bbox_halves();
        if (!halves.has_value() || halves->x1 != -20 || halves->y1 != -20 || halves->x2 != 20 ||
            halves->y2 != 20) {
            std::fprintf(stderr, "the diamond's box is not twenty halves each way\n");
            return 1;
        }
        if (turned.rings().size() != 1 || turned.trapezoids().size() != 2) {
            std::fprintf(stderr, "the diamond is %zu rings and %zu trapezoids\n",
                         turned.rings().size(), turned.trapezoids().size());
            return 1;
        }
        // The diamond is two trapezoids and one piece; two diamonds at their tips are one piece
        // with two rings.
        const rectilis::Points beside{{30, 0}, {20, 10}, {10, 0}, {20, -10}};
        const rectilis::OctRegion at_the_tips =
            rectilis::OctRegion::boolean_oct({diamond, beside}, {}, RECTILIS_BOOL_OP_OR);
        if (turned.components().size() != 1 || at_the_tips.components().size() != 1 ||
            at_the_tips.rings().size() != 2) {
            std::fprintf(stderr, "a diamond is %zu pieces; at the tips %zu pieces, %zu rings\n",
                         turned.components().size(), at_the_tips.components().size(),
                         at_the_tips.rings().size());
            return 1;
        }
        const rectilis::Points away{{50, 0}, {40, 10}, {30, 0}, {40, -10}};
        const rectilis::OctRegion two_diamonds =
            rectilis::OctRegion::boolean_oct({diamond, away}, {}, RECTILIS_BOOL_OP_OR);
        const rectilis::OctComponents oct_pieces = two_diamonds.components();
        std::uint64_t eighths_filled = 0;
        for (const rectilis::OctRegion &piece : oct_pieces) {
            eighths_filled += piece.area_eighths();
        }
        if (oct_pieces.size() != 2 || eighths_filled != two_diamonds.area_eighths()) {
            std::fprintf(stderr, "%zu octilinear pieces filling %llu eighths\n",
                         oct_pieces.size(), static_cast<unsigned long long>(eighths_filled));
            return 1;
        }

        // Cut to the right half, in whole units: half the area, and still exact.
        const rectilis_rect right{0, -10, 10, 10};
        if (turned.clipped(right).area_eighths() != 100 * 8) {
            std::fprintf(stderr, "half a diamond is %llu eighths\n",
                         static_cast<unsigned long long>(turned.clipped(right).area_eighths()));
            return 1;
        }
        // An angle that is not a multiple of forty-five is still refused, by both engines.
        const rectilis::Points slanted{{0, 0}, {10, 3}, {0, 10}};
        bool at_an_angle = false;
        try {
            (void)rectilis::OctRegion::boolean_oct({slanted}, {}, RECTILIS_BOOL_OP_OR);
        } catch (const rectilis::Error &e) {
            at_an_angle = std::string(e.what()).find("forty-five") != std::string::npos &&
                          e.code() == "not_octilinear" && e.exit_code() == 2 && !e.limit();
        }
        if (!at_an_angle) {
            std::fprintf(stderr, "thirty degrees was accepted by the octilinear engine\n");
            return 1;
        }

        // An orthogonal transform of an octilinear region, which the C++ wrapper gained with the
        // C function behind it. Scaling by three multiplies the area by nine exactly; a quarter
        // turn of a diamond would prove nothing, the diamond being symmetric under it, and the
        // exactness over eight orientations of an asymmetric shape is held by the engine's own
        // tests.
        if (turned.transformed(0, false, 3).area_eighths() != turned.area_eighths() * 9) {
            std::fprintf(stderr, "scaling an octilinear region by three did not square it\n");
            return 1;
        }
        // The whole-unit grid, through the C++ wrapper. The diamond is already on whole units,
        // so both directions give the same parts, which is the common case.
        if (turned.rounded(true) != turned.rounded(false) || turned.rounded(true).empty()) {
            std::fprintf(stderr, "rounding a diamond did not agree with itself\n");
            return 1;
        }

        bool eighth_refused = false;
        try {
            (void)turned.transformed(45);
        } catch (const rectilis::Error &e) {
            eighth_refused = std::string(e.what()).find("right angle") != std::string::npos;
        }
        if (!eighth_refused) {
            std::fprintf(stderr, "an eighth of a turn was taken by the octilinear region\n");
            return 1;
        }

        // The same pair of files by that engine. Identical, so the area is nothing - in eighths,
        // which is the field it has instead of `area`.
        const rectilis::DiffOptions plain;
        const rectilis_oct_diff_summary in_eighths = index.diff_oct(top, moved, top, nullptr, plain);
        if (in_eighths.area_eighths != 0 || !in_eighths.complete) {
            std::fprintf(stderr, "a file differs from itself by the octilinear engine\n");
            return 1;
        }
        // A sliver rule applies to that engine too. The pair is identical, so there is nothing
        // for the rule to drop.
        rectilis::DiffOptions with_sliver;
        with_sliver.sliver = 3;
        const rectilis_oct_diff_summary slivered =
            index.diff_oct(top, moved, top, nullptr, with_sliver);
        if (slivered.area_eighths != 0 || !slivered.complete) {
            std::fprintf(stderr, "a sliver rule changed a file's difference from itself\n");
            return 1;
        }

        // An empty list of layers is refused, as on every surface, and no value is every layer.
        rectilis::DiffOptions no_layers;
        no_layers.layers.emplace();
        // The code it came back with is printed when it is the wrong one: on GCC for x86-64 this
        // was refused all along, as `internal`, and only the code said where to look.
        std::string no_layers_code = "no error";
        try {
            (void)index.diff_oct(top, moved, top, nullptr, no_layers);
        } catch (const rectilis::Error &e) {
            no_layers_code = e.code();
        }
        if (no_layers_code != "invalid_argument") {
            std::fprintf(stderr, "a comparison of an empty list of layers was not refused (%s)\n",
                         no_layers_code.c_str());
            return 1;
        }
        // `{}` and an empty vector are not the same thing: braces assigned to a `std::optional`
        // reset it to no value, which is every layer, while an empty vector is a list of none.
        rectilis::DiffOptions braces;
        braces.layers = {};
        if (braces.layers.has_value()) {
            std::fprintf(stderr, "layers = {} left a value in the optional\n");
            return 1;
        }
        const rectilis_oct_diff_summary every_layer =
            index.diff_oct(top, moved, top, nullptr, braces);
        if (every_layer.area_eighths != 0 || !every_layer.complete) {
            std::fprintf(stderr, "layers = {} did not compare every layer\n");
            return 1;
        }
        rectilis::DiffOptions empty_vector;
        empty_vector.layers = std::vector<std::pair<std::uint64_t, std::uint64_t>>{};
        bool empty_vector_refused = false;
        try {
            (void)index.diff(top, moved, top, nullptr, empty_vector);
        } catch (const rectilis::Error &e) {
            empty_vector_refused = e.code() == "invalid_argument";
        }
        if (!empty_vector_refused) {
            std::fprintf(stderr, "an empty vector of layers was not refused by diff\n");
            return 1;
        }

        // The rule on a region of its own: a diamond loses its tips, because they are thinner
        // than the rule, while the opening never leaves the region it opened.
        const rectilis::OctRegion tips = turned.opened(2);
        if (tips.area_eighths() >= turned.area_eighths() || tips.empty()) {
            std::fprintf(stderr, "opening a diamond by two gave %llu eighths of %llu\n",
                         static_cast<unsigned long long>(tips.area_eighths()),
                         static_cast<unsigned long long>(turned.area_eighths()));
            return 1;
        }
        if (!tips.without(turned).empty()) {
            std::fprintf(stderr, "an opening left the region it opened\n");
            return 1;
        }

        // A turn a region cannot hold throws.
        bool refused = false;
        try {
            (void)metal.transformed(45);
        } catch (const rectilis::Error &) {
            refused = true;
        }
        if (!refused) {
            std::fprintf(stderr, "a diamond was accepted\n");
            return 1;
        }

        // The checks, through the wrapper: a handle that closes itself, and a finding that comes
        // back whole in one call.
        {
            rectilis::Findings found =
                index.check(top, {rectilis::Rule::space(1, 0, 400)});
            rectilis_check_summary summary = found.summary();
            if (summary.findings != found.size()) {
                std::fprintf(stderr, "the summary and the handle disagree on how many\n");
                return 1;
            }
            if ((summary.clean != 0) != found.empty()) {
                std::fprintf(stderr, "clean and empty disagree\n");
                return 1;
            }
            std::printf("  %llu violations of one rule\n",
                        static_cast<unsigned long long>(found.size()));
            for (std::size_t i = 0; i < found.size(); ++i) {
                rectilis::Finding one = found.at(i);
                if (one.rule != "space 1/0:400" || one.area == 0 || !one.bbox ||
                    one.rings.empty()) {
                    std::fprintf(stderr, "a finding came back half built\n");
                    return 1;
                }
                for (const rectilis::Points &ring : one.rings) {
                    if (ring.size() < 3) {
                        std::fprintf(stderr, "a ring of %zu points is not a shape\n",
                                     ring.size());
                        return 1;
                    }
                }
            }

            // Moving a handle leaves the moved-from one safe to destroy, which is the whole of
            // what the move does.
            rectilis::Findings moved = std::move(found);
            if (moved.size() != summary.findings) {
                std::fprintf(stderr, "a moved handle lost its findings\n");
                return 1;
            }

            // A rule nothing can break throws rather than answering with nothing.
            bool refused = false;
            try {
                (void)index.check(top, {rectilis::Rule::space(1, 0, 1)});
            } catch (const rectilis::Error &e) {
                refused = std::string(e.what()).find("not touching") != std::string::npos;
            }
            if (!refused) {
                std::fprintf(stderr, "a one-unit rule was not refused\n");
                return 1;
            }

            // An area rule, whose reach is its own area: a shape reaching that far past a
            // region keeps the rule, so a box short of the cell answers like any other.
            rectilis::Findings areas = index.check(top, {rectilis::Rule::area(1, 0, 1000)});
            std::printf("  %llu shapes under 1,000 square units\n",
                        static_cast<unsigned long long>(areas.size()));
            rectilis_rect part;
            part.x1 = 0;
            part.y1 = 0;
            part.x2 = 100;
            part.y2 = 100;
            rectilis::Findings windowed =
                index.check(top, {rectilis::Rule::area(1, 0, 1000)}, &part);
            if (windowed.size() > areas.size()) {
                std::fprintf(stderr, "a box found more than the whole cell did\n");
                return 1;
            }
            std::printf("  %llu of them in the corner box\n",
                        static_cast<unsigned long long>(windowed.size()));

            // The same two runs compared, with no findings file between them. The corner box
            // stands in for a later run: it can drop places and introduce none.
            rectilis::Places places = areas.compare(windowed);
            std::size_t dropped = 0;
            std::size_t kept = 0;
            for (std::size_t i = 0; i < places.size(); ++i) {
                rectilis::Place said = places.at(i);
                if (said.change == RECTILIS_CHANGE_FIXED) {
                    ++dropped;
                } else if (said.change == RECTILIS_CHANGE_UNCHANGED) {
                    ++kept;
                } else if (said.change == RECTILIS_CHANGE_NEW) {
                    std::fprintf(stderr, "a run over part of the cell introduced a place\n");
                    return 1;
                }
                if (said.before.size() + said.after.size() == 0) {
                    std::fprintf(stderr, "a place neither run reported\n");
                    return 1;
                }
                if (said.rule != "area 1/0:1000") {
                    std::fprintf(stderr, "a place named the rule %s\n", said.rule.c_str());
                    return 1;
                }
                if (said.before != places.before(i) || said.after != places.after(i)) {
                    std::fprintf(stderr, "a place read whole differs from one read a side at a "
                                         "time\n");
                    return 1;
                }
            }
            if (kept != windowed.size()) {
                std::fprintf(stderr, "the corner box found %llu and kept %llu\n",
                             static_cast<unsigned long long>(windowed.size()),
                             static_cast<unsigned long long>(kept));
                return 1;
            }
            std::printf("  from C++: %llu places dropped, %llu kept, none introduced\n",
                        static_cast<unsigned long long>(dropped),
                        static_cast<unsigned long long>(kept));

            // And the holes rather than the shapes, which is a different question.
            rectilis::Findings holes =
                index.check(top, {rectilis::Rule::enclosed_area(1, 0, 1000)});
            std::printf("  %llu holes under 1,000 square units\n",
                        static_cast<unsigned long long>(holes.size()));

            // And a perimeter rule, whose reach is half its own number. `at` hands back the
            // boundary it was judged on beside the area, so a caller never adds the rings up.
            rectilis::Findings boundaries =
                index.check(top, {rectilis::Rule::perimeter(1, 0, 200)});
            std::printf("  %llu shapes with a boundary under 200\n",
                        static_cast<unsigned long long>(boundaries.size()));
            if (boundaries.size() > 0) {
                rectilis::Finding one = boundaries.at(0);
                if (one.perimeter == 0 || one.perimeter >= 200) {
                    std::fprintf(stderr, "a boundary of %llu is not under the rule\n",
                                 static_cast<unsigned long long>(one.perimeter));
                    return 1;
                }
                std::printf("  the first of them has a boundary of %llu\n",
                            static_cast<unsigned long long>(one.perimeter));
            }
        }

        // A failure throws rather than returning a code to ignore.
        bool threw = false;
        try {
            (void)index.cell("NO_SUCH_CELL");
        } catch (const rectilis::Error &e) {
            threw = true;
            if (std::string(e.what()).find("NO_SUCH_CELL") == std::string::npos) {
                std::fprintf(stderr, "the error did not name the cell: %s\n", e.what());
                return 1;
            }
        }
        if (!threw) {
            std::fprintf(stderr, "an unknown cell did not throw\n");
            return 1;
        }

        // What the file holds and what it calls it, which the wrapper gives as values.
        auto layers = index.layers();
        if (layers.empty()) {
            std::fprintf(stderr, "a file with geometry listed no layers\n");
            return 1;
        }
        std::printf("  %zu layers, the first %llu/%llu\n", layers.size(),
                    (unsigned long long)layers.front().first,
                    (unsigned long long)layers.front().second);
        // `std::nullopt` and not an empty string: the file naming nothing is an answer.
        auto called = index.layer_name(layers.front().first, layers.front().second);
        std::printf("  it calls that layer %s\n", called ? called->c_str() : "nothing");
        for (const auto &named : index.layer_names()) {
            if (named.text) {
                continue; // a textlayer range, which is a different question from geometry
            }
            std::printf("  %s covers %llu/%llu to %llu/%llu\n", named.name.c_str(),
                        (unsigned long long)named.layer_lo,
                        (unsigned long long)named.datatype_lo,
                        (unsigned long long)named.layer_hi,
                        (unsigned long long)named.datatype_hi);
        }
        std::printf("  %zu labels\n", index.labels(top).size());

        // A recipe: the layout with every cell renamed, written beside it, opened again with as
        // many cells; and one that cannot be run throws with its code.
        {
            const std::string out = std::string(argv[1]) + ".renamed.oas";
            const std::string recipe =
                std::string("{\"inputs\": [{\"path\": \"") + argv[1] +
                "\"}], \"ops\": [{\"op\": \"rename_cells\", \"prefix\": \"P_\"}], "
                "\"output\": {\"path\": \"" + out + "\"}}";
            const std::string report = rectilis::apply(recipe);
            const rectilis::Index renamed = rectilis::Index::open(out);
            if (renamed.info().cell_count != info.cell_count ||
                renamed.name_of(renamed.top_cell()) != "P_" + index.name_of(top)) {
                std::fprintf(stderr, "the recipe did not rename every cell: %s\n",
                             report.c_str());
                return 1;
            }
            bool refused = false;
            try {
                (void)rectilis::apply("{\"inputs\": [], \"output\": {\"path\": \"x.oas\"}}");
            } catch (const rectilis::Error &e) {
                refused = e.code() == "invalid_argument";
            }
            if (!refused) {
                std::fprintf(stderr, "a recipe with no input was not refused\n");
                return 1;
            }
            std::printf("  a recipe renamed %u cells\n", renamed.info().cell_count);
        }

        // A file with several top cells: `top_cell` throws, and `top_cells` is what the caller
        // goes to next. A C++ caller had no such call at all until the ABI grew one.
        const rectilis::Index several = rectilis::Index::open(argv[2]);
        bool no_single = false;
        try {
            (void)several.top_cell();
        } catch (const rectilis::Error &e) {
            no_single = std::string(e.what()).find("rectilis_top_cells") != std::string::npos;
        }
        if (!no_single) {
            std::fprintf(stderr, "a file with several top cells named one from C++\n");
            return 1;
        }
        const std::vector<std::uint32_t> tops = several.top_cells();
        if (tops.size() != 3) {
            std::fprintf(stderr, "%zu top cells from C++, not three\n", tops.size());
            return 1;
        }
        // One of the three is a cell nothing places and nothing is in: a top cell with no box,
        // which `bbox` says by giving nothing rather than by throwing.
        std::size_t with_a_box = 0;
        for (const std::uint32_t cell : tops) {
            if (several.bbox(cell).has_value()) {
                with_a_box++;
            }
        }
        if (with_a_box != 2) {
            std::fprintf(stderr, "%zu top cells with a box from C++, not two\n", with_a_box);
            return 1;
        }
        std::printf("  several top cells from C++: %zu, two with a box\n", tops.size());

        // A limit, with what the engine does not know left empty rather than given as 0.
        const std::uint64_t budget = 64u << 20;
        bool limited = false;
        try {
            (void)rectilis::Index::open(argv[3], {}, budget);
        } catch (const rectilis::Error &e) {
            const auto &hit = e.limit();
            limited = e.code() == "tables_over_budget" && hit && hit->name == "table_bytes" &&
                      hit->need && *hit->need > hit->limit &&
                      hit->suggested && *hit->suggested > budget;
        }
        if (!limited) {
            std::fprintf(stderr, "a budget too small was not refused with its numbers from C++\n");
            return 1;
        }
        std::printf("  over the budget from C++, with the budget to pass\n");

        // How much the file holds, from the index rather than by reading it. The top cell of
        // this fixture stores no geometry of its own - it places one cell eight times - so the
        // two numbers are nothing and eight, which is the confusion worth being unable to make.
        const std::vector<std::uint32_t> every = index.cells();
        if (every.size() != 2) {
            std::fprintf(stderr, "%zu cells from C++, not two\n", every.size());
            return 1;
        }
        if (!index.layer_counts(top).empty()) {
            std::fprintf(stderr, "the top cell stores geometry of its own\n");
            return 1;
        }
        std::uint64_t stored = 0;
        for (const std::uint32_t cell : every) {
            for (const rectilis::LayerCount &one : index.layer_counts(cell)) {
                stored += one.records;
            }
        }
        std::uint64_t whole = 0;
        for (const rectilis::LayerTotal &one : index.layer_totals(top)) {
            whole += one.expanded;
        }
        if (stored != 2 || whole != 16) {
            std::fprintf(stderr, "%llu stored and %llu in the hierarchy, not 2 and 16\n",
                         static_cast<unsigned long long>(stored),
                         static_cast<unsigned long long>(whole));
            return 1;
        }
        std::printf("  from C++: %llu records stored, %llu shapes in the hierarchy\n",
                    static_cast<unsigned long long>(stored),
                    static_cast<unsigned long long>(whole));

        // The same question about one cell that `info()` answers about the file.
        std::uint64_t placements = 0;
        for (const std::uint32_t cell : every) {
            placements += index.info(cell).instance_count;
        }
        const rectilis_cell_figures head = index.info(top);
        if (placements != 8 || head.depth_below != 1 || head.ghost) {
            std::fprintf(stderr, "%llu placements and depth %u from C++\n",
                         static_cast<unsigned long long>(placements), head.depth_below);
            return 1;
        }
        std::printf("  from C++: %llu placements, the top %u deep\n",
                    static_cast<unsigned long long>(placements), head.depth_below);

        // A throwing callback comes back out as an exception, not as an abort.
        bool came_back = false;
        try {
            index.polygons(top, nullptr,
                           [](std::uint64_t, std::uint64_t, const std::int64_t *, std::size_t)
                               -> bool { throw std::runtime_error("from inside the callback"); });
        } catch (const std::runtime_error &e) {
            came_back = std::string(e.what()) == "from inside the callback";
        }
        if (!came_back) {
            std::fprintf(stderr, "a throwing callback did not come back out\n");
            return 1;
        }

        // The width at a point of the L on layer 1, the same answer C gives.
        const std::vector<std::pair<std::uint64_t, std::uint64_t>> layer_one{{1, 0}};
        const rectilis::Measured measured = index.measure_at(20, 4, top, layer_one);
        if (measured.pairs.size() != 1 || !measured.unmeasured.empty() ||
            measured.pairs[0].kind != RECTILIS_PAIR_KIND_WIDTH || measured.pairs[0].distance != 10 ||
            measured.pairs[0].second.x1 != 10) {
            std::fprintf(stderr, "the L is not 10 wide at (20, 4)\n");
            return 1;
        }

        // A place found by name becomes a view, a list round-trips, and the wrong kind throws
        // with its code.
        const rectilis::Located located = index.locate("CELL");
        if (located.places.size() != 8 || located.truncated ||
            located.places[0].kind != RECTILIS_FOUND_KIND_CELL || located.places[0].name != "CELL") {
            std::fprintf(stderr, "go-to did not find the eight placements of CELL\n");
            return 1;
        }
        const rectilis::View placed = index.view(located.places[0].window, top);
        const rectilis_rect framed = index.view(located.places[0].place, top, true).window();
        if (placed.cell() != std::optional<std::string>("TOP") ||
            framed.x1 != located.places[0].window.x1 || framed.y2 != located.places[0].window.y2) {
            std::fprintf(stderr, "a placement's view is not framed as go-to framed it\n");
            return 1;
        }
        rectilis::ViewList list;
        list.append("placed", placed, std::string("from C++"));
        list.append("again", rectilis::View::from_json(placed.to_json()));
        const rectilis::ViewList back = rectilis::ViewList::from_json(list.to_json());
        if (back.size() != 2 || back.name(0) != "placed" || back.note(0) != "from C++" ||
            back.note(1).has_value() || back.at(1).to_json() != placed.to_json() ||
            back.to_json() != list.to_json()) {
            std::fprintf(stderr, "a list did not round-trip\n");
            return 1;
        }
        std::string refusal;
        try {
            (void)rectilis::View::from_json(list.to_json());
        } catch (const rectilis::Error &e) {
            refusal = e.code();
        }
        if (refusal != "invalid_input") {
            std::fprintf(stderr, "a list read as a view was not refused as invalid_input\n");
            return 1;
        }
        // A string with a NUL in it throws rather than reach C cut short at the NUL.
        const std::string cut("a\0b", 3);
        const std::vector<std::pair<const char *, std::function<void()>>> cuts = {
            {"a name", [&] { list.append(cut, placed); }},
            {"a note", [&] { list.append("n", placed, cut); }},
            {"a document", [&] { (void)rectilis::View::from_json(placed.to_json() + cut); }},
            {"a place", [&] { (void)index.locate(std::string("CELL\0X", 6)); }},
            {"a cell name", [&] { (void)index.cell(std::string("TOP\0X", 5)); }},
        };
        for (const auto &[what, call] : cuts) {
            std::string code;
            try {
                call();
            } catch (const rectilis::Error &e) {
                code = e.code();
            }
            if (code != "invalid_argument") {
                std::fprintf(stderr, "%s holding a NUL was not refused\n", what);
                return 1;
            }
        }
        if (list.size() != 2) {
            std::fprintf(stderr, "a refused name was added all the same\n");
            return 1;
        }
        std::printf("  from C++: a view of each of %zu placements\n", located.places.size());
    } catch (const rectilis::Error &e) {
        std::fprintf(stderr, "unexpected: %s\n", e.what());
        return 1;
    }

    std::printf("c++ smoke: ok\n");
    return 0;
}
