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

CREATE TYPE CellErr AS '#ERR' | '#DIV/0' | '#CYCLE';
CREATE TYPE BinaryOp AS 'add' | 'sub' | 'mul' | 'div' | 'mod';
CREATE TYPE AggOp AS 'sum' | 'prod' | 'avg' | 'min' | 'max';
CREATE TYPE FnOp AS BinaryOp | AggOp;
CREATE TYPE InfixOp AS 'neg' | 'add' | 'sub' | 'mul' | 'div';
CREATE TYPE CallOp AS 'neg' | FnOp;

-- Resolved evaluation values:
CREATE TYPE ValNum AS STRUCT<kind 'num', val FLOAT64>;
CREATE TYPE ValText AS STRUCT<kind 'text'>;
CREATE TYPE ValRange AS STRUCT<kind 'range_val', vals ARRAY<FLOAT64>>;
CREATE TYPE ValErr AS STRUCT<kind 'err', err CellErr>;

-- Unevaluated AST nodes:
CREATE TYPE PendingRef AS STRUCT<kind 'ref', ref_col INT64, ref_row INT64>;
CREATE TYPE PendingRange AS STRUCT<kind 'range', c1 INT64, r1 INT64, c2 INT64, r2 INT64>;
CREATE TYPE PendingCall AS STRUCT<kind 'call', op CallOp, child_ids ARRAY<INT64>>;

-- Unified AST + fixpoint evaluation state:
CREATE TYPE NodeState AS ValNum | ValText | ValRange | ValErr | PendingRef | PendingRange | PendingCall;
CREATE TYPE AstNode AS STRUCT<id INT64, state NodeState>;
CREATE TYPE EvalNode AS STRUCT<col INT64, row INT64, id INT64, is_root BOOL, state NodeState>;

-- Shunting-yard operator stack frame:
CREATE TYPE OpParen AS STRUCT<kind 'paren'>;
CREATE TYPE OpFn AS STRUCT<kind 'fn', op FnOp, arity INT64>;
CREATE TYPE OpInfix AS STRUCT<kind 'op', op InfixOp, prec INT64, arity INT64>;
CREATE TYPE OpFrame AS OpParen | OpFn | OpInfix;

-- Parser state machine:
CREATE TYPE ParseRunning AS STRUCT<kind 'running', tokens ARRAY<STRING>, pos INT64, expect_val BOOL, op_stack ARRAY<OpFrame>, val_stack ARRAY<INT64>, nodes ARRAY<AstNode>,>;
CREATE TYPE ParseDone AS STRUCT<kind 'done', nodes ARRAY<AstNode>, root_id INT64>;
CREATE TYPE ParseErr AS STRUCT<kind 'err', err CellErr>;
CREATE TYPE ParseState AS ParseRunning | ParseDone | ParseErr;

-- In-place editor state:
CREATE TYPE EditIdle AS STRUCT<kind 'idle'>;
CREATE TYPE Editing AS STRUCT<kind 'editing', col INT64, row INT64>;
CREATE TYPE EditState AS EditIdle | Editing;

CREATE TYPE Model AS STRUCT<cells ARRAY<RawCell>, sel_col INT64, sel_row INT64, edit EditState, scroll_col INT64, scroll_row INT64,>;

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

CREATE FUNCTION agg_nums(fn AggOp, nums ARRAY<FLOAT64>) RETURNS FLOAT64 AS (CASE fn
    WHEN 'sum' THEN ifnull(array_sum(nums), 0.0)
    WHEN 'prod' THEN if(
        array_length(nums) = 0,
        0.0,
        (nums).array_reduce(1.0, (a, x) -> a * x),
    )
    WHEN 'avg' THEN if(array_length(nums) = 0, 0.0, array_avg(nums))
    WHEN 'min' THEN if(array_length(nums) = 0, 0.0, array_min(nums))
    ELSE if(array_length(nums) = 0, 0.0, array_max(nums))
END);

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

