//! The typed nodes: their accessors, and the values that they decode.

mod common;

use avenger_sql_syntax::ast::{self, AstNode, BinaryOp, LiteralKind};
use common::*;

/// The condition of `FROM t |> WHERE <text>`, as an expression.
fn expr(text: &str) -> ast::Expr {
    ast::Expr::cast(condition(text)).expect("an expression")
}

fn literal(text: &str) -> ast::Literal {
    match expr(text) {
        ast::Expr::Literal(literal) => literal,
        other => panic!("{text} is not a literal: {other:?}"),
    }
}

#[test]
fn literals_hold_their_values() {
    assert_eq!(literal("42").int_value(), Some(42));
    assert_eq!(literal("0x1F").int_value(), Some(31));
    assert_eq!(literal("18446744073709551616").int_value(), None);
    assert_eq!(literal("1.5e1").float_value(), Some(15.0));
    assert_eq!(literal("1.").float_value(), Some(1.0));
    assert_eq!(literal("NULL").kind(), Some(LiteralKind::Null));
    assert_eq!(literal("true").kind(), Some(LiteralKind::True));
    assert_eq!(
        literal(r"'a\n\x41é\101'").string_value().as_deref(),
        Some("a\nAéA")
    );
    assert_eq!(literal(r"r'\n'").string_value().as_deref(), Some(r"\n"));
    assert_eq!(
        literal("'''x\ny''' \"z\"").string_value().as_deref(),
        Some("x\nyz")
    );
    assert_eq!(literal(r"b'\x00\xff'").bytes_value(), Some(vec![0, 255]));
    assert_eq!(literal(r"rb'\x'").bytes_value(), Some(br"\x".to_vec()));
}

#[test]
fn names_drop_their_quotes() {
    let root = accepts("FROM `my table`.`a\\x62` AS `select` |> SELECT my_col");
    let source = root
        .descendants()
        .find_map(ast::TableSource::cast)
        .expect("a table");
    let path = source.path().expect("a path");
    assert_eq!(
        path.names(),
        Some(vec!["my table".to_string(), "ab".to_string()])
    );
    let alias = source
        .alias()
        .and_then(|alias| alias.name())
        .expect("an alias");
    assert_eq!(alias.text().as_deref(), Some("select"));
    let dashed = accepts("FROM my-project-2.dataset.t");
    let path = dashed
        .descendants()
        .find_map(ast::Path::cast)
        .expect("a path");
    assert_eq!(
        path.names(),
        Some(vec![
            "my-project-2".to_string(),
            "dataset".to_string(),
            "t".to_string()
        ])
    );
}

/// The recursive union of the query `text`.
fn recursive_union(text: &str) -> ast::PipeRecursiveUnion {
    (accepts(text).descendants())
        .find_map(ast::PipeRecursiveUnion::cast)
        .expect("a recursive union")
}

#[test]
fn a_recursive_union_has_its_term_and_its_depth() {
    let union = recursive_union(
        "FROM t |> RECURSIVE UNION ALL WITH DEPTH AS d BETWEEN 2 AND UNBOUNDED (|> WHERE x) AS r",
    );
    assert!(union.union_kw().is_some() && union.all_kw().is_some());
    assert!(union.paren_query().is_none());
    let term = union.subpipeline().expect("a subpipeline");
    assert_eq!(term.pipe_operators().count(), 1);
    let alias = union.alias().and_then(|alias| alias.name());
    assert_eq!(alias.and_then(|name| name.text()).as_deref(), Some("r"));
    let depth = union.with_depth().expect("a depth");
    let alias = depth.alias().and_then(|alias| alias.name());
    assert_eq!(alias.and_then(|name| name.text()).as_deref(), Some("d"));
    assert!(depth.depth_max().is_none());
    let bounds = depth.depth_between().expect("the bounds");
    let lower = bounds.lower().and_then(|bound| bound.expr());
    assert!(matches!(lower, Some(ast::Expr::Literal(literal)) if literal.int_value() == Some(2)));
    let upper = bounds.upper().expect("an upper bound");
    assert!(upper.unbounded_kw().is_some() && upper.expr().is_none());

    let union =
        recursive_union("FROM t |> RECURSIVE UNION DISTINCT WITH DEPTH MAX @n (FROM r) AS r");
    assert!(union.distinct_kw().is_some());
    assert!(union.paren_query().is_some() && union.subpipeline().is_none());
    let max = (union.with_depth())
        .and_then(|depth| depth.depth_max())
        .and_then(|max| max.depth_bound())
        .and_then(|bound| bound.expr());
    assert!(matches!(max, Some(ast::Expr::ParamExpr(_))));

    // Beyond GoogleSQL, a bound is the name of a variable, and the term's parenthesis after it
    // starts the term, not a call.
    let union = recursive_union("FROM t |> RECURSIVE UNION ALL WITH DEPTH MAX levels (|> WHERE x)");
    let max = (union.with_depth())
        .and_then(|depth| depth.depth_max())
        .and_then(|max| max.depth_bound())
        .and_then(|bound| bound.expr());
    assert!(matches!(max, Some(ast::Expr::PathExpr(_))));
    assert!(union.subpipeline().is_some());
}

