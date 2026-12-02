-- Three histograms of one million flights that filter each other: a box in one histogram
-- filters the other two. `avenger view charts/flights.av.sql` shows them as a column.
DECLARE brush SELECTION;

FROM flights
|> WHERE selected(brush, exclude => 'delay')
|> AGGREGATE mark_bar(
     x => x(bin(ARR_DELAY, extent => [-60, 180], step => 5), selection_field => 'ARR_DELAY', title => 'Arrival delay (minutes)'),
     y => y(COUNT(*), title => 'Flights'),
     id => 'delay', height => 180,
     tools => [select(brush, type => interval(channels => ['x']))]) AS chart;

FROM flights
|> WHERE selected(brush, exclude => 'time')
|> AGGREGATE mark_bar(
     x => x(bin(DEP_TIME, extent => [0, 24], step => 0.5), selection_field => 'DEP_TIME', title => 'Departure time (hour)'),
     y => y(COUNT(*), title => 'Flights'),
     id => 'time', height => 180,
     tools => [select(brush, type => interval(channels => ['x']))]) AS chart;

FROM flights
|> WHERE selected(brush, exclude => 'distance')
|> AGGREGATE mark_bar(
     x => x(bin(DISTANCE, extent => [0, 3000], step => 100), selection_field => 'DISTANCE', title => 'Distance (miles)'),
     y => y(COUNT(*), title => 'Flights'),
     id => 'distance', height => 180,
     tools => [select(brush, type => interval(channels => ['x']))]) AS chart;
