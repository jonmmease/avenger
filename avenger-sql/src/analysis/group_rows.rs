//! `GROUP ROWS`: the rows of the group of a pipe `AGGREGATE`, which a subquery of one of its items
//! reads as its source.
//!
//! The operator plans its items with a frame of the rows of its input and its group expressions.
//! The source `GROUP ROWS` of a subquery of an item reads a leaf of those rows, and a name of a
//! group expression in the subquery reads the keys of the group through a leaf of its own. Each
//! subquery stands in the items as its expression until the operator ends the frame, which
//! replaces it with a column of a node of `avenger-datafusion-group-rows`: the node runs the
//! subqueries once for each group of the input, and joins the aggregate by the keys.

use avenger_datafusion_group_rows::{self as node, GroupSubquery, SubqueryKind};
use avenger_sql_syntax::{
    ast::{self, AstNode},
    SyntaxKind, SyntaxNode, TextRange,
};
use std::sync::Arc;

use datafusion::{
    arrow::datatypes::SchemaRef,
    common::{
        plan_err,
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        Column, DFSchema, JoinType, NullEquality, Result,
    },
    logical_expr::{expr::Exists, Expr, LogicalPlan, LogicalPlanBuilder},
};

use super::{
    build::subquery,
    expr::AGGREGATE_ITEMS,
    query::alias_name,
    rows::{Col, RangeVar, Rows},
    Pass,
};

/// The error of a `GROUP ROWS` that is not the source of the query of an expression subquery.
const NOT_SUPPORTED: &str = "GROUP ROWS is not supported in this (sub)query.";

/// The error of an `IN` subquery over `GROUP ROWS`.
pub(super) const IN: &str = "avenger-sql runs no IN subquery over GROUP ROWS";

/// The error of a name in a subquery over `GROUP ROWS` that reads a column of a query around its
/// aggregate.
pub(super) const ENCLOSING: &str =
    "A subquery over GROUP ROWS reads no column of a query around its pipe AGGREGATE";

/// The error of a subquery over `GROUP ROWS` in an aggregate whose input reads a column of a
/// query around it.
const CORRELATED: &str =
    "avenger-sql runs no GROUP ROWS in a pipe AGGREGATE whose input reads a column of a query around it";

/// The error of a subquery over `GROUP ROWS` in an aggregate of grouping sets.
const GROUPING: &str =
    "avenger-sql runs no GROUP ROWS in a pipe AGGREGATE with GROUPING SETS, ROLLUP, CUBE, or ()";

/// The `GROUP ROWS` of the items of a pipe `AGGREGATE` that the pass plans.
#[derive(Clone)]
pub(super) struct Frame {
    /// The number of the queries around the operator.
    depth: usize,
    /// The rows of the operator's input.
    pub(super) input: Rows,
    /// The group expressions, which the keys of a group hold as the columns `__group_0` and so
    /// on, or `None` for one that failed.
    keys: Vec<Option<Expr>>,
    keys_leaf: String,
    keys_schema: Option<SchemaRef>,
    pub subqueries: Vec<Recorded>,
    /// Calls that bind a COLUMN in this aggregate but draw without reading GROUP ROWS.
    pub field_only_calls: Vec<TextRange>,
    /// For the body of a SQL aggregate function, whose `GROUP ROWS` is the rows of its call.
    body: Option<Body>,
}

/// The `GROUP ROWS` of the body of a SQL aggregate function: a column for each aggregate
/// parameter, named after it, whose value is the argument of the call, plus optional hygienic
/// hidden columns captured from `MEASURE<T>` parameters.
#[derive(Clone)]
struct Body {
    /// The visible parameters' names.
    params: Vec<String>,
    /// Hygienic hidden column names appended after `params` in `columns`.
    hidden: Vec<String>,
    /// The arguments, each under the name of its parameter, over the input of the caller.
    columns: Vec<Expr>,
    /// The schema of the input of the caller, or `None` after an error.
    schema: Option<DFSchema>,
    /// The clause of the body's scope, which holds a subquery of the body, and whether a
    /// subquery over `GROUP ROWS` runs there: in the items of a pipe `AGGREGATE`, or in the
    /// check of the body at its definition.
    clause: &'static str,
    runs: bool,
}

