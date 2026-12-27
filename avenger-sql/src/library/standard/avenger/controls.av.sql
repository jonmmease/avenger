MODULE avenger.controls OPTIONS (
  stylesheet = './controls/common.css',
  description = 'Interactive controls that draw in `controls => [...]` or beside a chart, such as playback scrubbers.'
);

IMPORT MODULE avenger.internal.widgets AS widgets;

CREATE PRIVATE TYPE RadioAction AS
  STRUCT<kind 'click', idx INT64, token STRING>
  | STRUCT<kind 'step', delta INT64>;

CREATE PRIVATE TYPE CheckboxesAction AS
  STRUCT<kind 'click', idx INT64, token STRING>
  | STRUCT<kind 'step', delta INT64>
  | STRUCT<kind 'space_down'>
  | STRUCT<kind 'space_up'>
  | STRUCT<kind 'clear_held', show_cursor BOOL>
  | STRUCT<kind 'cancel'>;

CREATE PRIVATE TYPE PlaybackMode AS
  STRUCT<kind 'idle'>
  | STRUCT<kind 'playing'>
  | STRUCT<kind 'scrubbing', saved_value FLOAT64, resume BOOL>;

CREATE PRIVATE TYPE ColorChannel AS 'field' | 'sat' | 'brightness' | 'hue' | 'alpha';

CREATE PRIVATE TYPE PickerEvent AS
  STRUCT<kind 'popup_open', ticket STRING>
  | STRUCT<kind 'popup_close'>
  | STRUCT<kind 'palette', action STRING, pos INT64>
  | STRUCT<kind 'surface', part ColorChannel, action STRING, x FLOAT64, y FLOAT64>
  | STRUCT<kind 'input', text STRING>
  | STRUCT<kind 'submit'>
  | STRUCT<kind 'clear'>
  | STRUCT<kind 'cancel'>
  | STRUCT<kind 'apply'>;

CREATE PRIVATE TYPE PickerDraft AS STRUCT<
  ticket STRING,
  original STRING,
  configuration STRING,
  paint STRING,
  line STRING,
  valid BOOL,
  hsv STRUCT<h FLOAT64, s FLOAT64, v FLOAT64, a FLOAT64>,
  idx INT64,
  drag ColorChannel
>;

CREATE PRIVATE TYPE PickerState AS
  STRUCT<kind 'closed', receipt STRING>
  | STRUCT<kind 'open', draft PickerDraft>;

CREATE PUBLIC COMPONENT button<T>(
  label STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (excludes = ['content'], description = 'Plain text inside the button. For a chart, use content.'),
  OUT on_click STREAM (value T) DEFAULT NULL
    OPTIONS (description = 'Stream that receives one row for each activation while enabled.'),
  value T DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Typed payload that each activation emits to on_click.'),
  content ANY TYPE DEFAULT NULL NOT AGGREGATE
    OPTIONS (excludes = ['label'], description = 'Scalar chart shown inside the button.'),
  disabled BOOL DEFAULT FALSE NOT AGGREGATE
    OPTIONS (description = 'Disable pointer and keyboard activation.')
)
OPTIONS (
  at_least_one_of = ['label', 'content'],
  description = 'Trigger an action by clicking or by pressing Space or Enter.'
)
BEGIN
  -- Emit the payload and check the state that was drawn when the user clicked.
  INSERT INTO on_click
  FROM STREAM_NEW(avenger.events)
  |> WHERE event.type = 'activate' AND event.mark_id = 'btn'
    AND NOT IFNULL(avenger.previous.disabled, FALSE)
  |> SELECT avenger.previous.value AS value;

  FROM one_row
  |> SELECT widgets.button(
       IF(content IS NULL, text_box(label, syntax => 'plain'), content),
       id => 'btn',
       disabled => COALESCE(disabled, FALSE)
     ) AS chart;
END;

CREATE PUBLIC COMPONENT listbox<T>(
  value T NOT AGGREGATE
    OPTIONS (description = 'Selected value. NULL selects no row, or the clear row when clear_label is set.'),
  OUT on_select STREAM (value T) DEFAULT NULL
    OPTIONS (description = 'Stream that receives selected values. The clear row emits NULL.'),
  col T DEFAULT NULL
    OPTIONS (description = 'Row expression. Distinct non-null values form the choices.'),
  domain ARRAY<T> DEFAULT NULL NOT AGGREGATE
    OPTIONS (excludes = ['label', 'group_label', 'option_disabled'],
             description = 'Explicit choices in display order, in place of the fitted choices.'),
  sort 'ascending' | 'descending' DEFAULT 'ascending' NOT AGGREGATE
    OPTIONS (description = 'Order of fitted choices.'),
  clear_label STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Label of an optional first row that clears the selection to NULL.'),
  title STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Caption above the list. Defaults to the value argument name. An empty string hides it.'),
  label STRING DEFAULT NULL
    OPTIONS (description = 'Display label of the row. Defaults to its value.'),
  group_label STRING DEFAULT NULL
    OPTIONS (description = 'Section heading above related rows.'),
  option_disabled BOOL DEFAULT NULL
    OPTIONS (description = 'Show the row but skip it during selection.'),
  disabled BOOL DEFAULT FALSE NOT AGGREGATE
    OPTIONS (description = 'Prevent interaction with all rows.'),
  empty_label STRING DEFAULT 'No options' NOT AGGREGATE
    OPTIONS (description = 'Message for an empty list.')
)
OPTIONS (
  at_least_one_of = ['col', 'domain'],
  description = 'Choose a value from an inline single-select list.'
)
BEGIN
  DECLARE choices ARRAY<STRUCT<val T, caption STRING, section STRING, locked BOOL>>;
  DECLARE options ARRAY<STRUCT<token STRING, label STRING, group_label STRING, disabled BOOL>>;
  -- Same construction as dropdown.
  SET choices = ARRAY_CONCAT(
    ARRAY(FROM UNNEST(ARRAY<T>[NULL]) AS v
      |> WHERE clear_label IS NOT NULL
      |> SELECT STRUCT(v AS val, clear_label AS caption, '' AS section, FALSE AS locked)),
    CASE
      WHEN domain IS NOT NULL THEN ARRAY(
        FROM UNNEST((FROM GROUP ROWS |> AGGREGATE choice_list(col, domain, sort))) AS v WITH OFFSET AS pos
        |> ORDER BY pos
        |> SELECT STRUCT(v AS val, CAST(v AS STRING) AS caption, '' AS section, FALSE AS locked))
      ELSE ARRAY(
        FROM GROUP ROWS
        |> WHERE col IS NOT NULL
        |> SELECT DISTINCT col AS val,
             IF(TRIM(IFNULL(label, '')) = '', CAST(col AS STRING), label) AS caption,
             COALESCE(group_label, '') AS section, COALESCE(option_disabled, FALSE) AS locked
        |> ORDER BY section, IF(sort = 'descending', val, NULL) DESC, val
        |> SELECT STRUCT(val, caption, section, locked))
    END
  );
  SET options = ARRAY(
    FROM UNNEST(choices) AS v WITH OFFSET AS pos
    |> ORDER BY pos
    |> SELECT STRUCT(FORMAT('%T', v.val) AS token, v.caption AS label,
                     v.section AS group_label, v.locked AS disabled)
  );
  CREATE STREAM actions AS (
    FROM avenger.events
    |> WHERE event.type = 'activate' AND event.mark_id = 'list'
    |> SELECT keys.list.token AS token
  );

  -- Decode against the options and choices that were drawn when the user clicked.
  INSERT INTO on_select
  FROM STREAM_NEW(actions)
  |> WHERE NOT IFNULL(avenger.previous.disabled, FALSE)
  |> EXTEND ARRAY_OFFSET(ARRAY_TRANSFORM(avenger.previous.options, opt -> opt.token), token) AS pos
  |> WHERE pos IS NOT NULL AND NOT avenger.previous.choices[SAFE_OFFSET(pos)].locked
  |> SELECT avenger.previous.choices[SAFE_OFFSET(pos)].val AS value;

  FROM one_row
  |> EXTEND COALESCE(title, ARGUMENT_TITLE(value), '') AS caption
  |> EXTEND widgets.listbox(
       options,
       selected => FORMAT('%T', value),
       id => 'list',
       name => COALESCE(NULLIF(caption, ''), 'List'),
       empty_label => empty_label,
       disabled => COALESCE(disabled, FALSE)
     ) AS list_view
  |> SELECT IF(
       caption != '',
       layout(text_box(caption, syntax => 'plain'), list_view, flex_direction => 'column', gap => 4),
       list_view
     ) AS chart;
END;

CREATE PUBLIC COMPONENT checkbox(
  value BOOL NOT AGGREGATE
    OPTIONS (description = 'Current Boolean value. NULL looks unchecked until the first edit.'),
  OUT on_change STREAM (value BOOL) DEFAULT NULL
    OPTIONS (description = 'Stream that receives toggled Boolean values.'),
  label STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Plain text beside the box. Defaults to the value argument name. An empty string hides the label.')
)
OPTIONS (
  focusable = TRUE,
  activation_keys = ['Space'],
  stylesheet = './controls/checkbox.css',
  description = 'Toggle a Boolean by clicking the box or label, or by pressing and releasing Space. Use FROM one_row |> SELECT checkbox(enabled, &enabled) for a standalone control.'
)
BEGIN
  -- EventStreamManager suppresses clicks after Escape, drag-off, or focus loss.
  -- For Space, keep cancellation in the match until release so an autorepeat
  -- cannot start a new gesture.
  CREATE STREAM clicks AS (
    FROM avenger.events
    |> WHERE event.type = 'click' AND event.button = 'left' AND event.mark_id = 'row'
    |> SELECT TRUE AS completed
  );
  CREATE STREAM spaces AS (
    FROM avenger.events
    |> WHERE event.type IN ('blur', 'reload', 'mouse_cancel')
      OR (event.type = 'key_press' AND event.key IN ('Escape', 'Space'))
      OR (event.type = 'key_release' AND event.key = 'Space')
    |> MATCH_RECOGNIZE(
      MEASURES COUNTIF(event.type = 'mouse_cancel' OR (event.type = 'key_press' AND event.key = 'Escape')) = 0 AS completed
      PATTERN (press held* lift)
      DEFINE press AS event.type = 'key_press' AND event.key = 'Space',
        held AS event.type IN ('key_press', 'mouse_cancel'),
        lift AS event.type = 'key_release'
    )
  );
  CREATE STREAM activations AS (FROM STREAM_MERGE(clicks, spaces));

  -- Two edits of NULL leave FALSE. No edit preserves NULL.
  INSERT INTO on_change
  FROM STREAM_NEW(activations)
  |> AGGREGATE COUNTIF(completed) AS n
  |> WHERE n > 0
  |> SELECT IFNULL(avenger.previous.value, FALSE) != (MOD(n, 2) = 1) AS value;

  FROM one_row
  |> AGGREGATE layout(
    layer(
      mark_canvas_rect(x => 1, y => 1, width => 12, height => 12, corner_radius => 2,
        role => IF(value, 'checkbox-checked', 'checkbox-box'),
        interactive => FALSE, coord => canvas(view_box => [14, 14])),
      IF(value, mark_canvas_path(path => 'M3 7 L6 10 L11 4', role => 'checkbox-checkmark',
          interactive => FALSE, coord => canvas(view_box => [14, 14])), NULL)
    ),
    IF(COALESCE(label, ARGUMENT_TITLE(value)) != '',
       text_box(COALESCE(label, ARGUMENT_TITLE(value)), syntax => 'plain'), NULL),
    align_items => 'center', gap => 6, id => 'row', interactive => TRUE
  ) AS chart;
END;

CREATE PRIVATE AGGREGATE FUNCTION choice_list<T>(
  v T, items ARRAY<T> NOT AGGREGATE, direction 'ascending' | 'descending' NOT AGGREGATE
) RETURNS ARRAY<T> AS (
  CASE
    WHEN items IS NOT NULL THEN ARRAY_DISTINCT(ARRAY_FILTER(items, item -> item IS NOT NULL))
    ELSE IFNULL(ARRAY(
      FROM GROUP ROWS
      |> WHERE v IS NOT NULL
      |> SELECT DISTINCT v
      |> ORDER BY IF(direction = 'descending', v, NULL) DESC, v
    ), ARRAY<T>[])
  END
);

