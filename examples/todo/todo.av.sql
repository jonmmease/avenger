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

CREATE TABLE tasks (task_id INT64, description STRING, done BOOL) OPTIONS (every = 'frame') AS (
  FROM avenger.previous.tasks AS tasks
  |> LEFT JOIN (
    FROM avenger.new_events
    |> WHERE type = 'click' AND mark_id = 'toggle'
    |> SELECT keys.toggle.task_id AS hit
    |> AGGREGATE COUNT(*) AS presses GROUP BY hit
  ) AS clicks ON tasks.task_id = clicks.hit
  |> SELECT task_id, IF(task_id = avenger.previous.editing AND submissions > avenger.previous.seen,
                         submitted_text, description) AS description,
            IF(MOD(IFNULL(presses, 0), 2) = 1, NOT done, done) AS done
  |> LEFT JOIN (
    FROM avenger.new_events
    |> WHERE type = 'click' AND mark_id = 'remove'
    |> SELECT keys.remove.task_id AS gone
  ) AS deletes ON task_id = deletes.gone
  |> WHERE gone IS NULL
  |> SELECT task_id, description, done
  |> UNION ALL (
    FROM UNNEST([1,2]) AS task_id |> WHERE NOT avenger.previous.started
    |> SELECT task_id, 'Buy milk' AS description, FALSE AS done
  )
  |> UNION ALL (
    FROM one_row
    |> WHERE adds > avenger.previous.seen_adds AND TRIM(new_text) != ''
    |> SELECT 2 + adds AS task_id, new_text AS description, FALSE AS done
  )
);

SET editing = CASE
    WHEN avenger.previous.editing IS NOT NULL AND (FROM tasks |> WHERE task_id = avenger.previous.editing |> AGGREGATE COUNT(*)) = 0 THEN NULL
    WHEN submissions > avenger.previous.seen THEN NULL
    WHEN avenger.previous.editing IS NOT NULL THEN avenger.previous.editing
    ELSE (FROM avenger.new_events
          |> WHERE type = 'double_click' AND button = 'left' AND mark_id = 'description'
          |> ORDER BY seq DESC |> LIMIT 1 |> SELECT keys.description.task_id)
  END OPTIONS (every = 'frame');
SET seen = submissions OPTIONS (every = 'frame');
SET seen_adds = adds OPTIONS (every = 'frame');
SET started = TRUE OPTIONS (every = 'frame');

SET seed = IFNULL((FROM tasks |> WHERE task_id = editing |> SELECT description), '');

CREATE TABLE sides AS (
  FROM tasks
  |> AGGREGATE
      mark_text(id => 'toggle', keys => ['task_id'], x => value(0.5), y => value(IF(done, 0.5, 0.5 + 2.0 / 28)),
                text => IF(done, '●', '○'), width => 28, height => 28) AS chk,
      mark_text(id => 'remove', keys => ['task_id'], x => value(0.5), y => value(0.5),
                text => '×', width => 28, height => 28) AS del
     GROUP BY task_id
  |> AGGREGATE facet_row(chk, task_id) AS toggle_cell, facet_row(del, task_id) AS remove_cell
     GROUP BY task_id
);

FROM (
  FROM tasks
  |> WHERE editing IS NULL OR task_id != editing
  |> AGGREGATE mark_text(id => 'description', keys => ['task_id'], x => value(10.0 / 240), y => value(0.5),
                           text => description, align => 'left', width => 240, height => 28) AS part
     GROUP BY task_id
  |> AGGREGATE facet_row(part, task_id) AS part GROUP BY task_id
  |> SELECT part, task_id AS pos
  |> UNION ALL (
    FROM one_row
    |> AGGREGATE text_input(&submitted_text, id => 'editor', update => 'submit',
                            submissions => &submissions, placeholder => seed,
                            title => FALSE, width => 240) AS part
    |> WHERE editing IS NOT NULL
    |> EXTEND editing AS pos
  )
)
|> JOIN sides ON pos = sides.task_id
|> SELECT pos, hconcat(toggle_cell, part, remove_cell, gap => 4, tracks => [28, 240, 28]) AS item
|> UNION ALL (
  FROM one_row
  |> AGGREGATE text_input(&new_text, submissions => &adds, id => 'add', update => 'submit',
                          clear_on_submit => TRUE, placeholder => 'Add a task',
                          title => FALSE, width => 304) AS item
  |> EXTEND 0 AS pos
  |> SELECT pos, item
)
|> AGGREGATE vconcat_agg(item, gap => 4 ORDER BY pos) AS chart
