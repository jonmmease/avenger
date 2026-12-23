-- Drag the rail to change the highlighted frame. Press Home or End to jump.
IMPORT MODULE transport.player;
DECLARE frame INT64 DEFAULT 35 WITH STREAM;

FROM UNNEST(GENERATE_ARRAY(0, 100)) AS n
|> AGGREGATE mark_bar(
     x => x(n, axis => title('Frame')),
     y => y(2 + COS(n / 8.0), scale => scale(domain => [0, 4]), axis => title('Signal')),
     fill => value(IF(n <= frame, '#176b63', '#c6e2dc')),
     controls => [item(player(frame, &frame, id => 'player'), classes => ['transport'])]
   ) AS chart;