CREATE PUBLIC COMPONENT dropdown<T>(
  value T NOT AGGREGATE OPTIONS (description = 'Current selected value. NULL shows the placeholder or clear item.'),
  OUT on_change STREAM (value T) DEFAULT NULL
    OPTIONS (description = 'Stream that receives selected values. A clear item emits NULL.'),
  col T DEFAULT NULL OPTIONS (description = 'Row expression. Distinct non-null values form the choices.'),
  domain ARRAY<T> DEFAULT NULL NOT AGGREGATE
    OPTIONS (excludes = ['label', 'group_label', 'option_disabled'],
             description = 'Explicit choices in display order, overriding the fitted choices.'),
  sort 'ascending' | 'descending' DEFAULT 'ascending' NOT AGGREGATE
    OPTIONS (description = 'Order of fitted choices.'),
  clear_label STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Label of the optional first item that clears the variable.'),
  title STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Plain text above the choices. Defaults to the value argument name. An empty string hides it.'),
  placeholder STRING DEFAULT 'Choose…' NOT AGGREGATE
    OPTIONS (description = 'Prompt for NULL when there is no clear item.'),
  label STRING DEFAULT NULL OPTIONS (description = 'Display label of the row. Defaults to its value.'),
  group_label STRING DEFAULT NULL OPTIONS (description = 'Section heading above related items.'),
  option_disabled BOOL DEFAULT NULL OPTIONS (description = 'Show the row but skip it during selection.'),
  disabled BOOL DEFAULT FALSE NOT AGGREGATE OPTIONS (description = 'Prevent interaction with the field.'),
  empty_label STRING DEFAULT 'No options' NOT AGGREGATE OPTIONS (description = 'Message for an empty list.')
)
OPTIONS (
  at_least_one_of = ['col', 'domain'],
  description = 'Choose a value from a popup list. Use dropdown(kind, &kind, species) or dropdown(kind, &kind, domain => [\'Adelie\', \'Gentoo\']) in AGGREGATE.'
)
BEGIN
  DECLARE choices ARRAY<STRUCT<val T, caption STRING, section STRING, locked BOOL>>;
  DECLARE options ARRAY<STRUCT<token STRING, label STRING, group_label STRING, disabled BOOL>>;
  SET choices = ARRAY_CONCAT(
    ARRAY(FROM UNNEST(ARRAY<T>[NULL]) AS v
      |> WHERE clear_label IS NOT NULL
      |> SELECT STRUCT(v AS val, clear_label AS caption, '' AS section, FALSE AS locked)),
    CASE
      WHEN domain IS NOT NULL THEN ARRAY(
        FROM UNNEST((FROM GROUP ROWS |> AGGREGATE choice_list(col, domain, sort))) AS v WITH OFFSET AS pos
        |> ORDER BY pos
        |> SELECT STRUCT(v AS val, CAST(v AS STRING) AS caption, '' AS section, FALSE AS locked))
      ELSE ARRAY(
        FROM GROUP ROWS
        |> WHERE col IS NOT NULL
        |> SELECT DISTINCT col AS val,
             IF(TRIM(IFNULL(label, '')) = '', CAST(col AS STRING), label) AS caption,
             COALESCE(group_label, '') AS section, COALESCE(option_disabled, FALSE) AS locked
        |> ORDER BY section, IF(sort = 'descending', val, NULL) DESC, val
        |> SELECT STRUCT(val, caption, section, locked))
    END
  );
  -- Reuse the ordered tokens until the input choices change.
  SET options = ARRAY(
    FROM UNNEST(choices) AS v WITH OFFSET AS pos
    |> ORDER BY pos
    |> SELECT STRUCT(FORMAT('%T', v.val) AS token, v.caption AS label,
                     v.section AS group_label, v.locked AS disabled)
  );
  CREATE STREAM actions AS (
    FROM avenger.events
    |> WHERE event.type = 'activate' AND event.mark_id = 'choices'
    |> SELECT keys.choices.token AS token
  );

  INSERT INTO on_change
  FROM STREAM_NEW(actions)
  |> WHERE NOT IFNULL(avenger.previous.disabled, FALSE)
  |> EXTEND ARRAY_OFFSET(ARRAY_TRANSFORM(avenger.previous.options, opt -> opt.token), token) AS pos
  |> WHERE pos IS NOT NULL AND NOT avenger.previous.choices[SAFE_OFFSET(pos)].locked
  |> SELECT avenger.previous.choices[SAFE_OFFSET(pos)].val AS value;

  FROM one_row
  |> EXTEND ARRAY_FILTER(choices, v -> v.val IS NOT DISTINCT FROM value)[SAFE_OFFSET(0)] AS chosen
  |> EXTEND CASE
       WHEN chosen.locked THEN CONCAT(chosen.caption, ' (unavailable)')
       WHEN chosen.caption IS NOT NULL THEN chosen.caption
       WHEN value IS NOT NULL THEN CONCAT(CAST(value AS STRING), ' (unavailable)')
       WHEN ARRAY_LENGTH(choices) = 0 THEN empty_label
       ELSE placeholder
     END AS display_text
  |> SELECT popup(
    layout(
      IF(COALESCE(title, ARGUMENT_TITLE(value)) != '',
         text_box(COALESCE(title, ARGUMENT_TITLE(value)), syntax => 'plain', id => 'caption',
                  font_size => 10), NULL),
      layout(
        item(text_box(display_text, syntax => 'plain', id => 'value', font_size => 13),
             flex_grow => 1, flex_basis => 0, min_width => 0),
        text_box('▾', syntax => 'plain', font_size => 16), align_items => 'center'
      ),
      flex_direction => 'column', gap => 6
    ),
    widgets.listbox(options, selected => FORMAT('%T', value), id => 'choices',
       name => COALESCE(NULLIF(title, ''), ARGUMENT_TITLE(value)),
       value_label => display_text, empty_label => empty_label),
    mode => 'select', id => 'trigger',
    disabled => disabled OR ARRAY_LENGTH(ARRAY_FILTER(choices,
      v -> NOT v.locked AND (v.val IS NOT NULL OR value IS NOT NULL))) = 0
  ) AS chart;
END;

CREATE PUBLIC COMPONENT radio<T>(
  value T NOT AGGREGATE OPTIONS (description = 'Current selected value.'),
  OUT on_change STREAM (value T) DEFAULT NULL
    OPTIONS (description = 'Stream that receives selected values. A clear item emits NULL.'),
  col T DEFAULT NULL OPTIONS (description = 'Row expression. Distinct non-null values form the choices.'),
  domain ARRAY<T> DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Explicit choices in display order, overriding the fitted choices.'),
  sort 'ascending' | 'descending' DEFAULT 'ascending' NOT AGGREGATE
    OPTIONS (description = 'Order of fitted choices.'),
  clear_label STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Label of the optional first item that clears the variable.'),
  title STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Plain text above the choices. Defaults to the value argument name. An empty string hides it.')
)
OPTIONS (
  focusable = TRUE,
  at_least_one_of = ['col', 'domain'],
  stylesheet = './controls/radio.css',
  description = 'Choose one item with a click or the arrow keys. Supply a column or a domain. Use radio(kind, &kind, species) or radio(kind, &kind, domain => [\'Adelie\', \'Gentoo\']) in AGGREGATE.'
)
BEGIN
  DECLARE choices ARRAY<T>;
  SET choices = ARRAY_CONCAT(
    IF(clear_label IS NULL, ARRAY<T>[], ARRAY<T>[NULL]),
    (FROM GROUP ROWS |> AGGREGATE choice_list(col, domain, sort))
  );

  -- A position can change while an event is in flight. Match its SQL literal
  -- too, so a stale click cannot pick a different value. Unlike the value
  -- itself, the literal of the clear item is a non-null key.
  CREATE STREAM actions AS (
    FROM avenger.events
    |> MATCH event
      WHEN { type: 'click', button: 'left', mark_id: 'option', ... } THEN (
        |> SELECT NEW RadioAction { kind: 'click', idx: keys.option.pos, token: keys.option.token } AS action
      )
      WHEN { type: 'key_press', key: 'ArrowRight' | 'ArrowDown', ... } THEN (
        |> SELECT NEW RadioAction { kind: 'step', delta: 1 } AS action
      )
      WHEN { type: 'key_press', key: 'ArrowLeft' | 'ArrowUp', ... } THEN (
        |> SELECT NEW RadioAction { kind: 'step', delta: -1 } AS action
      )
    END
  );

  -- Apply every action in order. If the selection disappears, keep it until
  -- the next arrow starts at the first or last visible item.
  INSERT INTO on_change
  FROM STREAM_NEW(actions)
  |> AGGREGATE ARRAY_AGG(action ORDER BY seq) AS batch
  |> WHERE ARRAY_LENGTH(batch) > 0
  |> EXTEND (batch).ARRAY_REDUCE(
       STRUCT(avenger.previous.value AS held, FALSE AS changed),
       (s, action) -> IF(
         IFNULL(ARRAY_LENGTH(avenger.previous.choices), 0) = 0,
         s,
         MATCH action
           WHEN { kind: 'click', idx, token } THEN
             IF(idx < ARRAY_LENGTH(avenger.previous.choices)
                AND FORMAT('%T', avenger.previous.choices[SAFE_OFFSET(idx)]) = token,
                STRUCT(avenger.previous.choices[SAFE_OFFSET(idx)], TRUE), s)
           WHEN { kind: 'step', delta } THEN WITH(
             n AS ARRAY_LENGTH(avenger.previous.choices),
             pos AS IF(s.held IS NULL AND avenger.previous.clear_label IS NOT NULL, 0, ARRAY_OFFSET(avenger.previous.choices, s.held)),
             STRUCT(avenger.previous.choices[OFFSET(IF(delta > 0,
               MOD(IFNULL(pos, -1) + 1, n), MOD(IFNULL(pos, 0) + n - 1, n)))], TRUE)
           )
         END
       )
     ) AS res
  |> WHERE res.changed
  |> SELECT res.held AS value;

  FROM UNNEST(choices) AS choice WITH OFFSET AS pos
  |> EXTEND FORMAT('%T', choice) AS token
  |> AGGREGATE layout(
    layer(
      mark_canvas_rect(x => 1, y => 1, width => 12, height => 12, corner_radius => 6,
        role => 'radio-ring', interactive => FALSE, coord => canvas(view_box => [14, 14])),
      IF(choice IS NOT DISTINCT FROM value,
        mark_canvas_rect(x => 4, y => 4, width => 6, height => 6, corner_radius => 3,
          role => 'radio-dot', interactive => FALSE, coord => canvas(view_box => [14, 14])), NULL)
    ),
    text_box(IFNULL(CAST(choice AS STRING), clear_label), syntax => 'plain'),
    align_items => 'center', gap => 6, id => 'option', classes => ['radio-option'],
    keys => ['pos', 'token'], interactive => TRUE
  ) AS item GROUP BY choice, pos, token
  |> AGGREGATE layout(
    IF(COALESCE(title, ARGUMENT_TITLE(value)) != '',
       text_box(COALESCE(title, ARGUMENT_TITLE(value)), syntax => 'plain'), NULL),
    layout_agg(item, flex_wrap => 'wrap', gap => 10 ORDER BY pos),
    flex_direction => 'column', gap => 6
  ) AS chart;
END;

