//! The pipe `CASE`: the rows of the branch of the first condition that holds, or of the `ELSE`.
//!
//! Each branch is a subpipeline over the rows of the input, through a scan of the leaf of
//! avenger-datafusion-if's node. The leaf has every column of the input's plan, the hidden columns
//! of its range variables and of its order too, named by place (`$i1`, `$i2`, and so on), so the
//! branch sees the names, the range variables, and the order of the input. The branches have the
//! same names of columns, in the same order, and each column takes the common type of its
//! columns, as a set operation's does. The result has no range variable.
//!
//! A condition is scalar when it reads no column of the input and calls no volatile function
//! outside a subquery. The conditions of a scalar `CASE` become the selector of the node, a query of
//! one row whose value is the number of the selected branch, and the result keeps the order of the
//! selected branch, by the number of each row in that order.
//!
//! The first condition that is not scalar, and every condition after it, are per-row: each row goes
//! to the branch of the first that holds, and a per-row condition holds no `IN` or `EXISTS` of a
//! subquery. A shared input numbers each row with its branch, and each branch runs over the arm of
//! its rows. The result is the `UNION ALL` of the branches, with no order. A branch that can give
//! rows from no rows, such as an aggregate without groups, has a guard, so a branch that no row
//! reaches gives no rows. When scalar conditions come before the first per-row one, the per-row
//! part is the last branch of the node, over its leaf.

use std::sync::Arc;

use avenger_sql_syntax::{
    ast::{self, AstNode},
    TextRange,
};
use datafusion::{
    arrow::datatypes::{DataType, Field, Schema},
    common::{
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        Column, DFSchema, ExprSchema, Result, ScalarValue, TableReference,
    },
    functions_aggregate::min_max::min,
    functions_window::row_number::row_number_udwf,
    logical_expr::{
        expr::{Exists, InSubquery},
        lit, Expr, LogicalPlan, LogicalPlanBuilder, SortExpr, WindowFunctionDefinition,
    },
};

use avenger_datafusion_shared::shared;

use super::{
    build::{cast, window},
    expr::Scope,
    model::PlaceKind,
    rows::{Col, RangeVar, Rows},
    Diagnostic, Pass,
};
use crate::library::{
    form::{has_disjoint_literal_discriminant, union_widen},
    structure::positional_supertype,
    Ty,
};

/// The clause of a condition, as GoogleSQL's errors name it.
pub(super) const CONDITION: &str = "Pipe CASE condition expression";

/// The error of a per-row `CASE` over the reference of a recursive term.
const PER_ROW_REFERENCE: &str = "A per-row CASE takes no input that reads the recursive reference";

/// The error of an `IN` or `EXISTS` of a subquery in a per-row condition.
pub(super) const PER_ROW_PREDICATE: &str =
    "A per-row condition of CASE takes no IN or EXISTS of a subquery";

/// The error of a subquery of a condition that reads a column of the input.
const CORRELATED: &str = "CASE runs no condition with a subquery that reads a column of its input";

/// The error of a `CASE` that reads a column of an enclosing query.
pub(super) const ENCLOSING: &str =
    "avenger-sql runs no pipe CASE that reads a column of an enclosing query";

/// The error of a read of a range variable of the input after the `CASE`.
pub(super) const ENDED: &str = "CASE ends the range variables of its input";

/// The name of the column of the number of the selected branch in the selector.
const BRANCH: &str = "$branch";

/// The name of the column of the number of each row in the order of its branch.
const ORDER: &str = "$order";

/// A branch: its condition, or `None` for the `ELSE`, and its subpipeline.
struct Case {
    condition: Option<ast::Expr>,
    body: Body,
}

enum Body {
    Pipeline(ast::Subpipeline),
    Identity(TextRange),
    Missing,
}

impl Body {
    fn parsed(branch: Option<ast::Subpipeline>) -> Self {
        branch.map_or(Self::Missing, Self::Pipeline)
    }

    fn pipeline(&self) -> Option<&ast::Subpipeline> {
        if let Self::Pipeline(branch) = self {
            Some(branch)
        } else {
            None
        }
    }
}

