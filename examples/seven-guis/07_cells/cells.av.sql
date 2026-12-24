-- 7GUIs Task 7: Cells (MVI with grid events, typed OUT-stream sources, and SQL formula evaluator).
-- A scrollable A0..Z99 spreadsheet with double-click / Enter in-place cell editing,
-- a pure-SQL `parse_formulas` table function (tokenizer + shunting-yard parser emitting typed AST rows),
-- an `eval_formulas` table function (bottom-up fixpoint evaluator over the AST rows),
-- and automatic `#DIV/0`, `#CYCLE`, and `#ERR` error reporting.

IMPORT MODULE avenger.controls.button;
IMPORT MODULE avenger.controls.text_input;

DECLARE num_cols INT64 DEFAULT 26;
DECLARE num_rows INT64 DEFAULT 100;
DECLARE vis_cols INT64 DEFAULT 6;
DECLARE vis_rows INT64 DEFAULT 10;
DECLARE col_w FLOAT64 DEFAULT 88.0;
DECLARE row_h FLOAT64 DEFAULT 26.0;
DECLARE row_hdr_w FLOAT64 DEFAULT 36.0;

-- ============================================================================
-- 1. Types, Formula Tokenizer, Shunting-Yard Parser & AST Evaluator TVFs
-- ============================================================================

CREATE TYPE RawCell AS STRUCT<col INT64, row INT64, raw STRING>;

CREATE TYPE AstNode AS STRUCT<id INT64, kind STRING, op STRING, child_ids ARRAY<INT64>, ref_col INT64, ref_row INT64, c2 INT64, r2 INT64, val FLOAT64, err STRING, done BOOL,>;

CREATE TYPE EvalNode AS STRUCT<AstNode.*, col INT64, row INT64, is_root BOOL, range_vals ARRAY<FLOAT64>,>;

CREATE TYPE OpFrame AS STRUCT<kind STRING, op STRING, prec INT64, arity INT64>;

CREATE TYPE ParseState AS STRUCT<tokens ARRAY<STRING>, pos INT64, expect_val BOOL, op_stack ARRAY<OpFrame>, val_stack ARRAY<INT64>, nodes ARRAY<AstNode>, err STRING, done BOOL,>;

CREATE TYPE Model AS STRUCT<cells ARRAY<RawCell>, sel_col INT64, sel_row INT64, edit_col INT64, edit_row INT64, scroll_col INT64, scroll_row INT64,>;

CREATE FUNCTION col_letter(c INT64) RETURNS STRING AS (substr(
    'ABCDEFGHIJKLMNOPQRSTUVWXYZ',
    c + 1,
    1,
));

CREATE FUNCTION col_index(ch STRING) RETURNS INT64 AS (strpos(
    'ABCDEFGHIJKLMNOPQRSTUVWXYZ',
    upper(ch),
)
    - 1);

CREATE FUNCTION cell_addr(c INT64, r INT64) RETURNS STRING AS (concat(
    col_letter(c),
    CAST(r AS STRING),
));

CREATE FUNCTION format_num(v FLOAT64) RETURNS STRING AS (if(
    v IS NULL,
    '',
    if(
        abs(v - round(v)) < 1e-9 AND abs(v) < 1e12,
        CAST(CAST(round(v) AS INT64) AS STRING),
        regexp_replace(
            format('%.4f', if(abs(round(v, 4)) = 0.0, 0.0, round(v, 4))),
            r'\.?0+$',
            '',
        ),
    ),
));

CREATE FUNCTION is_number(s STRING) RETURNS BOOL AS (regexp_contains(
    trim(s),
    r'^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?$',
));

CREATE FUNCTION agg_nums(fn STRING, nums ARRAY<FLOAT64>) RETURNS FLOAT64 AS (CASE lower(fn)
    WHEN 'sum' THEN ifnull(array_sum(nums), 0.0)
    WHEN 'prod' THEN if(
        array_length(nums) = 0,
        0.0,
        (nums).array_reduce(1.0, (a, x) -> a * x),
    )
    WHEN 'avg' THEN if(array_length(nums) = 0, 0.0, array_avg(nums))
    WHEN 'min' THEN if(array_length(nums) = 0, 0.0, array_min(nums))
    WHEN 'max' THEN if(array_length(nums) = 0, 0.0, array_max(nums))
    ELSE CAST(NULL AS FLOAT64)
END);

CREATE FUNCTION leaf_num(id INT64, v FLOAT64) RETURNS AstNode AS (NEW AstNode {
    id: id,
    kind: 'num',
    op: '',
    child_ids: ARRAY<INT64>[],
    ref_col: CAST(NULL AS INT64),
    ref_row: CAST(NULL AS INT64),
    c2: CAST(NULL AS INT64),
    r2: CAST(NULL AS INT64),
    val: v,
    err: '',
    done: TRUE,
});

CREATE FUNCTION leaf_ref(id INT64, c INT64, r INT64) RETURNS AstNode AS (NEW AstNode {
    id: id,
    kind: 'ref',
    op: '',
    child_ids: ARRAY<INT64>[],
    ref_col: c,
    ref_row: r,
    c2: CAST(NULL AS INT64),
    r2: CAST(NULL AS INT64),
    val: CAST(NULL AS FLOAT64),
    err: '',
    done: FALSE,
});

CREATE FUNCTION leaf_range(
    id INT64,
    c1 INT64,
    r1 INT64,
    c2 INT64,
    r2 INT64,
) RETURNS AstNode AS (NEW AstNode {
    id: id,
    kind: 'range',
    op: '',
    child_ids: ARRAY<INT64>[],
    ref_col: c1,
    ref_row: r1,
    c2: c2,
    r2: r2,
    val: CAST(NULL AS FLOAT64),
    err: '',
    done: FALSE,
});