CREATE PUBLIC COMPONENT checkboxes<T>(
  value ARRAY<T> NOT AGGREGATE
    OPTIONS (description = 'Checked values in display order. NULL stays NULL until the first toggle.'),
  OUT on_change STREAM (value ARRAY<T>) DEFAULT NULL
    OPTIONS (description = 'Stream that receives the updated array of checked values.'),
  col T DEFAULT NULL OPTIONS (description = 'Row expression. Distinct non-null values form the choices.'),
  domain ARRAY<T> DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Explicit choices in display order, overriding the fitted choices.'),
  sort 'ascending' | 'descending' DEFAULT 'ascending' NOT AGGREGATE
    OPTIONS (description = 'Order of fitted choices.'),
  title STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Plain text above the choices. Defaults to the value argument name. An empty string hides it.')
)
OPTIONS (
  focusable = TRUE,
  at_least_one_of = ['col', 'domain'],
  activation_keys = ['Space'],
  stylesheet = './controls/checkboxes.css',
  description = 'Check any number of items from a column or domain. Click a box or label, or use the arrow keys to move and Space to toggle. Use checkboxes(kinds, &kinds, species) or checkboxes(kinds, &kinds, domain => [1, 2]) in AGGREGATE.'
)
BEGIN
  DECLARE choices ARRAY<T>;
  DECLARE cursor_state STRUCT<item T, held T, down BOOL, show_cursor BOOL>
    DEFAULT (NULL, NULL, FALSE, FALSE);
  SET choices = (FROM GROUP ROWS |> AGGREGATE choice_list(col, domain, sort));

  CREATE STREAM actions AS (
    FROM avenger.events
    |> MATCH event
      WHEN { type: 'click', button: 'left', mark_id: 'option', ... } THEN (
        |> SELECT NEW CheckboxesAction { kind: 'click', idx: keys.option.pos, token: keys.option.token } AS action
      )
      WHEN { type: 'key_press', key: 'ArrowRight' | 'ArrowDown', ... } THEN (
        |> SELECT NEW CheckboxesAction { kind: 'step', delta: 1 } AS action
      )
      WHEN { type: 'key_press', key: 'ArrowLeft' | 'ArrowUp', ... } THEN (
        |> SELECT NEW CheckboxesAction { kind: 'step', delta: -1 } AS action
      )
      WHEN { type: 'key_press', key: 'Space', ... } THEN (
        |> SELECT NEW CheckboxesAction { kind: 'space_down' } AS action
      )
      WHEN { type: 'key_release', key: 'Space', ... } THEN (
        |> SELECT NEW CheckboxesAction { kind: 'space_up' } AS action
      )
      WHEN { type: 'key_press', key: 'Escape', ... } THEN (
        |> SELECT NEW CheckboxesAction { kind: 'clear_held', show_cursor: TRUE } AS action
      )
      WHEN { type: 'focus', key: 'Tab', ... } THEN (
        |> SELECT NEW CheckboxesAction { kind: 'clear_held', show_cursor: TRUE } AS action
      )
      WHEN { type: 'focus', ... } | { type: 'mouse_cancel' } THEN (
        |> SELECT NEW CheckboxesAction { kind: 'clear_held', show_cursor: FALSE } AS action
      )
      WHEN { type: 'blur', ... } | { type: 'reload' } THEN (
        |> SELECT NEW CheckboxesAction { kind: 'cancel' } AS action
      )
    END
  );

  CREATE STREAM updates (
    picked ARRAY<T>,
    changed BOOL,
    cursor STRUCT<item T, held T, down BOOL, show_cursor BOOL>
  );

  -- Track the pressed value across refits. After cancellation, Space stays
  -- down until release so that repeats cannot arm a different choice.
  INSERT INTO updates
  FROM STREAM_NEW(actions)
  |> AGGREGATE ARRAY_AGG(
       STRUCT(
         action,
         IFNULL(ARRAY_LENGTH(avenger.previous.choices), 0) AS n
       )
       ORDER BY seq
     ) AS batch
  |> WHERE ARRAY_LENGTH(batch) > 0
  |> EXTEND (batch).ARRAY_REDUCE(
       STRUCT(avenger.previous.value AS picked, FALSE AS changed, avenger.previous.cursor_state AS cursor),
       (s, e) -> WITH(
         pos AS IFNULL(ARRAY_OFFSET(avenger.previous.choices, s.cursor.item), 0),
         active AS avenger.previous.choices[SAFE_OFFSET(pos)],
         MATCH e.action
           WHEN { kind: 'click', idx, token } THEN WITH(
             clicked AS avenger.previous.choices[SAFE_OFFSET(idx)],
             valid AS clicked IS NOT NULL AND FORMAT('%T', clicked) = token,
             STRUCT(
               IF(valid,
                 ARRAY_FILTER(avenger.previous.choices, v -> (ARRAY_OFFSET(s.picked, v) IS NOT NULL) != (v = clicked)),
                 s.picked) AS picked,
               s.changed OR valid AS changed,
               STRUCT(
                 IF(valid, clicked, s.cursor.item) AS item,
                 CAST(NULL AS T) AS held,
                 s.cursor.down AS down,
                 FALSE AS show_cursor
               ) AS cursor
             )
           )
           WHEN { kind: 'step', delta } THEN STRUCT(
             s.picked,
             s.changed,
             STRUCT(
               IF(e.n > 0,
                 avenger.previous.choices[OFFSET(MOD(pos + IF(delta > 0, 1, e.n - 1), e.n))],
                 s.cursor.item) AS item,
               CAST(NULL AS T) AS held,
               s.cursor.down AS down,
               TRUE AS show_cursor
             ) AS cursor
           )
           WHEN { kind: 'space_down' } THEN STRUCT(
             s.picked,
             s.changed,
             STRUCT(
               s.cursor.item AS item,
               IF(s.cursor.down, s.cursor.held, active) AS held,
               TRUE AS down,
               TRUE AS show_cursor
             ) AS cursor
           )
           WHEN { kind: 'space_up' } THEN WITH(
             toggle AS IF(s.cursor.held = active, active, NULL),
             STRUCT(
               IF(toggle IS NULL, s.picked,
                 ARRAY_FILTER(avenger.previous.choices, v -> (ARRAY_OFFSET(s.picked, v) IS NOT NULL) != (v = toggle))) AS picked,
               s.changed OR toggle IS NOT NULL AS changed,
               STRUCT(
                 IF(toggle IS NOT NULL, toggle, s.cursor.item) AS item,
                 CAST(NULL AS T) AS held,
                 FALSE AS down,
                 TRUE AS show_cursor
               ) AS cursor
             )
           )
           WHEN { kind: 'clear_held', show_cursor } THEN STRUCT(
             s.picked,
             s.changed,
             STRUCT(s.cursor.item AS item, CAST(NULL AS T) AS held, s.cursor.down AS down, show_cursor AS show_cursor) AS cursor
           )
           WHEN { kind: 'cancel' } THEN STRUCT(
             s.picked,
             s.changed,
             STRUCT(s.cursor.item AS item, CAST(NULL AS T) AS held, FALSE AS down, FALSE AS show_cursor) AS cursor
           )
         END
       )
     ) AS res
  |> SELECT res.picked, res.changed, res.cursor;

  SET cursor_state = STREAM_REDUCE(
    updates,
    avenger.previous.cursor_state,
    (_, u) -> u.cursor
  );

  INSERT INTO on_change
  FROM STREAM_NEW(updates)
  |> WHERE changed
  |> SELECT picked AS value;

  FROM UNNEST(choices) AS choice WITH OFFSET AS pos
  |> EXTEND FORMAT('%T', choice) AS token,
            ARRAY_OFFSET(value, choice) IS NOT NULL AS checked
  |> AGGREGATE layout(
    layer(
      -- A mark role must be constant, so choose the mark for each group.
      IF(checked,
        mark_canvas_rect(x => 3, y => 3, width => 12, height => 12, corner_radius => 2,
          role => 'checkbox-checked', interactive => FALSE, coord => canvas(view_box => [18, 18])),
        mark_canvas_rect(x => 3, y => 3, width => 12, height => 12, corner_radius => 2,
          role => 'checkbox-box', interactive => FALSE, coord => canvas(view_box => [18, 18]))),
      IF(checked, mark_canvas_path(path => 'M5 9 L8 12 L13 6', role => 'checkbox-checkmark',
          interactive => FALSE, coord => canvas(view_box => [18, 18])), NULL),
      IF(cursor_state.show_cursor AND pos = IFNULL(ARRAY_OFFSET(choices, cursor_state.item), 0),
        mark_canvas_rect(x => 1, y => 1, width => 16, height => 16, corner_radius => 2,
          role => 'checkbox-cursor', interactive => FALSE, coord => canvas(view_box => [18, 18])), NULL)
    ),
    text_box(CAST(choice AS STRING), syntax => 'plain'),
    align_items => 'center', gap => 6, id => 'option', classes => ['checkbox-option'],
    keys => ['pos', 'token'], interactive => TRUE
  ) AS item GROUP BY choice, pos, token, checked
  |> AGGREGATE layout(
    IF(COALESCE(title, ARGUMENT_TITLE(value)) != '',
       text_box(COALESCE(title, ARGUMENT_TITLE(value)), syntax => 'plain'), NULL),
    layout_agg(item, flex_wrap => 'wrap', gap => 10 ORDER BY pos),
    flex_direction => 'column', gap => 6
  ) AS chart;
END;

CREATE PRIVATE AGGREGATE FUNCTION slider_bounds<T>(
  col T, domain ARRAY<T> NOT AGGREGATE, step T NOT AGGREGATE
) RETURNS ARRAY<T> AS (
  (FROM GROUP ROWS
  |> WHERE NOT IS_INF(col) AND NOT IS_NAN(col)
  |> AGGREGATE MIN(col) AS lo, MAX(col) AS hi
  |> SELECT CASE
    WHEN step <= 0 OR IS_INF(step) OR IS_NAN(step) THEN ERROR('slider step must be positive')
    WHEN domain IS NULL THEN [lo, hi]
    WHEN ARRAY_LENGTH(domain) = 2 AND domain[SAFE_OFFSET(0)] <= domain[SAFE_OFFSET(1)]
      AND NOT IS_INF(domain[SAFE_OFFSET(0)]) AND NOT IS_INF(domain[SAFE_OFFSET(1)])
      AND NOT IS_NAN(domain[SAFE_OFFSET(0)]) AND NOT IS_NAN(domain[SAFE_OFFSET(1)]) THEN domain
    ELSE ERROR('slider domain needs two finite, ordered bounds')
  END)
);

-- Casting a half preserves it only for the floating-point specialization.
CREATE PRIVATE FUNCTION slider_is_float<T>(v T) AS (CAST(0.5 AS T) = 0.5);

CREATE PRIVATE FUNCTION slider_label<T>(v T) AS (
  CASE WHEN v IS NULL THEN '—'
    WHEN slider_is_float(v) THEN FORMAT('%.6g', CAST(v AS FLOAT64))
    ELSE CAST(v AS STRING) END
);

-- Snap pointer positions to the nearest stop, including a short final step.
CREATE PRIVATE FUNCTION slider_snap<T>(pointed FLOAT64, start_at T, end_at T, increment FLOAT64) AS (
  WITH(
    lo AS CAST(start_at AS FLOAT64),
    hi AS CAST(end_at AS FLOAT64),
    point AS GREATEST(lo, LEAST(hi, pointed)),
    lower AS lo + FLOOR((point - lo) / increment) * increment,
    upper AS LEAST(hi, lower + increment),
    nearest AS IF(increment IS NULL, point, IF(point - lower < upper - point, lower, upper)),
    CASE WHEN pointed IS NULL THEN NULL
      WHEN nearest <= lo THEN start_at WHEN nearest >= hi THEN end_at
      ELSE CAST(nearest AS T) END
  )
);

CREATE PRIVATE FUNCTION slider_action<T>(action STRING, pointed FLOAT64, start_at T, end_at T, step T) AS (
  WITH(
    lo AS CAST(start_at AS FLOAT64),
    hi AS CAST(end_at AS FLOAT64),
    increment AS IFNULL(CAST(step AS FLOAT64), IF(slider_is_float(start_at), NULL, 1.0)),
    STRUCT(action, start_at, end_at, lo, hi, step, pointed,
      increment IS NULL AS continuous, IFNULL(increment, (hi - lo) / 100.0) AS unit,
      slider_snap(pointed, start_at, end_at, increment) AS snapped,
      CASE action WHEN 'PageUp' THEN 10 WHEN 'PageDown' THEN -10
        WHEN 'ArrowLeft' THEN -1 WHEN 'ArrowDown' THEN -1 ELSE 1 END AS delta)
  )
);

-- Widen before subtracting endpoints or adding ten steps. Both operations
-- can overflow INT64 even when the clamped answer is representable.
CREATE PRIVATE FUNCTION slider_integer_move(v NUMERIC, lo NUMERIC, hi NUMERIC, step NUMERIC, delta INT64) AS (
  WITH(
    unit AS IFNULL(step, NUMERIC '1'),
    remainder AS MOD(v - lo, unit),
    count_steps AS IF(delta < 0 AND remainder > 0, delta + 1, delta),
    GREATEST(lo, LEAST(hi, v - remainder + count_steps * unit))
  )
);

CREATE PRIVATE FUNCTION slider_move<T, E>(v T, e E) AS (
  CASE
    WHEN e.action = 'Home' THEN e.start_at
    WHEN e.action = 'End' THEN e.end_at
    WHEN NOT slider_is_float(v) THEN CAST(slider_integer_move(
      CAST(v AS NUMERIC), CAST(e.start_at AS NUMERIC), CAST(e.end_at AS NUMERIC),
      CAST(e.step AS NUMERIC), e.delta) AS T)
    ELSE WITH(
      at_value AS CAST(v AS FLOAT64),
      idx AS (at_value - e.lo) / NULLIF(e.unit, 0.0),
      -- Treat roundoff from an earlier step as an exact stop.
      base AS CASE WHEN ABS(idx - ROUND(idx)) < 1e-9 THEN ROUND(idx)
                   WHEN e.delta > 0 THEN FLOOR(idx) ELSE CEIL(idx) END,
      moved AS IF(e.continuous, at_value + e.delta * e.unit, e.lo + (base + e.delta) * e.unit),
      CAST(GREATEST(e.lo, LEAST(e.hi, moved)) AS T)
    )
  END
);

