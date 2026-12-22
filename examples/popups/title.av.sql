DECLARE caption STRING DEFAULT 'Orders';

CREATE COMPONENT title_editor(INOUT title STRING)
BEGIN
  DECLARE draft STRING DEFAULT '';
  DECLARE active STRING;
  DECLARE finished STRING;

  CREATE EVENT STREAM actions AS (
    FROM avenger.events
    |> WHERE popup_session IS NOT NULL AND type IN
         ('popup_open', 'popup_close', 'input', 'submit', 'activate')
    |> SELECT popup_session AS ticket, keys.field.text AS edited,
              IF(type = 'activate', mark_id, type) AS command
  );

  -- A frame can include both an edit and its confirmation.
  SET (title, draft, active, finished) = ARRAY(
    FROM NEW_EVENTS(actions)
    |> ORDER BY seq
    |> SELECT STRUCT(ticket, command, edited)
  ).ARRAY_REDUCE(
    STRUCT(title AS saved, draft AS line, active AS opened, finished AS receipt),
    (s, e) -> CASE
      WHEN e.command = 'popup_open'
        THEN STRUCT(s.saved, IFNULL(s.saved, ''), e.ticket, NULL)
      WHEN s.opened IS NULL OR e.ticket != s.opened THEN s
      WHEN e.command = 'input' THEN REPLACE_FIELDS(s, e.edited AS line)
      WHEN e.command = 'reset' THEN REPLACE_FIELDS(s, 'Orders' AS line)
      WHEN e.command = 'clear' THEN STRUCT(NULL, '', NULL, e.ticket)
      WHEN e.command IN ('cancel', 'popup_close')
        THEN STRUCT(s.saved, IFNULL(s.saved, ''), NULL, e.ticket)
      WHEN e.command IN ('submit', 'apply') AND TRIM(s.line) != ''
        THEN STRUCT(TRIM(s.line), TRIM(s.line), NULL, e.ticket)
      ELSE s
    END
  );

  FROM one_row
  |> SELECT popup(
       text_box('Edit title'),
       layout(
         layout(
           text_box('Chart title', syntax => 'plain'),
           text_field(IF(active IS NULL, IFNULL(title, ''), draft), id => 'field'),
           flex_direction => 'column', gap => 4
         ),
         text_box(IF(TRIM(draft) = '', 'Enter a title or choose Clear.', 'Press Enter to apply.')),
         layout(
           button(text_box('Apply'), id => 'apply'),
           button(text_box('Reset'), id => 'reset'),
           button(text_box('Clear'), id => 'clear'),
           button(text_box('Cancel'), id => 'cancel'),
           gap => 6
         ),
         flex_direction => 'column', gap => 8, padding => 12
       ),
       close_session => finished, id => 'menu'
     ) AS chart;
END;

FROM one_row
|> SELECT layout(
     title_editor(&caption, id => 'editor'),
     text_box(IFNULL(caption, 'Untitled'), syntax => 'plain', font_size => 18),
     flex_direction => 'column', gap => 8, align_items => 'start'
   ) AS chart;
