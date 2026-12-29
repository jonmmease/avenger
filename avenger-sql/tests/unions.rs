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