CREATE PUBLIC COMPONENT slider<T: INT64 | FLOAT64>(
  value T NOT AGGREGATE OPTIONS (description = 'Current numeric value. A NULL stays unset until the first edit.'),
  OUT on_change STREAM (value T) DEFAULT NULL
    OPTIONS (description = 'Stream that receives edited numeric values.'),
  col T DEFAULT NULL OPTIONS (description = 'Row expression whose minimum and maximum set the bounds.'),
  domain ARRAY<T> DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Explicit [low, high] bounds in place of the fitted extent.'),
  step T DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Positive increment from the low end. Defaults to one for integers and continuous dragging for floating-point values.'),
  title STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Plain text above the rail. Defaults to the value argument name. An empty string hides it.'),
  readout BOOL DEFAULT TRUE NOT AGGREGATE OPTIONS (description = 'Show the current value above the rail.')
)
OPTIONS (
  focusable = TRUE,
  at_least_one_of = ['col', 'domain'],
  stylesheet = './controls/slider.css',
  description = 'Drag to change a number. Use arrows for one step, Page Up or Page Down for ten, Home or End for either limit and Escape to cancel a drag.'
)
BEGIN
  DECLARE bounds ARRAY<T>;
  DECLARE drag_state STRUCT<kind 'idle'> | STRUCT<kind 'dragging', saved T> DEFAULT { kind: 'idle' };

  -- The fitted extent follows the input rows without writing the caller's variable.
  SET bounds = (FROM GROUP ROWS |> AGGREGATE slider_bounds(col, domain, step));

  CREATE STREAM actions AS (
    FROM avenger.events
    |> MATCH event
      WHEN { type: 'mouse_down', button: 'left', mark_id: 'track' | 'thumb', ... } THEN (
        |> SELECT 'mouse_down' AS action, inverted.track.x AS pointed
      )
      WHEN { type: 'mouse_up', button: 'left', ... } | { type: 'cursor_moved', ... } | { type: 'mouse_cancel' } | { type: 'reload' } | { type: 'blur', ... } THEN (
        |> SELECT event.type AS action, inverted.track.x AS pointed
      )
      WHEN { type: 'key_press', key, ... } WHERE key IN ('Home', 'End', 'ArrowLeft', 'ArrowDown', 'ArrowRight', 'ArrowUp', 'PageDown', 'PageUp', 'Escape') THEN (
        |> SELECT key AS action, inverted.track.x AS pointed
      )
    END
  );

  CREATE STREAM updates (
    pos T,
    changed BOOL,
    drag STRUCT<kind 'idle'> | STRUCT<kind 'dragging', saved T>
  );

  -- Apply the frame in order. Keep the value before a press, including NULL.
  INSERT INTO updates
  FROM STREAM_NEW(actions)
  |> AGGREGATE ARRAY_AGG(
       slider_action(action, pointed, avenger.previous.bounds[SAFE_OFFSET(0)], avenger.previous.bounds[SAFE_OFFSET(1)], avenger.previous.step)
       ORDER BY seq
     ) AS batch
  |> WHERE ARRAY_LENGTH(batch) > 0
  |> EXTEND (batch).ARRAY_REDUCE(
       STRUCT(avenger.previous.value AS pos, FALSE AS changed, avenger.previous.drag_state AS drag),
       (s, e) -> MATCH s.drag
         WHEN { kind: 'dragging', saved } THEN CASE
           WHEN e.action IN ('Escape', 'mouse_cancel')
             THEN STRUCT(saved AS pos, TRUE AS changed, STRUCT('idle' AS kind) AS drag)
           WHEN e.action IN ('mouse_up', 'blur', 'reload')
             THEN STRUCT(s.pos AS pos, s.changed AS changed, STRUCT('idle' AS kind) AS drag)
           WHEN e.lo IS NULL OR e.hi IS NULL THEN s
           WHEN e.action = 'mouse_down' AND e.snapped IS NOT NULL
             THEN STRUCT(e.snapped AS pos, TRUE AS changed, STRUCT('dragging' AS kind, s.pos AS saved) AS drag)
           WHEN e.action = 'cursor_moved' AND e.snapped IS NOT NULL
             THEN REPLACE_FIELDS(s, e.snapped AS pos, TRUE AS changed)
           ELSE s
         END
         WHEN { kind: 'idle' } THEN CASE
           WHEN e.lo IS NULL OR e.hi IS NULL THEN s
           WHEN e.action = 'mouse_down' AND e.snapped IS NOT NULL
             THEN STRUCT(e.snapped AS pos, TRUE AS changed, STRUCT('dragging' AS kind, s.pos AS saved) AS drag)
           WHEN e.action IN ('mouse_up', 'blur', 'reload', 'cursor_moved', 'mouse_down', 'mouse_cancel', 'Escape') THEN s
           ELSE REPLACE_FIELDS(s, slider_move(
             GREATEST(e.start_at, LEAST(e.end_at, IFNULL(s.pos, e.start_at))), e) AS pos, TRUE AS changed)
         END
       END
     ) AS res
  |> SELECT res.pos, res.changed, res.drag;

  SET drag_state = STREAM_REDUCE(
    updates,
    avenger.previous.drag_state,
    (_, u) -> u.drag
  );

  INSERT INTO on_change
  FROM STREAM_NEW(updates)
  |> WHERE changed
  |> SELECT pos AS value;

  FROM one_row
  |> EXTEND bounds[SAFE_OFFSET(0)] AS lo, bounds[SAFE_OFFSET(1)] AS hi,
            IFNULL(title, ARGUMENT_TITLE(value)) AS caption
  |> EXTEND IF(lo IS NULL, NULL, GREATEST(lo, LEAST(hi, IFNULL(value, lo)))) AS thumb_at
  |> AGGREGATE layout(
    IF(caption != '' OR readout, layout(
      item(text_box(caption, syntax => 'plain'), flex_grow => 1),
      IF(readout, text_box(slider_label(value),
        syntax => 'plain', text_align => 'end'), NULL),
      gap => 8
    ), NULL),
    layer(
      mark_rect(x => x(CAST(lo AS FLOAT64), scale => scale(zero => FALSE, nice => FALSE), axis => FALSE),
        x2 => CAST(hi AS FLOAT64), y => value(0), y2 => value(1), fill_opacity => 0,
        id => 'track', coord => cartesian(inset_x => 8)),
      mark_rule(x => CAST(lo AS FLOAT64), x2 => CAST(hi AS FLOAT64), y => value(0.5),
        stroke_width => 4, role => 'rail', interactive => FALSE),
      mark_rule(x => CAST(lo AS FLOAT64), x2 => CAST(thumb_at AS FLOAT64), y => value(0.5),
        stroke_width => 4, role => 'fill', interactive => FALSE),
      mark_symbol(x => CAST(thumb_at AS FLOAT64), y => value(0.5), size => 196, filled => TRUE,
        stroke_width => 1, role => 'thumb', id => 'thumb'),
      min_width => 64, preferred_width => 200, height => 24
    ),
    flex_direction => 'column'
  ) AS chart GROUP BY caption, thumb_at
  |> SELECT chart;
END;

-- Clamp only the thumb positions. Refitting the rail leaves the variable alone.
CREATE PRIVATE FUNCTION slider_endpoint<T>(v T, lo T, hi T, fallback T) AS (
  IF(lo IS NULL, NULL, GREATEST(lo, LEAST(hi, IFNULL(v, fallback))))
);

CREATE PUBLIC COMPONENT range_slider<T: INT64 | FLOAT64>(
  value STRUCT<low T, high T> NOT AGGREGATE
    OPTIONS (description = 'Current numeric endpoints. NULL shows the full extent until the first edit.'),
  OUT on_change STREAM (value STRUCT<low T, high T>) DEFAULT NULL
    OPTIONS (description = 'Stream that receives edited endpoint pairs.'),
  col T DEFAULT NULL OPTIONS (description = 'Row expression whose minimum and maximum set the bounds.'),
  domain ARRAY<T> DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Explicit [low, high] bounds in place of the fitted extent.'),
  step T DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Positive increment from the low end. Defaults to one for integers and continuous dragging for floating-point values.'),
  title STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Plain text above the rail. Defaults to the value argument name. An empty string hides it.'),
  readout BOOL DEFAULT TRUE NOT AGGREGATE OPTIONS (description = 'Show the two values above the rail.')
)
OPTIONS (
  focusable = TRUE,
  at_least_one_of = ['col', 'domain'],
  stylesheet = './controls/range_slider.css',
  description = 'Drag the nearer thumb or press Space to switch ends. Use arrows for one step, Page Up or Page Down for ten, Home or End for either limit and Escape to cancel a drag.'
)
BEGIN
  DECLARE bounds ARRAY<T>;
  DECLARE interaction STRUCT<
    saved STRUCT<low T, high T>, dragging BOOL, pending BOOL,
    upper_active BOOL, space_down BOOL, keyboard BOOL
  > DEFAULT (NULL, FALSE, FALSE, FALSE, FALSE, FALSE);

  SET bounds = (FROM GROUP ROWS |> AGGREGATE slider_bounds(col, domain, step));

  CREATE STREAM actions AS (
    FROM avenger.events
    |> MATCH event
      WHEN { type: 'mouse_down', button: 'left', mark_id, ... } WHERE mark_id IN ('track', 'low', 'high') THEN (
        |> SELECT 'mouse_down' AS action, inverted.track.x AS pointed,
                  mark_id IN ('low', 'high') AS on_thumb, FALSE AS move_key, FALSE AS show_cursor
      )
      WHEN { type: 'mouse_up', button: 'left', ... } | { type: 'cursor_moved', ... } | { type: 'mouse_cancel' } | { type: 'reload' } | { type: 'blur', ... } THEN (
        |> SELECT event.type AS action, inverted.track.x AS pointed,
                  FALSE AS on_thumb, FALSE AS move_key, FALSE AS show_cursor
      )
      WHEN { type: 'focus', key, ... } THEN (
        |> SELECT 'focus' AS action, inverted.track.x AS pointed,
                  FALSE AS on_thumb, FALSE AS move_key, IFNULL(key = 'Tab', FALSE) AS show_cursor
      )
      WHEN { type: 'key_release', key: 'Space', ... } THEN (
        |> SELECT 'key_release' AS action, inverted.track.x AS pointed,
                  FALSE AS on_thumb, FALSE AS move_key, TRUE AS show_cursor
      )
      WHEN { type: 'key_press', key, ... } WHERE key IN ('Home', 'End', 'ArrowLeft', 'ArrowDown', 'ArrowRight', 'ArrowUp', 'PageDown', 'PageUp', 'Space', 'Escape') THEN (
        |> SELECT key AS action, inverted.track.x AS pointed,
                  FALSE AS on_thumb, key NOT IN ('Space', 'Escape') AS move_key, TRUE AS show_cursor
      )
    END
  );

  CREATE STREAM updates (
    pos STRUCT<low T, high T>,
    changed BOOL,
    ui STRUCT<
      saved STRUCT<low T, high T>, dragging BOOL, pending BOOL,
      upper_active BOOL, space_down BOOL, keyboard BOOL
    >
  );

  INSERT INTO updates
  FROM STREAM_NEW(actions)
  |> EXTEND slider_action(action, pointed, avenger.previous.bounds[SAFE_OFFSET(0)], avenger.previous.bounds[SAFE_OFFSET(1)], avenger.previous.step) AS edit
  |> AGGREGATE ARRAY_AGG(
       STRUCT(edit, action, on_thumb, move_key, show_cursor,
         action = 'mouse_down' AND edit.snapped IS NOT NULL AS press,
         action IN ('Escape', 'mouse_cancel') AS cancel,
         action IN ('Escape', 'mouse_cancel', 'mouse_up', 'blur', 'reload') AS release)
       ORDER BY seq
     ) AS batch
  |> WHERE ARRAY_LENGTH(batch) > 0
  |> EXTEND (batch).ARRAY_REDUCE(
       STRUCT(avenger.previous.value AS pos, FALSE AS changed, avenger.previous.interaction AS ui),
       (s, e) -> WITH(
         a AS slider_endpoint(s.pos.low, e.edit.start_at, e.edit.end_at, e.edit.start_at),
         b AS slider_endpoint(s.pos.high, a, e.edit.end_at, e.edit.end_at),
         drag AS e.action = 'cursor_moved' AND s.ui.dragging AND e.edit.snapped IS NOT NULL,
         -- When the thumbs coincide, wait for movement to choose an end.
         -- Once chosen, keep it captured even if it meets the other thumb.
         pending AS IF(e.press, e.on_thumb AND a = b,
                       s.ui.pending AND NOT e.release AND NOT (drag AND e.edit.snapped != a)),
         use_high AS CASE
           WHEN pending THEN s.ui.upper_active
           WHEN e.press THEN e.edit.pointed >= (CAST(a AS FLOAT64) + b) / 2
           WHEN drag AND s.ui.pending THEN e.edit.snapped > a
           WHEN e.action = 'Space' AND NOT s.ui.space_down AND NOT s.ui.dragging THEN NOT s.ui.upper_active
           ELSE s.ui.upper_active
         END,
         did_edit AS (e.cancel AND s.ui.dragging)
           OR (NOT pending AND a IS NOT NULL AND (e.press OR drag OR (e.move_key AND NOT s.ui.dragging))),
         STRUCT(
           CASE
             WHEN e.cancel AND s.ui.dragging THEN s.ui.saved
             WHEN pending OR a IS NULL THEN s.pos
             WHEN NOT (e.press OR drag OR (e.move_key AND NOT s.ui.dragging)) THEN s.pos
             ELSE WITH(
               value_at AS IF(e.move_key, slider_move(IF(s.ui.upper_active, b, a), e.edit), e.edit.snapped),
               -- Keep the other stored endpoint off the rail if the pair stays ordered.
               IF(use_high,
                 STRUCT(LEAST(IFNULL(s.pos.low, a), e.edit.end_at) AS low, GREATEST(a, value_at) AS high),
                 STRUCT(LEAST(b, value_at) AS low, GREATEST(IFNULL(s.pos.high, b), e.edit.start_at) AS high))
             )
           END AS pos,
           s.changed OR did_edit AS changed,
           STRUCT(
             CASE WHEN e.press THEN s.pos WHEN NOT e.release THEN s.ui.saved END AS saved,
             e.press OR (s.ui.dragging AND NOT e.release) AS dragging,
             pending,
             use_high AS upper_active,
             e.action = 'Space' OR (s.ui.space_down AND e.action NOT IN ('key_release', 'blur', 'reload')) AS space_down,
             IF(e.action = 'cursor_moved', s.ui.keyboard, e.show_cursor) AS keyboard
           ) AS ui
         )
       )
     ) AS res
  |> SELECT res.pos, res.changed, res.ui;

  SET interaction = STREAM_REDUCE(
    updates,
    avenger.previous.interaction,
    (_, u) -> u.ui
  );

  INSERT INTO on_change
  FROM STREAM_NEW(updates)
  |> WHERE changed
  |> SELECT pos AS value;

  FROM one_row
  |> EXTEND bounds[SAFE_OFFSET(0)] AS lo, bounds[SAFE_OFFSET(1)] AS hi,
            IFNULL(title, ARGUMENT_TITLE(value)) AS caption
  |> EXTEND slider_endpoint(value.low, lo, hi, lo) AS a
  |> EXTEND slider_endpoint(value.high, a, hi, hi) AS b
  |> AGGREGATE layout(
    IF(caption != '' OR readout, layout(
      item(text_box(caption, syntax => 'plain'), flex_grow => 1),
      IF(readout, text_box(
        IF(value IS NULL, '—', CONCAT(slider_label(value.low), ' – ', slider_label(value.high))),
        syntax => 'plain', text_align => 'end'), NULL),
      gap => 8
    ), NULL),
    layer(
      mark_rect(x => x(CAST(lo AS FLOAT64), scale => scale(zero => FALSE, nice => FALSE), axis => FALSE),
        x2 => CAST(hi AS FLOAT64), y => value(0), y2 => value(1), fill_opacity => 0,
        id => 'track', coord => cartesian(inset_x => 8)),
      mark_rule(x => CAST(lo AS FLOAT64), x2 => CAST(hi AS FLOAT64), y => value(0.5),
        stroke_width => 4, role => 'rail', interactive => FALSE),
      mark_rule(x => CAST(a AS FLOAT64), x2 => CAST(b AS FLOAT64), y => value(0.5),
        stroke_width => 4, role => 'fill', interactive => FALSE),
      mark_symbol(x => CAST(a AS FLOAT64), y => value(0.5), size => 196, filled => TRUE,
        stroke_width => 1, role => 'thumb', id => 'low'),
      mark_symbol(x => CAST(b AS FLOAT64), y => value(0.5), size => 196, filled => TRUE,
        stroke_width => 1, role => 'thumb', id => 'high'),
      IF(interaction.keyboard, mark_symbol(x => CAST(IF(interaction.upper_active, b, a) AS FLOAT64), y => value(0.5),
        size => 324, stroke_width => 2, role => 'active-end', interactive => FALSE), NULL),
      min_width => 64, preferred_width => 200, height => 24
    ),
    flex_direction => 'column'
  ) AS chart GROUP BY caption, a, b
  |> SELECT chart;
