//! Mosaic-style pre-aggregation: each aggregate of a query that a moving selection filters,
//! rewritten into a **rollup** over a **cells subplan**. The cells subplan aggregates the rows into
//! states by the query's groups and a key for each dimension of the moving selection, and skips
//! the moving owner's clauses. The rollup keeps the keys that the moving clauses cover and merges
//! their states. The rewrite is exact because the moving selection's membership depends only on
//! the keys: the cell of a gridded range or a lasso, or the observed values for an exact range or set.
//!
//! The rewritten query reads the moving clauses only above each cells subplan, so a caller that
//! keeps the results of subplans computes the cells once and reruns only the rollups when the
//! selection moves. [`selection_reads`](crate::selection_reads) shows where each part of the query
//! stops reading the moving clauses, which is where the caller cuts the plan. Each
//! [`Preaggregation`] holds the aggregate that it replaces, its cells subplan, and its rollup,
//! which returns the aggregate's rows. The caller can therefore keep a rollup's result under the aggregate's key and
//! reuse it for another focus or for the direct plan. Only the rounding of floating-point
//! aggregates can differ, because the rollup adds the rows in another order.

use std::sync::Arc;

use avenger_datafusion_aggregate_state::{merge, state, Family};
use avenger_datafusion_shared::{as_shared, transform_down_shared};
use avenger_selection::SelectionState;
use datafusion::{
    common::{
        plan_err,
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        Column, Result,
    },
    logical_expr::{
        expr::{AggregateFunction, AggregateFunctionParams, ScalarFunction},
        lit,
        utils::split_conjunction_owned,
        Aggregate, Expr, ExprFunctionExt, ExprSchemable, Filter, LogicalPlan, LogicalPlanBuilder,
        Projection, ScalarUDF, Volatility,
    },
};

use crate::{
    buckets::{Bucket, Cuts},
    functions::{InKeys, KeyKind, PixelCell, SelectedFunction},
    lower::{fold_options, is_selected, Options},
};

/// The selection that is about to move: its parameter in the query, the owner whose clause
/// moves, and each dimension of the owner's selection tool. Foci are equal when their placeholders,
/// owners, and dimensions are, so a caller can reuse a prepared plan for an equal focus.
#[derive(Clone, Debug, PartialEq)]
pub struct Focus {
    /// The id of the placeholder that holds the selection's state, such as `$brush`.
    pub parameter: String,
    /// The owner whose clause moves.
    pub owner: String,
    pub dimensions: Vec<FocusDimension>,
}

pub use avenger_selection::FocusDimension;

/// Why a site runs its direct plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectReason {
    /// No aggregate reads the filter through operators of one row.
    NoAggregate,
    /// An operator between the filter and the aggregate is not a projection, a filter, an alias,
    /// or a shared node, or an expression there is volatile or reads the moving selection again.
    UnsupportedOperator,
    /// An aggregate has no aggregate-state family, or has `DISTINCT`, an aggregate `ORDER BY`, a
    /// null treatment, or grouping sets.
    UnsupportedAggregate,
    /// The call selects no row for an empty selection, `empty => 'none'`.
    EmptySelectsNone,
    /// A focused column is not a column of the aggregate's input, or a projection changes it.
    MissingKey,
    /// The filtered rows belong to the faceted owner of the moving selection, which skips only
    /// its own panel's clauses.
    FacetedOwner,
    /// The aggregate is in the input of another pre-aggregated aggregate, whose cells subplan
    /// reads it as written.
    Nested,
}

/// A query prepared for a moving selection: the query with each pre-aggregated aggregate replaced
/// by its rollup over its cells subplan, and the strategy of each `selected` call on the focused
/// selection.
#[derive(Clone, Debug)]
pub struct Prepared {
    pub plan: LogicalPlan,
    pub strategies: Vec<Strategy>,
}

