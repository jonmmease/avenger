MODULE geometry;

CREATE PUBLIC TYPE Vec2 AS STRUCT<x FLOAT64, y FLOAT64>
    OPTIONS (description = 'A point or direction in two dimensions');
CREATE PUBLIC TYPE Vec3 AS STRUCT<x FLOAT64, y FLOAT64, z FLOAT64>;

CREATE PUBLIC FUNCTION add(a Vec2, b Vec2) RETURNS Vec2 AS (
    NEW Vec2 { x: a.x + b.x, y: a.y + b.y }
);

CREATE PUBLIC TABLE FUNCTION length_squared<T: Vec2 | Vec3>(
    src ANY TABLE, v COLUMN<T> OF src
) AS (
    FROM src
    |> IF T IS Vec3 THEN (
        |> SELECT COLUMN(v).x * COLUMN(v).x + COLUMN(v).y * COLUMN(v).y
                + COLUMN(v).z * COLUMN(v).z AS result
    ) ELSE (
        |> SELECT COLUMN(v).x * COLUMN(v).x + COLUMN(v).y * COLUMN(v).y AS result
    )
);
