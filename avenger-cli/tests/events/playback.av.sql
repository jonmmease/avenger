IMPORT MODULE avenger.controls;
DECLARE yr FLOAT64 DEFAULT 10;
FROM UNNEST([10.0, 30.0]) AS col_yr
|> AGGREGATE controls.playback(&yr, col_yr, domain => [10.0, 30.0], step => 5, every => 200, loop => TRUE, id => 'play') AS chart