END;

CREATE PUBLIC COMPONENT playback(
  value FLOAT64 NOT AGGREGATE
    OPTIONS (description = 'The current value on the timeline. Starts from the caller variable `DEFAULT`, or the start of the domain when `NULL`.'),
  OUT on_change STREAM (value FLOAT64) DEFAULT NULL
    OPTIONS (description = 'Stream that receives timeline positions from scrubbing, stepping, and playback ticks.'),
  col FLOAT64 DEFAULT NULL
    OPTIONS (description = 'The column whose extent fits the timeline domain when `domain` is omitted.'),
  step FLOAT64 DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'The increment of each playback frame, step button, and arrow key. If `NULL`, divides the domain into 100 steps.'),
  domain ARRAY<FLOAT64> DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Explicit `[low, high]` bounds of the timeline. If `NULL`, fits to `MIN(col)` and `MAX(col)`.'),
  every INT64 DEFAULT 250 NOT AGGREGATE
    OPTIONS (description = 'Milliseconds between frames while playing.'),
  loop BOOL DEFAULT TRUE NOT AGGREGATE
    OPTIONS (description = 'Whether playback wraps to the start after the end. When `FALSE`, playback pauses at the end and Play restarts from the start.'),
  title STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'The label shown above the timeline.'),
  readout BOOL DEFAULT TRUE NOT AGGREGATE
    OPTIONS (description = 'Whether to show the formatted current value.'),
  width FLOAT64 DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Fixed width of the control in pixels. When `NULL`, spans its host plot up to `max_width` (or CSS `max-width`, 480 px by default).'),
  max_width FLOAT64 DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Maximum width of the control in pixels when `width` is `NULL`. Defaults to CSS `max-width` on `plot[role=playback] > plot-area` (480 px).')
)
OPTIONS (
  orient = 'bottom',
  focusable = TRUE,
  focus_ring = FALSE,
  at_least_one_of = ['col', 'domain'],
  stylesheet = './controls/playback.css',
  description = 'Draws a play/pause, step, and timeline scrubber control that animates a numeric variable.'
)
BEGIN
  DECLARE mode PlaybackMode DEFAULT { kind: 'idle' };
  DECLARE playing BOOL DEFAULT FALSE;
  DECLARE dragging BOOL DEFAULT FALSE;
  DECLARE hovered STRING DEFAULT '';
  DECLARE ring BOOL DEFAULT FALSE;
  DECLARE known_low FLOAT64;
  DECLARE known_high FLOAT64;

  CREATE STREAM scrub AS (
    FROM avenger.events AS e
    |> WHERE e.event.type IN ('mouse_down', 'mouse_up', 'mouse_cancel', 'cursor_moved')
      OR (e.event.type = 'key_press' AND e.event.key = 'Escape')
    |> EXTEND inverted.track.x AS pointed,
        e.domain.track.x[SAFE_OFFSET(0)] AS captured_low,
        e.domain.track.x[SAFE_OFFSET(1)] AS captured_high
    |> EXTEND IFNULL(e.event.type = 'mouse_down' AND e.event.button = 'left'
         AND e.event.mark_id IN ('track', 'fill', 'thumb'), FALSE) AS starts_here
    |> MATCH_RECOGNIZE(
      MEASURES CLASSIFIER() AS phase
      ALL ROWS PER MATCH
      PATTERN (press motion* (release | cancel | interrupted)?)
      DEFINE
        press AS starts_here,
        motion AS e.event.type = 'cursor_moved',
        release AS e.event.type = 'mouse_up',
        cancel AS e.event.type IN ('mouse_cancel', 'key_press'),
        interrupted AS e.event.type = 'mouse_down' AND NOT starts_here
    )
    |> SELECT phase AS action, pointed, captured_low, captured_high
  );

  -- A fresh scrub matcher cannot finish a drag from before an edit.
  -- End the drag at its current value, leaving ordinary playback alone.
  CREATE STREAM buttons AS (
    FROM avenger.events AS e
    |> MATCH e.event
      WHEN { type: 'reload' } THEN (
        |> SELECT 'interrupted' AS action,
          e.domain.track.x[SAFE_OFFSET(0)] AS captured_low,
          e.domain.track.x[SAFE_OFFSET(1)] AS captured_high
      )
      WHEN { type: 'click', button: 'left', mark_id, ... } WHERE mark_id IN ('prev', 'play', 'next') THEN (
        |> SELECT mark_id AS action,
          e.domain.track.x[SAFE_OFFSET(0)] AS captured_low,
          e.domain.track.x[SAFE_OFFSET(1)] AS captured_high
      )
      WHEN { type: 'key_press', key, ... } WHERE key IN ('ArrowRight', 'ArrowUp', 'ArrowLeft', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End', 'Space') THEN (
        |> SELECT key AS action,
          e.domain.track.x[SAFE_OFFSET(0)] AS captured_low,
          e.domain.track.x[SAFE_OFFSET(1)] AS captured_high
      )
    END
  );

  CREATE STREAM pulses (action STRING);
  INSERT INTO pulses
  VALUES ('advance')
  OPTIONS (every = every, enabled = avenger.previous.playing);

  CREATE STREAM commands AS (FROM STREAM_MERGE(scrub, buttons, pulses));

  CREATE STREAM updates (
    pos FLOAT64,
    changed BOOL,
    mode PlaybackMode,
    known_low FLOAT64,
    known_high FLOAT64
  );

  -- A fitted domain travels with pointer and keyboard events. A private
  -- pulse uses the most recent domain. Explicit bounds remain reactive.
  INSERT INTO updates
  FROM STREAM_NEW(commands)
  |> EXTEND
       COALESCE(avenger.previous.domain[SAFE_OFFSET(0)], captured_low, avenger.previous.known_low) AS lo,
       COALESCE(avenger.previous.domain[SAFE_OFFSET(1)], captured_high, avenger.previous.known_high) AS hi,
       IFNULL(avenger.previous.step > 0, FALSE) AS stepped
  |> EXTEND IF(stepped, avenger.previous.step, IF(hi > lo, (hi - lo) / 100.0, 1.0)) AS unit,
       GREATEST(lo, LEAST(hi, pointed)) AS clamped
  |> EXTEND FLOOR(GREATEST(0.0, hi - lo) / unit) AS whole,
       lo + FLOOR((clamped - lo) / unit) * unit AS lower
  |> EXTEND IF(stepped, whole + IF(lo + whole * unit < hi - unit * 1e-9, 1.0, 0.0), 100.0) AS last_index,
       IF(stepped AND clamped - lower >= LEAST(lower + unit, hi) - clamped,
         LEAST(lower + unit, hi), IF(stepped, lower, clamped)) AS snapped
  |> AGGREGATE ARRAY_AGG(
       STRUCT(action, lo, hi, unit, last_index, snapped,
         CASE action WHEN 'PageUp' THEN 10 WHEN 'PageDown' THEN -10
           WHEN 'ArrowLeft' THEN -1 WHEN 'ArrowDown' THEN -1 WHEN 'prev' THEN -1 ELSE 1 END AS delta)
       ORDER BY seq
     ) AS batch
  |> WHERE ARRAY_LENGTH(batch) > 0
  |> EXTEND (batch).ARRAY_REDUCE(
       STRUCT(
         avenger.previous.value AS pos,
         FALSE AS changed,
         avenger.previous.mode AS mode
       ),
       (s, e) -> MATCH s.mode
         WHEN { kind: 'scrubbing', saved_value, resume } THEN CASE
           WHEN e.action = 'press' THEN STRUCT(
             IFNULL(e.snapped, s.pos) AS pos,
             s.changed OR e.snapped IS NOT NULL AS changed,
             NEW PlaybackMode { kind: 'scrubbing', saved_value: s.pos, resume: FALSE } AS mode)
           WHEN e.action = 'motion' THEN REPLACE_FIELDS(s,
             IFNULL(e.snapped, s.pos) AS pos,
             s.changed OR e.snapped IS NOT NULL AS changed)
           WHEN e.action = 'cancel' THEN STRUCT(
             saved_value AS pos,
             TRUE AS changed,
             IF(resume, NEW PlaybackMode { kind: 'playing' }, NEW PlaybackMode { kind: 'idle' }) AS mode)
           WHEN e.action IN ('release', 'interrupted') THEN REPLACE_FIELDS(s,
             NEW PlaybackMode { kind: 'idle' } AS mode)
           ELSE s
         END
         WHEN { kind: 'idle' } | { kind: 'playing' } THEN CASE
           WHEN e.action = 'press' THEN STRUCT(
             IFNULL(e.snapped, s.pos) AS pos,
             s.changed OR e.snapped IS NOT NULL AS changed,
             NEW PlaybackMode { kind: 'scrubbing', saved_value: s.pos, resume: s.mode.kind = 'playing' } AS mode)
           WHEN e.action IN ('motion', 'cancel', 'release', 'interrupted') THEN s
           WHEN e.action IN ('Space', 'play') THEN REPLACE_FIELDS(s,
             IF(s.mode.kind = 'idle' AND NOT IFNULL(avenger.previous.loop, TRUE) AND s.pos >= e.hi, e.lo, s.pos) AS pos,
             s.changed OR (s.mode.kind = 'idle' AND NOT IFNULL(avenger.previous.loop, TRUE) AND s.pos >= e.hi) AS changed,
             IF(s.mode.kind = 'playing', NEW PlaybackMode { kind: 'idle' }, NEW PlaybackMode { kind: 'playing' }) AS mode)
           WHEN e.action = 'Home' THEN REPLACE_FIELDS(s, e.lo AS pos, TRUE AS changed)
           WHEN e.action = 'End' THEN REPLACE_FIELDS(s,
             e.hi AS pos,
             TRUE AS changed,
             IF(IFNULL(avenger.previous.loop, TRUE) AND s.mode.kind = 'playing', NEW PlaybackMode { kind: 'playing' }, NEW PlaybackMode { kind: 'idle' }) AS mode)
           WHEN e.action = 'advance' AND s.mode.kind = 'idle' THEN s
           ELSE REPLACE_FIELDS(s,
             GREATEST(e.lo, LEAST(e.hi, e.lo + e.unit * IF(IFNULL(avenger.previous.loop, TRUE),
               (IF(s.pos >= e.hi, e.last_index, ROUND((IFNULL(s.pos, e.lo) - e.lo) / e.unit)) + e.delta)
               - FLOOR((IF(s.pos >= e.hi, e.last_index, ROUND((IFNULL(s.pos, e.lo) - e.lo) / e.unit)) + e.delta) / (e.last_index + 1)) * (e.last_index + 1),
               (IF(s.pos >= e.hi, e.last_index, ROUND((IFNULL(s.pos, e.lo) - e.lo) / e.unit)) + e.delta)))) AS pos,
             TRUE AS changed,
             IF(e.action = 'advance' AND NOT IFNULL(avenger.previous.loop, TRUE) AND IFNULL(s.pos, e.lo) + e.unit >= e.hi - e.unit * 1e-9,
               NEW PlaybackMode { kind: 'idle' }, s.mode) AS mode)
         END
       END
     ) AS reduced
  |> EXTEND batch[SAFE_OFFSET(ARRAY_LENGTH(batch) - 1)] AS recent
  |> SELECT
       reduced.pos,
       reduced.changed,
       reduced.mode,
       COALESCE(avenger.previous.domain[SAFE_OFFSET(0)], recent.lo, avenger.previous.known_low) AS known_low,
       COALESCE(avenger.previous.domain[SAFE_OFFSET(1)], recent.hi, avenger.previous.known_high) AS known_high;

  SET (mode, playing, dragging, known_low, known_high) = STREAM_REDUCE(
    updates,
    STRUCT(
      avenger.previous.mode,
      avenger.previous.playing,
      avenger.previous.dragging,
      avenger.previous.known_low,
      avenger.previous.known_high
    ),
    (_, u) -> STRUCT(
      u.mode,
      u.mode.kind = 'playing',
      u.mode.kind = 'scrubbing',
      u.known_low,
      u.known_high
    )
  );

  INSERT INTO on_change
  FROM STREAM_NEW(updates)
  |> WHERE changed
  |> SELECT pos AS value;

  CREATE STREAM hover_changes AS (
    FROM avenger.events
    |> WHERE event.type IN ('cursor_moved', 'cursor_left', 'reload')
    |> SELECT event.type AS type, IF(event.type = 'cursor_moved', IFNULL(event.mark_id, ''), '') AS target
    |> MATCH_RECOGNIZE(
      ALL ROWS PER MATCH PATTERN (changed)
      DEFINE changed AS type = 'reload' OR target != IFNULL(PREV(target), '')
    )
  );
  SET hovered = STREAM_REDUCE(
    hover_changes,
    avenger.previous.hovered,
    (_, e) -> e.target
  );

  CREATE STREAM focus_changes AS (
    FROM avenger.events
    |> WHERE event.type IN ('focus', 'blur', 'key_press', 'mouse_down', 'reload')
      AND (event.type != 'key_press' OR event.key NOT IN ('Alt', 'CapsLock', 'Control', 'Shift', 'Super'))
    |> SELECT event.type = 'key_press' OR (event.type = 'focus' AND IFNULL(event.key = 'Tab', FALSE)) AS visible
  );
  SET ring = STREAM_REDUCE(
    focus_changes,
    avenger.previous.ring,
    (_, e) -> e.visible
  );

  FROM GROUP ROWS
  |> AGGREGATE MIN(col) AS lo, MAX(col) AS hi
  |> EXTEND
    IFNULL(domain[SAFE_OFFSET(0)], lo) AS low,
    IFNULL(domain[SAFE_OFFSET(1)], hi) AS high
  |> EXTEND
    GREATEST(low, LEAST(high, IFNULL(value, low))) AS thumb_at,
    IFNULL(step, IF(high > low, (high - low) / 100.0, 1.0)) AS unit,
    title IS NOT NULL OR readout AS has_header
  |> EXTEND
    IF(has_header, 0.56, 0.72) AS rail,
    IF(has_header, 0.04, 0.06) AS btn_y0,
    IF(has_header, 0.36, 0.44) AS btn_y1,
    IF(has_header, 0.20, 0.25) AS btn_yc,
    LEAST(1.0, 320.0 / GREATEST(COALESCE(width, max_width, 480.0), 160.0)) AS bw,
    CASE WHEN dragging THEN 0.16 WHEN hovered = 'thumb' THEN 0.08 ELSE 0.0 END AS thumb_state_opacity,
    IF(hovered = 'prev', 0.10, 0.0) AS prev_state_opacity,
    IF(NOT playing AND hovered = 'play', 0.10, 0.0) AS play_state_opacity,
    IF(hovered = 'next', 0.10, 0.0) AS next_state_opacity,
    IF(playing, 0.0, 1.0) AS play_icon_opacity,
    IF(playing, 1.0, 0.0) AS pause_icon_opacity,
    IF(ring, 1.0, 0.0) AS ring_opacity,
    IF(readout, FORMAT('%.*f', CASE
      WHEN ABS(unit - ROUND(unit)) < 1e-9 THEN 0
      WHEN ABS(unit * 10 - ROUND(unit * 10)) < 1e-9 THEN 1
      WHEN ABS(unit * 100 - ROUND(unit * 100)) < 1e-9 THEN 2
      ELSE 3 END, thumb_at), '') AS readout_text
  |> AGGREGATE layer(
    mark_symbol(
      x => x(low, scale => scale(zero => FALSE, nice => FALSE)),
      y => value(rail),
      size => 400,
      opacity => 0,
      interactive => FALSE,
      id => 'start',
    ),
    mark_symbol(
      x => high,
      y => value(rail),
      size => 400,
      opacity => 0,
      interactive => FALSE,
      id => 'end',
    ),
    mark_rule(
      x => low,
      x2 => high,
      y => value(rail),
      stroke_width => 4,
      id => 'track',
      role => 'track',
    ),
    mark_rule(
      x => low,
      x2 => thumb_at,
      y => value(rail),
      stroke_width => 4,
      id => 'fill',
      role => 'fill',
    ),
    mark_symbol(
      x => thumb_at,
      y => value(rail),
      size => 400,
      fill_opacity => 0,
      stroke_width => 2,
      opacity => value(ring_opacity),
      interactive => FALSE,
      id => 'ring',
      role => 'ring',
    ),
    mark_symbol(
      x => thumb_at,
      y => value(rail),
      size => 196,
      fill_opacity => 1,
      stroke_width => 1,
      id => 'thumb',
      role => 'thumb',
    ),
    mark_symbol(
      x => thumb_at,
      y => value(rail),
      size => 196,
      fill_opacity => value(thumb_state_opacity),
      stroke_width => 0,
      interactive => FALSE,
      role => 'state',
    ),
    mark_rect(
      x => value(0.5 - 0.195 * bw),
      x2 => value(0.5 - 0.085 * bw),
      y => value(btn_y0),
      y2 => value(btn_y1),
      stroke_width => 1,
      id => 'prev',
      role => 'button',
    ),
    mark_rect(
      x => value(0.5 - 0.195 * bw),
      x2 => value(0.5 - 0.085 * bw),
      y => value(btn_y0),
      y2 => value(btn_y1),
      fill_opacity => value(prev_state_opacity),
      stroke_width => 0,
      interactive => FALSE,
      role => 'state',
    ),
    mark_rule(
      x => value(0.5 - 0.156 * bw),
      y => value(btn_y0 + 0.075),
      y2 => value(btn_y1 - 0.075),
      stroke_width => 1.8,
      interactive => FALSE,
      role => 'icon_rule',
    ),
    mark_symbol(
      x => value(0.5 - 0.132 * bw),
      y => value(btn_yc),
      shape => 'triangle-left',
      size => 52,
      fill_opacity => 1,
      stroke_width => 0,
      interactive => FALSE,
      role => 'icon',
    ),
    mark_rect(
      x => value(0.5 - 0.065 * bw),
      x2 => value(0.5 + 0.065 * bw),
      y => value(btn_y0),
      y2 => value(btn_y1),
      stroke_width => 1,
      id => 'play',
      role => 'button',
    ),
    mark_rect(
      x => value(0.5 - 0.065 * bw),
      x2 => value(0.5 + 0.065 * bw),
      y => value(btn_y0),
      y2 => value(btn_y1),
      fill_opacity => value(play_state_opacity),
      stroke_width => 0,
      interactive => FALSE,
      role => 'state',
    ),
    mark_rect(
      x => value(0.5 - 0.065 * bw),
      x2 => value(0.5 + 0.065 * bw),
      y => value(btn_y0),
      y2 => value(btn_y1),
      opacity => value(pause_icon_opacity),
      stroke_width => 1,
      interactive => FALSE,
      role => 'play_active',
    ),
    mark_symbol(
      x => value(0.5 + 0.004 * bw),
      y => value(btn_yc),
      shape => 'triangle-right',
      size => 80,
      fill_opacity => 1,
      stroke_width => 0,
      opacity => value(play_icon_opacity),
      interactive => FALSE,
      role => 'icon',
    ),
    mark_rule(
      x => value(0.5 - 0.015 * bw),
      y => value(btn_y0 + 0.07),
      y2 => value(btn_y1 - 0.07),
      stroke_width => 2.5,
      opacity => value(pause_icon_opacity),
      interactive => FALSE,
      role => 'pause_icon',
    ),
    mark_rule(
      x => value(0.5 + 0.015 * bw),
      y => value(btn_y0 + 0.07),
      y2 => value(btn_y1 - 0.07),
      stroke_width => 2.5,
      opacity => value(pause_icon_opacity),
      interactive => FALSE,
      role => 'pause_icon',
    ),
    mark_rect(
      x => value(0.5 + 0.085 * bw),
      x2 => value(0.5 + 0.195 * bw),
      y => value(btn_y0),
      y2 => value(btn_y1),
      stroke_width => 1,
      id => 'next',
      role => 'button',
    ),
    mark_rect(
      x => value(0.5 + 0.085 * bw),
      x2 => value(0.5 + 0.195 * bw),
      y => value(btn_y0),
      y2 => value(btn_y1),
      fill_opacity => value(next_state_opacity),
      stroke_width => 0,
      interactive => FALSE,
      role => 'state',
    ),
    mark_symbol(
      x => value(0.5 + 0.132 * bw),
      y => value(btn_yc),
      shape => 'triangle-right',
      size => 52,
      fill_opacity => 1,
      stroke_width => 0,
      interactive => FALSE,
      role => 'icon',
    ),
    mark_rule(
      x => value(0.5 + 0.156 * bw),
      y => value(btn_y0 + 0.075),
      y2 => value(btn_y1 - 0.075),
      stroke_width => 1.8,
      interactive => FALSE,
      role => 'icon_rule',
    ),
    mark_text(
      text => IFNULL(title, ''),
      x => value(0),
      y => value(1),
      align => 'left',
      baseline => 'top',
      size => 13,
      interactive => FALSE,
      id => 'title',
    ),
    mark_text(
      text => readout_text,
      x => value(1),
      y => value(1),
      align => 'right',
      baseline => 'top',
      size => 13,
      interactive => FALSE,
      id => 'readout',
    ),
    role => 'playback',
    width => width,
    max_width => max_width,
    height => IF(title IS NULL AND NOT readout, 48, 64),
  ) AS chart;
