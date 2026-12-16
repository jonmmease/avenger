/*! Copyright 2010-2026 Mike Bostock

Permission to use, copy, modify, and/or distribute this software for any purpose
with or without fee is hereby granted, provided that the above copyright notice
and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH
REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY AND
FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY SPECIAL, DIRECT,
INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS
OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER
TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF
THIS SOFTWARE. */

// node_modules/d3-polygon/dist/d3-polygon.mjs
function area(polygon) {
  var i = -1, n = polygon.length, a, b = polygon[n - 1], area2 = 0;
  while (++i < n) {
    a = b;
    b = polygon[i];
    area2 += a[1] * b[0] - a[0] * b[1];
  }
  return area2 / 2;
}
function cross(a, b, c) {
  return (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
}
function lexicographicOrder(a, b) {
  return a[0] - b[0] || a[1] - b[1];
}
function computeUpperHullIndexes(points) {
  const n = points.length, indexes = [0, 1];
  let size = 2, i;
  for (i = 2; i < n; ++i) {
    while (size > 1 && cross(points[indexes[size - 2]], points[indexes[size - 1]], points[i]) <= 0) --size;
    indexes[size++] = i;
  }
  return indexes.slice(0, size);
}
function hull(points) {
  if ((n = points.length) < 3) return null;
  var i, n, sortedPoints = new Array(n), flippedPoints = new Array(n);
  for (i = 0; i < n; ++i) sortedPoints[i] = [+points[i][0], +points[i][1], i];
  sortedPoints.sort(lexicographicOrder);
  for (i = 0; i < n; ++i) flippedPoints[i] = [sortedPoints[i][0], -sortedPoints[i][1]];
  var upperIndexes = computeUpperHullIndexes(sortedPoints), lowerIndexes = computeUpperHullIndexes(flippedPoints);
  var skipLeft = lowerIndexes[0] === upperIndexes[0], skipRight = lowerIndexes[lowerIndexes.length - 1] === upperIndexes[upperIndexes.length - 1], hull3 = [];
  for (i = upperIndexes.length - 1; i >= 0; --i) hull3.push(points[sortedPoints[upperIndexes[i]][2]]);
  for (i = +skipLeft; i < lowerIndexes.length - skipRight; ++i) hull3.push(points[sortedPoints[lowerIndexes[i]][2]]);
  return hull3;
}

// area.js
function hull2(points) {
  const unique = Array.from(new Map(points.map((p) => [p.join(","), p])).values());
  return hull(unique) ?? unique;
}
function initialState() {
  return { vertices: [] };
}
function update(state, xs, ys) {
  const points = state.vertices.slice();
  for (let i = 0; i < xs.length; ++i) {
    const x = xs.get(i), y = ys.get(i);
    if (Number.isFinite(x) && Number.isFinite(y)) points.push([x, y]);
  }
  state.vertices = hull2(points);
}
function merge(state, partial) {
  state.vertices = hull2([...state.vertices, ...partial.vertices]);
}
function finalize(state) {
  if (!state.vertices.length) return null;
  if (state.vertices.length < 3) return 0;
  return Math.abs(area(state.vertices));
}
export {
  finalize,
  initialState,
  merge,
  update
};