-- Pops the top infix/unary operator from `op_stack` and emits a `PendingCall` AST node.
CREATE FUNCTION pop_op(s ParseRunning) RETURNS ParseState AS (apply(
    array_last(s.op_stack),
    top ->
        CASE
            WHEN top IS OpInfix THEN if(
                array_length(s.val_stack) < top.arity,
                CAST(NEW ParseErr { err: '#ERR' } AS ParseState),
                apply(
                    array_length(s.nodes) + 1,
                    nid ->
                        CAST(
                            replace_fields(
                                s,
                                array_remove_last_n(s.op_stack, 1) AS op_stack,
                                array_concat(
                                    array_remove_last_n(s.val_stack, top.arity),
                                    [nid],
                                ) AS val_stack,
                                array_concat(
                                    s.nodes,
                                    [
                                        NEW AstNode {
                                            id: nid,
                                            state: NEW PendingCall {
                                                op: top.op,
                                                child_ids: array_last_n(s.val_stack, top.arity),
                                            },
                                        },
                                    ],
                                ) AS nodes,
                            ) AS ParseState
                        ),
                ),
            )
            ELSE CAST(NEW ParseErr { err: '#ERR' } AS ParseState)
        END,
));

-- Advances the shunting-yard parser by one step on a cell's token stream.
CREATE FUNCTION step_parse(s ParseState) RETURNS ParseState AS (CASE
    WHEN s IS ParseRunning THEN apply(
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
                    WHEN st.tok IS NULL THEN CAST(NEW ParseErr { err: '#ERR' } AS ParseState)
                    WHEN regexp_contains(
                        st.tok,
                        r'^(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?$',
                    ) THEN CAST(
                        replace_fields(
                            s,
                            s.pos + 1 AS pos,
                            FALSE AS expect_val,
                            array_concat(s.val_stack, [st.nid]) AS val_stack,
                            array_concat(
                                s.nodes,
                                [
                                    NEW AstNode {
                                        id: st.nid,
                                        state: NEW ValNum { val: SAFE_CAST(st.tok AS FLOAT64) },
                                    },
                                ],
                            ) AS nodes,
                        ) AS ParseState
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
                                CAST(
                                    replace_fields(
                                        s,
                                        s.pos + 1 AS pos,
                                        FALSE AS expect_val,
                                        array_concat(s.val_stack, [st.nid]) AS val_stack,
                                        array_concat(
                                            s.nodes,
                                            [
                                                NEW AstNode {
                                                    id: st.nid,
                                                    state: NEW PendingRange {
                                                        c1: rg.c1,
                                                        r1: rg.r1,
                                                        c2: rg.c2,
                                                        r2: rg.r2,
                                                    },
                                                },
                                            ],
                                        ) AS nodes,
                                    ) AS ParseState
                                ),
                                CAST(NEW ParseErr { err: '#ERR' } AS ParseState),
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
                                CAST(
                                    replace_fields(
                                        s,
                                        s.pos + 1 AS pos,
                                        FALSE AS expect_val,
                                        array_concat(s.val_stack, [st.nid]) AS val_stack,
                                        array_concat(
                                            s.nodes,
                                            [
                                                NEW AstNode {
                                                    id: st.nid,
                                                    state: NEW PendingRef {
                                                        ref_col: rf.c,
                                                        ref_row: rf.r,
                                                    },
                                                },
                                            ],
                                        ) AS nodes,
                                    ) AS ParseState
                                ),
                                CAST(NEW ParseErr { err: '#ERR' } AS ParseState),
                            ),
                    )
                    WHEN SAFE_CAST(lower(st.tok) AS FnOp) IS NOT NULL AND st.next_tok = '(' THEN CAST(
                        replace_fields(
                            s,
                            s.pos + 2 AS pos,
                            array_concat(
                                s.op_stack,
                                ARRAY<OpFrame>[
                                    NEW OpFn {
                                        op: SAFE_CAST(lower(st.tok) AS FnOp),
                                        arity: 1,
                                    },
                                ],
                            ) AS op_stack,
                        ) AS ParseState
                    )
                    WHEN st.tok = '(' THEN CAST(
                        replace_fields(
                            s,
                            s.pos + 1 AS pos,
                            array_concat(s.op_stack, ARRAY<OpFrame>[NEW OpParen {}]) AS op_stack,
                        ) AS ParseState
                    )
                    WHEN st.tok = '-' THEN CAST(
                        replace_fields(
                            s,
                            s.pos + 1 AS pos,
                            array_concat(
                                s.op_stack,
                                ARRAY<OpFrame>[NEW OpInfix { op: 'neg', prec: 3, arity: 1 }],
                            ) AS op_stack,
                        ) AS ParseState
                    )
                    WHEN st.tok = '+' THEN CAST(replace_fields(s, s.pos + 1 AS pos) AS ParseState)
                    ELSE CAST(NEW ParseErr { err: '#ERR' } AS ParseState)
                END,
                -- Expecting an infix operator, comma, closing paren, or EOF
                if(
                    st.nops > 0
                        AND st.top IS OpInfix
                        AND (st.tok IS NULL
                            OR st.tok IN (',', ')')
                            OR (st.tok IN ('+', '-', '*', '/')
                                AND st.top.prec >= if(st.tok IN ('*', '/'), 2, 1))),
                    pop_op(s),
                    CASE
                        WHEN st.tok IS NULL THEN if(
                            st.nops = 0 AND array_length(s.val_stack) = 1,
                            CAST(
                                NEW ParseDone {
                                    nodes: s.nodes,
                                    root_id: s.val_stack[safe_offset(0)],
                                } AS ParseState
                            ),
                            CAST(NEW ParseErr { err: '#ERR' } AS ParseState),
                        )
                        WHEN st.tok IN ('+', '-', '*', '/') THEN CAST(
                            replace_fields(
                                s,
                                s.pos + 1 AS pos,
                                TRUE AS expect_val,
                                array_concat(
                                    s.op_stack,
                                    ARRAY<OpFrame>[
                                        NEW OpInfix {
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
                            ) AS ParseState
                        )
                        WHEN st.tok = ',' THEN CASE
                            WHEN st.nops > 0 AND st.top IS OpFn THEN CAST(
                                replace_fields(
                                    s,
                                    s.pos + 1 AS pos,
                                    TRUE AS expect_val,
                                    array_concat(
                                        array_remove_last_n(s.op_stack, 1),
                                        ARRAY<OpFrame>[
                                            replace_fields(st.top, st.top.arity + 1 AS arity),
                                        ],
                                    ) AS op_stack,
                                ) AS ParseState
                            )
                            ELSE CAST(NEW ParseErr { err: '#ERR' } AS ParseState)
                        END
                        WHEN st.tok = ')' THEN CASE
                            WHEN st.nops = 0 THEN CAST(NEW ParseErr { err: '#ERR' } AS ParseState)
                            WHEN st.top IS OpParen THEN CAST(
                                replace_fields(
                                    s,
                                    s.pos + 1 AS pos,
                                    array_remove_last_n(s.op_stack, 1) AS op_stack,
                                ) AS ParseState
                            )
                            WHEN st.top IS OpFn THEN if(
                                (st.top.op IN ('add', 'sub', 'mul', 'div', 'mod')
                                    AND st.top.arity != 2)
                                    OR array_length(s.val_stack) < st.top.arity,
                                CAST(NEW ParseErr { err: '#ERR' } AS ParseState),
                                CAST(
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
                                                NEW AstNode {
                                                    id: st.nid,
                                                    state: NEW PendingCall {
                                                        op: st.top.op,
                                                        child_ids: array_last_n(
                                                            s.val_stack,
                                                            st.top.arity,
                                                        ),
                                                    },
                                                },
                                            ],
                                        ) AS nodes,
                                    ) AS ParseState
                                ),
                            )
                            ELSE CAST(NEW ParseErr { err: '#ERR' } AS ParseState)
                        END
                        ELSE CAST(NEW ParseErr { err: '#ERR' } AS ParseState)
                    END,
                ),
            ),
    )
    ELSE s