/// What a query does for one `selected` call on the focused selection.
#[derive(Clone, Debug)]
pub enum Strategy {
    /// The aggregate above the call is a rollup over its cells subplan.
    Preaggregated(Preaggregation),
    /// The call skips the moving owner's clauses, so a move does not change its rows.
    Unaffected,
    /// The query runs as written, and each move filters the rows again.
    Direct(DirectReason),
}

/// The upper bound of the rows of a cells table for each group of the query's groups: the product
/// of the cell counts of the gridded keys over the range of their scales, times the distinct values
/// of `value_keys`, which the caller estimates.
#[derive(Clone, Debug, PartialEq)]
pub struct SizeBound {
    pub cells_per_group: u64,
    pub value_keys: Vec<String>,
}

/// The pre-aggregation of one aggregate: the aggregate, its cells subplan, and its rollup.
#[derive(Clone, Debug)]
pub struct Preaggregation {
    aggregate: Arc<LogicalPlan>,
    cells: Arc<LogicalPlan>,
    rollup: Arc<LogicalPlan>,
}

impl Preaggregation {
    /// The aggregate of the query that the rollup replaces, with the aggregate's input.
    pub fn aggregate(&self) -> &LogicalPlan {
        &self.aggregate
    }

    /// The cells subplan: the aggregate's input, which skips the moving owner's clauses, grouped
    /// by the aggregate's groups and the focus's keys, with a state of each aggregate. It reads
    /// the same clauses for every position of the moving clause.
    pub fn cells(&self) -> &LogicalPlan {
        &self.cells
    }

    /// The rollup over the cells subplan, which replaces the aggregate in the prepared query and
    /// returns its rows for every state that the focus serves.
    pub fn rollup(&self) -> &LogicalPlan {
        &self.rollup
    }
}

impl Focus {
    /// Whether the focus's rollups serve the selection's state `state`: the moving owner's clauses
    /// check only the focused columns, a gridded range with the focus's grid, a polygon with cells
    /// with the focus's grids of both of its columns, and a set with value keys, and the selection
    /// resolves by intersection when the owner has clauses. Every rollup of a focus serves the
    /// same states.
    pub fn serves(&self, state: &SelectionState) -> bool {
        avenger_selection::focus_serves(&self.owner, &self.dimensions, state)
    }

    /// The bound of the rows of a cells table for each group of the focus's rollups.
    pub fn size(&self) -> SizeBound {
        let mut cells_per_group: u64 = 1;
        let mut value_keys = Vec::new();
        for dimension in &self.dimensions {
            match &dimension.grid {
                Some(grid) => {
                    let cells = (grid.scale.numeric_interval_range())
                        .map(|(a, b)| ((a - b).abs() / grid.cell).ceil() as u64)
                        .unwrap_or(1);
                    cells_per_group = cells_per_group.saturating_mul(cells.max(1));
                }
                None => value_keys.push(dimension.column.clone()),
            }
        }
        SizeBound {
            cells_per_group,
            value_keys,
        }
    }
}

