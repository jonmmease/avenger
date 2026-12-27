//! End-to-end runtime tests for closed union types (`A | B`) and singleton string literal types.
mod pass;

use arrow::array::{Array, AsArray};
use arrow::datatypes::DataType;
use avenger_sql::types;

#[tokio::test]
async fn auto_fill_new_and_literal_validation() {
    let sql = "
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Align AS 'left' | 'center' | 'right';
        DECLARE a Align DEFAULT 'left';
        FROM one_row |> SELECT
            (NEW Idle {}).kind AS k1,
            (NEW Idle { kind: 'idle' }).kind AS k2,
            (NEW Ready { n: 42 }).kind AS k3,
            (NEW Ready { n: 42 }).n AS n3,
            a AS align_val,
            CONCAT('align=', a) AS widened;
    ";
    let batches = pass::run(sql).await.expect("auto_fill query");
    let b = &batches[0];
    assert_eq!(b.column(0).as_string_view().value(0), "idle");
    assert_eq!(b.column(1).as_string_view().value(0), "idle");
    assert_eq!(b.column(2).as_string_view().value(0), "ready");
    assert_eq!(b.column(3).as_primitive::<arrow::datatypes::Int64Type>().value(0), 42);
    assert_eq!(b.column(4).as_string_view().value(0), "left");
    assert_eq!(b.column(5).as_string_view().value(0), "align=left");
    assert_eq!(
        types::enum_values(b.schema().field(4)),
        Some(vec!["center".into(), "left".into(), "right".into()])
    );
    assert_eq!(b.schema().field(5).data_type(), &DataType::Utf8View);
    assert!(!types::is_enum(b.schema().field(5)));

    // Mismatched literal or NULL in NEW is rejected at compile time.
    for bad in [
        "CREATE TYPE Idle AS STRUCT<kind 'idle'>; FROM one_row |> SELECT NEW Idle { kind: 'ready' };",
        "CREATE TYPE Idle AS STRUCT<kind 'idle'>; FROM one_row |> SELECT NEW Idle { kind: NULL };",
        "CREATE TYPE Align AS 'left' | 'right'; DECLARE a Align DEFAULT 'top'; FROM one_row |> SELECT a;",
    ] {
        assert!(!pass::errors(bad).is_empty(), "{bad} should fail");
    }
}

#[tokio::test]
async fn union_upcast_preserves_sql_null_on_nullable_expressions() {
    let sql = "
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Status AS Idle | Ready;
        CREATE FUNCTION to_status(x Status) RETURNS Status AS (x);
        FROM UNNEST([NEW Ready { n: 1 }, CAST(NULL AS Ready)]) AS r
        |> EXTEND to_status(r) AS s
        |> SELECT s IS NULL AS is_null, s;
    ";
    let batches = pass::run(sql).await.expect("nullable upcast");
    let b = &batches[0];
    assert_eq!(b.num_rows(), 2);
    let nulls = b.column(0).as_boolean();
    assert!(!nulls.value(0));
    assert!(nulls.value(1));
    assert!(!b.column(1).is_null(0));
    assert!(b.column(1).is_null(1));
    assert!(types::is_union(b.schema().field(1)));

    // Non-constructor STRUCT<s Idle> -> STRUCT<s Status> preserves outer nulls and union metadata.
    let nested_sql = "
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Status AS Idle | Ready;
        CREATE TYPE WrapIdle AS STRUCT<s Idle>;
        CREATE FUNCTION wrap_status(w STRUCT<s Status>) RETURNS STRUCT<s Status> AS (w);
        FROM UNNEST([NEW WrapIdle { s: NEW Idle {} }, CAST(NULL AS WrapIdle)]) AS w
        |> EXTEND wrap_status(w) AS out
        |> SELECT out IS NULL AS is_null, out;
    ";
    let batches = pass::run(nested_sql).await.expect("nested struct union upcast");
    let b = &batches[0];
    assert_eq!(b.num_rows(), 2);
    assert!(!b.column(0).as_boolean().value(0));
    assert!(b.column(0).as_boolean().value(1));
    assert!(!b.column(1).is_null(0));
    assert!(b.column(1).is_null(1));
    let schema = b.schema();
    let DataType::Struct(out_fields) = schema.field(1).data_type() else {
        panic!("expected Struct");
    };
    assert!(types::is_union(&out_fields[0]));
}

#[tokio::test]
async fn union_equality_nullif_array_includes_and_ordering_rejection() {
    let sql = "
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Status AS Idle | Ready;
        DECLARE s1 Status DEFAULT NEW Idle {};
        DECLARE s2 Status DEFAULT NEW Idle {};
        DECLARE s3 Status DEFAULT NEW Ready { n: 5 };
        DECLARE s_null Status DEFAULT NULL;
        DECLARE arr ARRAY<Status> DEFAULT [NEW Idle {}, NEW Ready { n: 5 }];
        FROM one_row |> SELECT
            s1 = s2 AS eq_same,
            s1 = s3 AS eq_diff,
            s1 IS DISTINCT FROM s3 AS dist_diff,
            s_null IS NOT DISTINCT FROM CAST(NULL AS Status) AS null_same,
            NULLIF(s1, s2) IS NULL AS nullif_match,
            arr = ARRAY<Status>[NEW Idle {}, NEW Ready { n: 5 }] AS arr_eq,
            arr IS DISTINCT FROM ARRAY<Status>[NEW Idle {}, NEW Ready { n: 6 }] AS arr_dist,
            ARRAY_INCLUDES(arr, NEW Idle {}) AS includes_idle;
    ";
    let batches = pass::run(sql).await.expect("union equality");
    let b = &batches[0];
    let bool_at = |col: usize| {
        assert!(!b.column(col).is_null(0), "col {col} was unexpectedly NULL");
        b.column(col).as_boolean().value(0)
    };
    assert!(bool_at(0)); // eq_same
    assert!(!bool_at(1)); // eq_diff
    assert!(bool_at(2)); // dist_diff
    assert!(bool_at(3)); // null_same
    assert!(bool_at(4)); // nullif_match
    assert!(bool_at(5)); // arr_eq
    assert!(bool_at(6)); // arr_dist
    assert!(bool_at(7)); // includes_idle

    // Ordering comparisons on tagged-struct unions must be rejected.
    let bad = "
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Status AS Idle | Ready;
        DECLARE a Status DEFAULT NEW Idle {};
        DECLARE b Status DEFAULT NEW Ready { n: 1 };
        FROM one_row |> SELECT a < b;
    ";
    let errors = pass::errors(bad);
    assert!(
        errors.iter().any(|(m, _)| m.contains("Ordering comparison")),
        "expected ordering error, got {errors:?}"
    );
}

#[tokio::test]
async fn replace_fields_contextual_typing_and_union_protection() {
    let sql = "
        CREATE TYPE Phase AS 'ready' | 'playing' | 'over';
        CREATE TYPE Game AS STRUCT<phase Phase, score INT64>;
        DECLARE g Game DEFAULT NEW Game { phase: 'ready', score: 0 };
        FROM one_row
        |> SELECT REPLACE_FIELDS(
            g,
            CASE WHEN g.score = 0 THEN 'playing' ELSE g.phase END AS phase,
            g.score + 10 AS score
        ) AS next_g;
    ";
    let batches = pass::run(sql).await.expect("replace_fields contextual");
    let b = &batches[0];
    let schema = b.schema();
    let DataType::Struct(fields) = schema.field(0).data_type() else {
        panic!("expected Struct");
    };
    assert_eq!(
        types::enum_values(&fields[0]),
        Some(vec!["over".into(), "playing".into(), "ready".into()])
    );
    let s = b.column(0).as_struct();
    assert_eq!(s.column(0).as_string_view().value(0), "playing");
    assert_eq!(
        s.column(1)
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0),
        10
    );

    // Replacing a union-typed struct field preserves non-nullable `__tag`.
    let union_replace_sql = "
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Status AS Idle | Ready;
        CREATE TYPE Holder AS STRUCT<s Status, n INT64>;
        DECLARE h Holder DEFAULT NEW Holder { s: NEW Idle {}, n: 1 };
        FROM one_row |> SELECT REPLACE_FIELDS(h, NEW Ready { n: 2 } AS s) AS next_h;
    ";
    let batches = pass::run(union_replace_sql)
        .await
        .expect("replace union field");
    let schema = batches[0].schema();
    let DataType::Struct(holder_fields) = schema.field(0).data_type() else {
        panic!("expected Struct");
    };
    assert!(types::is_union(&holder_fields[0]));
    let DataType::Struct(union_fields) = holder_fields[0].data_type() else {
        panic!("expected union Struct");
    };
    assert_eq!(union_fields[0].name(), "__tag");
    assert!(!union_fields[0].is_nullable());

    // Reject REPLACE_FIELDS on a union root (blocks __tag corruption) and literal mutation.
    for (bad, expect) in [
        (
            "CREATE TYPE Idle AS STRUCT<kind 'idle'>;
             CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
             CREATE TYPE Status AS Idle | Ready;
             DECLARE s Status DEFAULT NEW Idle {};
             FROM one_row |> SELECT REPLACE_FIELDS(s, 1 AS __tag);",
            "REPLACE_FIELDS requires a STRUCT",
        ),
        (
            "CREATE TYPE Idle AS STRUCT<kind 'idle'>;
             DECLARE i Idle DEFAULT NEW Idle {};
             FROM one_row |> SELECT REPLACE_FIELDS(i, 'ready' AS kind);",
            "Cannot replace literal field",
        ),
    ] {
        let errors = pass::errors(bad);
        assert!(
            errors.iter().any(|(m, _)| m.contains(expect)),
            "{bad}\nexpected `{expect}`, got {errors:?}"
        );
    }
}

#[tokio::test]
async fn array_concat_group_by_and_mixed_enum_upcast() {
    let sql = "
        CREATE TYPE AddEntry AS STRUCT<kind 'add', id INT64>;
        CREATE TYPE ResizeEntry AS STRUCT<kind 'resize', id INT64, d FLOAT64>;
        CREATE TYPE HistoryEntry AS AddEntry | ResizeEntry;
        CREATE TYPE Align AS 'left' | 'right';
        CREATE TYPE Mixed AS Align | FLOAT64;
        DECLARE hist ARRAY<HistoryEntry> DEFAULT [NEW AddEntry { id: 1 }];
        DECLARE a Align DEFAULT 'left';
        DECLARE m1 Mixed DEFAULT a;
        DECLARE m2 Mixed DEFAULT 3.5;
        FROM one_row
        |> SELECT
            ARRAY_LENGTH(ARRAY_CONCAT(hist, [NEW ResizeEntry { id: 2, d: 10.0 }])) AS len,
            m1 = m2 AS mixed_eq,
            ARRAY_LENGTH(ARRAY_CONCAT(ARRAY<Mixed>[3.5], ['left'])) AS mixed_len;
    ";
    let batches = pass::run(sql).await.expect("array_concat and mixed upcast");
    let b = &batches[0];
    assert_eq!(
        b.column(0)
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0),
        2
    );
    assert!(!b.column(1).as_boolean().value(0));
    assert_eq!(
        b.column(2)
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0),
        2
    );

    // GROUP BY and ANY_VALUE preserve enum/union extension metadata.
    let agg_sql = "
        CREATE TYPE Align AS 'left' | 'right';
        FROM UNNEST(ARRAY<Align>['left', 'right', 'left']) AS a
        |> AGGREGATE COUNT(*) AS n, ANY_VALUE(a) AS sample GROUP BY a
        |> ORDER BY a;
    ";
    let batches = pass::run(agg_sql).await.expect("group by enum");
    let b = &batches[0];
    assert_eq!(b.num_rows(), 2);
    assert!(types::is_enum(b.schema().field(0)));
    assert!(types::is_enum(b.schema().field(2)));
}

