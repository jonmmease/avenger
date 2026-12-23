IMPORT MODULE avenger.controls.*;
DECLARE labels BOOL DEFAULT FALSE WITH STREAM;
DECLARE prefix STRING DEFAULT '' WITH STREAM;
DECLARE chart_title STRING DEFAULT '' WITH STREAM;
DECLARE adjustment INT64 DEFAULT 0 WITH STREAM;

CREATE COMPONENT settings(
  visible BOOL NOT AGGREGATE,
  OUT on_visible STREAM (value BOOL),
  caption STRING NOT AGGREGATE,
  OUT on_caption STREAM (value STRING),
  count INT64 NOT AGGREGATE,
  OUT on_count STREAM (value INT64)
)
BEGIN
  CREATE STREAM deltas (value INT64);

  INSERT INTO on_count
  FROM STREAM_NEW(deltas)
  |> AGGREGATE SUM(value) AS delta
  |> WHERE delta != 0
  |> SELECT avenger.previous.count + delta AS value;

  FROM one_row
  |> SELECT popup(
       text_box('Settings'),
       layout(
         checkbox(visible, &on_visible, label => 'Show labels'),
         text_input(caption, &on_caption, title => 'Label prefix'),
         button('Add one per day', &deltas, value => 1, id => 'add'),
         button('Subtract one per day', &deltas, value => -1, id => 'subtract'),
         flex_direction => 'column', gap => 8, padding => 12
       ),
       id => 'menu'
     ) AS chart;
END;

FROM UNNEST([12, 8, 16, 21, 14]) AS orders WITH OFFSET AS i
|> EXTEND FORMAT('Day %d', i + 1) AS day, orders + adjustment AS total
|> AGGREGATE layout(
     settings(labels, &labels, prefix, &prefix, adjustment, &adjustment, id => 'settings'),
     text_input(chart_title, &chart_title, title => 'Chart title', placeholder => 'Orders'),
     text_box(IF(chart_title = '', 'Orders', chart_title), font_size => 16),
     layer(
       mark_bar(x => day, y => total, fill => '#287c78'),
       mark_text(x => day, y => total, text => IF(labels, FORMAT('%s%d', prefix, total), ''), baseline => 'bottom'),
       width => 300, height => 140
     ),
     flex_direction => 'column', align_items => 'start', gap => 8
   ) AS chart;
