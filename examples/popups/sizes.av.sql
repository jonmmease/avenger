IMPORT MODULE avenger.controls.listbox;
DECLARE size STRING DEFAULT 'm' WITH STREAM;

FROM UNNEST([
  STRUCT('s' AS token, 'Small' AS label, FALSE AS disabled),
  STRUCT('m' AS token, 'Medium' AS label, FALSE AS disabled),
  STRUCT('l' AS token, 'Large' AS label, TRUE AS disabled),
  STRUCT('xl' AS token, 'Extra large' AS label, FALSE AS disabled)
]) AS r
|> AGGREGATE layout(
     listbox(
       size,
       &size,
       col => r.token,
       label => r.label,
       option_disabled => r.disabled,
       title => 'Size',
       id => 'sizes'
     ),
     text_box(FORMAT('Selected code: %s', size)),
     flex_direction => 'column', align_items => 'start', gap => 6
   ) AS chart;
