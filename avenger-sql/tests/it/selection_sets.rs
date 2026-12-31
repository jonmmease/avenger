//! Selection SET analysis and diagnostics.
use crate::pass;

use avenger_sql::analysis::{ClauseTest, StatementPlan};

fn assert_planned(a: &avenger_sql::analysis::Analysis) {
    assert!(a.diagnostics.is_empty(), "{:?}", a.diagnostics);
    assert!(a
        .statements
        .iter()
        .any(|s| matches!(s.plan, StatementPlan::Clause(_))));
}

fn analyze(rhs: &str) -> avenger_sql::analysis::Analysis {
    pass::analysis(&format!(
        "DECLARE b SELECTION; SET b = {rhs}; FROM t |> WHERE b"
    ))
}

#[test]
fn normalized_comparisons_keep_both_strictness_flags() {
    for (op, reversed, strict) in [("<", ">", true), ("<=", ">=", false)] {
        for (end, reverse_end, open) in [("<", ">", true), ("<=", ">=", false)] {
            for predicate in [
                format!("1 {op} x AND x {end} 3"),
                format!("x {reversed} 1 AND 3 {reverse_end} x"),
            ] {
                let a = analyze(&predicate);
                assert_planned(&a);
                let StatementPlan::Clause(c) = &a
                    .statements
                    .iter()
                    .find(|s| matches!(s.plan, StatementPlan::Clause(_)))
                    .unwrap()
                    .plan
                else {
                    unreachable!()
                };
                assert_eq!(c.conditions[0].test, ClauseTest::Lower { strict });
                assert_eq!(c.conditions[1].test, ClauseTest::Upper { strict: open });
            }
        }
    }
}

#[test]
fn scalars_are_planned_in_the_statement_scope() {
    for p in [
        "s = 'a'",
        "'a' = s",
        "x IN (1, NULL, 2)",
        "x IN UNNEST([1,2])",
        "x IN UNNEST(ARRAY<INT64>[])",
        "x = NULL",
        "x BETWEEN 3 AND 1",
        "IF(FALSE, x > CAST('bad' AS INT64), NULL)",
        "x >= (FROM t |> AGGREGATE MAX(x))",
    ] {
        let a = analyze(p);
        assert_planned(&a);
    }
    for (p, value) in [
        ("d > DATE '2020-01-01'", "DATE '2021-01-01'"),
        ("d <= 3.25", "1.0"),
    ] {
        let a = pass::analysis(&format!(
            "DECLARE b SELECTION; SET b = {p}; FROM one |> SELECT {value} AS d |> WHERE b"
        ));
        assert_planned(&a);
    }
}

