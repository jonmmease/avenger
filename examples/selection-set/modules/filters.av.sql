MODULE filters;

CREATE PUBLIC TABLE birds AS (
  FROM UNNEST([1, 2, 3, 4]) AS bird
  |> SELECT bird,
       IF(bird <= 2, 'Adelie', 'Gentoo') AS species,
       IF(bird IN (1, 3), 'Biscoe', 'Dream') AS island,
       3000.0 + 500.0 * bird AS grams,
       IF(bird IN (1, 3), 200.0, 215.0) AS mm
);

CREATE PUBLIC COMPONENT category_picker(INOUT sel SELECTION, category STRING COLUMN)
BEGIN
  DECLARE picked ARRAY<STRING> DEFAULT [];
  CREATE STREAM taps AS (
    FROM avenger.events
    |> WHERE event.type = 'click' AND event.button = 'left' AND event.mark_id = 'bars'
    |> SELECT keys.bars.category AS label
    |> WHERE label IS NOT NULL
  );
  SET picked = ARRAY(
    FROM STREAM_NEW(taps)
    |> UNION ALL (FROM UNNEST(avenger.previous.picked) AS label |> SELECT 0 AS seq, label)
    |> AGGREGATE COUNT(*) AS clicks GROUP BY label
    |> WHERE MOD(clicks, 2) = 1
    |> SELECT label
    |> ORDER BY label
  );
  SET sel = IF(ARRAY_LENGTH(picked) > 0, category IN UNNEST(picked), NULL);

  FROM GROUP ROWS
  |> WHERE category IS NOT NULL
  |> AGGREGATE COUNT(*) AS count GROUP BY category
  |> AGGREGATE mark_bar(
       x => category, y => count, id => 'bars', keys => ['category'],
       fill => value(IF(category IN UNNEST(picked), '#cf572f', '#467595')),
       height => 130
     ) AS chart;
END;

