IMPORT MODULE avenger.controls.*;

DECLARE search STRING DEFAULT '' WITH STREAM;
DECLARE guess STRING DEFAULT '' WITH STREAM;
DECLARE attempts INT64 DEFAULT 0;

CREATE STREAM guess_submits (value STRING);

INSERT INTO guess
FROM STREAM_NEW(guess_submits)
|> SELECT value;

SET attempts = avenger.previous.attempts + (
    FROM STREAM_NEW(guess_submits)
    |> AGGREGATE COUNT(*)
);

FROM UNNEST(['Arrival', 'The Apartment', 'Spirited Away', 'Moonlight']) AS movie
|> WHERE STRPOS(LOWER(movie), LOWER(search)) > 0
|> AGGREGATE vconcat(
    text_input(search, &search, title => 'Live filter', placeholder => 'Type part of a title'),
    mark_text(x => value(0.5), y => value(0.5),
              text => COALESCE(STRING_AGG(movie, ' · ' ORDER BY movie), 'No matches'),
              width => 340, height => 44),
    text_input(value => guess, on_submit => &guess_submits, title => 'Guess',
               placeholder => 'Press Enter to submit', update => 'submit', clear_on_submit => TRUE),
    mark_text(x => value(0.5), y => value(0.5),
              text => CONCAT('Guess ', CAST(attempts AS STRING), '   ', guess),
              width => 340, height => 44)
) AS chart