#[test]
fn ids_are_stable_and_known_to_earlier_readers() {
    let a = pass::analysis(
        "DECLARE b SELECTION; DECLARE n INT64 DEFAULT 1;
        FROM t |> WHERE selected(b, exclude => 'SET_B_2');
        SET b = x > n; SET b = s = 'a' OPTIONS (id = 'SET_b'); SET b = x < 10;",
    );
    assert_planned(&a);
    let ids: Vec<_> = a
        .statements
        .iter()
        .filter_map(|s| match &s.plan {
            StatementPlan::Clause(c) => Some(c.id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(ids, ["set_b_2", "SET_b", "set_b_3"]);
    let query = a.plan.as_ref().unwrap().display_indent().to_string();
    assert!(query.contains("set_b_2"), "{query}");
    assert_eq!(a.selections[0].fields.as_ref().unwrap(), &["x", "s"]);
}

#[test]
fn a_standalone_null_cannot_clear_a_selection_writer() {
    for rhs in ["NULL", "x > 1; SET b = (NULL) OPTIONS (id = 'other')"] {
        let a = analyze(rhs);
        let [error] = a.diagnostics.as_slice() else {
            panic!("{rhs}: {:?}", a.diagnostics);
        };
        assert_eq!(
            error.message,
            "SET b = NULL cannot clear another selection writer"
        );
        assert!(error
            .help
            .as_deref()
            .unwrap()
            .contains("IF(condition, predicate, NULL)"));
    }
}

#[tokio::test]
async fn a_false_guard_clears_the_clause_and_a_null_operand_matches_no_rows() {
    let script = "DECLARE n INT64 DEFAULT 1; DECLARE b SELECTION;
        SET n = NULL;
        SET b = IF(n IS NOT NULL, x > n, NULL);
        FROM t |> WHERE b |> ORDER BY x";
    assert_eq!(
        pass::run(script).await.unwrap(),
        pass::run("FROM t |> ORDER BY x").await.unwrap()
    );
    let rows = pass::run("DECLARE b SELECTION; SET b = x = NULL; FROM t |> WHERE b")
        .await
        .unwrap();
    assert!(rows.iter().all(|batch| batch.num_rows() == 0));
}

#[test]
fn invalid_predicates_get_targeted_diagnostics() {
    let hidden =
        pass::analysis("DECLARE x INT64 DEFAULT 1; DECLARE b SELECTION; SET b = x >= 1 + 1");
    assert!(hidden.diagnostics[0]
        .help
        .as_deref()
        .unwrap()
        .contains("already bound"));
    for (p, message) in [
        ("x < missing", "Both sides"),
        ("LOWER(s) = 'a'", "single unbound"),
        ("1 = 1", "needs one field"),
        ("x <> 1", "Unsupported operator"),
        ("x IN (FROM t |> SELECT x)", "subquery"),
        ("x IN UNNEST(2)", "array"),
        ("x = 1.5", "losslessly"),
        ("(x,s) IN ((1,'a'))", "tuple"),
        ("x NOT BETWEEN 1 AND 2", "negated"),
        ("NOT (s = 'a')", "negated"),
        ("STARTS_WITH(s, 'a')", "function call"),
        ("s = 2", "losslessly"),
        ("z = 2", "lack"),
        ("x = 1 OR s = 'a'", "OR"),
        ("IF(TRUE, x > 1, x < 2)", "third argument"),
        ("x = 1 OPTIONS (id = 'a.b')", "without dots"),
        ("x = 1 OPTIONS (id = 3)", "literal"),
        ("x = 1 OPTIONS (every = 1000)", "only the id"),
        (
            "x = 1 OPTIONS (id = 'A'); SET b = x = 2 OPTIONS (id = 'a')",
            "names a selection SET",
        ),
    ] {
        let a = analyze(p);
        assert!(
            a.diagnostics.iter().any(|d| d.message.contains(message)),
            "{p}: {:?}",
            a.diagnostics
        );
        assert!(a.diagnostics.iter().all(|d| d.fixes.is_empty()), "{p}");
    }
}

#[test]
fn a_literal_or_fix_preserves_utf8_offsets_and_reanalyzes() {
    let mut text =
        "DECLARE b SELECTION; -- café\nSET b = s = 'ñ' OR s = 'b'; FROM t |> WHERE b".to_string();
    let a = pass::analysis(&text);
    let diagnostic = &a.diagnostics[0];
    assert!(diagnostic.help.as_ref().unwrap().contains("IN"));
    let edit = &diagnostic.fixes[0].edits[0];
    assert_eq!(
        &text[std::ops::Range::<usize>::from(edit.range)],
        "s = 'ñ' OR s = 'b'"
    );
    text.replace_range(
        std::ops::Range::<usize>::from(edit.range),
        &edit.replacement,
    );
    assert_planned(&pass::analysis(&text));
}

#[test]
fn restyles_and_filters_check_their_own_schemas() {
    for (predicate, expected) in [
        ("X > 1", None),
        ("x > 1.2", Some("losslessly")),
        ("s = 'a'", Some("items of this mark lack")),
    ] {
        let a = pass::analysis(&format!("DECLARE b SELECTION; SET b = {predicate};
        FROM t |> WHERE b |> AGGREGATE mark_symbol(x => x, y => x, opacity => IF(b, value(0.9), value(0.2))) AS chart"));
        match expected {
            Some(message) => assert!(
                a.diagnostics.iter().any(|d| d.message.contains(message)),
                "{predicate}: {:?}",
                a.diagnostics
            ),
            None => assert_planned(&a),
        }
    }
}

#[test]
fn scheduling_and_multiple_targets_are_rejected_at_the_writer() {
    for option in [
        "every = 10",
        "immediate = TRUE",
        "events = TRUE",
        "enabled = FALSE",
    ] {
        let a = analyze(&format!("x > 1 OPTIONS ({option})"));
        assert!(
            a.diagnostics[0]
                .help
                .as_deref()
                .unwrap()
                .contains("upstream"),
            "{option}"
        );
    }
    let a = pass::analysis("DECLARE b SELECTION; DECLARE n INT64; SET (b,n) = (TRUE,2); FROM t");
    assert!(a.diagnostics[0].message.contains("single target"));
}

#[tokio::test]
async fn a_later_writer_filters_like_where() {
    for p in [
        "x BETWEEN 1 AND 3",
        "1 < x AND x <= 3",
        "x >= 1 AND 3 > x",
        "x > 1 AND x < 3",
        "x BETWEEN 3 AND 1",
        "x = CAST(NULL AS INT64)",
        "s IN ('b', NULL)",
    ] {
        let rows = "FROM t |> WHERE b |> SELECT x |> ORDER BY x";
        let actual = pass::run(&format!("DECLARE b SELECTION; {rows}; SET b = {p}"))
            .await
            .unwrap();
        let expected = pass::run(&rows.replace("WHERE b", &format!("WHERE {p}")))
            .await
            .unwrap();
        assert_eq!(actual, expected, "{p}");
    }
}

#[test]
fn only_exact_literals_can_narrow_to_a_reader_type() {
    let float = |operand: &str| {
        pass::analysis(&format!(
        "DECLARE n INT64 DEFAULT 3500; DECLARE b SELECTION; SET b = d >= {operand}; FROM one |> SELECT 1.0 AS d |> WHERE b"
    ))
    };
    assert_planned(&float("3500"));
    let excluded = pass::analysis("DECLARE b SELECTION; SET b = x = 1 AND x = 'bad' OPTIONS (id='mine'); FROM t |> WHERE selected(b, exclude => 'mine')");
    assert!(excluded
        .diagnostics
        .iter()
        .any(|d| d.message.contains("Incompatible bounds")));

    for a in [
        analyze("x IN UNNEST([1.0, 1.5])"),
        float("9007199254740993"),
        float("9223372036854775807"),
        float("n"),
        analyze("x > 1.5"),
    ] {
        assert!(
            a.diagnostics
                .iter()
                .any(|d| d.message.contains("losslessly")),
            "{:?}",
            a.diagnostics
        );
    }
}

#[test]
fn writers_cannot_consume_an_unpublished_selection() {
    for sql in [
        "SET b = x = (FROM t |> WHERE b |> AGGREGATE MAX(x))",
        "CREATE TABLE early AS (FROM t |> WHERE b); SET b = x = (FROM early |> AGGREGATE MAX(x))",
        "CREATE VIEW early AS (FROM t |> WHERE b); SET b = x = (FROM early |> AGGREGATE MAX(x))",
        "DECLARE first INT64 DEFAULT (FROM t |> WHERE b |> AGGREGATE MAX(x)); SET b = x = first",
    ] {
        let a = pass::analysis(&format!("DECLARE b SELECTION; {sql}; FROM t |> WHERE b"));
        assert!(
            a.diagnostics
                .iter()
                .any(|d| d.message.contains("before its SET writers")),
            "{sql}: {:?}",
            a.diagnostics
        );
    }
}
