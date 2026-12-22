MODULE ecs;

-- Shared 2D ECS component types composed via struct expansion (`Alias.*`).
CREATE PUBLIC TYPE Vec2 AS STRUCT<x FLOAT64, y FLOAT64>;
CREATE PUBLIC TYPE Body AS STRUCT<Vec2.*, radius FLOAT64>;
CREATE PUBLIC TYPE Pose AS STRUCT<Vec2.*, angle FLOAT64>;
CREATE PUBLIC TYPE RockBody AS STRUCT<Pose.*, radius FLOAT64>;

-- Scalar torus and geometry helpers accepting open struct bounds (`STRUCT<Alias.*, ...>`).
CREATE PUBLIC FUNCTION wrap(v FLOAT64, span FLOAT64) RETURNS FLOAT64 AS (v
    - span * floor(v / span));

CREATE PUBLIC FUNCTION wrap_pos(
    p STRUCT<Vec2.*, ...>,
    width FLOAT64,
    height FLOAT64,
) AS (replace_fields(p, wrap(p.x, width) AS x, wrap(p.y, height) AS y));

CREATE PUBLIC FUNCTION shift_pos(
    p STRUCT<Vec2.*, ...>,
    delta STRUCT<Vec2.*, ...>,
) AS (replace_fields(p, p.x + delta.x AS x, p.y + delta.y AS y));

CREATE PUBLIC FUNCTION dist_sq(
    a STRUCT<Vec2.*, ...>,
    b STRUCT<Vec2.*, ...>,
) RETURNS FLOAT64 AS (pow(a.x - b.x, 2) + pow(a.y - b.y, 2));

CREATE PUBLIC FUNCTION placed(
    outline GEOMETRY,
    pose STRUCT<Pose.*, ...>,
) RETURNS GEOMETRY AS (st_affine(
    outline,
    cos(pose.angle),
    -sin(pose.angle),
    sin(pose.angle),
    cos(pose.angle),
    pose.x,
    pose.y,
));

CREATE PUBLIC FUNCTION placed_rock(
    outline GEOMETRY,
    body STRUCT<RockBody.*, ...>,
) RETURNS GEOMETRY AS (st_affine(
    outline,
    body.radius * cos(body.angle),
    -body.radius * sin(body.angle),
    body.radius * sin(body.angle),
    body.radius * cos(body.angle),
    body.x,
    body.y,
));

CREATE PUBLIC FUNCTION placed_ring(
    outline GEOMETRY,
    body STRUCT<Body.*, ...>,
) RETURNS GEOMETRY AS (st_affine(outline, body.radius, 0.0, 0.0, body.radius, body.x, body.y));

-- Composable ECS table-function systems using default `COLUMN` selectors and dotted `SET`.
CREATE PUBLIC TABLE FUNCTION integrate_torus(
    src ANY TABLE,
    step FLOAT64,
    width FLOAT64,
    height FLOAT64,
    pos COLUMN<STRUCT<Vec2.*, ...>> OF src DEFAULT pos,
    vel COLUMN<STRUCT<Vec2.*, ...>> OF src DEFAULT vel,
) AS (
    FROM src
    |> SET
        COLUMN(pos).x = wrap(pos.x + vel.x * step, width),
        COLUMN(pos).y = wrap(pos.y + vel.y * step, height),
);

CREATE PUBLIC TABLE FUNCTION integrate_angle(
    src ANY TABLE,
    step FLOAT64,
    pos COLUMN<STRUCT<angle FLOAT64, ...>> OF src DEFAULT pos,
    spin COLUMN<FLOAT64> OF src DEFAULT spin,
) AS (
    FROM src
    |> SET COLUMN(pos).angle = pos.angle + spin * step
);

CREATE PUBLIC TABLE FUNCTION age_and_prune(
    src ANY TABLE,
    life FLOAT64,
    step FLOAT64,
    age COLUMN<FLOAT64> OF src DEFAULT age,
) AS (
    FROM src
    |> SET COLUMN(age) = age + step
    |> WHERE age < life
);
