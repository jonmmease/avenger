IMPORT MODULE geometry AS g;
CREATE TYPE Position AS g.Vec2;
DECLARE origin Position DEFAULT NEW Position { y: 0, x: 0 };

FROM UNNEST(ARRAY<g.Vec2>[{ x: 3, y: 4 }]) AS p
|> SELECT g.add(origin, p) AS point
|> CALL g.length_squared(point)
|> UNION ALL (
    FROM one_row
    |> SELECT NEW g.Vec3 { x: 1, y: 2, z: 2 } AS point
    |> CALL g.length_squared(point)
)
|> ORDER BY result;
