MODULE physics;

IMPORT MODULE types;
IMPORT MODULE math;

-- Composable ECS physics systems using open struct bounds, default COLUMN selectors, and dotted SET.
CREATE PUBLIC TABLE FUNCTION integrate_pos(
    src ANY TABLE,
    dt FLOAT64,
    pos COLUMN<STRUCT<types.Vec2.*, ...>> OF src DEFAULT pos,
    vel COLUMN<STRUCT<types.Vec2.*, ...>> OF src DEFAULT vel,
) AS (
    FROM src
    |> SET
        COLUMN(pos).x = pos.x + vel.x * dt,
        COLUMN(pos).y = pos.y + vel.y * dt,
);

CREATE PUBLIC TABLE FUNCTION integrate_torus(
    src ANY TABLE,
    dt FLOAT64,
    width FLOAT64,
    height FLOAT64,
    pos COLUMN<STRUCT<types.Vec2.*, ...>> OF src DEFAULT pos,
    vel COLUMN<STRUCT<types.Vec2.*, ...>> OF src DEFAULT vel,
) AS (
    FROM src
    |> SET
        COLUMN(pos).x = math.wrap(pos.x + vel.x * dt, width),
        COLUMN(pos).y = math.wrap(pos.y + vel.y * dt, height),
);

CREATE PUBLIC TABLE FUNCTION integrate_y(
    src ANY TABLE,
    dt FLOAT64,
    pos COLUMN<STRUCT<y FLOAT64, ...>> OF src DEFAULT pos,
    vel COLUMN<STRUCT<y FLOAT64, ...>> OF src DEFAULT vel,
) AS (
    FROM src
    |> SET COLUMN(pos).y = pos.y + vel.y * dt
);

CREATE PUBLIC TABLE FUNCTION apply_gravity(
    src ANY TABLE,
    g FLOAT64,
    dt FLOAT64,
    vel COLUMN<STRUCT<y FLOAT64, ...>> OF src DEFAULT vel,
) AS (
    FROM src
    |> SET COLUMN(vel).y = vel.y + g * dt
);

CREATE PUBLIC TABLE FUNCTION integrate_angle(
    src ANY TABLE,
    dt FLOAT64,
    pos COLUMN<STRUCT<angle FLOAT64, ...>> OF src DEFAULT pos,
    spin COLUMN<FLOAT64> OF src DEFAULT spin,
) AS (
    FROM src
    |> SET COLUMN(pos).angle = pos.angle + spin * dt
);

CREATE PUBLIC TABLE FUNCTION apply_drag(
    src ANY TABLE,
    half_life FLOAT64,
    dt FLOAT64,
    vel COLUMN<STRUCT<types.Vec2.*, ...>> OF src DEFAULT vel,
) AS (
    FROM src
    |> SET
        COLUMN(vel).x = vel.x * pow(0.5, dt / half_life),
        COLUMN(vel).y = vel.y * pow(0.5, dt / half_life),
);

CREATE PUBLIC TABLE FUNCTION apply_friction(
    src ANY TABLE,
    decel FLOAT64,
    dt FLOAT64,
    vel COLUMN<STRUCT<types.Vec2.*, ...>> OF src DEFAULT vel,
) AS (
    FROM src
    |> EXTEND sqrt(vel.x * vel.x + vel.y * vel.y) AS _speed
    |> EXTEND if(_speed > decel * dt, (_speed - decel * dt) / _speed, 0.0) AS _scale
    |> SET
        COLUMN(vel).x = vel.x * _scale,
        COLUMN(vel).y = vel.y * _scale,
    |> DROP _speed, _scale
);

CREATE PUBLIC TABLE FUNCTION scroll_left(
    src ANY TABLE,
    speed FLOAT64,
    dt FLOAT64,
    pos COLUMN<STRUCT<x FLOAT64, ...>> OF src DEFAULT pos,
) AS (
    FROM src
    |> SET COLUMN(pos).x = pos.x - speed * dt
);
