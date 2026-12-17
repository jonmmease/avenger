MODULE transport;

-- A rail for frames 0 through 100. Reset with the button or the Home key.
CREATE PUBLIC COMPONENT player(INOUT current_frame INT64)
OPTIONS (focusable = TRUE)
BEGIN
  CREATE EVENT STREAM drag AS (
    FROM avenger.events
    |> WHERE type IN ('mouse_down', 'mouse_up', 'mouse_cancel', 'cursor_moved')
    |> EXTEND inverted.thumb.x AS pointed
    |> MATCH_RECOGNIZE(
         ALL ROWS PER MATCH
         PATTERN (press motion* finish?)
         DEFINE
           press AS type = 'mouse_down' AND button = 'left' AND pointed IS NOT NULL,
           motion AS type = 'cursor_moved',
           finish AS type IN ('mouse_up', 'mouse_cancel')
       )
    |> WHERE type IN ('mouse_down', 'cursor_moved') AND pointed IS NOT NULL
    |> SELECT CAST(ROUND(pointed) AS INT64) AS next_frame
  );

  CREATE EVENT STREAM jumps AS (
    FROM avenger.events
    |> WHERE (type = 'click' AND mark_id = 'reset')
          OR (type = 'key_press' AND key IN ('Home', 'End'))
    |> SELECT IF(key = 'End', 100, 0) AS next_frame
  );

  CREATE EVENT STREAM actions AS (FROM MERGE_EVENTS(drag, jumps));

  SET current_frame = IFNULL((
    FROM NEW_EVENTS(actions)
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT next_frame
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