#[tokio::test]
async fn cast_and_safe_cast_unions_enums_and_downstream_pipe() {
    // Union -> variant, union -> sub-union, mixed Align | FLOAT64 <-> Align, STRING -> enum,
    // and |> SET state = CAST(state AS Ready) |> SELECT state.n.
    let sql = "
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Loading AS STRUCT<kind 'loading'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Status AS Idle | Loading | Ready;
        CREATE TYPE Active AS Loading | Ready;

        FROM UNNEST(ARRAY<Status>[NEW Idle {}, NEW Ready { n: 42 }, CAST(NULL AS Status)]) AS state
        |> SELECT
            SAFE_CAST(state AS Ready) AS safe_ready,
            SAFE_CAST(state AS Active) AS safe_active;
    ";
    let batches = pass::run(sql).await.expect("safe_cast union");
    let b = &batches[0];
    assert_eq!(b.num_rows(), 3);
    // Row 0: Idle -> NULL for both Ready and Active
    assert!(b.column(0).is_null(0));
    assert!(b.column(1).is_null(0));
    // Row 1: Ready { n: 42 } -> non-null
    assert!(!b.column(0).is_null(1));
    assert_eq!(
        b.column(0)
            .as_struct()
            .column(1)
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(1),
        42
    );
    assert!(!b.column(1).is_null(1));
    assert!(types::is_union(b.schema().field(1)));
    // Row 2: NULL -> NULL
    assert!(b.column(0).is_null(2));
    assert!(b.column(1).is_null(2));

    // Mixed Align | FLOAT64 <-> Align and SAFE_CAST(STRING AS FnOp)
    let mixed_sql = "
        CREATE TYPE Align AS 'left' | 'right';
        CREATE TYPE Mixed AS Align | FLOAT64;
        CREATE TYPE FnOp AS 'sum' | 'prod' | 'avg';
        DECLARE m1 Mixed DEFAULT 'left';
        DECLARE m2 Mixed DEFAULT 2.5;
        DECLARE m_null Mixed DEFAULT NULL;
        FROM UNNEST(['sum', 'bogus', CAST(NULL AS STRING)]) AS op_str
        |> SELECT
            SAFE_CAST(op_str AS FnOp) AS parsed_op,
            SAFE_CAST(m1 AS Align) AS m1_align,
            SAFE_CAST(m2 AS Align) AS m2_align,
            SAFE_CAST(m_null AS Align) AS m_null_align,
            CAST(m1 AS Align) AS m1_cast_align,
            CAST(m2 AS FLOAT64) AS m2_cast_f64,
            SAFE_CAST(m1 AS STRING) AS m1_str,
            SAFE_CAST(m2 AS STRING) AS m2_str,
            CAST(m1 AS STRING) AS m1_cast_str;
    ";
    let batches = pass::run(mixed_sql).await.expect("mixed and string enum cast");
    let b = &batches[0];
    let schema = b.schema();
    assert!(types::is_enum(schema.field(0)));
    assert!(types::is_enum(schema.field(1)));
    assert!(!types::is_enum(schema.field(6)));
    assert!(!types::is_literal(schema.field(6)));
    assert_eq!(b.column(0).as_string_view().value(0), "sum");
    assert!(b.column(0).is_null(1));
    assert!(b.column(0).is_null(2));
    assert_eq!(b.column(1).as_string_view().value(0), "left");
    assert!(b.column(2).is_null(0));
    assert!(b.column(3).is_null(0));
    assert_eq!(b.column(4).as_string_view().value(0), "left");
    assert_eq!(
        b.column(5)
            .as_primitive::<arrow::datatypes::Float64Type>()
            .value(0),
        2.5
    );
    assert_eq!(b.column(6).as_string_view().value(0), "left");
    assert!(b.column(7).is_null(0));
    assert_eq!(b.column(8).as_string_view().value(0), "left");

    // Downstream pipeline |> SET state = CAST(state AS Ready) |> SELECT state.n
    let pipe_sql = "
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Status AS Idle | Ready;
        FROM UNNEST(ARRAY<Status>[NEW Idle {}, NEW Ready { n: 7 }, NEW Ready { n: 9 }]) AS state
        |> WHERE state IS Ready
        |> SET state = CAST(state AS Ready)
        |> SELECT state.n AS n
        |> ORDER BY n;
    ";
    let batches = pass::run(pipe_sql).await.expect("pipe SET CAST");
    let b = &batches[0];
    let ns = b.column(0).as_primitive::<arrow::datatypes::Int64Type>();
    assert_eq!(ns.values(), &[7, 9]);

    // Runtime CAST failures on mismatched variant / invalid string
    for (bad_sql, expected) in [
        (
            "CREATE TYPE Idle AS STRUCT<kind 'idle'>;
             CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
             CREATE TYPE Status AS Idle | Ready;
             DECLARE s Status DEFAULT NEW Idle {};
             FROM one_row |> SELECT CAST(s AS Ready);",
            "Cannot cast union value to",
        ),
        (
            "CREATE TYPE FnOp AS 'sum' | 'prod';
             FROM one_row |> SELECT CAST('bogus' AS FnOp);",
            "Cannot cast 'bogus'",
        ),
    ] {
        let err = pass::run(bad_sql).await.unwrap_err();
        assert!(
            err.iter().any(|m| m.contains(expected)),
            "{bad_sql}\nexpected `{expected}`, got: {err:?}"
        );
    }

    // Compile-time error for disjoint union cast
    let disjoint_cast = "
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Other AS STRUCT<kind 'other'>;
        CREATE TYPE Status AS Idle | Ready;
        DECLARE s Status DEFAULT NEW Idle {};
        FROM one_row |> SELECT CAST(s AS Other);
    ";
    assert!(!pass::errors(disjoint_cast).is_empty());
}

#[tokio::test]
async fn runtime_is_tests_precedence_and_zero_overlap() {
    let sql = "
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Loading AS STRUCT<kind 'loading'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Status AS Idle | Loading | Ready;

        FROM UNNEST(ARRAY<Status>[NEW Idle {}, NEW Ready { n: 1 }, CAST(NULL AS Status)]) AS s
        |> EXTEND
            s IS Ready AS is_ready,
            s IS NOT Ready AS is_not_ready,
            s IS Idle | Loading AS is_not_done,
            s IS NOT Idle | Loading AS is_done_or_null
        |> SELECT is_ready, is_not_ready, is_not_done, is_done_or_null;
    ";
    let batches = pass::run(sql).await.expect("runtime IS on union");
    let b = &batches[0];
    let col = |i: usize| -> Vec<bool> {
        let a = b.column(i).as_boolean();
        (0..a.len())
            .map(|r| {
                assert!(!a.is_null(r), "IS must be non-null at col {i} row {r}");
                a.value(r)
            })
            .collect()
    };
    assert_eq!(col(0), vec![false, true, false]); // IS Ready (NULL -> false)
    assert_eq!(col(1), vec![true, false, true]); // IS NOT Ready (NULL -> true)
    assert_eq!(col(2), vec![true, false, false]); // IS Idle | Loading
    assert_eq!(col(3), vec![false, true, true]); // IS NOT Idle | Loading

    // Precedence f<T>(t Status, x T) + enum IS + mixed IS
    let sql2 = "
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Status AS Idle | Ready;
        CREATE TYPE Align AS 'left' | 'right';
        CREATE TYPE Mixed AS Align | FLOAT64;
        CREATE FUNCTION test_precedence<T>(t Status, x T) AS (
            STRUCT(t IS Ready AS val_is_ready, x IS DATE AS generic_is_date)
        );
        CREATE FUNCTION test_type_param<T>(v T) AS (T IS INT64);
        DECLARE s Status DEFAULT NEW Ready { n: 3 };
        DECLARE a Align DEFAULT 'left';
        DECLARE a_null Align DEFAULT NULL;
        DECLARE m Mixed DEFAULT 'right';
        FROM one_row |> SELECT
            test_precedence(s, 10) AS p,
            test_type_param(10) AS type_is_int,
            a IS 'left' AS a_left,
            a IS NOT 'left' AS a_not_left,
            a_null IS 'left' AS null_left,
            a_null IS NOT 'left' AS null_not_left,
            m IS Align AS m_align,
            m IS FLOAT64 AS m_f64;
    ";
    let batches = pass::run(sql2).await.expect("precedence and enum IS");
    let b = &batches[0];
    let p = b.column(0).as_struct();
    assert!(p.column(0).as_boolean().value(0)); // t IS Ready (value takes precedence over T)
    assert!(!p.column(1).as_boolean().value(0)); // x IS DATE (generic value zero-overlap allowed)
    assert!(b.column(1).as_boolean().value(0)); // T IS INT64 (type param when unshadowed)
    assert!(b.column(2).as_boolean().value(0));
    assert!(!b.column(3).as_boolean().value(0));
    assert!(!b.column(4).as_boolean().value(0));
    assert!(b.column(5).as_boolean().value(0));
    assert!(b.column(6).as_boolean().value(0));
    assert!(!b.column(7).as_boolean().value(0));

    // Compile-time zero-overlap errors on concrete unions and enums
    for bad in [
        "CREATE TYPE Idle AS STRUCT<kind 'idle'>;
         CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
         CREATE TYPE Other AS STRUCT<kind 'other'>;
         CREATE TYPE Status AS Idle | Ready;
         DECLARE s Status DEFAULT NEW Idle {};
         FROM one_row |> SELECT s IS Other;",
        "CREATE TYPE Align AS 'left' | 'right';
         DECLARE a Align DEFAULT 'left';
         FROM one_row |> SELECT a IS 'top';",
    ] {
        let errs = pass::errors(bad);
        assert!(
            errs.iter().any(|(m, _)| m.contains("can never be")),
            "{bad}\nexpected zero-overlap error, got: {errs:?}"
        );
    }
}

#[tokio::test]
async fn shared_field_projection_and_zero_overlap_enum_comparisons() {
    let sql = "
        CREATE TYPE Circle AS STRUCT<kind 'circle', id INT64, r FLOAT64>;
        CREATE TYPE Rect AS STRUCT<kind 'rect', id INT64, w FLOAT64, h FLOAT64>;
        CREATE TYPE Shape AS Circle | Rect;
        FROM UNNEST(ARRAY<Shape>[
            NEW Circle { id: 1, r: 5.0 },
            NEW Rect { id: 2, w: 3.0, h: 4.0 },
            CAST(NULL AS Shape)
        ]) AS shape
        |> SELECT shape.kind AS kind, shape.id AS id;
    ";
    let batches = pass::run(sql).await.expect("shared field projection");
    let b = &batches[0];
    assert_eq!(
        types::enum_values(b.schema().field(0)),
        Some(vec!["circle".into(), "rect".into()])
    );
    let kinds = b.column(0).as_string_view();
    assert_eq!(kinds.value(0), "circle");
    assert_eq!(kinds.value(1), "rect");
    assert!(kinds.is_null(2));
    let ids = b.column(1).as_primitive::<arrow::datatypes::Int64Type>();
    assert_eq!(ids.value(0), 1);
    assert_eq!(ids.value(1), 2);
    assert!(ids.is_null(2));

    // Non-shared field error names the missing variant
    let missing_field = "
        CREATE TYPE Circle AS STRUCT<kind 'circle', r FLOAT64>;
        CREATE TYPE Rect AS STRUCT<kind 'rect', w FLOAT64>;
        CREATE TYPE Shape AS Circle | Rect;
        DECLARE s Shape DEFAULT NEW Circle { r: 1.0 };
        FROM one_row |> SELECT s.r;
    ";
    let errs = pass::errors(missing_field);
    assert!(
        errs.iter()
            .any(|(m, _)| m.contains("does not exist in variant")),
        "expected missing variant field error, got: {errs:?}"
    );

    // Zero-overlap enum comparisons are compile-time errors
    let align_prefix = "CREATE TYPE Align AS 'left' | 'right'; DECLARE a Align DEFAULT 'left';";
    for bad in [
        format!("{align_prefix} FROM one_row |> SELECT a = 'top';"),
        format!("{align_prefix} FROM one_row |> SELECT a IS DISTINCT FROM 'top';"),
        format!("{align_prefix} FROM one_row |> SELECT a IN ('top');"),
        format!("{align_prefix} FROM one_row |> SELECT a IN UNNEST(['top']);"),
        format!("{align_prefix} FROM one_row |> SELECT CASE a WHEN 'top' THEN 1 ELSE 0 END;"),
        "CREATE TYPE A AS 'x' | 'y'; CREATE TYPE B AS 'z' | 'w'; DECLARE a A DEFAULT 'x'; DECLARE b B DEFAULT 'z'; FROM one_row |> SELECT a = b;".to_string(),
    ] {
        let errs = pass::errors(&bad);
        assert!(
            errs.iter().any(|(m, _)| m.contains("no overlapping values")),
            "{bad}\nexpected zero-overlap comparison error, got: {errs:?}"
        );
    }

    // Dynamic STRING comparisons with an enum remain allowed
    let ok_dynamic = "
        CREATE TYPE Align AS 'left' | 'right';
        DECLARE a Align DEFAULT 'left';
        DECLARE dyn STRING DEFAULT 'top';
        FROM one_row |> SELECT
            a = dyn AS eq_dyn,
            a IN (dyn, 'left') AS in_dyn,
            CASE a WHEN dyn THEN 1 WHEN 'left' THEN 2 ELSE 0 END AS case_dyn;
    ";
    let batches = pass::run(ok_dynamic).await.expect("dynamic string comparison");
    let b = &batches[0];
    assert!(!b.column(0).as_boolean().value(0));
    assert!(b.column(1).as_boolean().value(0));
    assert_eq!(
        b.column(2)
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0),
        2
    );

    // Mixed literal + enum shared field preserves closed string enum.
    let mixed_kind = "
        CREATE TYPE Circle AS STRUCT<kind 'circle'>;
        CREATE TYPE Poly AS STRUCT<kind 'tri' | 'quad'>;
        CREATE TYPE MixedShape AS Circle | Poly;
        FROM UNNEST(ARRAY<MixedShape>[
            NEW Circle {},
            NEW Poly { kind: 'tri' },
            CAST(NULL AS MixedShape)
        ]) AS shape
        |> SELECT shape.kind AS kind;
    ";
    let batches = pass::run(mixed_kind).await.expect("mixed literal + enum shared field");
    let b = &batches[0];
    assert_eq!(
        types::enum_values(b.schema().field(0)),
        Some(vec!["circle".into(), "quad".into(), "tri".into()])
    );
    let kinds = b.column(0).as_string_view();
    assert_eq!(kinds.value(0), "circle");
    assert_eq!(kinds.value(1), "tri");
    assert!(kinds.is_null(2));
}

