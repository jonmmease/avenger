//! PR 1 tests: union & singleton literal type resolution, alias expansion, and
//! `bake_plan` + `PlanCodec` (`datafusion-proto`) metadata round-tripping.
use crate::pass;

use std::collections::HashMap;
use std::sync::Arc;

use arrow::datatypes::{DataType, Field};
use avenger_chart_datafusion::codec::{Hosts, PlanCodec};
use avenger_sql::{
    bake::{bake_plan, baked_session, host},
    types,
};
use datafusion::{
    common::ScalarValue,
    logical_expr::{expr::Cast, EmptyRelation, Expr, LogicalPlan, LogicalPlanBuilder},
};

#[test]
fn alias_union_and_literal_validation_rules() {
    // Valid union aliases, parameterized aliases, COLUMN<Union> TVFs, and unbounded generics.
    let valid = "
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Status AS Idle | Ready;
        CREATE TYPE Align AS 'left' | 'center' | 'right';
        CREATE TYPE Pair<A, B> AS A | B;
        CREATE TYPE GameBase<P = STRING> AS STRUCT<phase P, score INT64>;
        CREATE TYPE MyGame AS STRUCT<GameBase<'ready' | 'playing' | 'over'>.*, lives INT64>;
        CREATE TABLE FUNCTION echo_status(src ANY TABLE, s COLUMN<Status> OF src) AS (
            FROM src |> SELECT s
        );
        CREATE FUNCTION id<T>(x T) RETURNS T AS (x);
        DECLARE p Pair<INT64, STRING>;
        DECLARE g MyGame;
        DECLARE s Status;
        FROM one_row |> SELECT id(s) AS out;
    ";
    let errors = pass::errors(valid);
    assert!(errors.is_empty(), "{errors:?}");

    // Duplicate alternatives, STRING + literal overlap, union spread, and bounded generic union arg.
    for (sql, expected) in [
        (
            "CREATE TYPE Dup AS INT64 | INT64; FROM one_row |> SELECT 1;",
            "Duplicate alternative",
        ),
        (
            "CREATE TYPE Pair<A, B> AS A | B; DECLARE x Pair<INT64, INT64>; FROM one_row |> SELECT 1;",
            "Duplicate alternative",
        ),
        (
            "CREATE TYPE Bad AS 'a' | STRING; FROM one_row |> SELECT 1;",
            "cannot combine STRING with string literal",
        ),
        (
            "CREATE TYPE Idle AS STRUCT<kind 'idle'>;
             CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
             CREATE TYPE Status AS Idle | Ready;
             CREATE TYPE Bad AS STRUCT<Status.*, extra INT64>;
             FROM one_row |> SELECT 1;",
            "Cannot expand fields of a union type",
        ),
        (
            "CREATE TYPE Idle AS STRUCT<kind 'idle'>;
             CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
             CREATE TYPE Status AS Idle | Ready;
             CREATE FUNCTION only_one<T: Idle | Ready>(x T) RETURNS T AS (x);
             DECLARE s Status;
             FROM one_row |> SELECT only_one(s) AS out;",
            "expected a single concrete type",
        ),
    ] {
        let errors = pass::errors(sql);
        assert!(
            errors.iter().any(|(msg, _)| msg.contains(expected)),
            "{sql}\nexpected `{expected}`, got {errors:?}"
        );
    }

    // `tagged_struct` preserves nested extension metadata on fields of `STRUCT(...)`.
    let nested = "
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Status AS Idle | Ready;
        DECLARE xs ARRAY<Status>;
        DECLARE s Idle;
        FROM one |> SELECT STRUCT(xs AS xs, s AS s) AS wrapped;
    ";
    let analyzed = pass::analysis(nested);
    assert!(
        analyzed.diagnostics.is_empty(),
        "{:?}",
        analyzed.diagnostics
    );
    let avenger_sql::analysis::StatementPlan::Query(plan) =
        &analyzed.statements.last().expect("query statement").plan
    else {
        panic!("expected Query plan");
    };
    let DataType::Struct(wrapped) = plan.schema().field(0).data_type() else {
        panic!("expected Struct, got {:?}", plan.schema().field(0));
    };
    let DataType::List(item) = wrapped[0].data_type() else {
        panic!("expected List, got {:?}", wrapped[0]);
    };
    assert!(
        types::is_union(item),
        "expected union element, got {item:?}"
    );
    let DataType::Struct(idle_fields) = wrapped[1].data_type() else {
        panic!("expected Struct, got {:?}", wrapped[1]);
    };
    assert_eq!(
        types::literal_value(&idle_fields[0]).as_deref(),
        Some("idle")
    );
}

