MODULE fx;

IMPORT MODULE types;
IMPORT MODULE math;
IMPORT MODULE physics;

-- Fixed-lifetime aging and pruning (drift, slice, crater, claim).
CREATE PUBLIC TABLE FUNCTION age_and_prune(
    src ANY TABLE,
    life FLOAT64,
    dt FLOAT64,
    age COLUMN<FLOAT64> OF src DEFAULT age,
) AS (
    FROM src
    |> SET COLUMN(age) = age + dt
    |> WHERE age < life
);

-- Per-row max_age aging and pruning (blocks, bricks, turbo).
CREATE PUBLIC TABLE FUNCTION age_and_prune_each(
    src ANY TABLE,
    dt FLOAT64,
    age COLUMN<FLOAT64> OF src DEFAULT age,
    max_age COLUMN<FLOAT64> OF src DEFAULT max_age,
) AS (
    FROM src
    |> SET COLUMN(age) = age + dt
    |> WHERE age < max_age
);

-- Standard particle step: gravity + position integration + lifetime prune.
CREATE PUBLIC TABLE FUNCTION step_particles(
    src ANY TABLE,
    gravity FLOAT64,
    dt FLOAT64,
    pos COLUMN<STRUCT<types.Vec2.*, ...>> OF src DEFAULT pos,
    vel COLUMN<STRUCT<types.Vec2.*, ...>> OF src DEFAULT vel,
    age COLUMN<FLOAT64> OF src DEFAULT age,
    max_age COLUMN<FLOAT64> OF src DEFAULT max_age,
) AS (
    FROM src
    |> CALL physics.apply_gravity(gravity, dt, vel => column(vel))
    |> CALL physics.integrate_pos(dt, pos => column(pos), vel => column(vel))
    |> CALL age_and_prune_each(dt, age => column(age), max_age => column(max_age))
);

-- Standard floating callout step: drift + lifetime prune.
CREATE PUBLIC TABLE FUNCTION step_callouts(
    src ANY TABLE,
    dt FLOAT64,
    pos COLUMN<STRUCT<types.Vec2.*, ...>> OF src DEFAULT pos,
    vel COLUMN<STRUCT<types.Vec2.*, ...>> OF src DEFAULT vel,
    age COLUMN<FLOAT64> OF src DEFAULT age,
    max_age COLUMN<FLOAT64> OF src DEFAULT max_age,
) AS (
    FROM src
    |> CALL physics.integrate_pos(dt, pos => column(pos), vel => column(vel))
    |> CALL age_and_prune_each(dt, age => column(age), max_age => column(max_age))
);

-- Reusable open-bound plot aggregate functions for sparks, callouts, and expanding impact rings
-- (return plain plots so they compose directly inside `layer(...)` with zero component overhead).
CREATE PUBLIC AGGREGATE FUNCTION render_particles(
    pos STRUCT<types.Vec2.*, ...>,
    size FLOAT64,
    color STRING,
    age FLOAT64,
    max_age FLOAT64,
    width FLOAT64 NOT AGGREGATE,
    height FLOAT64 NOT AGGREGATE,
) AS ((
    FROM GROUP ROWS
    |> EXTEND greatest(1.0 - age / max_age, 0.0) AS life
    |> AGGREGATE mark_canvas_rect(
        x => pos.x - size * life * 0.5,
        y => pos.y - size * life * 0.5,
        width => size * life,
        height => size * life,
        fill => value(color),
        opacity => value(life),
        interactive => FALSE,
        coord => canvas(view_box => [width, height]),
       )
));

CREATE PUBLIC AGGREGATE FUNCTION render_callouts(
    label STRING,
    color STRING,
    pos STRUCT<types.Vec2.*, ...>,
    age FLOAT64,
    max_age FLOAT64,
    width FLOAT64 NOT AGGREGATE,
    height FLOAT64 NOT AGGREGATE,
    font_size FLOAT64 DEFAULT 13.0 NOT AGGREGATE,
) AS ((
    FROM GROUP ROWS
    |> EXTEND greatest(1.0 - age / max_age, 0.0) AS life
    |> AGGREGATE mark_canvas_text(
        x => pos.x,
        y => pos.y,
        text => label,
        size => font_size,
        fill => value(color),
        font_weight => 'bold',
        align => 'center',
        opacity => value(life),
        interactive => FALSE,
        coord => canvas(view_box => [width, height]),
       )
));

CREATE PRIVATE TABLE unit_ring AS (
    FROM one_row
    |> SELECT st_exteriorring(st_buffer(st_point(0.0, 0.0), 1.0, 6)) AS geom
);

CREATE PUBLIC AGGREGATE FUNCTION render_rings(
    pos STRUCT<types.Body.*, ...>,
    age FLOAT64,
    color STRING,
    life FLOAT64 NOT AGGREGATE,
    width FLOAT64 NOT AGGREGATE,
    height FLOAT64 NOT AGGREGATE,
) AS ((
    FROM GROUP ROWS
    |> CROSS JOIN unit_ring
    |> EXTEND age / life AS progress
    |> SET pos.radius = pos.radius * (0.6 + 1.3 * progress)
    |> AGGREGATE mark_canvas_shape(
        geometry => math.placed_ring(unit_ring.geom, pos),
        stroke => value(color),
        stroke_width => 1.2,
        opacity => value(greatest(0.85 * (1.0 - progress), 0.0)),
        interactive => FALSE,
        coord => canvas(view_box => [width, height]),
       )
));