/// The frame of the `GROUP ROWS` of the body of a call of a SQL aggregate function, and the
/// index of the frame of the caller's aggregate, which runs the subqueries over it. The check of
/// the body at its definition has no caller.
pub(super) struct BodyRows {
    frame: Frame,
    caller: Option<usize>,
}

/// A subquery over `GROUP ROWS`, and the expression that stands for it in the items.
#[derive(Clone)]
pub(super) struct Recorded {
    stand_in: Expr,
    pub subquery: GroupSubquery,
    pub range: TextRange,
}

/// A read of `GROUP ROWS` by a subquery: the index of its frame, the name of its leaf, and the
/// columns of the leaf over the operator's input.
#[derive(Clone, Debug)]
pub(crate) struct Read {
    frame: usize,
    leaf: String,
    columns: Vec<Expr>,
}

/// The name of the column of the group expression at `index` in the keys of a group.
fn key_name(index: usize) -> String {
    format!("__group_{index}")
}

/// Whether the source `source` is the first source of the query of an expression subquery, the
/// one place of `GROUP ROWS`.
fn direct(source: &SyntaxNode) -> bool {
    use SyntaxKind::*;
    let Some(from) = (source.ancestors()).find(|node| matches!(node.kind(), FROM_CLAUSE | QUERY))
    else {
        return false;
    };
    // The view of a component, the last statement of its body, whose `GROUP ROWS` is the rows
    // of its call.
    let view = (from.parent())
        .filter(|query| from.kind() == FROM_CLAUSE && query.kind() == QUERY)
        .filter(|query| {
            query
                .parent()
                .is_some_and(|body| body.kind() == COMPONENT_BODY)
                && std::iter::successors(query.next_sibling(), |next| next.next_sibling())
                    .all(|next| ast::Stmt::cast(next).is_none())
        });
    if view.is_some() {
        return true;
    }
    let paren = (from.parent())
        .filter(|query| from.kind() == FROM_CLAUSE && query.kind() == QUERY)
        .and_then(|query| query.parent())
        .filter(|paren| paren.kind() == PAREN_QUERY);
    (paren.and_then(|paren| paren.parent())).is_some_and(|expr| {
        matches!(
            expr.kind(),
            SUBQUERY_EXPR | EXISTS_EXPR | ARRAY_SUBQUERY_EXPR | IN_QUERY
        )
    })
}

/// The pipe operator before the name `at` in the query over `GROUP ROWS` around it that drops
/// the column `name`: the last one before it that gives new columns, or a `DROP` or a `RENAME`
/// of the name.
pub(super) fn dropping_operator(at: &SyntaxNode, name: &str) -> Option<&'static str> {
    use SyntaxKind::*;
    let reads_group_rows = |query: &SyntaxNode| {
        (query.children()).any(|from| {
            from.kind() == FROM_CLAUSE
                && from
                    .children()
                    .any(|source| source.kind() == GROUP_ROWS_SOURCE)
        })
    };
    let op = (at.ancestors()).find(|node| {
        node.parent()
            .is_some_and(|query| query.kind() == QUERY && reads_group_rows(&query))
    })?;
    let names = |op: &SyntaxNode| {
        (op.descendants_with_tokens())
            .filter_map(|element| element.into_token())
            .any(|token| token.text().trim_matches('`').eq_ignore_ascii_case(name))
    };
    std::iter::successors(op.prev_sibling(), SyntaxNode::prev_sibling).find_map(|op| {
        match op.kind() {
            PIPE_SELECT => Some("pipe SELECT"),
            PIPE_AGGREGATE => Some("pipe AGGREGATE"),
            PIPE_PIVOT => Some("pipe PIVOT"),
            PIPE_UNPIVOT => Some("pipe UNPIVOT"),
            PIPE_CALL => Some("pipe CALL"),
            PIPE_MATCH_RECOGNIZE => Some("pipe MATCH_RECOGNIZE"),
            PIPE_DROP if names(&op) => Some("pipe DROP"),
            PIPE_RENAME if names(&op) => Some("pipe RENAME"),
            _ => None,
        }
    })
}