impl Pass<'_> {
    pub(super) fn pipe_case(&mut self, rows: Rows, op: &ast::PipeCase, range: TextRange) -> Rows {
        let at = op.case_kw().map_or(range, |kw| kw.text_range());
        let mut cases: Vec<_> = op
            .pipe_whens()
            .map(|arm| Case {
                condition: arm.condition(),
                body: Body::parsed(arm.subpipeline()),
            })
            .collect();
        if cases.is_empty() {
            return rows.fail();
        }
        let ok = op.end_kw().is_some() && cases.iter().all(|arm| arm.condition.is_some());
        let body = match op.if_else() {
            Some(arm) => Body::parsed(arm.subpipeline()),
            None => Body::Identity(op.end_kw().map_or(range, |end| end.text_range())),
        };
        cases.push(Case {
            condition: None,
            body,
        });
        if self.streams.in_stream_query {
            return self.pipe_case_streaming(rows, cases, at, range, ok);
        }
        self.runtime_choice(rows, cases, at, range, ok)
    }

    fn pipe_case_streaming(
        &mut self,
        rows: Rows,
        cases: Vec<Case>,
        at: TextRange,
        range: TextRange,
        mut ok: bool,
    ) -> Rows {
        let mut conditions = Vec::new();
        let mut branch_narrowings = Vec::with_capacity(cases.len());
        let mut else_narrow = super::narrow::Narrowings::default();
        for case in &cases {
            let Some(condition) = &case.condition else {
                branch_narrowings.push(else_narrow.clone());
                continue;
            };
            let condition_range = condition.syntax().text_range();
            let scope = Scope {
                narrowings: (!else_narrow.is_empty()).then_some(&else_narrow),
                ..Scope::of(&rows, CONDITION)
            };
            self.place(condition_range, PlaceKind::Filter, &scope, None);
            let planned = self.condition(condition, scope, CONDITION);
            let (t_narrow, f_narrow) = self.extract_narrowings(condition, scope);
            branch_narrowings.push(super::narrow::Narrowings::intersect(
                &else_narrow,
                &t_narrow,
            ));
            else_narrow = super::narrow::Narrowings::intersect(&else_narrow, &f_narrow);
            if let Some(planned) = planned {
                if self
                    .scalar(&planned, condition_range, rows.schema())
                    .is_none()
                {
                    ok = false;
                }
                conditions.push(planned);
            } else {
                ok = false;
                conditions.push(lit(false));
            }
        }
        let base_rows = match &rows.plan {
            Some(input_plan) => Rows {
                plan: Some(LogicalPlan::EmptyRelation(
                    datafusion::logical_expr::EmptyRelation {
                        produce_one_row: false,
                        schema: Arc::clone(input_plan.schema()),
                    },
                )),
                ..rows.clone()
            },
            None => rows.clone().fail(),
        };
        let mut branches = Vec::new();
        for (index, case) in cases.iter().enumerate() {
            let output = match &case.body {
                Body::Pipeline(subpipeline) => {
                    let with_names = self.with_names.len();
                    let branch_frame = match self.narrowing_stack.last() {
                        Some(top) => {
                            super::narrow::Narrowings::intersect(top, &branch_narrowings[index])
                        }
                        None => branch_narrowings[index].clone(),
                    };
                    self.narrowing_stack.push(branch_frame);
                    let mut dummy_rec = None;
                    let mut dummy_part = None;
                    let output = self
                        .stream_pipe_operators(
                            base_rows.clone(),
                            subpipeline.pipe_operators(),
                            false,
                            &mut dummy_rec,
                            &mut dummy_part,
                        )
                        .unwrap_or_else(|| base_rows.clone().fail());
                    self.narrowing_stack.pop();
                    self.with_names.truncate(with_names);
                    output
                }
                Body::Identity(_) => base_rows.clone(),
                Body::Missing => base_rows.clone().fail(),
            };
            let branch_at = match &case.body {
                Body::Pipeline(branch) => branch.syntax().text_range(),
                Body::Identity(end) => *end,
                Body::Missing => range,
            };
            branches.push((output, branch_at));
        }
        let columns: Vec<Col> = branches[0].0.columns.clone();
        let failed = || Rows::failed(columns.clone(), Vec::new());
        let planned = branches.iter().all(|(branch, _)| branch.plan.is_some());
        let (Some(input), true, true) = (rows.plan.clone(), planned, ok) else {
            return failed();
        };
        // Validate WHEN conditions directly so disallowed volatile expressions (e.g. RAND()) are
        // still rejected even when all branches fold to identical expressions.
        for cond in &conditions {
            if let Ok(check) =
                LogicalPlanBuilder::from(base_rows.plan.clone().unwrap_or_else(|| input.clone()))
                    .filter(cond.clone())
                    .and_then(|b| b.build())
            {
                if let Err(reason) = super::streams::check_ops(&check) {
                    self.error(at, reason);
                    return failed();
                }
            }
        }
        let implicit = cases.last().and_then(|case| match case.body {
            Body::Identity(end) => Some(end),
            _ => None,
        });
        if !self.same_names(&branches, implicit) {
            return failed();
        }
        let correlated = !input.all_out_ref_exprs().is_empty()
            || (branches.iter()).any(|(branch, _)| {
                (branch.plan.as_ref()).is_some_and(|plan| !plan.all_out_ref_exprs().is_empty())
            });
        if correlated {
            self.error(at, ENCLOSING);
            return failed();
        }
        let Some(types) = self.common_types(&branches, at, implicit) else {
            return failed();
        };
        let name = self.qualifiers.fresh(&format!("if_{}", self.script));
        let name = name.table().to_string();
        let qualifier = TableReference::bare(name.clone());
        let built = (|| -> Result<LogicalPlan> {
            let mut branch_filters = Vec::with_capacity(branches.len());
            let mut branch_exprs: Vec<Vec<Expr>> = Vec::with_capacity(branches.len());
            for (branch, _) in &branches {
                let conformed = self.conformed(branch, &types, false, &qualifier)?;
                let (filter, exprs) = collapse_linear_branch(&conformed)?;
                branch_filters.push(filter);
                branch_exprs.push(exprs);
            }
            let mut plan = input;
            if branch_filters.iter().any(Option::is_some) {
                let filter_values = branch_filters
                    .into_iter()
                    .map(|f| match f {
                        Some(p) => p.is_true(),
                        None => lit(true),
                    })
                    .collect();
                let combined_filter = lazy_bool_case(&conditions, filter_values)?;
                plan = LogicalPlanBuilder::from(plan)
                    .filter(combined_filter)?
                    .build()?;
            }
            let mut proj_exprs = Vec::with_capacity(types.len());
            for (col_idx, (ty, _)) in types.iter().enumerate() {
                let col_values: Vec<Expr> = branch_exprs
                    .iter()
                    .map(|exprs| exprs[col_idx].clone())
                    .collect();
                let value = if col_values.iter().all(|e| e == &col_values[0]) {
                    col_values[0].clone()
                } else if *ty == Ty::Bool {
                    lazy_bool_case(&conditions, col_values)?
                } else {
                    let mut values = col_values;
                    let else_expr = values.pop().expect("the ELSE value");
                    let when_then = conditions
                        .iter()
                        .zip(values)
                        .map(|(cond, val)| (Box::new(cond.clone()), Box::new(val)))
                        .collect();
                    let case_expr = Expr::Case(datafusion::logical_expr::Case::new(
                        None,
                        when_then,
                        Some(Box::new(else_expr)),
                    ));
                    crate::library::conditional::preserve_case_field(case_expr, ty, plan.schema())
                };
                proj_exprs
                    .push(value.alias_qualified(Some(qualifier.clone()), output_name(col_idx)));
            }
            LogicalPlanBuilder::from(plan).project(proj_exprs)?.build()
        })();
        let plan = match built {
            Ok(plan) => plan,
            Err(error) => {
                self.datafusion_error(range, error);
                return failed();
            }
        };
        self.finish_rows(plan, &rows, &branches, name, qualifier, false)
    }

    fn runtime_choice(
        &mut self,
        rows: Rows,
        cases: Vec<Case>,
        at: TextRange,
        range: TextRange,
        mut ok: bool,
    ) -> Rows {
        // The conditions, each scalar or not. The first per-row condition and those after it
        // are per-row, and the conditions before it select a branch for the whole input.
        let mut conditions = Vec::new();
        let mut first_per_row = None;
        let mut branch_narrowings = Vec::with_capacity(cases.len());
        let mut else_narrow = super::narrow::Narrowings::default();
        for (index, case) in cases.iter().enumerate() {
            let Some(condition) = &case.condition else {
                branch_narrowings.push(else_narrow.clone());
                if index + 1 < cases.len() {
                    conditions.push(lit(false));
                }
                continue;
            };
            let condition_range = condition.syntax().text_range();
            let scope = Scope {
                narrowings: (!else_narrow.is_empty()).then_some(&else_narrow),
                ..Scope::of(&rows, CONDITION)
            };
            self.place(condition_range, PlaceKind::Filter, &scope, None);
            let planned = self.condition(condition, scope, CONDITION);
            let (t_narrow, f_narrow) = self.extract_narrowings(condition, scope);
            branch_narrowings.push(super::narrow::Narrowings::intersect(
                &else_narrow,
                &t_narrow,
            ));
            else_narrow = super::narrow::Narrowings::intersect(&else_narrow, &f_narrow);
            let scalar = planned
                .as_ref()
                .and_then(|planned| self.scalar(planned, condition_range, rows.schema()));
            match (planned, scalar) {
                (Some(planned), Some(scalar)) => {
                    if !scalar && first_per_row.is_none() {
                        first_per_row = Some((index, condition_range));
                    }
                    conditions.push(planned);
                }
                _ => {
                    ok = false;
                    conditions.push(lit(false));
                }
            }
        }
        let reference = self.reference(&rows);
        if let (Some((_, at)), Some(_)) = (first_per_row, reference) {
            self.report(at, PER_ROW_REFERENCE)
                .help("write the choice with a CASE expression or WHERE");
            ok = false;
        }
        // The cases before the first per-row condition are the branches of the node.
        let split = first_per_row.map_or(cases.len(), |(index, _)| index);
        // A per-row condition holds no `IN` or `EXISTS` of a subquery: DataFusion plans those only
        // in a filter, so the number of each row's branch could not hold them.
        for (case, condition) in cases.iter().zip(&conditions).skip(split) {
            let predicate = (condition
                .exists(|expr| Ok(matches!(expr, Expr::Exists(_) | Expr::InSubquery(_)))))
            .unwrap_or(false);
            if let (true, Some(at)) = (predicate, &case.condition) {
                self.report(at.syntax().text_range(), PER_ROW_PREDICATE)
                    .help(
                    "join the rows of the subquery before the CASE, and test a column of the join",
                );
                ok = false;
            }
        }

        // The leaf, and the rows of the input through it, for the branches of the node.
        let name = self.qualifiers.fresh(&format!("if_{}", self.script));
        let name = name.table().to_string();
        let qualifier = TableReference::bare(name.clone());
        let leaf = match (&rows.plan, split) {
            (_, 0) | (None, _) => None,
            (Some(plan), _) => match leaf_rows(&name, plan, &rows) {
                Ok(leaf) => Some(leaf),
                Err(error) => {
                    self.datafusion_error(range, error);
                    None
                }
            },
        };
        let leaf_input = leaf.unwrap_or_else(|| rows.clone().fail());
        // The arms of the per-row cases, over the input, or over the leaf after scalar cases.
        let base = match split {
            0 => rows.clone(),
            _ => leaf_input.clone(),
        };
        let arms = match (&base.plan, first_per_row, ok) {
            (Some(plan), Some(_), true) => {
                let per_row = &conditions[split..];
                let arms = (per_row.iter())
                    .map(|condition| match split {
                        0 => Ok(condition.clone()),
                        _ => on_leaf(condition.clone(), &name, plan_schema(&rows)),
                    })
                    .collect::<Result<Vec<_>>>()
                    .and_then(|per_row| arms(plan, &per_row, cases.len() - split, &qualifier));
                match arms {
                    Ok(arms) => Some(arms),
                    Err(error) => {
                        self.datafusion_error(range, error);
                        None
                    }
                }
            }
            _ => None,
        };
        if let Some(read) = reference {
            self.if_references.push((name.clone(), read));
        }
        let mut branches = Vec::new();
        for (index, case) in cases.iter().enumerate() {
            let input = match (index < split, &arms) {
                (true, _) => leaf_input.clone(),
                (false, Some(arms)) => Rows {
                    plan: Some(arms[index - split].clone()),
                    ..base.clone()
                },
                (false, None) => base.clone().fail(),
            };
            let output = match &case.body {
                Body::Pipeline(subpipeline) => {
                    let with_names = self.with_names.len();
                    let branch_frame = match self.narrowing_stack.last() {
                        Some(top) => {
                            super::narrow::Narrowings::intersect(top, &branch_narrowings[index])
                        }
                        None => branch_narrowings[index].clone(),
                    };
                    self.narrowing_stack.push(branch_frame);
                    let output = self.operators(input, subpipeline.pipe_operators());
                    self.narrowing_stack.pop();
                    self.with_names.truncate(with_names);
                    if index >= split {
                        self.per_row_order(subpipeline);
                    }
                    output
                }
                Body::Identity(_) => input,
                Body::Missing => input.fail(),
            };
            let at = match &case.body {
                Body::Pipeline(branch) => branch.syntax().text_range(),
                Body::Identity(end) => *end,
                Body::Missing => range,
            };
            branches.push((output, at));
        }
        if reference.is_some() {
            self.if_references.pop();
        }
        let columns: Vec<Col> = branches[0].0.columns.clone();
        let failed = || Rows::failed(columns.clone(), Vec::new());
        // A branch that fails has its error, and its columns can be none.
        let planned = branches.iter().all(|(branch, _)| branch.plan.is_some());
        let (Some(input), true, true) = (rows.plan.clone(), planned, ok) else {
            return failed();
        };
        let implicit = cases.last().and_then(|case| match case.body {
            Body::Identity(end) => Some(end),
            _ => None,
        });
        if !self.same_names(&branches, implicit) {
            return failed();
        }
        // DataFusion decorrelates no subquery through the node, and the selector runs alone.
        let correlated = !input.all_out_ref_exprs().is_empty()
            || (branches.iter()).any(|(branch, _)| {
                (branch.plan.as_ref()).is_some_and(|plan| !plan.all_out_ref_exprs().is_empty())
            });
        if correlated {
            self.error(at, ENCLOSING);
            return failed();
        }
        let Some(types) = self.common_types(&branches, at, implicit) else {
            return failed();
        };
        // The rows keep the order of a scalar branch, and a per-row branch gives none.
        let ordered = (branches[..split].iter()).any(|(branch, _)| !branch.order.is_empty());
        let parts = Parts {
            name: &name,
            scalar: &conditions[..split.min(conditions.len())],
            branches: &branches,
            cases: &cases,
            split,
            arms: arms.as_deref(),
            types: &types,
            ordered,
        };
        let plan = match self.built_if(input, parts) {
            Ok(plan) => plan,
            Err(error) => {
                self.datafusion_error(range, error);
                return failed();
            }
        };
        self.finish_rows(plan, &rows, &branches, name, qualifier, ordered)
    }

    pub(super) fn finish_rows(
        &mut self,
        plan: LogicalPlan,
        rows: &Rows,
        branches: &[(Rows, TextRange)],
        name: String,
        qualifier: TableReference,
        ordered: bool,
    ) -> Rows {
        let columns: Vec<Col> = branches[0].0.columns.clone();
        // A column keeps a description and a record that every branch gives it, as a set
        // operation's does.
        let description = |index: usize| {
            let mut descriptions = (branches.iter()).map(|(branch, _)| {
                (branch.columns.get(index)).and_then(|col| col.description.clone())
            });
            let first = descriptions.next().flatten();
            first.filter(|first| descriptions.all(|other| other.as_deref() == Some(first.as_ref())))
        };
        let records: Vec<Option<usize>> = (0..columns.len())
            .map(|index| {
                let records: Vec<Option<usize>> = (branches.iter())
                    .map(|(branch, _)| branch.columns.get(index).and_then(|col| col.record))
                    .collect();
                self.agreed_record(&records)
            })
            .collect();
        let columns = (columns.iter().enumerate())
            .map(|(index, col)| Col {
                origins: col
                    .origins
                    .iter()
                    .copied()
                    .filter(|id| {
                        branches.iter().all(|(branch, _)| {
                            branch
                                .columns
                                .get(index)
                                .is_some_and(|col| col.origins.contains(id))
                        })
                    })
                    .collect(),
                name: col.name.clone(),
                column: Column::new(Some(qualifier.clone()), output_name(index)),
                definition: col.definition,
                description: description(index),
                record: records[index],
                open_bound: col.open_bound.clone(),
            })
            .collect();
        let order = match ordered {
            true => vec![SortExpr::new(
                Expr::Column(Column::new(Some(qualifier), ORDER)),
                true,
                false,
            )],
            false => Vec::new(),
        };
        if !rows.vars.is_empty() {
            let names = rows.vars.iter().map(|var| var.name.clone()).collect();
            self.ended_vars.push((name, names));
        }
        Rows {
            plan: Some(plan),
            columns,
            vars: Vec::new(),
            order,
            hidden: rows.hidden.clone(),
        }
    }

    /// The plan of a `CASE` over `input` of the parts `parts`: the node of the scalar conditions
    /// and the branches before the split, whose last branch is the per-row part, or the per-row
    /// part alone when no condition comes before the first per-row one. The per-row part is the
    /// `UNION ALL` of the branches from the split on, each over its arm, and guarded unless its
    /// operators give no rows from no rows.
    fn built_if(&self, input: LogicalPlan, parts: Parts) -> Result<LogicalPlan> {
        let qualifier = TableReference::bare(parts.name);
        let mut per_row: Option<LogicalPlanBuilder> = None;
        if let Some(arms) = parts.arms {
            let branches = parts.branches.iter().enumerate().skip(parts.split);
            for (index, (branch, _)) in branches {
                let mut branch = branch.clone().unordered();
                let subpipeline = parts.cases[index].body.pipeline();
                if subpipeline.is_some_and(|branch| !no_rows_from_none(branch)) {
                    let plan = branch.plan.take().expect("the plan of the branch");
                    let arm = &arms[index - parts.split];
                    branch.plan = Some(guard(plan, arm, &qualifier, index)?);
                }
                let plan = self.conformed(&branch, parts.types, parts.ordered, &qualifier)?;
                per_row = Some(match per_row {
                    Some(builder) => builder.union(plan)?,
                    None => LogicalPlanBuilder::from(plan),
                });
            }
        }
        // The union names its columns without the qualifiers of its inputs.
        let per_row = match per_row {
            Some(builder) => {
                let union = builder.build()?;
                let exprs: Vec<Expr> = (union.schema().columns().into_iter())
                    .map(|column| {
                        let name = column.name.clone();
                        Expr::Column(column).alias_qualified(Some(qualifier.clone()), name)
                    })
                    .collect();
                Some(LogicalPlanBuilder::from(union).project(exprs)?.build()?)
            }
            None => None,
        };
        if parts.split == 0 {
            return Ok(per_row.expect("the per-row part"));
        }
        let mut plans = Vec::new();
        for (branch, _) in &parts.branches[..parts.split] {
            plans.push(self.conformed(branch, parts.types, parts.ordered, &qualifier)?);
        }
        plans.extend(per_row);
        let selector = selector(parts.scalar)?;
        avenger_datafusion_if::if_node(parts.name, input, selector, plans)
    }

    /// The warning at an `ORDER BY` that ends the branch `subpipeline` of a per-row `CASE`.
    fn per_row_order(&mut self, subpipeline: &ast::Subpipeline) {
        if let Some(ast::PipeOperator::PipeOrderBy(op)) = subpipeline.pipe_operators().last() {
            self.warnings.push(Diagnostic::new(
                op.syntax().text_range(),
                "The rows of a branch of a per-row CASE have no order after the CASE",
            ));
        }
    }

    /// Whether the condition `condition` at `range`, over the input of the schema `input`, is
    /// scalar, or `None` with an error where it reads a column of an enclosing query, or a
    /// subquery of it reads a column of the input.
    pub(super) fn scalar(
        &mut self,
        condition: &Expr,
        range: TextRange,
        input: Option<&DFSchema>,
    ) -> Option<bool> {
        let mut reads = Vec::new();
        let mut subqueries = Vec::new();
        let _ = condition.apply(|expr| {
            match expr {
                Expr::Column(_) => reads.push(None),
                Expr::OuterReferenceColumn(_, column) => reads.push(Some(column.clone())),
                Expr::ScalarSubquery(subquery)
                | Expr::Exists(Exists { subquery, .. })
                | Expr::InSubquery(InSubquery { subquery, .. }) => {
                    subqueries.push(subquery.subquery.clone())
                }
                _ => {}
            }
            Ok(TreeNodeRecursion::Continue)
        });
        let mut outer = Vec::new();
        for plan in &subqueries {
            let _ = plan.apply_with_subqueries(|node| {
                node.apply_expressions(|expr| {
                    expr.apply(|expr| {
                        if let Expr::OuterReferenceColumn(_, column) = expr {
                            outer.push(column.clone());
                        }
                        Ok(TreeNodeRecursion::Continue)
                    })
                })
            });
        }
        let enclosing = |column: &Column| {
            (self.outers.iter()).any(|o| {
                o.schema
                    .as_ref()
                    .is_some_and(|schema| schema.has_column(column))
            })
        };
        if reads.iter().flatten().any(enclosing) || outer.iter().any(enclosing) {
            self.error(range, ENCLOSING);
            return None;
        }
        if (outer.iter()).any(|column| input.is_some_and(|schema| schema.has_column(column))) {
            self.error(range, CORRELATED);
            return None;
        }
        Some(!reads.iter().any(Option::is_none) && !condition.is_volatile())
    }

    /// Whether the branches have the same names of columns, in the same order, with an error at
    /// the first branch that differs from the first.
    pub(super) fn same_names(
        &mut self,
        branches: &[(Rows, TextRange)],
        implicit: Option<TextRange>,
    ) -> bool {
        let first = &branches[0].0.columns;
        for (index, (branch, at)) in branches.iter().enumerate().skip(1) {
            let n = index + 1;
            if implicit == Some(*at)
                && (branch.columns.len() != first.len()
                    || branch
                        .columns
                        .iter()
                        .zip(first)
                        .any(|(col, want)| !col.name.eq_ignore_ascii_case(&want.name)))
            {
                self.error(*at, "Omitting ELSE passes through the input. Add an ELSE with matching column names and order");
                return false;
            }
            if branch.columns.len() != first.len() {
                let count = |n: usize| match n {
                    1 => "1 column".to_string(),
                    n => format!("{n} columns"),
                };
                self.error(
                    *at,
                    format!(
                        "Branch {n} of CASE has {} where branch 1 has {}",
                        count(branch.columns.len()),
                        count(first.len())
                    ),
                );
                return false;
            }
            if branch.columns.iter().zip(first).any(|(col, want)| {
                (col.selector_only() || want.selector_only()) && col.origins != want.origins
            }) {
                self.error(
                    *at,
                    "Use the same input columns in every CASE branch or give them local aliases",
                );
                return false;
            }
            let differs = (branch.columns.iter().zip(first))
                .find(|(col, want)| !col.name.eq_ignore_ascii_case(&want.name));
            if let Some((col, want)) = differs {
                let shown = |col: &Col| match col.name.is_empty() {
                    true => "without a name".to_string(),
                    false => col.name.clone(),
                };
                self.error(
                    *at,
                    format!(
                        "Branch {n} of CASE has column {} where branch 1 has {}",
                        shown(col),
                        shown(want)
                    ),
                );
                return false;
            }
        }
        true
    }

    /// The common type of each column of the branches, with the Arrow type of the column of the
    /// node: the branches' Arrow type when they all have one, such as a host's `Utf8`, and else
    /// the Arrow type of the common type. `None` with an error at `at`.
    pub(super) fn common_types(
        &mut self,
        branches: &[(Rows, TextRange)],
        at: TextRange,
        implicit: Option<TextRange>,
    ) -> Option<Vec<(Ty, DataType)>> {
        let first = &branches[0].0.columns;
        let mut types = Vec::new();
        for (index, want) in first.iter().enumerate() {
            let what = match want.name.is_empty() {
                true => format!("Column {}", index + 1),
                false => format!("Column {}", want.name),
            };
            let mut observed = Vec::new();
            let mut arrows = Vec::new();
            for (branch, _) in branches {
                let field = branch.schema().and_then(|s| {
                    s.field_from_column(&branch.columns[index].column)
                        .ok()
                        .cloned()
                })?;
                let arrow = field.data_type().clone();
                arrows.push(arrow.clone());
                match Ty::of_field(&field) {
                    Some(ty) => observed.push((ty, None)),
                    None => {
                        self.error(
                            at,
                            format!(
                                "{what} of CASE has the type {arrow}, which avenger-sql doesn't take"
                            ),
                        );
                        return None;
                    }
                }
            }
            match case_column_supertype(&observed) {
                Some(ty) => {
                    let arrow = super::expr::common_arrow(&ty, &arrows);
                    types.push((ty, arrow));
                }
                None => {
                    if let Some(end) = implicit.filter(|_| {
                        case_column_supertype(&observed[..observed.len() - 1]).is_some()
                    }) {
                        self.error(end, format!("Omitting ELSE passes through the input. Add an ELSE with a compatible type for {what}"));
                        return None;
                    }
                    let shown: Vec<String> = (observed.iter())
                        .filter(|(ty, _)| *ty != Ty::Null)
                        .map(|(ty, _)| ty.to_string())
                        .collect();
                    self.error(
                        at,
                        format!(
                            "{what} of the branches of CASE has incompatible types: {}",
                            shown.join(", ")
                        ),
                    );
                    return None;
                }
            }
        }
        Some(types)
    }

    /// The plan of the branch `branch` as the columns of the node: each column cast to its type
    /// of `types`, and to its Arrow type there, such as a string of another layout, under the qualifier `qualifier` and the name of its place, and when `ordered`,
    /// the number of each row in the order of the branch, `NULL` for a branch without one.
    pub(super) fn conformed(
        &self,
        branch: &Rows,
        types: &[(Ty, DataType)],
        ordered: bool,
        qualifier: &TableReference,
    ) -> Result<LogicalPlan> {
        let plan = branch.plan.clone().expect("the plan of the branch");
        let scope = Scope::of(branch, CONDITION);
        let mut exprs: Vec<Expr> = (branch.columns.iter().zip(types).enumerate())
            .map(|(index, (col, (ty, arrow)))| {
                let value = Expr::Column(col.column.clone());
                let value = (self.conform_to(value, ty, arrow, scope)).expect("a typed column");
                value.alias_qualified(Some(qualifier.clone()), output_name(index))
            })
            .collect();
        let plan = match (ordered, branch.order.is_empty()) {
            (false, _) => plan,
            (true, true) => {
                exprs.push(
                    lit(ScalarValue::Int64(None)).alias_qualified(Some(qualifier.clone()), ORDER),
                );
                plan
            }
            (true, false) => {
                let number = window(
                    WindowFunctionDefinition::WindowUDF(row_number_udwf()),
                    Vec::new(),
                    Vec::new(),
                    branch.order.clone(),
                );
                let column = Column::from_name(number.schema_name().to_string());
                let plan = LogicalPlanBuilder::window_plan(plan, vec![number])?;
                exprs.push(
                    cast(Expr::Column(column), DataType::Int64)
                        .alias_qualified(Some(qualifier.clone()), ORDER),
                );
                plan
            }
        };
        LogicalPlanBuilder::from(plan).project(exprs)?.build()
    }

    /// Whether `first`, the first name of a path that names nothing in `scope`, is a range
    /// variable of the input of a `CASE` whose result the scope reads.
    pub(super) fn ended_var(&self, first: &str, scope: &Scope) -> bool {
        (self.ended_vars.iter()).any(|(qualifier, names)| {
            names.iter().any(|name| name.eq_ignore_ascii_case(first))
                && (scope.columns.iter()).any(|col| {
                    col.column
                        .relation
                        .as_ref()
                        .is_some_and(|q| q.table() == qualifier)
                })
        })
    }
}