#[test]
fn a_pipe_if_has_its_conditions_and_its_branches() {
    let root = accepts(
        "FROM t |> IF a THEN (|> WHERE x |> SELECT y) ELSEIF b THEN () ELSEIF c THEN (|> LIMIT 1) ELSE (|> WHERE z)",
    );
    let pipe_if = (root.descendants())
        .find_map(ast::PipeIf::cast)
        .expect("a pipe IF");
    assert!(matches!(pipe_if.condition(), Some(ast::Expr::PathExpr(_))));
    let first = pipe_if.subpipeline().expect("the first branch");
    assert_eq!(first.pipe_operators().count(), 2);
    let counts: Vec<usize> = (pipe_if.if_else_ifs())
        .map(|part| {
            assert!(part.condition().is_some());
            (part.subpipeline().expect("a branch").pipe_operators()).count()
        })
        .collect();
    assert_eq!(counts, [0, 1]);
    let otherwise = (pipe_if.if_else())
        .and_then(|part| part.subpipeline())
        .expect("the ELSE branch");
    assert_eq!(otherwise.pipe_operators().count(), 1);

    let root = accepts("FROM t |> IF a THEN ()");
    let pipe_if = (root.descendants())
        .find_map(ast::PipeIf::cast)
        .expect("a pipe IF");
    assert!(pipe_if.if_else_ifs().next().is_none() && pipe_if.if_else().is_none());
}

#[test]
fn a_recursive_with_and_a_recursive_view_have_their_keyword() {
    let root = accepts("FROM t |> WITH RECURSIVE a AS (FROM b) WITH DEPTH, c AS (FROM d)");
    let with = root
        .descendants()
        .find_map(ast::PipeWith::cast)
        .expect("a pipe WITH");
    assert!(with.recursive_kw().is_some());
    let depths: Vec<bool> = with
        .named_queries()
        .map(|query| query.with_depth().is_some())
        .collect();
    assert_eq!(depths, [true, false]);
    for (text, recursive) in [
        (
            "CREATE RECURSIVE VIEW v AS FROM t |> UNION ALL (FROM v)",
            true,
        ),
        ("CREATE VIEW v AS FROM t", false),
    ] {
        let root = accepts_data(text);
        let view = root
            .descendants()
            .find_map(ast::CreateViewStmt::cast)
            .expect("a view");
        assert_eq!(view.recursive_kw().is_some(), recursive);
    }
}

