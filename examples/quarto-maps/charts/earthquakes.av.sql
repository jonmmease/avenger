-- The earthquakes on an equal-area projection, sized by magnitude and colored by depth.
IMPORT MODULE geo;
IMPORT MODULE avenger.tools.*;

FROM geo.earthquakes
|> EXTEND geometry[offset(0)] AS longitude, geometry[offset(1)] AS latitude
|> AGGREGATE mark_geo_symbol(
    longitude => longitude,
    latitude => latitude,
    size => size(magnitude, scale => scale(domain => [6, 9.5], range => [2, 120])),
    color => depth_km,
    tools => [navigate(), tooltip()],
    coord => geo(
        projection => projection(type => 'equal_earth', fit => 'whole_sphere'),
        graticule => graticule(step => [30, 30]),
    ),
   ) AS chart
