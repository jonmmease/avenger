//! `PERCENTILE_CONT` and `PERCENTILE_DISC` where their examples do not reach: the states of the
//! groups that a session of several partitions merges, a percentile of a variable, which the plan
//! checks when it runs, a percentile in a channel of a mark, and the plans that travel to the
//! session of baked plans with their `NULL` treatments.

mod pass;

use std::sync::Arc;

use avenger_chart_datafusion::codec::{Hosts, PlanCodec};
use avenger_sql::{
    analysis::Overrides,
    bake::{bake_plan, baked_session},
};
use datafusion::{
    arrow::util::pretty::pretty_format_batches, catalog::TableProvider,
    common::tree_node::TreeNodeRecursion, common::ScalarValue, dataframe::DataFrame,
    datasource::source_as_provider, logical_expr::LogicalPlan, prelude::SessionConfig,
};

/// The medians, the 0.29 percentiles, and the least values with the `NULL`s of the masses of each
/// species, and the middle sex with the `NULL`s, as aggregates and as windows.
const QUERY: &str = "FROM penguins
|> EXTEND PERCENTILE_CONT(body_mass_g, 0.29) OVER (PARTITION BY species) AS window_cont,
     PERCENTILE_DISC(body_mass_g, 0 RESPECT NULLS) OVER (PARTITION BY species) AS window_disc,
     PERCENTILE_DISC(sex, 0.5 RESPECT NULLS) OVER (PARTITION BY species) AS window_sex
|> AGGREGATE PERCENTILE_CONT(body_mass_g, 0.5) AS median,
     PERCENTILE_CONT(body_mass_g, 0 RESPECT NULLS) AS least,
     ANY_VALUE(window_cont) AS window_cont, ANY_VALUE(window_disc) AS window_disc,
     PERCENTILE_DISC(body_mass_g, 0 RESPECT NULLS) AS least_disc,
     ANY_VALUE(window_sex) AS window_sex, PERCENTILE_DISC(sex, 0.5 RESPECT NULLS) AS sex
   GROUP BY species";

/// The rows of `batches`, sorted.
fn sorted(batches: &[datafusion::arrow::array::RecordBatch]) -> Vec<String> {
    let text = pretty_format_batches(batches).unwrap().to_string();
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    lines.sort();
    lines
}

#[tokio::test]
async fn sessions_of_several_partitions_merge_the_values_of_each_group() {
    let one = pass::run(QUERY).await.unwrap();
    let config = SessionConfig::new().with_target_partitions(4);
    let ctx = pass::session_with(config);
    let four = pass::run_in(&ctx, &pass::catalog(), QUERY).await.unwrap();
    assert_eq!(sorted(&four), sorted(&one));
    // Two species have a `NULL` mass, which the least value with `RESPECT NULLS` gives.
    let lines = sorted(&one);
    assert!(
        lines
            .iter()
            .any(|line| line.contains("| Adelie    | 3700.0 |        |")),
        "{lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("| Chinstrap | 3700.0 | 2700.0 |")),
        "{lines:#?}"
    );
    // The aggregate `PERCENTILE_DISC` gives the value of its window over the group.
    let check = format!(
        "{QUERY} |> WHERE least_disc IS NOT DISTINCT FROM window_disc AND sex IS NOT DISTINCT FROM window_sex |> AGGREGATE COUNT(*) AS n"
    );
    let matching = pass::run(&check).await.unwrap();
    assert!(
        sorted(&matching).iter().any(|line| line == "| 3 |"),
        "{matching:?}"
    );
}

/// The rows of `text` with the value `percentile` of its variable `p`, or the error of the run.
async fn with_percentile(text: &str, percentile: ScalarValue) -> Result<Vec<String>, String> {
    let overrides: Overrides = [("p".to_string(), percentile)].into_iter().collect();
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let frame = analysis
        .dataframe_with(&pass::session(), &overrides)
        .await
        .map_err(|error| error.to_string())?;
    let batches = frame.collect().await.map_err(|error| error.to_string())?;
    Ok(sorted(&batches))
}

#[tokio::test]
async fn a_percentile_of_a_variable_takes_its_checks_when_the_plan_runs() {
    let text = "DECLARE p FLOAT64 DEFAULT 0.5;
FROM UNNEST([1, 2, 3, 40]) AS x |> AGGREGATE PERCENTILE_CONT(x, p) AS cont
|> CROSS JOIN (FROM UNNEST([1, 2, 3, 40]) AS x |> SELECT PERCENTILE_DISC(x, p) OVER () AS disc |> LIMIT 1)";
    let rows = with_percentile(text, ScalarValue::from(0.25))
        .await
        .unwrap();
    assert!(
        rows.iter().any(|line| line == "| 1.75 | 1    |"),
        "{rows:#?}"
    );
    for (percentile, message) in [
        (ScalarValue::from(1.5), "must be between 0 and 1"),
        (ScalarValue::Float64(None), "must be non-NULL"),
    ] {
        let error = with_percentile(text, percentile).await.unwrap_err();
        assert!(error.contains(message), "{error}");
    }
}

#[tokio::test]
async fn a_channel_of_a_mark_takes_a_percentile_with_its_nulls() {
    let charts = pass::charts(
        "FROM penguins |> AGGREGATE mark_symbol(x => species, y => PERCENTILE_CONT(body_mass_g, 0 RESPECT NULLS)) AS chart",
    )
    .await;
    let text = pretty_format_batches(charts[0].tables())
        .unwrap()
        .to_string();
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("Adelie"))
        .collect();
    // Adelie has a `NULL` mass, which sorts first.
    assert_eq!(lines.len(), 1, "{text}");
    assert!(!lines[0].contains("2850"), "{text}");
    let charts = pass::charts(
        "FROM penguins |> AGGREGATE mark_symbol(x => species, y => PERCENTILE_CONT(body_mass_g, 0)) AS chart",
    )
    .await;
    let text = pretty_format_batches(charts[0].tables())
        .unwrap()
        .to_string();
    assert!(text.contains("2850"), "{text}");
}