/// The rollup over `cells`, the cells subplan of `aggregate` with `groups` of its groups first, the
/// focused keys, and a state of each of `families`: the rows whose keys the moving clauses of the
/// selection `parameter` cover, merged by the groups, with the aggregate's schema.
fn rollup(
    aggregate: &Aggregate,
    cells: LogicalPlan,
    groups: usize,
    families: &[Family],
    parameter: Expr,
    focus: &Focus,
    cuts: Option<&Cuts>,
) -> Result<LogicalPlan> {
    let schema = cells.schema().clone();
    let column = |index: usize| Expr::Column(Column::from(schema.qualified_field(index)));
    let keys = focus.dimensions.len();
    let mut fields = Vec::new();
    for (index, dimension) in focus.dimensions.iter().enumerate() {
        fields.push(lit(dimension.column.as_str()));
        fields.push(column(groups + index));
    }
    let kinds = focus
        .dimensions
        .iter()
        .map(|d| {
            let kind = if let Some(cuts) = cuts {
                KeyKind::Bucket(cuts.clone())
            } else if let Some(grid) = &d.grid {
                KeyKind::Pixel(grid.fingerprint())
            } else {
                KeyKind::Value
            };
            (d.column.clone(), kind)
        })
        .collect();
    let in_keys = Arc::new(ScalarUDF::from(InKeys::new(kinds))).call(vec![
        parameter,
        lit(focus.owner.as_str()),
        datafusion::functions::core::expr_fn::named_struct(fields),
    ]);
    let group_exprs: Vec<Expr> = (0..groups).map(column).collect();
    let merges: Vec<Expr> = (families.iter().enumerate())
        .map(|(index, family)| {
            merge(*family, column(groups + keys + index)).alias(format!("__merge_{index}"))
        })
        .collect();
    let merged = LogicalPlanBuilder::from(cells)
        .filter(in_keys)?
        .aggregate(group_exprs, merges)?
        .build()?;
    let outputs = (0..groups + families.len())
        .map(|index| Expr::Column(Column::from(merged.schema().qualified_field(index))));
    let mut exprs = Vec::new();
    for (expr, (qualifier, field)) in outputs.zip(aggregate.schema.iter()) {
        if &expr.get_type(merged.schema())? != field.data_type() {
            return plan_err!(
                "the rollup's {} is not of the type {}",
                field.name(),
                field.data_type()
            );
        }
        exprs.push(expr.alias_qualified(qualifier.cloned(), field.name()));
    }
    Ok(LogicalPlan::Projection(Projection::try_new_with_schema(
        exprs,
        Arc::new(merged),
        aggregate.schema.clone(),
    )?))
}

/// `plan`, an unoptimized plan whose selection state is the placeholder of the focus, prepared
/// for the focused selection's moves: each aggregate that a `selected` call on the selection
/// qualifies for is replaced by its rollup over its cells subplan, and each call on the selection
/// has a strategy. Bind the prepared plan's selections before optimizing it, and cut the plan at
/// each cells subplan before the optimizer moves the rollup's filter into it.
pub fn prepare(plan: &LogicalPlan, focus: &Focus) -> Result<Prepared> {
    prepare_with_cuts(plan, focus, None)
}

/// Prepare a single-column comparison summary. Check Cuts::serves on
/// each use, including cache hits, before selecting this variant.
pub fn prepare_with_cuts(
    plan: &LogicalPlan,
    focus: &Focus,
    cuts: Option<&Cuts>,
) -> Result<Prepared> {
    for (i, dim) in focus.dimensions.iter().enumerate() {
        if focus.dimensions[..i].iter().any(|d| d.column == dim.column) {
            return plan_err!("repeated focus column {}", dim.column);
        }
    }
    let mut sites: Vec<LogicalPlan> = Vec::new();
    plan.apply_with_subqueries(|node| {
        if let LogicalPlan::Filter(filter) = node {
            if moving_call(&filter.predicate, focus).is_some() {
                sites.push(node.clone());
            }
        }
        Ok(TreeNodeRecursion::Continue)
    })?;
    let mut strategies = Vec::new();
    let mut reached = Vec::new();
    plan.apply_with_subqueries(|node| {
        if let LogicalPlan::Aggregate(aggregate) = node {
            if let Some((filter, strategy)) = analyze(aggregate, focus, cuts)? {
                reached.push(filter);
                strategies.push(strategy);
            }
        }
        Ok(TreeNodeRecursion::Continue)
    })?;
    for site in sites {
        if !reached.iter().any(|filter| same(filter, &site)) {
            strategies.push(match unaffected(&site, focus)? {
                true => Strategy::Unaffected,
                false => Strategy::Direct(DirectReason::NoAggregate),
            });
        }
    }
    let rollups: Vec<(usize, &Preaggregation)> = (strategies.iter().enumerate())
        .filter_map(|(index, strategy)| match strategy {
            Strategy::Preaggregated(preaggregation) => Some((index, preaggregation)),
            _ => None,
        })
        .collect();
    // Replace each aggregate from the top, so an aggregate in the input of another one's cells
    // subplan keeps its direct plan.
    let mut applied = vec![false; rollups.len()];
    let plan = plan.clone().transform_down_with_subqueries(|node| {
        let mut replacement = None;
        for (index, (_, preaggregation)) in rollups.iter().enumerate() {
            if same(&preaggregation.aggregate, &node) {
                applied[index] = true;
                replacement.get_or_insert_with(|| preaggregation.rollup.as_ref().clone());
            }
        }
        Ok(match replacement {
            Some(rollup) => Transformed::new(rollup, true, TreeNodeRecursion::Jump),
            None => Transformed::no(node),
        })
    })?;
    let nested: Vec<usize> = (rollups.iter().zip(applied))
        .filter(|(_, applied)| !applied)
        .map(|((index, _), _)| *index)
        .collect();
    for index in nested {
        strategies[index] = Strategy::Direct(DirectReason::Nested);
    }
    Ok(Prepared {
        plan: plan.data,
        strategies,
    })
}