const STATUS_DDL: &str = "
    CREATE TYPE Idle AS STRUCT<kind 'idle'>;
    CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
    CREATE TYPE Status AS Idle | Ready;
";

#[tokio::test]
async fn narrowing_searched_case_simple_case_in_not_and_else_complement() {
    // Searched CASE, simple CASE on discriminant, != / IS DISTINCT FROM, and Ty::Null after
    // covering all variants.
    let sql = "
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Loading AS STRUCT<kind 'loading'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Status AS Idle | Loading | Ready;

        FROM UNNEST(ARRAY<Status>[
            NEW Idle {},
            NEW Loading {},
            NEW Ready { n: 12 },
            CAST(NULL AS Status)
        ]) AS state
        |> SELECT
            CASE state.kind
                WHEN 'idle'    THEN 'Waiting'
                WHEN 'loading' THEN 'Loading'
                WHEN 'ready'   THEN CONCAT('Rows: ', CAST(state.n AS STRING))
                ELSE IF(state IS NULL, 'Null', 'Other')
            END AS simple_label,
            CASE
                WHEN state IS Idle THEN -1
                WHEN NOT (state IS Ready) THEN 0
                ELSE state.n
            END AS searched_n,
            CASE
                WHEN state.kind != 'ready' THEN 0
                ELSE state.n
            END AS neq_n,
            CASE
                WHEN state.kind IS DISTINCT FROM 'ready' THEN 0
                ELSE state.n
            END AS dist_n;
    ";
    let batches = pass::run(sql).await.expect("case narrowing");
    let b = &batches[0];
    let labels: Vec<&str> = (0..4)
        .map(|i| b.column(0).as_string_view().value(i))
        .collect();
    assert_eq!(labels, vec!["Waiting", "Loading", "Rows: 12", "Null"]);
    let searched = b.column(1).as_primitive::<arrow::datatypes::Int64Type>();
    assert_eq!(searched.values(), &[-1, 0, 12, 0]);
    let neq = b.column(2).as_primitive::<arrow::datatypes::Int64Type>();
    assert_eq!(neq.value(0), 0);
    assert_eq!(neq.value(1), 0);
    assert_eq!(neq.value(2), 12);
    assert!(neq.is_null(3));
    let dist = b.column(3).as_primitive::<arrow::datatypes::Int64Type>();
    assert_eq!(dist.values(), &[0, 0, 12, 0]);

    // FormulaOp -> AggOp complement narrowing in ELSE
    let op_sql = "
        CREATE TYPE FormulaOp AS 'sum' | 'prod' | 'avg' | 'add' | 'sub';
        CREATE TYPE AggOp AS 'sum' | 'prod' | 'avg';
        CREATE FUNCTION eval_agg(op AggOp) RETURNS STRING AS (CONCAT('agg:', op));
        FROM UNNEST(ARRAY<FormulaOp>['add', 'sum', 'avg']) AS op
        |> SELECT CASE WHEN op IN ('add', 'sub') THEN CONCAT('bin:', op) ELSE eval_agg(op) END AS res;
    ";
    let batches = pass::run(op_sql).await.expect("FormulaOp -> AggOp narrowing");
    let vals: Vec<&str> = (0..3)
        .map(|i| batches[0].column(0).as_string_view().value(i))
        .collect();
    assert_eq!(vals, vec!["bin:add", "agg:sum", "agg:avg"]);
}

#[tokio::test]
async fn narrowing_if_origin_union_reunification_named_args_and_safe_if() {
    let sql = format!(
        "{STATUS_DDL}
        DECLARE items ARRAY<Status> DEFAULT [NEW Idle {{}}, NEW Ready {{ n: 10 }}];
        FROM UNNEST(ARRAY<Status>[NEW Idle {{}}, NEW Ready {{ n: 5 }}]) AS s
        |> SELECT
            IF(s IS Ready, REPLACE_FIELDS(s, s.n + 1 AS n), s) AS bumped,
            SAFE.IF(s IS Ready, s.n * 2, 0) AS safe_val,
            IF(else_result => -1, condition => s IS Ready, true_result => s.n) AS named_val,
            ARRAY_LENGTH(ARRAY_TRANSFORM(
                items,
                (x) -> IF(x IS Ready, REPLACE_FIELDS(x, x.n + 5 AS n), x)
            )) AS lambda_len;"
    );
    let batches = pass::run(&sql).await.expect("IF narrowing and origin reunification");
    let b = &batches[0];
    assert!(types::is_union(b.schema().field(0)));
    assert_eq!(
        b.column(1).as_primitive::<arrow::datatypes::Int64Type>().values(),
        &[0, 10]
    );
    assert_eq!(
        b.column(2).as_primitive::<arrow::datatypes::Int64Type>().values(),
        &[-1, 5]
    );
    assert_eq!(
        b.column(3).as_primitive::<arrow::datatypes::Int64Type>().value(0),
        2
    );

    // Incompatible branch in IF still fails (cannot re-unify with unrelated Other)
    let bad = format!(
        "{STATUS_DDL}
        CREATE TYPE Other AS STRUCT<kind 'other'>;
        DECLARE s Status DEFAULT NEW Idle {{}};
        FROM one_row |> SELECT IF(s IS Ready, s, NEW Other {{}});"
    );
    assert!(!pass::errors(&bad).is_empty());
}

#[tokio::test]
async fn narrowing_sub_union_shared_fields_nested_and_replace_fields_upcast() {
    let sql = "
        CREATE TYPE OverlayNone AS STRUCT<kind 'none'>;
        CREATE TYPE OverlayMenu AS STRUCT<kind 'menu', id INT64>;
        CREATE TYPE OverlayAdjust AS STRUCT<kind 'adjust', id INT64, d FLOAT64>;
        CREATE TYPE Overlay AS OverlayNone | OverlayMenu | OverlayAdjust;
        CREATE TYPE Model AS STRUCT<overlay Overlay>;

        FROM UNNEST([
            NEW Model { overlay: NEW OverlayNone {} },
            NEW Model { overlay: NEW OverlayMenu { id: 7 } },
            NEW Model { overlay: NEW OverlayAdjust { id: 9, d: 2.5 } }
        ]) AS model
        |> SELECT
            CASE
                WHEN model.overlay IS OverlayMenu | OverlayAdjust THEN model.overlay.id
                ELSE -1
            END AS overlay_id,
            IF(
                model.overlay IS OverlayAdjust,
                REPLACE_FIELDS(model, REPLACE_FIELDS(model.overlay, model.overlay.d + 1.0 AS d) AS overlay),
                model
            ) AS next_model;
    ";
    let batches = pass::run(sql).await.expect("sub-union shared field and nested replace");
    assert_eq!(
        batches[0]
            .column(0)
            .as_primitive::<arrow::datatypes::Int64Type>()
            .values(),
        &[-1, 7, 9]
    );

    // Nested union narrowing: s -> Ready -> s.payload -> NumPayload
    let nested_sql = "
        CREATE TYPE TextPayload AS STRUCT<kind 'text', s STRING>;
        CREATE TYPE NumPayload AS STRUCT<kind 'num', v INT64>;
        CREATE TYPE Payload AS TextPayload | NumPayload;
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', payload Payload>;
        CREATE TYPE Status AS Idle | Ready;
        FROM UNNEST(ARRAY<Status>[
            NEW Idle {},
            NEW Ready { payload: NEW TextPayload { s: 'hi' } },
            NEW Ready { payload: NEW NumPayload { v: 99 } }
        ]) AS s
        |> SELECT CASE
            WHEN s IS Ready AND s.payload IS NumPayload THEN s.payload.v
            ELSE 0
        END AS v;
    ";
    let batches = pass::run(nested_sql).await.expect("nested union narrowing");
    assert_eq!(
        batches[0]
            .column(0)
            .as_primitive::<arrow::datatypes::Int64Type>()
            .values(),
        &[0, 0, 99]
    );
}

#[tokio::test]
async fn narrowing_pipe_case_and_shadowing() {
    // Per-row pipe CASE with |> EXTEND unification
    let per_row = format!(
        "{STATUS_DDL}
        FROM UNNEST(ARRAY<Status>[NEW Idle {{}}, NEW Ready {{ n: 4 }}, NEW Ready {{ n: 8 }}]) AS state
        |> CASE
            WHEN state IS Ready THEN (|> EXTEND state.n AS cnt)
            ELSE (|> EXTEND 0 AS cnt)
        END
        |> SELECT cnt
        |> ORDER BY cnt;"
    );
    let batches = pass::run(&per_row).await.expect("per-row pipe CASE narrowing");
    assert_eq!(
        batches[0]
            .column(0)
            .as_primitive::<arrow::datatypes::Int64Type>()
            .values(),
        &[0, 4, 8]
    );

    // Scalar pipe CASE narrowing on script variable
    let scalar = format!(
        "{STATUS_DDL}
        DECLARE state Status DEFAULT NEW Ready {{ n: 77 }};
        FROM one_row
        |> CASE
            WHEN state IS Ready THEN (|> SELECT state.n AS cnt)
            ELSE (|> SELECT 0 AS cnt)
        END;"
    );
    let batches = pass::run(&scalar).await.expect("scalar pipe CASE narrowing");
    assert_eq!(
        batches[0]
            .column(0)
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0),
        77
    );

    // Shadowing via |> SET and lambda parameter invalidates outer narrowing
    for bad in [
        format!(
            "{STATUS_DDL}
            FROM UNNEST(ARRAY<Status>[NEW Ready {{ n: 1 }}]) AS state
            |> CASE
                WHEN state IS Ready THEN (|> SET state = CAST(NEW Idle {{}} AS Status) |> SELECT state.n AS cnt)
                ELSE (|> SELECT 0 AS cnt)
            END;"
        ),
        format!(
            "{STATUS_DDL}
            FROM UNNEST(ARRAY<Status>[NEW Ready {{ n: 1 }}]) AS state
            |> CASE
                WHEN state IS Ready THEN (
                    |> CASE
                        WHEN true THEN (|> SET state = CAST(NEW Idle {{}} AS Status))
                        ELSE (|> SET state = CAST(NEW Idle {{}} AS Status))
                    END
                    |> SELECT state.n AS cnt
                )
                ELSE (|> SELECT 0 AS cnt)
            END;"
        ),
        format!(
            "{STATUS_DDL}
            DECLARE s Status DEFAULT NEW Ready {{ n: 1 }};
            DECLARE arr ARRAY<Status> DEFAULT [NEW Idle {{}}];
            FROM one_row
            |> SELECT CASE WHEN s IS Ready THEN ARRAY_TRANSFORM(arr, (s) -> s.n) ELSE ARRAY<INT64>[] END;"
        ),
    ] {
        assert!(!pass::errors(&bad).is_empty(), "expected shadowing error for:\n{bad}");
    }
}

