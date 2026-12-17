-- One large target per plot makes the host's hit testing unambiguous.
CREATE COMPONENT slider(v FLOAT64 COLUMN)
OPTIONS (focusable = TRUE)
BEGIN
  DECLARE hovered STRING DEFAULT '';
  SET hovered = IFNULL((
    FROM avenger.events
    |> WHERE type IN ('cursor_moved', 'cursor_left')
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT IF(type = 'cursor_moved', IFNULL(mark_id, ''), '')
  ), '');

  DECLARE seen STRING DEFAULT '';
  SET seen = IFNULL((
    FROM avenger.events
    |> WHERE type = 'key_press'
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT CONCAT(IFNULL(mark_id, 'missing'), ' ',
                     IFNULL(CAST(inverted.thumb.x AS STRING), 'missing'))
  ), 'none');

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