/// The name of the column of the node at `index`.
pub(super) fn output_name(index: usize) -> String {
    format!("$o{}", index + 1)
}

/// The rows of the input `rows`, whose plan is `plan`, through a scan of the leaf `name`: each
/// column, each column of a range variable, and each key of the order, at the leaf's column of
/// its place in the plan.
fn leaf_rows(name: &str, plan: &LogicalPlan, rows: &Rows) -> Result<Rows> {
    let schema = plan.schema();
    let fields: Vec<Field> = (schema.fields().iter().enumerate())
        .map(|(index, field)| {
            Field::new(
                format!("$i{}", index + 1),
                field.data_type().clone(),
                field.is_nullable(),
            )
            .with_metadata(field.metadata().clone())
        })
        .collect();
    let leaf = avenger_datafusion_if::leaf(name, Arc::new(Schema::new(fields)))?;
    let at = |column: &Column| leaf_column(name, schema, column);
    let col = |col: &Col| -> Result<Col> {
        Ok(Col {
            column: at(&col.column)?,
            ..col.clone()
        })
    };
    let columns = rows.columns.iter().map(col).collect::<Result<_>>()?;
    let vars = (rows.vars.iter())
        .map(|var| {
            Ok(RangeVar {
                columns: var.columns.iter().map(col).collect::<Result<_>>()?,
                value: var.value.as_ref().map(at).transpose()?,
                ..var.clone()
            })
        })
        .collect::<Result<_>>()?;
    let order = (rows.order.iter())
        .map(|key| {
            Ok(SortExpr {
                expr: on_leaf(key.expr.clone(), name, schema)?,
                ..key.clone()
            })
        })
        .collect::<Result<_>>()?;
    Ok(Rows {
        plan: Some(leaf),
        columns,
        vars,
        order,
        hidden: rows.hidden.clone(),
    })
}

