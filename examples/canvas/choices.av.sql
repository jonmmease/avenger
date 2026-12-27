-- Click the square, label or space between them to toggle a choice.
DECLARE checked ARRAY<STRING> DEFAULT [];
CREATE STREAM taps AS (
  FROM avenger.events
  |> WHERE event.type = 'click' AND event.mark_id = 'choice'
  |> SELECT keys.choice.item_id AS item
);

SET checked = ARRAY(
  FROM STREAM_NEW(taps)
  |> UNION ALL (FROM UNNEST(avenger.previous.checked) AS item |> SELECT 0 AS seq, item)
  |> AGGREGATE COUNT(*) AS clicks GROUP BY item
  |> WHERE MOD(clicks, 2) = 1
  |> SELECT item
  |> ORDER BY item
);

FROM UNNEST(['Apples', 'Blood oranges', 'Cherries', 'Dragon fruit', 'Elderberries']) AS item_id
|> AGGREGATE layout(
     mark_canvas_rect(
       x => 1, y => 1, width => 12, height => 12, corner_radius => 2,
       stroke => '#196a68', interactive => FALSE,
       fill => value(IF(item_id IN UNNEST(checked), '#196a68', 'transparent')),
       coord => canvas(view_box => [14, 14])
     ),
     text_box(item_id, font_size => 14),
     align_items => 'center', gap => 6, padding => 4, id => 'choice', keys => ['item_id'], interactive => TRUE
   ) AS item GROUP BY item_id
|> AGGREGATE layout_agg(item, flex_wrap => 'wrap', gap => 6, padding => 8 ORDER BY item_id) AS chart;