#[test]
fn operators_read_their_tokens() {
    let ops = [
        ("a <> b", BinaryOp::NotEq),
        ("a != b", BinaryOp::NotEq),
        ("a >> b", BinaryOp::ShiftRight),
        ("a > b", BinaryOp::Gt),
        ("a || b", BinaryOp::Concat),
        ("a AND b", BinaryOp::And),
    ];
    for (text, op) in ops {
        let ast::Expr::BinExpr(bin) = expr(text) else {
            panic!("{text} is not a binary expression");
        };
        assert_eq!(bin.operator(), Some(op), "{text}");
        assert!(bin.lhs().is_some() && bin.rhs().is_some(), "{text}");
    }
    let ast::Expr::BetweenExpr(between) = expr("x NOT BETWEEN 1 AND 2") else {
        panic!("not a BETWEEN");
    };
    assert!(between.not_kw().is_some());
    assert_eq!(
        between.low().map(|low| low.to_string()).as_deref(),
        Some("1")
    );
    assert_eq!(
        between.high().map(|high| high.to_string()).as_deref(),
        Some("2")
    );
}

#[test]
fn statements_read_their_modifiers() {
    use ast::{CreateStmt, FunctionKind};
    let parse = avenger_sql_syntax::parse(
        "CREATE AGGREGATE FUNCTION f(x INT64 NOT AGGREGATE, y FLOAT64) RETURNS FLOAT64 AS (SUM(y) * x)",
    );
    assert!(parse.ok());
    let Some(ast::Stmt::CreateFunctionStmt(function)) =
        parse.script().and_then(|script| script.stmts().next())
    else {
        panic!("not a CREATE FUNCTION");
    };
    assert_eq!(function.function_kind(), FunctionKind::Aggregate);
    assert_eq!(function.scope_kind(), None);
    assert!(!function.or_replace());
    let parameters: Vec<_> = function
        .param_list()
        .expect("parameters")
        .parameters()
        .collect();
    assert_eq!(parameters.len(), 2);
    assert!(parameters[0].not_kw().is_some());
    assert!(parameters[0].options().is_none());
    // A parameter's options follow its type, `DEFAULT`, and `NOT AGGREGATE`.
    let parse = avenger_sql_syntax::parse(
        "CREATE AGGREGATE FUNCTION f(x FLOAT64, start STRING DEFAULT 'zero' NOT AGGREGATE OPTIONS (values = ['zero', 'center'])) AS (SUM(x))",
    );
    assert!(parse.ok());
    let Some(ast::Stmt::CreateFunctionStmt(function)) =
        parse.script().and_then(|script| script.stmts().next())
    else {
        panic!("not a CREATE FUNCTION");
    };
    let start = (function.param_list().expect("parameters").parameters())
        .nth(1)
        .expect("a second parameter");
    assert!(start.default_kw().is_some() && start.not_kw().is_some());
    let names: Vec<String> = (start.options().expect("options").option_entries())
        .filter_map(|entry| entry.name().map(|name| name.syntax().text().to_string()))
        .collect();
    assert_eq!(names, ["values"]);
    assert!(function
        .function_body()
        .and_then(|body| body.expr())
        .is_some());
}

#[test]
fn reserved_words_name_arguments_and_the_calls_of_avenger_constructors() {
    // A reserved word that `=>` follows names an argument, beyond GoogleSQL.
    for name in ["range", "select", "interval", "order", "group"] {
        let text = format!("f({name} => 1)");
        let ast::Expr::CallExpr(call) = expr(&text) else {
            panic!("{text} is a call");
        };
        let names: Vec<String> = (call.arg_list().unwrap().arguments())
            .filter_map(|argument| match argument {
                ast::Argument::NamedArg(named) => named.name_ref()?.text(),
                _ => None,
            })
            .collect();
        assert_eq!(names, [name], "{text}");
    }
    // `order => k` is an argument and `ORDER BY k` the clause of the same call.
    let ast::Expr::CallExpr(call) = expr("f(x, order => k ORDER BY k)") else {
        panic!("a call");
    };
    let list = call.arg_list().unwrap();
    assert_eq!(list.arguments().count(), 2);
    assert!(list.order_by().is_some());
    // `select(...)` and `interval(...)` are calls when no date part follows the parentheses.
    for text in [
        "select(a => 1)",
        "interval(a => 1)",
        "interval()",
        "interval(0, 100)",
    ] {
        assert!(
            matches!(expr(text), ast::Expr::CallExpr(_)),
            "{text} is a call"
        );
    }
    // An interval literal stays a literal, with or without parentheses.
    for text in [
        "INTERVAL 1 DAY",
        "INTERVAL (1 + 1) DAY",
        "INTERVAL (5) HOUR TO MINUTE",
    ] {
        assert!(
            matches!(expr(text), ast::Expr::IntervalExpr(_)),
            "{text} is an interval"
        );
    }
}