#[test]
fn bake_plan_and_proto_codec_preserve_extension_metadata_on_constants() {
    let ctx = baked_session().expect("baked session");
    let state = ctx.state();

    let lit_field = types::literal_field("lit", "circle");
    let enum_field = types::enum_field("align", &["center".into(), "left".into(), "right".into()]);
    let idle_field = Field::new(
        "_0",
        DataType::Struct(vec![types::literal_field("kind", "idle")].into()),
        true,
    );
    let ready_field = Field::new(
        "_1",
        DataType::Struct(
            vec![
                types::literal_field("kind", "ready"),
                Field::new("n", DataType::Int64, true),
            ]
            .into(),
        ),
        true,
    );
    let union_field = types::union_field("state", &[idle_field, ready_field]);
    let arr_field = Field::new(
        "states",
        DataType::List(Arc::new(union_field.clone().with_name("item"))),
        true,
    );
    let struct_field = Field::new(
        "wrapper",
        DataType::Struct(vec![union_field.clone().with_name("u")].into()),
        true,
    );

    let cast_literal = |scalar: ScalarValue, field: &Field, alias: &str| {
        Expr::Cast(Cast::new_from_field(
            Box::new(Expr::Literal(scalar, None)),
            Arc::new(field.clone().with_name("")),
        ))
        .alias(alias)
    };

    let plan = LogicalPlanBuilder::from(LogicalPlan::EmptyRelation(EmptyRelation {
        produce_one_row: true,
        schema: Arc::new(datafusion::common::DFSchema::empty()),
    }))
    .project(vec![
        cast_literal(
            ScalarValue::Utf8View(Some("circle".into())),
            &lit_field,
            "lit",
        ),
        cast_literal(
            ScalarValue::Utf8View(Some("left".into())),
            &enum_field,
            "align",
        ),
        cast_literal(ScalarValue::Null, &union_field, "state"),
        cast_literal(ScalarValue::Null, &arr_field, "states"),
        cast_literal(ScalarValue::Null, &struct_field, "wrapper"),
    ])
    .unwrap()
    .build()
    .unwrap();

    // Bake with SimplifyExpressions (which folds Cast(Literal) -> Literal(_, Some(meta))),
    // then round-trip through datafusion-proto PlanCodec.
    let baked = bake_plan(plan, &HashMap::new(), &state).expect("bake_plan");
    let codec = PlanCodec::new(Hosts::default().with(host()), vec![]);
    let bytes = codec.encode(&baked).expect("encode");
    let decoded = codec
        .decode(&bytes, ctx.task_ctx().as_ref())
        .expect("decode");

    let schema = decoded.schema();
    assert_eq!(
        types::literal_value(schema.field(0)).as_deref(),
        Some("circle")
    );
    assert_eq!(
        types::enum_values(schema.field(1)),
        Some(vec!["center".into(), "left".into(), "right".into()])
    );
    assert!(types::is_union(schema.field(2)));
    assert_eq!(
        types::field_name(schema.field(2)),
        "STRUCT<kind 'idle'> | STRUCT<kind 'ready', n INT64>"
    );
    let DataType::List(item) = schema.field(3).data_type() else {
        panic!("expected List");
    };
    assert!(types::is_union(item));
    let DataType::Struct(wrapper_fields) = schema.field(4).data_type() else {
        panic!("expected Struct");
    };
    assert!(types::is_union(&wrapper_fields[0]));
}