END;

-- IMPORT MODULE avenger.controls.fps;
-- FROM one_row |> SELECT fps() AS chart
CREATE PUBLIC COMPONENT fps()
OPTIONS (description = 'Shows the script update rate over at least half a second. Counts scheduled frame updates, not displayed frames. Keeps an otherwise idle view ticking.')
BEGIN
  DECLARE started INT64;
  DECLARE updates INT64 DEFAULT 0;
  DECLARE rate INT64;

  SET (started, updates, rate) = (
    FROM one_row
    |> EXTEND UNIX_MICROS(CURRENT_TIMESTAMP()) AS now_us
    |> EXTEND now_us - avenger.previous.started AS elapsed
    |> EXTEND elapsed IS NULL OR elapsed < 0 AS restart
    |> SELECT AS STRUCT
         IF(restart OR elapsed >= 500000, now_us, avenger.previous.started),
         IF(restart OR elapsed >= 500000, 0, avenger.previous.updates + 1),
         CASE
           WHEN restart THEN NULL
           WHEN elapsed >= 500000 THEN CAST(ROUND((avenger.previous.updates + 1) * 1000000.0 / elapsed) AS INT64)
           ELSE avenger.previous.rate
         END
  ) OPTIONS (every = 'frame');

  FROM one_row
  |> SELECT text_box(
       CONCAT(IFNULL(CAST(rate AS STRING), '—'), ' FPS'),
       role => 'fps', text_align => 'end', measure_over => ['888 FPS']
     ) AS chart;
END;

-- Each focus stop writes into a shared picker stream. Global provenance
-- orders all events chronologically before reducing the draft or receipt.
CREATE PRIVATE COMPONENT color_presets(
  OUT events STREAM (event PickerEvent),
  colors ARRAY<STRING> NOT AGGREGATE, draft PickerDraft NOT AGGREGATE,
  custom BOOL NOT AGGREGATE
)
OPTIONS (focusable = TRUE)
BEGIN
  INSERT INTO events
  FROM STREAM_NEW(avenger.events)
  |> WHERE popup_session IS NOT NULL
  |> MATCH event
    WHEN { type: 'click', button: 'left', mark_id: 'chip', ... } THEN (
      |> SELECT NEW PickerEvent { kind: 'palette', action: 'click', pos: keys.chip.pos } AS event
    )
    WHEN { type: 'key_press', key, ... } WHERE key IN ('ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End', 'Enter', 'Space') THEN (
      |> SELECT NEW PickerEvent { kind: 'palette', action: key, pos: keys.chip.pos } AS event
    )
  END;

  FROM UNNEST(colors) AS ink WITH OFFSET AS pos
  |> EXTEND COLOR_TO_HSV(ink) AS tone, MOD(pos, 8) * 30 AS left_x, DIV(pos, 8) * 30 AS top_y
  |> AGGREGATE layer(
    mark_canvas_rect(x => left_x + 3, y => top_y + 3, width => 24, height => 24, corner_radius => 4,
      fill => 'white', interactive => FALSE,
      coord => canvas(view_box => [240.0, 30.0 * GREATEST(1.0, CEIL(ARRAY_LENGTH(colors) / 8.0))])),
    mark_canvas_rect(x => left_x + 4, y => top_y + 4, width => 11, height => 11,
      fill => '#cbd5e1', interactive => FALSE WHERE tone.a < 1),
    mark_canvas_rect(x => left_x + 15, y => top_y + 15, width => 11, height => 11,
      fill => '#cbd5e1', interactive => FALSE WHERE tone.a < 1),
    mark_canvas_rect(x => left_x + 3, y => top_y + 3, width => 24, height => 24, corner_radius => 4,
      fill => value(ink), stroke => '#64748b55', interactive => TRUE, id => 'chip',
      keys => ['pos']),
    mark_canvas_rect(x => left_x + 1, y => top_y + 1, width => 28, height => 28, corner_radius => 5,
      fill => 'transparent', role => 'color-cursor', interactive => FALSE WHERE IF(custom, ink = draft.paint, pos = draft.idx)),
    mark_canvas_path(path => FORMAT('M%d %d l4 4 l8 -8', left_x + 9, top_y + 15),
      fill => 'transparent', stroke_width => 2, interactive => FALSE,
      stroke => value(IF(tone.a < 0.5 OR (tone.v > 0.8 AND (tone.s < 0.4 OR tone.h BETWEEN 40 AND 180)),
        '#0f172a', 'white')) WHERE ink = draft.paint)
  ) AS chart;
END;