CREATE FUNCTION call_node(id INT64, op STRING, kids ARRAY<INT64>) RETURNS AstNode AS (NEW AstNode {
    id: id,
    kind: 'call',
    op: op,
    child_ids: kids,
    ref_col: CAST(NULL AS INT64),
    ref_row: CAST(NULL AS INT64),
    c2: CAST(NULL AS INT64),
    r2: CAST(NULL AS INT64),
    val: CAST(NULL AS FLOAT64),
    err: '',
    done: FALSE,
});

-- Single-pass regex tokenizer: marks every token boundary with '\n' and splits.
CREATE FUNCTION tokenize_formula(expr STRING) RETURNS ARRAY<STRING> AS (array_transform(
    array_filter(
        split(
            regexp_replace(
                expr,
                r'(?i)([A-Z]\d+:[A-Z]\d+|[A-Z]\d+|[A-Z]+|\d+(?:\.\d*)?(?:[eE][+-]?\d+)?|\.\d+(?:[eE][+-]?\d+)?|[+\-*/(),]|\S)',
                r'\1' || '\n',
            ),
            '\n',
        ),
        t -> trim(t) != '',
    ),
    t -> trim(t),
));

-- Pops the top operator from `op_stack` and emits a `call` AST node using its top operands.
CREATE FUNCTION pop_op(s ParseState) RETURNS ParseState AS (apply(
    array_last(s.op_stack),
    top ->
        if(
            array_length(s.val_stack) < top.arity,
            replace_fields(s, '#ERR' AS err, TRUE AS done),
            apply(
                array_length(s.nodes) + 1,
                nid ->
                    replace_fields(
                        s,
                        array_remove_last_n(s.op_stack, 1) AS op_stack,
                        array_concat(
                            array_remove_last_n(s.val_stack, top.arity),
                            [nid],
                        ) AS val_stack,
                        array_concat(
                            s.nodes,
                            [call_node(nid, top.op, array_last_n(s.val_stack, top.arity))],
                        ) AS nodes,
                    ),
            ),
        ),
));

