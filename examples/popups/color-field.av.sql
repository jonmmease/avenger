-- Tab to a palette or the field. Arrows move the cursor in two dimensions.
DECLARE hue INT64 DEFAULT 210;
DECLARE saturation INT64 DEFAULT 60;
DECLARE brightness INT64 DEFAULT 80;

CREATE COMPONENT palette(INOUT degrees INT64)
OPTIONS (focusable = TRUE, activation_keys = ['ArrowLeft','ArrowRight','ArrowUp','ArrowDown'])
BEGIN
  CREATE EVENT STREAM choices AS (
    FROM avenger.events
    |> WHERE type = 'key_press' OR (type = 'click' AND mark_id = 'chips')
    |> SELECT key, keys.chips.angle AS angle
  );
  SET degrees = ARRAY(
    FROM NEW_EVENTS(choices) |> ORDER BY seq |> SELECT STRUCT(key, angle)
  ).ARRAY_REDUCE(degrees, (h, e) -> IFNULL(e.angle,
    MOD(h + CASE e.key WHEN 'ArrowLeft' THEN 330 WHEN 'ArrowRight' THEN 30
             WHEN 'ArrowUp' THEN 180 WHEN 'ArrowDown' THEN 180 ELSE 0 END, 360)));

  FROM UNNEST(GENERATE_ARRAY(0, 330, 30)) AS angle
  |> EXTEND MOD(DIV(angle,30),6) * 40 AS x0, DIV(angle,180) * 32 AS y0
  |> AGGREGATE mark_canvas_rect(
       x => x0 + 2, y => y0 + 2, width => 36, height => 28, corner_radius => 4,
       fill => value(COLOR_FROM_HSV(angle,0.8,0.95)),
       stroke => value(IF(angle = degrees, '#111827', 'transparent')), stroke_width => 3,
       id => 'chips', keys => ['angle'], interactive => TRUE,
       coord => canvas(view_box => [240,64])
     ) AS chart;
END;

CREATE COMPONENT plane(INOUT sat INT64, INOUT val INT64, angle INT64 NOT AGGREGATE)
OPTIONS (focusable = TRUE, activation_keys = ['ArrowLeft','ArrowRight','ArrowUp','ArrowDown'])
BEGIN
  DECLARE dragging BOOL DEFAULT FALSE;
  CREATE EVENT STREAM changes AS (
    FROM avenger.events
    |> WHERE (type = 'mouse_down' AND mark_id = 'field' AND button = 'left')
          OR type IN ('cursor_moved','mouse_up','mouse_cancel','blur','key_press')
    |> SELECT type, key, inverted.field.x AS px, inverted.field.y AS py
  );

  SET (sat, val, dragging) = ARRAY(
    FROM NEW_EVENTS(changes) |> ORDER BY seq |> SELECT STRUCT(type,key,px,py)
  ).ARRAY_REDUCE(STRUCT(sat AS x, val AS y, dragging AS held), (s,e) -> CASE
    WHEN e.type IN ('blur','mouse_up','mouse_cancel') THEN REPLACE_FIELDS(s,FALSE AS held)
    WHEN e.type = 'key_press' THEN STRUCT(
      GREATEST(0, LEAST(100, s.x + CASE e.key WHEN 'ArrowRight' THEN 1 WHEN 'ArrowLeft' THEN -1 ELSE 0 END)),
      GREATEST(0, LEAST(100, s.y + CASE e.key WHEN 'ArrowUp' THEN 1 WHEN 'ArrowDown' THEN -1 ELSE 0 END)), FALSE)
    WHEN (s.held OR e.type = 'mouse_down') AND e.px IS NOT NULL THEN STRUCT(
      CAST(GREATEST(0, LEAST(100, e.px / 2.4)) AS INT64),
      CAST(GREATEST(0, LEAST(100, 100 - e.py / 1.2)) AS INT64), TRUE)
    ELSE s END);

  -- Saturation by column and a translucent black veil by row.
  FROM UNNEST(GENERATE_ARRAY(0,239)) AS i
  |> AGGREGATE layer(
      mark_canvas_rect(x => i, y => 0, width => 1, height => 120,
        fill => value(COLOR_FROM_HSV(angle,i/239.0,1)), interactive => FALSE,
        coord => canvas(view_box => [240,120])),
      mark_canvas_rect(x => 0, y => i, width => 240, height => 1,
        fill => value(COLOR_FROM_HSV(0,0,0,i/119.0)), interactive => FALSE WHERE i < 120),
      mark_canvas_rect(x => 0, y => 0, width => 240, height => 120,
        fill => 'transparent', interactive => TRUE, id => 'field' WHERE i = 0),
      mark_canvas_symbol(x => sat*2.4, y => (100-val)*1.2, size => 85,
        fill => 'transparent', stroke => 'white', stroke_width => 2, interactive => FALSE WHERE i = 0)
  ) AS chart;
END;

FROM one_row
|> SELECT layout(
     item(palette(&hue, id => 'presets'), min_width => 240),
     item(plane(&saturation, &brightness, hue, id => 'plane'), min_width => 240),
     text_box(FORMAT('%d°   %d%%   %d%%    %s', hue, saturation, brightness,
       COLOR_FROM_HSV(hue, saturation/100.0, brightness/100.0))),
     gap => 8, padding => 10, flex_direction => 'column', align_items => 'start'
   ) AS chart;
