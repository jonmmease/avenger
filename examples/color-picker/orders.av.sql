IMPORT MODULE avenger.controls.color_picker;

DECLARE ink STRING DEFAULT '#356ad4' WITH STREAM;

FROM UNNEST([72, 90, 64, 82, 55, 76]) AS orders WITH OFFSET AS i
|> EXTEND ['Books', 'Games', 'Home', 'Music', 'Sport', 'Toys'][OFFSET(i)] AS department
|> AGGREGATE mark_bar(
  x => x(department, title => ''),
  y => y(orders, scale => scale(domain => [0, 100]), axis => title('Orders')),
  fill => value(COALESCE(ink, '#94a3b8')),
  controls => [
    color_picker(ink, &ink, title => 'Bar color', alpha => TRUE, clear_label => 'Automatic',
                 orient => 'right', id => 'picker')
  ]
) AS chart;
