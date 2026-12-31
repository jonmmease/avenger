use crate::pass;

#[tokio::test]
async fn struct_defaults_basic_empty_and_contextual_sites() {
    let sql = "
        CREATE TYPE Opts AS STRUCT<
            size FLOAT64 DEFAULT 10.0 OPTIONS (description = 'Symbol size.'),
            shape STRING DEFAULT 'circle',
            filled BOOL DEFAULT TRUE
        >;
        CREATE TYPE ReqOpts AS STRUCT<
            id INT64,
            label STRING DEFAULT 'none'
        >;
        CREATE TYPE Wrapper AS STRUCT<
            name STRING,
            opts Opts DEFAULT {}
        >;

        CREATE FUNCTION fmt_opts(o Opts DEFAULT {}) RETURNS STRING AS (
            FORMAT('%.0f:%s:%t', o.size, o.shape, o.filled)
        );

        DECLARE d_opts Opts DEFAULT { size: 20.0 };
        SET d_opts = { shape: 'square' };

        FROM one_row |> SELECT
            fmt_opts() AS fn_def,
            fmt_opts({ size: 30.0 }) AS fn_arg,
            FORMAT('%.0f:%s', d_opts.size, d_opts.shape) AS var_val,
            (NEW Opts {}).shape AS new_empty,
            (NEW Opts { size: 5.0 }).filled AS new_partial,
            (NEW ReqOpts { id: 7 }).label AS req_partial,
            (NEW Wrapper { name: 'a' }).opts.size AS nested_def,
            (NEW Wrapper { name: 'b', opts: { shape: 'cross' } }).opts.shape AS nested_override,
            (STRUCT<x INT64 DEFAULT 3, y INT64 DEFAULT 4> {}).y AS inline_empty,
            CAST({ size: 42.0 } AS Opts).size AS cast_val,
            ARRAY_LENGTH(ARRAY<Opts>[{}, { size: 1.0 }]) AS arr_len,
            MATCH TRUE WHEN TRUE THEN (CAST({ size: 9.0 } AS Opts)).size ELSE 0.0 END AS match_val,
            (WITH(o AS CAST({ shape: 'diamond' } AS Opts), o.shape)) AS with_val;
    ";
    let b = &pass::run(sql).await.expect("struct defaults basic")[0];
    assert_eq!(pass::values::cell(b.column(0), 0), "10:circle:true");
    assert_eq!(pass::values::cell(b.column(1), 0), "30:circle:true");
    assert_eq!(pass::values::cell(b.column(2), 0), "10:square");
    assert_eq!(pass::values::cell(b.column(3), 0), "circle");
    assert_eq!(pass::values::cell(b.column(4), 0), "true");
    assert_eq!(pass::values::cell(b.column(5), 0), "none");
    assert_eq!(pass::values::cell(b.column(6), 0), "10");
    assert_eq!(pass::values::cell(b.column(7), 0), "cross");
    assert_eq!(pass::values::cell(b.column(8), 0), "4");
    assert_eq!(pass::values::cell(b.column(9), 0), "42");
    assert_eq!(pass::values::cell(b.column(10), 0), "2");
    assert_eq!(pass::values::cell(b.column(11), 0), "9");
    assert_eq!(pass::values::cell(b.column(12), 0), "diamond");

    // Missing required field errors.
    assert!(
        pass::errors(
            "CREATE TYPE ReqOpts AS STRUCT<id INT64, label STRING DEFAULT 'none'>;
             FROM one_row |> SELECT NEW ReqOpts {};"
        )
        .iter()
        .any(|(m, _)| m.contains("Missing field id")),
        "expected missing required field error"
    );

    // Untyped STRUCT {} stays rejected.
    assert!(
        !pass::errors("FROM one_row |> SELECT STRUCT {};").is_empty(),
        "expected untyped STRUCT {{}} error"
    );

    // Strict alias without defaults stays strict.
    assert!(
        pass::errors(
            "CREATE TYPE Vec2 AS STRUCT<x INT64, y INT64>;
             FROM one_row |> SELECT NEW Vec2 { x: 1 };"
        )
        .iter()
        .any(|(m, _)| m.contains("Missing field y")),
        "expected Vec2 missing field y"
    );
}

