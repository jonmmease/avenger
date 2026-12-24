-- 7GUIs Task 5: CRUD (MVI with typed OUT-stream sources + relational table).
-- Demonstrates separating domain entity collection (`people` table) from UI form state (`model`),
-- live surname prefix filtering, single-select `listbox`, and conditional Update/Delete actions.

IMPORT MODULE avenger.controls.button;
IMPORT MODULE avenger.controls.listbox;
IMPORT MODULE avenger.controls.text_input;

-- ============================================================================
-- 1. Model & Domain Entity Table
-- ============================================================================

CREATE TYPE Model AS STRUCT<prefix STRING, selected_id INT64, name STRING, surname STRING, next_id INT64, op STRING, op_id INT64, op_seq INT64,>;

DECLARE model Model DEFAULT NEW Model {
    prefix: '',
    selected_id: CAST(NULL AS INT64),
    name: '',
    surname: '',
    next_id: 4,
    op: '',
    op_id: CAST(NULL AS INT64),
    op_seq: 0,
};

DECLARE started BOOL DEFAULT FALSE;

-- ============================================================================
-- 2. Intent (Component Output Streams -> Tagged `STREAM_MERGE`)
-- ============================================================================

CREATE STREAM prefix_edits (value STRING);
CREATE STREAM name_edits (value STRING);
CREATE STREAM surname_edits (value STRING);
CREATE STREAM selected_changes (value INT64);
CREATE STREAM crud_actions (value STRING);

CREATE STREAM intents AS (
    FROM stream_merge(
        (
            FROM prefix_edits
            |> SELECT 'set_prefix' AS action, value AS text, CAST(NULL AS INT64) AS id
        ),
        (
            FROM name_edits
            |> SELECT 'set_name' AS action, value AS text, CAST(NULL AS INT64) AS id
        ),
        (
            FROM surname_edits
            |> SELECT 'set_surname' AS action, value AS text, CAST(NULL AS INT64) AS id
        ),
        (
            FROM selected_changes
            |> SELECT 'select' AS action, CAST(NULL AS STRING) AS text, value AS id
        ),
        (
            FROM crud_actions
            |> SELECT value AS action, CAST(NULL AS STRING) AS text, CAST(NULL AS INT64) AS id
        ),
    )
);

-- ============================================================================
-- 3. Update (Model Reducer -> Relational `people` Table)
-- ============================================================================

CREATE STREAM model_updates (next_model Model);

INSERT INTO model_updates
FROM stream_new(intents) AS ev
|> LEFT JOIN avenger.previous.people AS p ON ev.action = 'select' AND p.id = ev.id
|> AGGREGATE array_agg(
    STRUCT(ev.action, ev.text, p.id AS pid, p.name AS pname, p.surname AS psurname),
    ORDER BY ev.seq
   ) AS batch
|> WHERE array_length(batch) > 0
|> SELECT (batch)
    .array_reduce(
        avenger.previous.model,
        (s, e) ->
            CASE e.action
                WHEN 'set_prefix' THEN replace_fields(s, e.text AS prefix, '' AS op)
                WHEN 'set_name' THEN replace_fields(s, e.text AS name, '' AS op)
                WHEN 'set_surname' THEN replace_fields(s, e.text AS surname, '' AS op)
                WHEN 'select' THEN if(
                    e.pid IS NOT NULL,
                    replace_fields(
                        s,
                        e.pid AS selected_id,
                        e.pname AS name,
                        e.psurname AS surname,
                        '' AS op,
                    ),
                    s,
                )
                WHEN 'create' THEN if(
                    trim(s.name) != '' AND trim(s.surname) != '',
                    replace_fields(
                        s,
                        s.next_id AS selected_id,
                        s.next_id + 1 AS next_id,
                        'create' AS op,
                        s.next_id AS op_id,
                        s.op_seq + 1 AS op_seq,
                    ),
                    s,
                )
                WHEN 'update' THEN if(
                    s.selected_id IS NOT NULL AND trim(s.name) != '' AND trim(s.surname) != '',
                    replace_fields(
                        s,
                        'update' AS op,
                        s.selected_id AS op_id,
                        s.op_seq + 1 AS op_seq,
                    ),
                    s,
                )
                WHEN 'delete' THEN if(
                    s.selected_id IS NOT NULL,
                    replace_fields(
                        s,
                        CAST(NULL AS INT64) AS selected_id,
                        '' AS name,
                        '' AS surname,
                        'delete' AS op,
                        s.selected_id AS op_id,
                        s.op_seq + 1 AS op_seq,
                    ),
                    s,
                )
                ELSE s
            END,
    ) AS next_model;

