//! The plans of marks pre-aggregate for a selection that is about to move: each aggregate of a
//! mark below a filter by the selection has a rollup over a cells subplan, which gives the rows
//! of the aggregate for every state that the focus serves. The extent of a `bin` reads its rows
//! without the conditions of selections, so its bins hold still and a histogram pre-aggregates.

mod pass;

use std::sync::Arc;

use arrow::{
    array::{Float64Array, StringArray},
    util::display::array_value_to_string,
};
use avenger_scales::scales::linear::LinearScale;
use avenger_selection::{Clause, Condition, PixelGrid, Resolution, SelectionState};
use avenger_selection_datafusion::{
    bind_selections,
    preaggregate::{prepare, DirectReason, Focus, FocusDimension, Strategy},
    selection_reads, Owners,
};
use avenger_sql::analysis::{selection_placeholder, Overrides, PlannedQuery};
use datafusion::{
    common::tree_node::TreeNodeRecursion, logical_expr::LogicalPlan, prelude::SessionContext,
};

/// The owner of the clauses that move.
const OWNER: &str = "scatter";

/// The plan of the last query of `text`, which filters by the selection `brush`.
async fn planned(ctx: &SessionContext, text: &str) -> PlannedQuery {
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{text}: {:?}",
        analysis.diagnostics
    );
    analysis
        .planned_query(&Default::default(), ctx, &Overrides::new())
        .await
        .unwrap()
}

/// A script whose chart is `item` of the penguins that `filter` keeps.
fn script(filter: &str, item: &str) -> String {
    format!(
        "DECLARE brush SELECTION;\nFROM penguins |> WHERE {filter} |> AGGREGATE {item} AS chart"
    )
}

/// The focus of a point selection whose key is the column `island`.
fn islands() -> Focus {
    Focus {
        parameter: format!("${}", selection_placeholder("brush")),
        owner: OWNER.into(),
        dimensions: vec![FocusDimension {
            column: "island".into(),
            grid: None,
        }],
    }
}

/// The grid of a plot of body masses 400 pixels wide over 2,500 to 6,500 grams, in cells of one
/// pixel.
fn mass_grid() -> PixelGrid {
    PixelGrid::new(LinearScale::configured((2500.0, 6500.0), (0.0, 400.0)), 1.0).unwrap()
}

/// The focus of a box along the body masses, which selects cells of one pixel.
fn masses() -> Focus {
    Focus {
        parameter: format!("${}", selection_placeholder("brush")),
        owner: OWNER.into(),
        dimensions: vec![FocusDimension {
            column: "body_mass_g".into(),
            grid: Some(mass_grid()),
        }],
    }
}

/// A state whose moving owner selects the penguins of `islands`, or has no clause for none.
fn picked(islands: &[&str]) -> SelectionState {
    let clauses = match islands {
        [] => vec![],
        islands => vec![Clause::new(OWNER).condition(Condition::values(
            "island",
            None,
            Arc::new(StringArray::from(islands.to_vec())),
        ))],
    };
    SelectionState::new(Resolution::Intersect, clauses)
}

/// A state whose moving owner selects the cells of the pixels from `low` to `high` of the body
/// masses.
fn boxed(low: f64, high: f64) -> SelectionState {
    let grid = mass_grid();
    let ends = [2500.0 + 10.0 * low, 2500.0 + 10.0 * high];
    let condition = Condition::Range {
        column: "body_mass_g".into(),
        channel: None,
        ends: Arc::new(Float64Array::from(ends.to_vec())),
        exclude_end: false,
        cells: Some(grid.span(low, high).unwrap()),
    };
    SelectionState::new(
        Resolution::Intersect,
        vec![Clause::new(OWNER).condition(condition)],
    )
}

/// The rows of `plan` with `state` of the selection and the parameters of `query`, each row the
/// text of its values, in order.
async fn rows(
    ctx: &SessionContext,
    query: &PlannedQuery,
    plan: &LogicalPlan,
    state: &SelectionState,
) -> Vec<Vec<String>> {
    let id = selection_placeholder("brush");
    let plan = bind_selections(plan.clone(), &[(id.as_str(), state)]).unwrap();
    let plan = plan.with_param_values(query.params.clone()).unwrap();
    let batches = (ctx.execute_logical_plan(plan).await.unwrap())
        .collect()
        .await
        .unwrap();
    let mut rows = Vec::new();
    for batch in &batches {
        for row in 0..batch.num_rows() {
            rows.push(
                (batch.columns().iter())
                    .map(|column| array_value_to_string(column, row).unwrap())
                    .collect(),
            );
        }
    }
    rows.sort();
    rows
}

