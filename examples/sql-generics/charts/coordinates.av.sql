IMPORT MODULE geometry AS g;

FROM one_row
|> SELECT NEW g.Vec2 { x: 1, y: 2 } AS point,
    g.swap_axes(NEW g.Vec2<INT64> { x: 3, y: 7 }) AS pixel,
    g.in_extent(DATE '2026-06-15', NEW g.Extent<DATE> {
        lo: DATE '2026-06-01', hi: DATE '2026-06-30'
    }) AS in_june
|> SELECT point.x AS x, pixel.x AS col, pixel.y AS row_num, in_june;
