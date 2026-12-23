-- 7GUIs Task 5: CRUD (MVI / TEA + Relational Table).
-- Demonstrates separating domain entity collection (`people` table) from UI form state (`model`),
-- live surname prefix filtering, single-select `listbox`, and conditional Update/Delete actions.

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
-- 2. Intent
-- ============================================================================

CREATE STREAM intents AS (
    FROM avenger.events
    |> WHERE (type = 'input' AND mark_id IN ('prefix', 'name', 'surname'))
        OR (type = 'activate' AND mark_id IN ('people_list', 'create', 'update', 'delete'))
    |> SELECT
        CASE
            WHEN mark_id = 'prefix' THEN 'set_prefix'
            WHEN mark_id = 'name' THEN 'set_name'
            WHEN mark_id = 'surname' THEN 'set_surname'
            WHEN mark_id = 'people_list' THEN 'select'
            ELSE mark_id
        END AS action,
        CASE mark_id
            WHEN 'prefix' THEN keys.prefix.text
            WHEN 'name' THEN keys.name.text
            WHEN 'surname' THEN keys.surname.text
            WHEN 'people_list' THEN keys.people_list.token
            ELSE CAST(NULL AS STRING)
        END AS text,
);

-- ============================================================================
-- 3. Update (Model Reducer -> Relational `people` Table)
-- ============================================================================

CREATE STREAM model_updates (next_model Model);

INSERT INTO model_updates
FROM stream_new(intents) AS ev
|> LEFT JOIN avenger.previous.people AS p ON ev.action = 'select' AND CAST(p.id AS STRING) = ev.text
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

FROM people
|> WHERE starts_with(lower(surname), lower(trim(model.prefix)))
|> AGGREGATE
    array_agg(
        STRUCT(
            CAST(id AS STRING) AS token,
            concat(surname, ', ', name) AS label,
            '' AS group_label,
            FALSE AS disabled,
        ),
        ORDER BY id
    ) AS visible_rows,
    countif(id = model.selected_id) > 0 AS selected_visible,
|> EXTEND
    trim(model.name) != '' AND trim(model.surname) != '' AS valid_form,
    ifnull(
        visible_rows,
        ARRAY<STRUCT<token STRING, label STRING, group_label STRING, disabled BOOL>>[],
    ) AS list_rows,
|> SELECT layout(
    text_box('CRUD', classes => ['window-title']),
    layout(
        text_box('Filter prefix:', min_width => 84, classes => ['field-label']),
        layout(text_field(model.prefix, id => 'prefix'), classes => ['crud-prefix']),
        align_items => 'center',
        gap => 8,
    ),
    layout(
        item(
            layout(
                listbox(
                    list_rows,
                    selected => if(selected_visible, CAST(model.selected_id AS STRING), NULL),
                    id => 'people_list',
                    name => 'People',
                    empty_label => 'No matches',
                ),
                classes => ['crud-list'],
            ),
            min_width => 204,
        ),
        layout(
            layout(
                text_box('Name:', min_width => 66, classes => ['field-label']),
                text_field(model.name, id => 'name'),
                align_items => 'center',
                gap => 8,
            ),
            layout(
                text_box('Surname:', min_width => 66, classes => ['field-label']),
                text_field(model.surname, id => 'surname'),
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
        button(text_box('Create'), id => 'create', disabled => NOT valid_form),
        button(
            text_box('Update'),
            id => 'update',
            disabled => NOT (selected_visible AND valid_form),
        ),
        button(text_box('Delete'), id => 'delete', disabled => NOT selected_visible),
        gap => 8,
    ),
    flex_direction => 'column',
    align_items => 'start',
    gap => 10,
    classes => ['window'],
   ) AS chart;
