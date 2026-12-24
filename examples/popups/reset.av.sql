IMPORT MODULE avenger.controls.button;
IMPORT MODULE avenger.controls.text_input;
DECLARE draft STRING DEFAULT 'Orders' WITH STREAM;

FROM one_row
|> SELECT layout(
     text_input(draft, &draft, title => 'Chart title', id => 'caption'),
     button('Reset', &draft, value => 'Orders', id => 'reset'),
     text_box(draft, syntax => 'plain'),
     flex_direction => 'column', align_items => 'start', gap => 8
   ) AS chart;
