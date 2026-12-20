DECLARE size STRING DEFAULT 'm';
CREATE EVENT STREAM selected AS (
  FROM avenger.events
  |> WHERE type = 'activate' AND mark_id = 'sizes'
  |> SELECT keys.sizes.token AS token
);
SET size = COALESCE((
  FROM NEW_EVENTS(selected) |> ORDER BY seq DESC |> LIMIT 1 |> SELECT token
), size);

FROM one_row
|> SELECT layout(
     text_box('Size'),
     listbox([
       STRUCT('s' AS token, 'Small' AS label, NULL AS group_label, FALSE AS disabled),
       STRUCT('m' AS token, 'Medium' AS label, NULL AS group_label, FALSE AS disabled),
       STRUCT('l' AS token, 'Large' AS label, NULL AS group_label, TRUE AS disabled),
       STRUCT('xl' AS token, 'Extra large' AS label, NULL AS group_label, FALSE AS disabled)
     ], selected => size, id => 'sizes'),
     text_box(FORMAT('Selected code: %s', size)),
     flex_direction => 'column', align_items => 'start', gap => 6
   ) AS chart;
