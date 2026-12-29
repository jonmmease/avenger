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