END);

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
        if(
            is_number(raw),
            CAST(NEW ValNum { val: SAFE_CAST(trim(raw) AS FLOAT64) } AS NodeState),
            CAST(NEW ValText {} AS NodeState),
        ) AS state,
    |> UNION ALL (
        -- Formula cells run the shunting-yard stack in parallel per cell until done or errored.
        FROM src
        |> WHERE starts_with(raw, '=')
        |> SELECT
            col AS col,
            row AS row,
            raw AS raw,
            CAST(
                NEW ParseRunning {
                    tokens: tokenize_formula(trim(substr(raw, 2))),
                    pos: 0,
                    expect_val: TRUE,
                    op_stack: ARRAY<OpFrame>[],
                    val_stack: ARRAY<INT64>[],
                    nodes: ARRAY<AstNode>[],
                } AS ParseState
            ) AS st,
        |> RECURSIVE UNION ALL WITH DEPTH AS step MAX 64 (
            |> WHERE st IS ParseRunning
            |> SET st = step_parse(st)
           )
        |> WHERE NOT (st IS ParseRunning) OR step = 64
        |> SELECT
            col,
            row,
            raw,
            CASE
                WHEN st IS ParseDone THEN st.nodes
                WHEN st IS ParseErr THEN [NEW AstNode { id: 1, state: NEW ValErr { err: st.err } }]
                ELSE [NEW AstNode { id: 1, state: NEW ValErr { err: '#ERR' } }]
            END AS ast_nodes,
            CASE WHEN st IS ParseDone THEN st.root_id ELSE 1 END AS root_id,
        |> CROSS JOIN UNNEST(ast_nodes) AS n
        |> SELECT col, row, raw, n.id AS id, n.id = root_id AS is_root, n.state AS state
       )
);