-- Advances the shunting-yard parser by one step on a cell's token stream.
CREATE FUNCTION step_parse(s ParseState) RETURNS ParseState AS (if(
    s.done OR s.err != '',
    s,
    apply(
        STRUCT(
            s.tokens[safe_offset(s.pos)] AS tok,
            s.tokens[safe_offset(s.pos + 1)] AS next_tok,
            array_length(s.nodes) + 1 AS nid,
            array_length(s.op_stack) AS nops,
            if(array_length(s.op_stack) > 0, array_last(s.op_stack), CAST(NULL AS OpFrame)) AS top,
        ),
        st ->
            if(
                s.expect_val,
                -- Expecting a value, unary operator, opening paren, or function call
                CASE
                    WHEN st.tok IS NULL THEN replace_fields(s, '#ERR' AS err, TRUE AS done)
                    WHEN regexp_contains(
                        st.tok,
                        r'^(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?$',
                    ) THEN replace_fields(
                        s,
                        s.pos + 1 AS pos,
                        FALSE AS expect_val,
                        array_concat(s.val_stack, [st.nid]) AS val_stack,
                        array_concat(
                            s.nodes,
                            [leaf_num(st.nid, SAFE_CAST(st.tok AS FLOAT64))],
                        ) AS nodes,
                    )
                    WHEN regexp_contains(st.tok, r'(?i)^[A-Z]\d+:[A-Z]\d+$') THEN apply(
                        STRUCT(
                            col_index(regexp_extract(st.tok, r'(?i)^([A-Z])\d+:')) AS c1,
                            CAST(regexp_extract(st.tok, r'(?i)^[A-Z](\d+):') AS INT64) AS r1,
                            col_index(regexp_extract(st.tok, r'(?i):([A-Z])\d+$')) AS c2,
                            CAST(regexp_extract(st.tok, r'(?i):[A-Z](\d+)$') AS INT64) AS r2,
                        ),
                        rg ->
                            if(
                                rg.r1 BETWEEN 0 AND num_rows - 1
                                    AND rg.r2 BETWEEN 0 AND num_rows - 1,
                                replace_fields(
                                    s,
                                    s.pos + 1 AS pos,
                                    FALSE AS expect_val,
                                    array_concat(s.val_stack, [st.nid]) AS val_stack,
                                    array_concat(
                                        s.nodes,
                                        [leaf_range(st.nid, rg.c1, rg.r1, rg.c2, rg.r2)],
                                    ) AS nodes,
                                ),
                                replace_fields(s, '#ERR' AS err, TRUE AS done),
                            ),
                    )
                    WHEN regexp_contains(st.tok, r'(?i)^[A-Z]\d+$') THEN apply(
                        STRUCT(
                            col_index(substr(st.tok, 1, 1)) AS c,
                            CAST(substr(st.tok, 2) AS INT64) AS r,
                        ),
                        rf ->
                            if(
                                rf.r BETWEEN 0 AND num_rows - 1,
                                replace_fields(
                                    s,
                                    s.pos + 1 AS pos,
                                    FALSE AS expect_val,
                                    array_concat(s.val_stack, [st.nid]) AS val_stack,
                                    array_concat(
                                        s.nodes,
                                        [leaf_ref(st.nid, rf.c, rf.r)],
                                    ) AS nodes,
                                ),
                                replace_fields(s, '#ERR' AS err, TRUE AS done),
                            ),
                    )
                    WHEN lower(st.tok) IN (
                        'add',
                        'sub',
                        'mul',
                        'div',
                        'mod',
                        'sum',
                        'prod',
                        'avg',
                        'min',
                        'max',
                    )
                        AND st.next_tok = '(' THEN replace_fields(
                        s,
                        s.pos + 2 AS pos,
                        array_concat(
                            s.op_stack,
                            [NEW OpFrame { kind: 'fn', op: lower(st.tok), prec: 0, arity: 1 }],
                        ) AS op_stack,
                    )
                    WHEN st.tok = '(' THEN replace_fields(
                        s,
                        s.pos + 1 AS pos,
                        array_concat(
                            s.op_stack,
                            [NEW OpFrame { kind: '(', op: '(', prec: 0, arity: 0 }],
                        ) AS op_stack,
                    )
                    WHEN st.tok = '-' THEN replace_fields(
                        s,
                        s.pos + 1 AS pos,
                        array_concat(
                            s.op_stack,
                            [NEW OpFrame { kind: 'op', op: 'neg', prec: 3, arity: 1 }],
                        ) AS op_stack,
                    )
                    WHEN st.tok = '+' THEN replace_fields(s, s.pos + 1 AS pos)
                    ELSE replace_fields(s, '#ERR' AS err, TRUE AS done)
                END,
                -- Expecting an infix operator, comma, closing paren, or EOF
                if(
                    st.nops > 0
                        AND st.top.kind = 'op'
                        AND (st.tok IS NULL
                            OR st.tok IN (',', ')')
                            OR (st.tok IN ('+', '-', '*', '/')
                                AND st.top.prec >= if(st.tok IN ('*', '/'), 2, 1))),
                    pop_op(s),
                    CASE
                        WHEN st.tok IS NULL THEN if(
                            st.nops = 0 AND array_length(s.val_stack) = 1,
                            replace_fields(s, TRUE AS done),
                            replace_fields(s, '#ERR' AS err, TRUE AS done),
                        )
                        WHEN st.tok IN ('+', '-', '*', '/') THEN replace_fields(
                            s,
                            s.pos + 1 AS pos,
                            TRUE AS expect_val,
                            array_concat(
                                s.op_stack,
                                [
                                    NEW OpFrame {
                                        kind: 'op',
                                        op: CASE st.tok
                                            WHEN '+' THEN 'add'
                                            WHEN '-' THEN 'sub'
                                            WHEN '*' THEN 'mul'
                                            ELSE 'div'
                                        END,
                                        prec: if(st.tok IN ('*', '/'), 2, 1),
                                        arity: 2,
                                    },
                                ],
                            ) AS op_stack,
                        )
                        WHEN st.tok = ',' THEN if(
                            st.nops > 0 AND st.top.kind = 'fn',
                            replace_fields(
                                s,
                                s.pos + 1 AS pos,
                                TRUE AS expect_val,
                                array_concat(
                                    array_remove_last_n(s.op_stack, 1),
                                    [replace_fields(st.top, st.top.arity + 1 AS arity)],
                                ) AS op_stack,
                            ),
                            replace_fields(s, '#ERR' AS err, TRUE AS done),
                        )
                        WHEN st.tok = ')' THEN CASE
                            WHEN st.nops = 0 THEN replace_fields(s, '#ERR' AS err, TRUE AS done)
                            WHEN st.top.kind = '(' THEN replace_fields(
                                s,
                                s.pos + 1 AS pos,
                                array_remove_last_n(s.op_stack, 1) AS op_stack,
                            )
                            WHEN st.top.kind = 'fn' THEN if(
                                (st.top.op IN ('add', 'sub', 'mul', 'div', 'mod')
                                    AND st.top.arity != 2)
                                    OR array_length(s.val_stack) < st.top.arity,
                                replace_fields(s, '#ERR' AS err, TRUE AS done),
                                replace_fields(
                                    s,
                                    s.pos + 1 AS pos,
                                    array_remove_last_n(s.op_stack, 1) AS op_stack,
                                    array_concat(
                                        array_remove_last_n(s.val_stack, st.top.arity),
                                        [st.nid],
                                    ) AS val_stack,
                                    array_concat(
                                        s.nodes,
                                        [
                                            call_node(
                                                st.nid,
                                                st.top.op,
                                                array_last_n(s.val_stack, st.top.arity),
                                            ),
                                        ],
                                    ) AS nodes,
                                ),
                            )
                            ELSE replace_fields(s, '#ERR' AS err, TRUE AS done)
                        END
                        ELSE replace_fields(s, '#ERR' AS err, TRUE AS done)
                    END,
                ),
            ),
    ),
));

