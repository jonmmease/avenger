//! Selection SET analysis and diagnostics. Execution is gated until binding supports writers.
mod pass;

use avenger_sql::analysis::{ClauseTest, StatementPlan};

// A valid predicate plans successfully but scripts must remain unavailable
// until static and live execution agree.
fn assert_planned(a: &avenger_sql::analysis::Analysis) {
    assert_eq!(a.diagnostics.len(), 1, "{:?}", a.diagnostics);
    assert_eq!(
        a.diagnostics[0].message,
        "Execution of SET on a selection is not supported yet"
    );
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
        "NULL",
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
        SET b = x > n; SET b = s = 'a' OPTIONS (id = 'SET_b'); SET b = NULL;",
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
fn invalid_predicates_get_targeted_diagnostics() {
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
            "x = 1 OPTIONS (id = 'A'); SET b = NULL OPTIONS (id = 'a')",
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

#[tokio::test]
async fn a_query_cannot_silently_run_without_its_writer() {
    let a = pass::analysis("DECLARE b SELECTION; FROM t |> WHERE b; SET b = x = 2");
    assert_planned(&a);
    let err = a.run(&pass::session()).await.unwrap_err();
    assert!(err.to_string().contains("Execution of SET"), "{err:?}");
}

#[test]
fn restyles_and_filters_check_their_own_schemas() {
    for (predicate, expected) in [
        ("x > 1", None),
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

// Exercise the actual scalar plans and matching kernels without running a script writer.
// Restrict this cross-check to two non-null bounds, so no lowering policy lives in the test.
#[tokio::test]
async fn planned_endpoints_match_where_in_both_orders() {
    use arrow::array::{AsArray, Int64Array};
    use arrow::datatypes::Int64Type;
    use avenger_selection::Condition;
    let ctx = pass::session();
    let (_, t) = pass::small();
    for p in [
        "x BETWEEN 1 AND 3",
        "1 < x AND x <= 3",
        "x >= 1 AND 3 > x",
        "x > 1 AND x < 3",
        "x BETWEEN 3 AND 1",
    ] {
        let a = analyze(p);
        let c = a
            .statements
            .iter()
            .find_map(|s| match &s.plan {
                StatementPlan::Clause(c) => Some(c),
                _ => None,
            })
            .unwrap();
        let ClauseTest::Lower {
            strict: exclude_start,
        } = c.conditions[0].test
        else {
            panic!()
        };
        let ClauseTest::Upper {
            strict: exclude_end,
        } = c.conditions[1].test
        else {
            panic!()
        };
        let mut ends = Vec::new();
        for bound in &c.conditions {
            let rows = ctx
                .execute_logical_plan(bound.operands[0].clone())
                .await
                .unwrap()
                .collect()
                .await
                .unwrap();
            ends.push(rows[0].column(0).as_primitive::<Int64Type>().value(0));
        }
        let condition = Condition::Range {
            column: "x".into(),
            channel: None,
            ends: std::sync::Arc::new(Int64Array::from(ends)),
            exclude_start,
            exclude_end,
            cells: None,
        };
        let mask = condition.matches(&[t.column(0).clone()]).unwrap();
        let actual: Vec<_> = t
            .column(0)
            .as_primitive::<Int64Type>()
            .values()
            .iter()
            .copied()
            .enumerate()
            .filter_map(|(i, x)| mask.value(i).then_some(x))
            .collect();
        let expected = pass::run(&format!("FROM t |> WHERE {p} |> SELECT x |> ORDER BY x"))
            .await
            .unwrap();
        let expected: Vec<_> = expected
            .iter()
            .flat_map(|b| {
                b.column(0)
                    .as_primitive::<Int64Type>()
                    .values()
                    .iter()
                    .copied()
            })
            .collect();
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
    for a in [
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