CREATE PRIVATE COMPONENT color_surface(
  OUT events STREAM (event PickerEvent),
  channel ColorChannel NOT AGGREGATE, draft PickerDraft NOT AGGREGATE
)
OPTIONS (focusable = TRUE)
BEGIN
  INSERT INTO events
  FROM STREAM_NEW(avenger.events)
  |> WHERE popup_session IS NOT NULL
  |> MATCH event
    WHEN { type: 'mouse_down', mark_id: 'surface', button: 'left', ... } THEN (
      |> SELECT NEW PickerEvent { kind: 'surface', part: channel, action: 'mouse_down', x: inverted.surface.x, y: inverted.surface.y } AS event
    )
    WHEN { type: 'cursor_moved', ... } WHERE inverted.surface.x IS NOT NULL THEN (
      |> SELECT NEW PickerEvent { kind: 'surface', part: channel, action: 'cursor_moved', x: inverted.surface.x, y: inverted.surface.y } AS event
    )
    WHEN { type: 'mouse_up', button: 'left', ... } | { type: 'mouse_cancel' } | { type: 'reload' } | { type: 'blur', ... } THEN (
      |> SELECT NEW PickerEvent { kind: 'surface', part: channel, action: event.type, x: inverted.surface.x, y: inverted.surface.y } AS event
    )
    WHEN { type: 'key_press', key, ... } WHERE key IN ('ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End', 'PageUp', 'PageDown', 'Enter') THEN (
      |> SELECT NEW PickerEvent { kind: 'surface', part: channel, action: key, x: inverted.surface.x, y: inverted.surface.y } AS event
    )
  END;

  -- One strip per column. The field adds a translucent black row at each
  -- brightness level, keeping the number of marks linear in width + height.
  FROM UNNEST(GENERATE_ARRAY(0, IF(channel = 'field', 239, 191))) AS i
  |> EXTEND IFNULL(draft.hsv, COLOR_TO_HSV('#356ad4')) AS tone
  |> EXTEND channel = 'field' AS plane, channel = 'hue' AS rainbow
  |> EXTEND IF(plane, 120, 20) AS tall, IF(plane, 0, 4) AS top_y, IF(plane, 120, 12) AS bar,
            CASE WHEN plane OR channel = 'sat' THEN tone.s
                 WHEN rainbow THEN tone.h / 360
                 WHEN channel = 'brightness' THEN tone.v
                 ELSE tone.a END AS fraction
  |> EXTEND IF(plane, 240, 192) AS span_x
  |> EXTEND GREATEST(7, LEAST(span_x - 7, span_x * fraction)) AS cursor_x,
            IF(plane, GREATEST(7, LEAST(113, (1 - tone.v) * 120)), 10) AS cursor_y
  |> AGGREGATE layout(
    layer(
      mark_canvas_rect(x => MOD(i, 32) * 6, y => 4 + DIV(i, 32) * 6, width => 6, height => 6,
        fill => value(IF(MOD(i + DIV(i, 32), 2) = 0, 'white', '#cbd5e1')), interactive => FALSE,
        coord => canvas(view_box => IF(channel = 'field', [240.0, 120.0], [192.0, 20.0])) WHERE channel = 'alpha' AND i < 64),
      mark_canvas_rect(x => i, y => top_y, width => IF(channel = 'alpha', 1.0, 1.5), height => bar,
        fill => value(CASE WHEN plane THEN COLOR_FROM_HSV(tone.h, i / 239.0, 1)
                           WHEN rainbow THEN COLOR_FROM_HSV(i * 360.0 / 191, 1, 1)
                           WHEN channel = 'sat' THEN COLOR_FROM_HSV(tone.h, i / 191.0, tone.v)
                           WHEN channel = 'brightness' THEN COLOR_FROM_HSV(tone.h, tone.s, i / 191.0)
                           ELSE COLOR_FROM_HSV(tone.h, tone.s, tone.v, LEAST(1.0, i / 191.0)) END),
        interactive => FALSE),
      mark_canvas_rect(x => 0, y => i, width => 240, height => 1,
        fill => value(COLOR_FROM_HSV(0, 0, 0, LEAST(1.0, i / 119.0))), interactive => FALSE WHERE plane AND i < 120),
      mark_canvas_rect(x => 0, y => 0, width => span_x, height => tall, fill => 'transparent',
        id => 'surface', interactive => TRUE WHERE i = 0),
      mark_canvas_symbol(x => cursor_x, y => cursor_y, size => 140,
        fill => value(IF(plane, 'transparent', 'white')), stroke => '#0f172a', stroke_width => 1,
        interactive => FALSE WHERE i = 0),
      mark_canvas_symbol(x => cursor_x, y => cursor_y, size => 90,
        fill => 'transparent', stroke => 'white', stroke_width => 2, interactive => FALSE WHERE i = 0 AND plane)
    ),
    IF(channel = 'field', NULL, text_box(IF(channel = 'hue',
       FORMAT('%.0f°', draft.hsv.h), CASE channel
         WHEN 'sat' THEN FORMAT('S %.0f%%', draft.hsv.s * 100)
         WHEN 'brightness' THEN FORMAT('V %.0f%%', draft.hsv.v * 100)
         ELSE FORMAT('%.0f%%', draft.hsv.a * 100) END), min_width => 42, text_align => 'end')),
    gap => 6, align_items => 'center'
  ) AS chart;
END;

CREATE PRIVATE FUNCTION picker_hsv(ink STRING, prior_hue FLOAT64) AS (
  WITH(t AS COLOR_TO_HSV(ink), REPLACE_FIELDS(t, IF(t.s = 0, prior_hue, t.h) AS h))
);

CREATE PRIVATE FUNCTION picker_step(v FLOAT64, limit_at FLOAT64, action STRING, point FLOAT64) AS (
  GREATEST(0.0, LEAST(limit_at, CASE action
    WHEN 'Home' THEN 0.0 WHEN 'End' THEN limit_at
    WHEN 'PageUp' THEN v + 10 WHEN 'PageDown' THEN v - 10
    WHEN 'ArrowUp' THEN v + 1 WHEN 'ArrowRight' THEN v + 1
    WHEN 'ArrowDown' THEN v - 1 WHEN 'ArrowLeft' THEN v - 1
    ELSE IFNULL(point * limit_at, v) END))
);

-- Keep floating point channels throughout the gesture. Converting the last
-- sample back to HSV would lose the hue on gray and saturation on black.
CREATE PRIVATE FUNCTION picker_move(
  d PickerDraft, part ColorChannel, action STRING, x FLOAT64, y FLOAT64
) AS (
  WITH(t AS d.hsv, p AS x / IF(part = 'field', 240.0, 192.0),
    changed AS CASE part
      WHEN 'field' THEN REPLACE_FIELDS(t,
        IF(action IN ('ArrowUp', 'ArrowDown', 'PageUp', 'PageDown'), t.s,
          picker_step(t.s * 100, 100, action, p) / 100) AS s,
        IF(action IN ('ArrowLeft', 'ArrowRight', 'Home', 'End'), t.v,
          picker_step(t.v * 100, 100, action, 1 - y / 120.0) / 100) AS v)
      WHEN 'sat' THEN REPLACE_FIELDS(t, picker_step(t.s * 100, 100, action, p) / 100 AS s)
      WHEN 'brightness' THEN REPLACE_FIELDS(t, picker_step(t.v * 100, 100, action, p) / 100 AS v)
      WHEN 'hue' THEN REPLACE_FIELDS(t, picker_step(t.h, 360, action, p) AS h)
      ELSE REPLACE_FIELDS(t, picker_step(t.a * 100, 100, action, p) / 100 AS a) END,
    ink AS COLOR_FROM_HSV(changed.h, changed.s, changed.v, changed.a),
    REPLACE_FIELDS(d, changed AS hsv, ink AS paint, ink AS line, TRUE AS valid,
      IF(action IN ('mouse_down', 'cursor_moved'), part, CAST(NULL AS ColorChannel)) AS drag))
);

CREATE PRIVATE FUNCTION picker_edit(
  d PickerDraft, e PickerEvent, colors ARRAY<STRING>, custom BOOL, opacity BOOL
) AS (
  MATCH e
    WHEN { kind: 'clear' } THEN REPLACE_FIELDS(d, CAST(NULL AS STRING) AS paint, '' AS line, TRUE AS valid)
    WHEN { kind: 'input', text } THEN WITH(
      digits AS IF(STARTS_WITH(text, '#'), SUBSTR(text, 2), text),
      ink AS IF(REGEXP_CONTAINS(digits, r'^[0-9a-fA-F]+$')
        AND (LENGTH(digits) IN (3, 6) OR (opacity AND LENGTH(digits) IN (4, 8))),
                COLOR_HEX(CONCAT('#', digits)), NULL),
      IF(ink IS NULL, REPLACE_FIELDS(d, text AS line, FALSE AS valid),
        REPLACE_FIELDS(d, ink AS paint, text AS line, TRUE AS valid, picker_hsv(ink, d.hsv.h) AS hsv)))
    WHEN { kind: 'palette', action, pos AS raw_pos, ... } THEN WITH(
      -- A hex or field edit can select a different swatch. Resume there
      -- when the user returns to the palette with the keyboard.
      current_idx AS IF(custom, IFNULL(ARRAY_OFFSET(colors, d.paint), d.idx), d.idx),
      last_idx AS ARRAY_LENGTH(colors) - 1,
      pos AS GREATEST(0, LEAST(last_idx, CASE action
        WHEN 'click' THEN raw_pos
        WHEN 'Home' THEN 0 WHEN 'End' THEN last_idx
        WHEN 'ArrowLeft' THEN current_idx - 1 WHEN 'ArrowRight' THEN current_idx + 1
        WHEN 'ArrowUp' THEN current_idx - 8 WHEN 'ArrowDown' THEN current_idx + 8 ELSE current_idx END)),
      ink AS colors[SAFE_OFFSET(pos)],
      IF(custom OR action IN ('click', 'Enter', 'Space'),
        REPLACE_FIELDS(d, pos AS idx, ink AS paint, ink AS line, TRUE AS valid, picker_hsv(ink, d.hsv.h) AS hsv),
        REPLACE_FIELDS(d, pos AS idx)))
    WHEN { kind: 'surface', part, action, x, y, ... } THEN CASE
      WHEN action = 'Enter' THEN d
      WHEN action IN ('mouse_up', 'mouse_cancel', 'blur', 'reload') THEN REPLACE_FIELDS(d, CAST(NULL AS ColorChannel) AS drag)
      WHEN action = 'cursor_moved' AND (d.drag IS DISTINCT FROM part OR x IS NULL) THEN d
      ELSE picker_move(d, part, action, x, y)
    END
    ELSE d
  END
);

CREATE PRIVATE COMPONENT color_actions(
  OUT events STREAM (event PickerEvent),
  saved STRING NOT AGGREGATE, draft PickerDraft NOT AGGREGATE,
  custom BOOL NOT AGGREGATE, clear_name STRING NOT AGGREGATE
)
BEGIN
  CREATE STREAM hex_edits (value STRING);
  CREATE STREAM hex_submits (value STRING);
  CREATE STREAM button_clicks (value 'clear' | 'cancel' | 'apply');

  CREATE STREAM action_rows AS (
    FROM STREAM_MERGE(
      (FROM hex_edits
       |> SELECT NEW PickerEvent { kind: 'input', text: value } AS event),
      (FROM hex_submits
       |> SELECT NEW PickerEvent { kind: 'submit' } AS event),
      (FROM button_clicks
       |> SELECT CASE value
         WHEN 'clear' THEN NEW PickerEvent { kind: 'clear' }
         WHEN 'cancel' THEN NEW PickerEvent { kind: 'cancel' }
         WHEN 'apply' THEN NEW PickerEvent { kind: 'apply' }
       END AS event)
    )
  );

  INSERT INTO events
  FROM STREAM_NEW(action_rows)
  |> DROP seq;

  FROM one_row
  |> EXTEND IF(draft.ticket IS NULL, COALESCE(COLOR_HEX(saved), saved, ''), draft.line) AS shown
  |> SELECT layout(
    IF(custom, layout(
      text_box(IF(IFNULL(draft.valid, COLOR_HEX(saved) IS NOT NULL OR saved IS NULL) OR (shown = '' AND saved IS NULL), 'Hex', 'Invalid'), id => 'hex_label'),
      item(text_input(IF(draft.ticket IS NULL, COALESCE(COLOR_HEX(saved), saved, ''), draft.line),
                      on_input => &hex_edits, on_submit => &hex_submits, title => '', id => 'hex'),
           flex_grow => 1, min_width => 0),
      align_items => 'center', gap => 6
    ), NULL),
    layout(
      IF(clear_name IS NOT NULL, button(clear_name, on_click => &button_clicks, value => 'clear', id => 'clear'), NULL),
      IF(custom, button('Cancel', on_click => &button_clicks, value => 'cancel', id => 'cancel'), NULL),
      IF(custom, button('Apply', on_click => &button_clicks, value => 'apply', id => 'apply',
         disabled => NOT IFNULL(draft.valid, FALSE) OR (draft.paint IS NOT DISTINCT FROM COLOR_HEX(saved)
            AND (draft.paint IS NOT NULL OR saved IS NULL))), NULL),
      flex_wrap => 'wrap', justify_content => 'end', align_items => 'center', gap => 6
    ),
    flex_direction => 'column', gap => 10
  ) AS chart;
END;