-- Table function: parses a sheet of `(col, row, raw)` cells into a flat typed AST node table.
CREATE TABLE FUNCTION parse_formulas(
    src ANY TABLE,
    col COLUMN<INT64> OF src DEFAULT col,
    row COLUMN<INT64> OF src DEFAULT row,
    raw COLUMN<STRING> OF src DEFAULT raw,
) AS (
    -- Non-formula cells become a single resolved root node directly.
    FROM src
    |> WHERE NOT starts_with(raw, '=')
    |> SELECT
        col AS col,
        row AS row,
        raw AS raw,
        1 AS id,
        TRUE AS is_root,
        if(is_number(raw), 'num', 'text') AS kind,
        '' AS op,
        ARRAY<INT64>[] AS child_ids,
        CAST(NULL AS INT64) AS ref_col,
        CAST(NULL AS INT64) AS ref_row,
        CAST(NULL AS INT64) AS c2,
        CAST(NULL AS INT64) AS r2,
        if(is_number(raw), SAFE_CAST(trim(raw) AS FLOAT64), CAST(NULL AS FLOAT64)) AS val,
        '' AS err,
        TRUE AS done,
    |> UNION ALL (
        -- Formula cells run the shunting-yard stack in parallel per cell until `done`.
        FROM src
        |> WHERE starts_with(raw, '=')
        |> SELECT
            col AS col,
            row AS row,
            raw AS raw,
            NEW ParseState {
                tokens: tokenize_formula(trim(substr(raw, 2))),
                pos: 0,
                expect_val: TRUE,
                op_stack: ARRAY<OpFrame>[],
                val_stack: ARRAY<INT64>[],
                nodes: ARRAY<AstNode>[],
                err: '',
                done: FALSE,
            } AS st,
        |> RECURSIVE UNION ALL WITH DEPTH AS step MAX 64 (
            |> WHERE NOT st.done
            |> SET st = step_parse(st)
           )
        |> WHERE st.done OR step = 64
        |> SELECT
            col,
            row,
            raw,
            if(
                st.err != '' OR NOT st.done OR array_length(st.val_stack) != 1,
                [
                    NEW AstNode {
                        id: 1,
                        kind: 'err',
                        op: '',
                        child_ids: ARRAY<INT64>[],
                        ref_col: CAST(NULL AS INT64),
                        ref_row: CAST(NULL AS INT64),
                        c2: CAST(NULL AS INT64),
                        r2: CAST(NULL AS INT64),
                        val: CAST(NULL AS FLOAT64),
                        err: '#ERR',
                        done: TRUE,
                    },
                ],
                st.nodes,
            ) AS ast_nodes,
            if(
                st.err != '' OR NOT st.done OR array_length(st.val_stack) != 1,
                1,
                st.val_stack[safe_offset(0)],
            ) AS root_id,
        |> CROSS JOIN UNNEST(ast_nodes) AS n
        |> SELECT
            col,
            row,
            raw,
            n.id AS id,
            n.id = root_id AS is_root,
            n.kind AS kind,
            n.op AS op,
            n.child_ids AS child_ids,
            n.ref_col AS ref_col,
            n.ref_row AS ref_row,
            n.c2 AS c2,
            n.r2 AS r2,
            n.val AS val,
            n.err AS err,
            n.done AS done,
       )
);

-- Evaluates one AST node bottom-up using the current sheet-wide node snapshot (no regexes).
CREATE FUNCTION eval_node(n EvalNode, nodes ARRAY<EvalNode>) RETURNS EvalNode AS (if(
    n.done OR n.err != '',
    n,
    CASE n.kind
        WHEN 'ref' THEN apply(
            array_find(nodes, x -> x.is_root AND x.col = n.ref_col AND x.row = n.ref_row),
            ref ->
                CASE
                    WHEN ref IS NULL THEN replace_fields(n, 0.0 AS val, TRUE AS done)
                    WHEN ref.err != '' THEN replace_fields(n, ref.err AS err, TRUE AS done)
                    WHEN NOT ref.done THEN n
                    WHEN ref.val IS NULL THEN replace_fields(n, '#ERR' AS err, TRUE AS done)
                    ELSE replace_fields(n, ref.val AS val, TRUE AS done)
                END,
        )
        WHEN 'range' THEN apply(
            array_filter(
                nodes,
                x ->
                    x.is_root
                        AND x.col BETWEEN least(n.ref_col, n.c2) AND greatest(n.ref_col, n.c2)
                        AND x.row BETWEEN least(n.ref_row, n.r2) AND greatest(n.ref_row, n.r2),
            ),
            in_range ->
                CASE
                    WHEN array_includes(in_range, x -> x.err != '') THEN replace_fields(
                        n,
                        array_find(in_range, x -> x.err != '').err AS err,
                        TRUE AS done,
                    )
                    WHEN array_includes(in_range, x -> NOT x.done) THEN n
                    ELSE replace_fields(
                        n,
                        array_transform(
                            array_filter(in_range, x -> x.val IS NOT NULL),
                            x -> x.val,
                        ) AS range_vals,
                        TRUE AS done,
                    )
                END,
        )
        WHEN 'call' THEN apply(
            array_transform(
                n.child_ids,
                cid -> array_find(nodes, x -> x.col = n.col AND x.row = n.row AND x.id = cid),
            ),
            kids ->
                CASE
                    WHEN array_includes(kids, k -> k.err != '') THEN replace_fields(
                        n,
                        array_find(kids, k -> k.err != '').err AS err,
                        TRUE AS done,
                    )
                    WHEN array_includes(kids, k -> NOT k.done) THEN n
                    WHEN n.op = 'neg' THEN if(
                        kids[safe_offset(0)].kind = 'range',
                        replace_fields(n, '#ERR' AS err, TRUE AS done),
                        replace_fields(n, -kids[safe_offset(0)].val AS val, TRUE AS done),
                    )
                    WHEN n.op IN ('add', 'sub', 'mul', 'div', 'mod') THEN if(
                        kids[safe_offset(0)].kind = 'range' OR kids[safe_offset(1)].kind = 'range',
                        replace_fields(n, '#ERR' AS err, TRUE AS done),
                        if(
                            n.op IN ('div', 'mod') AND kids[safe_offset(1)].val = 0.0,
                            replace_fields(n, '#DIV/0' AS err, TRUE AS done),
                            replace_fields(
                                n,
                                CASE n.op
                                    WHEN 'add' THEN kids[safe_offset(0)].val
                                        + kids[safe_offset(1)].val
                                    WHEN 'sub' THEN kids[safe_offset(0)].val
                                        - kids[safe_offset(1)].val
                                    WHEN 'mul' THEN kids[safe_offset(0)].val
                                        * kids[safe_offset(1)].val
                                    WHEN 'div' THEN kids[safe_offset(0)].val
                                        / kids[safe_offset(1)].val
                                    ELSE kids[safe_offset(0)].val
                                        - floor(
                                            kids[safe_offset(0)].val / kids[safe_offset(1)].val,
                                        )
                                            * kids[safe_offset(1)].val
                                END AS val,
                                TRUE AS done,
                            ),
                        ),
                    )
                    ELSE replace_fields(
                        n,
                        agg_nums(
                            n.op,
                            (kids)
                                .array_reduce(
                                    ARRAY<FLOAT64>[],
                                    (acc, k) ->
                                        array_concat(
                                            acc,
                                            if(k.kind = 'range', k.range_vals, [k.val]),
                                        ),
                                ),
                        ) AS val,
                        TRUE AS done,
                    )
                END,
        )
        ELSE n
    END,
));