#[tokio::test]
async fn narrowing_and_or_short_circuit_and_join_on() {
    let sql = format!(
        "{STATUS_DDL}
        FROM UNNEST(ARRAY<Status>[
            NEW Idle {{}},
            NEW Ready {{ n: 0 }},
            NEW Ready {{ n: 5 }},
            CAST(NULL AS Status)
        ]) AS state
        |> EXTEND
            (state IS Ready AND state.n > 0) AS positive_ready,
            (state IS NOT Ready OR state.n > 0) AS not_zero_ready
        |> SELECT positive_ready, not_zero_ready;"
    );
    let batches = pass::run(&sql).await.expect("AND/OR narrowing");
    let b = &batches[0];
    let c0: Vec<bool> = (0..4).map(|i| b.column(0).as_boolean().value(i)).collect();
    let c1: Vec<bool> = (0..4).map(|i| b.column(1).as_boolean().value(i)).collect();
    assert_eq!(c0, vec![false, false, true, false]);
    assert_eq!(c1, vec![true, false, true, true]);

    // LEFT JOIN ... ON ev.intent IS SelectIntent AND p.id = ev.intent.id
    let join_sql = "
        CREATE TYPE ClearIntent AS STRUCT<kind 'clear'>;
        CREATE TYPE SelectIntent AS STRUCT<kind 'select', id INT64>;
        CREATE TYPE Intent AS ClearIntent | SelectIntent;
        FROM UNNEST([
            STRUCT(1 AS seq, CAST(NEW ClearIntent {} AS Intent) AS intent),
            STRUCT(2 AS seq, CAST(NEW SelectIntent { id: 20 } AS Intent) AS intent)
        ]) AS ev
        |> WITH points AS (
            FROM UNNEST([
                STRUCT(10 AS id, 'ten' AS label),
                STRUCT(20 AS id, 'twenty' AS label)
            ])
        )
        |> LEFT JOIN points AS p ON ev.intent IS SelectIntent AND p.id = ev.intent.id
        |> SELECT ev.seq AS seq, p.label AS label
        |> ORDER BY seq;
    ";
    let batches = pass::run(join_sql).await.expect("LEFT JOIN ON narrowed union");
    let b = &batches[0];
    assert_eq!(b.num_rows(), 2);
    assert!(b.column(1).is_null(0));
    assert_eq!(b.column(1).as_string_view().value(1), "twenty");
}

#[tokio::test]
async fn udf_param_contextual_typing_previous_narrowing_insert_enum_and_subquery_arrays() {
    // 1. UDF parameter contextual typing: CASE and IF returning variants of a union parameter
    let udf_sql = "
        CREATE TYPE Hidden AS STRUCT<kind 'hidden'>;
        CREATE TYPE Card AS STRUCT<kind 'card', title STRING>;
        CREATE TYPE Overlay AS Hidden | Card;
        CREATE FUNCTION describe(o Overlay) RETURNS STRING AS (
            CASE WHEN o IS Card THEN o.title ELSE 'none' END
        );
        DECLARE flag BOOL DEFAULT TRUE;
        FROM one_row
        |> SELECT
            describe(CASE WHEN flag THEN NEW Card { title: 'Hello' } ELSE NEW Hidden {} END) AS via_case,
            describe(IF(NOT flag, NEW Card { title: 'X' }, NEW Hidden {})) AS via_if;
    ";
    let batches = pass::run(udf_sql)
        .await
        .expect("UDF union parameter contextual typing");
    assert_eq!(batches[0].column(0).as_string_view().value(0), "Hello");
    assert_eq!(batches[0].column(1).as_string_view().value(0), "none");

    // 2. Open-struct / nested union CAST and `avenger.previous.<var>` narrowing
    let prev_sql = "
        CREATE TYPE PhaseReady AS STRUCT<kind 'ready'>;
        CREATE TYPE PhaseOver AS STRUCT<kind 'over', crash_age FLOAT64>;
        CREATE TYPE Phase AS PhaseReady | PhaseOver;
        CREATE TYPE Game AS STRUCT<phase Phase, score INT64>;
        CREATE FUNCTION read_game(g STRUCT<Game.*, ...>) RETURNS STRING AS (g.phase.kind);
        DECLARE game Game DEFAULT NEW Game { phase: NEW PhaseOver { crash_age: 0.5 }, score: 3 };
        DECLARE can_retry BOOL DEFAULT FALSE;
        SET can_retry = avenger.previous.game.phase IS PhaseOver
            AND avenger.previous.game.phase.crash_age >= 0.35;
        FROM one_row |> SELECT read_game(game) AS k, can_retry;
    ";
    let errs = pass::errors(prev_sql);
    assert!(errs.is_empty(), "previous/nested-union errors: {errs:?}");

    // 3. INSERT INTO stream with string-enum column accepts valid literal and rejects invalid
    let insert_ok = "
        CREATE TYPE BurstKind AS 'fruit' | 'bomb';
        CREATE STREAM bursts (kind BurstKind);
        INSERT INTO bursts FROM one_row |> SELECT 'bomb' AS kind;
        FROM one_row |> SELECT 1 AS ok;
    ";
    assert!(pass::errors(insert_ok).is_empty());
    let insert_bad = "
        CREATE TYPE BurstKind AS 'fruit' | 'bomb';
        CREATE STREAM bursts (kind BurstKind);
        INSERT INTO bursts FROM one_row |> SELECT 'bogus' AS kind;
    ";
    assert!(!pass::errors(insert_bad).is_empty());

    // 4. APPLY over an array-indexed union element preserves union extension metadata
    let apply_sql = "
        CREATE TYPE HistoryAdd AS STRUCT<kind 'add', id INT64, d FLOAT64>;
        CREATE TYPE HistoryResize AS STRUCT<kind 'resize', id INT64, old_d FLOAT64, new_d FLOAT64>;
        CREATE TYPE HistoryEntry AS HistoryAdd | HistoryResize;
        DECLARE hist ARRAY<HistoryEntry> DEFAULT [
            NEW HistoryAdd { id: 1, d: 34.0 },
            NEW HistoryResize { id: 1, old_d: 34.0, new_d: 60.0 }
        ];
        FROM one_row
        |> SELECT
            APPLY(
                hist[SAFE_OFFSET(1)],
                entry -> CASE
                    WHEN entry IS HistoryResize THEN entry.new_d
                    WHEN entry IS HistoryAdd THEN entry.d
                    ELSE 0.0
                END
            ) AS d;
    ";
    let batches = pass::run(apply_sql).await.expect("APPLY over union array element");
    assert_eq!(
        batches[0]
            .column(0)
            .as_primitive::<arrow::datatypes::Float64Type>()
            .value(0),
        60.0
    );

    // 5. Inlined SQL UDF body is isolated from caller narrowings of same-named parameter
    //    AND nested field narrowing works on fields of an already-narrowed union variant.
    let nested_and_udf_sql = "
        CREATE TYPE AggOp AS 'sum' | 'avg';
        CREATE TYPE CallOp AS 'neg' | 'add' | AggOp;
        CREATE TYPE PendingCall AS STRUCT<kind 'call', op CallOp>;
        CREATE TYPE ValNum AS STRUCT<kind 'num', v INT64>;
        CREATE TYPE NodeState AS PendingCall | ValNum;
        CREATE TYPE Node AS STRUCT<state NodeState>;
        CREATE FUNCTION eval_agg(op AggOp) RETURNS STRING AS (CONCAT('agg:', op));
        CREATE FUNCTION take_call(s PendingCall) RETURNS STRING AS (
            CASE
                WHEN s.op = 'neg' THEN 'neg'
                WHEN s.op = 'add' THEN 'add'
                ELSE eval_agg(s.op)
            END
        );
        CREATE FUNCTION outer_fn(s NodeState) RETURNS STRING AS (
            CASE
                WHEN s IS PendingCall THEN take_call(s)
                ELSE 'num'
            END
        );
        FROM UNNEST([
            NEW Node { state: NEW PendingCall { op: 'sum' } },
            NEW Node { state: NEW ValNum { v: 1 } }
        ]) AS n
        |> SELECT
            outer_fn(n.state) AS via_udf,
            CASE
                WHEN n.state IS PendingCall THEN CASE
                    WHEN n.state.op = 'neg' THEN 'neg'
                    WHEN n.state.op = 'add' THEN 'add'
                    ELSE eval_agg(n.state.op)
                END
                ELSE 'num'
            END AS via_nested;
    ";
    let batches = pass::run(nested_and_udf_sql)
        .await
        .expect("UDF narrowing isolation and nested narrowed field enum complement");
    assert_eq!(batches[0].column(0).as_string_view().value(0), "agg:sum");
    assert_eq!(batches[0].column(0).as_string_view().value(1), "num");
    assert_eq!(batches[0].column(1).as_string_view().value(0), "agg:sum");
    assert_eq!(batches[0].column(1).as_string_view().value(1), "num");

    // 6. NOT AGGREGATE enum array literals, ARRAY(subquery), GROUP ROWS ARRAY(subquery),
    //    and scalar subqueries returning ARRAY<Enum> preserve item metadata
    let arr_sub_sql = "
        CREATE TYPE FlightKind AS 'one-way' | 'return';
        CREATE FUNCTION take_kinds(ks ARRAY<FlightKind>) RETURNS INT64 AS (ARRAY_LENGTH(ks));
        CREATE AGGREGATE FUNCTION first_choice(opts ARRAY<FlightKind> NOT AGGREGATE) RETURNS FlightKind AS (
            ANY_VALUE(opts[SAFE_OFFSET(0)])
        );
        FROM one_row
        |> AGGREGATE first_choice(ARRAY<FlightKind>['one-way', 'return']) AS chosen
        |> SELECT
            chosen,
            take_kinds(ARRAY(
                FROM UNNEST(ARRAY<FlightKind>['one-way', 'return']) AS k
                |> SELECT k
            )) AS n_nonempty,
            take_kinds(ARRAY(
                FROM UNNEST(ARRAY<FlightKind>['one-way']) AS k
                |> WHERE false
                |> SELECT k
            )) AS n_empty,
            (
                FROM UNNEST(ARRAY<FlightKind>['one-way', 'return']) AS k
                |> AGGREGATE take_kinds(ARRAY(FROM GROUP ROWS |> SELECT k)) AS n
            ) AS n_group_rows,
            (
                FROM one_row
                |> SELECT ARRAY<FlightKind>['one-way', 'return']
            ) AS sub_kinds,
            (
                FROM one_row
                |> SELECT ARRAY<FlightKind>['one-way', 'return']
                |> LIMIT 1
            ) AS sub_kinds_limit,
            (
                FROM one_row
                |> WHERE false
                |> SELECT ARRAY<FlightKind>['one-way']
            ) AS sub_kinds_null;
    ";
    let batches = pass::run(arr_sub_sql)
        .await
        .expect("ARRAY(subquery) and enum array literals preserve enum element metadata");
    assert_eq!(batches[0].column(0).as_string_view().value(0), "one-way");
    assert_eq!(
        batches[0].column(1).as_primitive::<arrow::datatypes::Int64Type>().value(0),
        2
    );
    assert_eq!(
        batches[0].column(2).as_primitive::<arrow::datatypes::Int64Type>().value(0),
        0
    );
    assert_eq!(
        batches[0].column(3).as_primitive::<arrow::datatypes::Int64Type>().value(0),
        2
    );
    assert_eq!(batches[0].column(4).as_list::<i32>().value(0).len(), 2);
    assert_eq!(batches[0].column(5).as_list::<i32>().value(0).len(), 2);
    let null_col = batches[0].column(6);
    assert!(null_col.is_null(0));
    let DataType::List(item) = null_col.data_type() else {
        panic!("expected List for sub_kinds_null");
    };
    assert!(types::is_enum(item));
}