/// Whether `a` and `b` are the same subplan: equal plans that scan the same providers. A plan's
/// equality compares a scan by its table's name and not its provider, so plans over different
/// providers that share a name are equal.
fn same(a: &LogicalPlan, b: &LogicalPlan) -> bool {
    a == b && providers(a) == providers(b)
}

/// The addresses of the providers that `plan` scans, in the order of its scans.
fn providers(plan: &LogicalPlan) -> Vec<usize> {
    let mut providers = Vec::new();
    let _ = plan.apply_with_subqueries(|node| {
        if let LogicalPlan::TableScan(scan) = node {
            if let Ok(provider) = datafusion::datasource::source_as_provider(&scan.source) {
                providers.push(Arc::as_ptr(&provider) as *const () as usize);
            }
        }
        Ok(TreeNodeRecursion::Continue)
    });
    providers
}

/// The arguments of the `selected` call on the focused selection in `predicate`, if any.
fn moving_call<'a>(predicate: &'a Expr, focus: &Focus) -> Option<&'a [Expr]> {
    let mut found = None;
    predicate
        .apply(|expr| {
            if let Expr::ScalarFunction(ScalarFunction { func, args }) = expr {
                if is_selected(func)
                    && matches!(args.first(), Some(Expr::Placeholder(p)) if p.id == focus.parameter)
                {
                    found = Some(args.as_slice());
                    return Ok(TreeNodeRecursion::Stop);
                }
            }
            Ok(TreeNodeRecursion::Continue)
        })
        .expect("the walk does not fail");
    found
}

/// Whether `expr` reads the focus's placeholder.
fn reads_focus(expr: &Expr, focus: &Focus) -> bool {
    let mut reads = false;
    expr.apply(|expr| {
        if matches!(expr, Expr::Placeholder(p) if p.id == focus.parameter) {
            reads = true;
            return Ok(TreeNodeRecursion::Stop);
        }
        Ok(TreeNodeRecursion::Continue)
    })
    .expect("the walk does not fail");
    reads
}

/// Whether `expr` is the same for every evaluation and every position of the moving clauses. A
/// scalar subquery is, when it reads no column of the query outside it, computes nothing
/// volatile, and does not read the focused selection, such as the extent of a `bin`, which reads
/// its rows without the conditions of selections.
fn immutable(expr: &Expr, focus: &Focus) -> bool {
    let mut immutable = true;
    expr.apply(|expr| {
        let volatile = match expr {
            Expr::ScalarFunction(ScalarFunction { func, .. }) => {
                func.signature().volatility != Volatility::Immutable
            }
            Expr::ScalarSubquery(subquery) => {
                !subquery.outer_ref_columns.is_empty() || !still(&subquery.subquery, focus)
            }
            Expr::Exists(_) | Expr::InSubquery(_) => true,
            Expr::WindowFunction(_) | Expr::AggregateFunction(_) => true,
            _ => false,
        };
        if volatile {
            immutable = false;
            return Ok(TreeNodeRecursion::Stop);
        }
        Ok(TreeNodeRecursion::Continue)
    })
    .expect("the walk does not fail");
    immutable
}