-- Evaluates one AST node bottom-up using the current sheet-wide node snapshot (no regexes).
CREATE FUNCTION eval_node(n EvalNode, nodes ARRAY<EvalNode>) RETURNS EvalNode AS (CASE
    WHEN n.state IS PendingRef THEN apply(
        array_find(
            nodes,
            x -> x.is_root AND x.col = n.state.ref_col AND x.row = n.state.ref_row,
        ),
        ref ->
            CASE
                WHEN ref IS NULL THEN replace_fields(n, NEW ValNum { val: 0.0 } AS state)
                WHEN ref.state IS ValErr THEN replace_fields(n, ref.state AS state)
                WHEN ref.state IS ValNum THEN replace_fields(n, ref.state AS state)
                WHEN ref.state IS ValText | ValRange THEN replace_fields(
                    n,
                    NEW ValErr { err: '#ERR' } AS state,
                )
                ELSE n
            END,
    )
    WHEN n.state IS PendingRange THEN apply(
        array_filter(
            nodes,
            x ->
                x.is_root
                    AND x.col BETWEEN least(n.state.c1, n.state.c2)
                        AND greatest(n.state.c1, n.state.c2)
                    AND x.row BETWEEN least(n.state.r1, n.state.r2)
                        AND greatest(n.state.r1, n.state.r2),
        ),
        in_range ->
            CASE
                WHEN array_includes(in_range, x -> x.state IS ValErr) THEN replace_fields(
                    n,
                    array_find(in_range, x -> x.state IS ValErr).state AS state,
                )
                WHEN array_includes(
                    in_range,
                    x -> x.state IS PendingRef | PendingRange | PendingCall,
                ) THEN n
                ELSE replace_fields(
                    n,
                    NEW ValRange {
                        vals: array_transform(
                            array_filter(in_range, x -> x.state IS ValNum),
                            x -> CASE WHEN x.state IS ValNum THEN x.state.val ELSE 0.0 END,
                        ),
                    } AS state,
                )
            END,
    )
    WHEN n.state IS PendingCall THEN apply(
        array_transform(
            n.state.child_ids,
            cid -> array_find(nodes, x -> x.col = n.col AND x.row = n.row AND x.id = cid),
        ),
        kids ->
            CASE
                WHEN array_includes(kids, k -> k.state IS ValErr) THEN replace_fields(
                    n,
                    array_find(kids, k -> k.state IS ValErr).state AS state,
                )
                WHEN array_includes(
                    kids,
                    k -> k.state IS PendingRef | PendingRange | PendingCall,
                ) THEN n
                WHEN n.state.op = 'neg' THEN apply(
                    kids[safe_offset(0)].state,
                    a ->
                        CASE
                            WHEN a IS ValNum THEN replace_fields(
                                n,
                                NEW ValNum { val: -a.val } AS state,
                            )
                            ELSE replace_fields(n, NEW ValErr { err: '#ERR' } AS state)
                        END,
                )
                WHEN n.state.op IN ('add', 'sub', 'mul', 'div', 'mod') THEN apply(
                    STRUCT(kids[safe_offset(0)].state AS a, kids[safe_offset(1)].state AS b),
                    ab ->
                        CASE
                            WHEN ab.a IS ValNum AND ab.b IS ValNum THEN if(
                                n.state.op IN ('div', 'mod') AND ab.b.val = 0.0,
                                replace_fields(n, NEW ValErr { err: '#DIV/0' } AS state),
                                replace_fields(
                                    n,
                                    NEW ValNum {
                                        val: CASE n.state.op
                                            WHEN 'add' THEN ab.a.val + ab.b.val
                                            WHEN 'sub' THEN ab.a.val - ab.b.val
                                            WHEN 'mul' THEN ab.a.val * ab.b.val
                                            WHEN 'div' THEN ab.a.val / ab.b.val
                                            ELSE ab.a.val
                                                - floor(ab.a.val / ab.b.val) * ab.b.val
                                        END,
                                    } AS state,
                                ),
                            )
                            ELSE replace_fields(n, NEW ValErr { err: '#ERR' } AS state)
                        END,
                )
                ELSE replace_fields(
                    n,
                    NEW ValNum {
                        val: agg_nums(
                            n.state.op,
                            (kids)
                                .array_reduce(
                                    ARRAY<FLOAT64>[],
                                    (acc, k) ->
                                        CASE
                                            WHEN k.state IS ValRange THEN array_concat(
                                                acc,
                                                k.state.vals,
                                            )
                                            WHEN k.state IS ValNum THEN array_concat(
                                                acc,
                                                [k.state.val],
                                            )
                                            ELSE acc
                                        END,
                                ),
                        ),
                    } AS state,
                )
            END,
    )
    ELSE n
END);

