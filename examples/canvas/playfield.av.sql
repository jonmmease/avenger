-- Click to place the ball. A click in a gutter leaves it in place.
-- The meter counts scheduled script updates per second.
IMPORT MODULE avenger.controls.fps;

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
       fill => '#acdace', interactive => FALSE,
       coord => canvas(view_box => [240, 120])
     ),
     mark_canvas_rule(x => 120, stroke => '#377466', interactive => FALSE),
     mark_canvas_rect(
       x => 6, y => 6, x2 => 234, y2 => 114, corner_radius => 5,
       fill => 'transparent', stroke => '#377466', interactive => FALSE
     ),
     mark_canvas_symbol(
       id => 'ball', x => cx, y => cy, size => 144, filled => TRUE,
       fill => '#dc5325', stroke => '#ffffff'
     )
   ) AS game
|> SELECT overlay(game, fps(), anchor => 'top_right', inset => 8) AS chart
