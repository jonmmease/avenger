IMPORT MODULE transport.player;
DECLARE frame INT64 DEFAULT 35;

FROM one_row |> SELECT player(&frame, id => 'player') AS chart;
