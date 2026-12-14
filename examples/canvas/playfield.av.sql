-- Click to place the ball. A click in a gutter leaves it in place.
CREATE TABLE ball_position (cx FLOAT64, cy FLOAT64) AS (
  FROM avenger.events
  |> WHERE type = 'click' AND inverted.ball.x IS NOT NULL
  |> ORDER BY seq DESC
  |> LIMIT 1
  |> AGGREGATE
       COALESCE(ANY_VALUE(inverted.ball.x), 120.0) AS cx,
       COALESCE(ANY_VALUE(inverted.ball.y), 60.0) AS cy
);

FROM ball_position
|> AGGREGATE layer(
     mark_canvas_rect(
       x => 0, y => 0, width => 240, height => 120,
       fill => '#153f40', interactive => FALSE,
       coord => canvas(view_box => [240, 120])
     ),
     mark_canvas_rule(x => 120, stroke => '#87b9ad', interactive => FALSE),
     mark_canvas_rect(
       x => 6, y => 6, x2 => 234, y2 => 114, corner_radius => 5,
       fill => 'transparent', stroke => '#87b9ad', interactive => FALSE
     ),
     mark_canvas_symbol(
       id => 'ball', x => cx, y => cy, size => 144, filled => TRUE,
       fill => '#ffcc66', stroke => '#fff1c8'
     )
   ) AS chart
