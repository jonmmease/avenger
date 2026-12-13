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

  -- The band and its edges carry the bounds at the start of the drag.
  -- Keep those keys from the press even when the pointer leaves the band.
  SET (lo, hi, dragging) = (
    FROM one_row
    |> LEFT JOIN (
      FROM avenger.events
      |> WHERE (type IN ('mouse_down', 'mouse_up', 'double_click') AND button = 'left')
        OR (type = 'cursor_moved' AND inverted.probe.x IS NOT NULL)
        OR type = 'mouse_cancel' OR (type = 'key_press' AND key = 'Escape')
      |> EXTEND
          COALESCE(keys.probe.band_lo, keys.edge.band_lo) AS old_lo,
          COALESCE(keys.probe.band_hi, keys.edge.band_hi) AS old_hi,
          domain.probe.x[SAFE_OFFSET(0)] AS xmin,
          domain.probe.x[SAFE_OFFSET(1)] AS xmax
      |> MATCH_RECOGNIZE(
        ORDER BY seq
        MEASURES
          MIN(seq) AS began,
          ANY_VALUE(press.mark_id) AS part,
          ANY_VALUE(press.old_lo) AS start_lo, ANY_VALUE(press.old_hi) AS start_hi,
          ANY_VALUE(press.xmin) AS domain_lo, ANY_VALUE(press.xmax) AS domain_hi,
          ANY_VALUE(press.inverted.probe.x) AS anchor,
          COALESCE(LAST(release.inverted.probe.x), LAST(move.inverted.probe.x)) AS tip,
          -- Once the pointer travels more than four pixels, returning to
          -- the press still ends a drag, not a click.
          GREATEST(MAX(px) - ANY_VALUE(press.px), ANY_VALUE(press.px) - MIN(px)) > 4 AS moved,
          COUNT(release.seq) + COUNT(clear.seq) > 0 AS finished,
          COUNT(abort.seq) AS cancelled
        PATTERN (press move* (release | abort)? | clear)
        DEFINE
          press AS type = 'mouse_down' AND inverted.probe.x IS NOT NULL,
          move AS type = 'cursor_moved',
          release AS type = 'mouse_up',
          abort AS type IN ('mouse_cancel', 'key_press'),
          clear AS type = 'double_click' AND inverted.probe.x IS NOT NULL
      )
      -- A press or cancellation leaves the previous interval in place.
      |> WHERE cancelled = 0 AND (moved OR finished)
      |> ORDER BY began DESC
      |> LIMIT 1
    ) AS drag ON TRUE
    -- A move preserves the width. A resize fixes the farther edge.
    |> EXTEND
        GREATEST(domain_lo - start_lo, LEAST(tip - anchor, domain_hi - start_hi)) AS delta,
        IF(part = 'edge', IF(anchor - start_lo < start_hi - anchor, start_hi, start_lo), anchor) AS fixed
    |> SELECT AS STRUCT
        IF(moved, IF(part = 'probe', start_lo + delta, LEAST(fixed, tip)), NULL),
        IF(moved, IF(part = 'probe', start_hi + delta, GREATEST(fixed, tip)), NULL),
        IFNULL(NOT finished, FALSE)
  );
  SET sel = IF(lo IS NOT NULL, v BETWEEN lo AND hi, NULL) OPTIONS (id = 'range');

  SET hovered = IFNULL((
    FROM avenger.events
    |> WHERE type IN ('cursor_moved', 'cursor_left', 'mouse_up')
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT mark_id IN ('probe', 'edge')
  ), FALSE);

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
