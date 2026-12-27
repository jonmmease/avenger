IMPORT MODULE avenger.controls.*;
DECLARE submitted_text STRING DEFAULT '' WITH STREAM;
DECLARE submissions INT64 DEFAULT 0;
DECLARE new_text STRING DEFAULT '' WITH STREAM;
DECLARE adds INT64 DEFAULT 0;
DECLARE editing INT64;
DECLARE seed STRING;
DECLARE started BOOL DEFAULT FALSE;

CREATE STREAM edit_submits (value STRING);
CREATE STREAM add_submits (value STRING);

INSERT INTO submitted_text FROM STREAM_NEW(edit_submits) |> SELECT value;
INSERT INTO new_text FROM STREAM_NEW(add_submits) |> SELECT value;

SET submissions = avenger.previous.submissions + (
    FROM STREAM_NEW(edit_submits) |> AGGREGATE count(*)
);
SET adds = avenger.previous.adds + (
    FROM STREAM_NEW(add_submits) |> AGGREGATE count(*)
);

-- A submission is a snapshot. Consume the latest text once even if several
-- Enter presses arrived together. Only the previous editor owns that text.
CREATE TABLE tasks (task_id INT64, description STRING, done BOOL, pos INT64) AS (
    FROM avenger.previous.tasks AS tasks
    |> WITH ev AS (FROM STREAM_NEW(avenger.events))
    |> LEFT JOIN (
        FROM ev
        |> WHERE event.type = 'click' AND event.button = 'left' AND event.mark_id = 'toggle'
        |> SELECT keys.toggle.task_id AS hit
        |> AGGREGATE count(*) AS presses GROUP BY hit
       ) AS clicks ON tasks.task_id = clicks.hit
    |> SELECT
        task_id,
        if(
            task_id = avenger.previous.editing
                AND submissions > avenger.previous.submissions
                AND trim(submitted_text) != '',
            submitted_text,
            description,
        ) AS description,
        if(mod(ifnull(presses, 0), 2) = 1, NOT done, done) AS done,
        pos,
    |> LEFT JOIN (
        FROM ev
        |> WHERE event.type = 'click' AND event.button = 'left' AND event.mark_id = 'remove'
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
        |> WHERE adds > avenger.previous.adds AND trim(new_text) != ''
        |> SELECT 2 + adds AS task_id, new_text AS description, FALSE AS done, 2 + adds AS pos
       )
);

-- Finish or cancel the active edit before opening another. Blur and Tab
-- preserve the draft. A plain Enter key event is not proof of a submission.
SET editing = (
    FROM one_row
    |> WITH ev AS (FROM STREAM_NEW(avenger.events))
    |> SELECT CASE
        WHEN avenger.previous.editing IS NOT NULL
            AND (
                FROM tasks
                |> WHERE task_id = avenger.previous.editing
                |> AGGREGATE count(*)
            )
                = 0 THEN NULL
        WHEN submissions > avenger.previous.submissions THEN NULL
        WHEN avenger.previous.editing IS NOT NULL
            AND (
                FROM ev
                |> WHERE event.type = 'key_press' AND event.key = 'Escape' AND event.focused = 'editor'
                |> AGGREGATE count(*)
            )
                > 0 THEN NULL
        WHEN avenger.previous.editing IS NOT NULL THEN avenger.previous.editing
        ELSE (
            FROM ev
            |> WHERE event.type = 'double_click' AND event.button = 'left' AND event.mark_id = 'description'
            |> JOIN tasks ON keys.description.task_id = tasks.task_id
            |> ORDER BY seq DESC
            |> LIMIT 1
            |> SELECT keys.description.task_id
        )
    END
);
SET started = TRUE;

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
        |> SELECT text_input(
            value => submitted_text,
            on_submit => &edit_submits,
            id => 'editor',
            update => 'submit',
            initial_text => seed,
            autofocus => TRUE,
            title => '',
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
    |> SELECT text_input(
        value => new_text,
        on_submit => &add_submits,
        id => 'add',
        update => 'submit',
        clear_on_submit => TRUE,
        placeholder => 'Add a task',
        title => '',
       ) AS item
    |> EXTEND 0 AS pos
    |> SELECT pos, item
   )
|> AGGREGATE vconcat_agg(item, gap => 4 ORDER BY pos) AS chart
