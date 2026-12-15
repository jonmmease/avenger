import { polygonHull, polygonArea } from "d3-polygon";

// For small groups such as a team's player positions in a tracking frame.
// Keep one- and two-point hulls: a later merge may form a polygon.
function hull(points) {
  const unique = Array.from(new Map(points.map(p => [p.join(','), p])).values());
  return polygonHull(unique) ?? unique;
}

export function initialState() {
  return { vertices: [] };
}

export function update(state, xs, ys) {
  const points = state.vertices.slice();
  for (let i = 0; i < xs.length; ++i) {
    const x = xs.get(i), y = ys.get(i);
    if (Number.isFinite(x) && Number.isFinite(y)) points.push([x, y]);
  }
  state.vertices = hull(points);
}

export function merge(state, partial) {
  state.vertices = hull([...state.vertices, ...partial.vertices]);
}

export function finalize(state) {
  if (!state.vertices.length) return null;
  if (state.vertices.length < 3) return 0;
  return Math.abs(polygonArea(state.vertices));
}
