DECLARE draft STRING DEFAULT 'Orders';

CREATE EVENT STREAM edits AS (
  FROM avenger.events
  |> WHERE (type = 'input' AND mark_id = 'caption')
         OR (type = 'activate' AND mark_id = 'reset')
  |> SELECT IF(mark_id = 'reset', 'Orders', keys.caption.text) AS caption
);

SET draft = COALESCE((
  FROM NEW_EVENTS(edits) |> ORDER BY seq DESC |> LIMIT 1 |> SELECT caption
), draft);

FROM one_row
|> SELECT layout(
     layout(
       text_box('Chart title', syntax => 'plain'),
       text_field(draft, id => 'caption'),
       flex_direction => 'column', gap => 4
     ),
     button(text_box('Reset'), id => 'reset'),
     text_box(draft, syntax => 'plain'),
     flex_direction => 'column', align_items => 'start', gap => 8
   ) AS chart;