#[tokio::test]
async fn braced_union_constructors() {
    let sql = "
        CREATE TYPE Dir AS 'left' | 'right';
        CREATE TYPE Intent AS
            STRUCT<kind 'submit', text STRING>
            | STRUCT<kind 'scroll', dir Dir>
            | STRUCT<kind 'edit'>;
        CREATE TYPE Val AS INT64 | STRUCT<kind 'point', x FLOAT64, y FLOAT64>;
        CREATE TYPE Box AS STRUCT<v INT64> | STRUCT<v STRING>;
        CREATE TYPE Result<T> AS STRUCT<kind 'ok', value T> | STRUCT<kind 'err', msg STRING>;
        CREATE TYPE Wrapper AS STRUCT<intent Intent>;

        DECLARE i Intent DEFAULT { kind: 'edit' };
        DECLARE tag 'edit' DEFAULT 'edit';
        CREATE FUNCTION describe(x Intent) RETURNS STRING AS (
            CASE x.kind
                WHEN 'submit' THEN CONCAT('submit:', x.text)
                WHEN 'scroll' THEN CONCAT('scroll:', x.dir)
                WHEN 'edit' THEN 'edit'
            END
        );

        SET i = { kind: 'scroll', dir: 'left' };

        FROM one_row
        |> SELECT
            describe(NEW Intent { kind: 'submit', text: 'hi' }) AS d_new,
            describe(i) AS d_set,
            describe({ kind: 'submit', text: 'arg' }) AS d_arg,
            describe(NEW Intent { kind: tag }) AS d_var_tag,
            describe(CAST({ kind: 'edit' } AS Intent)) AS d_cast_braced,
            ARRAY_LENGTH(ARRAY<Intent>[{ kind: 'edit' }, { kind: 'scroll', dir: 'right' }]) AS arr_len,
            describe(REPLACE_FIELDS(NEW Wrapper { intent: { kind: 'edit' } }, { kind: 'submit', text: 'rep' } AS intent).intent) AS d_rep,
            CASE WHEN NEW Val { kind: 'point', x: 3.0, y: 4.0 } IS INT64 THEN 0.0 ELSE CAST(NEW Val { kind: 'point', x: 3.0, y: 4.0 } AS STRUCT<kind 'point', x FLOAT64, y FLOAT64>).x END AS mixed_x,
            CASE WHEN NEW Box { v: 42 } IS STRUCT<v INT64> THEN 1 ELSE 0 END AS untagged_int,
            CASE WHEN NEW Box { v: 'ok' } IS STRUCT<v STRING> THEN 1 ELSE 0 END AS untagged_str,
            CASE (NEW Result<INT64> { kind: 'ok', value: 7 }).kind WHEN 'ok' THEN CAST(NEW Result<INT64> { kind: 'ok', value: 7 } AS STRUCT<kind 'ok', value INT64>).value ELSE 0 END AS gen_ok;
    ";
    let batches = pass::run(sql)
        .await
        .expect("braced union constructors succeed");
    assert_eq!(batches[0].column(0).as_string_view().value(0), "submit:hi");
    assert_eq!(batches[0].column(1).as_string_view().value(0), "scroll:left");
    assert_eq!(batches[0].column(2).as_string_view().value(0), "submit:arg");
    assert_eq!(batches[0].column(3).as_string_view().value(0), "edit");
    assert_eq!(batches[0].column(4).as_string_view().value(0), "edit");
    assert_eq!(
        batches[0]
            .column(5)
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0),
        2
    );
    assert_eq!(batches[0].column(6).as_string_view().value(0), "submit:rep");
    assert_eq!(
        batches[0]
            .column(7)
            .as_primitive::<arrow::datatypes::Float64Type>()
            .value(0),
        3.0
    );
    assert_eq!(
        batches[0]
            .column(8)
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0),
        1
    );
    assert_eq!(
        batches[0]
            .column(9)
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0),
        1
    );
    assert_eq!(
        batches[0]
            .column(10)
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0),
        7
    );

    let header = "
        CREATE TYPE Dir AS 'left' | 'right';
        CREATE TYPE Intent AS
            STRUCT<kind 'submit', text STRING>
            | STRUCT<kind 'edit'>;
        CREATE TYPE Num AS STRUCT<v INT64> | STRUCT<v FLOAT64>;
    ";
    for (expr, expected_err) in [
        ("NEW Intent { text: 'hi' }", "Missing discriminant field kind"),
        ("NEW Intent {}", "Missing discriminant field kind"),
        ("NEW Intent { kind: 'submit' }", "Missing field text"),
        ("NEW Intent { kind: 'submit', text: 'a', extra: 1 }", "Unknown field extra"),
        ("NEW Intent { kind: 'submit', text: 123 }", "Field text expects STRING"),
        ("NEW Intent { kind: 'bogus' }", "No variant"),
        ("NEW Dir { kind: 'left' }", "NEW requires a struct alias or a union with a struct variant"),
        ("NEW Num { v: NULL }", "Ambiguous braced constructor"),
    ] {
        let errs = pass::errors(&format!("{header} FROM one_row |> SELECT {expr};"));
        assert!(
            errs.iter().any(|(msg, _)| msg.contains(expected_err)),
            "for `{expr}`, expected `{expected_err}`, got {errs:?}"
        );
    }
    let errs = pass::errors(&format!("{header} DECLARE d Dir DEFAULT {{ kind: 'left' }}; FROM one_row |> SELECT d;"));
    assert!(
        errs.iter()
            .any(|(msg, _)| msg.contains("Braces require a struct or a union with a struct variant")),
        "expected non-struct union braces error, got {errs:?}"
    );

    // CAST / SAFE_CAST over CASE / IF targeting enums, literals, and overlapping unions.
    let cast_case_sql = "
        CREATE TYPE Dir AS 'left' | 'right';
        CREATE TYPE U1 AS INT64 | STRING;
        CREATE TYPE U2 AS INT64 | BOOL;
        DECLARE raw_s STRING DEFAULT 'left';
        DECLARE u1 U1 DEFAULT 5;
        FROM one_row |> SELECT
            SAFE_CAST(CASE WHEN true THEN 'bad' ELSE 'left' END AS Dir) AS sc_null,
            CAST(IF(true, raw_s, 'left') AS Dir) AS c_if,
            SAFE_CAST(CASE WHEN true THEN u1 ELSE CAST('hi' AS U1) END AS U2) AS sc_overlap;
    ";
    let batches = pass::run(cast_case_sql)
        .await
        .expect("CAST/SAFE_CAST over CASE/IF targeting enums/unions");
    assert!(batches[0].column(0).is_null(0));
    assert_eq!(batches[0].column(1).as_string_view().value(0), "left");
    assert!(!batches[0].column(2).is_null(0));

    // Non-literal discriminant resolves nested braced payload when variants share field names.
    let shared_discrim_sql = "
        CREATE TYPE Msg AS
            STRUCT<kind 'a', payload STRUCT<x INT64>>
            | STRUCT<kind 'b', payload STRUCT<y STRING>>;
        DECLARE k 'a' DEFAULT 'a';
        FROM one_row |> SELECT (CASE (NEW Msg { kind: k, payload: { x: 9 } }).kind
            WHEN 'a' THEN CAST(NEW Msg { kind: k, payload: { x: 9 } } AS STRUCT<kind 'a', payload STRUCT<x INT64>>).payload.x
            ELSE 0
        END) AS px;
    ";
    let batches = pass::run(shared_discrim_sql)
        .await
        .expect("typed discriminant narrows shared-field union braced payload");
    assert_eq!(
        batches[0]
            .column(0)
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0),
        9
    );

    // Generic union alias containing a bare Ty::Var variant accepts NEW inside a generic function.
    let maybe_sql = "
        CREATE TYPE Maybe<T> AS T | 'none';
        CREATE FUNCTION make_maybe(x ANY TYPE) RETURNS Maybe<STRUCT<v INT64>> AS (
            NEW Maybe<STRUCT<v INT64>> { v: CAST(x AS INT64) }
        );
        FROM one_row |> SELECT CASE WHEN make_maybe(4) IS STRUCT<v INT64> THEN CAST(make_maybe(4) AS STRUCT<v INT64>).v ELSE 0 END AS v;
    ";
    let batches = pass::run(maybe_sql)
        .await
        .expect("NEW on Maybe<T> with Ty::Var variant");
    assert_eq!(
        batches[0]
            .column(0)
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0),
        4
    );
}

#[tokio::test]
async fn pipe_where_narrowing_rename_and_boundaries() {
    let header = "
        CREATE TYPE Status AS
            STRUCT<kind 'idle'>
            | STRUCT<kind 'ready', n INT64>
            | STRUCT<kind 'failed', msg STRING>;
        CREATE TABLE t (id INT64, item Status) AS (
            FROM UNNEST([
                STRUCT(1 AS id, NEW Status { kind: 'idle' } AS item),
                STRUCT(2 AS id, NEW Status { kind: 'ready', n: 10 } AS item),
                STRUCT(3 AS id, NEW Status { kind: 'failed', msg: 'boom' } AS item),
                STRUCT(4 AS id, NEW Status { kind: 'ready', n: 25 } AS item)
            ]) AS s
            |> SELECT s.id, s.item
        );
    ";
    let sql = format!(
        "{header}
        CREATE STREAM src (item Status);
        CREATE STREAM ready_s AS (FROM src |> WHERE item.kind = 'ready');
        DECLARE stream_total INT64 DEFAULT 0;
        SET stream_total = STREAM_REDUCE(ready_s, 0, (s, e) -> s + e.item.n);
        FROM one_row
        |> WITH ready_cte AS (FROM t |> WHERE item.kind = 'ready')
        |> SELECT
            (FROM t |> WHERE item.kind = 'ready' |> AGGREGATE SUM(item.n)) AS direct_sum,
            (FROM t |> WHERE item.kind = 'ready' |> EXTEND 1 AS k |> AGGREGATE SUM(item.n + k)) AS ext_sum,
            (FROM t AS a |> WHERE a.item.kind = 'ready' |> AGGREGATE SUM(item.n)) AS var_to_col,
            (FROM t |> WHERE item.kind = 'ready' |> AS b |> AGGREGATE SUM(b.item.n)) AS col_to_var,
            (FROM t |> WHERE item.kind = 'ready' |> RENAME item AS renamed |> AGGREGATE SUM(renamed.n)) AS renamed_sum,
            (FROM (FROM t |> WHERE item.kind = 'ready') AS sub |> AGGREGATE SUM(sub.item.n)) AS sub_sum,
            (FROM ready_cte |> AGGREGATE SUM(item.n)) AS cte_sum,
            stream_total;
        "
    );
    let batches = pass::run(&sql)
        .await
        .expect("pipe WHERE narrowing and boundaries succeed");
    let get_i64 = |col: usize| {
        batches[0]
            .column(col)
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0)
    };
    assert_eq!(get_i64(0), 35);
    assert_eq!(get_i64(1), 37);
    assert_eq!(get_i64(2), 35);
    assert_eq!(get_i64(3), 35);
    assert_eq!(get_i64(4), 35);
    assert_eq!(get_i64(5), 35);
    assert_eq!(get_i64(6), 35);
    assert_eq!(get_i64(7), 0);

    // Shadowing / outer-join / physical-identity / rename / boundary invalidation regressions.
    for bad in [
        "FROM t |> WHERE item.kind = 'ready' |> SET item = NEW Status { kind: 'idle' } |> SELECT item.n",
        "FROM t |> WHERE item.kind = 'ready' |> RIGHT JOIN (FROM one_row |> SELECT 2 AS rid) AS r ON id = rid |> SELECT item.n",
        "FROM t |> WHERE item.kind = 'ready' |> FULL JOIN (FROM one_row |> SELECT 2 AS rid) AS r ON id = rid |> SELECT item.n",
        // SET / DROP before WHERE breaks physical identity between column and range var.
        "FROM t |> SET item = NEW Status { kind: 'ready', n: 42 } |> WHERE item.kind = 'ready' |> SELECT t.item.n",
        "FROM t |> SET item = NEW Status { kind: 'idle' } |> WHERE t.item.kind = 'ready' |> SELECT item.n",
        "DECLARE item Status DEFAULT NEW Status { kind: 'ready', n: 1 }; FROM t |> DROP item |> WHERE item.kind = 'ready' |> SELECT t.item.n",
        // Uncorrelated CTE must not inherit outer pipe narrowing onto a same-named script variable.
        "DECLARE item Status DEFAULT NEW Status { kind: 'idle' }; FROM t |> WHERE item.kind = 'ready' |> WITH c AS (FROM one_row |> SELECT item.n) |> SELECT (FROM c |> AGGREGATE SUM(n)) AS s",
        // RENAME must not migrate narrowing onto range var `t.b` and must drop stale `a` on swap.
        "FROM t |> WHERE item.kind = 'ready' |> RENAME item AS b |> SELECT t.b.n",
        "FROM t |> EXTEND NEW Status { kind: 'idle' } AS other |> WHERE item.kind = 'ready' |> RENAME item AS other, other AS item |> SELECT item.n",
        // JOIN RHS alias shadowing outer narrowed column in ON clause.
        "FROM t |> WHERE item.kind = 'ready' |> JOIN (FROM one_row |> SELECT 2 AS id) AS item ON item.n = 2 |> SELECT id",
        // Stream MATCH_RECOGNIZE replacing `item` invalidates narrowing.
        "FROM src |> WHERE item.kind = 'ready' |> MATCH_RECOGNIZE (MEASURES NEW Status { kind: 'idle' } AS item PATTERN (a) DEFINE a AS true) |> SELECT item.n",
    ] {
        let errs = pass::errors(&format!("{header} {bad};"));
        assert!(!errs.is_empty(), "expected shadowing error for `{bad}`");
    }

    // Subquery materialization with ORDER BY keeps hidden sort keys intact; RENAME keeps `t.item` valid.
    let extra_ok = format!(
        "{header}
        FROM one_row |> SELECT
            (FROM (FROM t |> WHERE item.kind = 'ready' |> ORDER BY item.n) AS sub |> AGGREGATE SUM(sub.item.n)) AS ordered_sub,
            (FROM (FROM t |> WHERE item.kind = 'ready' |> ORDER BY id |> DROP id) AS sub |> AGGREGATE SUM(sub.item.n)) AS dropped_order,
            (FROM t |> WHERE item.kind = 'ready' |> RENAME item AS b |> AGGREGATE SUM(t.item.n)) AS var_kept,
            (FROM t |> EXTEND NEW Status {{ kind: 'idle' }} AS other |> WHERE item.kind = 'ready' |> RENAME item AS other, other AS item |> AGGREGATE SUM(other.n)) AS swap_ok;"
    );
    let batches = pass::run(&extra_ok)
        .await
        .expect("materialized ORDER BY and RENAME swap regressions pass");
    for col in 0..4 {
        assert_eq!(
            batches[0]
                .column(col)
                .as_primitive::<arrow::datatypes::Int64Type>()
                .value(0),
            35,
            "column {col}"
        );
    }
}

