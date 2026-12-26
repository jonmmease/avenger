use avenger_sql_syntax::{
    ast::{self, AstNode},
    format::format,
    parse, Role, SyntaxKind as K,
};

#[test]
fn union_and_literal_types_parse_and_format_stably() {
    for sql in [
        "CREATE TYPE Align AS 'left' | 'center' | 'right';",
        "CREATE TYPE Place AS \"first\" | \"second\" | \"third\";",
        "CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;",
        "CREATE TYPE Pair<A, B> AS A | B;",
        "CREATE TYPE Wrapped AS Box<Circle | Rect>;",
        "DECLARE s Circle | Rect;",
        "DECLARE xs ARRAY<Circle | Rect>;",
        "DECLARE anon STRUCT<INT64 | STRING, 'a', 'b'>;",
        "CREATE FUNCTION f(out Circle | Rect) RETURNS Circle | Rect AS (out);",
        "CREATE TABLE FUNCTION tf(src ANY TABLE, c COLUMN<Circle | Rect> OF src) RETURNS TABLE<x Circle | Rect> AS (FROM src |> SELECT c AS x);",
        "CREATE FUNCTION bounded<T: Circle | Rect>(x T) RETURNS T AS (x);",
        "FROM t |> SELECT CAST(x AS 'a' | 'b'), SAFE_CAST(x AS Circle | Rect);",
        "FROM t |> WHERE x IS 'left' OR x IS 'left' | 'right' OR x IS NOT Circle | Rect;",
        "FROM t |> SELECT ARRAY<'a' | 'b'>['a', 'b'];",
    ] {
        let parsed = parse(sql);
        assert!(
            parsed.diagnostics().is_empty(),
            "{sql}: {:?}",
            parsed.diagnostics()
        );
        assert_eq!(parsed.syntax().text().to_string(), sql);
        let formatted = format(sql, Role::Script);
        assert!(
            parse(&formatted).diagnostics().is_empty(),
            "{formatted}: {:?}",
            parse(&formatted).diagnostics()
        );
        assert_eq!(format(&formatted, Role::Script), formatted);
    }
}

#[test]
fn union_pipe_precedence_and_generic_bounds() {
    let parsed = parse("FROM t |> WHERE x IS NOT Circle | Rect;");
    assert!(parsed.ok(), "{:?}", parsed.diagnostics());
    let test = parsed
        .syntax()
        .descendants()
        .find_map(ast::TypeTestExpr::cast)
        .expect("TypeTestExpr");
    assert!(test.not_kw().is_some());
    let Some(ast::Type::UnionType(u)) = test.ty() else {
        panic!("expected UnionType, got {:?}", test.ty());
    };
    assert_eq!(u.types().count(), 2);

    let bound = parse("CREATE FUNCTION f<T: Circle | Rect>(x T) AS (x);");
    assert!(bound.ok(), "{:?}", bound.diagnostics());
    let param = bound
        .syntax()
        .descendants()
        .find_map(ast::GenericParam::cast)
        .expect("GenericParam");
    assert_eq!(param.types().count(), 2);
    assert!(
        !param.syntax().descendants().any(|n| n.kind() == K::UNION_TYPE),
        "generic bound alternatives should remain flat GenericParam children"
    );
}

#[test]
fn literal_type_decodes_string_value_and_validates_escapes() {
    let parsed = parse("CREATE TYPE Greet AS 'hi\\nthere';");
    assert!(parsed.ok(), "{:?}", parsed.diagnostics());
    let lit = parsed
        .syntax()
        .descendants()
        .find_map(ast::LiteralType::cast)
        .expect("LiteralType");
    assert_eq!(lit.string_value().as_deref(), Some("hi\nthere"));

    let bad = parse("CREATE TYPE Bad AS '\\xZZ';");
    assert!(!bad.ok(), "invalid escape in literal type should fail");
}

#[test]
fn null_in_type_produces_helpful_diagnostic() {
    for sql in [
        "DECLARE x Circle | NULL;",
        "DECLARE x NULL | Circle;",
        "DECLARE x NULL;",
    ] {
        let parsed = parse(sql);
        assert!(!parsed.ok(), "{sql} should produce an error");
        assert!(
            parsed
                .diagnostics()
                .iter()
                .any(|d| d.message.contains("already nullable")),
            "{sql}: {:?}",
            parsed.diagnostics()
        );
    }
}