#[tokio::test]
async fn struct_defaults_with_unions_generics_spread_and_match() {
    let sql = "
        CREATE TYPE SubA AS STRUCT<kind 'a', x INT64, tag STRING DEFAULT 'def_a'>;
        CREATE TYPE SubB AS STRUCT<kind 'b', y FLOAT64 DEFAULT 1.5>;
        CREATE TYPE SubUnion AS SubA | SubB;
        CREATE TYPE SuperUnion AS SubUnion | STRUCT<kind 'c', ok BOOL DEFAULT FALSE>;

        -- Multi-candidate untagged union with defaulted fields resolved by cost.
        CREATE TYPE Multi AS
            STRUCT<v INT64, note STRING DEFAULT 'int'>
            | STRUCT<v FLOAT64, note STRING DEFAULT 'flt'>;

        -- Generic union where substituting T changes canonical sort order.
        CREATE TYPE Pair<T> AS STRUCT<tag 'p', val T, extra STRING DEFAULT 'ok'> | INT64;

        -- Spread inheritance & single-field projection.
        CREATE TYPE Base AS STRUCT<a INT64 DEFAULT 1, b STRING DEFAULT 'hi'>;
        CREATE TYPE Derived AS STRUCT<Base.*, c BOOL DEFAULT TRUE>;
        CREATE TYPE Wrap AS STRUCT<child Base>;

        -- Function returning defaulted struct inside MATCH arms.
        CREATE FUNCTION pick(flag BOOL) RETURNS Base AS (
            MATCH flag
                WHEN TRUE THEN { a: 9 }
                WHEN FALSE THEN {}
            END
        );

        FROM one_row |> SELECT
            CAST(NEW SuperUnion { kind: 'a', x: 5 } AS SubA).tag AS u_a,
            CAST(NEW SuperUnion { kind: 'b' } AS SubB).y AS u_b,
            MATCH NEW SuperUnion { kind: 'c' }
                WHEN { kind: 'c', ok } THEN ok
                ELSE TRUE
            END AS u_c,
            (CAST({ v: 3 } AS Multi)).note AS multi_int,
            (CAST({ v: 3.5 } AS Multi)).note AS multi_flt,
            MATCH CAST({ tag: 'p', val: 'hi' } AS Pair<STRING>)
                WHEN { tag: 'p', extra, ... } THEN extra
                ELSE ''
            END AS gen_u,
            (NEW Derived {}).a AS sp_a,
            (NEW Derived {}).c AS sp_c,
            (NEW Wrap { child: {} }).child.b AS proj_b,
            pick(TRUE).a AS m_true,
            pick(FALSE).a AS m_false;
    ";
    let b = &pass::run(sql)
        .await
        .expect("union, generic, spread, and match defaults")[0];
    assert_eq!(pass::values::cell(b.column(0), 0), "def_a");
    assert_eq!(pass::values::cell(b.column(1), 0), "1.5");
    assert_eq!(pass::values::cell(b.column(2), 0), "false");
    assert_eq!(pass::values::cell(b.column(3), 0), "int");
    assert_eq!(pass::values::cell(b.column(4), 0), "flt");
    assert_eq!(pass::values::cell(b.column(5), 0), "ok");
    assert_eq!(pass::values::cell(b.column(6), 0), "1");
    assert_eq!(pass::values::cell(b.column(7), 0), "true");
    assert_eq!(pass::values::cell(b.column(8), 0), "hi");
    assert_eq!(pass::values::cell(b.column(9), 0), "9");
    assert_eq!(pass::values::cell(b.column(10), 0), "1");

    // Union constructors still require explicit discriminant literals.
    let missing_disc = pass::errors(
        "CREATE TYPE SubA AS STRUCT<kind 'a', x INT64, tag STRING DEFAULT 'def'>;
         CREATE TYPE SubB AS STRUCT<kind 'b'>;
         CREATE TYPE U AS SubA | SubB;
         FROM one_row |> SELECT NEW U { x: 1 };",
    );
    assert!(
        missing_disc
            .iter()
            .any(|(m, _)| m.contains("Missing discriminant field")),
        "expected missing discriminant error, got: {missing_disc:?}"
    );

    // Ambiguous union variants differing only in defaulted fields error.
    let ambig = pass::errors(
        "CREATE TYPE Amb AS
            STRUCT<a INT64, b INT64 DEFAULT 0>
            | STRUCT<a INT64, c STRING DEFAULT ''>;
         FROM one_row |> SELECT NEW Amb { a: 1 };",
    );
    assert!(
        ambig.iter().any(|(m, _)| m.contains("Ambiguous")),
        "expected ambiguous constructor error, got: {ambig:?}"
    );

    // MATCH destructuring stays closed even on defaulted structs.
    let match_closed = pass::errors(
        "CREATE TYPE Base AS STRUCT<a INT64 DEFAULT 1, b STRING DEFAULT 'hi'>;
         FROM one_row |> SELECT MATCH NEW Base {} WHEN { a } THEN a ELSE 0 END;",
    );
    assert!(
        match_closed
            .iter()
            .any(|(m, _)| m.contains("b") && m.contains("...")),
        "expected closed MATCH pattern error, got: {match_closed:?}"
    );
}