#[tokio::test]
async fn grouped_discriminant_narrowing_and_complement() {
    let header = "
        CREATE TYPE Input AS
            STRUCT<kind 'down' | 'up' | 'click', button 'left' | 'right', x FLOAT64>
            | STRUCT<kind 'key_press', key STRING>
            | STRUCT<kind 'reload'>;
        CREATE TABLE inputs (id INT64, item Input) AS (
            FROM UNNEST([
                STRUCT(1 AS id, NEW Input { kind: 'down', button: 'left', x: 1.0 } AS item),
                STRUCT(2 AS id, NEW Input { kind: 'click', button: 'right', x: 5.0 } AS item),
                STRUCT(3 AS id, NEW Input { kind: 'up', button: 'left', x: 9.0 } AS item),
                STRUCT(4 AS id, NEW Input { kind: 'key_press', key: 'Enter' } AS item),
                STRUCT(5 AS id, NEW Input { kind: 'reload' } AS item)
            ]) AS s
            |> SELECT s.id, s.item
        );
    ";
    let sql = format!(
        "{header}
        FROM inputs
        |> ORDER BY id
        |> SELECT
            id,
            CASE item.kind
                WHEN 'click' THEN FORMAT('click:%.0f:%s', item.x, item.button)
                WHEN 'down' THEN FORMAT('down:%.0f', item.x)
                WHEN 'up' THEN FORMAT('up:%.0f', item.x)
                ELSE CASE item.kind
                    WHEN 'key_press' THEN CONCAT('key:', item.key)
                    ELSE item.kind
                END
            END AS label;
        "
    );
    let batches = pass::run(&sql)
        .await
        .expect("grouped discriminant narrowing succeeds");
    let labels: Vec<&str> = (0..5)
        .map(|i| batches[0].column(1).as_string_view().value(i))
        .collect();
    assert_eq!(labels, ["down:1", "click:5:right", "up:9", "key:Enter", "reload"]);

    // `|> WHERE item.kind IN ('down', 'click')` narrows both `item` and `item.kind`.
    let in_sql = format!(
        "{header}
        FROM inputs
        |> WHERE item.kind IN ('down', 'click')
        |> ORDER BY id
        |> SELECT item.x, item.kind;
        "
    );
    let batches = pass::run(&in_sql)
        .await
        .expect("IN narrowing on grouped discriminant succeeds");
    assert_eq!(batches[0].num_rows(), 2);
    assert_eq!(batches[0].column(1).as_string_view().value(0), "down");
    assert_eq!(batches[0].column(1).as_string_view().value(1), "click");

    // Narrowed discriminant rejects disjoint literal comparisons statically.
    for bad in [
        "FROM inputs |> WHERE item.kind = 'click' |> SELECT item.kind = 'down';",
        "FROM inputs |> WHERE item.kind IN ('down', 'click') |> SELECT item.kind = 'up';",
        "FROM inputs |> SELECT CASE item.kind
            WHEN 'click' THEN 'c'
            WHEN 'down' THEN 'd'
            WHEN 'up' THEN 'u'
            ELSE CASE WHEN item.kind = 'click' THEN 'x' ELSE 'y' END
        END;",
        "FROM inputs |> WHERE item.kind != 'click' |> WHERE item IS STRUCT<kind 'key_press', key STRING> |> SELECT item.kind IN ('down');",
    ] {
        let errs = pass::errors(&format!("{header} {bad}"));
        assert!(
            errs.iter().any(|(m, _)| m.contains("no overlapping values")),
            "expected zero-overlap error for `{bad}`, got {errs:?}"
        );
    }
}

#[tokio::test]
async fn match_recognize_narrowing_and_case_unreachable_warnings() {
    let header = "
        CREATE TYPE Input AS
            STRUCT<kind 'down' | 'up' | 'click', button 'left' | 'right', x FLOAT64>
            | STRUCT<kind 'key_press', key STRING>
            | STRUCT<kind 'reload'>;
        CREATE TABLE inputs (seq INT64, item Input) AS (
            FROM UNNEST([
                STRUCT(1 AS seq, NEW Input { kind: 'down', button: 'left', x: 10.0 } AS item),
                STRUCT(2 AS seq, NEW Input { kind: 'click', button: 'left', x: 25.0 } AS item),
                STRUCT(3 AS seq, NEW Input { kind: 'key_press', key: 'Escape' } AS item)
            ]) AS s
            |> SELECT s.seq, s.item
        );
    ";
    // Batch MATCH_RECOGNIZE: MEASURES inherit DEFINE narrowings for `<var>.<col>`.
    let batch_sql = format!(
        "{header}
        FROM inputs
        |> MATCH_RECOGNIZE(
            ORDER BY seq
            MEASURES
                FIRST(press.item.x) AS start_x,
                FIRST(press.item.button) AS start_btn,
                LAST(move.item.x) AS end_x,
                COUNTIF(abort.item.key = 'Escape') > 0 AS canceled
            PATTERN (press move* abort)
            DEFINE
                press AS item.kind = 'down' AND item.button = 'left',
                move AS item.kind = 'click',
                abort AS item.kind = 'key_press' AND item.key = 'Escape'
        );
        "
    );
    let batches = pass::run(&batch_sql)
        .await
        .expect("MATCH_RECOGNIZE DEFINE -> MEASURES narrowing succeeds");
    assert_eq!(batches[0].num_rows(), 1);
    assert_eq!(
        batches[0]
            .column(0)
            .as_primitive::<arrow::datatypes::Float64Type>()
            .value(0),
        10.0
    );
    assert_eq!(batches[0].column(1).as_string_view().value(0), "left");
    assert_eq!(
        batches[0]
            .column(2)
            .as_primitive::<arrow::datatypes::Float64Type>()
            .value(0),
        25.0
    );
    assert!(batches[0].column(3).as_boolean().value(0));

    // Accessing a non-shared field on a 2-variant narrowed pattern variable emits the union error
    // rather than falling back to "Unrecognized name: a".
    let bad_mr = format!(
        "{header}
        FROM inputs
        |> MATCH_RECOGNIZE(
            ORDER BY seq
            MEASURES FIRST(a.item.x) AS bad_x
            PATTERN (a)
            DEFINE a AS item.kind IN ('down', 'key_press')
        );"
    );
    let bad_mr_errs = pass::errors(&bad_mr);
    assert!(
        bad_mr_errs
            .iter()
            .any(|(m, _)| m.contains("x") && !m.contains("Unrecognized name")),
        "expected union field error on a.item.x, got {bad_mr_errs:?}"
    );

    // Live (ALL ROWS PER MATCH) stream MATCH_RECOGNIZE: row-local CLASSIFIER() inside aggregate
    // narrows `item`; outer CLASSIFIER() does NOT leak into match-wide aggregates.
    let live_sql = format!(
        "{header}
        CREATE STREAM raw_s (item Input);
        CREATE STREAM live_s AS (
            FROM raw_s
            |> MATCH_RECOGNIZE(
                MEASURES
                    SUM(CASE CLASSIFIER()
                        WHEN 'press' THEN item.x
                        WHEN 'abort' THEN 0.0
                    END) AS pos
                ALL ROWS PER MATCH
                PATTERN (press | abort)
                DEFINE
                    press AS item.kind = 'down' AND item.button = 'left',
                    abort AS item.kind = 'key_press' AND item.key = 'Escape'
            )
        );
        DECLARE last_pos FLOAT64;
        SET last_pos = STREAM_REDUCE(live_s, 0.0, (_, e) -> e.pos);
        FROM one_row |> SELECT last_pos;
        "
    );
    let live_analysis = pass::analysis(&live_sql);
    assert!(
        live_analysis.diagnostics.is_empty(),
        "live CLASSIFIER() narrowing failed: {:?}",
        live_analysis.diagnostics
    );

    let leak_sql = format!(
        "{header}
        CREATE STREAM raw_s (item Input);
        CREATE STREAM leak_s AS (
            FROM raw_s
            |> MATCH_RECOGNIZE(
                MEASURES
                    CASE CLASSIFIER()
                        WHEN 'press' THEN FIRST(item.x)
                        ELSE 0.0
                    END AS pos
                ALL ROWS PER MATCH
                PATTERN (press | abort)
                DEFINE
                    press AS item.kind = 'down' AND item.button = 'left',
                    abort AS item.kind = 'key_press' AND item.key = 'Escape'
            )
        );"
    );
    assert!(
        !pass::errors(&leak_sql).is_empty(),
        "outer CLASSIFIER() narrowing must not leak into FIRST(item.x)"
    );

    // CLASSIFIER() matching is case-sensitive: 'press' must not exclude `Press` from ELSE.
    let case_sql = format!(
        "{header}
        CREATE STREAM raw_s2 (item Input);
        CREATE STREAM case_s AS (
            FROM raw_s2
            |> MATCH_RECOGNIZE(
                MEASURES
                    SUM(CASE CLASSIFIER()
                        WHEN 'press' THEN 0.0
                        ELSE item.x
                    END) AS pos
                ALL ROWS PER MATCH
                PATTERN (Press | Abort)
                DEFINE
                    Press AS item.kind = 'down',
                    Abort AS item.kind = 'key_press'
            )
        );"
    );
    assert!(
        !pass::errors(&case_sql).is_empty(),
        "case-mismatched 'press' must not narrow ELSE to exclude Press"
    );

    // Closed-union CASE: unreachable WHEN emits a warning; partial CASE emits none.
    let warn_sql = format!(
        "{header}
        FROM inputs
        |> SELECT CASE item.kind
            WHEN 'click' THEN 1
            WHEN 'click' THEN 2
            ELSE 0
        END AS dup;
        "
    );
    let warn_analysis = pass::analysis(&warn_sql);
    assert!(warn_analysis.diagnostics.is_empty(), "{:?}", warn_analysis.diagnostics);
    assert!(
        warn_analysis
            .warnings
            .iter()
            .any(|w| w.message.contains("Unreachable WHEN")),
        "expected unreachable WHEN warning, got {:?}",
        warn_analysis.warnings
    );

    let partial_sql = format!(
        "{header}
        FROM inputs
        |> SELECT CASE item.kind
            WHEN 'click' THEN 1
            WHEN 'down' THEN 2
        END AS partial;
        "
    );
    let partial_analysis = pass::analysis(&partial_sql);
    assert!(
        partial_analysis.diagnostics.is_empty(),
        "{:?}",
        partial_analysis.diagnostics
    );
    assert!(
        partial_analysis.warnings.is_empty(),
        "partial CASE should not warn: {:?}",
        partial_analysis.warnings
    );

    // No false unreachable warning when an earlier path is exhausted and a later WHEN checks a
    // different column (or NULL).
    let disjoint_when = "
        DECLARE a 'x' | 'y' DEFAULT 'x';
        DECLARE b 'p' | 'q' DEFAULT 'p';
        FROM one_row |> SELECT CASE
            WHEN a = 'x' THEN 1
            WHEN a = 'y' THEN 2
            WHEN a IS NULL AND b = 'p' THEN 3
            ELSE 0
        END AS v;
    ";
    let dw_analysis = pass::analysis(disjoint_when);
    assert!(dw_analysis.diagnostics.is_empty(), "{:?}", dw_analysis.diagnostics);
    assert!(dw_analysis.warnings.is_empty(), "false warning: {:?}", dw_analysis.warnings);

    // First-branch invalid literal emits zero-overlap error without misleading "earlier clauses" warning.
    let first_bogus = pass::analysis(&format!(
        "{header} FROM inputs |> SELECT CASE item.kind WHEN 'bogus' THEN 1 END;"
    ));
    assert!(!first_bogus.diagnostics.is_empty());
    assert!(first_bogus.warnings.is_empty(), "{:?}", first_bogus.warnings);
}

