IMPORT MODULE avenger.controls.*;
DECLARE submitted_text STRING DEFAULT '';
DECLARE submissions INT64;
DECLARE new_text STRING DEFAULT '';
DECLARE adds INT64;
DECLARE seen_adds INT64 DEFAULT 0;
DECLARE seen INT64 DEFAULT 0;
DECLARE editing INT64;
DECLARE seed STRING;
DECLARE started BOOL DEFAULT FALSE;

-- A submission is a snapshot. Consume the latest text once even if several
-- Enter presses arrived together. Only the previous editor owns that text.
CREATE TABLE tasks (task_id INT64, description STRING, done BOOL, pos INT64)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.tasks AS tasks
    |> LEFT JOIN (
        FROM avenger.new_events
        |> WHERE type = 'click' AND button = 'left' AND mark_id = 'toggle'
        |> SELECT keys.toggle.task_id AS hit
        |> AGGREGATE count(*) AS presses GROUP BY hit
       ) AS clicks ON tasks.task_id = clicks.hit
    |> SELECT
        task_id,
        if(
            task_id = avenger.previous.editing
                AND submissions > avenger.previous.seen
                AND trim(submitted_text) != '',
            submitted_text,
            description,
        ) AS description,
        if(mod(ifnull(presses, 0), 2) = 1, NOT done, done) AS done,
        pos,
    |> LEFT JOIN (
        FROM avenger.new_events
        |> WHERE type = 'click' AND button = 'left' AND mark_id = 'remove'
        |> SELECT keys.remove.task_id AS gone
       ) AS deletes ON task_id = deletes.gone
    |> WHERE gone IS NULL
    |> SELECT task_id, description, done, pos
    |> UNION ALL (
        FROM UNNEST([1, 2]) AS task_id
        |> WHERE NOT avenger.previous.started
        |> SELECT task_id, 'Buy milk' AS description, FALSE AS done, task_id AS pos
       )
    |> UNION ALL (
        FROM one_row
        |> WHERE adds > avenger.previous.seen_adds AND trim(new_text) != ''
        |> SELECT 2 + adds AS task_id, new_text AS description, FALSE AS done, 2 + adds AS pos
       )
);

-- Finish or cancel the active edit before opening another. Blur and Tab
-- preserve the draft. A plain Enter key event is not proof of a submission.
SET editing = CASE
    WHEN avenger.previous.editing IS NOT NULL
        AND (
            FROM tasks
            |> WHERE task_id = avenger.previous.editing
            |> AGGREGATE count(*)
        )
            = 0 THEN NULL
    WHEN submissions > avenger.previous.seen THEN NULL
    WHEN avenger.previous.editing IS NOT NULL
        AND (
            FROM avenger.new_events
            |> WHERE type = 'key_press' AND key = 'Escape' AND focused = 'editor'
            |> AGGREGATE count(*)
        )
            > 0 THEN NULL
    WHEN avenger.previous.editing IS NOT NULL THEN avenger.previous.editing
    ELSE (
        FROM avenger.new_events
        |> WHERE type = 'double_click' AND button = 'left' AND mark_id = 'description'
        |> JOIN tasks ON keys.description.task_id = tasks.task_id
        |> ORDER BY seq DESC
        |> LIMIT 1
        |> SELECT keys.description.task_id
    )
END OPTIONS (every = 'frame');
SET seen = submissions OPTIONS (every = 'frame');
SET seen_adds = adds OPTIONS (every = 'frame');
SET started = TRUE OPTIONS (every = 'frame');

SET seed = ifnull(
    (
        FROM tasks
        |> WHERE task_id = editing
        |> SELECT description
    ),
    '',
);

-- Each facet gives its hit rectangle the task's identity. The glyph itself
-- is decorative. Keep both side actions in place while the center changes.
CREATE TABLE sides AS (
    FROM tasks
    |> AGGREGATE
        layer(
            mark_rect(
                id => 'toggle',
                keys => ['task_id'],
                fill_opacity => 0,
                x => value(0),
                x2 => value(1),
                y => value(0),
                y2 => value(1),
            ),
            mark_text(
                x => value(0.5),
                y => value(if(done, 0.5, 0.5 + 2.0 / 28)),
                text => if(done, '●', '○'),
                size => 22,
                interactive => FALSE,
            ),
            width => 28,
            height => 28,
        ) AS chk,
        layer(
            mark_rect(
                id => 'remove',
                keys => ['task_id'],
                fill_opacity => 0,
                x => value(0),
                x2 => value(1),
                y => value(0),
                y2 => value(1),
            ),
            mark_text(
                x => value(0.5),
                y => value(0.5),
                text => '×',
                size => 22,
                interactive => FALSE,
            ),
            width => 28,
            height => 28,
        ) AS del,
       GROUP BY task_id
    |> AGGREGATE facet_row(chk, task_id) AS toggle_cell, facet_row(del, task_id) AS remove_cell
       GROUP BY task_id
);

-- One editor and one writer, regardless of the number of tasks. The label
-- and the field share a 240 px track, a 10 px inset and a 14 px font.
FROM (
    FROM tasks
    |> WHERE editing IS NULL OR task_id != editing
    |> AGGREGATE layer(
        mark_rect(
            id => 'description',
            keys => ['task_id'],
            fill_opacity => 0,
            x => value(0),
            x2 => value(1),
            y => value(0),
            y2 => value(1),
        ),
        mark_text(
            x => value(10.0 / 240),
            y => value(0.5),
            text => description,
            align => 'left',
            width => 220,
            white_space => 'nowrap',
            max_lines => 1,
            text_overflow => 'ellipsis',
            interactive => FALSE,
        ),
        width => 240,
        height => 28,
       ) AS part
       GROUP BY task_id
    |> AGGREGATE facet_row(part, task_id) AS part GROUP BY task_id
    |> SELECT part, task_id
    |> UNION ALL (
        FROM one_row
        |> AGGREGATE text_input(
            &submitted_text,
            id => 'editor',
            update => 'submit',
            submissions => &submissions,
            initial_text => seed,
            autofocus => TRUE,
            title => FALSE,
            width => 240,
           ) AS part
        |> WHERE editing IS NOT NULL
        |> EXTEND editing AS task_id
       )
)
|> JOIN sides USING (task_id)
|> JOIN tasks USING (task_id)
|> SELECT pos, hconcat(toggle_cell, part, remove_cell, gap => 4, tracks => [28, 240, 28]) AS item
|> UNION ALL (
    FROM one_row
    |> AGGREGATE text_input(
        &new_text,
        submissions => &adds,
        id => 'add',
        update => 'submit',
        clear_on_submit => TRUE,
        placeholder => 'Add a task',
        title => FALSE,
        width => 304,
       ) AS item
    |> EXTEND 0 AS pos
    |> SELECT pos, item
   )
|> AGGREGATE vconcat_agg(item, gap => 4 ORDER BY pos) AS chart
