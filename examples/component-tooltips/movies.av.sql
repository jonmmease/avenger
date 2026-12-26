IMPORT MODULE avenger.tools.*;

IMPORT MODULE tables.movies;

CREATE COMPONENT genre_details(g STRING NOT AGGREGATE)
BEGIN
  FROM movies
  |> WHERE genre = g
  |> AGGREGATE
       COUNT(*) AS films,
       AVG(rotten_tomatoes_rating) AS avg_rt,
       AVG(imdb_rating) AS avg_imdb
  |> SELECT layout(
       layout(
         text_box(g, classes => ['tip-name']),
         text_box(
           FORMAT('%d films · RT %.0f%% · IMDb %.1f', films, avg_rt, avg_imdb),
           classes => ['tip-sub']
         ),
         classes => ['tip-meta']
       ),
       layout(
         layout(
           (FROM movies
            |> WHERE genre = g
            |> AGGREGATE mark_text(
                 text => FORMAT('Mean %.0f%%', AVG(rotten_tomatoes_rating)),
                 x => x(GREATEST(14, LEAST(86, AVG(rotten_tomatoes_rating))), scale => scale(domain => [0, 100]), axis => FALSE),
                 y => value(0.15),
                 align => 'center',
                 baseline => 'bottom',
                 fill => '#d94848',
                 size => 11,
                 font_weight => 'bold'
               )),
           classes => ['tip-mean-track']
         ),
         layout(
           layer(
             (FROM movies
              |> WHERE genre = g
              |> SELECT LEAST(90, FLOOR(rotten_tomatoes_rating / 10) * 10) AS rt_bin
              |> AGGREGATE mark_bar(
                   x => x(rt_bin, scale => scale(domain => [0, 100]), axis => FALSE),
                   x2 => rt_bin + 10,
                   y => y(COUNT(*), axis => FALSE),
                   fill => value('#4873ab')
                 )),
             (FROM movies
              |> WHERE genre = g
              |> AGGREGATE mark_rule(
                   x => x(AVG(rotten_tomatoes_rating), scale => scale(domain => [0, 100]), axis => FALSE),
                   stroke => '#d94848',
                   stroke_width => 2
                 ))
           ),
           classes => ['tip-hist']
         ),
         classes => ['tip-hist-group']
       ),
       layout(
         text_box('0%', classes => ['tip-axis']),
         text_box('100%', classes => ['tip-axis']),
         classes => ['tip-axis-row']
       ),
       text_box('Top 3 Ratings', classes => ['tip-section']),
       text_box(
         (FROM movies
          |> WHERE genre = g
          |> ORDER BY rotten_tomatoes_rating DESC, imdb_rating DESC
          |> LIMIT 3
          |> AGGREGATE STRING_AGG(FORMAT('%s (%d) · %d%%', title, CAST(year AS INT64), CAST(rotten_tomatoes_rating AS INT64)), '\n')),
         syntax => 'plain_lines',
         classes => ['tip-films']
       ),
       classes => ['tip-card']
     ) AS chart;
END;

FROM movies
|> AGGREGATE COUNT(*) AS films, AVG(rotten_tomatoes_rating) AS avg_rt GROUP BY genre
|> WHERE films >= 10
|> AGGREGATE mark_bar(
     x => x(avg_rt, title => 'Mean Rotten Tomatoes score (%)', scale => scale(domain => [0, 100])),
     y => y(genre, title => ''),
     fill => value('#4873ab'),
     width => 720,
     height => 360,
     title => 'Movie ratings by genre',
     tools => [tooltip(content => hit -> genre_details(hit.data.genre))]
   ) AS chart;
