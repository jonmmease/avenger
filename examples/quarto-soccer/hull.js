import { polygonHull } from "d3-polygon";

// The result stays in input order. Each vertex gets a zero-based INT64 rank.
export default function hullOrder(xs, ys) {
  const unique = new Map();
  for (let i = 0; i < xs.length; ++i) {
    const x = xs.get(i), y = ys.get(i);
    if (!Number.isFinite(x) || !Number.isFinite(y)) continue;
    const key = x + "," + y;
    if (!unique.has(key)) unique.set(key, [x, y, i]);
  }

  // D3 reads the first two coordinates and returns the original point objects.
  const hull = polygonHull(Array.from(unique.values()));
  const order = Array(xs.length).fill(null);
  if (hull && hull.length >= 3) {
    hull.forEach((point, rank) => { order[point[2]] = BigInt(rank); });
  }
  return order;
}
