-- 7GUIs Task 5: CRUD (MVI with typed OUT-stream sources + relational table).
-- Demonstrates separating domain entity collection (`people` table) from UI form state (`model`),
-- live surname prefix filtering, single-select `listbox`, and conditional Update/Delete actions.

IMPORT MODULE avenger.controls.button;
IMPORT MODULE avenger.controls.listbox;
IMPORT MODULE avenger.controls.text_input;

-- ============================================================================
-- 1. Model & Domain Entity Table
-- ============================================================================

CREATE TYPE OpNone AS STRUCT<kind 'none'>;
CREATE TYPE OpCreate AS STRUCT<kind 'create', id INT64>;
CREATE TYPE OpUpdate AS STRUCT<kind 'update', id INT64>;
CREATE TYPE OpDelete AS STRUCT<kind 'delete', id INT64>;
CREATE TYPE PendingOp AS OpNone | OpCreate | OpUpdate | OpDelete;

CREATE TYPE Model AS STRUCT<prefix STRING, selected_id INT64, name STRING, surname STRING, next_id INT64, op PendingOp, op_seq INT64,>;

DECLARE model Model DEFAULT NEW Model {
    prefix: '',
    selected_id: CAST(NULL AS INT64),
    name: '',
    surname: '',
    next_id: 4,
    op: NEW OpNone {},
    op_seq: 0,
};

DECLARE started BOOL DEFAULT FALSE;

-- ============================================================================
-- 2. Intent (Component Output Streams -> Typed Union `STREAM_MERGE`)
-- ============================================================================

CREATE TYPE CrudAction AS 'create' | 'update' | 'delete';

CREATE TYPE SetPrefix AS STRUCT<kind 'set_prefix', text STRING>;
CREATE TYPE SetName AS STRUCT<kind 'set_name', text STRING>;
CREATE TYPE SetSurname AS STRUCT<kind 'set_surname', text STRING>;
CREATE TYPE SelectPerson AS STRUCT<kind 'select', id INT64>;
CREATE TYPE CreatePerson AS STRUCT<kind 'create'>;
CREATE TYPE UpdatePerson AS STRUCT<kind 'update'>;
CREATE TYPE DeletePerson AS STRUCT<kind 'delete'>;
CREATE TYPE Intent AS SetPrefix | SetName | SetSurname | SelectPerson | CreatePerson | UpdatePerson | DeletePerson;

CREATE STREAM prefix_edits (value STRING);
CREATE STREAM name_edits (value STRING);
CREATE STREAM surname_edits (value STRING);
CREATE STREAM selected_changes (value INT64);
CREATE STREAM crud_actions (value CrudAction);

CREATE STREAM intents AS (
    FROM stream_merge(
        (
            FROM prefix_edits
            |> SELECT CAST(NEW SetPrefix { text: value } AS Intent) AS intent
        ),
        (
            FROM name_edits
            |> SELECT CAST(NEW SetName { text: value } AS Intent) AS intent
        ),
        (
            FROM surname_edits
            |> SELECT CAST(NEW SetSurname { text: value } AS Intent) AS intent
        ),
        (
            FROM selected_changes
            |> SELECT CAST(NEW SelectPerson { id: value } AS Intent) AS intent
        ),
        (
            FROM crud_actions
            |> SELECT CASE value
                WHEN 'create' THEN CAST(NEW CreatePerson {} AS Intent)
                WHEN 'update' THEN CAST(NEW UpdatePerson {} AS Intent)
                ELSE CAST(NEW DeletePerson {} AS Intent)
               END AS intent
        ),
    )
);

-- ============================================================================
-- 3. Update (Model Reducer -> Relational `people` Table)
-- ============================================================================

CREATE STREAM model_updates (next_model Model);

INSERT INTO model_updates
FROM stream_new(intents) AS ev
|> LEFT JOIN avenger.previous.people AS p ON ev.intent IS SelectPerson AND p.id = ev.intent.id
|> AGGREGATE array_agg(
    STRUCT(ev.intent, p.id AS pid, p.name AS pname, p.surname AS psurname),
    ORDER BY ev.seq
   ) AS batch
|> WHERE array_length(batch) > 0
|> SELECT (batch)
    .array_reduce(
        avenger.previous.model,
        (s, e) ->
            CASE
                WHEN e.intent IS SetPrefix THEN replace_fields(
                    s,
                    e.intent.text AS prefix,
                    NEW OpNone {} AS op,
                )
                WHEN e.intent IS SetName THEN replace_fields(
                    s,
                    e.intent.text AS name,
                    NEW OpNone {} AS op,
                )
                WHEN e.intent IS SetSurname THEN replace_fields(
                    s,
                    e.intent.text AS surname,
                    NEW OpNone {} AS op,
                )
                WHEN e.intent IS SelectPerson THEN if(
                    e.pid IS NOT NULL,
                    replace_fields(
                        s,
                        e.pid AS selected_id,
                        e.pname AS name,
                        e.psurname AS surname,
                        NEW OpNone {} AS op,
                    ),
                    s,
                )
                WHEN e.intent IS CreatePerson THEN if(
                    trim(s.name) != '' AND trim(s.surname) != '',
                    replace_fields(
                        s,
                        s.next_id AS selected_id,
                        s.next_id + 1 AS next_id,
                        NEW OpCreate { id: s.next_id } AS op,
                        s.op_seq + 1 AS op_seq,
                    ),
                    s,
                )
                WHEN e.intent IS UpdatePerson THEN if(
                    s.selected_id IS NOT NULL AND trim(s.name) != '' AND trim(s.surname) != '',
                    replace_fields(
                        s,
                        NEW OpUpdate { id: s.selected_id } AS op,
                        s.op_seq + 1 AS op_seq,
                    ),
                    s,
                )
                WHEN e.intent IS DeletePerson THEN if(
                    s.selected_id IS NOT NULL,
                    replace_fields(
                        s,
                        CAST(NULL AS INT64) AS selected_id,
                        '' AS name,
                        '' AS surname,
                        NEW OpDelete { id: s.selected_id } AS op,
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
        AND model.op IS OpDelete
        AND p.id = model.op.id)
    |> SELECT
        p.id,
        if(
            model.op_seq > avenger.previous.model.op_seq
                AND model.op IS OpUpdate
                AND p.id = model.op.id,
            trim(model.name),
            p.name,
        ) AS name,
        if(
            model.op_seq > avenger.previous.model.op_seq
                AND model.op IS OpUpdate
                AND p.id = model.op.id,
            trim(model.surname),
            p.surname,
        ) AS surname,
    |> UNION ALL (
        FROM one_row
        |> CASE
            WHEN model.op_seq > avenger.previous.model.op_seq AND model.op IS OpCreate THEN (
                |> SELECT
                    model.op.id AS id,
                    trim(model.name) AS name,
                    trim(model.surname) AS surname,
            )
            ELSE (
                |> WHERE FALSE
                |> SELECT CAST(NULL AS INT64) AS id, '' AS name, '' AS surname
            )
        END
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