/// Whether the rows `a` and `b` are equal, with their numbers within the rounding of sums that
/// add the rows in another order.
fn close(a: &[Vec<String>], b: &[Vec<String>]) -> bool {
    let same = |a: &String, b: &String| match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(a), Ok(b)) => (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0),
        _ => a == b,
    };
    a.len() == b.len()
        && (a.iter().zip(b))
            .all(|(a, b)| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)))
}

/// The plan of `text` pre-aggregates each of `aggregates` aggregates for `focus`, and for each of
/// `states`, each rollup gives the rows of the aggregate that it replaces. The rows of an
/// aggregate have no order, so the test compares them and not the bytes of the charts above.
async fn preaggregates(text: &str, focus: &Focus, states: &[SelectionState], aggregates: usize) {
    let ctx = pass::session();
    let query = planned(&ctx, text).await;
    let prepared = prepare(&query.plan, focus).unwrap();
    let mut rollups = Vec::new();
    for strategy in &prepared.strategies {
        match strategy {
            Strategy::Preaggregated(preaggregation) => rollups.push(preaggregation),
            other => panic!("{text}: {other:?}"),
        }
    }
    assert_eq!(rollups.len(), aggregates, "{text}");
    for state in states {
        assert!(focus.serves(state), "{text}: {state:?}");
        for rollup in &rollups {
            // The cells do not read the clauses that move.
            assert!(!reads_owner(rollup.cells(), focus), "{text}");
            let direct = rows(&ctx, &query, rollup.aggregate(), state).await;
            let rolled = rows(&ctx, &query, rollup.rollup(), state).await;
            assert!(close(&direct, &rolled), "{text}:\n{direct:?}\n{rolled:?}");
        }
        // The prepared plan runs, with a chart for each chart of the direct plan.
        assert_eq!(
            rows(&ctx, &query, &query.plan, state).await.len(),
            rows(&ctx, &query, &prepared.plan, state).await.len(),
            "{text}"
        );
    }
}

/// Whether a filter of `plan` reads the clauses of the moving owner of `focus`.
fn reads_owner(plan: &LogicalPlan, focus: &Focus) -> bool {
    let mut reads = false;
    plan.apply_with_subqueries(|node| {
        if let LogicalPlan::Filter(filter) = node {
            for read in selection_reads(&filter.predicate, filter.input.schema())? {
                reads |= read.parameter == focus.parameter
                    && match &read.owners {
                        Owners::AllBut(skipped) => !skipped.contains(&focus.owner),
                        Owners::Only(owners) => owners.contains(&focus.owner),
                    };
            }
        }
        Ok(TreeNodeRecursion::Continue)
    })
    .unwrap();
    reads
}

/// The states of a point selection of the islands: no clause, one island, several, and every
/// island.
fn island_states() -> Vec<SelectionState> {
    vec![
        picked(&[]),
        picked(&["Dream"]),
        picked(&["Dream", "Torgersen"]),
        picked(&["Biscoe", "Dream", "Torgersen"]),
    ]
}

/// The states of a box along the body masses: no clause, a box, a narrow box, and a box past the
/// ends of the plot.
fn mass_states() -> Vec<SelectionState> {
    vec![
        picked(&[]),
        boxed(60.0, 220.0),
        boxed(131.0, 132.0),
        boxed(0.0, 400.0),
    ]
}

#[tokio::test]
async fn the_aggregates_of_a_mark_pre_aggregate_for_a_point_selection_and_for_a_box() {
    // Each mark has the aggregate of its rows and the count of them, which tells an empty chart.
    let marks = [
        ("mark_bar(x => species, y => COUNT(*))", 2),
        ("mark_bar(x => species, y => SUM(body_mass_g))", 2),
        ("mark_bar(x => species, y => AVG(body_mass_g))", 2),
        ("mark_bar(x => species, y => COUNT(*), fill => sex)", 2),
        ("mark_line(x => species, y => AVG(bill_length_mm))", 2),
        (
            "layer(mark_bar(x => species, y => COUNT(*)), \
             mark_symbol(x => species, y => MAX(bill_depth_mm)))",
            3,
        ),
    ];
    for (item, aggregates) in marks {
        let text = script("brush", item);
        preaggregates(&text, &islands(), &island_states(), aggregates).await;
        preaggregates(&text, &masses(), &mass_states(), aggregates).await;
    }
}