/// The selector of the conditions `conditions` and an `ELSE`: the number of the first branch
/// whose condition holds, from 1, or of the `ELSE`, as one row of one `INT64` column.
fn selector(conditions: &[Expr]) -> Result<LogicalPlan> {
    let arm = |index: usize, condition: Option<&Expr>| -> Result<LogicalPlan> {
        let builder = LogicalPlanBuilder::empty(true);
        let builder = match condition {
            Some(condition) => builder.filter(condition.clone())?,
            None => builder,
        };
        builder
            .project(vec![lit(index as i64 + 1).alias(BRANCH)])?
            .build()
    };
    let mut builder = LogicalPlanBuilder::from(arm(0, conditions.first())?);
    for (index, condition) in conditions.iter().enumerate().skip(1) {
        builder = builder.union(arm(index, Some(condition))?)?;
    }
    if !conditions.is_empty() {
        builder = builder.union(arm(conditions.len(), None)?)?;
    }
    let branch = Expr::Column(Column::from_name(BRANCH));
    builder
        .aggregate(Vec::<Expr>::new(), vec![min(branch).alias(BRANCH)])?
        .build()
}

/// The parts of a `CASE` after its analysis: its name, the scalar conditions, the branches and
/// their cases, the index of the first per-row case, the arms of the per-row cases, the types of
/// the columns, and whether the rows have an order.
struct Parts<'a> {
    name: &'a str,
    scalar: &'a [Expr],
    branches: &'a [(Rows, TextRange)],
    cases: &'a [Case],
    split: usize,
    arms: Option<&'a [LogicalPlan]>,
    types: &'a [(Ty, DataType)],
    ordered: bool,
}

