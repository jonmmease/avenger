// Local coordinates and distances are in centimetres.
#include "functions.h"
#include <algorithm>
#include <clipper2/clipper.h>
#include <cstdlib>
#include <new>
#include <set>
#include <tuple>
#include <stdexcept>
#include <utility>

namespace {
using namespace Clipper2Lib;
using Groups = exports_avenger_geometry_coverage_list_list_point_t;
using Masks = exports_avenger_geometry_coverage_list_list_ring_t;
using Polygons = exports_avenger_geometry_metrics_list_list_ring_t;
using Stops = std::set<std::pair<int64_t, int64_t>>;
constexpr int64_t bound = 10000000;

// The generated bindings own the returned buffers until canonical post-return.
// Release argument buffers and any incomplete result even on an exception.
template <class List> struct Owner {
  List *list;
  void (*destroy)(List *);
  ~Owner() {
    if (list)
      destroy(list);
  }
};
template <class List> Owner(List *, void (*)(List *)) -> Owner<List>;

template <class List> void allocate(List &list, size_t n) {
  list = {};
  if (n) {
    list.ptr = static_cast<decltype(list.ptr)>(calloc(n, sizeof(*list.ptr)));
    if (!list.ptr)
      throw std::bad_alloc();
    list.len = n;
  }
}
template <class List, class F>
bool compute(List *out, void (*destroy)(List *), functions_string_t *err, F f) {
  *out = {};
  try {
    Owner guard{out, destroy};
    f();
    guard.list = nullptr;
    return true;
  } catch (const std::exception &e) {
    functions_string_dup(err, e.what());
  } catch (...) {
    functions_string_dup(err, "Geometry operation failed");
  }
  return false;
}
void check(int64_t radius) {
  if (radius < 100 || radius > bound)
    throw std::invalid_argument("Expected a radius of 1 m to 100 km");
}
void check_ranges(const functions_list_u32_t &ranges, size_t n) {
  if (!ranges.len || ranges.ptr[0] != 0 || ranges.ptr[ranges.len - 1] != n ||
      !std::is_sorted(ranges.ptr, ranges.ptr + ranges.len))
    throw std::invalid_argument("Invalid group offsets");
}
void coordinate(int64_t n, int64_t margin = 0) {
  if (n < -bound + margin || n > bound - margin)
    throw std::invalid_argument("Coordinate outside local grid");
}

void add(Stops &stops,
         const exports_avenger_geometry_coverage_list_point_t &points,
         int64_t radius) {
  for (size_t i = 0; i < points.len; ++i) {
    coordinate(points.ptr[i].x, radius);
    coordinate(points.ptr[i].y, radius);
    stops.emplace(points.ptr[i].x, points.ptr[i].y);
  }
}
void save(const Stops &stops,
          exports_avenger_geometry_coverage_list_point_t &points) {
  allocate(points, stops.size());
  size_t i = 0;
  for (auto [x, y] : stops)
    points.ptr[i++] = {x, y};
}
// Fixed unit circle in millionths. Round ties away from zero on every host.
constexpr int64_t unit[][2] = {
    {1000000, 0},       {980785, 195090},   {923880, 382683},
    {831470, 555570},   {707107, 707107},   {555570, 831470},
    {382683, 923880},   {195090, 980785},   {0, 1000000},
    {-195090, 980785},  {-382683, 923880},  {-555570, 831470},
    {-707107, 707107},  {-831470, 555570},  {-923880, 382683},
    {-980785, 195090},  {-1000000, 0},      {-980785, -195090},
    {-923880, -382683}, {-831470, -555570}, {-707107, -707107},
    {-555570, -831470}, {-382683, -923880}, {-195090, -980785},
    {0, -1000000},      {195090, -980785},  {382683, -923880},
    {555570, -831470},  {707107, -707107},  {831470, -555570},
    {923880, -382683},  {980785, -195090}};
int64_t offset(int64_t radius, int64_t v) {
  return (radius * v + (v < 0 ? -500000 : 500000)) / 1000000;
}
bool before(const Point64 &a, const Point64 &b) {
  return std::tie(a.x, a.y) < std::tie(b.x, b.y);
}
Paths64 coverage(const Stops &stops, int64_t radius) {
  Paths64 disks;
  for (auto [x, y] : stops) {
    Path64 ring;
    for (auto &p : unit)
      ring.emplace_back(x + offset(radius, p[0]), y + offset(radius, p[1]));
    disks.push_back(std::move(ring));
  }
  // Union only once, after all partials have merged. Clipper's default
  // winding gives positive exteriors and negative holes in Cartesian space.
  auto paths = Union(disks, FillRule::NonZero);
  for (auto &path : paths) {
    if (path.size() > 1 && path.front() == path.back())
      path.pop_back();
    std::rotate(path.begin(),
                std::min_element(path.begin(), path.end(), before), path.end());
  }
  std::sort(paths.begin(), paths.end(), [](const auto &a, const auto &b) {
    return std::lexicographical_compare(a.begin(), a.end(), b.begin(), b.end(),
                                        before);
  });
  return paths;
}
Paths64 read(const exports_avenger_geometry_metrics_list_ring_t &rings) {
  Paths64 paths;
  for (size_t i = 0; i < rings.len; ++i) {
    auto points = rings.ptr[i].points;
    Path64 path;
    for (size_t j = 0; j < points.len; ++j) {
      auto [x, y] = points.ptr[j];
      coordinate(x);
      coordinate(y);
      path.emplace_back(x, y);
    }
    if (path.size() < 3 || !Area(path))
      throw std::invalid_argument("Degenerate ring");
    paths.push_back(std::move(path));
  }
  return paths;
}
} // namespace

