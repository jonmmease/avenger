-- Blue attacks toward increasing x. All coordinates are pitch metres.
CREATE FUNCTION in_target_zone(px FLOAT64, py FLOAT64)
RETURNS BOOL LANGUAGE js
OPTIONS (library = ['d3-polygon@3'])
AS r"""
  const { polygonContains } = libraries["d3-polygon"];
  if (!Number.isFinite(px) || !Number.isFinite(py)) return null;
  const zone = [
    [65, 0], [105, 0], [105, 68], [65, 68],
    [76, 48], [90, 42], [90, 26], [76, 20]
  ];
  return polygonContains(zone, [px, py]);
""";

-- Each player gets a vertex rank or NULL, in the caller's row order.
CREATE FUNCTION hull_order(px FLOAT64, py FLOAT64) OVER w
RETURNS INT64 LANGUAGE js
OPTIONS (library = ['d3-polygon@3'])
AS r"""
  const { polygonHull } = libraries["d3-polygon"];
  const unique = new Map();
  for (let i = 0; i < px.length; ++i) {
    const x = px.get(i), y = py.get(i);
    if (!Number.isFinite(x) || !Number.isFinite(y)) continue;
    const key = x + "," + y;
    if (!unique.has(key)) unique.set(key, [x, y, i]);
  }
  const hull = polygonHull(Array.from(unique.values()));
  const order = Array(px.length).fill(null);
  if (hull && hull.length >= 3) {
    hull.forEach((point, rank) => { order[point[2]] = BigInt(rank); });
  }
  return order;
""";

-- Keep short partial hulls. They can form a polygon when groups merge.
CREATE AGGREGATE FUNCTION hull_area(px FLOAT64, py FLOAT64)
RETURNS FLOAT64 LANGUAGE js
OPTIONS (library = ['d3-polygon@3'])
AS r"""
  const { polygonHull, polygonArea } = libraries["d3-polygon"];
  function hull(points) {
    const unique = Array.from(new Map(points.map(p => [p.join(','), p])).values());
    return polygonHull(unique) ?? unique;
  }
  export function initialState() { return { vertices: [] }; }
  export function update(state, xs, ys) {
    const points = state.vertices.slice();
    for (let i = 0; i < xs.length; ++i) {
      const x = xs.get(i), y = ys.get(i);
      if (Number.isFinite(x) && Number.isFinite(y)) points.push([x, y]);
    }
    state.vertices = hull(points);
  }
  export function merge(state, other) {
    state.vertices = hull([...state.vertices, ...other.vertices]);
  }
  export function finalize(state) {
    const points = state.vertices;
    if (!points.length) return null;
    return points.length < 3 ? 0 : Math.abs(polygonArea(points));
  }
""";

CREATE EXTERNAL TABLE players OPTIONS (format = 'CSV', uris = ['players.csv']);

FROM players
|> WHERE NOT is_goalkeeper AND attacks_right
|> EXTEND hull_order(x_m, y_m) OVER (PARTITION BY team, frame_id ORDER BY player_id) AS vertex_rank
|> AGGREGATE COUNTIF(in_target_zone(x_m, y_m)) AS players_in_zone,
             COUNT(vertex_rank) AS hull_vertices,
             hull_area(x_m, y_m) AS area_m2
   GROUP BY team, frame_id
|> ORDER BY frame_id;