/// The schema of the plan of `rows`, the input of a `CASE` with a leaf.
fn plan_schema(rows: &Rows) -> &DFSchema {
    rows.plan.as_ref().expect("the plan of the input").schema()
}

/// The column of the leaf `name` at the place of `column` in `schema`, the schema of the input's
/// plan.
fn leaf_column(name: &str, schema: &DFSchema, column: &Column) -> Result<Column> {
    let index = schema.index_of_column(column)?;
    Ok(Column::new(
        Some(TableReference::bare(name)),
        format!("$i{}", index + 1),
    ))
}

/// `expr` over the input of the schema `schema` read through the leaf `name`: each column at the
/// leaf's column of its place.
fn on_leaf(expr: Expr, name: &str, schema: &DFSchema) -> Result<Expr> {
    let expr = expr.transform(|expr| match expr {
        Expr::Column(column) => Ok(Transformed::yes(Expr::Column(leaf_column(
            name, schema, &column,
        )?))),
        expr => Ok(Transformed::no(expr)),
    })?;
    Ok(expr.data)
}

/// The arms of the `count` per-row branches over `plan`: a shared input of the rows with the
/// number of each row's branch, the first whose condition of `conditions` holds, or the last, and
/// for each branch, its rows, with the columns of `plan`.
fn arms(
    plan: &LogicalPlan,
    conditions: &[Expr],
    count: usize,
    qualifier: &TableReference,
) -> Result<Vec<LogicalPlan>> {
    let columns: Vec<Expr> = (plan.schema().columns().into_iter())
        .map(Expr::Column)
        .collect();
    let when = (conditions.iter().enumerate())
        .map(|(index, condition)| (Box::new(condition.clone()), Box::new(lit(index as i64 + 1))))
        .collect();
    let number = Expr::Case(datafusion::logical_expr::Case::new(
        None,
        when,
        Some(Box::new(lit(count as i64))),
    ));
    let branch = Column::new(Some(qualifier.clone()), BRANCH);
    let mut exprs = columns.clone();
    exprs.push(number.alias_qualified(Some(qualifier.clone()), BRANCH));
    let numbered = shared(
        LogicalPlanBuilder::from(plan.clone())
            .project(exprs)?
            .build()?,
    );
    (1..=count)
        .map(|k| {
            LogicalPlanBuilder::from(numbered.clone())
                .filter(Expr::Column(branch.clone()).eq(lit(k as i64)))?
                .project(columns.clone())?
                .build()
        })
        .collect()
}

