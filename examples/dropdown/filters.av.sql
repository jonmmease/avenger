IMPORT MODULE avenger.controls.*;

DECLARE market STRING DEFAULT 'Pacific' WITH STREAM;
DECLARE query STRING DEFAULT '' WITH STREAM;

FROM one_row
|> AGGREGATE layout(
  dropdown(market, &market, domain => ['Atlantic', 'Central', 'Mountain', 'Pacific'],
           clear_label => 'All markets', title => 'Market', id => 'market'),
  text_input(query, &query, title => 'Search', placeholder => 'Enter a name'),
  text_box(COALESCE(market, 'All markets'), syntax => 'plain'),
  flex_direction => 'column', gap => 12, padding => 16
) AS chart
