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
fn union_precedence_literal_escapes_and_null_diagnostic() {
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
        !param
            .syntax()
            .descendants()
            .any(|n| n.kind() == K::UNION_TYPE),
        "generic bound alternatives should remain flat GenericParam children"
    );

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

#[test]
fn match_and_pipe_match_parse_and_format_stably() {
    for sql in [
        "FROM t |> SELECT MATCH x WHEN 'a' | 'b' THEN 1 WHEN -1 THEN 2 WHEN NULL THEN 3 WHEN _ THEN 4 END;",
        "FROM t |> SELECT MATCH x WHEN { kind: 'click', x, y AS py, ... } AS ev WHERE x > 0 THEN py WHEN Ready { n } THEN n WHEN MouseDown | MouseUp THEN 0 WHEN Rect AS r THEN r.w WHEN Idle THEN 1 WHEN _ AS other THEN 2 END;",
        "FROM t |> SELECT MATCH (s, e) WHEN ('idle', { kind: 'key', key: 'Enter' | 'Space' }) THEN 'start' WHEN (Playing { score, ... } AS p, _) THEN 'play' ELSE 'other' END;",
        "FROM t |> MATCH item WHEN { kind: 'click', x, ... } WHERE x > 0 THEN (|> SELECT x) WHEN Ready { n } THEN (|> SELECT n) ELSE (|> WHERE FALSE) END;",
        "FROM t |> SELECT match, match(x);",
    ] {
        let parsed = parse(sql);
        assert!(
            parsed.diagnostics().is_empty(),
            "{sql}: {:?}",
            parsed.diagnostics()
        );
        let formatted = format(sql, Role::Script);
        assert!(
            parse(&formatted).diagnostics().is_empty(),
            "{formatted}: {:?}",
            parse(&formatted).diagnostics()
        );
        assert_eq!(format(&formatted, Role::Script), formatted);
    }

    let bad_rest = parse("FROM t |> SELECT MATCH x WHEN { ..., a } THEN 1 END;");
    assert!(
        bad_rest
            .diagnostics()
            .iter()
            .any(|d| d.message.contains("`...`")),
        "{:?}",
        bad_rest.diagnostics()
    );

    for bad_pat in [
        "FROM t |> SELECT MATCH x WHEN r: Rect THEN r.w END;",
        "FROM t |> SELECT MATCH x WHEN IS Rect THEN 1 END;",
    ] {
        let parsed = parse(bad_pat);
        assert!(
            !parsed.diagnostics().is_empty(),
            "expected removed pattern syntax to fail parsing: {bad_pat}"
        );
    }

    let dup_bind = parse("FROM t |> SELECT MATCH x WHEN { a AS v, b AS v } THEN v END;");
    assert!(
        dup_bind
            .diagnostics()
            .iter()
            .any(|d| d.message.contains("Duplicate binding")),
        "{:?}",
        dup_bind.diagnostics()
    );

    // Parser edge cases: `match` as column alias, unary/postfix scrutinees, missing WHEN in |> MATCH.
    for ok_sql in [
        "FROM t |> SELECT match m;",
        "FROM t |> SELECT MATCH -1 WHEN -1 THEN 1 ELSE 0 END;",
        "FROM t |> SELECT MATCH NOT flag WHEN TRUE THEN 1 ELSE 0 END;",
        "FROM t |> SELECT MATCH (a).x WHEN 1 THEN 1 ELSE 0 END;",
    ] {
        let parsed = parse(ok_sql);
        assert!(
            parsed.diagnostics().is_empty(),
            "{ok_sql}: {:?}",
            parsed.diagnostics()
        );
    }
    let missing_when = parse("FROM t |> MATCH x END;");
    assert!(
        !missing_when.diagnostics().is_empty(),
        "expected missing WHEN error"
    );
}