-- Table function: evaluates a flat AST node table to a fixpoint and returns one row per cell.
CREATE TABLE FUNCTION eval_formulas(
    src ANY TABLE,
    col COLUMN<INT64> OF src DEFAULT col,
    row COLUMN<INT64> OF src DEFAULT row,
    id COLUMN<INT64> OF src DEFAULT id,
    is_root COLUMN<BOOL> OF src DEFAULT is_root,
    kind COLUMN<STRING> OF src DEFAULT kind,
    op COLUMN<STRING> OF src DEFAULT op,
    child_ids COLUMN<ARRAY<INT64>> OF src DEFAULT child_ids,
    ref_col COLUMN<INT64> OF src DEFAULT ref_col,
    ref_row COLUMN<INT64> OF src DEFAULT ref_row,
    c2 COLUMN<INT64> OF src DEFAULT c2,
    r2 COLUMN<INT64> OF src DEFAULT r2,
    val COLUMN<FLOAT64> OF src DEFAULT val,
    err COLUMN<STRING> OF src DEFAULT err,
    done COLUMN<BOOL> OF src DEFAULT done,
) AS (
    FROM src
    |> AGGREGATE ifnull(
        array_agg(
            -- Compact short strings into fresh inline StringViews before the fixpoint loop
            -- so Arrow doesn't carry parser StringView data buffers across recursive steps.
            NEW EvalNode {
                id: id,
                kind: concat(kind, ''),
                op: concat(op, ''),
                child_ids: child_ids,
                ref_col: ref_col,
                ref_row: ref_row,
                c2: c2,
                r2: r2,
                val: val,
                err: concat(err, ''),
                done: done,
                col: col,
                row: row,
                is_root: is_root,
                range_vals: ARRAY<FLOAT64>[],
            },
        ),
        ARRAY<EvalNode>[],
       ) AS nodes
    |> EXTEND TRUE AS changed
    |> RECURSIVE UNION ALL WITH DEPTH AS step MAX 64 (
        |> WHERE changed
        |> EXTEND array_transform(nodes, n -> eval_node(n, nodes)) AS next_nodes
        |> SELECT
            next_nodes AS nodes,
            next_nodes IS DISTINCT FROM nodes AS changed,
       )
    |> ORDER BY step DESC
    |> LIMIT 1
    |> CROSS JOIN UNNEST(nodes) AS n
    |> WHERE n.is_root
    |> SELECT
        n.col,
        n.row,
        CASE
            WHEN n.err != '' THEN n.err
            WHEN n.kind = 'range' THEN '#ERR'
            WHEN NOT n.done THEN '#CYCLE'
            WHEN n.val IS NOT NULL THEN format_num(n.val)
            ELSE CAST(NULL AS STRING)
        END AS display,
        n.val IS NOT NULL AND n.err = '' AND n.done AND n.kind != 'range' AS is_num,
        n.err != '' OR NOT n.done OR n.kind = 'range' AS is_err,
);

CREATE FUNCTION upsert_cell(
    cells ARRAY<RawCell>,
    c INT64,
    r INT64,
    text STRING,
) RETURNS ARRAY<RawCell> AS (if(
    trim(text) = '',
    array_filter(cells, x -> NOT (x.col = c AND x.row = r)),
    array_concat(
        array_filter(cells, x -> NOT (x.col = c AND x.row = r)),
        [NEW RawCell { col: c, row: r, raw: trim(text) }],
    ),
));

CREATE FUNCTION clamp_scroll(
    pos INT64,
    cur INT64,
    span INT64,
    total INT64,
) RETURNS INT64 AS (greatest(
    0,
    least(
        total - span,
        CASE WHEN pos < cur THEN pos WHEN pos >= cur + span THEN pos - span + 1 ELSE cur END,
    ),
));

-- ============================================================================
-- 2. Model (Seeded Demo Budget in A0:D5 + Selection, Editor & Viewport)
-- ============================================================================

DECLARE model Model DEFAULT NEW Model {
    cells: [
        NEW RawCell { col: 0, row: 0, raw: 'Item' },
        NEW RawCell { col: 1, row: 0, raw: 'Qty' },
        NEW RawCell { col: 2, row: 0, raw: 'Price' },
        NEW RawCell { col: 3, row: 0, raw: 'Total' },
        NEW RawCell { col: 0, row: 1, raw: 'Apples' },
        NEW RawCell { col: 1, row: 1, raw: '4' },
        NEW RawCell { col: 2, row: 1, raw: '1.5' },
        NEW RawCell { col: 3, row: 1, raw: '=mul(B1, C1)' },
        NEW RawCell { col: 0, row: 2, raw: 'Bread' },
        NEW RawCell { col: 1, row: 2, raw: '2' },
        NEW RawCell { col: 2, row: 2, raw: '3.25' },
        NEW RawCell { col: 3, row: 2, raw: '=mul(B2, C2)' },
        NEW RawCell { col: 0, row: 3, raw: 'Coffee' },
        NEW RawCell { col: 1, row: 3, raw: '1' },
        NEW RawCell { col: 2, row: 3, raw: '12' },
        NEW RawCell { col: 3, row: 3, raw: '=mul(B3, C3)' },
        NEW RawCell { col: 0, row: 4, raw: 'Subtotal' },
        NEW RawCell { col: 3, row: 4, raw: '=sum(D1:D3)' },
        NEW RawCell { col: 0, row: 5, raw: 'With Tax' },
        NEW RawCell { col: 3, row: 5, raw: '=add(D4, mul(D4, 0.1))' },
    ],
    sel_col: 1,
    sel_row: 1,
    edit_col: CAST(NULL AS INT64),
    edit_row: CAST(NULL AS INT64),
    scroll_col: 0,
    scroll_row: 0,
};