impl Frame {
    pub(super) fn has_keys(&self) -> bool {
        !self.keys.is_empty()
    }
}

impl Pass<'_> {
    /// Begins the frame of the items of an aggregate over `input` by the group expressions
    /// `keys`.
    pub(super) fn begin_group_rows(&mut self, input: &Rows, keys: Vec<Option<Expr>>) {
        let keys_leaf = self.qualifiers.fresh("__group_keys").table().to_string();
        let aliased: Option<Vec<Expr>> = (keys.iter().enumerate())
            .map(|(index, key)| key.clone().map(|key| key.alias(key_name(index))))
            .collect();
        let keys_schema = match (input.schema(), aliased) {
            (Some(schema), Some(keys)) => node::leaf_schema(schema, &keys).ok(),
            _ => None,
        };
        self.group_rows.push(Frame {
            depth: self.outers.len(),
            input: input.clone(),
            keys,
            keys_leaf,
            keys_schema,
            subqueries: Vec::new(),
            field_only_calls: Vec::new(),
            body: None,
        });
    }

    /// Ends the frame of the items of the aggregate, with the subqueries over `GROUP ROWS` that
    /// they hold.
    pub(super) fn end_group_rows(&mut self) -> Frame {
        self.group_rows.pop().expect("the frame of the aggregate")
    }

    /// The rows of the source `GROUP ROWS`: those of the input of the aggregate whose item holds
    /// the subquery, as a leaf of the node, with the range variables of the input or the range
    /// variable of the alias.
    pub(super) fn group_rows_source(&mut self, source: &ast::GroupRowsSource) -> Rows {
        let range = source.syntax().text_range();
        let failed = || Rows::failed(Vec::new(), Vec::new());
        if let Some(input) = self.component_input(source.syntax()) {
            return self.close(input, alias_name(source.alias()), false, range);
        }
        let Some(outer) = (self.outers.last()).filter(|_| direct(source.syntax())) else {
            self.error(range, NOT_SUPPORTED);
            return failed();
        };
        let clause = outer.clause;
        let depth = self.outers.len() - 1;
        let index = (self.group_rows.iter()).rposition(|frame| frame.depth == depth);
        let body = index.and_then(|index| self.group_rows[index].body.as_ref());
        let allowed = match body {
            Some(body) => clause == body.clause && body.runs,
            None => clause == AGGREGATE_ITEMS,
        };
        if !allowed {
            let message = format!("GROUP ROWS is not allowed in {clause}");
            self.error(range, message);
            return failed();
        }
        let Some(index) = index else {
            self.error(range, NOT_SUPPORTED);
            return failed();
        };
        let alias = alias_name(source.alias());
        if self.group_rows[index].body.is_some() {
            return self.body_rows(index, alias, range);
        }
        let input = self.group_rows[index].input.clone();
        let Some(plan) = input.plan.clone() else {
            return match alias {
                Some(alias) => self.close(input, Some(alias), false, range),
                None => input,
            };
        };
        // A column for each column of the input's plan, hidden columns too, under a name of its
        // own, since two columns of the plan can share a name under two qualifiers.
        let leaf = self.qualifiers.fresh("__group_rows").table().to_string();
        let schema = plan.schema().clone();
        let columns: Vec<Expr> = (schema.columns().into_iter().enumerate())
            .map(|(index, column)| Expr::Column(column).alias(format!("__c{index}")))
            .collect();
        let scan = node::leaf_schema(&schema, &columns).and_then(|data| node::leaf(&leaf, data));
        let scan = match scan {
            Ok(scan) => scan,
            Err(error) => {
                self.datafusion_error(range, error);
                return failed();
            }
        };
        let remap = |column: &Column| match schema.index_of_column(column) {
            Ok(index) => Column::new(Some(leaf.clone()), format!("__c{index}")),
            Err(_) => column.clone(),
        };
        let col = |col: &Col| Col {
            column: remap(&col.column),
            ..col.clone()
        };
        let vars = (input.vars.iter())
            .map(|var| RangeVar {
                columns: var.columns.iter().map(col).collect(),
                value: var.value.as_ref().map(remap),
                ..var.clone()
            })
            .collect();
        let rows = Rows::new(scan, input.columns.iter().map(col).collect(), vars);
        if let Some(outer) = self.outers.last_mut() {
            outer.group_rows = Some(Read {
                frame: index,
                leaf,
                columns,
            });
        }
        match alias {
            Some(alias) => self.close(rows, Some(alias), false, range),
            None => rows,
        }
    }

    /// The rows of the `GROUP ROWS` of the body of the frame at `index`: a leaf with a column for
    /// each aggregate parameter, under the range variable of `alias` when it has one.
    fn body_rows(
        &mut self,
        index: usize,
        alias: Option<(String, TextRange)>,
        range: TextRange,
    ) -> Rows {
        let body = self.group_rows[index].body.as_ref().expect("a body");
        let (params, hidden, columns, schema) = (
            body.params.clone(),
            body.hidden.clone(),
            body.columns.clone(),
            body.schema.clone(),
        );
        let leaf = self.qualifiers.fresh("__group_rows").table().to_string();
        let col = |name: &String, column: Column| Col {
            origins: Vec::new(),
            name: name.clone(),
            column,
            definition: None,
            description: None,
            record: self.param_record(name),
            open_bound: self.param_bound(name),
        };
        let scan = schema.map(|schema| {
            node::leaf_schema(&schema, &columns).and_then(|data| node::leaf(&leaf, data))
        });
        let rows = match scan {
            Some(Ok(scan)) => {
                let cols = (params.iter())
                    .map(|name| col(name, Column::new(Some(leaf.clone()), name)))
                    .collect();
                let hidden_cols = (hidden.iter())
                    .map(|name| Column::new(Some(leaf.clone()), name))
                    .collect();
                if let Some(outer) = self.outers.last_mut() {
                    outer.group_rows = Some(Read {
                        frame: index,
                        leaf,
                        columns,
                    });
                }
                Rows {
                    hidden: hidden_cols,
                    ..Rows::new(scan, cols, Vec::new())
                }
            }
            Some(Err(error)) => {
                self.datafusion_error(range, error);
                return Rows::failed(Vec::new(), Vec::new());
            }
            None => {
                let cols = params.iter().map(|name| col(name, Column::from_name(name)));
                Rows::failed(cols.collect(), Vec::new())
            }
        };
        match alias {
            Some(alias) => self.close(rows, Some(alias), false, range),
            None => rows,
        }
    }

    /// The frame of the `GROUP ROWS` of `body`, the body of a SQL aggregate function, whose
    /// aggregate parameters take the arguments of `params`, for a call in `scope`, or `None` for
    /// a body without `GROUP ROWS`. The check of the body at its definition plans it in the
    /// clause `check`, which a body without a check apart from its calls leaves out.
    pub(super) fn begin_body_rows(
        &mut self,
        reads: bool,
        params: Vec<(String, Expr)>,
        hidden: Vec<(String, Expr)>,
        scope: super::expr::Scope,
        check: Option<&str>,
    ) -> Option<BodyRows> {
        if !reads {
            return None;
        }
        let depth = self.outers.len();
        let caller = (scope.clause == AGGREGATE_ITEMS)
            .then(|| (self.group_rows.iter()).rposition(|frame| frame.depth == depth))
            .flatten();
        let runs = caller.is_some() || Some(scope.clause) == check;
        let (names, mut columns): (Vec<String>, Vec<Expr>) = (params.into_iter())
            .map(|(name, arg)| (name.clone(), arg.alias(name)))
            .unzip();
        let mut hidden_names = Vec::with_capacity(hidden.len());
        for (name, arg) in hidden {
            hidden_names.push(name.clone());
            columns.push(arg.alias(name));
        }
        let frame = Frame {
            depth: 0,
            input: Rows::failed(Vec::new(), Vec::new()),
            keys: Vec::new(),
            keys_leaf: self.qualifiers.fresh("__group_keys").table().to_string(),
            keys_schema: None,
            subqueries: Vec::new(),
            field_only_calls: Vec::new(),
            body: Some(Body {
                params: names,
                hidden: hidden_names,
                columns,
                schema: scope.schema.cloned(),
                clause: scope.clause,
                runs,
            }),
        };
        Some(BodyRows { frame, caller })
    }

    /// join_keys resolves a group key locally, even when it passes through a function argument.
    pub(super) fn is_group_key(&self, column: &Column) -> bool {
        self.group_rows
            .iter()
            .any(|frame| is_key_column(column, &frame.keys_leaf))
            || self
                .caller_group_keys
                .iter()
                .any(|leaf| is_key_column(column, leaf))
    }

    /// The result of `plan`, which plans the body of a function apart from the frames of the
    /// caller, with `rows`, the frame of the body's `GROUP ROWS`. The subqueries over it go to
    /// the frame of the caller's aggregate.
    pub(super) fn with_body_rows<R>(
        &mut self,
        rows: Option<BodyRows>,
        plan: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let saved = std::mem::take(&mut self.group_rows);
        let depth = self.caller_group_keys.len();
        self.caller_group_keys
            .extend(saved.iter().map(|frame| frame.keys_leaf.clone()));
        let caller = rows.map(|rows| {
            self.group_rows.push(rows.frame);
            rows.caller
        });
        let result = plan(self);
        let frame = caller.and_then(|_| self.group_rows.pop());
        self.caller_group_keys.truncate(depth);
        self.group_rows = saved;
        if let (Some(mut frame), Some(Some(caller))) = (frame, caller) {
            let target = &mut self.group_rows[caller];
            for mut recorded in frame.subqueries.drain(..) {
                recorded.subquery.name = format!("__value_{}", target.subqueries.len());
                target.subqueries.push(recorded);
            }
        }
        result
    }

    /// Whether `name` is an aggregate parameter of a function whose `GROUP ROWS` the subquery
    /// that the pass plans reads. Inside the subquery, the name is a column of the rows and not
    /// the argument of the call.
    pub(crate) fn group_rows_param(&self, name: &str) -> bool {
        (self.outers.iter())
            .filter_map(|outer| outer.group_rows.as_ref())
            .filter_map(|read| self.group_rows.get(read.frame)?.body.as_ref())
            .any(|body| {
                body.params
                    .iter()
                    .any(|param| param.eq_ignore_ascii_case(name))
            })
    }

    /// The name `names` at `at`, which reads `expr` of the input of the aggregate of `read` from
    /// a subquery over its `GROUP ROWS` in the clause `clause`: each column of a group expression
    /// as an outer reference to the key of the group, which [`join_keys`] reads from the leaf of
    /// the keys, and an error for another column.
    pub(crate) fn group_key(
        &mut self,
        expr: Expr,
        read: &Read,
        names: &[String],
        at: TextRange,
        clause: &str,
    ) -> Option<Expr> {
        let frame = &self.group_rows[read.frame];
        let (keys, keys_leaf, schema) = (&frame.keys, &frame.keys_leaf, &frame.keys_schema);
        let mut missing = false;
        let replaced = expr.transform_up(|expr| {
            let Expr::Column(column) = &expr else {
                return Ok(Transformed::no(expr));
            };
            let index = (keys.iter())
                .position(|key| matches!(key, Some(Expr::Column(key)) if key == column));
            let (Some(index), Some(schema)) = (index, schema) else {
                missing = true;
                return Ok(Transformed::no(expr));
            };
            let field = Arc::new(schema.field(index).clone());
            let key = Column::new(Some(keys_leaf.clone()), key_name(index));
            Ok(Transformed::yes(Expr::OuterReferenceColumn(field, key)))
        });
        match (replaced, missing) {
            (Ok(replaced), false) => Some(replaced.data),
            (Ok(_), true) => {
                let name = names.join(".");
                let message = format!(
                    "{clause} expression references {name} which is neither grouped nor aggregated"
                );
                self.error(at, message);
                None
            }
            (Err(error), _) => {
                self.datafusion_error(at, error);
                None
            }
        }
    }

    /// The value of the one column of the rows `rows` of a subquery over the `GROUP ROWS` of
    /// `read`, as the item of the aggregate reads it.
    pub(crate) fn group_rows_value(
        &mut self,
        rows: Rows,
        read: Read,
        range: TextRange,
    ) -> Option<Expr> {
        let column = Expr::Column(rows.columns[0].column.clone());
        let plan = LogicalPlanBuilder::from(rows.plan?)
            .project(vec![column])
            .and_then(|builder| builder.build());
        match plan {
            Ok(plan) => Some(self.record_group_rows(plan, SubqueryKind::Scalar, read, range)),
            Err(error) => {
                self.datafusion_error(range, error);
                None
            }
        }
    }

    /// Whether the rows `rows` of a subquery over the `GROUP ROWS` of `read` are any.
    pub(crate) fn group_rows_exists(
        &mut self,
        rows: Rows,
        read: Read,
        range: TextRange,
    ) -> Option<Expr> {
        Some(self.record_group_rows(rows.plan?, SubqueryKind::Exists, read, range))
    }

    /// The array of the values of the one column of the rows `rows` of a subquery over the
    /// `GROUP ROWS` of `read`, in their order. As in GoogleSQL, a group whose subquery gives no
    /// rows has the array `NULL`.
    pub(crate) fn group_rows_array(
        &mut self,
        rows: Rows,
        read: Read,
        range: TextRange,
    ) -> Option<Expr> {
        let (plan, list) = self.array_values(rows, range)?;
        let value = self.record_group_rows(plan, SubqueryKind::Scalar, read, range);
        Some(crate::library::structure::positional(value, list))
    }

    /// Whether the input `input` of the aggregate of `frame` reads a column of a query around
    /// the aggregate, which an error reports at each subquery over `GROUP ROWS`. A read of a key
    /// of an enclosing `GROUP ROWS` joins its leaf.
    pub(super) fn correlated_group_rows(&mut self, frame: &Frame, input: &LogicalPlan) -> bool {
        let keys: Vec<&str> = (self.group_rows.iter())
            .map(|frame| frame.keys_leaf.as_str())
            .collect();
        let correlated = (input.all_out_ref_exprs().iter())
            .any(|expr| !keys.iter().any(|keys_leaf| is_key(expr, keys_leaf)));
        if correlated {
            for recorded in &frame.subqueries {
                self.error(recorded.range, CORRELATED);
            }
        }
        correlated
    }

    /// Records the subquery `plan` of the kind `kind` over the `GROUP ROWS` of `read` in its
    /// frame, and gives the expression that stands for it in the items.
    fn record_group_rows(
        &mut self,
        plan: LogicalPlan,
        kind: SubqueryKind,
        read: Read,
        range: TextRange,
    ) -> Expr {
        let frame = &mut self.group_rows[read.frame];
        let stand_in = match kind {
            SubqueryKind::Scalar => Expr::ScalarSubquery(subquery(plan.clone())),
            SubqueryKind::Exists => Expr::Exists(Exists::new(subquery(plan.clone()), false)),
        };
        frame.subqueries.push(Recorded {
            stand_in: stand_in.clone(),
            subquery: GroupSubquery {
                name: format!("__value_{}", frame.subqueries.len()),
                kind,
                leaf: read.leaf,
                columns: read.columns,
                plan,
            },
            range,
        });
        stand_in
    }

    /// The items `exprs` of the aggregate of `frame`, with each subquery over `GROUP ROWS` the
    /// column of its value under the qualifier `alias`, or `None` after an error. An aggregate
    /// of grouping sets is an error, which `grouping` tells.
    pub(super) fn group_rows_items(
        &mut self,
        frame: &Frame,
        exprs: Vec<Option<Expr>>,
        alias: &str,
        grouping: bool,
    ) -> Option<Vec<Option<Expr>>> {
        if grouping {
            for recorded in &frame.subqueries {
                self.error(recorded.range, GROUPING);
            }
            return None;
        }
        let replaced = (exprs.into_iter())
            .map(|expr| {
                expr.map(|expr| {
                    expr.transform_up(|expr| {
                        let found =
                            (frame.subqueries.iter()).find(|recorded| recorded.stand_in == expr);
                        Ok(match found {
                            Some(recorded) => Transformed::yes(Expr::Column(Column::new(
                                Some(alias),
                                &recorded.subquery.name,
                            ))),
                            None => Transformed::no(expr),
                        })
                    })
                    .map(|transformed| transformed.data)
                })
                .transpose()
            })
            .collect::<Result<Vec<_>>>();
        replaced.ok()
    }
}

