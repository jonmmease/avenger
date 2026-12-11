//! The session of small plans: plans that read at most a batch of rows in one partition, as the
//! stages of a front over the events of a frame do.
//!
//! DataFusion plans each run of a plan physically, and its physical optimizer costs such a plan
//! more than the run of its operators. Most of that cost is in rules that can only make a plan
//! faster over many rows or many partitions, so the session of small plans runs without them.

use datafusion::execution::{SessionState, SessionStateBuilder};

/// The rules of DataFusion's physical optimizer that push dynamic filters between operators.
/// Any session that caches physical plans across runs must skip these rules so no operator holds
/// a dynamic filter populated by an earlier run.
pub const DYNAMIC_FILTER_RULES: [&str; 2] = ["FilterPushdown", "FilterPushdown(Post)"];

/// The rules of DataFusion's physical optimizer, by their names, that the session of small plans
/// runs without. Each one moves a projection, a filter, a limit, or a sort towards the sources,
/// answers an aggregate from the statistics of a source, or changes how many rows an operator
/// keeps or buffers. None of them is needed for a plan to run.
///
/// The session keeps every other rule, so it keeps the rules of a host and the new rules of a
/// later DataFusion. Those it keeps of DataFusion's own add the sorts and the merges that
/// operators require (`OutputRequirements`, `EnsureRequirements`), pick how a join runs
/// (`join_selection`), make one aggregate of two (`CombinePartialFinalAggregate`), use an order
/// that the rows already have (`OptimizeAggregateOrder`), let a task give way
/// (`EnsureCooperative`), and check the plan (`SanityCheckPlan`).
pub const SKIPPED_RULES: [&str; 12] = [
    "aggregate_statistics",
    "LimitedDistinctAggregation",
    "FilterPushdown",
    "WindowTopN",
    "ProjectionPushdown",
    "LimitAggregation",
    "LimitPushPastWindows",
    "HashJoinBuffering",
    "LimitPushdown",
    "TopKRepartition",
    "PushdownSort",
    "FilterPushdown(Post)",
];

/// `state` as the session of reusable plans: preserves `state`'s `target_partitions` and every
/// physical optimizer rule except [`DYNAMIC_FILTER_RULES`], so physical plans over large tables
/// in memory can still run in parallel with projection pushdown, join buffering, top-N windowing,
/// and limit pushdown while remaining safe to reset and reuse across runs.
pub fn reusable_state(state: &SessionState) -> SessionState {
    let rules = (state.physical_optimizers().iter())
        .filter(|rule| !DYNAMIC_FILTER_RULES.contains(&rule.name()))
        .cloned()
        .collect();
    SessionStateBuilder::new_from_existing(state.clone())
        .with_physical_optimizer_rules(rules)
        .build()
}

/// `state` as the session of small plans: with one partition, and with its physical optimizer
/// without the rules [`SKIPPED_RULES`].
///
/// A plan gives the same rows in both sessions, in an order that can differ where the plan
/// states none, and a `LIMIT` over rows that tie in its order can keep other rows of the tie.
pub fn small_state(state: &SessionState) -> SessionState {
    let rules = (state.physical_optimizers().iter())
        .filter(|rule| !SKIPPED_RULES.contains(&rule.name()))
        .cloned()
        .collect();
    let mut state = SessionStateBuilder::new_from_existing(state.clone())
        .with_physical_optimizer_rules(rules)
        .build();
    state.config_mut().options_mut().execution.target_partitions = 1;
    state
}

#[cfg(test)]
mod tests {
    use datafusion::prelude::SessionContext;

    use super::*;

    /// Each skipped rule is a rule of DataFusion's physical optimizer, so a rule that DataFusion
    /// renames fails here, and the session of small plans keeps the rules that plans need.
    #[test]
    fn the_session_of_small_plans_skips_rules_that_datafusion_has() {
        let state = SessionContext::new().state();
        let names = |state: &SessionState| -> Vec<String> {
            let rules = state.physical_optimizers().iter();
            rules.map(|rule| rule.name().to_string()).collect()
        };
        let all = names(&state);
        for skipped in SKIPPED_RULES {
            assert!(all.iter().any(|name| name == skipped), "{skipped}");
        }
        let small = small_state(&state);
        assert_eq!(small.config().target_partitions(), 1);
        assert_eq!(
            names(&small),
            [
                "OutputRequirements",
                "join_selection",
                "EnsureRequirements",
                "CombinePartialFinalAggregate",
                "OptimizeAggregateOrder",
                "OutputRequirements",
                "EnsureCooperative",
                "SanityCheckPlan",
            ]
        );
    }

    /// `reusable_state` keeps `target_partitions` and every physical optimizer rule except the
    /// two dynamic-filter pushdown phases.
    #[test]
    fn the_session_of_reusable_plans_keeps_partitions_and_other_rules() {
        let mut state = SessionContext::new().state();
        state.config_mut().options_mut().execution.target_partitions = 4;
        let reusable = reusable_state(&state);
        assert_eq!(reusable.config().target_partitions(), 4);
        let names: Vec<String> = reusable
            .physical_optimizers()
            .iter()
            .map(|r| r.name().to_string())
            .collect();
        for skipped in DYNAMIC_FILTER_RULES {
            assert!(!names.iter().any(|n| n == skipped), "{skipped}");
        }
        for kept in [
            "ProjectionPushdown",
            "HashJoinBuffering",
            "WindowTopN",
            "LimitPushdown",
            "PushdownSort",
        ] {
            assert!(names.iter().any(|n| n == kept), "{kept}");
        }
    }
}