/// `plan`, the rows of the branch at `index`, with no rows when its arm `arm` has none: a cross
/// join with the first row of the arm, without its columns.
pub(super) fn guard(
    plan: LogicalPlan,
    arm: &LogicalPlan,
    qualifier: &TableReference,
    index: usize,
) -> Result<LogicalPlan> {
    let first = LogicalPlanBuilder::from(arm.clone())
        .limit(0, Some(1))?
        .project(vec![lit(true).alias_qualified(
            Some(qualifier.clone()),
            format!("$guard{}", index + 1),
        )])?
        .build()?;
    // A cross join holds its left input in memory, so the one row goes on the left.
    LogicalPlanBuilder::from(first).cross_join(plan)?.build()
}

/// Strip outer `Expr::Alias` wrappers before substituting an expression into another expression.
fn strip_alias(mut expr: Expr) -> Expr {
    while let Expr::Alias(alias) = expr {
        expr = *alias.expr;
    }
    expr
}

/// Replace `Expr::Column` references with `child_exprs` from the input schema, leaving
/// `Expr::LambdaVariable` untouched.
fn substitute_columns(expr: Expr, child_exprs: &[Expr], schema: &DFSchema) -> Result<Expr> {
    let transformed = expr.transform(|node| match node {
        Expr::Column(column) => {
            let index = schema.index_of_column(&column)?;
            Ok(Transformed::yes(strip_alias(child_exprs[index].clone())))
        }
        other => Ok(Transformed::no(other)),
    })?;
    Ok(transformed.data)
}