/// The tables that `plan` scans, once each.
fn tables(plan: &LogicalPlan) -> Vec<Arc<dyn TableProvider>> {
    let mut tables: Vec<Arc<dyn TableProvider>> = Vec::new();
    plan.apply_with_subqueries(|node| {
        if let LogicalPlan::TableScan(scan) = node {
            let table = source_as_provider(&scan.source)?;
            if !tables.iter().any(|known| Arc::ptr_eq(known, &table)) {
                tables.push(table);
            }
        }
        Ok(TreeNodeRecursion::Continue)
    })
    .unwrap();
    tables
}

#[tokio::test]
async fn percentiles_travel_with_their_nulls_and_run_in_a_baked_session() {
    let session = pass::session();
    let analysis = pass::analysis(QUERY);
    let query = (analysis.planned_query(&Default::default(), &session, &Overrides::new()))
        .await
        .unwrap();
    let expected = sorted(
        &query
            .dataframe(&session)
            .await
            .unwrap()
            .collect()
            .await
            .unwrap(),
    );
    let sent = bake_plan(query.plan.clone(), &Default::default(), &session.state()).unwrap();
    let tables = tables(&sent);
    let hosts = Hosts::of(session.state().config());
    let bytes = PlanCodec::new(hosts, tables.clone()).encode(&sent).unwrap();
    let runner = baked_session().unwrap();
    let hosts = Hosts::of(runner.state().config());
    let decoded = PlanCodec::new(hosts, tables)
        .decode(&bytes, &runner.task_ctx())
        .unwrap();
    assert_eq!(decoded, sent);
    let ran = DataFrame::new(runner.state(), decoded)
        .collect()
        .await
        .unwrap();
    assert_eq!(sorted(&ran), expected);
}

#[test]
fn errors_follow_googlesql() {
    let from = "FROM UNNEST([1, 2, 3]) AS x";
    #[rustfmt::skip]
    let cases = [
        ("AGGREGATE PERCENTILE_CONT(x, 1.5) AS p", "Argument 2 to PERCENTILE_CONT must be between 0 and 1", "1.5"),
        ("AGGREGATE PERCENTILE_CONT(x, NULL) AS p", "Argument 2 to PERCENTILE_CONT must be non-NULL", "NULL"),
        ("AGGREGATE PERCENTILE_CONT(x, NUMERIC '0.5') AS p", "PERCENTILE_CONT takes a FLOAT64 percentile, not a NUMERIC or BIGNUMERIC percentile: write it as a FLOAT64", "NUMERIC '0.5'"),
        ("AGGREGATE PERCENTILE_CONT(DISTINCT x, 0.5) AS p", "PERCENTILE_CONT does not support DISTINCT", "PERCENTILE_CONT(DISTINCT x, 0.5)"),
        ("AGGREGATE PERCENTILE_CONT(x, 0.5 HAVING MAX x) AS p", "PERCENTILE_CONT does not support HAVING MAX or HAVING MIN", "PERCENTILE_CONT(x, 0.5 HAVING MAX x)"),
        ("EXTEND PERCENTILE_CONT(x, 0.5) OVER (ORDER BY x) AS p", "Window ORDER BY is not allowed for analytic function PERCENTILE_CONT", "OVER (ORDER BY x)"),
        ("EXTEND PERCENTILE_CONT(x, 0.5) OVER (ROWS UNBOUNDED PRECEDING) AS p", "Window framing clause is not allowed for analytic function PERCENTILE_CONT", "ROWS UNBOUNDED PRECEDING"),
        ("EXTEND PERCENTILE_DISC(x, -0.5) OVER () AS p", "Argument 2 to PERCENTILE_DISC must be between 0 and 1", "-0.5"),
        ("AGGREGATE PERCENTILE_DISC(DISTINCT x, 0.5) AS p", "PERCENTILE_DISC does not support DISTINCT", "PERCENTILE_DISC(DISTINCT x, 0.5)"),
    ];
    for (operator, message, at) in cases {
        let text = format!("{from} |> {operator}");
        let errors = pass::errors(&text);
        assert_eq!(
            errors,
            vec![(message.to_string(), at.to_string())],
            "{text}"
        );
    }
}

#[tokio::test]
async fn a_not_aggregate_parameter_of_an_aggregate_function_is_a_percentile() {
    let text = "CREATE TEMP AGGREGATE FUNCTION quantile(x FLOAT64, p FLOAT64 NOT AGGREGATE) AS (PERCENTILE_CONT(x, p));
FROM UNNEST([1, 2, 3, 40]) AS x |> AGGREGATE quantile(x, 0.5) AS median, quantile(x, 0.25) AS lower_quartile";
    let rows = pass::rows(text).await;
    assert!(
        rows.iter()
            .any(|line| line == "| 2.5    | 1.75           |"),
        "{rows:#?}"
    );
    let errors = pass::errors(
        "CREATE TEMP AGGREGATE FUNCTION quantile(x FLOAT64, p FLOAT64 NOT AGGREGATE) AS (PERCENTILE_CONT(x, p));
FROM UNNEST([1, 2]) AS x |> AGGREGATE quantile(x, 2) AS p",
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].0.contains("must be between 0 and 1"),
        "{errors:?}"
    );
}
