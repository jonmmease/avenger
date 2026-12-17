MODULE transport;

-- A rail for frames 0 through 100. Reset with the button or the Home key.
CREATE PUBLIC COMPONENT player(INOUT current_frame INT64)
OPTIONS (focusable = TRUE)
BEGIN
  SET current_frame = COALESCE((
    FROM avenger.events
    |> WHERE type IN ('mouse_down', 'mouse_up', 'mouse_cancel')
          OR (type = 'cursor_moved' AND inverted.thumb.x IS NOT NULL)
          OR (type = 'click' AND mark_id = 'reset')
          OR (type = 'key_press' AND key IN ('Home', 'End'))
    |> EXTEND CASE
         WHEN type = 'click' OR key = 'Home' THEN 0
         WHEN key = 'End' THEN 100
         ELSE CAST(ROUND(inverted.thumb.x) AS INT64)
       END AS next_frame
    |> MATCH_RECOGNIZE(
         ORDER BY seq
         MEASURES MAX(seq) AS latest, LAST(next_frame) AS position
         PATTERN (press (move | jump)* | jump)
         DEFINE
           press AS type = 'mouse_down' AND button = 'left' AND next_frame IS NOT NULL,
           move AS type = 'cursor_moved',
           jump AS type IN ('key_press', 'click')
       )
    |> ORDER BY latest DESC
    |> LIMIT 1
    |> SELECT position
  ), current_frame);

  FROM one_row
  |> SELECT current_frame AS frame_number
  |> AGGREGATE layout(
       layer(
         mark_canvas_rect(x => 0, y => 0, width => 48, height => 24,
                          corner_radius => 5, fill => '#176b63', id => 'reset'),
         mark_canvas_text(x => 24, y => 12, text => 'Reset',
                          fill => 'white', interactive => FALSE),
         width => 48, height => 24
       ),
       item(
           layer(
             mark_rule(y => value(0.5), stroke => '#8fbcb4', stroke_width => 3),
             mark_symbol(x => x(frame_number, scale => scale(domain => [0, 100]), axis => FALSE),
                         y => value(0.5), size => 196, stroke_width => 0, filled => TRUE,
                         fill => '#176b63', id => 'thumb', coord => cartesian(inset_x => 7)),
             min_width => 64, preferred_width => 200, height => 24
           ),
           flex_grow => 1
       ),
       text_box(current_frame, measure_over => [888], text_align => 'end'),
       align_items => 'center', padding => 4, gap => 10
     ) AS chart;
END;
