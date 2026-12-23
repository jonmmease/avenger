IMPORT MODULE avenger.controls.color_picker;

DECLARE brand STRING DEFAULT 'teal' WITH STREAM;

FROM one_row
|> SELECT layout(
  color_picker(brand, &brand, title => 'Brand color', allow_custom => FALSE,
    palette => ['#1e293b', 'teal', '#0284c7', '#4f46e5', '#db2777'], id => 'brand_color'),
  text_box(CONCAT('Stored value  ', brand), syntax => 'plain'),
  flex_direction => 'column', align_items => 'start', padding => 16, gap => 12
) AS chart;