#[test]
fn match_or_binds_tighter_than_as() {
    let parse_check = |sql: &str| {
        let parsed = parse(sql);
        assert!(
            parsed.diagnostics().is_empty(),
            "{sql}: {:?}",
            parsed.diagnostics()
        );
        let formatted = format(sql, Role::Script);
        assert!(
            parse(&formatted).diagnostics().is_empty(),
            "{formatted}: {:?}",
            parse(&formatted).diagnostics()
        );
        assert_eq!(format(&formatted, Role::Script), formatted);
        parsed
    };

    // `{ kind: 'idle' } | { kind: 'playing' } AS m` -> AS_PATTERN(OR_PATTERN(...)).
    let parsed_or_as = parse_check(
        "FROM t |> SELECT MATCH x WHEN { kind: 'idle' } | { kind: 'playing' } AS m THEN 1 END;",
    );
    let as_pat = parsed_or_as
        .syntax()
        .descendants()
        .find_map(ast::AsPattern::cast)
        .expect("AsPattern");
    assert!(
        matches!(as_pat.pattern(), Some(ast::Pattern::OrPattern(_))),
        "expected OR_PATTERN inside AS_PATTERN, got {:?}",
        as_pat.pattern()
    );

    // `{ kind: 'idle' | 'playing' AS k }` -> AS_PATTERN(OR_PATTERN('idle', 'playing')).
    let parsed_field =
        parse_check("FROM t |> SELECT MATCH x WHEN { kind: 'idle' | 'playing' AS k } THEN 1 END;");
    let field_as = parsed_field
        .syntax()
        .descendants()
        .find_map(ast::AsPattern::cast)
        .expect("AsPattern");
    assert!(
        matches!(field_as.pattern(), Some(ast::Pattern::OrPattern(_))),
        "expected OR_PATTERN inside field AS_PATTERN, got {:?}",
        field_as.pattern()
    );

    // `Circle | Rect AS shape` -> AS_PATTERN(OR_PATTERN(TYPE_PATTERN, TYPE_PATTERN)).
    let parsed_or_types =
        parse_check("FROM t |> SELECT MATCH x WHEN Circle | Rect AS shape THEN 1 END;");
    let or_types_as = parsed_or_types
        .syntax()
        .descendants()
        .find_map(ast::AsPattern::cast)
        .expect("AsPattern");
    let Some(ast::Pattern::OrPattern(or_pat)) = or_types_as.pattern() else {
        panic!(
            "expected OrPattern inside AsPattern, got {:?}",
            or_types_as.pattern()
        );
    };
    assert_eq!(or_pat.patterns().count(), 2);
    assert!(
        or_pat
            .patterns()
            .all(|p| matches!(p, ast::Pattern::TypePattern(_))),
        "expected TypePattern alternatives inside OrPattern"
    );

    let or_bytes = parse_check("FROM t |> SELECT MATCH x WHEN A | b'foo' THEN 1 END;");
    assert!(
        or_bytes
            .syntax()
            .descendants()
            .any(|n| ast::OrPattern::can_cast(n.kind())),
        "expected OR_PATTERN for `A | b'foo'`"
    );

    // Typed literal patterns parse and format stably.
    for sql in [
        "FROM t |> SELECT MATCH x WHEN NUMERIC '1.5' THEN 1 ELSE 0 END;",
        "FROM t |> SELECT MATCH x WHEN DATE '2024-01-01' THEN 1 ELSE 0 END;",
        "FROM t |> SELECT MATCH x WHEN A | NUMERIC '2.5' THEN 1 ELSE 0 END;",
    ] {
        let parsed = parse(sql);
        assert!(
            parsed.diagnostics().is_empty(),
            "{sql}: {:?}",
            parsed.diagnostics()
        );
        let formatted = format(sql, Role::Script);
        assert!(
            parse(&formatted).diagnostics().is_empty(),
            "{formatted}: {:?}",
            parse(&formatted).diagnostics()
        );
        assert_eq!(format(&formatted, Role::Script), formatted);
    }
}
