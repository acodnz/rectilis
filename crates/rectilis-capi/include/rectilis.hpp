/* SPDX-License-Identifier: MIT OR Apache-2.0 */
/** @file
 * A header-only C++ wrapper over the C ABI in `rectilis.h`.
 *
 * Written by hand, unlike `rectilis.h`, because what it adds is the things C has no way to say:
 * a handle that closes itself, a failure that cannot be ignored, and a callback that can be a
 * lambda. The documentation of what each call *means* stays in `rectilis.h`, generated from the
 * Rust source, so there is one place for it.
 *
 * Every call that can fail throws `rectilis::Error`. Nothing returns an error code, because a C++
 * caller that ignores one gets a half-built answer, which is the failure the C boundary is
 * careful to avoid and would be a shame to reintroduce here.
 *
 * A callback may throw. The exception is caught before it can unwind into C - which would abort
 * the process - held, and rethrown once the call returns.
 */
#ifndef RECTILIS_HPP
#define RECTILIS_HPP

#include "rectilis.h"

#include <cmath>
#include <cstdint>
#include <exception>
#include <optional>
#include <stdexcept>
#include <string>
#include <utility>
#include <vector>

namespace rectilis {

/** The limit a failure hit: which one, its value, and what the work needed where that is known. */
struct Limit {
    /** Which limit, by a stable name. */
    std::string name;
    /** The value the limit had. */
    std::uint64_t limit = 0;
    /** What the work needed, when the engine knows. */
    std::optional<std::uint64_t> need;
    /** Set when the work stopped at the limit, so `need` is a floor. */
    bool need_at_least = false;
    /** The memory budget to pass instead, when raising one is the remedy. */
    std::optional<std::uint64_t> suggested;
};

/**
 * A failure reported by the engine. `what()` is the message, for a person; `code()` is the stable
 * machine code to compare, one of those in `docs/errors.md`. A failure this wrapper finds itself
 * is an argument out of range, so that is the code it has when none is given.
 */
class Error : public std::runtime_error {
  public:
    explicit Error(const std::string &message, std::string code = "invalid_argument",
                   int exit_code = 1, std::optional<Limit> limit = std::nullopt)
        : std::runtime_error(message), code_(std::move(code)), exit_code_(exit_code),
          limit_(std::move(limit)) {}

    /** The machine code, such as `unknown_cell`. */
    const std::string &code() const noexcept { return code_; }
    /** The exit code the command line gives the same failure. */
    int exit_code() const noexcept { return exit_code_; }
    /** The limit that was hit, when the failure is one. */
    const std::optional<Limit> &limit() const noexcept { return limit_; }

  private:
    std::string code_;
    int exit_code_;
    std::optional<Limit> limit_;
};

namespace detail {

/** Throws `Error` with the message, code and limit of `err`, releasing it. */
[[noreturn]] inline void raise(rectilis_error *err) {
    if (err == nullptr) {
        throw Error("rectilis failed", "internal", 101);
    }
    std::string message = rectilis_error_message(err);
    std::string code = rectilis_error_code(err);
    int exit_code = rectilis_error_exit_code(err);
    std::optional<Limit> limit;
    rectilis_limit hit;
    if (rectilis_error_limit(err, &hit)) {
        limit = Limit{hit.name, hit.limit,
                      hit.has_need ? std::optional<std::uint64_t>(hit.need) : std::nullopt,
                      hit.need_at_least,
                      hit.has_suggested ? std::optional<std::uint64_t>(hit.suggested)
                                        : std::nullopt};
    }
    rectilis_error_free(err);
    throw Error(message, std::move(code), exit_code, std::move(limit));
}

/**
 * Throws the error of a call that failed.
 *
 * `err` is taken by reference, not by value, because the usual caller is
 * `check(rectilis_call(..., &err), err)` and C++ leaves the order of a call's arguments
 * unspecified: taken by value, `err` may be copied before `rectilis_call` has written it. GCC on
 * x86-64 does just that, so every failure there came out as `internal` "rectilis failed" instead
 * of its own code and message, while Clang, and GCC on AArch64, happen to read it afterwards. By
 * reference it is read here, after every argument, the call included, has been evaluated. `take`
 * and `take_optional` are called the same way and take it the same way. `smoke.cpp` holds all
 * three signatures to this, because only one compiler shows the difference.
 */
inline void check(bool ok, rectilis_error *const &err) {
    if (!ok) {
        raise(err);
    }
}

/**
 * `text` as C reads it. A NUL inside it is refused rather than passed, since C would read only
 * what comes before it: a name cut short, or another file than the one named.
 */
inline const char *c_string(const std::string &text, const char *what) {
    if (text.find('\0') != std::string::npos) {
        throw Error(std::string(what) + " holds a NUL, where a C string ends");
    }
    return text.c_str();
}

/** What a templated callback needs carried across the C boundary. */
template <class F> struct Trampoline {
    F &each;
    std::exception_ptr failed;
};

template <class F> bool layer_key_thunk(void *user, uint64_t layer, uint64_t datatype) {
    auto *state = static_cast<Trampoline<F> *>(user);
    try {
        return state->each(layer, datatype);
    } catch (...) {
        state->failed = std::current_exception();
        return false;
    }
}

template <class F> bool cell_thunk(void *user, uint32_t cell) {
    auto *state = static_cast<Trampoline<F> *>(user);
    try {
        return state->each(cell);
    } catch (...) {
        state->failed = std::current_exception();
        return false;
    }
}

template <class F>
bool layer_count_thunk(void *user, uint64_t layer, uint64_t datatype, bool text, uint64_t records,
                       uint64_t expanded) {
    auto *state = static_cast<Trampoline<F> *>(user);
    try {
        return state->each(layer, datatype, text, records, expanded);
    } catch (...) {
        state->failed = std::current_exception();
        return false;
    }
}

template <class F>
bool layer_total_thunk(void *user, uint64_t layer, uint64_t datatype, bool text,
                       uint64_t expanded) {
    auto *state = static_cast<Trampoline<F> *>(user);
    try {
        return state->each(layer, datatype, text, expanded);
    } catch (...) {
        state->failed = std::current_exception();
        return false;
    }
}

template <class F>
bool cell_row_thunk(void *user, uint32_t cell, const char *name, double area, uint64_t placements,
                    uint64_t shapes) {
    auto *state = static_cast<Trampoline<F> *>(user);
    try {
        return state->each(cell, name, area, placements, shapes);
    } catch (...) {
        state->failed = std::current_exception();
        return false;
    }
}

template <class F>
bool layer_name_thunk(void *user, const char *name, uint64_t layer_lo, uint64_t layer_hi,
                      uint64_t datatype_lo, uint64_t datatype_hi, bool text) {
    auto *state = static_cast<Trampoline<F> *>(user);
    try {
        return state->each(name, layer_lo, layer_hi, datatype_lo, datatype_hi, text);
    } catch (...) {
        state->failed = std::current_exception();
        return false;
    }
}

template <class F>
bool property_thunk(void *user, int64_t element, const char *name,
                    const rectilis_property_value *values, size_t count) {
    auto *state = static_cast<Trampoline<F> *>(user);
    try {
        return state->each(element, name, values, count);
    } catch (...) {
        state->failed = std::current_exception();
        return false;
    }
}

template <class F>
bool label_thunk(void *user, uint64_t layer, uint64_t datatype, const char *text, int64_t x,
                 int64_t y) {
    auto *state = static_cast<Trampoline<F> *>(user);
    try {
        return state->each(layer, datatype, text, x, y);
    } catch (...) {
        state->failed = std::current_exception();
        return false;
    }
}

template <class F>
bool polygon_thunk(void *user, uint64_t layer, uint64_t datatype, const int64_t *xy,
                   size_t points) {
    auto *state = static_cast<Trampoline<F> *>(user);
    try {
        return state->each(layer, datatype, xy, points);
    } catch (...) {
        // Not allowed out of here: a C++ exception unwinding into C aborts. Held and rethrown by
        // the caller once the C call has returned.
        state->failed = std::current_exception();
        return false;
    }
}

template <class F>
bool layer_thunk(void *user, uint64_t layer, uint64_t datatype, uint64_t area, rectilis_rect at) {
    auto *state = static_cast<Trampoline<F> *>(user);
    try {
        return state->each(layer, datatype, area, at);
    } catch (...) {
        state->failed = std::current_exception();
        return false;
    }
}

} // namespace detail

/** How two files are compared; the defaults are what the C struct's zeroes mean. */
struct DiffOptions {
    uint64_t region_side = 0;
    uint64_t sliver = 0;
    bool compare_identical = false;
    bool compare_shared = false;
    /**
     * Layers to compare, as `(layer, datatype)`, or no value for every layer either file holds.
     *
     * The layers left out are never read, so comparing the metals costs the metals. An empty
     * list is refused, as on every surface: it would compare nothing and report clean.
     */
    std::optional<std::vector<std::pair<std::uint64_t, std::uint64_t>>> layers;

    rectilis_diff_options raw() const {
        rectilis_diff_options out{};
        out.region_side = region_side;
        out.sliver = sliver;
        out.no_skip_identical = compare_identical ? 1 : 0;
        out.no_skip_shared = compare_shared ? 1 : 0;
        // Flattened into a buffer this object owns, because the ABI takes a pointer and the pairs
        // have to still be there while the comparison walks them. No value asks for every layer
        // by the null the ABI reads that way. An empty list passes a pointer that is not null
        // with no pairs, so the library refuses it as it does from C.
        if (layers) {
            static const std::uint64_t no_pairs = 0;
            flat_.clear();
            flat_.reserve(layers->size() * 2);
            for (const auto &key : *layers) {
                flat_.push_back(key.first);
                flat_.push_back(key.second);
            }
            out.layers = flat_.empty() ? &no_pairs : flat_.data();
            out.layer_count = layers->size();
        }
        return out;
    }