/// Whether the plan of a subquery gives the same rows for every evaluation and every position of
/// the moving clauses: no expression of its operators is volatile or reads the focused selection.
fn still(plan: &LogicalPlan, focus: &Focus) -> bool {
    let mut still = true;
    plan.apply_with_subqueries(|node| {
        for expr in node.expressions() {
            let mut fixed = true;
            expr.apply(|expr| {
                let moves = match expr {
                    Expr::ScalarFunction(ScalarFunction { func, .. }) => {
                        func.signature().volatility != Volatility::Immutable
                    }
                    Expr::AggregateFunction(AggregateFunction { func, .. }) => {
                        func.signature().volatility != Volatility::Immutable
                    }
                    Expr::Placeholder(placeholder) => placeholder.id == focus.parameter,
                    _ => false,
                };
                if moves {
                    fixed = false;
                    return Ok(TreeNodeRecursion::Stop);
                }
                Ok(TreeNodeRecursion::Continue)
            })?;
            if !fixed {
                still = false;
                return Ok(TreeNodeRecursion::Stop);
            }
        }
        Ok(TreeNodeRecursion::Continue)
    })
    .expect("the walk does not fail");
    still
}

/// The options of the `selected` call of the site `filter`.
fn site_options(filter: &Filter, focus: &Focus) -> Result<Options> {
    let args = moving_call(&filter.predicate, focus).expect("a site has a call");
    Options::parse(&fold_options(args, filter.input.schema())?)
}

/// Whether the call of the site `site` skips the moving owner's clauses: it excludes its own
/// owner, the moving owner, which is not faceted, or it lists the owner in `without`.
fn unaffected(site: &LogicalPlan, focus: &Focus) -> Result<bool> {
    let LogicalPlan::Filter(filter) = site else {
        return Ok(false);
    };
    let options = site_options(filter, focus)?.selected;
    let own = options.exclude_own.contains(&focus.owner) && !options.faceted;
    let skipped = options
        .without
        .iter()
        .any(|excluded| avenger_selection::owner_matches(excluded, &focus.owner));
    Ok(own || skipped)
}

/// The aggregate-state family of an aggregate function's name.
fn family(name: &str, aliases: &[String]) -> Option<Family> {
    (Family::ALL.into_iter())
        .find(|family| name == family.name() || aliases.iter().any(|a| a == family.name()))
}

