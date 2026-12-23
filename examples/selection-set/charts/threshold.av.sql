IMPORT MODULE avenger.controls.slider;
DECLARE minimum INT64 DEFAULT 3 WITH STREAM;
DECLARE picked SELECTION;

FROM UNNEST([1, 2, 3, 4, 5]) AS score
|> AGGREGATE mark_symbol(
     x => score, y => score * score,
     opacity => IF(picked, value(1.0), value(0.15)),
     controls => [
       slider(minimum, &minimum, domain => [0, 6], step => 1, title => 'Minimum score')
     ]
   ) AS chart;

SET picked = IF(minimum > 0, score >= minimum, NULL) OPTIONS (id = 'cutoff');
