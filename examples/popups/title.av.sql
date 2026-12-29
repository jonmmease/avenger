IMPORT MODULE avenger.controls.button;
IMPORT MODULE avenger.controls.text_input;
DECLARE caption STRING DEFAULT 'Orders' WITH STREAM;

CREATE COMPONENT title_editor(
  value STRING NOT AGGREGATE,
  OUT on_commit STREAM (value STRING)
)
BEGIN
  DECLARE draft STRING DEFAULT '';
  DECLARE active STRING;
  DECLARE finished STRING;

  CREATE STREAM field_edits (value STRING);
  CREATE STREAM field_submits (value STRING);
  CREATE STREAM button_actions (value STRING);

  CREATE STREAM actions AS (
    FROM STREAM_MERGE(
      (FROM field_edits |> SELECT 'input' AS cmd, value AS text, CAST(NULL AS STRING) AS ticket),
      (FROM field_submits |> SELECT 'submit' AS cmd, value AS text, CAST(NULL AS STRING) AS ticket),
      (FROM button_actions |> SELECT value AS cmd, CAST(NULL AS STRING) AS text, CAST(NULL AS STRING) AS ticket),
      (FROM avenger.events
       |> WHERE popup_session IS NOT NULL AND event.type IN ('popup_open', 'popup_close')
       |> SELECT event.type AS cmd, CAST(NULL AS STRING) AS text, popup_session AS ticket)
    )
  );

  CREATE STREAM updates (
    line STRING,
    opened STRING,
    receipt STRING,
    saved STRING,
    emit BOOL
  );

  -- A frame can include both an edit and its confirmation.
  INSERT INTO updates
  FROM STREAM_NEW(actions)
  |> AGGREGATE ARRAY_AGG(STRUCT(cmd, text, ticket) ORDER BY seq) AS batch
  |> WHERE ARRAY_LENGTH(batch) > 0
  |> EXTEND (batch).ARRAY_REDUCE(
       STRUCT(
         avenger.previous.draft AS line,
         avenger.previous.active AS opened,
         avenger.previous.finished AS receipt,
         avenger.previous.value AS saved,
         FALSE AS emit
       ),
       (s, e) -> CASE
         WHEN e.cmd = 'popup_open'
           THEN STRUCT(IFNULL(s.saved, ''), e.ticket, NULL, s.saved, s.emit)
         WHEN s.opened IS NULL THEN s
         WHEN e.cmd = 'input' THEN REPLACE_FIELDS(s, e.text AS line)
         WHEN e.cmd = 'reset' THEN REPLACE_FIELDS(s, 'Orders' AS line)
         WHEN e.cmd = 'clear' THEN STRUCT('', NULL, s.opened, CAST(NULL AS STRING), TRUE)
         WHEN e.cmd IN ('cancel', 'popup_close')
           THEN STRUCT(IFNULL(s.saved, ''), NULL, s.opened, s.saved, s.emit)
         WHEN e.cmd IN ('submit', 'apply') AND TRIM(s.line) != ''
           THEN STRUCT(TRIM(s.line), NULL, s.opened, TRIM(s.line), TRUE)
         ELSE s
       END
     ) AS res
  |> SELECT res.line, res.opened, res.receipt, res.saved, res.emit;

  SET (draft, active, finished) = STREAM_REDUCE(
    updates,
    STRUCT(avenger.previous.draft, avenger.previous.active, avenger.previous.finished),
    (_, u) -> STRUCT(u.line, u.opened, u.receipt)
  );

  INSERT INTO on_commit
  FROM STREAM_NEW(updates)
  |> WHERE emit
  |> SELECT saved AS value;

  FROM one_row
  |> SELECT popup(
       text_box('Edit title'),
       layout(
         text_input(
           value => IF(active IS NULL, IFNULL(value, ''), draft),
           on_input => &field_edits,
           on_submit => &field_submits,
           id => 'field',
           title => 'Chart title'
         ),
         text_box(IF(TRIM(draft) = '', 'Enter a title or choose Clear.', 'Press Enter to apply.')),
         layout(
           button('Apply', &button_actions, value => 'apply', id => 'apply'),
           button('Reset', &button_actions, value => 'reset', id => 'reset'),
           button('Clear', &button_actions, value => 'clear', id => 'clear'),
           button('Cancel', &button_actions, value => 'cancel', id => 'cancel'),
           gap => 6
         ),
         flex_direction => 'column', gap => 8, padding => 12
       ),
       close_session => finished, id => 'menu'
     ) AS chart;
END;

FROM one_row
|> SELECT layout(
     title_editor(caption, &caption, id => 'editor'),
     text_box(IFNULL(caption, 'Untitled'), syntax => 'plain', font_size => 18),
     flex_direction => 'column', gap => 8, align_items => 'start'
   ) AS chart;