  private:
    mutable std::vector<std::uint64_t> flat_;
};

/** A point in database units. */
using Point = std::pair<std::int64_t, std::int64_t>;

/** A polygon as a list of points. */
using Points = std::vector<Point>;

namespace detail {

/** A caller's polygons in the flat form the ABI takes. */
struct Flat {
    std::vector<std::int64_t> xy;
    std::vector<std::size_t> ring_points;

    explicit Flat(const std::vector<Points> &polygons) {
        for (const Points &ring : polygons) {
            ring_points.push_back(ring.size());
            for (const Point &p : ring) {
                xy.push_back(p.first);
                xy.push_back(p.second);
            }
        }
    }
};

template <class F> bool ring_thunk(void *user, const std::int64_t *xy, std::size_t points) {
    auto *state = static_cast<Trampoline<F> *>(user);
    try {
        return state->each(xy, points);
    } catch (...) {
        state->failed = std::current_exception();
        return false;
    }
}

} // namespace detail

class Components;
class OctComponents;
class Places;

/**
 * An area of the plane: what a merge or a boolean operation comes to.
 *
 * Its area and perimeter are exact however it was arrived at. Closes itself; moveable, not
 * copyable. What each operation means is in `rectilis.h`.
 */
class Region {
  public:
    /** The union of some polygons: one layer merged into the area it covers. */
    static Region merge(const std::vector<Points> &polygons) {
        detail::Flat flat(polygons);
        rectilis_error *err = nullptr;
        rectilis_region *handle = rectilis_merge(flat.xy.data(), flat.ring_points.data(),
                                            flat.ring_points.size(), &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

    /** `a op b`, each operand the union of its polygons. */
    static Region boolean(const std::vector<Points> &a, const std::vector<Points> &b,
                          rectilis_bool_op op) {
        detail::Flat first(a);
        detail::Flat second(b);
        rectilis_error *err = nullptr;
        rectilis_region *handle = rectilis_boolean(
            first.xy.data(), first.ring_points.data(), first.ring_points.size(), second.xy.data(),
            second.ring_points.data(), second.ring_points.size(), op, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

    Region(const Region &) = delete;
    Region &operator=(const Region &) = delete;

    Region(Region &&other) noexcept : handle_(other.handle_), owned_(other.owned_) {
        other.handle_ = nullptr;
        other.owned_ = true;
    }

    Region &operator=(Region &&other) noexcept {
        if (this != &other) {
            if (owned_) {
                rectilis_region_free(handle_);
            }
            handle_ = other.handle_;
            owned_ = other.owned_;
            other.handle_ = nullptr;
            other.owned_ = true;
        }
        return *this;
    }

    ~Region() {
        if (owned_) {
            rectilis_region_free(handle_);
        }
    }

    /**
     * Its connected pieces. The `Components` owns them, so a piece is read through a reference
     * and lives as long as that object: `const Region &piece = region.components().at(0)` is a
     * dangling reference and `auto piece = ...` does not compile.
     */
    Components components() const;

    std::uint64_t area() const {
        std::uint64_t out = 0;
        rectilis_error *err = nullptr;
        detail::check(rectilis_region_area(handle_, &out, &err), err);
        return out;
    }

    std::uint64_t perimeter() const {
        std::uint64_t out = 0;
        rectilis_error *err = nullptr;
        detail::check(rectilis_region_perimeter(handle_, &out, &err), err);
        return out;
    }

    bool empty() const { return rectilis_region_is_empty(handle_); }

    std::size_t rect_count() const { return rectilis_region_rect_count(handle_); }

    /**
     * The disjoint rectangles it is held as, in column-major order. They tile the area, so
     * their areas add up to `area` - which is also why their number is not a count of the
     * separate places the region covers: `components` answers that.
     */
    std::vector<rectilis_rect> rects() const {
        const std::size_t count = rect_count();
        std::vector<rectilis_rect> out;
        out.reserve(count);
        for (std::size_t i = 0; i < count; ++i) {
            rectilis_rect one{};
            rectilis_error *err = nullptr;
            detail::check(rectilis_region_rect(handle_, i, &one, &err), err);
            out.push_back(one);
        }
        return out;
    }

    /** The box it all fits in, or nothing when it is empty. */
    std::optional<rectilis_rect> bbox() const {
        rectilis_rect out{};
        rectilis_error *err = nullptr;
        if (rectilis_region_bbox(handle_, &out, &err)) {
            return out;
        }
        if (err != nullptr) {
            detail::raise(err);
        }
        return std::nullopt;
    }

    /** Its outline as closed rings, anticlockwise outside and clockwise for a hole. */
    std::vector<Points> rings() const {
        std::vector<Points> out;
        auto gather = [&out](const std::int64_t *xy, std::size_t points) {
            Points ring;
            ring.reserve(points);
            for (std::size_t i = 0; i < points; ++i) {
                ring.emplace_back(xy[i * 2], xy[i * 2 + 1]);
            }
            out.push_back(std::move(ring));
            return true;
        };
        detail::Trampoline<decltype(gather)> state{gather, nullptr};
        rectilis_error *err = nullptr;
        bool ok = rectilis_region_rings(handle_, &detail::ring_thunk<decltype(gather)>, &state,
                                      &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
        return out;
    }

    Region grown(std::uint64_t by) const { return from(rectilis_region_grown, by); }
    Region shrunk(std::uint64_t by) const { return from(rectilis_region_shrunk, by); }
    Region opened(std::uint64_t by) const { return from(rectilis_region_opened, by); }

    /** What is at least `width` across in both directions. */
    Region at_least_wide(std::uint64_t width) const {
        return from(rectilis_region_at_least_wide, width);
    }

    /** Where it is narrower than `width`: the width rule. */
    Region narrower_than(std::uint64_t width) const {
        return from(rectilis_region_narrower_than, width);
    }

    /** Where the gaps inside `within` are narrower than `space`: the spacing rule. */
    Region gaps_narrower_than(std::uint64_t space, const rectilis_rect &within) const {
        rectilis_error *err = nullptr;
        rectilis_region *handle =
            rectilis_region_gaps_narrower_than(handle_, space, &within, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

    /** Where this is not covered by `other` with `by` to spare: the enclosure rule. */
    Region not_enclosed_by(const Region &other, std::uint64_t by) const {
        rectilis_error *err = nullptr;
        rectilis_region *handle =
            rectilis_region_not_enclosed_by(handle_, other.handle_, by, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

    Region translated(std::int64_t dx, std::int64_t dy) const {
        rectilis_error *err = nullptr;
        rectilis_region *handle = rectilis_region_translated(handle_, dx, dy, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

    /** Turned by a multiple of 90 degrees, mirrored, and scaled by a whole number. */
    Region transformed(std::int32_t turn_degrees, bool mirror_x = false,
                       std::uint64_t magnification = 1) const {
        rectilis_error *err = nullptr;
        rectilis_region *handle =
            rectilis_region_transformed(handle_, turn_degrees, mirror_x, magnification, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

    /** This region with `other` taken out of it. */
    Region without(const Region &other) const {
        rectilis_error *err = nullptr;
        rectilis_region *handle = rectilis_region_without(handle_, other.handle_, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

    /** The parts of this region that `other` also covers. */
    Region intersected(const Region &other) const {
        rectilis_error *err = nullptr;
        rectilis_region *handle = rectilis_region_intersected(handle_, other.handle_, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

    /** The pieces of this region that touch or overlap `other`, each returned whole.
     *
     * This is how a derived layer is made: the contacts that land on a pad, the tracks
     * that leave their well. An intersection answers with the overlap; this answers with
     * the piece. Touching counts, including at a single corner. */
    Region interacting(const Region &other) const {
        rectilis_error *err = nullptr;
        rectilis_region *handle = rectilis_region_interacting(handle_, other.handle_, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

    /** The pieces of this region that do not touch or overlap `other`. */
    Region not_interacting(const Region &other) const {
        rectilis_error *err = nullptr;
        rectilis_region *handle = rectilis_region_not_interacting(handle_, other.handle_, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

    /** The pieces of this region that share area with `other`, each returned whole. A piece
     * that only meets it along an edge or at a corner is not one. */
    Region overlapping(const Region &other) const {
        rectilis_error *err = nullptr;
        rectilis_region *handle = rectilis_region_overlapping(handle_, other.handle_, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

    /** The pieces of this region that share no area with `other`. */
    Region not_overlapping(const Region &other) const {
        rectilis_error *err = nullptr;
        rectilis_region *handle = rectilis_region_not_overlapping(handle_, other.handle_, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

    /** The pieces of this region that lie entirely within `other`, each returned whole. A
     * piece covered everywhere but one square unit is not one. */
    Region inside(const Region &other) const {
        rectilis_error *err = nullptr;
        rectilis_region *handle = rectilis_region_inside(handle_, other.handle_, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

    /** The pieces of this region that `other` does not cover entirely. */
    Region not_inside(const Region &other) const {
        rectilis_error *err = nullptr;
        rectilis_region *handle = rectilis_region_not_inside(handle_, other.handle_, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

    /** The part inside `to`, which cuts a rectangle where the box crosses one. */
    Region clipped(const rectilis_rect &to) const {
        rectilis_error *err = nullptr;
        rectilis_region *handle = rectilis_region_clipped(handle_, &to, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

  private:
    friend class Index;
    friend class Components;
    explicit Region(rectilis_region *handle) : handle_(handle) {}

    /**
     * A piece held by a `Components`, which frees it: this one must not. The cast is sound
     * because every call a `Region` makes takes the handle as `const`.
     */
    static Region piece_of(const rectilis_region *piece) {
        Region borrowed(const_cast<rectilis_region *>(piece));
        borrowed.owned_ = false;
        return borrowed;
    }

    Region from(rectilis_region *(*op)(const rectilis_region *, std::uint64_t, rectilis_error **),
                std::uint64_t by) const {
        rectilis_error *err = nullptr;
        rectilis_region *handle = op(handle_, by, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

    rectilis_region *handle_ = nullptr;
    bool owned_ = true;
};

/**
 * Every connected piece of a `Region`. Closes itself; moveable, not copyable.
 *
 * Held rather than walked, because the search settles every piece at once. The pieces are read
 * through `at`, which hands back a reference: they belong to this object and are freed with it.
 */
class Components {
  public:
    Components(const Components &) = delete;
    Components &operator=(const Components &) = delete;

    Components(Components &&other) noexcept
        : handle_(other.handle_), pieces_(std::move(other.pieces_)) {
        other.handle_ = nullptr;
    }

    Components &operator=(Components &&other) noexcept {
        if (this != &other) {
            rectilis_components_free(handle_);
            handle_ = other.handle_;
            pieces_ = std::move(other.pieces_);
            other.handle_ = nullptr;
        }
        return *this;
    }

    ~Components() { rectilis_components_free(handle_); }

    std::size_t size() const { return pieces_.size(); }
    bool empty() const { return pieces_.empty(); }

    /** Piece `i`, borrowed. Throws `Error` past the end rather than reading off the end. */
    const Region &at(std::size_t i) const {
        if (i >= pieces_.size()) {
            throw Error("there is no piece " + std::to_string(i) + ": the region splits into " +
                        std::to_string(pieces_.size()));
        }
        return pieces_[i];
    }

    std::vector<Region>::const_iterator begin() const { return pieces_.begin(); }
    std::vector<Region>::const_iterator end() const { return pieces_.end(); }

  private:
    friend class Region;
    explicit Components(rectilis_components *handle) : handle_(handle) {
        const std::size_t count = rectilis_components_count(handle);
        pieces_.reserve(count);
        for (std::size_t i = 0; i < count; i++) {
            rectilis_error *err = nullptr;
            const rectilis_region *piece = rectilis_components_at(handle, i, &err);
            if (piece == nullptr) {
                rectilis_components_free(handle);
                handle_ = nullptr;
                detail::raise(err);
            }
            pieces_.push_back(Region::piece_of(piece));
        }
    }

    rectilis_components *handle_ = nullptr;
    std::vector<Region> pieces_;
};

inline Components Region::components() const {
    rectilis_error *err = nullptr;
    rectilis_components *handle = rectilis_region_components(handle_, &err);
    if (handle == nullptr) {
        detail::raise(err);
    }
    return Components(handle);
}

/**
 * One geometric rule to check a cell against. Each maker fills the fields the rule reads and
 * leaves the rest zero, so a caller cannot half-fill one.
 */
struct Rule {
    /** How far apart two separate shapes on a layer must be. */
    static rectilis_rule space(std::uint64_t layer, std::uint64_t datatype, std::uint64_t units) {
        return rectilis_rule{RECTILIS_RULE_KIND_SPACE, layer, datatype, 0, 0, units};
    }

    /** How wide a shape on a layer must be everywhere. */
    static rectilis_rule width(std::uint64_t layer, std::uint64_t datatype, std::uint64_t units) {
        return rectilis_rule{RECTILIS_RULE_KIND_WIDTH, layer, datatype, 0, 0, units};
    }

    /** How far inside the second layer a shape on the first must sit. */
    static rectilis_rule enclosure(std::uint64_t layer, std::uint64_t datatype,
                                 std::uint64_t by_layer, std::uint64_t by_datatype,
                                 std::uint64_t units) {
        return rectilis_rule{RECTILIS_RULE_KIND_ENCLOSURE, layer, datatype, by_layer, by_datatype,
                           units};
    }

    /**
     * How much area a merged shape on a layer must hold, in **square** database units.
     *
     * The number is also the rule's reach, the halo each region is read with: a connected shape
     * spanning `n` units holds at least `n` square units, so one reaching that far past a region
     * keeps the rule. A `region_side` of zero therefore chooses at least twice that.
     */
    static rectilis_rule area(std::uint64_t layer, std::uint64_t datatype, std::uint64_t units) {
        return rectilis_rule{RECTILIS_RULE_KIND_AREA, layer, datatype, 0, 0, units};
    }

    /**
     * How much area a hole in a layer must hold, in **square** database units.
     *
     * A hole is a void the merged layer encloses: an island inside one is layer rather than void,
     * and a notch open to the outside is not a hole. Its reach is its own area, as `area`'s is.
     */
    static rectilis_rule enclosed_area(std::uint64_t layer, std::uint64_t datatype,
                                     std::uint64_t units) {
        return rectilis_rule{RECTILIS_RULE_KIND_ENCLOSED_AREA, layer, datatype, 0, 0, units};
    }

    /**
     * How long the boundary of a merged shape on a layer must be, in database units.
     *
     * Holes counted: a hole's ring is boundary as much as the outline is. Not the area rule in
     * other units - a boundary goes by a shape's extent where an area goes by extent times width,
     * so this clears a long thin sliver and reports a short stub however wide. Its reach is
     * **half** its own number, which no other rule's is: a connected shape's boundary is at least
     * twice its box's width plus height, so a shape spanning half the number has all of it.
     */
    static rectilis_rule perimeter(std::uint64_t layer, std::uint64_t datatype,
                                 std::uint64_t units) {
        return rectilis_rule{RECTILIS_RULE_KIND_PERIMETER, layer, datatype, 0, 0, units};
    }
};

/** One violation, with everything a caller needs to act on it. */
struct Finding {
    /** The rule it breaks, as that rule names itself. */
    std::string rule;
    /** The area it covers, in square database units. */
    std::uint64_t area = 0;
    /** The length of its boundary, in database units, every ring counted. */
    std::uint64_t perimeter = 0;
    /** The box it fits in, or nothing when it has no points. */
    std::optional<rectilis_rect> bbox;
    /** Its own outline, wound as `Region::rings` winds one. */
    std::vector<Points> rings;
};

/**
 * Every violation one check found. Closes itself; moveable, not copyable.
 *
 * Held rather than streamed, which is what `Index::check`'s `limit` bounds: a die with a million
 * violations is `rectilis check --findings` on the command line, which writes one as it goes.
 */
class Findings {
  public:
    Findings(const Findings &) = delete;
    Findings &operator=(const Findings &) = delete;

    Findings(Findings &&other) noexcept : handle_(other.handle_) { other.handle_ = nullptr; }

    Findings &operator=(Findings &&other) noexcept {
        if (this != &other) {
            rectilis_findings_free(handle_);
            handle_ = other.handle_;
            other.handle_ = nullptr;
        }
        return *this;
    }

    ~Findings() { rectilis_findings_free(handle_); }

    std::size_t size() const { return rectilis_findings_count(handle_); }
    bool empty() const { return size() == 0; }

    /** What the whole check came to: how much was walked, and whether a limit cut it short. */
    rectilis_check_summary summary() const {
        rectilis_check_summary out{};
        rectilis_error *err = nullptr;
        detail::check(rectilis_findings_summary(handle_, &out, &err), err);
        return out;
    }

    /** The name of the rule finding `i` breaks. */
    std::string rule(std::size_t i) const {
        rectilis_error *err = nullptr;
        char *raw = rectilis_finding_rule(handle_, i, &err);
        if (raw == nullptr) {
            detail::raise(err);
        }
        std::string out(raw);
        rectilis_string_free(raw);
        return out;
    }

    /** The area finding `i` covers, in square database units. */
    std::uint64_t area(std::size_t i) const {
        std::uint64_t out = 0;
        rectilis_error *err = nullptr;
        detail::check(rectilis_finding_area(handle_, i, &out, &err), err);
        return out;
    }

    /** The length of finding `i`'s boundary, in database units, every ring counted. */
    std::uint64_t perimeter(std::size_t i) const {
        std::uint64_t out = 0;
        rectilis_error *err = nullptr;
        detail::check(rectilis_finding_perimeter(handle_, i, &out, &err), err);
        return out;
    }

    /** The box finding `i` fits in, or nothing when it has no points. */
    std::optional<rectilis_rect> bbox(std::size_t i) const {
        rectilis_rect out{};
        rectilis_error *err = nullptr;
        if (rectilis_finding_bbox(handle_, i, &out, &err)) {
            return out;
        }
        if (err != nullptr) {
            detail::raise(err);
        }
        return std::nullopt;
    }

    /** Finding `i`'s own outline as closed rings. */
    std::vector<Points> rings(std::size_t i) const {
        std::vector<Points> out;
        auto gather = [&out](const std::int64_t *xy, std::size_t points) {
            Points ring;
            ring.reserve(points);
            for (std::size_t p = 0; p < points; ++p) {
                ring.emplace_back(xy[p * 2], xy[p * 2 + 1]);
            }
            out.push_back(std::move(ring));
            return true;
        };
        detail::Trampoline<decltype(gather)> state{gather, nullptr};
        rectilis_error *err = nullptr;
        bool ok = rectilis_finding_rings(handle_, i, &detail::ring_thunk<decltype(gather)>, &state,
                                      &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
        return out;
    }

    /** Finding `i`, whole: five calls in one, for a caller who wants all of it. */
    Finding at(std::size_t i) const {
        return Finding{rule(i), area(i), perimeter(i), bbox(i), rings(i)};
    }

    /**
     * What the edit between this run and a later one fixed, broke and left alone.
     *
     * Defined below, where `Places` is: the answer names findings by their position in these two
     * runs, so both must outlive it.
     */
    Places compare(const Findings &later, std::uint64_t tolerance = 0) const;

  private:
    friend class Index;
    friend class Places;
    explicit Findings(rectilis_findings *handle) : handle_(handle) {}

    rectilis_findings *handle_ = nullptr;
};

/** What became of one place in the design between two runs of the checks. */
struct Place {
    /** The rule it is of, which both runs share: a place breaking two rules is two places. */
    std::string rule;
    /** What became of it. */
    rectilis_change change = RECTILIS_CHANGE_UNCHANGED;
    /** What the earlier run reported here, as positions in that run. */
    std::vector<std::size_t> before;
    /** What the later run reported here, as positions in that run. */
    std::vector<std::size_t> after;
};

/**
 * Every place two runs of the checks agree or disagree about. Closes itself; moveable, not
 * copyable.
 *
 * Holds no geometry of its own: a place names its findings by their position in the two runs
 * compared, so reading one of those findings needs that run still live. `rectilis compare` on the
 * command line is this answer from two files; this is the same one with no file between them.
 */
class Places {
  public:
    Places(const Places &) = delete;
    Places &operator=(const Places &) = delete;

    Places(Places &&other) noexcept : handle_(other.handle_) { other.handle_ = nullptr; }

    Places &operator=(Places &&other) noexcept {
        if (this != &other) {
            rectilis_places_free(handle_);
            handle_ = other.handle_;
            other.handle_ = nullptr;
        }
        return *this;
    }

    ~Places() { rectilis_places_free(handle_); }

    std::size_t size() const { return rectilis_places_count(handle_); }
    bool empty() const { return size() == 0; }

    /** What became of place `i`, and how many findings each run reported there. */
    rectilis_place info(std::size_t i) const {
        rectilis_place out{};
        rectilis_error *err = nullptr;
        detail::check(rectilis_place_info(handle_, i, &out, &err), err);
        return out;
    }

    /** The name of the rule place `i` is of. */
    std::string rule(std::size_t i) const {
        rectilis_error *err = nullptr;
        char *raw = rectilis_place_rule(handle_, i, &err);
        if (raw == nullptr) {
            detail::raise(err);
        }
        std::string out(raw);
        rectilis_string_free(raw);
        return out;
    }

    /** What the earlier run reported at place `i`, as positions in that run. */
    std::vector<std::size_t> before(std::size_t i) const {
        return side(i, info(i).before, rectilis_place_before);
    }

    /** What the later run reported at place `i`, as positions in that run. */
    std::vector<std::size_t> after(std::size_t i) const {
        return side(i, info(i).after, rectilis_place_after);
    }

    /** Place `i`, whole: the rule, what became of it, and both runs' findings. */
    Place at(std::size_t i) const {
        rectilis_place said = info(i);
        return Place{rule(i), said.change, side(i, said.before, rectilis_place_before),
                     side(i, said.after, rectilis_place_after)};
    }

  private:
    friend class Findings;
    explicit Places(rectilis_places *handle) : handle_(handle) {}

    using SideFn = bool (*)(const rectilis_places *, std::size_t, std::size_t, std::size_t *,
                            rectilis_error **);

    /** One side of a place, read a finding at a time because the count comes first. */
    std::vector<std::size_t> side(std::size_t i, std::size_t count, SideFn which) const {
        std::vector<std::size_t> out;
        out.reserve(count);
        for (std::size_t k = 0; k < count; ++k) {
            std::size_t at = 0;
            rectilis_error *err = nullptr;
            detail::check(which(handle_, i, k, &at, &err), err);
            out.push_back(at);
        }
        return out;
    }

    rectilis_places *handle_ = nullptr;
};

inline Places Findings::compare(const Findings &later, std::uint64_t tolerance) const {
    rectilis_error *err = nullptr;
    rectilis_places *handle = rectilis_findings_compare(handle_, later.handle_, tolerance, &err);
    if (handle == nullptr) {
        detail::raise(err);
    }
    return Places(handle);
}

/** A trapezoid with vertical sides, in half database units: what an octilinear region is held as. */
struct Trapezoid {
    std::int64_t x1 = 0;
    std::int64_t x2 = 0;
    std::int64_t lo1 = 0;
    std::int64_t hi1 = 0;
    std::int64_t lo2 = 0;
    std::int64_t hi2 = 0;
};

/**
 * The length of an octilinear boundary, in half database units: `orthogonal + diagonal * sqrt(2)`.
 *
 * Two numbers because one cannot hold it exactly, and 1 and `sqrt(2)` are independent over the
 * rationals, so the pair is unique. `approximately` is the only approximation and it is yours to
 * ask for.
 */
struct Perimeter {
    std::uint64_t orthogonal = 0;
    std::uint64_t diagonal = 0;

    double approximately() const {
        return static_cast<double>(orthogonal) +
               static_cast<double>(diagonal) * std::sqrt(2.0);
    }
};

/**
 * An octilinear area of the plane: what `boolean_oct` comes to.
 *
 * Its coordinates are **half** database units and its area is in **eighths** of a square one,
 * because two diagonal edges with integer endpoints cross at a half unit. Nothing here rounds;
 * it is the unit that changes. Closes itself; moveable, not copyable. What each call means is in
 * `rectilis.h`.
 */
class OctRegion {
  public:
    /** `a op b` on octilinear operands, in whole database units. */
    static OctRegion boolean_oct(const std::vector<Points> &a, const std::vector<Points> &b,
                                 rectilis_bool_op op) {
        detail::Flat first(a);
        detail::Flat second(b);
        rectilis_error *err = nullptr;
        rectilis_oct_region *handle = rectilis_boolean_oct(
            first.xy.data(), first.ring_points.data(), first.ring_points.size(), second.xy.data(),
            second.ring_points.data(), second.ring_points.size(), op, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return OctRegion(handle);
    }

    OctRegion(const OctRegion &) = delete;
    OctRegion &operator=(const OctRegion &) = delete;

    OctRegion(OctRegion &&other) noexcept : handle_(other.handle_), owned_(other.owned_) {
        other.handle_ = nullptr;
        other.owned_ = true;
    }

    OctRegion &operator=(OctRegion &&other) noexcept {
        if (this != &other) {
            if (owned_) {
                rectilis_oct_region_free(handle_);
            }
            handle_ = other.handle_;
            owned_ = other.owned_;
            other.handle_ = nullptr;
            other.owned_ = true;
        }
        return *this;
    }

    ~OctRegion() {
        if (owned_) {
            rectilis_oct_region_free(handle_);
        }
    }

    /** Its connected pieces, borrowed as `Region::components` are. */
    OctComponents components() const;

    /** The area, in eighths of a square database unit, exactly. */
    std::uint64_t area_eighths() const {
        std::uint64_t out = 0;
        rectilis_error *err = nullptr;
        detail::check(rectilis_oct_region_area_eighths(handle_, &out, &err), err);
        return out;
    }

    Perimeter perimeter() const {
        Perimeter out;
        rectilis_error *err = nullptr;
        detail::check(rectilis_oct_region_perimeter(handle_, &out.orthogonal, &out.diagonal, &err),
                      err);
        return out;
    }

    bool empty() const { return rectilis_oct_region_is_empty(handle_); }

    std::size_t trapezoid_count() const { return rectilis_oct_region_trapezoid_count(handle_); }

    /** The trapezoids it is held as, in half database units. */
    std::vector<Trapezoid> trapezoids() const {
        const std::size_t count = trapezoid_count();
        std::vector<Trapezoid> out;
        out.reserve(count);
        for (std::size_t i = 0; i < count; ++i) {
            std::int64_t six[6] = {0, 0, 0, 0, 0, 0};
            rectilis_error *err = nullptr;
            detail::check(rectilis_oct_region_trapezoid(handle_, i, six, &err), err);
            out.push_back(Trapezoid{six[0], six[1], six[2], six[3], six[4], six[5]});
        }
        return out;
    }

    /** The box it all fits in, in half database units, or nothing when it is empty. */
    std::optional<rectilis_rect> bbox_halves() const {
        rectilis_rect out{};
        rectilis_error *err = nullptr;
        if (rectilis_oct_region_bbox_halves(handle_, &out, &err)) {
            return out;
        }
        if (err != nullptr) {
            detail::raise(err);
        }
        return std::nullopt;
    }

    /** Grown, shrunk, and shrunk-then-grown by `by` database units on every side. */
    OctRegion grown(std::uint64_t by) const { return from(rectilis_oct_region_grown, by); }
    OctRegion shrunk(std::uint64_t by) const { return from(rectilis_oct_region_shrunk, by); }
    OctRegion opened(std::uint64_t by) const { return from(rectilis_oct_region_opened, by); }

    /** What is at least `width` across in both directions. */
    OctRegion at_least_wide(std::uint64_t width) const {
        return from(rectilis_oct_region_at_least_wide, width);
    }

    /** Where it is narrower than `width`: the width rule. */
    OctRegion narrower_than(std::uint64_t width) const {
        return from(rectilis_oct_region_narrower_than, width);
    }

    /** Where the gaps inside `within` are narrower than `space`: the spacing rule. */
    OctRegion gaps_narrower_than(std::uint64_t space, const rectilis_rect &within) const {
        rectilis_error *err = nullptr;
        rectilis_oct_region *handle =
            rectilis_oct_region_gaps_narrower_than(handle_, space, &within, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return OctRegion(handle);
    }

    /** Where this is not covered by `other` with `by` to spare: the enclosure rule. */
    OctRegion not_enclosed_by(const OctRegion &other, std::uint64_t by) const {
        rectilis_error *err = nullptr;
        rectilis_oct_region *handle =
            rectilis_oct_region_not_enclosed_by(handle_, other.handle_, by, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return OctRegion(handle);
    }

    /** Moved by `(dx, dy)`, which changes no area and no boundary. */
    OctRegion translated(std::int64_t dx, std::int64_t dy) const {
        rectilis_error *err = nullptr;
        rectilis_oct_region *handle = rectilis_oct_region_translated(handle_, dx, dy, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return OctRegion(handle);
    }

    /** Turned by a multiple of 90 degrees, mirrored, and scaled by a whole number of one or more.
     *
     * Exact: each of those carries a forty-five degree edge onto a forty-five degree edge. The
     * region is re-swept, because trapezoids with vertical sides are not that after a quarter
     * turn. */
    OctRegion transformed(std::int32_t turn_degrees, bool mirror_x = false,
                          std::uint64_t magnification = 1) const {
        rectilis_error *err = nullptr;
        rectilis_oct_region *handle =
            rectilis_oct_region_transformed(handle_, turn_degrees, mirror_x, magnification, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return OctRegion(handle);
    }

    /** This region with `other` taken out of it. */
    OctRegion without(const OctRegion &other) const {
        rectilis_error *err = nullptr;
        rectilis_oct_region *handle = rectilis_oct_region_without(handle_, other.handle_, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return OctRegion(handle);
    }

    /** The part inside `to`, whose coordinates are whole database units. */
    OctRegion clipped(const rectilis_rect &to) const {
        rectilis_error *err = nullptr;
        rectilis_oct_region *handle = rectilis_oct_region_clipped(handle_, &to, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return OctRegion(handle);
    }

    /** Its outline as closed rings, in half database units. */
    std::vector<Points> rings() const {
        std::vector<Points> out;
        auto gather = [&out](const std::int64_t *xy, std::size_t points) {
            Points ring;
            ring.reserve(points);
            for (std::size_t i = 0; i < points; ++i) {
                ring.emplace_back(xy[i * 2], xy[i * 2 + 1]);
            }
            out.push_back(std::move(ring));
            return true;
        };
        detail::Trampoline<decltype(gather)> state{gather, nullptr};
        rectilis_error *err = nullptr;
        bool ok = rectilis_oct_region_rings(handle_, &detail::ring_thunk<decltype(gather)>, &state,
                                          &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
        return out;
    }

    /** It on the whole-unit grid: a superset when `outward`, a subset otherwise.
     *
     * For writing the region to a file, which cannot hold a vertex on a half unit. Write both and
     * the exact region is between them; where the region is already on whole units the two are
     * the same. The parts overlap where they grew into each other, so take their union, and every
     * slope survives, so what is written is still octilinear. */
    std::vector<Points> rounded(bool outward) const {
        std::vector<Points> out;
        auto gather = [&out](const std::int64_t *xy, std::size_t points) {
            Points part;
            part.reserve(points);
            for (std::size_t i = 0; i < points; ++i) {
                part.emplace_back(xy[i * 2], xy[i * 2 + 1]);
            }
            out.push_back(std::move(part));
            return true;
        };
        detail::Trampoline<decltype(gather)> state{gather, nullptr};
        rectilis_error *err = nullptr;
        bool ok = rectilis_oct_region_rounded(handle_, outward,
                                            &detail::ring_thunk<decltype(gather)>, &state, &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
        return out;
    }

  private:
    friend class Index;
    friend class OctComponents;
    explicit OctRegion(rectilis_oct_region *handle) : handle_(handle) {}

    /** A piece held by an `OctComponents`, which frees it: this one must not. */
    static OctRegion piece_of(const rectilis_oct_region *piece) {
        OctRegion borrowed(const_cast<rectilis_oct_region *>(piece));
        borrowed.owned_ = false;
        return borrowed;
    }

    OctRegion from(rectilis_oct_region *(*op)(const rectilis_oct_region *, std::uint64_t,
                                            rectilis_error **),
                   std::uint64_t by) const {
        rectilis_error *err = nullptr;
        rectilis_oct_region *handle = op(handle_, by, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return OctRegion(handle);
    }

    rectilis_oct_region *handle_ = nullptr;
    bool owned_ = true;
};

/** Every connected piece of an `OctRegion`, borrowed as a `Components`' pieces are. */
class OctComponents {
  public:
    OctComponents(const OctComponents &) = delete;
    OctComponents &operator=(const OctComponents &) = delete;

    OctComponents(OctComponents &&other) noexcept
        : handle_(other.handle_), pieces_(std::move(other.pieces_)) {
        other.handle_ = nullptr;
    }

    OctComponents &operator=(OctComponents &&other) noexcept {
        if (this != &other) {
            rectilis_oct_components_free(handle_);
            handle_ = other.handle_;
            pieces_ = std::move(other.pieces_);
            other.handle_ = nullptr;
        }
        return *this;
    }

    ~OctComponents() { rectilis_oct_components_free(handle_); }

    std::size_t size() const { return pieces_.size(); }
    bool empty() const { return pieces_.empty(); }

    /** Piece `i`, borrowed. Throws `Error` past the end. */
    const OctRegion &at(std::size_t i) const {
        if (i >= pieces_.size()) {
            throw Error("there is no piece " + std::to_string(i) + ": the region splits into " +
                        std::to_string(pieces_.size()));
        }
        return pieces_[i];
    }

    std::vector<OctRegion>::const_iterator begin() const { return pieces_.begin(); }
    std::vector<OctRegion>::const_iterator end() const { return pieces_.end(); }

  private:
    friend class OctRegion;
    explicit OctComponents(rectilis_oct_components *handle) : handle_(handle) {
        const std::size_t count = rectilis_oct_components_count(handle);
        pieces_.reserve(count);
        for (std::size_t i = 0; i < count; i++) {
            rectilis_error *err = nullptr;
            const rectilis_oct_region *piece = rectilis_oct_components_at(handle, i, &err);
            if (piece == nullptr) {
                rectilis_oct_components_free(handle);
                handle_ = nullptr;
                detail::raise(err);
            }
            pieces_.push_back(OctRegion::piece_of(piece));
        }
    }

    rectilis_oct_components *handle_ = nullptr;
    std::vector<OctRegion> pieces_;
};

inline OctComponents OctRegion::components() const {
    rectilis_error *err = nullptr;
    rectilis_oct_components *handle = rectilis_oct_region_components(handle_, &err);
    if (handle == nullptr) {
        detail::raise(err);
    }
    return OctComponents(handle);
}

/** One value of a property; `kind` is a `RECTILIS_PROPERTY_` constant naming the field that holds it. */
struct PropertyValue {
    std::uint32_t kind = RECTILIS_PROPERTY_REAL;
    double real = 0.0;
    std::uint64_t uint = 0;
    std::int64_t sint = 0;
    /** Text or bytes, for the two kinds that are either. */
    std::string bytes;
};

/**
 * One property of a cell, an element or the file. A GDSII property is named `S_GDS_PROPERTY`,
 * as OASIS names one: the attribute number, then the value's bytes.
 */
struct Property {
    /** -1 for the cell's own or the file's, else the element's place among its cell's elements. */
    std::int64_t element = -1;
    std::string name;
    std::vector<PropertyValue> values;
};

namespace detail {
inline Property property_of(std::int64_t element, const char *name,
                            const rectilis_property_value *values, size_t count) {
    Property p{element, name, {}};
    for (size_t i = 0; i < count; ++i) {
        const auto &v = values[i];
        PropertyValue out{v.kind, v.real, v.uint, v.sint, {}};
        if (v.bytes != nullptr) {
            out.bytes.assign(reinterpret_cast<const char *>(v.bytes), v.len);
        }
        p.values.push_back(std::move(out));
    }
    return p;
}
} // namespace detail

/** An opened index. Closes itself; moveable, not copyable. */
/** One of a file's own layer names, with the inclusive ranges it covers. */
struct LayerName {
    std::string name;
    std::uint64_t layer_lo = 0;
    std::uint64_t layer_hi = 0;
    std::uint64_t datatype_lo = 0;
    std::uint64_t datatype_hi = 0;
    /**
     * The ranges are a textlayer and texttype range rather than a layer and datatype one.
     *
     * Not decoration: a caller mapping a name onto geometry has to skip these, or it will read a
     * layer no shape is on and find it empty.
     */
    bool text = false;
};

/** A text label: what a layout calls a net or a pin, and where it says it. */
struct Label {
    std::uint64_t layer = 0;
    std::uint64_t datatype = 0;
    std::string text;
    std::int64_t x = 0;
    std::int64_t y = 0;
};

/** How much of one layer a cell's own definition holds, from the counts the index stores. */
struct LayerCount {
    std::uint64_t layer = 0;
    std::uint64_t datatype = 0;
    /** The count is of texts rather than shapes. */
    bool text = false;
    /** How many records the cell's definition holds. */
    std::uint64_t records = 0;
    /** How many that is once every repetition inside the cell is counted separately. */
    std::uint64_t expanded = 0;
};

/** How much of one layer the hierarchy at a cell holds, counting a cell once per placement. */
struct LayerTotal {
    std::uint64_t layer = 0;
    std::uint64_t datatype = 0;
    /** The count is of texts rather than shapes. */
    bool text = false;
    std::uint64_t expanded = 0;
};

/** One row of a cell list (`rectilis_cell_rows`). */
struct CellRow {
    std::uint32_t cell = 0;
    std::string name;
    /** The box's area in square database units; 0 for a cell with no box. */
    double area = 0.0;
    /** Placements under the top, repetitions counted. */
    std::uint64_t placements = 0;
    /** The cell's own shapes, repetitions expanded, texts not counted. */
    std::uint64_t shapes = 0;
};

namespace detail {

/**
 * A string this library handed out, taken and released; null with no error is none.
 *
 * `err` is by reference for the reason `check` gives: taken by value, a failure read as none.
 */
inline std::optional<std::string> take_optional(char *raw, rectilis_error *const &err) {
    if (raw == nullptr) {
        if (err != nullptr) {
            raise(err);
        }
        return std::nullopt;
    }
    std::string out(raw);
    rectilis_string_free(raw);
    return out;
}

/**
 * A string this library handed out, taken and released; null is the failure in `err`, which is
 * by reference for the reason `check` gives.
 */
inline std::string take(char *raw, rectilis_error *const &err) {
    if (raw == nullptr) {
        raise(err);
    }
    std::string out(raw);
    rectilis_string_free(raw);
    return out;
}

} // namespace detail

/**
 * A view document: one place in one layout, which the viewer opens and `rectilis render --view`
 * draws. Closes itself; moveable, not copyable.
 */
class View {
  public:
    /** Reads the view document at `path`; a list of views is refused as `invalid_input`. */
    static View read(const std::string &path) {
        rectilis_error *err = nullptr;
        rectilis_view *handle = rectilis_view_read(detail::c_string(path, "the path"), &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return View(handle);
    }

    /** Reads a view document from its text. */
    static View from_json(const std::string &text) {
        rectilis_error *err = nullptr;
        rectilis_view *handle =
            rectilis_view_from_json(detail::c_string(text, "the document"), &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return View(handle);
    }

    View(const View &) = delete;
    View &operator=(const View &) = delete;

    View(View &&other) noexcept : handle_(other.handle_) { other.handle_ = nullptr; }

    View &operator=(View &&other) noexcept {
        if (this != &other) {
            rectilis_view_free(handle_);
            handle_ = other.handle_;
            other.handle_ = nullptr;
        }
        return *this;
    }

    ~View() { rectilis_view_free(handle_); }

    /** The document, the same bytes on every surface. */
    std::string to_json() const {
        rectilis_error *err = nullptr;
        return detail::take(rectilis_view_to_json(handle_, &err), err);
    }

    /** Writes the document to `path`. */
    void write(const std::string &path) const {
        rectilis_error *err = nullptr;
        detail::check(rectilis_view_write(handle_, detail::c_string(path, "the path"), &err), err);
    }

    /** The layout's path, as the view names it. */
    std::string path() const {
        rectilis_error *err = nullptr;
        return detail::take(rectilis_view_path(handle_, &err), err);
    }

    /** What the layout held when the view was taken. */
    std::string content_hash() const {
        rectilis_error *err = nullptr;
        return detail::take(rectilis_view_content_hash(handle_, &err), err);
    }

    /** The top cell shown, by name; none is the file's own top. */
    std::optional<std::string> cell() const {
        rectilis_error *err = nullptr;
        return detail::take_optional(rectilis_view_cell(handle_, &err), err);
    }

    /** What must be visible. */
    rectilis_rect window() const {
        rectilis_rect out{};
        rectilis_error *err = nullptr;
        detail::check(rectilis_view_window(handle_, &out, &err), err);
        return out;
    }

  private:
    friend class Index;
    friend class ViewList;
    explicit View(rectilis_view *handle) : handle_(handle) {}
    rectilis_view *handle_ = nullptr;
};

/**
 * An ordered list of views, each with a name and a line of note: bookmarks, or a review handed to
 * someone else. Closes itself; moveable, not copyable.
 */
class ViewList {
  public:
    /** An empty list. */
    ViewList() {
        rectilis_error *err = nullptr;
        handle_ = rectilis_view_list_new(&err);
        if (handle_ == nullptr) {
            detail::raise(err);
        }
    }

    /** Reads the list at `path`; a single view document is refused as `invalid_input`. */
    static ViewList read(const std::string &path) {
        rectilis_error *err = nullptr;
        rectilis_view_list *handle =
            rectilis_view_list_read(detail::c_string(path, "the path"), &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return ViewList(handle);
    }

    /** Reads a list from its text. */
    static ViewList from_json(const std::string &text) {
        rectilis_error *err = nullptr;
        rectilis_view_list *handle =
            rectilis_view_list_from_json(detail::c_string(text, "the document"), &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return ViewList(handle);
    }

    /**
     * Adds `view` to the end of the list at `path`, making the list when there is none; with no
     * `name` the entry is `view N`. The entry's number from 1.
     */
    static std::size_t add(const std::string &path, const View &view,
                           const std::optional<std::string> &name = std::nullopt,
                           const std::optional<std::string> &note = std::nullopt) {
        std::size_t out = 0;
        rectilis_error *err = nullptr;
        detail::check(rectilis_view_list_add(detail::c_string(path, "the path"), view.handle_,
                                             name ? detail::c_string(*name, "the name") : nullptr,
                                             note ? detail::c_string(*note, "the note") : nullptr,
                                             &out, &err),
                      err);
        return out;
    }

    ViewList(const ViewList &) = delete;
    ViewList &operator=(const ViewList &) = delete;

    ViewList(ViewList &&other) noexcept : handle_(other.handle_) { other.handle_ = nullptr; }

    ViewList &operator=(ViewList &&other) noexcept {
        if (this != &other) {
            rectilis_view_list_free(handle_);
            handle_ = other.handle_;
            other.handle_ = nullptr;
        }
        return *this;
    }

    ~ViewList() { rectilis_view_list_free(handle_); }

    std::size_t size() const { return rectilis_view_list_count(handle_); }
    bool empty() const { return size() == 0; }

    /** Adds a copy of `view` to the end of the list, named `name`, with an optional note. */
    void append(const std::string &name, const View &view,
                const std::optional<std::string> &note = std::nullopt) {
        rectilis_error *err = nullptr;
        detail::check(rectilis_view_list_append(handle_, detail::c_string(name, "the name"),
                                                note ? detail::c_string(*note, "the note")
                                                     : nullptr,
                                                view.handle_, &err),
                      err);
    }

    /** A copy of the view of entry `i`. */
    View at(std::size_t i) const {
        rectilis_error *err = nullptr;
        rectilis_view *handle = rectilis_view_list_at(handle_, i, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return View(handle);
    }

    /** The name of entry `i`. */
    std::string name(std::size_t i) const {
        rectilis_error *err = nullptr;
        return detail::take(rectilis_view_list_name(handle_, i, &err), err);
    }

    /** The note of entry `i`, if it has one. */
    std::optional<std::string> note(std::size_t i) const {
        rectilis_error *err = nullptr;
        return detail::take_optional(rectilis_view_list_note(handle_, i, &err), err);
    }

    /** The list, the same bytes on every surface. */
    std::string to_json() const {
        rectilis_error *err = nullptr;
        return detail::take(rectilis_view_list_to_json(handle_, &err), err);
    }

    /** Writes the list to `path`. */
    void write(const std::string &path) const {
        rectilis_error *err = nullptr;
        detail::check(
            rectilis_view_list_write(handle_, detail::c_string(path, "the path"), &err), err);
    }

  private:
    explicit ViewList(rectilis_view_list *handle) : handle_(handle) {}
    rectilis_view_list *handle_ = nullptr;
};

/** One place a go-to found: what it is, where, the window it is shown in, and its name. */
struct Found {
    rectilis_found_kind kind = RECTILIS_FOUND_KIND_POINT;
    /** The place itself; a point or a label is a box with no area. */
    rectilis_rect place{};
    /** The window it is shown in, which `Index::view` takes as it is. */
    rectilis_rect window{};
    /** The cell placed, for a placement. */
    std::uint32_t cell = 0;
    /** The label's layer and texttype, for a label. */
    std::uint64_t layer = 0;
    std::uint64_t datatype = 0;
    /** The cell's name or the label's text; empty for a point or a box. */
    std::string name;
};

/** Every place a go-to found, and whether the search stopped at its limit. */
struct Located {
    std::vector<Found> places;
    bool truncated = false;
};

/** The two edges facing each other across a point on one layer: `rectilis_edge_pair`. */
using EdgePair = rectilis_edge_pair;

/** A layer asked for that was not measured, and why: `rectilis_unmeasured`. */
using Unmeasured = rectilis_unmeasured;

/** What a measure found: one pair per layer measured, and the layers that could not be. */
struct Measured {
    std::vector<EdgePair> pairs;
    std::vector<Unmeasured> unmeasured;
};

class Index {
  public:
    /** Opens a layout, building its index first if there is none. */
    static Index open(const std::string &path, const std::string &index_path = {},
                      uint64_t memory_budget = 0) {
        rectilis_error *err = nullptr;
        rectilis_index *handle = rectilis_index_open(
            detail::c_string(path, "the layout path"),
            index_path.empty() ? nullptr : detail::c_string(index_path, "the index path"),
            memory_budget, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Index(handle);
    }

    Index(const Index &) = delete;
    Index &operator=(const Index &) = delete;

    Index(Index &&other) noexcept : handle_(other.handle_) { other.handle_ = nullptr; }

    Index &operator=(Index &&other) noexcept {
        if (this != &other) {
            rectilis_index_close(handle_);
            handle_ = other.handle_;
            other.handle_ = nullptr;
        }
        return *this;
    }

    ~Index() { rectilis_index_close(handle_); }

    /** What the file says about itself. */
    rectilis_info info() const {
        rectilis_info out{};
        rectilis_error *err = nullptr;
        detail::check(rectilis_index_info(handle_, &out, &err), err);
        return out;
    }

    /** The file's one top cell; throws when it has none or several. */
    uint32_t top_cell() const {
        uint32_t out = 0;
        rectilis_error *err = nullptr;
        detail::check(rectilis_top_cell(handle_, &out, &err), err);
        return out;
    }

    /**
     * Every top cell: the cells nothing else places. This is the call for a file `top_cell`
     * throws on, and the only way to learn what those several cells are.
     */
    std::vector<std::uint32_t> top_cells() const {
        std::vector<std::uint32_t> out;
        auto gather = [&out](std::uint32_t cell) {
            out.push_back(cell);
            return true;
        };
        detail::Trampoline<decltype(gather)> state{gather, nullptr};
        rectilis_error *err = nullptr;
        bool ok = rectilis_top_cells(handle_, &detail::cell_thunk<decltype(gather)>, &state, &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
        return out;
    }

    /**
     * Every cell of the file, in the order the index holds them.
     *
     * `top_cells` gives the cells nothing places; this gives all of them, which is what asking
     * something of each one needs. The ids are the index's own and nothing promises they run
     * from zero, so this is the walk rather than a range built from `info().cell_count`.
     */
    std::vector<std::uint32_t> cells() const {
        std::vector<std::uint32_t> out;
        auto gather = [&out](std::uint32_t cell) {
            out.push_back(cell);
            return true;
        };
        detail::Trampoline<decltype(gather)> state{gather, nullptr};
        rectilis_error *err = nullptr;
        bool ok = rectilis_cells(handle_, &detail::cell_thunk<decltype(gather)>, &state, &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
        return out;
    }

    /**
     * What one cell's own definition holds, per layer, from the counts the index stores.
     *
     * Nothing is read to answer this, and no query could answer it: a `polygons` walk flattens
     * the hierarchy, so counting what it hands over gives what the hierarchy holds - after
     * reading every shape in the file - and never what a cell stores.
     */
    std::vector<LayerCount> layer_counts(std::uint32_t cell) const {
        std::vector<LayerCount> out;
        auto gather = [&out](std::uint64_t layer, std::uint64_t datatype, bool text,
                             std::uint64_t records, std::uint64_t expanded) {
            out.push_back(LayerCount{layer, datatype, text, records, expanded});
            return true;
        };
        detail::Trampoline<decltype(gather)> state{gather, nullptr};
        rectilis_error *err = nullptr;
        bool ok = rectilis_cell_layer_counts(
            handle_, cell, &detail::layer_count_thunk<decltype(gather)>, &state, &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
        return out;
    }

    /**
     * What the hierarchy at `cell` holds, per layer, counting a placed cell once per placement.
     *
     * This is how many shapes a chip has, where `layer_counts` is how many a file stores: a cell
     * placed eight times contributes its shapes eight times here and once there. The two are easy
     * to confuse and one of them is always the wrong answer to the question asked.
     *
     * The cost is one pass over the cells below `cell`, per call, so asking for every cell of a
     * deep file pays it once each; the question this answers is usually about a top cell.
     */
    std::vector<LayerTotal> layer_totals(std::uint32_t cell) const {
        std::vector<LayerTotal> out;
        auto gather = [&out](std::uint64_t layer, std::uint64_t datatype, bool text,
                             std::uint64_t expanded) {
            out.push_back(LayerTotal{layer, datatype, text, expanded});
            return true;
        };
        detail::Trampoline<decltype(gather)> state{gather, nullptr};
        rectilis_error *err = nullptr;
        bool ok = rectilis_cell_layer_totals(
            handle_, cell, &detail::layer_total_thunk<decltype(gather)>, &state, &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
        return out;
    }

    /**
     * The cell list under `top`, sorted by `order` (`RECTILIS_CELL_ORDER_*`): every cell its
     * hierarchy reaches with its box area, its placements under `top` and its own shapes.
     */
    std::vector<CellRow> cell_rows(std::uint32_t top,
                                   std::uint32_t order = RECTILIS_CELL_ORDER_NAME) const {
        std::vector<CellRow> out;
        auto gather = [&out](std::uint32_t cell, const char *name, double area,
                             std::uint64_t placements, std::uint64_t shapes) {
            out.push_back(CellRow{cell, name, area, placements, shapes});
            return true;
        };
        detail::Trampoline<decltype(gather)> state{gather, nullptr};
        rectilis_error *err = nullptr;
        bool ok = rectilis_cell_rows(handle_, top, order,
                                     &detail::cell_row_thunk<decltype(gather)>, &state, &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
        return out;
    }

    /** The cell of that name; throws when there is none. */
    uint32_t cell(const std::string &name) const {
        uint32_t out = 0;
        rectilis_error *err = nullptr;
        detail::check(
            rectilis_cell_by_name(handle_, detail::c_string(name, "the name"), &out, &err), err);
        return out;
    }

    /** A cell's name. */
    std::string name_of(uint32_t cell) const {
        rectilis_error *err = nullptr;
        char *raw = rectilis_cell_name(handle_, cell, &err);
        if (raw == nullptr) {
            detail::raise(err);
        }
        std::string out(raw);
        rectilis_string_free(raw);
        return out;
    }

    /** Every layer and texttype any cell uses, as `(layer, datatype)`, ascending. */
    std::vector<std::pair<std::uint64_t, std::uint64_t>> layers() const {
        std::vector<std::pair<std::uint64_t, std::uint64_t>> out;
        auto gather = [&out](std::uint64_t layer, std::uint64_t datatype) {
            out.emplace_back(layer, datatype);
            return true;
        };
        detail::Trampoline<decltype(gather)> state{gather, nullptr};
        rectilis_error *err = nullptr;
        bool ok = rectilis_layers(handle_, &detail::layer_key_thunk<decltype(gather)>, &state, &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
        return out;
    }

    /** What the file calls its layers; empty for GDSII and for an OASIS file that names none. */
    std::vector<LayerName> layer_names() const {
        std::vector<LayerName> out;
        auto gather = [&out](const char *name, std::uint64_t layer_lo, std::uint64_t layer_hi,
                             std::uint64_t datatype_lo, std::uint64_t datatype_hi, bool text) {
            out.push_back(LayerName{name, layer_lo, layer_hi, datatype_lo, datatype_hi, text});
            return true;
        };
        detail::Trampoline<decltype(gather)> state{gather, nullptr};
        rectilis_error *err = nullptr;
        bool ok =
            rectilis_layer_names(handle_, &detail::layer_name_thunk<decltype(gather)>, &state, &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
        return out;
    }

    /** The properties of `cell`: its own first, then each element's, in element order. */
    std::vector<Property> properties(uint32_t cell) const {
        std::vector<Property> out;
        auto gather = [&out](std::int64_t element, const char *name,
                             const rectilis_property_value *values, size_t count) {
            out.push_back(detail::property_of(element, name, values, count));
            return true;
        };
        detail::Trampoline<decltype(gather)> state{gather, nullptr};
        rectilis_error *err = nullptr;
        bool ok = rectilis_properties(handle_, cell, &detail::property_thunk<decltype(gather)>,
                                      &state, &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
        return out;
    }

    /** The file's own properties; empty for GDSII. */
    std::vector<Property> file_properties() const {
        std::vector<Property> out;
        auto gather = [&out](std::int64_t element, const char *name,
                             const rectilis_property_value *values, size_t count) {
            out.push_back(detail::property_of(element, name, values, count));
            return true;
        };
        detail::Trampoline<decltype(gather)> state{gather, nullptr};
        rectilis_error *err = nullptr;
        bool ok = rectilis_file_properties(handle_, &detail::property_thunk<decltype(gather)>,
                                           &state, &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
        return out;
    }

    /** How many properties the file holds in all: its own, every cell's and every element's. */
    std::uint64_t property_count() const {
        std::uint64_t out = 0;
        rectilis_error *err = nullptr;
        detail::check(rectilis_property_count(handle_, &out, &err), err);
        return out;
    }

    /** What the file calls this layer, or nothing when it names nothing covering it. */
    std::optional<std::string> layer_name(std::uint64_t layer, std::uint64_t datatype,
                                          bool text = false) const {
        char *raw = nullptr;
        rectilis_error *err = nullptr;
        detail::check(rectilis_layer_name(handle_, layer, datatype, text, &raw, &err), err);
        if (raw == nullptr) {
            return std::nullopt;
        }
        std::string out(raw);
        rectilis_string_free(raw);
        return out;
    }

    /** The text labels of `cell`, or of the part of it inside `region`. */
    std::vector<Label> labels(uint32_t cell, const rectilis_rect *region = nullptr) const {
        std::vector<Label> out;
        auto gather = [&out](std::uint64_t layer, std::uint64_t datatype, const char *text,
                             std::int64_t x, std::int64_t y) {
            out.push_back(Label{layer, datatype, text, x, y});
            return true;
        };
        detail::Trampoline<decltype(gather)> state{gather, nullptr};
        rectilis_error *err = nullptr;
        bool ok = rectilis_labels(handle_, cell, region,
                                &detail::label_thunk<decltype(gather)>, &state, &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
        return out;
    }

    /**
     * The figures the index stores about one cell: records, placements, depth and ghost.
     *
     * `info()` without a cell is the same question about the file. Nothing of the cell is read to
     * answer this, and the placement count, the depth and the ghost flag have no other route.
     */
    rectilis_cell_figures info(uint32_t cell) const {
        rectilis_cell_figures out{};
        rectilis_error *err = nullptr;
        detail::check(rectilis_cell_info(handle_, cell, &out, &err), err);
        return out;
    }

    /** A cell's bounding box, or nothing when the cell holds nothing. */
    std::optional<rectilis_rect> bbox(uint32_t cell) const {
        rectilis_rect out{};
        rectilis_error *err = nullptr;
        if (rectilis_cell_bbox(handle_, cell, &out, &err)) {
            return out;
        }
        if (err != nullptr) {
            detail::raise(err);
        }
        return std::nullopt;
    }

    /**
     * Every polygon of a cell that meets `region`, or of the whole cell when it is null.
     *
     * `each` is called as `bool(layer, datatype, const int64_t* xy, size_t points)` and returns
     * false to stop. It may throw; the exception is rethrown once the walk has unwound.
     *
     * The three-argument form asks the ordinary question. The four-argument form takes `exact`
     * where the C function takes it, and throws once the walk is done if the engine had to round
     * geometry onto the database grid - which happens under a placement that does not carry a
     * database unit onto a database unit: a turn that is not a quarter of a circle, a
     * magnification that is not whole, or a displacement that is not whole.
     * It asks to be told, not for a better answer: a caller measuring with
     * the polygons wants it, a caller drawing them does not.
     *
     * Two overloads rather than a defaulted argument, so that this wrapper takes its arguments in
     * the header's order. A default is bound at the call site, which would let a caller compiled
     * against one version of this header go on calling a differently ordered library without a
     * word being said.
     */
    template <class F>
    void polygons(uint32_t cell, const rectilis_rect *region, bool exact, F &&each) const {
        detail::Trampoline<F> state{each, nullptr};
        rectilis_error *err = nullptr;
        bool ok = rectilis_query_polygons(handle_, cell, region, exact,
                                        &detail::polygon_thunk<F>, &state, &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
    }

    /** @overload Without asking to be told about rounding. */
    template <class F>
    void polygons(uint32_t cell, const rectilis_rect *region, F &&each) const {
        polygons(cell, region, false, std::forward<F>(each));
    }

    /**
     * Compares this file with another over `over`, or over the whole of both when it is null.
     *
     * `each` is called once per differing layer as
     * `bool(layer, datatype, area, rectilis_rect at)`, and may throw.
     */
    template <class F>
    rectilis_diff_summary diff(uint32_t cell, const Index &other, uint32_t other_cell,
                             const rectilis_rect *over, const DiffOptions &options,
                             F &&each) const {
        detail::Trampoline<F> state{each, nullptr};
        rectilis_diff_options raw = options.raw();
        rectilis_diff_summary out{};
        rectilis_error *err = nullptr;
        bool ok = rectilis_diff(handle_, cell, other.handle_, other_cell, over, &raw,
                              &detail::layer_thunk<F>, &state, &out, &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
        return out;
    }

    /**
     * As `diff`, by the octilinear engine: a layer whose geometry runs at forty-five degrees is
     * compared instead of refused, and the areas come back in eighths of a square database unit.
     *
     * `each` is called once per differing layer as
     * `bool(layer, datatype, area_eighths, rectilis_rect at)`, and may throw. A `sliver` above zero
     * throws: that rule shrinks a difference on every side and this engine cannot do it yet.
     */
    template <class F>
    rectilis_oct_diff_summary diff_oct(uint32_t cell, const Index &other, uint32_t other_cell,
                                     const rectilis_rect *over, const DiffOptions &options,
                                     F &&each) const {
        detail::Trampoline<F> state{each, nullptr};
        rectilis_diff_options raw = options.raw();
        rectilis_oct_diff_summary out{};
        rectilis_error *err = nullptr;
        bool ok = rectilis_diff_oct(handle_, cell, other.handle_, other_cell, over, &raw,
                                  &detail::layer_thunk<F>, &state, &out, &err);
        if (state.failed) {
            rectilis_error_free(err);
            std::rethrow_exception(state.failed);
        }
        detail::check(ok, err);
        return out;
    }

    /**
     * One layer of a cell over `region`, merged into the area it covers.
     *
     * This is where the geometric operations are meant to be used: on a layer of an indexed file,
     * bounded by a region. `region` may be null for the whole cell.
     */
    Region merged_layer(std::uint32_t cell, std::uint64_t layer, std::uint64_t datatype,
                        const rectilis_rect *region = nullptr) const {
        rectilis_error *err = nullptr;
        rectilis_region *handle =
            rectilis_merged_layer(handle_, cell, layer, datatype, region, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Region(handle);
    }

    /** The totals only, with no per-layer callback. */
    rectilis_diff_summary diff(uint32_t cell, const Index &other, uint32_t other_cell,
                             const rectilis_rect *over = nullptr,
                             const DiffOptions &options = {}) const {
        rectilis_diff_options raw = options.raw();
        rectilis_diff_summary out{};
        rectilis_error *err = nullptr;
        detail::check(rectilis_diff(handle_, cell, other.handle_, other_cell, over, &raw, nullptr,
                                  nullptr, &out, &err),
                      err);
        return out;
    }

    /** The totals only, by the octilinear engine. */
    rectilis_oct_diff_summary diff_oct(uint32_t cell, const Index &other, uint32_t other_cell,
                                     const rectilis_rect *over = nullptr,
                                     const DiffOptions &options = {}) const {
        rectilis_diff_options raw = options.raw();
        rectilis_oct_diff_summary out{};
        rectilis_error *err = nullptr;
        detail::check(rectilis_diff_oct(handle_, cell, other.handle_, other_cell, over, &raw,
                                      nullptr, nullptr, &out, &err),
                      err);
        return out;
    }

    /**
     * Checks a cell against geometric rules and hands back every violation.
     *
     * `over` may be null for the cell's own box; a clean answer is only of the area walked, and
     * the result's `summary()` says which box that was. `region_side` bounds the memory the walk
     * takes and never changes the answer; zero chooses one from the area. `limit` stops the walk
     * after that many violations, zero meaning no limit, and `summary().stopped` then says the
     * answer is of what was reached.
     *
     * A cell that keeps every rule is an empty `Findings`, not a failure: nothing found is an
     * answer. A rule measuring less than two units throws, since nothing that is not touching is
     * closer than that and such a rule would report nothing for every layout there is.
     */
    Findings check(uint32_t cell, const std::vector<rectilis_rule> &rules, const rectilis_rect *over,
                   std::uint64_t region_side, std::uint64_t limit) const {
        rectilis_error *err = nullptr;
        rectilis_findings *handle = rectilis_check(handle_, cell, rules.data(), rules.size(), over,
                                               region_side, limit, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return Findings(handle);
    }

    /** @overload Over a box, in regions chosen from it, with no limit. */
    Findings check(uint32_t cell, const std::vector<rectilis_rule> &rules,
                   const rectilis_rect *over) const {
        return check(cell, rules, over, 0, 0);
    }

    /** @overload Over the cell's own box. */
    Findings check(uint32_t cell, const std::vector<rectilis_rule> &rules) const {
        return check(cell, rules, nullptr, 0, 0);
    }

    /**
     * A view of `window` on this layout; `cell` is the top shown, none for the file's own. With
     * `frame` set, `window` is the place to show and is framed among its neighbours.
     */
    View view(const rectilis_rect &window, std::optional<std::uint32_t> cell = std::nullopt,
              bool frame = false) const {
        rectilis_error *err = nullptr;
        rectilis_view *handle =
            rectilis_view_of(handle_, cell ? &*cell : nullptr, window, frame, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        return View(handle);
    }

    /**
     * The width or the gap at `(x, y)` on each layer asked for, with the edges facing across it.
     * No `layers` measures every layer with a shape within 1,024 database units of the point; no
     * `depth` counts every level; no `reach` is the default of 2^17 database units, and a `reach`
     * of 0 throws with `invalid_argument`, as it is refused on every surface.
     */
    Measured measure_at(
        std::int64_t x, std::int64_t y, std::optional<std::uint32_t> cell = std::nullopt,
        const std::optional<std::vector<std::pair<std::uint64_t, std::uint64_t>>> &layers =
            std::nullopt,
        std::optional<std::uint32_t> depth = std::nullopt,
        std::optional<std::uint64_t> reach = std::nullopt) const {
        std::vector<std::uint64_t> flat;
        if (layers) {
            flat.reserve(layers->size() * 2);
            for (const auto &key : *layers) {
                flat.push_back(key.first);
                flat.push_back(key.second);
            }
        }
        static const std::uint64_t no_pairs[2] = {0, 0};
        const std::uint64_t *pairs = layers ? (flat.empty() ? no_pairs : flat.data()) : nullptr;
        rectilis_error *err = nullptr;
        rectilis_measured *handle =
            rectilis_measure_at(handle_, cell ? &*cell : nullptr, x, y, pairs,
                                layers ? layers->size() : 0, depth ? &*depth : nullptr,
                                reach ? &*reach : nullptr, &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        Measured out;
        std::size_t n = rectilis_measured_count(handle);
        out.pairs.reserve(n);
        for (std::size_t i = 0; i < n; ++i) {
            rectilis_edge_pair raw{};
            if (!rectilis_measured_at(handle, i, &raw, &err)) {
                rectilis_measured_free(handle);
                detail::raise(err);
            }
            out.pairs.push_back(raw);
        }
        std::size_t m = rectilis_measured_unmeasured_count(handle);
        out.unmeasured.reserve(m);
        for (std::size_t i = 0; i < m; ++i) {
            rectilis_unmeasured raw{};
            if (!rectilis_measured_unmeasured_at(handle, i, &raw, &err)) {
                rectilis_measured_free(handle);
                detail::raise(err);
            }
            out.unmeasured.push_back(raw);
        }
        rectilis_measured_free(handle);
        return out;
    }

    /** Every place `text` names under `cell`, or the file's one top. */
    Located locate(const std::string &text,
                   std::optional<std::uint32_t> cell = std::nullopt) const {
        rectilis_error *err = nullptr;
        rectilis_located *handle =
            rectilis_locate(handle_, cell ? &*cell : nullptr,
                            detail::c_string(text, "the place"), &err);
        if (handle == nullptr) {
            detail::raise(err);
        }
        Located out;
        out.truncated = rectilis_located_truncated(handle);
        std::size_t n = rectilis_located_count(handle);
        out.places.reserve(n);
        for (std::size_t i = 0; i < n; ++i) {
            rectilis_found raw{};
            if (!rectilis_located_at(handle, i, &raw, &err)) {
                rectilis_located_free(handle);
                detail::raise(err);
            }
            char *name = rectilis_located_name(handle, i, &err);
            if (name == nullptr && err != nullptr) {
                rectilis_located_free(handle);
                detail::raise(err);
            }
            Found f{raw.kind, raw.place, raw.window, raw.cell, raw.layer, raw.datatype, {}};
            if (name != nullptr) {
                f.name = name;
                rectilis_string_free(name);
            }
            out.places.push_back(std::move(f));
        }
        rectilis_located_free(handle);
        return out;
    }

  private:
    explicit Index(rectilis_index *handle) : handle_(handle) {}
    rectilis_index *handle_ = nullptr;
};

/**
 * Runs a recipe, its JSON text (`docs/recipe.md`): reads its layouts, applies its operations and
 * writes its output. Returns the report as JSON; throws `rectilis::Error` and writes nothing when
 * the recipe cannot be run. `memory_budget` 0 is the default.
 */
inline std::string apply(const std::string &recipe, std::uint64_t memory_budget = 0) {
    rectilis_error *err = nullptr;
    return detail::take(
        rectilis_apply(detail::c_string(recipe, "the recipe"), memory_budget, &err), err);
}

/** The engine's version. */
inline std::string version() { return rectilis_version(); }

} // namespace rectilis

#endif /* RECTILIS_HPP */