-- ============================================================================
-- 3. Intent (Cell Editor Submit Stream + Grid Clicks, Keys & Scroll Controls)
-- ============================================================================

CREATE STREAM cell_submits (value STRING);
CREATE STREAM button_actions (value STRING);

CREATE STREAM intents AS (
    FROM stream_merge(
        (
            FROM cell_submits
            |> SELECT
                'submit' AS action,
                CAST(NULL AS INT64) AS c,
                CAST(NULL AS INT64) AS r,
                value AS text,
        ),
        (
            FROM button_actions
            |> SELECT
                value AS action,
                CAST(NULL AS INT64) AS c,
                CAST(NULL AS INT64) AS r,
                CAST(NULL AS STRING) AS text,
        ),
        (
            FROM avenger.events
            |> WHERE (type IN ('click', 'double_click') AND button = 'left' AND mark_id = 'cell')
                OR (type = 'key_press'
                    AND key IN (
                        'Escape',
                        'Enter',
                        'ArrowUp',
                        'ArrowDown',
                        'ArrowLeft',
                        'ArrowRight',
                    ))
            |> SELECT
                CASE
                    WHEN type = 'double_click' THEN 'start_edit'
                    WHEN type = 'click' THEN 'select'
                    WHEN key = 'Escape' THEN 'cancel_edit'
                    WHEN key = 'Enter' THEN 'enter_key'
                    ELSE key
                END AS action,
                keys.cell.col AS c,
                keys.cell.row AS r,
                CAST(NULL AS STRING) AS text,
        ),
    )
);

-- ============================================================================
-- 4. Update (Single Atomic Reducer)
-- ============================================================================

SET model = stream_reduce(
    intents,
    avenger.previous.model,
    (s, e) ->
        CASE e.action
            WHEN 'select' THEN if(
                e.c IS NOT NULL AND e.r IS NOT NULL,
                replace_fields(
                    s,
                    e.c AS sel_col,
                    e.r AS sel_row,
                    CAST(NULL AS INT64) AS edit_col,
                    CAST(NULL AS INT64) AS edit_row,
                ),
                s,
            )
            WHEN 'start_edit' THEN if(
                e.c IS NOT NULL AND e.r IS NOT NULL,
                replace_fields(
                    s,
                    e.c AS sel_col,
                    e.r AS sel_row,
                    e.c AS edit_col,
                    e.r AS edit_row,
                ),
                s,
            )
            WHEN 'edit' THEN replace_fields(
                s,
                s.sel_col AS edit_col,
                s.sel_row AS edit_row,
                clamp_scroll(s.sel_col, s.scroll_col, vis_cols, num_cols) AS scroll_col,
                clamp_scroll(s.sel_row, s.scroll_row, vis_rows, num_rows) AS scroll_row,
            )
            WHEN 'clear' THEN replace_fields(
                s,
                upsert_cell(s.cells, s.sel_col, s.sel_row, '') AS cells,
                CAST(NULL AS INT64) AS edit_col,
                CAST(NULL AS INT64) AS edit_row,
            )
            WHEN 'enter_key' THEN if(
                s.edit_col IS NULL,
                replace_fields(
                    s,
                    s.sel_col AS edit_col,
                    s.sel_row AS edit_row,
                    clamp_scroll(s.sel_col, s.scroll_col, vis_cols, num_cols) AS scroll_col,
                    clamp_scroll(s.sel_row, s.scroll_row, vis_rows, num_rows) AS scroll_row,
                ),
                s,
            )
            WHEN 'cancel_edit' THEN replace_fields(
                s,
                CAST(NULL AS INT64) AS edit_col,
                CAST(NULL AS INT64) AS edit_row,
            )
            WHEN 'submit' THEN if(
                s.edit_col IS NOT NULL AND s.edit_row IS NOT NULL,
                replace_fields(
                    s,
                    upsert_cell(s.cells, s.edit_col, s.edit_row, ifnull(e.text, '')) AS cells,
                    CAST(NULL AS INT64) AS edit_col,
                    CAST(NULL AS INT64) AS edit_row,
                ),
                s,
            )
            WHEN 'left' THEN replace_fields(
                s,
                greatest(0, s.scroll_col - 3) AS scroll_col,
                CAST(NULL AS INT64) AS edit_col,
                CAST(NULL AS INT64) AS edit_row,
            )
            WHEN 'right' THEN replace_fields(
                s,
                least(num_cols - vis_cols, s.scroll_col + 3) AS scroll_col,
                CAST(NULL AS INT64) AS edit_col,
                CAST(NULL AS INT64) AS edit_row,
            )
            WHEN 'up' THEN replace_fields(
                s,
                greatest(0, s.scroll_row - 5) AS scroll_row,
                CAST(NULL AS INT64) AS edit_col,
                CAST(NULL AS INT64) AS edit_row,
            )
            WHEN 'down' THEN replace_fields(
                s,
                least(num_rows - vis_rows, s.scroll_row + 5) AS scroll_row,
                CAST(NULL AS INT64) AS edit_col,
                CAST(NULL AS INT64) AS edit_row,
            )
            WHEN 'ArrowLeft' THEN if(
                s.edit_col IS NULL,
                apply(
                    greatest(0, s.sel_col - 1),
                    nc ->
                        replace_fields(
                            s,
                            nc AS sel_col,
                            clamp_scroll(nc, s.scroll_col, vis_cols, num_cols) AS scroll_col,
                        ),
                ),
                s,
            )
            WHEN 'ArrowRight' THEN if(
                s.edit_col IS NULL,
                apply(
                    least(num_cols - 1, s.sel_col + 1),
                    nc ->
                        replace_fields(
                            s,
                            nc AS sel_col,
                            clamp_scroll(nc, s.scroll_col, vis_cols, num_cols) AS scroll_col,
                        ),
                ),
                s,
            )
            WHEN 'ArrowUp' THEN if(
                s.edit_col IS NULL,
                apply(
                    greatest(0, s.sel_row - 1),
                    nr ->
                        replace_fields(
                            s,
                            nr AS sel_row,
                            clamp_scroll(nr, s.scroll_row, vis_rows, num_rows) AS scroll_row,
                        ),
                ),
                s,
            )
            WHEN 'ArrowDown' THEN if(
                s.edit_col IS NULL,
                apply(
                    least(num_rows - 1, s.sel_row + 1),
                    nr ->
                        replace_fields(
                            s,
                            nr AS sel_row,
                            clamp_scroll(nr, s.scroll_row, vis_rows, num_rows) AS scroll_row,
                        ),
                ),
                s,
            )
            ELSE s
        END,
);

