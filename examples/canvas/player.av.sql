IMPORT MODULE transport.player;
DECLARE frame INT64 DEFAULT 35 WITH STREAM;

FROM one_row |> SELECT player(frame, &frame, id => 'player') AS chart;
