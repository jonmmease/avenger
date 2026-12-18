IMPORT MODULE activity.*;

DECLARE team STRING DEFAULT 'blue';

FROM UNNEST(
    [
        STRUCT('blue' AS squad, TIMESTAMP '2026-01-01 10:00:00+00' AS stamp),
        STRUCT('blue' AS squad, TIMESTAMP '2026-01-01 14:00:00+00' AS stamp),
        STRUCT('red' AS squad, TIMESTAMP '2026-01-01 15:00:00+00' AS stamp),
        STRUCT('blue' AS squad, TIMESTAMP '2026-01-02 11:00:00+00' AS stamp),
    ],
) AS event_row
|> SELECT event_row.squad AS squad, event_row.stamp AS stamp
|> CALL for_keys(squad, [team])
|> CALL daily_counts(stamp)
|> AGGREGATE mark_bar(x => day, y => n) AS chart;