/// `plan`, the aggregate of `input` by the group expressions `keys`, joined by the keys, `NULL`
/// equal to `NULL`, with the node of the subqueries of `frame` under the qualifier `alias`.
pub(super) fn join_group_rows(
    plan: LogicalPlan,
    input: LogicalPlan,
    keys: &[Expr],
    frame: Frame,
    alias: &str,
) -> Result<LogicalPlan> {
    let aliased = (keys.iter().enumerate())
        .map(|(index, key)| key.clone().alias(key_name(index)))
        .collect();
    let subqueries = (frame.subqueries.into_iter())
        .map(|recorded| {
            let plan = match &frame.keys_schema {
                Some(schema) => join_keys(recorded.subquery.plan, &frame.keys_leaf, schema)?,
                None => recorded.subquery.plan,
            };
            Ok(GroupSubquery {
                plan,
                ..recorded.subquery
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let node = node::group_rows(input, aliased, &frame.keys_leaf, subqueries)?;
    let node = LogicalPlanBuilder::from(node).alias(alias)?.build()?;
    let builder = LogicalPlanBuilder::from(plan.clone());
    let builder = match keys.is_empty() {
        true => builder.cross_join(node)?,
        false => {
            let left: Vec<Column> = plan.schema().columns()[..keys.len()].to_vec();
            let right: Vec<Column> = (0..keys.len())
                .map(|index| Column::new(Some(alias), key_name(index)))
                .collect();
            builder.join_detailed(
                node,
                JoinType::Left,
                (left, right),
                None,
                NullEquality::NullEqualsNull,
            )?
        }
    };
    builder.build()
}

/// Whether `expr` is an outer reference to a column of the leaf of the keys `keys_leaf`.
fn is_key(expr: &Expr, keys_leaf: &str) -> bool {
    matches!(expr, Expr::OuterReferenceColumn(_, column) if is_key_column(column, keys_leaf))
}

/// Whether `plan` reads a key of the leaf `keys_leaf` as an outer reference, in its subqueries
/// too.
fn plan_reads_key(plan: &LogicalPlan, keys_leaf: &str) -> bool {
    let mut found = false;
    let _ = plan.apply_with_subqueries(|node| {
        found = (node.expressions().iter()).any(|expr| {
            expr.exists(|expr| Ok(is_key(expr, keys_leaf)))
                .unwrap_or(false)
        });
        Ok(match found {
            true => TreeNodeRecursion::Stop,
            false => TreeNodeRecursion::Continue,
        })
    });
    found
}

/// Whether an expression of `node` reads a key of the leaf `keys_leaf`, itself or in one of its
/// subqueries.
fn node_reads_key(node: &LogicalPlan, keys_leaf: &str) -> bool {
    node.expressions().iter().any(|expr| {
        expr.exists(|expr| {
            Ok(match expr {
                Expr::ScalarSubquery(subquery) => plan_reads_key(&subquery.subquery, keys_leaf),
                Expr::Exists(exists) => plan_reads_key(&exists.subquery.subquery, keys_leaf),
                Expr::InSubquery(in_subquery) => {
                    plan_reads_key(&in_subquery.subquery.subquery, keys_leaf)
                }
                expr => is_key(expr, keys_leaf),
            })
        })
        .unwrap_or(false)
    })
}

/// `plan`, a subquery over `GROUP ROWS`, with the keys of its group: each node whose expressions
/// read a key, itself or through a subquery, reads its first input joined with the leaf of the
/// keys `keys_leaf` of the schema `schema`, which holds one row in each run of the node. An
/// expression of the node reads the key as a column of the join, and a subquery of the node
/// as an outer reference to it, which DataFusion decorrelates as it does any other.
///
/// DataFusion runs an uncorrelated scalar subquery apart from the plan that holds it, before
/// the plan runs, so a read of a key can't be a subquery over its leaf.
fn join_keys(plan: LogicalPlan, keys_leaf: &str, schema: &SchemaRef) -> Result<LogicalPlan> {
    plan.transform_up(|node| {
        if !node_reads_key(&node, keys_leaf) {
            return Ok(Transformed::no(node));
        }
        let original = Arc::clone(node.schema());
        let mut inputs: Vec<LogicalPlan> = node.inputs().into_iter().cloned().collect();
        let Some(first) = inputs.first_mut() else {
            return plan_err!("a read of a key of GROUP ROWS in a node without an input");
        };
        let keys = node::leaf(keys_leaf, Arc::clone(schema))?;
        *first = LogicalPlanBuilder::from(first.clone())
            .cross_join(keys)?
            .build()?;
        let old = node.expressions();
        let mut exprs = (old.iter().cloned())
            .map(|expr| {
                expr.transform_up(|expr| match expr {
                    Expr::OuterReferenceColumn(_, column) if is_key_column(&column, keys_leaf) => {
                        Ok(Transformed::yes(Expr::Column(column)))
                    }
                    expr => Ok(Transformed::no(expr)),
                })
                .map(|transformed| transformed.data)
            })
            .collect::<Result<Vec<_>>>()?;
        // The columns of an aggregate and of a window keep the names that the plan above reads.
        if matches!(node, LogicalPlan::Aggregate(_) | LogicalPlan::Window(_)) {
            for (expr, old) in exprs.iter_mut().zip(&old) {
                let name = old.schema_name().to_string();
                if expr.schema_name().to_string() != name {
                    *expr = expr.clone().alias(name);
                }
            }
        }
        let joined = node.with_new_exprs(exprs, inputs)?;
        // A node that passes on its input's columns drops those of the keys.
        let joined = match joined.schema().fields().len() == original.fields().len() {
            true => joined,
            false => {
                let columns = original.columns().into_iter().map(Expr::Column);
                LogicalPlanBuilder::from(joined).project(columns)?.build()?
            }
        };
        Ok(Transformed::yes(joined))
    })
    .map(|transformed| transformed.data)
}

/// Whether `column` is a column of the leaf of the keys `keys_leaf`.
fn is_key_column(column: &Column, keys_leaf: &str) -> bool {
    (column.relation.as_ref()).is_some_and(|relation| relation.table() == keys_leaf)
}
