IMPORT MODULE avenger.controls.dropdown;

DECLARE airport INT64 DEFAULT 2 WITH STREAM;

FROM UNNEST([
  STRUCT(1 AS code, 'East' AS region, 'Boston' AS city, FALSE AS closed),
  STRUCT(2 AS code, 'East' AS region, 'New York' AS city, FALSE AS closed),
  STRUCT(3 AS code, 'West' AS region, 'Portland' AS city, TRUE AS closed),
  STRUCT(4 AS code, 'West' AS region, 'Seattle' AS city, FALSE AS closed)
])
|> AGGREGATE layout(
  dropdown(airport, &airport, code, label => city, group_label => region, option_disabled => closed,
           title => 'Destination', clear_label => 'All airports', id => 'destination'),
  text_box(CONCAT('Airport ID: ', COALESCE(CAST(airport AS STRING), 'none'))),
  flex_direction => 'column', gap => 12, padding => 16
) AS chart