SET model = stream_reduce(model_updates, avenger.previous.model, (_, u) -> u.next_model);

CREATE TABLE people (id INT64, name STRING, surname STRING) AS (
    FROM avenger.previous.people AS p
    |> WHERE NOT (model.op_seq > avenger.previous.model.op_seq
        AND model.op = 'delete'
        AND p.id = model.op_id)
    |> SELECT
        p.id,
        if(
            model.op_seq > avenger.previous.model.op_seq
                AND model.op = 'update'
                AND p.id = model.op_id,
            trim(model.name),
            p.name,
        ) AS name,
        if(
            model.op_seq > avenger.previous.model.op_seq
                AND model.op = 'update'
                AND p.id = model.op_id,
            trim(model.surname),
            p.surname,
        ) AS surname,
    |> UNION ALL (
        FROM one_row
        |> WHERE model.op_seq > avenger.previous.model.op_seq AND model.op = 'create'
        |> SELECT model.op_id AS id, trim(model.name) AS name, trim(model.surname) AS surname
       )
    |> UNION ALL (
        FROM UNNEST(
            [
                STRUCT(1 AS id, 'Hans' AS name, 'Emil' AS surname),
                STRUCT(2, 'Max', 'Mustermann'),
                STRUCT(3, 'Roman', 'Tisch'),
            ],
        ) AS seed
        |> WHERE NOT avenger.previous.started
        |> SELECT seed.id, seed.name, seed.surname
       )
);

SET started = TRUE;

-- ============================================================================
-- 4. View
-- ============================================================================

DECLARE selected_visible BOOL DEFAULT FALSE;
SET selected_visible = coalesce(
    (
        FROM people
        |> WHERE starts_with(lower(surname), lower(trim(model.prefix)))
        |> AGGREGATE countif(id = model.selected_id) > 0
    ),
    FALSE,
);

DECLARE valid_form BOOL DEFAULT FALSE;
SET valid_form = trim(model.name) != '' AND trim(model.surname) != '';

FROM people
|> WHERE starts_with(lower(surname), lower(trim(model.prefix)))
|> AGGREGATE
    listbox(
        model.selected_id,
        &selected_changes,
        col => id,
        label => concat(surname, ', ', name),
        title => '',
        empty_label => 'No matches',
        id => 'people_list',
    ) AS people_list,
|> SELECT layout(
    text_box('CRUD', classes => ['window-title']),
    layout(
        text_box('Filter prefix:', min_width => 84, classes => ['field-label']),
        layout(
            text_input(model.prefix, on_input => &prefix_edits, title => '', id => 'prefix'),
            classes => ['crud-prefix'],
        ),
        align_items => 'center',
        gap => 8,
    ),
    layout(
        item(
            layout(people_list, classes => ['crud-list']),
            min_width => 204,
        ),
        layout(
            layout(
                text_box('Name:', min_width => 66, classes => ['field-label']),
                text_input(model.name, on_input => &name_edits, title => '', id => 'name'),
                align_items => 'center',
                gap => 8,
            ),
            layout(
                text_box('Surname:', min_width => 66, classes => ['field-label']),
                text_input(model.surname, on_input => &surname_edits, title => '', id => 'surname'),
                align_items => 'center',
                gap => 8,
            ),
            flex_direction => 'column',
            gap => 8,
            classes => ['crud-form'],
        ),
        align_items => 'start',
        gap => 14,
    ),
    layout(
        button('Create', &crud_actions, value => 'create', id => 'create', disabled => NOT valid_form),
        button(
            'Update',
            &crud_actions,
            value => 'update',
            id => 'update',
            disabled => NOT (selected_visible AND valid_form),
        ),
        button(
            'Delete',
            &crud_actions,
            value => 'delete',
            id => 'delete',
            disabled => NOT selected_visible,
        ),
        gap => 8,
    ),
    flex_direction => 'column',
    align_items => 'start',
    gap => 10,
    classes => ['window'],
   ) AS chart;