#[tokio::test]
async fn scalar_match_destructuring_guards_exhaustiveness_and_null() {
    let header = "
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Failed AS STRUCT<kind 'failed', code INT64, msg STRING>;
        CREATE TYPE Status AS Idle | Ready | Failed;
        CREATE TABLE rows_t (id INT64, s Status) AS (
            FROM UNNEST([
                STRUCT(1 AS id, NEW Status { kind: 'idle' } AS s),
                STRUCT(2 AS id, NEW Status { kind: 'ready', n: 5 } AS s),
                STRUCT(3 AS id, NEW Status { kind: 'ready', n: 12 } AS s),
                STRUCT(4 AS id, NEW Status { kind: 'failed', code: 404, msg: 'nope' } AS s),
                STRUCT(5 AS id, CAST(NULL AS Status) AS s)
            ]) AS r
            |> SELECT r.id, r.s
        );
    ";
    let sql = format!(
        "{header}
        FROM rows_t
        |> ORDER BY id
        |> SELECT
            id,
            MATCH s
                WHEN Ready {{ n }} AS r WHERE n >= 10 THEN FORMAT('big:%d:%s', r.n, r.kind)
                WHEN Ready {{ n }} THEN FORMAT('small:%d', n)
                WHEN {{ kind: 'failed', code, ... }} THEN FORMAT('err:%d', code)
                WHEN Idle THEN 'idle'
                WHEN NULL THEN 'was_null'
            END AS label,
            MATCH s
                WHEN Ready AS r THEN r.n
                WHEN Failed THEN -1
                WHEN Status AS rest THEN IF(rest.kind = 'idle', 0, -2)
            END AS num;
        "
    );
    let batches = pass::run(&sql).await.expect("scalar MATCH runs");
    let labels: Vec<Option<String>> = (0..batches[0].num_rows())
        .map(|i| {
            let col = batches[0].column(1);
            if col.is_null(i) {
                None
            } else {
                Some(pass::values::cell(col, i))
            }
        })
        .collect();
    assert_eq!(
        labels,
        vec![
            Some("idle".into()),
            Some("small:5".into()),
            Some("big:12:ready".into()),
            Some("err:404".into()),
            Some("was_null".into()),
        ]
    );
    let nums: Vec<Option<i64>> = (0..batches[0].num_rows())
        .map(|i| {
            let col = batches[0]
                .column(2)
                .as_primitive::<arrow::datatypes::Int64Type>();
            (!col.is_null(i)).then(|| col.value(i))
        })
        .collect();
    // Row 5 (NULL) propagates SQL NULL when no WHEN NULL / WHEN _ / ELSE arm exists.
    assert_eq!(nums, vec![Some(0), Some(5), Some(12), Some(-1), None]);

    // Closed-by-default rejects omitted payload field without `...`.
    let closed_err = pass::errors(&format!(
        "{header} FROM rows_t |> SELECT MATCH s WHEN Failed {{ code }} THEN code ELSE 0 END;"
    ));
    assert!(
        closed_err.iter().any(|(m, _)| m.contains("msg") && m.contains("...")),
        "expected closed-struct error naming msg and ..., got: {closed_err:?}"
    );

    // Exhaustiveness error lists missing variants (and guarded arms do not subtract coverage).
    let non_exh = pass::errors(&format!(
        "{header} FROM rows_t |> SELECT MATCH s WHEN Ready {{ n }} WHERE n > 0 THEN n WHEN Idle THEN 0 END;"
    ));
    assert!(
        non_exh.iter().any(|(m, _)| m.contains("Non-exhaustive MATCH")),
        "expected non-exhaustive error, got: {non_exh:?}"
    );

    // Unreachable arm warns.
    let warn_analysis = pass::analysis(&format!(
        "{header} FROM rows_t |> SELECT MATCH s WHEN Idle THEN 1 WHEN Idle THEN 2 ELSE 0 END;"
    ));
    assert!(
        warn_analysis
            .warnings
            .iter()
            .any(|w| w.message.contains("Unreachable WHEN")),
        "expected unreachable warning, got: {:?}",
        warn_analysis.warnings
    );

    // Or-patterns work nested and top-level.
    let or_sql = format!(
        "{header} FROM rows_t |> WHERE s IS NOT NULL |> ORDER BY id |> SELECT MATCH s
            WHEN Ready {{ n AS val }} | Failed {{ code AS val, ... }} THEN val
            WHEN Idle THEN 0
        END AS v;"
    );
    let or_batches = pass::run(&or_sql).await.expect("or-pattern MATCH runs");
    let vs: Vec<i64> = (0..or_batches[0].num_rows())
        .map(|i| {
            or_batches[0]
                .column(0)
                .as_primitive::<arrow::datatypes::Int64Type>()
                .value(i)
        })
        .collect();
    assert_eq!(vs, vec![0, 5, 12, 404]);

    // Unknown bare name fails as an unknown type (not a silent catch-all binding).
    let unknown_err = pass::errors(&format!(
        "{header} FROM rows_t |> SELECT MATCH s WHEN NotAType THEN 1 ELSE 0 END;"
    ));
    assert!(
        !unknown_err.is_empty(),
        "expected error for unknown bare type pattern NotAType"
    );

    // Mixing field rename (`AS`), shorthand bind, and nested bare type (`:`) in one struct pattern.
    let mixed_sql = "
        CREATE TYPE InnerReady AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE InnerIdle AS STRUCT<kind 'idle'>;
        CREATE TYPE Payload AS InnerReady | InnerIdle;
        CREATE TYPE OuterBox AS STRUCT<draft STRING, other INT64, foo Payload>;
        FROM UNNEST([
            NEW OuterBox { draft: 'hi', other: 7, foo: NEW Payload { kind: 'ready', n: 9 } },
            NEW OuterBox { draft: 'lo', other: 2, foo: NEW Payload { kind: 'idle' } }
        ]) AS b
        |> SELECT MATCH b
            WHEN { draft AS d, other, foo: InnerReady AS r } THEN FORMAT('%s:%d:%d', d, other, r.n)
            WHEN { draft AS d, other, foo: InnerIdle } THEN FORMAT('%s:%d:idle', d, other)
            ELSE ''
        END AS out;
    ";
    let mixed_batches = pass::run(mixed_sql).await.expect("mixed struct pattern runs");
    assert_eq!(pass::values::cell(mixed_batches[0].column(0), 0), "hi:7:9");
    assert_eq!(pass::values::cell(mixed_batches[0].column(0), 1), "lo:2:idle");
}

#[tokio::test]
async fn tuple_match_in_stream_reduce_with_mixed_unions() {
    let sql = "
        CREATE TYPE Playing AS STRUCT<score INT64, lives INT64>;
        CREATE TYPE Paused AS STRUCT<saved INT64>;
        CREATE TYPE GameState AS 'idle' | Playing | Paused;
        CREATE TYPE GameEvent AS
            STRUCT<kind 'start'>
            | STRUCT<kind 'score', delta INT64>
            | STRUCT<kind 'pause' | 'resume'>;

        CREATE TABLE events_in (seq INT64, ev GameEvent) AS (
            FROM UNNEST([
                STRUCT(1 AS seq, NEW GameEvent { kind: 'start' } AS ev),
                STRUCT(2 AS seq, NEW GameEvent { kind: 'score', delta: 10 } AS ev),
                STRUCT(3 AS seq, NEW GameEvent { kind: 'pause' } AS ev),
                STRUCT(4 AS seq, NEW GameEvent { kind: 'resume' } AS ev),
                STRUCT(5 AS seq, NEW GameEvent { kind: 'score', delta: 5 } AS ev)
            ]) AS r
            |> SELECT r.seq, r.ev
        );

        DECLARE final_state GameState DEFAULT CAST('idle' AS GameState);
        SET final_state = ARRAY_REDUCE(
            (FROM events_in |> ORDER BY seq |> AGGREGATE ARRAY_AGG(ev)),
            CAST('idle' AS GameState),
            (s, e) -> MATCH (s, e)
                WHEN ('idle', { kind: 'start' }) THEN NEW Playing { score: 0, lives: 3 }
                WHEN (Playing { score, ... } AS p, { kind: 'score', delta })
                    THEN REPLACE_FIELDS(p, score + delta AS score)
                WHEN (Playing { score, ... }, { kind: 'pause' })
                    THEN NEW Paused { saved: score }
                WHEN (Paused { saved }, { kind: 'resume' })
                    THEN NEW Playing { score: saved, lives: 3 }
                WHEN _ THEN s
            END
        );

        FROM one_row
        |> SELECT
            MATCH final_state
                WHEN Playing { score, lives } THEN FORMAT('playing:%d:%d', score, lives)
                WHEN Paused { saved } THEN FORMAT('paused:%d', saved)
                WHEN 'idle' THEN 'idle'
            END AS summary;
    ";
    let batches = pass::run(sql).await.expect("tuple MATCH in ARRAY_REDUCE");
    assert_eq!(pass::values::cell(batches[0].column(0), 0), "playing:15:3");
}

#[tokio::test]
async fn batch_and_streaming_pipe_match() {
    let header = "
        CREATE TYPE Click AS STRUCT<kind 'click', x INT64>;
        CREATE TYPE Key AS STRUCT<kind 'key', code STRING>;
        CREATE TYPE Ping AS STRUCT<kind 'ping'>;
        CREATE TYPE Input AS Click | Key | Ping;
        CREATE TABLE inputs (id INT64, item Input) AS (
            FROM UNNEST([
                STRUCT(1 AS id, NEW Input { kind: 'click', x: 0 } AS item),
                STRUCT(2 AS id, NEW Input { kind: 'click', x: 3 } AS item),
                STRUCT(3 AS id, NEW Input { kind: 'ping' } AS item),
                STRUCT(4 AS id, NEW Input { kind: 'key', code: 'k' } AS item)
            ]) AS r
            |> SELECT r.id, r.item
        );
    ";
    // Batch |> MATCH without ELSE drops unmatched rows (`ping` and `x=0` filtered by guard)
    // and keeps destructured bindings lexical so `SELECT *` stays clean.
    let batch_sql = format!(
        "{header}
        FROM inputs
        |> MATCH item
            WHEN Click {{ x }} WHERE x > 0 THEN (|> SELECT id, FORMAT('c:%d', x) AS label)
            WHEN Key {{ code }} THEN (|> SELECT id, CONCAT('k:', code) AS label)
        END
        |> ORDER BY id;
        "
    );
    let batches = pass::run(&batch_sql).await.expect("batch pipe MATCH");
    assert_eq!(batches[0].num_rows(), 2);
    assert_eq!(pass::values::cell(batches[0].column(1), 0), "c:3");
    assert_eq!(pass::values::cell(batches[0].column(1), 1), "k:k");

    // Batch |> MATCH lexical bindings do not pollute `SELECT *`.
    let clean_star_sql = format!(
        "{header}
        FROM inputs
        |> MATCH item
            WHEN Click {{ x }} THEN (|> SELECT * |> EXTEND x AS kept)
            ELSE (|> SELECT * |> EXTEND -1 AS kept)
        END;
        "
    );
    let star_batches = pass::run(&clean_star_sql).await.expect("SELECT * unaffected");
    assert_eq!(star_batches[0].num_columns(), 3);

    // Streaming |> MATCH compiles and passes streams::check_ops inside CREATE STREAM.
    let stream_sql = format!(
        "{header}
        CREATE STREAM raw (item Input);
        CREATE STREAM actions AS (
            FROM raw
            |> MATCH item
                WHEN Click {{ x }} WHERE x > 0 THEN (|> SELECT seq, FORMAT('c:%d', x) AS label)
                WHEN Key {{ code }} THEN (|> SELECT seq, CONCAT('k:', code) AS label)
            END
        );
        FROM one_row |> SELECT 1 AS ok;
        "
    );
    let errs = pass::errors(&stream_sql);
    assert!(errs.is_empty(), "streaming |> MATCH errors: {errs:?}");
}

