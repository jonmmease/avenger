IMPORT MODULE avenger.controls.*;

DECLARE search STRING DEFAULT '';
DECLARE guess STRING DEFAULT '';
DECLARE attempts INT64;

FROM UNNEST(['Arrival', 'The Apartment', 'Spirited Away', 'Moonlight']) AS movie
|> WHERE STRPOS(LOWER(movie), LOWER(search)) > 0
|> AGGREGATE vconcat(
    text_input(&search, title => 'Live filter', width => 340, placeholder => 'Type part of a title'),
    mark_text(x => value(0.5), y => value(0.5),
              text => COALESCE(STRING_AGG(movie, ' · ' ORDER BY movie), 'No matches'),
              width => 340, height => 44),
    text_input(&guess, title => 'Guess', width => 340, placeholder => 'Press Enter to submit',
               submissions => &attempts, update => 'submit', clear_on_submit => TRUE),
    mark_text(x => value(0.5), y => value(0.5),
              text => CONCAT('Guess ', CAST(attempts AS STRING), '   ', guess),
              width => 340, height => 44)
) AS chart