/// The site under `aggregate` and its strategy, or `None` when the aggregate reads no site through
/// operators of one row.
fn analyze(
    aggregate: &Aggregate,
    focus: &Focus,
    cuts: Option<&Cuts>,
) -> Result<Option<(LogicalPlan, Strategy)>> {
    // Walk down from the aggregate through operators of one row to the site.
    let mut between: Vec<&LogicalPlan> = Vec::new();
    let mut input = aggregate.input.as_ref();
    let filter = loop {
        match input {
            LogicalPlan::Filter(filter) if moving_call(&filter.predicate, focus).is_some() => {
                break filter;
            }
            LogicalPlan::Filter(Filter { input: next, .. })
            | LogicalPlan::Projection(Projection { input: next, .. })
            | LogicalPlan::SubqueryAlias(datafusion::logical_expr::SubqueryAlias {
                input: next,
                ..
            }) => {
                between.push(input);
                input = next.as_ref();
            }
            // A shared node gives the rows of its input, so the aggregate reads the site through
            // it.
            other => match as_shared(other) {
                Some(node) => input = &node.input,
                None => return Ok(None),
            },
        }
    };
    let site = LogicalPlan::Filter(filter.clone());
    let direct = |reason| Ok(Some((site.clone(), Strategy::Direct(reason))));
    let options = site_options(filter, focus)?.selected;
    if options.exclude_own.contains(&focus.owner) {
        return Ok(Some((
            site.clone(),
            if options.faceted {
                Strategy::Direct(DirectReason::FacetedOwner)
            } else {
                Strategy::Unaffected
            },
        )));
    }
    if options
        .without
        .iter()
        .any(|excluded| avenger_selection::owner_matches(excluded, &focus.owner))
    {
        return Ok(Some((site, Strategy::Unaffected)));
    }
    if options.empty_selects_none {
        return direct(DirectReason::EmptySelectsNone);
    }

    // Only the site's call reads the moving selection, and the operators between are immutable.
    // The call is a condition of its own: the rollup keeps the cells that the moving clauses
    // cover, which a `NOT` or an `OR` over the call does not mean.
    let others = split_conjunction_owned(filter.predicate.clone());
    let is_call = |part: &Expr| {
        matches!(part, Expr::ScalarFunction(ScalarFunction { func, .. }) if is_selected(func))
            && moving_call(part, focus).is_some()
    };
    if others
        .iter()
        .filter(|part| reads_focus(part, focus))
        .count()
        != 1
        || others
            .iter()
            .any(|part| reads_focus(part, focus) && !is_call(part))
    {
        return direct(DirectReason::UnsupportedOperator);
    }
    if others.iter().any(|part| !immutable(part, focus)) {
        return direct(DirectReason::UnsupportedOperator);
    }
    for operator in &between {
        if operator
            .expressions()
            .iter()
            .any(|expr| !immutable(expr, focus) || reads_focus(expr, focus))
        {
            return direct(DirectReason::UnsupportedOperator);
        }
    }

    // Each aggregate has a family, and the groups are plain.
    // The groups hold still while the selection moves: the cells keep them. The bins of a
    // histogram whose extent follows the selection do not.
    if aggregate.group_expr.iter().any(|expr| {
        matches!(expr, Expr::GroupingSet(_)) || reads_focus(expr, focus) || !immutable(expr, focus)
    }) {
        return direct(DirectReason::UnsupportedAggregate);
    }
    let mut families = Vec::new();
    let mut states = Vec::new();
    for (index, expr) in aggregate.aggr_expr.iter().enumerate() {
        // An aggregate under each of its aliases, as the count of a mark's rows has two.
        let mut inner = expr;
        while let Expr::Alias(alias) = inner {
            inner = alias.expr.as_ref();
        }
        let Expr::AggregateFunction(AggregateFunction {
            func,
            params:
                AggregateFunctionParams {
                    args,
                    distinct,
                    filter: condition,
                    order_by,
                    null_treatment,
                },
        }) = inner
        else {
            return direct(DirectReason::UnsupportedAggregate);
        };
        let (Some(family), [arg]) = (family(func.name(), func.aliases()), args.as_slice()) else {
            return direct(DirectReason::UnsupportedAggregate);
        };
        if *distinct
            || !order_by.is_empty()
            || null_treatment.is_some()
            || reads_focus(inner, focus)
            || !immutable(arg, focus)
            || condition
                .as_ref()
                .is_some_and(|condition| !immutable(condition, focus))
        {
            return direct(DirectReason::UnsupportedAggregate);
        }
        let mut stated = state(family, arg.clone());
        if let Some(condition) = condition {
            stated = stated.filter(condition.as_ref().clone()).build()?;
        }
        families.push(family);
        states.push(stated.alias(format!("__state_{index}")));
    }

    // The keys: each focused column, unchanged from the site to the aggregate.
    let input_schema = aggregate.input.schema();
    let mut keys = Vec::new();
    for (index, dimension) in focus.dimensions.iter().enumerate() {
        let Ok((qualifier, field)) =
            input_schema.qualified_field_with_unqualified_name(&dimension.column)
        else {
            return direct(DirectReason::MissingKey);
        };
        let passes = between.iter().all(|operator| match operator {
            LogicalPlan::Projection(projection) => projection.expr.iter().any(|expr| {
                let expr = match expr {
                    Expr::Alias(alias) if alias.name == dimension.column => alias.expr.as_ref(),
                    other => other,
                };
                matches!(expr, Expr::Column(column) if column.name == dimension.column)
            }),
            _ => true,
        });
        if !passes {
            return direct(DirectReason::MissingKey);
        }
        let column = Expr::Column(Column::new(qualifier.cloned(), field.name()));
        let key = match &dimension.grid {
            _ if cuts.is_some() && (focus.dimensions.len() != 1 || dimension.grid.is_some()) => {
                return direct(DirectReason::MissingKey)
            }
            None if cuts.is_some() => {
                let cuts = cuts.expect("checked");
                if !cuts.supports(field.data_type()) {
                    return direct(DirectReason::MissingKey);
                }
                ScalarUDF::from(Bucket::new(cuts.clone(), field.data_type().clone()))
                    .call(vec![column])
            }
            Some(grid) => ScalarUDF::from(PixelCell::new(grid.clone())).call(vec![column]),
            None => column,
        };
        keys.push(key.alias(format!("__key_{index}")));
    }

    // The cells plan: the site's call skips the moving owner, and the aggregate groups by the keys
    // as well and keeps states.
    let parameter = moving_call(&filter.predicate, focus).expect("a site has a call")[0].clone();
    let mut fixed_selection = SelectedFunction::new();
    fixed_selection.moving = Some(focus.owner.clone());
    let fixed_selection = Arc::new(ScalarUDF::from(fixed_selection));
    let predicate = filter.predicate.clone().transform(|expr| match &expr {
        Expr::ScalarFunction(ScalarFunction { func, args: old })
            if is_selected(func)
                && matches!(old.first(), Some(Expr::Placeholder(p)) if p.id == focus.parameter) =>
        {
            Ok(Transformed::yes(Expr::ScalarFunction(ScalarFunction {
                func: fixed_selection.clone(),
                args: old.clone(),
            })))
        }
        _ => Ok(Transformed::no(expr)),
    })?;
    let fixed = LogicalPlan::Filter(Filter::try_new(predicate.data, filter.input.clone())?);
    // A shared node between the aggregate and the site is made again over the site that skips
    // the moving owner, so the cells of each aggregate that reads one shared input read one node.
    let input = transform_down_shared(aggregate.input.as_ref().clone(), &mut |node| {
        if same(&node, &site) {
            Ok(Transformed::new(
                fixed.clone(),
                true,
                TreeNodeRecursion::Jump,
            ))
        } else {
            Ok(Transformed::no(node))
        }
    })?
    .data;
    let groups: Vec<Expr> = (aggregate.group_expr.iter().cloned()).chain(keys).collect();
    let cells = LogicalPlanBuilder::from(input)
        .aggregate(groups, states)?
        .build()?;

    // The rollup must have the aggregate's types.
    let groups = aggregate.group_expr.len();
    let Ok(rollup) = rollup(
        aggregate,
        cells.clone(),
        groups,
        &families,
        parameter,
        focus,
        cuts,
    ) else {
        return direct(DirectReason::UnsupportedAggregate);
    };
    let preaggregation = Preaggregation {
        aggregate: Arc::new(LogicalPlan::Aggregate(aggregate.clone())),
        cells: Arc::new(cells),
        rollup: Arc::new(rollup),
    };
    Ok(Some((site, Strategy::Preaggregated(preaggregation))))
}
