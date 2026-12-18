-- These panels share a scale. The labels stay inside their own axes.
FROM UNNEST(['North', 'South']) AS region
CROSS JOIN UNNEST([1, 2, 3, 4]) AS day
|> EXTEND day * IF(region = 'North', 5, 50) AS sales
|> AGGREGATE mark_bar(
     x => day, y => sales, fill => '#176b63',
     controls => [
       item(text_box(CONCAT('Peak ', CAST(MAX(sales) AS STRING))),
            position => 'absolute', position_area => 'center',
            top => 8, left => 8)
     ]
   ) AS panel GROUP BY region
|> AGGREGATE facet_column(panel, region) AS chart
