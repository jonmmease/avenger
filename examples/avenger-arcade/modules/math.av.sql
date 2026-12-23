MODULE math;

IMPORT MODULE types;

-- Scalar bounds and torus wrapping.
CREATE PUBLIC FUNCTION clamp(v FLOAT64, lo FLOAT64, hi FLOAT64) RETURNS FLOAT64 AS (least(
    greatest(v, lo),
    hi,
));

CREATE PUBLIC FUNCTION wrap(v FLOAT64, span FLOAT64) RETURNS FLOAT64 AS (v
    - span * floor(v / span));

-- Open-bound 2D vector helpers (accept Vec2, Pose, Body, Box2D, etc. and preserve extra fields).
CREATE PUBLIC FUNCTION wrap_pos(
    p STRUCT<types.Vec2.*, ...>,
    width FLOAT64,
    height FLOAT64,
) AS (replace_fields(p, wrap(p.x, width) AS x, wrap(p.y, height) AS y));

CREATE PUBLIC FUNCTION shift_pos(
    p STRUCT<types.Vec2.*, ...>,
    delta STRUCT<types.Vec2.*, ...>,
) AS (replace_fields(p, p.x + delta.x AS x, p.y + delta.y AS y));

CREATE PUBLIC FUNCTION dist_sq(
    a STRUCT<types.Vec2.*, ...>,
    b STRUCT<types.Vec2.*, ...>,
) RETURNS FLOAT64 AS (pow(a.x - b.x, 2) + pow(a.y - b.y, 2));

CREATE PUBLIC FUNCTION pull_length(
    origin STRUCT<types.Vec2.*, ...>,
    tip STRUCT<types.Vec2.*, ...>,
    max_pull FLOAT64,
) RETURNS FLOAT64 AS (least(sqrt(dist_sq(origin, tip)), max_pull));

-- Single-pass affine geometry placement accepting open struct bounds.
CREATE PUBLIC FUNCTION placed(
    outline GEOMETRY,
    pose STRUCT<types.Pose.*, ...>,
) RETURNS GEOMETRY AS (st_affine(
    outline,
    cos(pose.angle),
    -sin(pose.angle),
    sin(pose.angle),
    cos(pose.angle),
    pose.x,
    pose.y,
));

CREATE PUBLIC FUNCTION placed_scaled(
    outline GEOMETRY,
    pose STRUCT<types.Pose.*, ...>,
    scale FLOAT64,
) RETURNS GEOMETRY AS (st_affine(
    outline,
    scale * cos(pose.angle),
    -scale * sin(pose.angle),
    scale * sin(pose.angle),
    scale * cos(pose.angle),
    pose.x,
    pose.y,
));

CREATE PUBLIC FUNCTION placed_ring(
    outline GEOMETRY,
    body STRUCT<types.Body.*, ...>,
) RETURNS GEOMETRY AS (st_affine(outline, body.radius, 0.0, 0.0, body.radius, body.x, body.y));