/// Collapse a linear `EmptyRelation` -> (`Filter` | `Projection`)* branch plan into a single
/// `(optional_filter, output_exprs)` pair expressed directly over the input row's columns.
pub(super) fn collapse_linear_branch(plan: &LogicalPlan) -> Result<(Option<Expr>, Vec<Expr>)> {
    match plan {
        LogicalPlan::EmptyRelation(empty) => {
            let exprs = empty
                .schema
                .columns()
                .into_iter()
                .map(Expr::Column)
                .collect();
            Ok((None, exprs))
        }
        LogicalPlan::Filter(filter) => {
            let (child_filter, child_exprs) = collapse_linear_branch(&filter.input)?;
            let pred = substitute_columns(
                filter.predicate.clone(),
                &child_exprs,
                filter.input.schema(),
            )?;
            let combined = match child_filter {
                Some(prev) => Some(
                    datafusion::logical_expr::case(prev)
                        .when(lit(true), pred.is_true())
                        .otherwise(lit(false))?,
                ),
                None => Some(pred),
            };
            Ok((combined, child_exprs))
        }
        LogicalPlan::Projection(proj) => {
            let (child_filter, child_exprs) = collapse_linear_branch(&proj.input)?;
            let exprs = proj
                .expr
                .iter()
                .map(|expr| {
                    substitute_columns(strip_alias(expr.clone()), &child_exprs, proj.input.schema())
                })
                .collect::<Result<Vec<_>>>()?;
            Ok((child_filter, exprs))
        }
        _ => datafusion::common::plan_err!("Only row-local expressions can define a stream."),
    }
}

