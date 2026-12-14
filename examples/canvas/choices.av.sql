-- Click the square, label or space between them to toggle a choice.
DECLARE checked ARRAY<STRING>;
SET checked = ARRAY(
  FROM avenger.events
  |> WHERE type = 'click' AND mark_id = 'choice'
  |> SELECT keys.choice.item_id AS item
  |> AGGREGATE COUNT(*) AS clicks GROUP BY item
  |> WHERE MOD(clicks, 2) = 1
  |> SELECT item
  |> ORDER BY item
);

FROM UNNEST(['Apples', 'Blood oranges', 'Cherries', 'Dragon fruit', 'Elderberries']) AS item_id
|> AGGREGATE hstack(
     layer(
       mark_canvas_rect(
         x => 1, y => 1, width => 12, height => 12, corner_radius => 2,
         stroke => '#196a68', interactive => FALSE,
         fill => value(IF(item_id IN UNNEST(checked), '#196a68', 'transparent'))
       ),
       width => 14, height => 14
     ),
     text_box(item_id, font_size => 14),
     padding => 4, id => 'choice', keys => ['item_id'], interactive => TRUE
   ) AS item GROUP BY item_id
|> AGGREGATE flow_agg(item, padding => 8 ORDER BY item_id) AS chart;