#[test]
fn struct_defaults_declaration_diagnostics_and_generics() {
    // Non-literal default rejected.
    assert!(
        pass::errors(
            "CREATE TYPE Bad AS STRUCT<a INT64 DEFAULT (1 + 2)>;
             FROM one_row |> SELECT 1;"
        )
        .iter()
        .any(|(m, _)| m.contains("must be a literal")),
        "expected non-literal default error"
    );

    // Type mismatch rejected eagerly.
    assert!(
        pass::errors(
            "CREATE TYPE Bad AS STRUCT<a INT64 DEFAULT 'nope'>;
             FROM one_row |> SELECT 1;"
        )
        .iter()
        .any(|(m, _)| m.contains("expects INT64")),
        "expected type mismatch error"
    );

    // Invalid OPTIONS key rejected.
    assert!(
        !pass::errors(
            "CREATE TYPE Bad AS STRUCT<a INT64 OPTIONS (unknown_key = 1)>;
             FROM one_row |> SELECT 1;"
        )
        .is_empty(),
        "expected unknown OPTIONS key error"
    );

    // Generic Box<T> allows DEFAULT NULL and rejects non-NULL defaults.
    assert!(pass::errors(
        "CREATE TYPE Box<T> AS STRUCT<val T DEFAULT NULL>;
         FROM one_row |> SELECT (NEW Box<INT64> {}).val;"
    )
    .is_empty());

    assert!(
        pass::errors(
            "CREATE TYPE BadBox<T> AS STRUCT<val T DEFAULT 1>;
             FROM one_row |> SELECT 1;"
        )
        .iter()
        .any(|(m, _)| m.contains("only accepts DEFAULT NULL")),
        "expected generic DEFAULT NULL error"
    );
}

#[tokio::test]
async fn struct_defaults_in_component_call_args() {
    let sql = "
        CREATE TYPE Opts AS STRUCT<
            size FLOAT64 DEFAULT 12.0,
            label STRING DEFAULT 'ok'
        >;
        CREATE COMPONENT badge(opts Opts DEFAULT {} NOT AGGREGATE)
        BEGIN
            FROM one_row |> SELECT text_box(FORMAT('%.0f:%s', opts.size, opts.label)) AS chart;
        END;
        FROM one_row |> SELECT badge(opts => { size: 24.0 }) AS chart;
    ";
    let errs = pass::errors(sql);
    assert!(
        errs.is_empty(),
        "component call arg defaults failed: {errs:?}"
    );
    let batches = pass::run(sql)
        .await
        .expect("run component call arg defaults");
    assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 1);
}

#[test]
fn struct_defaults_edge_regressions() {
    // RETURNS validates inline DEFAULT and OPTIONS.
    let bad_ret = pass::errors(
        "CREATE FUNCTION f() RETURNS STRUCT<a INT64 DEFAULT 'nope'> AS (STRUCT(1));
         FROM one_row |> SELECT f();",
    );
    assert!(
        !bad_ret.is_empty(),
        "expected RETURNS invalid default error"
    );
    let bad_ret_opt = pass::errors(
        "CREATE FUNCTION f() RETURNS STRUCT<a INT64 OPTIONS (bad_key = 1)> AS (STRUCT(1));
         FROM one_row |> SELECT f();",
    );
    assert!(
        !bad_ret_opt.is_empty(),
        "expected RETURNS unknown OPTIONS error"
    );

    // Singleton literal alias and Box<'a'> reject DEFAULT NULL.
    let bad_tag = pass::errors(
        "CREATE TYPE Tag AS 'a';
         CREATE TYPE S AS STRUCT<kind Tag DEFAULT NULL>;",
    );
    assert!(
        bad_tag.iter().any(|(m, _)| m.contains("Singleton literal")),
        "expected singleton literal default error, got: {bad_tag:?}"
    );
    let bad_box = pass::errors(
        "CREATE TYPE Box<T> AS STRUCT<val T DEFAULT NULL>;
         FROM one_row |> SELECT NEW Box<'a'> {};",
    );
    assert!(
        bad_box.iter().any(|(m, _)| m.contains("Singleton literal")),
        "expected generic singleton literal default error, got: {bad_box:?}"
    );

    // Negative numeric default works.
    let neg_ok = pass::errors(
        "CREATE TYPE Neg AS STRUCT<n INT64 DEFAULT -1>;
         FROM one_row |> SELECT NEW Neg {};",
    );
    assert!(
        neg_ok.is_empty(),
        "negative numeric default failed: {neg_ok:?}"
    );

    // Open STRUCT<..., ...> rejects OPTIONS.
    let open_opt = avenger_sql_syntax::parse(
        "CREATE FUNCTION f(x STRUCT<a INT64 OPTIONS (bad_key = 1), ...>) AS (x.a);",
    );
    assert!(
        open_opt
            .diagnostics()
            .iter()
            .any(|d| d.message.contains("Open STRUCT")),
        "expected open struct OPTIONS error, got: {:?}",
        open_opt.diagnostics()
    );

    // Invalid CREATE TYPE used in multiple sites reports diagnostic once.
    let dup = pass::errors(
        "CREATE TYPE BadOpt AS STRUCT<a INT64 OPTIONS (unknown_opt = 1)>;
         DECLARE x BadOpt;
         DECLARE y BadOpt;
         FROM one_row |> SELECT x, y;",
    );
    let opt_errs = dup
        .iter()
        .filter(|(m, _)| m.contains("unknown_opt"))
        .count();
    assert_eq!(opt_errs, 1, "expected single OPTIONS error, got: {dup:?}");
}