-- ============================================================================
-- 5. Pure-SQL Formula Parsing & AST Fixpoint Evaluation
-- ============================================================================

CREATE TABLE evaluated AS (
    FROM UNNEST(model.cells) AS c
    |> SELECT c.col, c.row, c.raw
    |> CALL parse_formulas()
    |> CALL eval_formulas()
    |> JOIN (
        FROM UNNEST(model.cells) AS r
        |> SELECT r.col AS r_col, r.row AS r_row, r.raw AS r_raw
       ) ON r_col = col AND r_row = row
    |> SELECT
        col,
        row,
        r_raw AS raw,
        ifnull(display, r_raw) AS display,
        is_num,
        is_err,
);

-- ============================================================================
-- 6. View (Formula Bar + Scrollable Viewport Grid with In-Place Cell Editor)
-- ============================================================================

DECLARE edit_seed STRING DEFAULT '';
SET edit_seed = coalesce(
    (
        FROM evaluated
        |> WHERE col = model.edit_col AND row = model.edit_row
        |> SELECT raw
    ),
    '',
);

DECLARE sel_raw STRING DEFAULT '';
SET sel_raw = coalesce(
    (
        FROM evaluated
        |> WHERE col = model.sel_col AND row = model.sel_row
        |> SELECT raw
    ),
    '',
);

