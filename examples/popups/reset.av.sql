IMPORT MODULE avenger.controls.text_input;
DECLARE draft STRING DEFAULT 'Orders' WITH STREAM;

INSERT INTO draft
FROM STREAM_NEW(avenger.events)
|> WHERE type = 'activate' AND mark_id = 'reset'
|> SELECT 'Orders';

FROM one_row
|> SELECT layout(
     text_input(draft, &draft, title => 'Chart title', id => 'caption'),
     button(text_box('Reset'), id => 'reset'),
     text_box(draft, syntax => 'plain'),
     flex_direction => 'column', align_items => 'start', gap => 8
   ) AS chart;
