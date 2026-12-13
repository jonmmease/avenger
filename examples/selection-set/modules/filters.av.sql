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
  DECLARE picked ARRAY<STRING>;
  SET picked = ARRAY(
    FROM avenger.events
    |> WHERE type = 'click' AND button = 'left' AND mark_id = 'bars'
    |> SELECT keys.bars.category AS label
    |> WHERE label IS NOT NULL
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

CREATE PUBLIC TOOL range_brush(INOUT sel SELECTION, v FLOAT64 COLUMN)
OPTIONS (focusable = TRUE)
BEGIN
  DECLARE lo FLOAT64;
  DECLARE hi FLOAT64;

  -- Keep the preceding interval until a drag starts on this plot. Discard a
  -- cancelled match so the preceding interval becomes the latest one again.
  SET (lo, hi) = (
    FROM one_row
    |> LEFT JOIN (
      FROM avenger.events
      |> WHERE type IN ('mouse_down', 'mouse_up', 'mouse_cancel', 'double_click')
        OR (type = 'cursor_moved' AND inverted.probe.x IS NOT NULL)
        OR (type = 'key_press' AND key = 'Escape')
      |> MATCH_RECOGNIZE(
        ORDER BY seq
        MEASURES
          MIN(seq) AS began,
          ANY_VALUE(press.inverted.probe.x) AS anchor,
          COALESCE(LAST(release.inverted.probe.x), LAST(move.inverted.probe.x),
                   ANY_VALUE(press.inverted.probe.x)) AS tip,
          COUNT(abort.seq) AS cancelled
        PATTERN (press move* (release | abort)? | clear)
        DEFINE
          press AS type = 'mouse_down' AND button = 'left' AND inverted.probe.x IS NOT NULL,
          move AS type = 'cursor_moved',
          release AS type = 'mouse_up',
          abort AS type IN ('mouse_cancel', 'key_press'),
          clear AS type = 'double_click' AND button = 'left' AND inverted.probe.x IS NOT NULL
      )
      |> WHERE cancelled = 0
      |> ORDER BY began DESC
      |> LIMIT 1
    ) AS drag ON TRUE
    |> SELECT AS STRUCT LEAST(anchor, tip), GREATEST(anchor, tip)
  );
  SET sel = IF(lo IS NOT NULL, v BETWEEN lo AND hi, NULL) OPTIONS (id = 'range');

  FROM (
    FROM one_row |> WHERE FALSE
    |> AGGREGATE mark_symbol(x => 0.0, y => 0.0, interactive => FALSE, id => 'probe') AS probe
  ) CROSS JOIN (
    FROM one_row |> WHERE lo IS NOT NULL
    -- Pass the bounds as columns so each drag update can reuse the mark's plan.
    |> SELECT lo AS band_lo, hi AS band_hi
    |> AGGREGATE mark_rect(
         x => band_lo, x2 => band_hi, y => value(0), y2 => value(1),
         fill => '#467595', fill_opacity => 0.2, interactive => FALSE
       ) AS band
  )
  |> SELECT layer(probe, band);
END;
