//! The pipe `IF`: the rows of the branch of the first condition that holds, or of the `ELSE`.
//!
//! Each branch is a subpipeline over the rows of the input, through a scan of the leaf of
//! avenger-datafusion-if's node. The leaf has every column of the input's plan, the hidden columns
//! of its range variables and of its order too, named by place (`$i1`, `$i2`, and so on), so the
//! branch sees the names, the range variables, and the order of the input. The branches have the
//! same names of columns, in the same order, and each column takes the common type of its
//! columns, as a set operation's does. The result has no range variable.
//!
//! A condition is scalar when it reads no column of the input and calls no volatile function
//! outside a subquery. The conditions of a scalar `IF` become the selector of the node, a query of
//! one row whose value is the number of the selected branch, and the result keeps the order of the
//! selected branch, by the number of each row in that order.

use std::sync::Arc;

use avenger_sql_syntax::{
    ast::{self, AstNode},
    TextEdit, TextRange,
};
use datafusion::{
    arrow::datatypes::{DataType, Field, Schema},
    common::{
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        Column, DFSchema, Result, ScalarValue, TableReference,
    },
    functions_aggregate::min_max::min,
    functions_window::row_number::row_number_udwf,
    logical_expr::{
        expr::{Exists, InSubquery},
        lit, Expr, LogicalPlan, LogicalPlanBuilder, SortExpr, WindowFunctionDefinition,
    },
};

use super::{
    build::{cast, window},
    expr::Scope,
    model::PlaceKind,
    rows::{Col, RangeVar, Rows},
    Pass,
};
use crate::library::{form::supertype, Ty};

/// The clause of a condition, as GoogleSQL's errors name it.
const CONDITION: &str = "Pipe IF condition expression";

/// The error of a condition that reads the rows, which a later phase runs.
const PER_ROW_NOT_YET: &str =
    "avenger-sql runs no pipe IF with a condition that reads its rows yet";

/// The error of a subquery of a condition that reads a column of the input.
const CORRELATED: &str = "IF runs no condition with a subquery that reads a column of its input";

/// The error of an `IF` that reads a column of an enclosing query.
const ENCLOSING: &str = "avenger-sql runs no pipe IF that reads a column of an enclosing query";

/// The error of a read of a range variable of the input after the `IF`.
pub(super) const ENDED: &str = "IF ends the range variables of its input";

/// The name of the column of the number of the selected branch in the selector.
const BRANCH: &str = "$branch";

/// The name of the column of the number of each row in the order of its branch.
const ORDER: &str = "$order";

/// A branch: its condition, or `None` for the `ELSE`, and its subpipeline.
struct Case {
    condition: Option<ast::Expr>,
    subpipeline: Option<ast::Subpipeline>,
}

