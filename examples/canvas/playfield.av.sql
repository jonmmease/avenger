-- Click to place the ball. A click in a gutter leaves it in place.
-- The meter counts scheduled script updates per second.
IMPORT MODULE avenger.controls.fps;

DECLARE ball_position STRUCT<cx FLOAT64, cy FLOAT64> DEFAULT (120.0, 60.0);
SET ball_position = IFNULL((
  FROM STREAM_NEW(avenger.events)
  |> WHERE event.type = 'click' AND inverted.ball.x IS NOT NULL
  |> ORDER BY seq DESC
  |> LIMIT 1
  |> SELECT AS STRUCT inverted.ball.x AS cx, inverted.ball.y AS cy
), avenger.previous.ball_position);

FROM one_row
|> SELECT ball_position.cx AS cx, ball_position.cy AS cy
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
     ),
     controls => [
       item(fps(id => 'meter'), position => 'absolute',
            position_area => 'center', top => 8, right => 8)
     ]
   ) AS chart