bool exports_avenger_geometry_coverage_initialize(uint32_t n, int64_t r,
                                                  Groups *out,
                                                  functions_string_t *err) {
  return compute(out, exports_avenger_geometry_coverage_list_list_point_free,
                 err, [&] {
                   check(r);
                   allocate(*out, n);
                 });
}
bool exports_avenger_geometry_coverage_update(
    Groups *state, functions_list_u32_t *ranges, functions_list_s64_t *x,
    functions_list_s64_t *y, int64_t r, Groups *out, functions_string_t *err) {
  Owner a{state, exports_avenger_geometry_coverage_list_list_point_free};
  Owner b{ranges, functions_list_u32_free};
  Owner c{x, functions_list_s64_free};
  Owner d{y, functions_list_s64_free};
  return compute(out, exports_avenger_geometry_coverage_list_list_point_free,
                 err, [&] {
                   check(r);
                   check_ranges(*ranges, x->len);
                   if (state->len != ranges->len - 1 || x->len != y->len)
                     throw std::invalid_argument("Invalid input columns");
                   allocate(*out, state->len);
                   for (size_t g = 0; g < state->len; ++g) {
                     Stops stops;
                     add(stops, state->ptr[g], r);
                     for (auto i = ranges->ptr[g]; i < ranges->ptr[g + 1]; ++i) {
                       coordinate(x->ptr[i], r);
                       coordinate(y->ptr[i], r);
                       stops.emplace(x->ptr[i], y->ptr[i]);
                     }
                     save(stops, out->ptr[g]);
                   }
                 });
}
bool exports_avenger_geometry_coverage_merge(functions_list_u32_t *ranges,
                                             Groups *partials, int64_t r,
                                             Groups *out, functions_string_t *err) {
  Owner a{partials, exports_avenger_geometry_coverage_list_list_point_free};
  Owner b{ranges, functions_list_u32_free};
  return compute(out, exports_avenger_geometry_coverage_list_list_point_free,
                 err, [&] {
                   check(r);
                   check_ranges(*ranges, partials->len);
                   allocate(*out, ranges->len - 1);
                   for (size_t g = 0; g < out->len; ++g) {
                     Stops stops;
                     for (auto i = ranges->ptr[g]; i < ranges->ptr[g + 1]; ++i)
                       add(stops, partials->ptr[i], r);
                     save(stops, out->ptr[g]);
                   }
                 });
}
bool exports_avenger_geometry_coverage_finalize(Groups *state, int64_t r,
                                                Masks *out,
                                                functions_string_t *err) {
  Owner a{state, exports_avenger_geometry_coverage_list_list_point_free};
  return compute(out, exports_avenger_geometry_coverage_list_list_ring_free,
                 err, [&] {
                   check(r);
                   allocate(*out, state->len);
                   for (size_t g = 0; g < state->len; ++g) {
                     Stops stops;
                     add(stops, state->ptr[g], r);
                     auto paths = coverage(stops, r);
                     auto &mask = out->ptr[g];
                     allocate(mask, paths.size());
                     for (size_t i = 0; i < paths.size(); ++i) {
                       auto &points = mask.ptr[i].points;
                       allocate(points, paths[i].size());
                       size_t j = 0;
                       for (auto p : paths[i])
                         points.ptr[j++] = {p.x, p.y};
                     }
                   }
                 });
}
bool exports_avenger_geometry_metrics_covered_fraction(Polygons *boundary,
                                                       Polygons *mask,
                                                       functions_list_f64_t *out,
                                                       functions_string_t *err) {
  Owner a{boundary, exports_avenger_geometry_metrics_list_list_ring_free};
  Owner b{mask, exports_avenger_geometry_metrics_list_list_ring_free};
  return compute(out, functions_list_f64_free, err, [&] {
    if (boundary->len != mask->len)
      throw std::invalid_argument("Invalid geometry columns");
    allocate(*out, boundary->len);
    for (size_t i = 0; i < out->len; ++i) {
      auto district = Union(read(boundary->ptr[i]), FillRule::NonZero);
      auto area = Area(district);
      if (!(area > 0))
        throw std::invalid_argument("Expected a positive district area");
      auto covered = Intersect(district, read(mask->ptr[i]), FillRule::NonZero);
      out->ptr[i] = std::clamp(Area(covered) / area, 0., 1.);
    }
  });
}