/// Build a right-nested simple `CASE cond WHEN TRUE THEN val ELSE acc END` chain so DataFusion
/// preserves lazy branch evaluation for boolean expressions instead of rewriting to eager AND/OR.
pub(super) fn lazy_bool_case(conditions: &[Expr], mut values: Vec<Expr>) -> Result<Expr> {
    let mut acc = values.pop().expect("the ELSE value");
    for (cond, val) in conditions.iter().zip(values).rev() {
        acc = datafusion::logical_expr::case(cond.clone())
            .when(lit(true), val)
            .otherwise(acc)?;
    }
    Ok(acc)
}

/// Common column type for `|> CASE` branches, widening pure string-literal sets and compatible
/// tagged structs / sub-unions into canonical closed unions.
fn case_column_supertype(observed: &[(Ty, Option<&Expr>)]) -> Option<Ty> {
    let mut candidates: Vec<&Ty> = Vec::new();
    for (ty, _) in observed {
        if *ty != Ty::Null && !candidates.contains(&ty) {
            candidates.push(ty);
        }
    }
    if candidates.is_empty() {
        return Some(Ty::Int64);
    }
    if candidates.len() == 1 {
        return Some(candidates[0].clone());
    }
    if candidates.iter().all(|t| t.is_narrow_string())
        || has_disjoint_literal_discriminant(&candidates)
    {
        return union_widen(&candidates);
    }
    positional_supertype(observed).or_else(|| union_widen(&candidates))
}

/// Whether each operator of `subpipeline` gives no rows from no rows, so its branch needs no
/// guard: an aggregate needs keys of groups, and a join keeps no rows of its right side alone.
pub(super) fn no_rows_from_none(subpipeline: &ast::Subpipeline) -> bool {
    subpipeline.pipe_operators().all(|operator| match operator {
        ast::PipeOperator::PipeWhere(_)
        | ast::PipeOperator::PipeSelect(_)
        | ast::PipeOperator::PipeExtend(_)
        | ast::PipeOperator::PipeSet(_)
        | ast::PipeOperator::PipeDrop(_)
        | ast::PipeOperator::PipeRename(_)
        | ast::PipeOperator::PipeAs(_)
        | ast::PipeOperator::PipeDistinct(_)
        | ast::PipeOperator::PipeOrderBy(_)
        | ast::PipeOperator::PipeLimit(_) => true,
        ast::PipeOperator::PipeAggregate(op) => op.group_by().is_some_and(|groups| {
            (groups.grouping_items()).all(|item| matches!(item, ast::GroupingItem::GroupItem(_)))
        }),
        ast::PipeOperator::PipeJoin(op) => op
            .join_op()
            .is_some_and(|join| join.right_kw().is_none() && join.full_kw().is_none()),
        _ => false,
    })
}