CREATE PUBLIC TOOL range_brush(
  INOUT sel SELECTION, v FLOAT64 COLUMN,
  persistent_handles BOOL DEFAULT FALSE NOT AGGREGATE
)
OPTIONS (focusable = TRUE)
BEGIN
  DECLARE lo FLOAT64;
  DECLARE hi FLOAT64;
  DECLARE dragging BOOL;
  DECLARE hovered BOOL;

  DECLARE brush STRUCT<a FLOAT64, b FLOAT64, held BOOL, anchor FLOAT64, origin FLOAT64,
      part STRING, old_a FLOAT64, old_b FLOAT64, xmin FLOAT64, xmax FLOAT64, tip FLOAT64, moved BOOL>;

  CREATE STREAM pulls AS (
    FROM avenger.events
    |> WHERE (event.type IN ('mouse_down', 'mouse_up') AND event.button = 'left')
        OR (event.type = 'cursor_moved' AND inverted.probe.x IS NOT NULL)
        OR event.type = 'mouse_cancel' OR (event.type = 'key_press' AND event.key = 'Escape')
    |> SELECT event.type AS type,
      CASE WHEN event.type IN ('mouse_down', 'mouse_up', 'cursor_moved') THEN event.mark_id ELSE CAST(NULL AS STRING) END AS part,
      CASE WHEN event.type IN ('mouse_down', 'mouse_up', 'cursor_moved') THEN event.px ELSE CAST(NULL AS FLOAT64) END AS px,
      inverted.probe.x AS x_pos,
      domain.probe.x[SAFE_OFFSET(0)] AS xmin, domain.probe.x[SAFE_OFFSET(1)] AS xmax
    |> MATCH_RECOGNIZE(
      MEASURES CLASSIFIER() AS phase ALL ROWS PER MATCH
      PATTERN (press motion* (release | abort)?)
      DEFINE press AS type = 'mouse_down' AND x_pos IS NOT NULL,
        motion AS type = 'cursor_moved', release AS type = 'mouse_up',
        abort AS type IN ('mouse_cancel', 'key_press')
    )
  );
  CREATE STREAM commands AS (
    FROM avenger.events
    |> WHERE event.type = 'reload'
        OR (event.type = 'double_click' AND event.button = 'left' AND inverted.probe.x IS NOT NULL)
    |> SELECT IF(event.type = 'reload', 'reload', 'clear') AS phase
  );
  CREATE STREAM changes AS (FROM STREAM_MERGE(pulls, commands));

  -- Keep the committed bounds through a draft. Crossing the threshold
  -- once counts as a drag even if the pointer returns to the press.
  SET brush = STREAM_REDUCE(
    changes,
    avenger.previous.brush,
    (s, e) -> CASE
      WHEN e.phase = 'clear' THEN NULL
      WHEN e.phase = 'reload' THEN REPLACE_FIELDS(s, FALSE AS held)
      WHEN e.phase = 'press' THEN STRUCT(s.a, s.b, TRUE, e.x_pos, e.px,
          e.part, s.a, s.b, e.xmin, e.xmax, e.x_pos, FALSE)
      WHEN e.phase = 'abort' THEN REPLACE_FIELDS(s, s.old_a AS a, s.old_b AS b, FALSE AS held)
      WHEN e.phase = 'release' AND NOT s.moved AND ABS(e.px - s.origin) <= 4 THEN NULL
      WHEN NOT s.moved AND ABS(e.px - s.origin) <= 4 THEN s
      ELSE REPLACE_FIELDS(s, e.phase != 'release' AS held, TRUE AS moved,
        IFNULL(e.x_pos, s.tip) AS tip,
        IF(s.part = 'probe',
          s.old_a + GREATEST(s.xmin - s.old_a, LEAST(IFNULL(e.x_pos, s.tip) - s.anchor, s.xmax - s.old_b)),
          LEAST(IF(s.part = 'edge', IF(s.anchor - s.old_a < s.old_b - s.anchor, s.old_b, s.old_a),
            s.anchor), IFNULL(e.x_pos, s.tip))) AS a,
        IF(s.part = 'probe',
          s.old_b + GREATEST(s.xmin - s.old_a, LEAST(IFNULL(e.x_pos, s.tip) - s.anchor, s.xmax - s.old_b)),
          GREATEST(IF(s.part = 'edge', IF(s.anchor - s.old_a < s.old_b - s.anchor, s.old_b, s.old_a),
            s.anchor), IFNULL(e.x_pos, s.tip))) AS b)
    END
  );
  SET (lo, hi, dragging) = STRUCT(brush.a, brush.b, IFNULL(brush.held AND brush.moved, FALSE));
  SET sel = IF(lo IS NOT NULL, v BETWEEN lo AND hi, NULL) OPTIONS (id = 'range');

  CREATE STREAM hover_changes AS (
    FROM avenger.events
    |> WHERE event.type IN ('cursor_moved', 'cursor_left', 'mouse_up', 'reload')
    |> SELECT event.type AS type,
      IF(event.type IN ('cursor_moved', 'mouse_up'), IFNULL(event.mark_id IN ('probe', 'edge'), FALSE), FALSE) AS over_handle
    |> MATCH_RECOGNIZE(
      ALL ROWS PER MATCH PATTERN (changed)
      DEFINE changed AS type = 'reload' OR over_handle != IFNULL(PREV(over_handle), FALSE)
    )
  );
  SET hovered = STREAM_REDUCE(
    hover_changes,
    avenger.previous.hovered,
    (_, e) -> e.over_handle
  );

  -- The band supplies the host x scale even before it has any rows.
  -- Each visible line has a wider invisible target for grabbing the edge.
  FROM UNNEST([FALSE, TRUE]) AS upper_edge
  |> WHERE lo IS NOT NULL
  |> SELECT lo AS band_lo, hi AS band_hi, IF(upper_edge, hi, lo) AS edge_x,
       upper_edge, persistent_handles OR dragging OR hovered AS handles
  |> AGGREGATE layer(
       mark_rect(
         x => band_lo, x2 => band_hi, y => value(0), y2 => value(1),
         fill => '#296bd9', fill_opacity => 0.12, id => 'probe', keys => ['band_lo', 'band_hi']
         WHERE NOT upper_edge),
       mark_rule(
         x => edge_x, y => value(0), y2 => value(1),
         stroke => '#296bd9', stroke_width => 1, interactive => FALSE),
       mark_symbol(
         x => edge_x, y => value(0.5), shape => 'square', size => 36,
         fill => 'white', stroke => '#296bd9', stroke_width => 1, interactive => FALSE
         WHERE handles),
       mark_rule(
         x => edge_x, y => value(0), y2 => value(1),
         stroke_width => 10, opacity => 0, id => 'edge', keys => ['band_lo', 'band_hi'])
     ) AS chart;
END;