FROM (
    -- Column header strip: corner + visible column letters A..Z
    FROM (
        FROM one_row
        |> AGGREGATE layer(
            mark_rect(
                fill => 'rgba(148, 163, 184, 0.16)',
                stroke => 'rgba(148, 163, 184, 0.4)',
                stroke_width => 0.8,
                x => value(0),
                x2 => value(1),
                y => value(0),
                y2 => value(1),
                interactive => FALSE,
            ),
            width => row_hdr_w,
            height => row_h,
           ) AS corner
    ) CROSS JOIN (
        FROM UNNEST(generate_array(0, vis_cols - 1)) AS ci
        |> EXTEND model.scroll_col + ci AS col
        |> AGGREGATE layer(
            mark_rect(
                fill => value(
                    if(
                        col = model.sel_col,
                        'rgba(37, 99, 235, 0.14)',
                        'rgba(148, 163, 184, 0.16)',
                    ),
                ),
                stroke => 'rgba(148, 163, 184, 0.4)',
                stroke_width => 0.8,
                x => value(0),
                x2 => value(1),
                y => value(0),
                y2 => value(1),
                interactive => FALSE,
            ),
            mark_text(
                x => value(0.5),
                y => value(0.5),
                text => col_letter(col),
                size => 12,
                font_weight => 600,
                interactive => FALSE,
            ),
            width => col_w,
            height => row_h,
           ) AS hdr
           GROUP BY col
        |> AGGREGATE hconcat_agg(hdr, gap => 0 ORDER BY col) AS col_hdrs
    )
    |> SELECT -1 AS r, hconcat(corner, col_hdrs, gap => 0) AS strip
    |> UNION ALL (
        -- Visible data rows: row headers joined with row cell strips
        FROM (
            FROM (
                FROM UNNEST(generate_array(0, vis_rows - 1)) AS ri
                |> CROSS JOIN UNNEST(generate_array(0, vis_cols - 1)) AS ci
                |> SELECT model.scroll_row + ri AS r_idx, model.scroll_col + ci AS c_idx
            ) AS g
            |> LEFT JOIN evaluated AS ev ON ev.col = g.c_idx AND ev.row = g.r_idx
            |> SELECT
                g.c_idx AS col,
                g.r_idx AS row,
                g.c_idx = model.sel_col AND g.r_idx = model.sel_row AS is_sel,
                coalesce(
                    g.c_idx = model.edit_col AND g.r_idx = model.edit_row,
                    FALSE,
                ) AS is_edit,
                ifnull(ev.display, '') AS disp,
                ifnull(ev.is_num, FALSE) AS cell_num,
                ifnull(ev.is_err, FALSE) AS cell_err,
                g.r_idx * num_cols + g.c_idx AS cell_id,
            |> WHERE NOT is_edit
            |> AGGREGATE layer(
                mark_rect(
                    id => 'cell',
                    keys => ['col', 'row'],
                    fill => value(
                        if(is_sel, 'rgba(37, 99, 235, 0.12)', 'transparent'),
                    ),
                    stroke => value(if(is_sel, '#2563eb', 'rgba(148, 163, 184, 0.35)')),
                    stroke_width => value(if(is_sel, 1.6, 0.7)),
                    x => value(0),
                    x2 => value(1),
                    y => value(0),
                    y2 => value(1),
                ),
                mark_text(
                    x => value(0.92),
                    y => value(0.5),
                    text => disp,
                    align => 'right',
                    size => 13,
                    width => 76,
                    white_space => 'nowrap',
                    max_lines => 1,
                    text_overflow => 'ellipsis',
                    interactive => FALSE,
                    WHERE cell_num
                ),
                mark_text(
                    x => value(0.08),
                    y => value(0.5),
                    text => disp,
                    align => 'left',
                    size => 13,
                    width => 76,
                    white_space => 'nowrap',
                    max_lines => 1,
                    text_overflow => 'ellipsis',
                    interactive => FALSE,
                    WHERE NOT cell_num AND NOT cell_err
                ),
                mark_text(
                    x => value(0.08),
                    y => value(0.5),
                    text => disp,
                    align => 'left',
                    fill => '#ef4444',
                    size => 13,
                    width => 76,
                    white_space => 'nowrap',
                    max_lines => 1,
                    text_overflow => 'ellipsis',
                    interactive => FALSE,
                    WHERE cell_err
                ),
                width => col_w,
                height => row_h,
               ) AS cell_view
               GROUP BY row, col, cell_id
            |> AGGREGATE facet_row(cell_view, cell_id) AS cell_view GROUP BY row, col, cell_id
            |> SELECT row, col, cell_view
            |> UNION ALL (
                FROM one_row
                |> WHERE model.edit_col IS NOT NULL
                    AND model.edit_row IS NOT NULL
                    AND model.edit_col BETWEEN model.scroll_col AND model.scroll_col + vis_cols - 1
                    AND model.edit_row BETWEEN model.scroll_row AND model.scroll_row + vis_rows - 1
                |> SELECT
                    model.edit_row AS row,
                    model.edit_col AS col,
                    layout(
                        text_input(
                            value => edit_seed,
                            on_submit => &cell_submits,
                            id => 'editor',
                            update => 'submit',
                            autofocus => TRUE,
                            title => '',
                        ),
                        classes => ['cell-editor'],
                    ) AS cell_view,
               )
            |> AGGREGATE hconcat_agg(cell_view, gap => 0 ORDER BY col) AS cells_row GROUP BY row
        ) AS body
        |> JOIN (
            FROM UNNEST(generate_array(0, vis_rows - 1)) AS ri
            |> EXTEND model.scroll_row + ri AS row
            |> AGGREGATE layer(
                mark_rect(
                    fill => value(
                        if(
                            row = model.sel_row,
                            'rgba(37, 99, 235, 0.14)',
                            'rgba(148, 163, 184, 0.16)',
                        ),
                    ),
                    stroke => 'rgba(148, 163, 184, 0.4)',
                    stroke_width => 0.8,
                    x => value(0),
                    x2 => value(1),
                    y => value(0),
                    y2 => value(1),
                    interactive => FALSE,
                ),
                mark_text(
                    x => value(0.5),
                    y => value(0.5),
                    text => CAST(row AS STRING),
                    size => 12,
                    font_weight => 600,
                    interactive => FALSE,
                ),
                width => row_hdr_w,
                height => row_h,
               ) AS row_hdr
               GROUP BY row
           ) AS rh ON rh.row = body.row
        |> SELECT body.row AS r, hconcat(rh.row_hdr, body.cells_row, gap => 0) AS strip
       )
)
|> AGGREGATE vconcat_agg(strip, gap => 0 ORDER BY r) AS grid
|> SELECT layout(
    text_box('Cells', classes => ['window-title']),
    layout(
        layout(
            text_box(
                cell_addr(model.sel_col, model.sel_row),
                min_width => 34,
                text_align => 'center',
                font_weight => 600,
                font_size => 13,
            ),
            classes => ['readout'],
        ),
        layout(
            text_box(
                if(sel_raw = '', 'Double-click a cell or press Enter to edit', sel_raw),
                min_width => 240,
                font_size => 13,
            ),
            classes => ['formula-bar'],
        ),
        button(
            'Edit',
            &button_actions,
            value => 'edit',
            id => 'edit_btn',
            disabled => model.edit_col IS NOT NULL,
        ),
        button(
            'Clear',
            &button_actions,
            value => 'clear',
            id => 'clear_btn',
            disabled => sel_raw = '',
        ),
        align_items => 'center',
        gap => 6,
    ),
    grid,
    layout(
        button(
            '←',
            &button_actions,
            value => 'left',
            id => 'left_btn',
            disabled => model.scroll_col = 0,
        ),
        button(
            '→',
            &button_actions,
            value => 'right',
            id => 'right_btn',
            disabled => model.scroll_col >= num_cols - vis_cols,
        ),
        button(
            '↑',
            &button_actions,
            value => 'up',
            id => 'up_btn',
            disabled => model.scroll_row = 0,
        ),
        button(
            '↓',
            &button_actions,
            value => 'down',
            id => 'down_btn',
            disabled => model.scroll_row >= num_rows - vis_rows,
        ),
        text_box(
            format(
                'View %s%d:%s%d  ·  Formulas: =A1, =add/sub/mul/div/mod(a,b), =sum/prod/avg/min/max(A1:B3)',
                col_letter(model.scroll_col),
                model.scroll_row,
                col_letter(model.scroll_col + vis_cols - 1),
                model.scroll_row + vis_rows - 1,
            ),
            font_size => 11,
            classes => ['field-label'],
        ),
        align_items => 'center',
        gap => 6,
    ),
    flex_direction => 'column',
    align_items => 'start',
    gap => 8,
    classes => ['window'],
   ) AS chart;
