-- One large target per plot makes the host's hit testing unambiguous.
CREATE COMPONENT slider(v FLOAT64 COLUMN)
OPTIONS (focusable = TRUE)
BEGIN
  DECLARE hovered STRING DEFAULT '';
  DECLARE seen STRING DEFAULT 'none';
  CREATE STREAM moves AS (
    FROM avenger.events
    |> WHERE event.type IN ('cursor_moved', 'cursor_left')
    |> SELECT event.type AS type, IF(event.type = 'cursor_moved', event.mark_id, CAST(NULL AS STRING)) AS mark_id
  );
  SET hovered = IFNULL((
    FROM STREAM_NEW(moves)
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT IF(type = 'cursor_moved', IFNULL(mark_id, ''), '')
  ), avenger.previous.hovered);

  CREATE STREAM presses AS (
    FROM avenger.events
    |> WHERE event.type = 'key_press'
    |> SELECT event.focused AS mark_id, inverted.thumb.x AS value_at_press
  );
  SET seen = IFNULL((
    FROM STREAM_NEW(presses)
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT CONCAT(IFNULL(mark_id, 'missing'), ' ',
                     IFNULL(CAST(value_at_press AS STRING), 'missing'))
  ), avenger.previous.seen);

  FROM GROUP ROWS
  |> AGGREGATE mark_symbol(
    x => x(v, scale => scale(domain => [0,10])),
    y => y(v, scale => scale(domain => [0,10])),
    size => value(1600), fill => value(IF(hovered = 'thumb', '#cc3311','#007799')),
    id => 'thumb', width => 180, height => 140
  ) AS chart;
END;

FROM UNNEST(['A','B']) AS side CROSS JOIN UNNEST([5.0]) AS val
|> AGGREGATE slider(val, id => 'player') AS chart GROUP BY side
|> AGGREGATE facet_wrap(chart, side, id => 'sides') AS chart;