impl Pass<'_> {
    pub(super) fn pipe_if(&mut self, rows: Rows, op: &ast::PipeIf, range: TextRange) -> Rows {
        let at = op.if_kw().map_or(range, |keyword| keyword.text_range());
        let mut cases = vec![Case {
            condition: op.condition(),
            subpipeline: op.subpipeline(),
        }];
        cases.extend(op.if_else_ifs().map(|case| Case {
            condition: case.condition(),
            subpipeline: case.subpipeline(),
        }));
        // The parse reports an `IF` that it doesn't read whole.
        let read = (cases.iter()).all(|case| {
            case.condition.is_some()
                && (case.subpipeline.as_ref()).is_some_and(|branch| branch.r_paren().is_some())
        });
        let otherwise = op.if_else();
        if let Some(otherwise) = &otherwise {
            cases.push(Case {
                condition: None,
                subpipeline: otherwise.subpipeline(),
            });
        }
        let mut ok = read && otherwise.is_some();
        if read && otherwise.is_none() {
            let end = (cases.last())
                .and_then(|case| case.subpipeline.as_ref())
                .and_then(|branch| branch.r_paren())
                .map_or(range.end(), |paren| paren.text_range().end());
            self.report(at, "IF requires ELSE")
                .help("add `ELSE ()`")
                .fix(
                    "Add ELSE ()",
                    vec![TextEdit::new(TextRange::empty(end), " ELSE ()")],
                );
        }

        // The conditions, each scalar or not.
        let mut conditions = Vec::new();
        for case in &cases {
            let Some(condition) = &case.condition else {
                continue;
            };
            let condition_range = condition.syntax().text_range();
            let scope = Scope::of(&rows, CONDITION);
            self.place(condition_range, PlaceKind::Filter, &scope, None);
            let planned = self.condition(condition, scope, CONDITION);
            let scalar = planned
                .as_ref()
                .and_then(|planned| self.scalar(planned, condition_range, rows.schema()));
            match (planned, scalar) {
                (Some(planned), Some(true)) => conditions.push(planned),
                (Some(_), Some(false)) => {
                    self.error(condition_range, PER_ROW_NOT_YET);
                    ok = false;
                }
                _ => ok = false,
            }
        }

        // The leaf, and the rows of the input through it.
        let name = self.qualifiers.fresh(&format!("if_{}", self.script));
        let name = name.table().to_string();
        let leaf = match &rows.plan {
            Some(plan) => match leaf_rows(&name, plan, &rows) {
                Ok(leaf) => Some(leaf),
                Err(error) => {
                    self.datafusion_error(range, error);
                    None
                }
            },
            None => None,
        };
        let branch_input = leaf.unwrap_or_else(|| rows.clone().fail());
        let reference = self.reference(&rows);
        if let Some(read) = reference {
            self.if_references.push((name.clone(), read));
        }
        let mut branches = Vec::new();
        for case in &cases {
            let output = match &case.subpipeline {
                Some(subpipeline) => {
                    let with_names = self.with_names.len();
                    let output = self.operators(branch_input.clone(), subpipeline.pipe_operators());
                    self.with_names.truncate(with_names);
                    output
                }
                None => branch_input.clone().fail(),
            };
            let at =
                (case.subpipeline.as_ref()).map_or(range, |branch| branch.syntax().text_range());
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
        if !self.same_names(&branches) {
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
        let Some(types) = self.common_types(&branches, at) else {
            return failed();
        };
        let ordered = branches.iter().any(|(branch, _)| !branch.order.is_empty());
        let qualifier = TableReference::bare(name.clone());
        let mut plans = Vec::new();
        for (branch, _) in &branches {
            match self.conformed(branch, &types, ordered, &qualifier) {
                Ok(plan) => plans.push(plan),
                Err(error) => {
                    self.datafusion_error(range, error);
                    return failed();
                }
            }
        }
        let node = selector(&conditions)
            .and_then(|selector| avenger_datafusion_if::if_node(&name, input, selector, plans));
        let node = match node {
            Ok(node) => node,
            Err(error) => {
                self.datafusion_error(range, error);
                return failed();
            }
        };
        let columns = (columns.iter().enumerate())
            .map(|(index, col)| Col {
                name: col.name.clone(),
                column: Column::new(Some(qualifier.clone()), output_name(index)),
                definition: col.definition,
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
            plan: Some(node),
            columns,
            vars: Vec::new(),
            order,
        }
    }

    /// Whether the condition `condition` at `range`, over the input of the schema `input`, is
    /// scalar, or `None` with an error where it reads a column of an enclosing query, or a
    /// subquery of it reads a column of the input.
    fn scalar(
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
    fn same_names(&mut self, branches: &[(Rows, TextRange)]) -> bool {
        let first = &branches[0].0.columns;
        for (index, (branch, at)) in branches.iter().enumerate().skip(1) {
            let n = index + 1;
            if branch.columns.len() != first.len() {
                let count = |n: usize| match n {
                    1 => "1 column".to_string(),
                    n => format!("{n} columns"),
                };
                self.error(
                    *at,
                    format!(
                        "Branch {n} of IF has {} where branch 1 has {}",
                        count(branch.columns.len()),
                        count(first.len())
                    ),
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
                        "Branch {n} of IF has column {} where branch 1 has {}",
                        shown(col),
                        shown(want)
                    ),
                );
                return false;
            }
        }
        true
    }

    /// The common type of each column of the branches, or `None` with an error at `at`.
    fn common_types(&mut self, branches: &[(Rows, TextRange)], at: TextRange) -> Option<Vec<Ty>> {
        let first = &branches[0].0.columns;
        let mut types = Vec::new();
        for (index, want) in first.iter().enumerate() {
            let what = match want.name.is_empty() {
                true => format!("Column {}", index + 1),
                false => format!("Column {}", want.name),
            };
            let mut observed = Vec::new();
            for (branch, _) in branches {
                let arrow = branch.ty(&branch.columns[index])?;
                match Ty::of_arrow(&arrow) {
                    Some(ty) => observed.push((ty, false)),
                    None => {
                        self.error(
                            at,
                            format!(
                                "{what} of IF has the type {arrow}, which avenger-sql doesn't take"
                            ),
                        );
                        return None;
                    }
                }
            }
            match supertype(&observed) {
                Some(ty) => types.push(ty),
                None => {
                    let shown: Vec<String> = (observed.iter())
                        .filter(|(ty, _)| *ty != Ty::Null)
                        .map(|(ty, _)| ty.to_string())
                        .collect();
                    self.error(
                        at,
                        format!(
                            "{what} of the branches of IF has incompatible types: {}",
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
    /// of `types`, under the qualifier `qualifier` and the name of its place, and when `ordered`,
    /// the number of each row in the order of the branch, `NULL` for a branch without one.
    fn conformed(
        &self,
        branch: &Rows,
        types: &[Ty],
        ordered: bool,
        qualifier: &TableReference,
    ) -> Result<LogicalPlan> {
        let plan = branch.plan.clone().expect("the plan of the branch");
        let scope = Scope::of(branch, CONDITION);
        let mut exprs: Vec<Expr> = (branch.columns.iter().zip(types).enumerate())
            .map(|(index, (col, ty))| {
                let value = Expr::Column(col.column.clone());
                let value = self.coerce_to(value, ty, scope).expect("a typed column");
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
    /// variable of the input of an `IF` whose result the scope reads.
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
fn output_name(index: usize) -> String {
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
        })
        .collect();
    let leaf = avenger_datafusion_if::leaf(name, Arc::new(Schema::new(fields)))?;
    let qualifier = TableReference::bare(name);
    let at = |column: &Column| -> Result<Column> {
        let index = schema.index_of_column(column)?;
        Ok(Column::new(
            Some(qualifier.clone()),
            format!("$i{}", index + 1),
        ))
    };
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
            let expr = key.expr.clone().transform(|expr| match expr {
                Expr::Column(column) => Ok(Transformed::yes(Expr::Column(at(&column)?))),
                expr => Ok(Transformed::no(expr)),
            })?;
            Ok(SortExpr {
                expr: expr.data,
                ..key.clone()
            })
        })
        .collect::<Result<_>>()?;
    Ok(Rows {
        plan: Some(leaf),
        columns,
        vars,
        order,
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