#[test]
fn select_in_parentheses_is_a_call_when_a_parenthesis_follows_it() {
    assert!(matches!(
        expr("(select(selection => 'b'))"),
        ast::Expr::ParenExpr(_)
    ));
}

#[test]
fn an_import_reads_its_public_keyword_and_its_star() {
    let parse = avenger_sql_syntax::parse_module(
        "MODULE m; IMPORT PUBLIC MODULE charts.units.*; IMPORT MODULE charts.math AS math",
    );
    assert!(parse.ok());
    let imports: Vec<ast::ImportStmt> = (parse.module().expect("a module").stmts())
        .filter_map(|stmt| match stmt {
            ast::Stmt::ImportStmt(import) => Some(import),
            _ => None,
        })
        .collect();
    let [all, math] = imports.as_slice() else {
        panic!("two imports");
    };
    // The path of an import of all of a module's items is the module's, without the `*`.
    let path = |import: &ast::ImportStmt| import.path().and_then(|path| path.names());
    assert!(all.public_kw().is_some() && all.star().is_some());
    assert_eq!(path(all).expect("a path"), ["charts", "units"]);
    assert!(all.alias().is_none());
    assert!(math.public_kw().is_none() && math.star().is_none());
    assert_eq!(path(math).expect("a path"), ["charts", "math"]);
}

#[test]
fn lambda_arguments() {
    let ast::Expr::CallExpr(call) =
        expr("f((x,y), date->date, (x, /*i*/ `order`) -> x+`order`, n=>1)")
    else {
        panic!()
    };
    let args = call.arg_list().unwrap().arguments().collect::<Vec<_>>();
    let [ast::Argument::Arg(_), ast::Argument::LambdaArg(a), ast::Argument::LambdaArg(b), ast::Argument::NamedArg(_)] =
        args.as_slice()
    else {
        panic!("{args:?}")
    };
    assert_eq!(a.names().count(), 1);
    assert_eq!(b.names().count(), 2);
    assert!(b.expr().is_some());
}

#[test]
fn chains_keep_the_written_arguments_and_bind_the_receiver_first() {
    let ast::Expr::CallExpr(call) = expr("t.x.(SAFE.DIV)(2)") else {
        panic!()
    };
    assert_eq!(call.path().unwrap().names().unwrap(), ["SAFE", "DIV"]);
    let list = call.arg_list().unwrap();
    assert_eq!(list.written_arguments().count(), 1);
    assert_eq!(
        list.arguments()
            .map(|a| a.syntax().to_string())
            .collect::<Vec<_>>(),
        ["t.x", "2"]
    );
    let ast::Expr::CallExpr(call) = expr("t.x.div(2)") else {
        panic!()
    };
    assert!(call.receiver().is_none());
    assert_eq!(call.path().unwrap().names().unwrap(), ["t", "x", "div"]);
}

#[test]
fn javascript_literals_keep_their_sql_source_ranges() {
    use avenger_sql_syntax::{format::format, parse, Role};
    let text = r#"CREATE FUNCTION f() RETURNS STRING LANGUAGE js AS '''return "⚽\u0021";''';"#;
    let tree = parse(text);
    assert!(tree.diagnostics().is_empty());
    let body = tree
        .syntax()
        .descendants()
        .find_map(ast::JsInline::cast)
        .unwrap();
    let value = body.literal().unwrap().decoded_string().unwrap();
    let i = value.text.find('!').unwrap();
    assert_eq!(&text[value.spans[i]], r"\u0021");
    let formatted = format(text, Role::Script);
    assert!(
        formatted.contains(r#"'''return "⚽\u0021";'''"#),
        "{formatted}"
    );
    assert!(parse(&formatted).diagnostics().is_empty());
}
