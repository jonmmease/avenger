IMPORT STYLESHEET 'styles/main.css';
IMPORT MODULE avenger.controls.dropdown;
IMPORT MODULE avenger.raster.mark_datashade;

DECLARE res_scale FLOAT64 DEFAULT 1.0 WITH STREAM;

CREATE TABLE FUNCTION gaussian_points(n INT64)
RETURNS TABLE<x FLOAT64, y FLOAT64>
LANGUAGE js
AS r"""
  const count = Math.max(0, Number(n));
  const xs = new Array(count);
  const ys = new Array(count);
  let seed = 0x5f3759df >>> 0;
  const rand = () => {
    seed = (seed + 0x6d2b79f5) >>> 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  let spare = null;
  const randn = () => {
    if (spare !== null) {
      const v = spare;
      spare = null;
      return v;
    }
    let u = 0;
    let v = 0;
    while (u === 0) u = rand();
    v = rand();
    const mag = Math.sqrt(-2.0 * Math.log(u));
    spare = mag * Math.sin(2.0 * Math.PI * v);
    return mag * Math.cos(2.0 * Math.PI * v);
  };

  // Multi-scale Gaussian mixture plus a sharp ring to make zoom & DPR clear.
  const clusters = [
    { cx: -2.2, cy: 1.8, sx: 0.9, sy: 0.65, w: 0.24 },
    { cx: 2.0, cy: -1.4, sx: 0.7, sy: 1.0, w: 0.22 },
    { cx: 1.6, cy: 2.1, sx: 0.35, sy: 0.35, w: 0.16 },
    { cx: -1.8, cy: -2.2, sx: 0.5, sy: 0.4, w: 0.14 },
    { cx: 0.0, cy: 0.0, sx: 0.18, sy: 0.18, w: 0.08 },
  ];
  let acc = 0;
  const cdf = clusters.map((c) => {
    acc += c.w;
    return acc;
  });

  for (let i = 0; i < count; i++) {
    const r = rand();
    if (r < acc) {
      let c = clusters[0];
      for (let j = 0; j < cdf.length; j++) {
        if (r <= cdf[j]) {
          c = clusters[j];
          break;
        }
      }
      xs[i] = c.cx + randn() * c.sx;
      ys[i] = c.cy + randn() * c.sy;
    } else {
      const theta = rand() * 2.0 * Math.PI;
      const radius = 3.2 + randn() * 0.08;
      xs[i] = Math.cos(theta) * radius;
      ys[i] = Math.sin(theta) * radius;
    }
  }
  return { columns: { x: xs, y: ys } };
""";

CREATE TABLE points AS (FROM gaussian_points(200000));

FROM points
|> AGGREGATE layout(
     layout(
       dropdown(res_scale, &res_scale, domain => [0.25, 0.5, 1.0, 2.0], title => 'Scale', id => 'res'),
       id => 'toolbar'
     ),
     layout(
       mark_datashade(
         x => x,
         y => y,
         fill => fill(COUNT(*), scale => scale(range => 'viridis')),
         resolution => res_scale
       ),
       id => 'plot_slot'
     ),
     id => 'app'
   ) AS chart;