#[tokio::test]
async fn match_as_binding_and_narrowing_on_partial_struct_patterns() {
    let header = "
        CREATE TYPE ClickEv AS STRUCT<type 'click', mark_id STRING, px INT64>;
        CREATE TYPE KeyEv AS STRUCT<type 'key', code STRING>;
        CREATE TYPE ReloadEv AS STRUCT<type 'reload'>;
        CREATE TYPE Ev AS ClickEv | KeyEv | ReloadEv;
        CREATE TABLE evs (id INT64, ev Ev) AS (
            FROM UNNEST([
                STRUCT(1 AS id, NEW Ev { type: 'click', mark_id: 'prev', px: 10 } AS ev),
                STRUCT(2 AS id, NEW Ev { type: 'click', mark_id: 'play', px: 20 } AS ev),
                STRUCT(3 AS id, NEW Ev { type: 'click', mark_id: 'other', px: 30 } AS ev),
                STRUCT(4 AS id, NEW Ev { type: 'key', code: 'Enter' } AS ev),
                STRUCT(5 AS id, NEW Ev { type: 'reload' } AS ev)
            ]) AS r
            |> SELECT r.id, r.ev
        );
    ";

    // 1. Batch |> MATCH with partial struct pattern + AS binding (no unreachable warning).
    let batch_as_sql = format!(
        "{header}
        FROM evs
        |> MATCH ev
            WHEN {{ type: 'click', mark_id: 'prev' | 'play', ... }} AS c THEN (
                |> SELECT id, FORMAT('%s:%d', c.mark_id, c.px) AS out
            )
            WHEN {{ type: 'key', code }} THEN (
                |> SELECT id, CONCAT('key:', code) AS out
            )
        END
        |> ORDER BY id;
        "
    );
    let analysis = pass::analysis(&batch_as_sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "unexpected batch AS errors: {:?}",
        analysis.diagnostics
    );
    assert!(
        !analysis
            .warnings
            .iter()
            .any(|w| w.message.contains("Unreachable WHEN")),
        "unexpected unreachable warning: {:?}",
        analysis.warnings
    );
    let batches = pass::run(&batch_as_sql).await.expect("batch |> MATCH AS runs");
    assert_eq!(batches[0].num_rows(), 3);
    assert_eq!(pass::values::cell(batches[0].column(1), 0), "prev:10");
    assert_eq!(pass::values::cell(batches[0].column(1), 1), "play:20");
    assert_eq!(pass::values::cell(batches[0].column(1), 2), "key:Enter");

    // 1b. Streaming |> MATCH with partial struct pattern + AS binding.
    let stream_as_sql = format!(
        "{header}
        CREATE STREAM raw (ev Ev);
        CREATE STREAM out_s AS (
            FROM raw
            |> MATCH ev
                WHEN {{ type: 'click', mark_id: 'prev' | 'play', ... }} AS c THEN (
                    |> SELECT seq, FORMAT('%s:%d', c.mark_id, c.px) AS out
                )
            END
        );
        FROM one_row |> SELECT 1 AS ok;
        "
    );
    let s_analysis = pass::analysis(&stream_as_sql);
    assert!(
        s_analysis.diagnostics.is_empty(),
        "unexpected streaming AS errors: {:?}",
        s_analysis.diagnostics
    );
    assert!(
        !s_analysis
            .warnings
            .iter()
            .any(|w| w.message.contains("Unreachable WHEN")),
        "unexpected streaming unreachable warning: {:?}",
        s_analysis.warnings
    );

    // 2. |> MATCH partial struct pattern without AS binding narrows the scrutinee (`ev.px`).
    let narrowed_sql = format!(
        "{header}
        FROM evs
        |> MATCH ev
            WHEN {{ type: 'click', mark_id: 'prev' | 'play', ... }} THEN (
                |> SELECT id, ev.px AS px
            )
        END
        |> ORDER BY id;
        "
    );
    let n_analysis = pass::analysis(&narrowed_sql);
    assert!(
        n_analysis.diagnostics.is_empty(),
        "unexpected narrowing errors: {:?}",
        n_analysis.diagnostics
    );
    assert!(
        !n_analysis
            .warnings
            .iter()
            .any(|w| w.message.contains("Unreachable WHEN")),
        "unexpected narrowing unreachable warning: {:?}",
        n_analysis.warnings
    );
    let n_batches = pass::run(&narrowed_sql)
        .await
        .expect("narrowed |> MATCH runs");
    assert_eq!(n_batches[0].num_rows(), 2);
    assert_eq!(pass::values::cell(n_batches[0].column(1), 0), "10");
    assert_eq!(pass::values::cell(n_batches[0].column(1), 1), "20");

    // 3. Scalar MATCH: partial arm does NOT satisfy exhaustiveness on its own, emits no
    // unreachable warning before the full arm, and a dead partial arm after the full arm DOES warn.
    let non_exh_sql = format!(
        "{header}
        FROM evs
        |> SELECT MATCH ev
            WHEN {{ type: 'click', mark_id: 'prev' | 'play', ... }} AS c THEN c.px
            WHEN {{ type: 'key', ... }} THEN 0
            WHEN {{ type: 'reload' }} THEN -1
        END AS v;
        "
    );
    let non_exh_errs = pass::errors(&non_exh_sql);
    assert!(
        non_exh_errs
            .iter()
            .any(|(m, _)| m.contains("Non-exhaustive MATCH")),
        "expected non-exhaustive error for partial click arm, got: {non_exh_errs:?}"
    );

    let warn_sql = format!(
        "{header}
        FROM evs
        |> ORDER BY id
        |> SELECT MATCH ev
            WHEN {{ type: 'click', mark_id: 'prev' | 'play', ... }} AS c THEN c.px
            WHEN {{ type: 'click', ... }} THEN 99
            WHEN {{ type: 'click', mark_id: 'late', ... }} THEN 100
            WHEN {{ type: 'key', ... }} THEN 0
            WHEN {{ type: 'reload' }} THEN -1
        END AS v;
        "
    );
    let w_analysis = pass::analysis(&warn_sql);
    assert!(
        w_analysis.diagnostics.is_empty(),
        "unexpected scalar MATCH errors: {:?}",
        w_analysis.diagnostics
    );
    let unreach_warnings: Vec<_> = w_analysis
        .warnings
        .iter()
        .filter(|w| w.message.contains("Unreachable WHEN"))
        .collect();
    assert_eq!(
        unreach_warnings.len(),
        1,
        "expected exactly one unreachable warning for the dead late arm, got: {:?}",
        w_analysis.warnings
    );
    let w_batches = pass::run(&warn_sql).await.expect("scalar MATCH runs");
    assert_eq!(pass::values::cell(w_batches[0].column(0), 0), "10");
    assert_eq!(pass::values::cell(w_batches[0].column(0), 1), "20");
    assert_eq!(pass::values::cell(w_batches[0].column(0), 2), "99");
    assert_eq!(pass::values::cell(w_batches[0].column(0), 3), "0");
    assert_eq!(pass::values::cell(w_batches[0].column(0), 4), "-1");

    // 4. Parenthesized or-pattern with AS binding (multi-variant subset repack).
    let or_as_sql = format!(
        "{header}
        FROM evs
        |> ORDER BY id
        |> SELECT MATCH ev
            WHEN ({{ type: 'click', ... }} | {{ type: 'key', ... }}) AS m THEN CAST(m.type AS STRING)
            WHEN {{ type: 'reload' }} THEN 'reload'
        END AS kind;
        "
    );
    let or_as_batches = pass::run(&or_as_sql)
        .await
        .expect("parenthesized or-pattern AS runs");
    assert_eq!(pass::values::cell(or_as_batches[0].column(0), 0), "click");
    assert_eq!(pass::values::cell(or_as_batches[0].column(0), 2), "click");
    assert_eq!(pass::values::cell(or_as_batches[0].column(0), 3), "key");
    assert_eq!(pass::values::cell(or_as_batches[0].column(0), 4), "reload");

    // 5. Additional MATCH regressions: non-simple scrutinee keeps enum metadata, open-domain
    // exhaustiveness, unreachable arm after wildcard, tuple NULL no false warning, wildcard arm
    // narrowing, case-insensitive struct pattern field, nested struct exhaustiveness, lazy guard.
    let reg_sql = "
        CREATE TYPE Dir AS 'left' | 'right';
        CREATE TYPE Pt AS STRUCT<x INT64, y INT64>;
        CREATE TYPE Msg AS
            STRUCT<kind 'move', pt Pt>
            | STRUCT<kind 'stop', markId INT64>;
        CREATE TABLE msgs (id INT64, m Msg) AS (
            FROM UNNEST([
                STRUCT(1 AS id, NEW Msg { kind: 'move', pt: NEW Pt { x: 2, y: 3 } } AS m),
                STRUCT(2 AS id, NEW Msg { kind: 'stop', markId: 7 } AS m)
            ]) AS r |> SELECT r.id, r.m
        );
        FROM msgs |> ORDER BY id |> SELECT
            MATCH STRUCT(CAST('left' AS Dir) AS d).d
                WHEN 'left' THEN CAST('left' AS Dir)
                WHEN 'right' THEN CAST('right' AS Dir)
            END AS preserved_dir,
            MATCH m
                WHEN { kind: 'move', pt: { x, y } } THEN x + y
                WHEN { kind: 'stop', markid } THEN markid
            END AS nested_and_ci,
            MATCH m
                WHEN { kind: 'move', ... } THEN 0
                WHEN _ THEN m.markId
            END AS wildcard_narrow,
            MATCH m
                WHEN { kind: 'stop', markId } WHERE 10 / (id - 1) > 0 THEN 1
                ELSE 0
            END AS lazy_guard;
    ";
    let reg_batches = pass::run(reg_sql).await.expect("MATCH regressions run");
    assert!(avenger_sql::types::is_enum(reg_batches[0].schema().field(0)));
    assert_eq!(pass::values::cell(reg_batches[0].column(1), 0), "5");
    assert_eq!(pass::values::cell(reg_batches[0].column(1), 1), "7");
    assert_eq!(pass::values::cell(reg_batches[0].column(2), 1), "7");
    assert_eq!(pass::values::cell(reg_batches[0].column(3), 0), "0");
    assert_eq!(pass::values::cell(reg_batches[0].column(3), 1), "1");

    let open_err = pass::errors("FROM one_row |> SELECT MATCH 1 WHEN 1 THEN 'a' END;");
    assert!(open_err.iter().any(|(m, _)| m.contains("Non-exhaustive MATCH")), "{open_err:?}");

    let after_wild = pass::analysis(
        "CREATE TYPE Dir AS 'left' | 'right';
         DECLARE d Dir DEFAULT 'left';
         FROM one_row |> SELECT MATCH d WHEN _ THEN 1 WHEN 'left' THEN 2 END;",
    );
    assert!(
        after_wild.warnings.iter().any(|w| w.message.contains("Unreachable WHEN")),
        "expected unreachable warning after wildcard: {:?}",
        after_wild.warnings
    );

    let tuple_null = pass::analysis(
        "CREATE TYPE Dir AS 'left' | 'right';
         DECLARE d Dir DEFAULT 'left';
         FROM one_row |> SELECT MATCH (d, CAST(NULL AS INT64))
             WHEN ('left', NULL) THEN 1
             ELSE 0
         END;",
    );
    assert!(
        tuple_null.warnings.is_empty(),
        "tuple NULL should not emit unreachable warning: {:?}",
        tuple_null.warnings
    );
}
#[test]
fn enum_params_accept_typed_enums_and_reject_plain_string() {
    // mark_boxplot outliers_shape uses SymbolShape.
    let ok_box = "IMPORT MODULE avenger.distribution.*;
        FROM UNNEST([STRUCT('a' AS k, 1.0 AS v)])
        |> AGGREGATE mark_boxplot(k, v, outliers_shape => 'cross') AS chart";
    let errs = pass::errors(ok_box);
    assert!(errs.is_empty(), "{errs:?}");

    let bad_box = "IMPORT MODULE avenger.distribution.*;
        FROM UNNEST([STRUCT('a' AS k, 1.0 AS v)])
        |> AGGREGATE mark_boxplot(k, v, outliers_shape => 'hexagon') AS chart";
    let errs = pass::errors(bad_box);
    assert!(
        !errs.is_empty(),
        "expected compile-time error for invalid outliers_shape"
    );

    // Typed enum variable flows into chart enum option; plain STRING is rejected.
    let ok_var = "DECLARE side 'top' | 'bottom' DEFAULT 'top';
        FROM UNNEST([STRUCT(1.0 AS x, 2.0 AS y)])
        |> AGGREGATE mark_symbol(x => x(x, axis => axis(orient => side)), y => y) AS chart";
    let errs = pass::errors(ok_var);
    assert!(errs.is_empty(), "{errs:?}");

    let bad_var = "DECLARE side STRING DEFAULT 'top';
        FROM UNNEST([STRUCT(1.0 AS x, 2.0 AS y)])
        |> AGGREGATE mark_symbol(x => x(x, axis => axis(orient => side)), y => y) AS chart";
    let errs = pass::errors(bad_var);
    assert!(
        !errs.is_empty(),
        "expected plain STRING variable to be rejected for axis orient"
    );

    let bad_subset = "DECLARE side 'top' | 'center' DEFAULT 'top';
        FROM UNNEST([STRUCT(1.0 AS x, 2.0 AS y)])
        |> AGGREGATE mark_symbol(x => x(x, axis => axis(orient => side)), y => y) AS chart";
    let errs = pass::errors(bad_subset);
    assert!(
        !errs.is_empty(),
        "expected incompatible enum union to be rejected for axis orient"
    );

    // Typed NULL and untyped NULL on enum chart options, named/reordered ARRAY_FIND, and SymbolShape import.
    for ok_extra in [
        "IMPORT MODULE avenger.distribution.*;
         DECLARE s SymbolShape DEFAULT 'cross';
         FROM UNNEST([STRUCT('a' AS k, 1.0 AS v)])
         |> AGGREGATE mark_boxplot(k, v, outliers_shape => s) AS chart",
        "FROM UNNEST([STRUCT(1.0 AS x, 2.0 AS y)])
         |> AGGREGATE mark_symbol(x => x(x, axis => axis(orient => CAST(NULL AS 'bottom' | 'left' | 'right' | 'top'))), y => y) AS chart",
        "FROM one_row |> SELECT ARRAY_FIND(find_mode => +2, array => [2, 1, 2], value => 2) AS i",
        "FROM one_row |> SELECT ARRAY_FIND(find_mode => 'LAST', value => 1.5, array => [1, 2]) AS i",
    ] {
        let errs = pass::errors(ok_extra);
        assert!(errs.is_empty(), "{ok_extra}: {errs:?}");
    }
}
