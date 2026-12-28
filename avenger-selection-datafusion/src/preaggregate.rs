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

use avenger_datafusion_aggregate_state::{Family, merge, state};
use avenger_datafusion_shared::as_shared;
use avenger_selection::SelectionState;
use datafusion::{
    common::{
        Column, DFSchema, Result, plan_err,
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
    },
    logical_expr::{
        Aggregate, Expr, ExprFunctionExt, ExprSchemable, Filter, LogicalPlan, LogicalPlanBuilder,
        Projection, ScalarUDF, SubqueryAlias, Volatility,
        expr::{AggregateFunction, AggregateFunctionParams, ScalarFunction},
        lit,
        utils::{conjunction, split_conjunction_owned},
    },
};

use crate::{
    functions::{InKeys, KeyKind, PixelCell, SelectedFunction},
    lower::{Options, fold_options, is_selected, selected_function},
    selection_reads,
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
    /// A focused column is not a column of the selection site's input, or is modified before an
    /// affected expression reads it.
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
    /// Every rollup of a focus serves the same states. See [`avenger_selection::focus_serves`]
    /// for the requirements on the selection and the moving owner's clauses.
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
/// focused keys, and a state of each of `families`: when `filter_rollup` is true, keeps only cells
/// matching the moving clauses of `parameter` before merging; otherwise keeps every group and
/// filters only the `merge` calls whose `lifted` entry is true.
#[allow(clippy::too_many_arguments)]
fn rollup(
    aggregate: &Aggregate,
    cells: LogicalPlan,
    groups: usize,
    families: &[Family],
    lifted: &[bool],
    filter_rollup: bool,
    parameter: Expr,
    focus: &Focus,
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
            let kind = if let Some(grid) = &d.grid {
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
    let merges: Vec<Expr> = families
        .iter()
        .enumerate()
        .map(|(index, family)| {
            let mut merged = merge(*family, column(groups + keys + index));
            if !filter_rollup && lifted[index] {
                merged = merged.filter(in_keys.clone()).build()?;
            }
            Ok(merged.alias(format!("__merge_{index}")))
        })
        .collect::<Result<Vec<_>>>()?;
    let builder = LogicalPlanBuilder::from(cells);
    let builder = if filter_rollup {
        builder.filter(in_keys)?
    } else {
        builder
    };
    let merged = builder.aggregate(group_exprs, merges)?.build()?;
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
            if let Some((sites, strategy)) = analyze(aggregate, focus)? {
                reached.extend(sites);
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

/// Classification of a single `selected($focus, ...)` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallStatus {
    Liftable,
    Unaffected,
    Disqualified(DirectReason),
}

/// Classification of a predicate or projection expression against `focus`.
#[derive(Clone, Debug)]
enum PredicateClass {
    /// No conjunct reads `$focus`, and every conjunct is immutable.
    None,
    /// Every `$focus` read skips `focus.owner`, and every conjunct is immutable.
    Unaffected,
    /// Exactly one conjunct reads `$focus`, and it is a bare liftable `selected($focus, ...)` call.
    Liftable { parameter: Expr },
    /// Cannot be pre-aggregated.
    Disqualified(DirectReason),
}

fn is_bare_moving_call<'a>(expr: &'a Expr, focus: &Focus) -> Option<&'a [Expr]> {
    match expr {
        Expr::ScalarFunction(ScalarFunction { func, args })
            if is_selected(func)
                && matches!(args.first(), Some(Expr::Placeholder(p)) if p.id == focus.parameter) =>
        {
            Some(args.as_slice())
        }
        _ => None,
    }
}

fn selected_call_status(args: &[Expr], schema: &DFSchema, focus: &Focus) -> Result<CallStatus> {
    let options = Options::parse(&fold_options(args, schema)?)?.selected;
    if options.exclude_own.contains(&focus.owner) {
        return Ok(if options.faceted {
            CallStatus::Disqualified(DirectReason::FacetedOwner)
        } else {
            CallStatus::Unaffected
        });
    }
    if options
        .without
        .iter()
        .any(|excluded| avenger_selection::owner_matches(excluded, &focus.owner))
    {
        return Ok(CallStatus::Unaffected);
    }
    if options.empty_selects_none {
        return Ok(CallStatus::Disqualified(DirectReason::EmptySelectsNone));
    }
    Ok(CallStatus::Liftable)
}

fn classify_focus_predicate(
    predicate: &Expr,
    schema: &DFSchema,
    focus: &Focus,
    bad_reason: DirectReason,
) -> Result<PredicateClass> {
    let conjuncts = split_conjunction_owned(predicate.clone());
    let mut focus_count = 0usize;
    let mut liftable_param: Option<Expr> = None;
    let mut unaffected_count = 0usize;
    for part in conjuncts {
        if !reads_focus(&part, focus) {
            if !immutable(&part, focus) {
                return Ok(PredicateClass::Disqualified(bad_reason));
            }
            continue;
        }
        focus_count += 1;
        let Some(args) = is_bare_moving_call(&part, focus) else {
            return Ok(PredicateClass::Disqualified(bad_reason));
        };
        match selected_call_status(args, schema, focus)? {
            CallStatus::Liftable => liftable_param = Some(args[0].clone()),
            CallStatus::Unaffected => unaffected_count += 1,
            CallStatus::Disqualified(reason) => return Ok(PredicateClass::Disqualified(reason)),
        }
    }
    match (focus_count, liftable_param) {
        (0, _) => Ok(PredicateClass::None),
        (1, Some(parameter)) => Ok(PredicateClass::Liftable { parameter }),
        (n, None) if n == unaffected_count => Ok(PredicateClass::Unaffected),
        _ => Ok(PredicateClass::Disqualified(bad_reason)),
    }
}

/// Rewrites every liftable `selected($focus, ...)` call in `expr` to skip `focus.owner`.
fn rewrite_moving_selected(expr: Expr, focus: &Focus) -> Result<Expr> {
    let mut fixed_selection = SelectedFunction::new();
    fixed_selection.moving = Some(focus.owner.clone());
    let fixed_selection = Arc::new(ScalarUDF::from(fixed_selection));
    Ok(expr
        .transform(|node| match &node {
            Expr::ScalarFunction(ScalarFunction { func, args })
                if is_selected(func)
                    && matches!(args.first(), Some(Expr::Placeholder(p)) if p.id == focus.parameter) =>
            {
                if selected_function(func).is_some_and(|s| s.moving.as_deref() == Some(&focus.owner))
                {
                    return Ok(Transformed::no(node));
                }
                Ok(Transformed::yes(Expr::ScalarFunction(ScalarFunction {
                    func: fixed_selection.clone(),
                    args: args.clone(),
                })))
            }
            _ => Ok(Transformed::no(node)),
        })?
        .data)
}

/// Whether any operator expression in `plan` (including subqueries) still reads `focus.owner`.
fn plan_reads_moving_owner(plan: &LogicalPlan, focus: &Focus) -> Result<bool> {
    let mut reads = false;
    plan.apply_with_subqueries(|node| {
        let schema = match node {
            LogicalPlan::TableScan(scan) => scan.projected_schema.as_ref().clone(),
            _ => datafusion::logical_expr::utils::merge_schema(&node.inputs()),
        };
        for expr in node.expressions() {
            for read in selection_reads(&expr, &schema)? {
                if read.parameter == focus.parameter && read.owners.reads(&focus.owner) {
                    reads = true;
                    return Ok(TreeNodeRecursion::Stop);
                }
            }
        }
        Ok(TreeNodeRecursion::Continue)
    })?;
    Ok(reads)
}

/// Whether `expr` references any column whose schema index satisfies `is_flagged`.
fn expr_uses_flagged_col(
    expr: &Expr,
    schema: &DFSchema,
    is_flagged: impl Fn(usize) -> bool,
) -> bool {
    let mut found = false;
    let _ = expr.apply(|node| {
        if let Expr::Column(col) = node {
            if let Some(idx) = schema.maybe_index_of_column(col) {
                if is_flagged(idx) {
                    found = true;
                    return Ok(TreeNodeRecursion::Stop);
                }
            }
        }
        Ok(TreeNodeRecursion::Continue)
    });
    found
}

/// If `expr` is a bare column reference belonging to `origin`, return its lifted projection index.
fn bare_origin_of(expr: &Expr, schema: &DFSchema, origins: &[Option<usize>]) -> Option<usize> {
    match expr {
        Expr::Column(col) => {
            let idx = schema.maybe_index_of_column(col)?;
            origins.get(idx).copied().flatten()
        }
        _ => None,
    }
}

/// Pick a hygienic column name for a carried focus dimension that does not collide with `schemas`.
fn carried_col_name(dim_idx: usize, schemas: &[&DFSchema]) -> String {
    let base = format!("__focus_col_{dim_idx}");
    let taken = |name: &str| {
        schemas
            .iter()
            .any(|s| s.iter().any(|(_, field)| field.name() == name))
    };
    if !taken(&base) {
        return base;
    }
    let mut suffix = 0usize;
    loop {
        let candidate = format!("{base}_{suffix}");
        if !taken(&candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

/// A lifted expression inside an intermediate `Projection` (`chain[step_idx]`).
#[derive(Clone, Debug)]
struct LiftedProj {
    step_idx: usize,
    expr_idx: usize,
    used: bool,
}

/// A carried focus column injected at `start_step` (inclusive) and threaded up to `aggregate.input`.
#[derive(Clone, Debug)]
struct CarryColumn {
    start_step: usize,
    source_col: Column,
    hygienic_name: String,
}

/// The site under `aggregate` and its strategy, or `None` when neither an upstream filter nor an
/// aggregate filter reads the focused selection.
fn analyze(aggregate: &Aggregate, focus: &Focus) -> Result<Option<(Vec<LogicalPlan>, Strategy)>> {
    // Collect the single-row chain above `base` (stored top-to-bottom from `aggregate.input`, then
    // reversed to bottom-to-top before analysis).
    let mut chain: Vec<LogicalPlan> = Vec::new();
    let mut upstream_filter: Option<Filter> = None;
    let mut unaffected_filter_sites: Vec<LogicalPlan> = Vec::new();
    let mut cur = aggregate.input.as_ref();
    loop {
        match cur {
            LogicalPlan::Filter(filter) if moving_call(&filter.predicate, focus).is_some() => {
                match classify_focus_predicate(
                    &filter.predicate,
                    filter.input.schema(),
                    focus,
                    DirectReason::UnsupportedOperator,
                )? {
                    PredicateClass::Unaffected => {
                        unaffected_filter_sites.push(cur.clone());
                        chain.push(cur.clone());
                        cur = filter.input.as_ref();
                    }
                    _ => {
                        upstream_filter = Some(filter.clone());
                        break;
                    }
                }
            }
            LogicalPlan::Filter(Filter { input: next, .. })
            | LogicalPlan::Projection(Projection { input: next, .. })
            | LogicalPlan::SubqueryAlias(SubqueryAlias { input: next, .. }) => {
                chain.push(cur.clone());
                cur = next.as_ref();
            }
            other => match as_shared(other) {
                Some(node) => {
                    chain.push(other.clone());
                    cur = &node.input;
                }
                None => break,
            },
        }
    }
    chain.reverse(); // Now bottom-to-top: chain[0] is lowest, chain.last() is aggregate.input.

    let upstream_site = upstream_filter
        .as_ref()
        .map(|f| LogicalPlan::Filter(f.clone()));
    let all_sites = |upstream: &Option<LogicalPlan>| {
        let mut sites = unaffected_filter_sites.clone();
        if let Some(site) = upstream {
            sites.push(site.clone());
        }
        sites
    };
    let direct_at =
        |site: Option<LogicalPlan>, reason| Ok(Some((all_sites(&site), Strategy::Direct(reason))));

    // Classify upstream filter, if one stopped the walk.
    let mut parameter: Option<Expr> = None;
    let has_lifted_upstream = if let Some(filter) = &upstream_filter {
        match classify_focus_predicate(
            &filter.predicate,
            filter.input.schema(),
            focus,
            DirectReason::UnsupportedOperator,
        )? {
            PredicateClass::Liftable { parameter: param } => {
                parameter = Some(param);
                true
            }
            PredicateClass::Disqualified(reason) => return direct_at(upstream_site, reason),
            PredicateClass::Unaffected | PredicateClass::None => false,
        }
    } else {
        false
    };

    // Walk `chain` bottom-to-top to trace `Projection`-aliased `$focus` filter columns and check
    // immutability of intermediate expressions.
    let base_schema = match &upstream_filter {
        Some(f) => f.input.schema(),
        None => chain
            .first()
            .and_then(|step| step.inputs().into_iter().next())
            .map_or_else(|| aggregate.input.schema(), |p| p.schema()),
    };
    let mut origins: Vec<Option<usize>> = vec![None; base_schema.fields().len()];
    let mut lifted_projs: Vec<LiftedProj> = Vec::new();
    let mut has_lifted_proj_filter = false;
    let mut has_unaffected_other = false;

    for (step_idx, step) in chain.iter().enumerate() {
        match step {
            LogicalPlan::Filter(filter) => {
                if expr_uses_flagged_col(&filter.predicate, filter.input.schema(), |idx| {
                    origins.get(idx).copied().flatten().is_some()
                }) {
                    if has_lifted_upstream || has_lifted_proj_filter {
                        return direct_at(upstream_site, DirectReason::UnsupportedOperator);
                    }
                    let conjuncts = split_conjunction_owned(filter.predicate.clone());
                    let mut proj_focus_count = 0usize;
                    let mut lifted_idx = None;
                    for part in conjuncts {
                        if reads_focus(&part, focus) {
                            return direct_at(upstream_site, DirectReason::UnsupportedOperator);
                        }
                        if expr_uses_flagged_col(&part, filter.input.schema(), |idx| {
                            origins.get(idx).copied().flatten().is_some()
                        }) {
                            proj_focus_count += 1;
                            let Some(lp_idx) =
                                bare_origin_of(&part, filter.input.schema(), &origins)
                            else {
                                return direct_at(upstream_site, DirectReason::UnsupportedOperator);
                            };
                            lifted_idx = Some(lp_idx);
                            continue;
                        }
                        if !immutable(&part, focus) {
                            return direct_at(upstream_site, DirectReason::UnsupportedOperator);
                        }
                    }
                    if proj_focus_count == 1 {
                        if let Some(lp_idx) = lifted_idx {
                            lifted_projs[lp_idx].used = true;
                            has_lifted_proj_filter = true;
                            continue;
                        }
                    }
                    return direct_at(upstream_site, DirectReason::UnsupportedOperator);
                }
                if reads_focus(&filter.predicate, focus) {
                    // Only reached for `Unaffected` filter sites recorded during the walk.
                    continue;
                }
                if !immutable(&filter.predicate, focus) {
                    return direct_at(upstream_site, DirectReason::UnsupportedOperator);
                }
            }
            LogicalPlan::Projection(projection) => {
                let in_schema = projection.input.schema();
                let mut next_origins = Vec::with_capacity(projection.expr.len());
                for (expr_idx, expr) in projection.expr.iter().enumerate() {
                    let inner = match expr {
                        Expr::Alias(alias) => alias.expr.as_ref(),
                        other => other,
                    };
                    if let Expr::Column(col) = inner {
                        let carried = in_schema
                            .maybe_index_of_column(col)
                            .and_then(|idx| origins.get(idx).copied().flatten());
                        next_origins.push(carried);
                        continue;
                    }
                    if reads_focus(inner, focus) {
                        if expr_uses_flagged_col(inner, in_schema, |idx| {
                            origins.get(idx).copied().flatten().is_some()
                        }) {
                            return direct_at(upstream_site, DirectReason::UnsupportedAggregate);
                        }
                        match classify_focus_predicate(
                            inner,
                            in_schema,
                            focus,
                            DirectReason::UnsupportedAggregate,
                        )? {
                            PredicateClass::Liftable { parameter: param } => {
                                if parameter.is_none() {
                                    parameter = Some(param.clone());
                                }
                                let lp_idx = lifted_projs.len();
                                lifted_projs.push(LiftedProj {
                                    step_idx,
                                    expr_idx,
                                    used: false,
                                });
                                next_origins.push(Some(lp_idx));
                            }
                            PredicateClass::Unaffected => {
                                has_unaffected_other = true;
                                next_origins.push(None);
                            }
                            PredicateClass::Disqualified(reason) => {
                                return direct_at(upstream_site, reason);
                            }
                            PredicateClass::None => next_origins.push(None),
                        }
                        continue;
                    }
                    if expr_uses_flagged_col(inner, in_schema, |idx| {
                        origins.get(idx).copied().flatten().is_some()
                    }) {
                        return direct_at(upstream_site, DirectReason::UnsupportedAggregate);
                    }
                    if !immutable(inner, focus) {
                        return direct_at(upstream_site, DirectReason::UnsupportedOperator);
                    }
                    next_origins.push(None);
                }
                origins = next_origins;
            }
            LogicalPlan::SubqueryAlias(_) => {}
            other if as_shared(other).is_some() => {}
            _ => unreachable!("chain contains only single-row operators"),
        }
    }

    // Wait: if the aggregate has no eligible upstream site, no lifted projection, and no focus read
    // in its own expressions, bail early before checking aggregate families/groups.
    let agg_reads_focus = aggregate.group_expr.iter().any(|e| reads_focus(e, focus))
        || aggregate.aggr_expr.iter().any(|e| reads_focus(e, focus));
    let agg_uses_proj_focus = aggregate.group_expr.iter().any(|e| {
        expr_uses_flagged_col(e, aggregate.input.schema(), |idx| {
            origins.get(idx).copied().flatten().is_some()
        })
    }) || aggregate.aggr_expr.iter().any(|e| {
        expr_uses_flagged_col(e, aggregate.input.schema(), |idx| {
            origins.get(idx).copied().flatten().is_some()
        })
    });
    if !has_lifted_upstream && !has_lifted_proj_filter && !agg_reads_focus && !agg_uses_proj_focus {
        if has_unaffected_other || !unaffected_filter_sites.is_empty() {
            return Ok(Some((all_sites(&None), Strategy::Unaffected)));
        }
        return Ok(None);
    }

    // Each group expression must be plain, immutable, and independent of `$focus`.
    let input_schema = aggregate.input.schema();
    if aggregate.group_expr.iter().any(|expr| {
        matches!(expr, Expr::GroupingSet(_))
            || reads_focus(expr, focus)
            || !immutable(expr, focus)
            || expr_uses_flagged_col(expr, input_schema, |idx| {
                origins.get(idx).copied().flatten().is_some()
            })
    }) {
        return direct_at(upstream_site, DirectReason::UnsupportedAggregate);
    }

    let mut families = Vec::new();
    let mut states = Vec::new();
    let mut lifted = Vec::new();
    for (index, expr) in aggregate.aggr_expr.iter().enumerate() {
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
            return direct_at(upstream_site, DirectReason::UnsupportedAggregate);
        };
        let (Some(family), [arg]) = (family(func.name(), func.aliases()), args.as_slice()) else {
            return direct_at(upstream_site, DirectReason::UnsupportedAggregate);
        };
        if *distinct
            || !order_by.is_empty()
            || null_treatment.is_some()
            || reads_focus(arg, focus)
            || !immutable(arg, focus)
            || expr_uses_flagged_col(arg, input_schema, |idx| {
                origins.get(idx).copied().flatten().is_some()
            })
        {
            return direct_at(upstream_site, DirectReason::UnsupportedAggregate);
        }

        let mut agg_lifted = false;
        let rewritten_condition = if let Some(condition) = condition {
            let conjuncts = split_conjunction_owned(condition.as_ref().clone());
            let mut direct_focus_count = 0usize;
            let mut proj_focus_count = 0usize;
            let mut direct_liftable = false;
            let mut direct_unaffected = 0usize;
            let mut kept_conjuncts = Vec::with_capacity(conjuncts.len());
            for part in conjuncts {
                let direct_read = reads_focus(&part, focus);
                let proj_read = expr_uses_flagged_col(&part, input_schema, |idx| {
                    origins.get(idx).copied().flatten().is_some()
                });
                if direct_read && proj_read {
                    return direct_at(upstream_site, DirectReason::UnsupportedAggregate);
                }
                if direct_read {
                    direct_focus_count += 1;
                    let Some(args) = is_bare_moving_call(&part, focus) else {
                        return direct_at(upstream_site, DirectReason::UnsupportedAggregate);
                    };
                    match selected_call_status(args, input_schema, focus)? {
                        CallStatus::Liftable => {
                            if parameter.is_none() {
                                parameter = Some(args[0].clone());
                            }
                            direct_liftable = true;
                            kept_conjuncts.push(rewrite_moving_selected(part, focus)?);
                        }
                        CallStatus::Unaffected => {
                            direct_unaffected += 1;
                            has_unaffected_other = true;
                            kept_conjuncts.push(part);
                        }
                        CallStatus::Disqualified(reason) => {
                            return direct_at(upstream_site, reason);
                        }
                    }
                    continue;
                }
                if proj_read {
                    proj_focus_count += 1;
                    let Some(lp_idx) = bare_origin_of(&part, input_schema, &origins) else {
                        return direct_at(upstream_site, DirectReason::UnsupportedAggregate);
                    };
                    lifted_projs[lp_idx].used = true;
                    kept_conjuncts.push(part);
                    continue;
                }
                if !immutable(&part, focus) {
                    return direct_at(upstream_site, DirectReason::UnsupportedAggregate);
                }
                kept_conjuncts.push(part);
            }
            let total_focus = direct_focus_count + proj_focus_count;
            if total_focus == 0 {
                Some(condition.as_ref().clone())
            } else if direct_liftable && total_focus == 1 {
                agg_lifted = true;
                conjunction(kept_conjuncts)
            } else if proj_focus_count == 1 && total_focus == 1 {
                agg_lifted = true;
                conjunction(kept_conjuncts)
            } else if direct_unaffected == total_focus {
                Some(condition.as_ref().clone())
            } else {
                return direct_at(upstream_site, DirectReason::UnsupportedAggregate);
            }
        } else {
            None
        };

        let mut stated = state(family, arg.clone());
        if let Some(condition) = rewritten_condition {
            stated = stated.filter(condition).build()?;
        }
        families.push(family);
        lifted.push(agg_lifted);
        states.push(stated.alias(format!("__state_{index}")));
    }

    let has_lifted_filter = has_lifted_upstream || has_lifted_proj_filter;
    let has_lifted_agg = lifted.iter().any(|&b| b);
    if !has_lifted_filter && !has_lifted_agg {
        if has_unaffected_other || !unaffected_filter_sites.is_empty() {
            return Ok(Some((all_sites(&None), Strategy::Unaffected)));
        }
        return Ok(None);
    }

    // Determine the lowest step index where a moving `selected($focus)` is evaluated.
    let key_step = if has_lifted_upstream {
        0usize
    } else {
        lifted_projs
            .iter()
            .filter(|lp| lp.used)
            .map(|lp| lp.step_idx)
            .min()
            .unwrap_or(chain.len())
    };
    let site_input_schema: &DFSchema = if has_lifted_upstream {
        upstream_filter.as_ref().expect("checked").input.schema()
    } else if key_step < chain.len() {
        chain[key_step].inputs()[0].schema()
    } else {
        input_schema
    };

    // Resolve each focus dimension column, carrying dropped/renamed columns through projections
    // above `key_step` when necessary.
    let all_schemas: Vec<&DFSchema> = std::iter::once(site_input_schema)
        .chain(chain.iter().map(|s| s.schema().as_ref()))
        .collect();
    let mut carries: Vec<CarryColumn> = Vec::new();
    // Either `Some(expr)` for direct pass-through column in `aggregate.input`, or `None` with
    // corresponding entry in `carries` resolved after rebuilding `cells_input`.
    let mut key_sources: Vec<(Option<Column>, Option<String>)> = Vec::new();

    for (index, dimension) in focus.dimensions.iter().enumerate() {
        let passes_all = |start: usize| {
            chain[start..].iter().all(|operator| match operator {
                LogicalPlan::Projection(projection) => projection.expr.iter().any(|expr| {
                    let expr = match expr {
                        Expr::Alias(alias) if alias.name == dimension.column => alias.expr.as_ref(),
                        other => other,
                    };
                    matches!(expr, Expr::Column(column) if column.name == dimension.column)
                }),
                _ => true,
            })
        };
        if let Ok((qualifier, field)) =
            input_schema.qualified_field_with_unqualified_name(&dimension.column)
        {
            if passes_all(key_step) {
                key_sources.push((Some(Column::new(qualifier.cloned(), field.name())), None));
                continue;
            }
        }
        // Check if the column exists unchanged at `site_input_schema` and can be carried upward.
        let Ok((qualifier, field)) =
            site_input_schema.qualified_field_with_unqualified_name(&dimension.column)
        else {
            return direct_at(upstream_site, DirectReason::MissingKey);
        };
        // If there are multiple used lifted projections at different depths, ensure none between
        // `key_step` and the highest used lifted projection overwrites `dimension.column` with a
        // computed expression.
        let max_used_step = lifted_projs
            .iter()
            .filter(|lp| lp.used)
            .map(|lp| lp.step_idx)
            .max();
        if let Some(max_step) = max_used_step {
            let consistent = chain[key_step..max_step].iter().all(|op| match op {
                LogicalPlan::Projection(proj) => proj.expr.iter().all(|expr| match expr {
                    Expr::Alias(alias) if alias.name == dimension.column => {
                        matches!(alias.expr.as_ref(), Expr::Column(c) if c.name == dimension.column)
                    }
                    _ => true,
                }),
                _ => true,
            });
            if !consistent {
                return direct_at(upstream_site, DirectReason::MissingKey);
            }
        }
        let hygienic_name = carried_col_name(index, &all_schemas);
        carries.push(CarryColumn {
            start_step: key_step,
            source_col: Column::new(qualifier.cloned(), field.name()),
            hygienic_name: hygienic_name.clone(),
        });
        key_sources.push((None, Some(hygienic_name)));
    }

    // Rebuild the cells input bottom-up, rewriting the upstream filter (if lifted), rewriting any
    // lifted projections, and threading any carried focus columns upward.
    let mut cells_input = if let Some(filter) = &upstream_filter {
        let predicate = if has_lifted_upstream {
            rewrite_moving_selected(filter.predicate.clone(), focus)?
        } else {
            filter.predicate.clone()
        };
        LogicalPlan::Filter(Filter::try_new(predicate, filter.input.clone())?)
    } else if let Some(first) = chain.first() {
        first.inputs()[0].clone()
    } else {
        aggregate.input.as_ref().clone()
    };

    for (step_idx, step) in chain.iter().enumerate() {
        // Carry columns starting at this step are projected from `cells_input.schema()`.
        let step_carries: Vec<Expr> = carries
            .iter()
            .filter(|c| step_idx >= c.start_step)
            .map(|c| {
                let expr = if step_idx == c.start_step {
                    let (q, f) = cells_input
                        .schema()
                        .qualified_field_with_unqualified_name(&c.source_col.name)?;
                    Expr::Column(Column::new(q.cloned(), f.name()))
                } else {
                    let (q, f) = cells_input
                        .schema()
                        .qualified_field_with_unqualified_name(&c.hygienic_name)?;
                    Expr::Column(Column::new(q.cloned(), f.name()))
                };
                Ok(expr.alias(&c.hygienic_name))
            })
            .collect::<Result<Vec<_>>>()?;

        cells_input = match step {
            LogicalPlan::Filter(filter) => LogicalPlan::Filter(Filter::try_new(
                filter.predicate.clone(),
                Arc::new(cells_input),
            )?),
            LogicalPlan::Projection(projection) => {
                let mut exprs: Vec<Expr> = projection.expr.clone();
                for lp in lifted_projs.iter().filter(|lp| lp.step_idx == step_idx) {
                    let target = &mut exprs[lp.expr_idx];
                    *target = match target.clone() {
                        Expr::Alias(alias) => rewrite_moving_selected(*alias.expr, focus)?
                            .alias_qualified(alias.relation, alias.name),
                        other => rewrite_moving_selected(other, focus)?,
                    };
                }
                exprs.extend(step_carries);
                LogicalPlan::Projection(Projection::try_new(exprs, Arc::new(cells_input))?)
            }
            LogicalPlan::SubqueryAlias(alias) => LogicalPlan::SubqueryAlias(
                SubqueryAlias::try_new(Arc::new(cells_input), alias.alias.clone())?,
            ),
            other if as_shared(other).is_some() => {
                if cells_input == as_shared(other).expect("checked").input {
                    other.clone()
                } else {
                    avenger_datafusion_shared::shared(cells_input)
                }
            }
            _ => unreachable!("chain contains only single-row operators"),
        };
    }

    // Build focus key expressions over `cells_input.schema()`.
    let cells_in_schema = cells_input.schema();
    let mut keys = Vec::with_capacity(focus.dimensions.len());
    for (index, (dimension, (direct_col, carried_name))) in
        focus.dimensions.iter().zip(key_sources).enumerate()
    {
        let col_expr = match (direct_col, carried_name) {
            (Some(col), None) => Expr::Column(col),
            (None, Some(name)) => {
                let (q, f) = cells_in_schema.qualified_field_with_unqualified_name(&name)?;
                Expr::Column(Column::new(q.cloned(), f.name()))
            }
            _ => unreachable!(),
        };
        let key = match &dimension.grid {
            Some(grid) => ScalarUDF::from(PixelCell::new(grid.clone())).call(vec![col_expr]),
            None => col_expr,
        };
        keys.push(key.alias(format!("__key_{index}")));
    }

    let groups: Vec<Expr> = (aggregate.group_expr.iter().cloned()).chain(keys).collect();
    let cells = LogicalPlanBuilder::from(cells_input)
        .aggregate(groups, states)?
        .build()?;

    // Safety check: `cells` must never read the moving owner (for example through a `selected`
    // call buried beneath a `Join` or `Limit`).
    if plan_reads_moving_owner(&cells, focus)? {
        return direct_at(upstream_site, DirectReason::UnsupportedOperator);
    }

    let parameter = parameter.expect("at least one liftable call produced a parameter");
    let groups = aggregate.group_expr.len();
    let Ok(rollup) = rollup(
        aggregate,
        cells.clone(),
        groups,
        &families,
        &lifted,
        has_lifted_filter,
        parameter,
        focus,
    ) else {
        return direct_at(upstream_site, DirectReason::UnsupportedAggregate);
    };
    let preaggregation = Preaggregation {
        aggregate: Arc::new(LogicalPlan::Aggregate(aggregate.clone())),
        cells: Arc::new(cells),
        rollup: Arc::new(rollup),
    };
    Ok(Some((
        all_sites(&upstream_site),
        Strategy::Preaggregated(preaggregation),
    )))
}
