//! Strings of two Arrow layouts, a host's `Utf8` and avenger-sql's `Utf8View`, meet in one in
//! each node whose inputs share one schema, a set operation, a pipe `CASE`, and a recursive union,
//! and in each expression whose values take one type, such as the results of `IF` and `CASE`.
//! The column `s` of the table `t` is a host's `Utf8`, and a string literal is a `Utf8View`.

use crate::pass;

use arrow::{
    array::AsArray,
    compute::{cast, concat_batches},
    datatypes::DataType,
};

/// The strings of the one column of the rows of `text`, sorted, with `NULL` first. The rows have
/// the layouts of the schema of the query's plan, as a host that reads that schema needs.
async fn strings(text: &str) -> Vec<Option<String>> {
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{text}: {:?}",
        analysis.diagnostics
    );
    let frame = analysis.dataframe(&pass::session()).await.unwrap();
    let schema = frame.schema().inner().clone();
    let batches = frame.collect().await.unwrap();
    let rows = concat_batches(&schema, &batches).unwrap_or_else(|error| panic!("{text}: {error}"));
    let column = cast(rows.column(0), &DataType::Utf8).unwrap();
    let mut values: Vec<_> = (column.as_string::<i32>().iter())
        .map(|value| value.map(String::from))
        .collect();
    values.sort();
    values
}

fn some(values: &[&str]) -> Vec<Option<String>> {
    values.iter().map(|value| Some(value.to_string())).collect()
}

#[tokio::test]
async fn a_set_operation_takes_strings_of_both_layouts() {
    let mut all = vec![None];
    all.extend(some(&["a", "b", "z"]));
    for text in [
        "FROM t |> SELECT s |> UNION ALL (FROM one |> SELECT 'z' AS s)",
        "FROM one |> SELECT 'z' AS s |> UNION ALL (FROM t |> SELECT s)",
        "FROM t |> SELECT s |> UNION DISTINCT (FROM one |> SELECT 'z' AS s)",
    ] {
        assert_eq!(strings(text).await, all, "{text}");
    }
    let text = "FROM t |> SELECT s |> EXCEPT DISTINCT (FROM one |> SELECT 'a' AS s)";
    assert_eq!(strings(text).await, [None, Some("b".to_string())]);
    let text = "FROM t |> SELECT s |> INTERSECT ALL (FROM one |> SELECT 'b' AS s)";
    assert_eq!(strings(text).await, some(&["b"]));
    // A column that one input lacks is a NULL of the others' layout.
    let mut nulls = vec![None, None];
    nulls.extend(some(&["a", "b"]));
    for text in [
        "FROM t |> SELECT x, s |> FULL UNION ALL BY NAME (FROM one |> SELECT 4 AS x) |> SELECT s",
        "FROM one |> SELECT 4 AS x |> FULL UNION ALL BY NAME (FROM t |> SELECT x, s) |> SELECT s",
    ] {
        assert_eq!(strings(text).await, nulls, "{text}");
    }
}

#[tokio::test]
async fn a_pipe_case_and_a_recursive_union_take_strings_of_both_layouts() {
    let text = "FROM t |> CASE WHEN FALSE THEN (|> SELECT s) ELSE (|> SELECT 'z' AS s) END";
    assert_eq!(strings(text).await, some(&["z", "z", "z"]));
    let text = "FROM t |> WHERE s = 'a' |> SELECT s |> RECURSIVE UNION ALL (|> WHERE LENGTH(s) < 3 |> SELECT CONCAT(s, 'a') AS s)";
    assert_eq!(strings(text).await, some(&["a", "aa", "aaa"]));
}

#[tokio::test]
async fn a_conditional_takes_strings_of_both_layouts() {
    let mut picked = vec![None];
    picked.extend(some(&["a", "z"]));
    for text in [
        "FROM t |> SELECT IF(s = 'b', 'z', s) AS v",
        "FROM t |> SELECT IF(s <> 'b' OR s IS NULL, s, 'z') AS v",
        "FROM t |> SELECT CASE WHEN s = 'b' THEN 'z' ELSE s END AS v",
        "FROM t |> SELECT CASE WHEN s <> 'b' OR s IS NULL THEN s ELSE 'z' END AS v",
        "FROM t |> SELECT CASE WHEN s = 'b' THEN 'z' WHEN TRUE THEN s END AS v",
        "FROM t |> SELECT CASE s WHEN 'b' THEN 'z' ELSE s END AS v",
    ] {
        assert_eq!(strings(text).await, picked, "{text}");
    }
    for text in [
        "FROM t |> SELECT COALESCE(s, 'z') AS v",
        "FROM t |> SELECT IFNULL(s, 'z') AS v",
    ] {
        assert_eq!(strings(text).await, some(&["a", "b", "z"]), "{text}");
    }
    // A CASE without an ELSE has a NULL of its results' layout.
    let text = "FROM t |> SELECT CASE WHEN s = 'a' THEN s END AS v";
    assert_eq!(strings(text).await, [None, None, Some("a".into())]);
    let text = "FROM t |> SELECT NULLIF(s, 'b') AS v";
    assert_eq!(strings(text).await, [None, None, Some("a".into())]);
    let text = "FROM t |> SELECT [s, 'z'][OFFSET(0)] AS v";
    assert_eq!(
        strings(text).await,
        [None, Some("a".into()), Some("b".into())]
    );
}