#[tokio::test]
async fn the_bars_of_each_facet_pre_aggregate() {
    let text = "DECLARE brush SELECTION;
FROM penguins
|> WHERE brush
|> AGGREGATE mark_bar(x => species, y => COUNT(*)) AS chart GROUP BY sex
|> AGGREGATE facet_wrap(chart, sex) AS chart";
    preaggregates(text, &islands(), &island_states(), 2).await;
    preaggregates(text, &masses(), &mass_states(), 2).await;
}

#[tokio::test]
async fn a_histogram_pre_aggregates_with_the_extent_of_its_rows_or_of_its_options() {
    for bin in [
        "bin(bill_length_mm, maxbins => 20)",
        "bin(bill_length_mm, extent => [30, 60], step => 2)",
    ] {
        let text = script("brush", &format!("mark_bar(x => {bin}, y => COUNT(*))"));
        preaggregates(&text, &islands(), &island_states(), 2).await;
        preaggregates(&text, &masses(), &mass_states(), 2).await;
    }
}

#[tokio::test]
async fn a_chart_of_rows_and_an_aggregate_without_states_run_their_direct_plans() {
    let ctx = pass::session();
    for (item, reason) in [
        (
            "mark_symbol(x => bill_length_mm, y => body_mass_g)",
            DirectReason::UnsupportedAggregate,
        ),
        (
            "mark_bar(x => species, y => COUNT(DISTINCT island))",
            DirectReason::UnsupportedAggregate,
        ),
    ] {
        let query = planned(&ctx, &script("brush", item)).await;
        let prepared = prepare(&query.plan, &islands()).unwrap();
        let direct = (prepared.strategies.iter())
            .any(|strategy| matches!(strategy, Strategy::Direct(found) if *found == reason));
        assert!(direct, "{item}: {:?}", prepared.strategies);
    }
}

/// The plan of the extent of each `bin` of `plan`: the subquery of its parameters.
fn extents(plan: &LogicalPlan) -> Vec<LogicalPlan> {
    let mut extents = Vec::new();
    plan.apply_with_subqueries(|node| {
        if node
            .expressions()
            .iter()
            .any(|expr| expr.to_string().contains("__bin_params"))
        {
            extents.push(node.clone());
        }
        Ok(TreeNodeRecursion::Continue)
    })
    .unwrap();
    extents
}

#[tokio::test]
async fn the_extent_of_a_bin_reads_its_rows_without_the_conditions_of_selections() {
    let ctx = pass::session();
    let histogram = "mark_bar(x => bin(bill_length_mm, maxbins => 20), y => COUNT(*))";
    // The bins of the penguins of one island, and of the penguins of every island.
    let bins = |rows: Vec<Vec<String>>| -> Vec<String> {
        let mut bins: Vec<String> = rows.into_iter().map(|row| row[0].clone()).collect();
        bins.dedup();
        bins
    };
    let binned = "FROM penguins |> WHERE island = 'Dream' \
                  |> EXTEND bin(bill_length_mm, maxbins => 20) OVER () AS b |> AGGREGATE COUNT(*) AS n GROUP BY b";
    let reference = planned(&ctx, &format!("DECLARE brush SELECTION;\n{binned}")).await;
    let dream = bins(rows(&ctx, &reference, &reference.plan, &picked(&[])).await);
    for filter in [
        "brush AND island = 'Dream'",
        "selected(brush, empty => 'none') AND island = 'Dream'",
        "NOT brush AND island = 'Dream'",
    ] {
        let query = planned(&ctx, &script(filter, histogram)).await;
        let extents = extents(&query.plan);
        assert_eq!(extents.len(), 1, "{filter}");
        // The extent reads no selection, and it reads the filter by the island.
        let text = extents[0].display_indent().to_string();
        assert!(!text.contains("selected("), "{filter}:\n{text}");
        assert!(text.contains("island"), "{filter}:\n{text}");
        // The bins of a selection of a few penguins are the bins of the island's penguins.
        let binned = format!(
            "DECLARE brush SELECTION;\nFROM penguins |> WHERE {filter} \
             |> EXTEND bin(bill_length_mm, maxbins => 20) OVER () AS b \
             |> AGGREGATE COUNT(*) AS n GROUP BY b"
        );
        let query = planned(&ctx, &binned).await;
        let state = picked(&["Dream"]);
        let found = bins(rows(&ctx, &query, &query.plan, &state).await);
        assert!(
            found.iter().all(|bin| dream.contains(bin)),
            "{filter}: {found:?}"
        );
    }
}