CREATE PUBLIC COMPONENT color_picker(
  value STRING NOT AGGREGATE OPTIONS (description = 'The current CSS color. NULL means unset.'),
  OUT on_change STREAM (value STRING) DEFAULT NULL
    OPTIONS (description = 'Stream that receives committed CSS colors (or NULL when cleared).'),
  palette ARRAY<STRING> DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Swatches in display order. NULL uses the standard palette. [] hides it.'),
  title STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Caption above the color. Defaults to the value argument name. An empty string hides it.'),
  allow_custom BOOL DEFAULT TRUE NOT AGGREGATE
    OPTIONS (description = 'Show the editor. FALSE commits a swatch immediately.'),
  alpha BOOL DEFAULT FALSE NOT AGGREGATE
    OPTIONS (description = 'Offer opacity editing even when all colors are opaque.'),
  clear_label STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Label for an optional action that clears the color to NULL.'),
  disabled BOOL DEFAULT FALSE NOT AGGREGATE OPTIONS (description = 'Prevent interaction with the picker.')
)
OPTIONS (
  stylesheet = './controls/color_picker.css',
  description = 'Choose a color from swatches or edit it with a color field and hex input.'
)
BEGIN
  DECLARE colors ARRAY<STRING>;
  DECLARE settings STRING;
  DECLARE opacity BOOL;
  DECLARE picker_state PickerState DEFAULT { kind: 'closed', receipt: CAST(NULL AS STRING) };
  DECLARE draft PickerDraft;
  DECLARE finished STRING;

  CREATE STREAM picker_events (event PickerEvent);
  CREATE STREAM updates (
    raw STRING,
    changed BOOL,
    state PickerState
  );

  SET colors = CASE
    WHEN TRIM(clear_label) = '' THEN ERROR('color_picker needs a nonempty clear_label')
    WHEN NOT allow_custom AND ARRAY_LENGTH(palette) = 0 THEN ERROR('color_picker needs a palette when allow_custom is FALSE')
    ELSE ARRAY(
      FROM UNNEST(IFNULL(palette, [
        '#1e293b', '#475569', '#94a3b8', '#e2e8f0', '#f43f5e', '#ea580c', '#f59e0b', '#eab308',
        '#15803d', '#0d9488', '#0891b2', '#0284c7', '#356ad4', '#4f46e5', '#9333ea', '#db2777'
      ])) AS swatch WITH OFFSET AS pos
      |> EXTEND IFNULL(COLOR_HEX(swatch), ERROR(FORMAT('Invalid color at palette offset %d', pos))) AS ink
      |> AGGREGATE MIN(pos) AS first_at GROUP BY ink
      |> ORDER BY first_at
      |> SELECT ink)
    END;
  -- A receipt closes only the opening it belongs to. A changed binding or
  -- configuration also invalidates any pending confirmation.
  SET settings = FORMAT('%T', STRUCT(colors, allow_custom, alpha, clear_label, disabled, title));
  SET opacity = alpha OR IFNULL(LENGTH(COLOR_HEX(value)) = 9, FALSE)
    OR ARRAY_LENGTH(ARRAY_FILTER(colors, c -> LENGTH(c) = 9)) > 0;

  INSERT INTO picker_events
  FROM STREAM_NEW(avenger.events)
  |> MATCH event
    WHEN { type: 'popup_open', ... } THEN (
      |> SELECT NEW PickerEvent { kind: 'popup_open', ticket: popup_session } AS event
    )
    WHEN { type: 'popup_close', ... } THEN (
      |> SELECT NEW PickerEvent { kind: 'popup_close' } AS event
    )
  END;

  INSERT INTO updates
  FROM STREAM_NEW(picker_events)
  |> AGGREGATE ARRAY_AGG(event ORDER BY seq) AS batch
  |> WHERE ARRAY_LENGTH(batch) > 0
  |> EXTEND (batch).ARRAY_REDUCE(
       STRUCT(
         avenger.previous.value AS raw,
         FALSE AS changed,
         avenger.previous.picker_state AS state
       ),
       (s, e) -> MATCH e
         WHEN { kind: 'popup_open', ticket } THEN WITH(
           ink AS COLOR_HEX(s.raw),
           seed AS COALESCE(ink, colors[SAFE_OFFSET(0)], '#356ad4'),
           REPLACE_FIELDS(s, NEW PickerState {
             kind: 'open',
             draft: STRUCT(
               ticket,
               s.raw AS original,
               settings AS configuration,
               ink AS paint,
               COALESCE(ink, s.raw, '') AS line,
               ink IS NOT NULL AS valid,
               picker_hsv(seed, 210) AS hsv,
               IFNULL(ARRAY_OFFSET(colors, ink), 0) AS idx,
               CAST(NULL AS ColorChannel) AS drag
             )
           } AS state)
         )
         ELSE MATCH s.state
           WHEN { kind: 'closed', ... } THEN s
           WHEN { kind: 'open', draft AS d } THEN CASE
             WHEN e.kind IN ('popup_close', 'cancel') OR s.raw IS DISTINCT FROM d.original OR d.configuration != settings
               THEN REPLACE_FIELDS(s, NEW PickerState { kind: 'closed', receipt: d.ticket } AS state)
             ELSE WITH(
               next_d AS picker_edit(d, e, colors, allow_custom,
                 alpha OR IFNULL(LENGTH(COLOR_HEX(s.raw)) = 9, FALSE) OR ARRAY_LENGTH(ARRAY_FILTER(colors, c -> LENGTH(c) = 9)) > 0),
               accept AS MATCH e
                 WHEN { kind: 'apply' } | { kind: 'submit', ... } THEN TRUE
                 WHEN { kind: 'clear' } THEN NOT allow_custom
                 WHEN { kind: 'palette', action, ... } THEN action = 'Enter' OR (NOT allow_custom AND action IN ('click', 'Space'))
                 WHEN { kind: 'surface', action, ... } THEN action = 'Enter'
                 ELSE FALSE
               END,
               IF(accept AND next_d.valid,
                 REPLACE_FIELDS(s, IF(next_d.paint IS NOT NULL AND next_d.paint = COLOR_HEX(s.raw), s.raw, next_d.paint) AS raw,
                   TRUE AS changed, NEW PickerState { kind: 'closed', receipt: d.ticket } AS state),
                 REPLACE_FIELDS(s, NEW PickerState { kind: 'open', draft: next_d } AS state)))
           END
         END
       END
     ) AS res
  |> SELECT res.raw, res.changed, res.state;

  SET (picker_state, draft, finished) = STREAM_REDUCE(
    updates,
    STRUCT(
      avenger.previous.picker_state AS state,
      avenger.previous.draft AS draft,
      avenger.previous.finished AS receipt
    ),
    (_, u) -> STRUCT(
      u.state AS state,
      MATCH u.state
        WHEN { kind: 'open', draft AS d } THEN d
        WHEN { kind: 'closed', ... } THEN CAST(NULL AS PickerDraft)
      END AS draft,
      MATCH u.state
        WHEN { kind: 'open', ... } THEN CAST(NULL AS STRING)
        WHEN { kind: 'closed', receipt } THEN receipt
      END AS receipt
    )
  );

  INSERT INTO on_change
  FROM STREAM_NEW(updates)
  |> WHERE changed
  |> SELECT raw AS value;

  FROM UNNEST(GENERATE_ARRAY(0, 15)) AS cell
  |> EXTEND COLOR_HEX(value) AS ink
  |> EXTEND IF(draft.ticket IS NULL, ink, draft.paint) AS sample
  |> AGGREGATE layout(
    IF(IFNULL(title, ARGUMENT_TITLE(value)) != '',
       text_box(IFNULL(title, ARGUMENT_TITLE(value)), syntax => 'plain', id => 'caption'), NULL),
    popup(
      layout(
        layer(
          mark_canvas_rect(x => MOD(cell, 4) * 6, y => DIV(cell, 4) * 5.5, width => 6, height => 5.5,
            fill => value(IF(MOD(cell + DIV(cell, 4), 2) = 0, 'white', '#cbd5e1')), interactive => FALSE,
            coord => canvas(view_box => [24, 22]) WHERE LENGTH(ink) = 9 OR LENGTH(sample) = 9),
          mark_canvas_rect(x => cell * 12, y => 0, width => 12, height => 22,
            fill => value(IFNULL(IF(cell = 0, ink, sample), 'transparent')), interactive => FALSE WHERE cell < 2),
          mark_canvas_rect(x => 0, y => 0, width => 24, height => 22, corner_radius => 2,
            fill => 'transparent', stroke => '#64748b88', interactive => FALSE WHERE cell = 0),
          mark_canvas_path(path => 'M2 20 L22 2', stroke => '#64748b', stroke_width => 2,
            interactive => FALSE WHERE cell = 0 AND value IS NULL),
          mark_canvas_path(path => 'M12 4V14 M12 16V18', stroke => '#dc2626', stroke_width => 2,
            interactive => FALSE WHERE cell = 0 AND ink IS NULL AND value IS NOT NULL)
        ),
        item(text_box(COALESCE(IF(draft.ticket IS NULL, COLOR_HEX(value), draft.paint),
             IF(value IS NOT NULL AND COLOR_HEX(value) IS NULL AND NOT IFNULL(draft.valid, FALSE),
                'Invalid color',
             IFNULL(clear_label, 'Choose color…'))), syntax => 'plain', id => 'value'),
             flex_grow => 1, flex_basis => 0, min_width => 0),
        text_box(IF(draft.ticket IS NULL, '▾', '▴'), font_size => 16),
        align_items => 'center', gap => 8, classes => ['color-readout']
      ),
      layout(
        IF(ARRAY_LENGTH(colors) > 0, color_presets(&picker_events, colors, draft, allow_custom, id => 'presets'), NULL),
        IF(allow_custom, color_surface(&picker_events, 'field', draft, id => 'field'), NULL),
        IF(allow_custom, color_surface(&picker_events, 'sat', draft, id => 'saturation', classes => ['compact']), NULL),
        IF(allow_custom, color_surface(&picker_events, 'brightness', draft, id => 'brightness', classes => ['compact']), NULL),
        IF(allow_custom, color_surface(&picker_events, 'hue', draft, id => 'hue'), NULL),
        IF(allow_custom AND opacity, color_surface(&picker_events, 'alpha', draft, id => 'alpha'), NULL),
        color_actions(&picker_events, value, draft, allow_custom, clear_label, id => 'actions'),
        flex_direction => 'column', gap => 10, padding => 10, id => 'popup'
      ),
      id => 'trigger', disabled => disabled, close_session => IF(draft.ticket IS NOT NULL AND
        (draft.original IS DISTINCT FROM value OR draft.configuration != settings), draft.ticket, finished)
    ),
    flex_direction => 'column', gap => 6, align_items => 'start'
  ) AS chart;
END;

CREATE PUBLIC COMPONENT text_input(
  value STRING NOT AGGREGATE
    OPTIONS (description = 'Current text displayed in the field. NULL displays as empty.'),
  OUT on_input STREAM (value STRING) DEFAULT NULL
    OPTIONS (description = 'Stream that receives live text edits (or committed text in submit mode).'),
  OUT on_submit STREAM (value STRING) DEFAULT NULL
    OPTIONS (description = 'Stream that receives the text on each Enter press.'),
  title STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Plain caption above the field. Defaults to the value argument name. Use an empty string to hide it.'),
  placeholder STRING DEFAULT '' NOT AGGREGATE
    OPTIONS (description = 'Plain text shown when the field is empty.'),
  update 'input' | 'submit' DEFAULT 'input' NOT AGGREGATE
    OPTIONS (description = 'When to emit edits from the field.'),
  clear_on_submit BOOL DEFAULT FALSE NOT AGGREGATE
    OPTIONS (description = 'Clear the local draft after Enter in submit mode.'),
  initial_text STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Draft text to show in submit mode in place of `value`, without writing the submit target. Escape reverts to it.'),
  autofocus BOOL DEFAULT FALSE NOT AGGREGATE
    OPTIONS (description = 'Focus and select all when added to a focused chart with no focused control.'),
  disabled BOOL DEFAULT FALSE NOT AGGREGATE
    OPTIONS (description = 'Disable editing and keyboard focus.')
)
OPTIONS (
  stylesheet = './controls/text_input.css',
  description = 'Single-line text editor with live input and submit event streams.'
)
BEGIN
  DECLARE mode 'input' | 'submit' DEFAULT COALESCE(update, 'input');
  CREATE STREAM edits AS (
    FROM avenger.events
    |> WHERE event.type IN ('input', 'submit') AND event.mark_id = 'editor'
    |> SELECT event.type AS type, keys.editor.text AS text
  );

  INSERT INTO on_input
  FROM STREAM_NEW(edits)
  |> WHERE type = IF(mode = 'submit', 'submit', 'input')
  |> SELECT text AS value;

  INSERT INTO on_submit
  FROM STREAM_NEW(edits)
  |> WHERE type = 'submit'
  |> SELECT text AS value;

  FROM one_row
  |> EXTEND COALESCE(title, ARGUMENT_TITLE(value), '') AS caption
  |> EXTEND widgets.text_field(
       COALESCE(IF(mode = 'submit', initial_text, NULL), value, ''),
       id => 'editor',
       placeholder => COALESCE(placeholder, ''),
       update => mode,
       clear_on_submit => COALESCE(clear_on_submit, FALSE),
       autofocus => COALESCE(autofocus, FALSE),
       disabled => COALESCE(disabled, FALSE)
     ) AS field_view
  |> SELECT IF(
       caption != '',
       layout(text_box(caption, syntax => 'plain'), field_view, flex_direction => 'column', gap => 4),
       field_view
     ) AS chart;
END;