-- Table function: evaluates a flat AST node table to a fixpoint and returns one row per cell.
CREATE TABLE FUNCTION eval_formulas(
    src ANY TABLE,
    col COLUMN<INT64> OF src DEFAULT col,
    row COLUMN<INT64> OF src DEFAULT row,
    id COLUMN<INT64> OF src DEFAULT id,
    is_root COLUMN<BOOL> OF src DEFAULT is_root,
    state COLUMN<NodeState> OF src DEFAULT state,
) AS (
    FROM src
    |> AGGREGATE ifnull(
        array_agg(NEW EvalNode { col: col, row: row, id: id, is_root: is_root, state: state }),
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
            WHEN n.state IS ValErr THEN CAST(n.state.err AS STRING)
            WHEN n.state IS ValNum THEN format_num(n.state.val)
            WHEN n.state IS ValText THEN CAST(NULL AS STRING)
            WHEN n.state IS ValRange THEN '#ERR'
            ELSE '#CYCLE'
        END AS display,
        n.state IS ValNum AS is_num,
        NOT (n.state IS ValNum | ValText) AS is_err,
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
    edit: NEW EditIdle {},
    scroll_col: 0,
    scroll_row: 0,
};

-- ============================================================================
-- 3. Intent (Cell Editor Submit Stream + Grid Clicks, Keys & Scroll Controls)
-- ============================================================================

CREATE TYPE Dir AS 'left' | 'right' | 'up' | 'down';
CREATE TYPE ButtonAction AS 'edit' | 'clear' | Dir;

CREATE TYPE SubmitCell AS STRUCT<kind 'submit', text STRING>;
CREATE TYPE SelectCell AS STRUCT<kind 'select', col INT64, row INT64>;
CREATE TYPE StartEditCell AS STRUCT<kind 'start_edit', col INT64, row INT64>;
CREATE TYPE ScrollIntent AS STRUCT<kind 'scroll', dir Dir>;
CREATE TYPE MoveIntent AS STRUCT<kind 'move', dir Dir>;
CREATE TYPE EditSelected AS STRUCT<kind 'edit'>;
CREATE TYPE ClearSelected AS STRUCT<kind 'clear'>;
CREATE TYPE EnterKey AS STRUCT<kind 'enter_key'>;
CREATE TYPE CancelEdit AS STRUCT<kind 'cancel_edit'>;
CREATE TYPE Intent AS SubmitCell | SelectCell | StartEditCell | ScrollIntent | MoveIntent | EditSelected | ClearSelected | EnterKey | CancelEdit;

CREATE STREAM cell_submits (value STRING);
CREATE STREAM button_actions (value ButtonAction);

CREATE STREAM intents AS (
    FROM stream_merge(
        (
            FROM cell_submits
            |> SELECT CAST(NEW SubmitCell { text: value } AS Intent) AS intent
        ),
        (
            FROM button_actions
            |> SELECT CASE value
                WHEN 'edit' THEN CAST(NEW EditSelected {} AS Intent)
                WHEN 'clear' THEN CAST(NEW ClearSelected {} AS Intent)
                ELSE CAST(NEW ScrollIntent { dir: value } AS Intent)
               END AS intent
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
            |> SELECT CASE
                WHEN type = 'double_click' THEN CAST(
                    NEW StartEditCell { col: keys.cell.col, row: keys.cell.row } AS Intent
                )
                WHEN type = 'click' THEN CAST(
                    NEW SelectCell { col: keys.cell.col, row: keys.cell.row } AS Intent
                )
                WHEN key = 'Escape' THEN CAST(NEW CancelEdit {} AS Intent)
                WHEN key = 'Enter' THEN CAST(NEW EnterKey {} AS Intent)
                WHEN key = 'ArrowLeft' THEN CAST(NEW MoveIntent { dir: 'left' } AS Intent)
                WHEN key = 'ArrowRight' THEN CAST(NEW MoveIntent { dir: 'right' } AS Intent)
                WHEN key = 'ArrowUp' THEN CAST(NEW MoveIntent { dir: 'up' } AS Intent)
                ELSE CAST(NEW MoveIntent { dir: 'down' } AS Intent)
               END AS intent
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
        CASE
            WHEN e.intent IS SelectCell THEN if(
                e.intent.col IS NOT NULL AND e.intent.row IS NOT NULL,
                replace_fields(
                    s,
                    e.intent.col AS sel_col,
                    e.intent.row AS sel_row,
                    NEW EditIdle {} AS edit,
                ),
                s,
            )
            WHEN e.intent IS StartEditCell THEN if(
                e.intent.col IS NOT NULL AND e.intent.row IS NOT NULL,
                replace_fields(
                    s,
                    e.intent.col AS sel_col,
                    e.intent.row AS sel_row,
                    NEW Editing { col: e.intent.col, row: e.intent.row } AS edit,
                ),
                s,
            )
            WHEN e.intent IS EditSelected THEN replace_fields(
                s,
                NEW Editing { col: s.sel_col, row: s.sel_row } AS edit,
                clamp_scroll(s.sel_col, s.scroll_col, vis_cols, num_cols) AS scroll_col,
                clamp_scroll(s.sel_row, s.scroll_row, vis_rows, num_rows) AS scroll_row,
            )
            WHEN e.intent IS ClearSelected THEN replace_fields(
                s,
                upsert_cell(s.cells, s.sel_col, s.sel_row, '') AS cells,
                NEW EditIdle {} AS edit,
            )
            WHEN e.intent IS EnterKey THEN if(
                s.edit IS EditIdle,
                replace_fields(
                    s,
                    NEW Editing { col: s.sel_col, row: s.sel_row } AS edit,
                    clamp_scroll(s.sel_col, s.scroll_col, vis_cols, num_cols) AS scroll_col,
                    clamp_scroll(s.sel_row, s.scroll_row, vis_rows, num_rows) AS scroll_row,
                ),
                s,
            )
            WHEN e.intent IS CancelEdit THEN replace_fields(s, NEW EditIdle {} AS edit)
            WHEN e.intent IS SubmitCell THEN CASE
                WHEN s.edit IS Editing THEN replace_fields(
                    s,
                    upsert_cell(s.cells, s.edit.col, s.edit.row, ifnull(e.intent.text, '')) AS cells,
                    NEW EditIdle {} AS edit,
                )
                ELSE s
            END
            WHEN e.intent IS ScrollIntent THEN CASE e.intent.dir
                WHEN 'left' THEN replace_fields(
                    s,
                    greatest(0, s.scroll_col - 3) AS scroll_col,
                    NEW EditIdle {} AS edit,
                )
                WHEN 'right' THEN replace_fields(
                    s,
                    least(num_cols - vis_cols, s.scroll_col + 3) AS scroll_col,
                    NEW EditIdle {} AS edit,
                )
                WHEN 'up' THEN replace_fields(
                    s,
                    greatest(0, s.scroll_row - 5) AS scroll_row,
                    NEW EditIdle {} AS edit,
                )
                ELSE replace_fields(
                    s,
                    least(num_rows - vis_rows, s.scroll_row + 5) AS scroll_row,
                    NEW EditIdle {} AS edit,
                )
            END
            WHEN e.intent IS MoveIntent THEN if(
                s.edit IS EditIdle,
                CASE e.intent.dir
                    WHEN 'left' THEN apply(
                        greatest(0, s.sel_col - 1),
                        nc ->
                            replace_fields(
                                s,
                                nc AS sel_col,
                                clamp_scroll(nc, s.scroll_col, vis_cols, num_cols) AS scroll_col,
                            ),
                    )
                    WHEN 'right' THEN apply(
                        least(num_cols - 1, s.sel_col + 1),
                        nc ->
                            replace_fields(
                                s,
                                nc AS sel_col,
                                clamp_scroll(nc, s.scroll_col, vis_cols, num_cols) AS scroll_col,
                            ),
                    )
                    WHEN 'up' THEN apply(
                        greatest(0, s.sel_row - 1),
                        nr ->
                            replace_fields(
                                s,
                                nr AS sel_row,
                                clamp_scroll(nr, s.scroll_row, vis_rows, num_rows) AS scroll_row,
                            ),
                    )
                    ELSE apply(
                        least(num_rows - 1, s.sel_row + 1),
                        nr ->
                            replace_fields(
                                s,
                                nr AS sel_row,
                                clamp_scroll(nr, s.scroll_row, vis_rows, num_rows) AS scroll_row,
                            ),
                    )
                END,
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
SET edit_seed = (
    FROM one_row
    |> CASE
        WHEN model.edit IS Editing THEN (
            |> LEFT JOIN evaluated AS ev ON ev.col = model.edit.col AND ev.row = model.edit.row
            |> SELECT ifnull(ev.raw, '')
        )
        ELSE (|> SELECT '')
    END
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
                model.edit IS Editing
                    AND g.c_idx = model.edit.col
                    AND g.r_idx = model.edit.row AS is_edit,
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
                |> CASE
                    WHEN model.edit IS Editing
                        AND model.edit.col BETWEEN model.scroll_col AND model.scroll_col + vis_cols - 1
                        AND model.edit.row BETWEEN model.scroll_row AND model.scroll_row + vis_rows - 1 THEN (
                        |> SELECT
                            model.edit.row AS row,
                            model.edit.col AS col,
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
                    ELSE (
                        |> WHERE FALSE
                        |> SELECT
                            CAST(NULL AS INT64) AS row,
                            CAST(NULL AS INT64) AS col,
                            layout(text_box('')) AS cell_view,
                    )
                END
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
            disabled => model.edit IS Editing,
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
