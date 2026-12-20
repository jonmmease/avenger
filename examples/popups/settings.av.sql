IMPORT MODULE avenger.controls.*;
DECLARE labels BOOL DEFAULT FALSE;
DECLARE prefix STRING DEFAULT '';
DECLARE chart_title STRING DEFAULT '';
DECLARE adjustment INT64 DEFAULT 0;

CREATE COMPONENT settings(INOUT visible BOOL, INOUT caption STRING, INOUT count INT64)
BEGIN
  SET count = count + (
    FROM NEW_EVENTS(avenger.events)
    |> WHERE type = 'activate'
    |> AGGREGATE COUNTIF(mark_id = 'add') - COUNTIF(mark_id = 'subtract')
  );

  FROM one_row
  |> SELECT popup(
       text_box('Settings'),
       layout(
         checkbox(&visible, label => 'Show labels'),
         text_input(&caption, title => 'Label prefix'),
         button(text_box('Add one per day'), id => 'add'),
         button(text_box('Subtract one per day'), id => 'subtract'),
         flex_direction => 'column', gap => 8, padding => 12
       ),
       id => 'menu'
     ) AS chart;
END;

FROM UNNEST([12, 8, 16, 21, 14]) AS orders WITH OFFSET AS i
|> EXTEND FORMAT('Day %d', i + 1) AS day, orders + adjustment AS total
|> AGGREGATE layout(
     settings(&labels, &prefix, &adjustment, id => 'settings'),
     text_input(&chart_title, title => 'Chart title', placeholder => 'Orders'),
     text_box(IF(chart_title = '', 'Orders', chart_title), font_size => 16),
     layer(
       mark_bar(x => day, y => total, fill => '#287c78'),
       mark_text(x => day, y => total, text => IF(labels, FORMAT('%s%d', prefix, total), ''), baseline => 'bottom'),
       width => 300, height => 140
     ),
     flex_direction => 'column', align_items => 'start', gap => 8
   ) AS chart;
