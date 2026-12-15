//! Ordered lexical bindings for scalar WITH expressions.

use super::{
    build::subquery,
    expr::Scope,
    model::{self, Definition},
    Pass,
};
use crate::library;
use avenger_sql_syntax::{
    ast::{self, AstNode},
    TextRange,
};
use datafusion::{
    arrow::datatypes::{DataType, Field},
    functions::core::expr_fn as core,
    functions_nested::expr_fn::make_array,
    logical_expr::{Expr, LogicalPlan, LogicalPlanBuilder},
};

pub(super) fn variable(id: &str, ty: DataType) -> Expr {
    use datafusion::logical_expr::expr::LambdaVariable;
    Expr::LambdaVariable(LambdaVariable::new(
        id.to_owned(),
        Some(Field::new(id, ty, true).into()),
    ))
}

pub(super) fn bind(id: String, value: Expr, body: Expr) -> Expr {
    use datafusion::{
        functions_nested::expr_fn::{array_element, array_transform},
        logical_expr::{expr::Lambda, lit},
    };
    array_element(
        array_transform(
            make_array(vec![value]),
            Expr::Lambda(Lambda::new(vec![id], body)),
        ),
        lit(1i64),
    )
}

pub(super) struct Local {
    column: model::Column,
    id: String,
    value: Expr,
    frame: usize,
    bodies: usize,
    depth: usize,
}

impl Pass<'_> {
    pub(super) fn unexpected_lambda(&mut self, arg: &ast::LambdaArg) {
        self.error(arg.thin_arrow().map_or_else(||arg.syntax().text_range(),|t| t.text_range()), "A lambda is only valid as the second argument of ARRAY_FILTER, ARRAY_TRANSFORM or ARRAY_INCLUDES");
    }

    pub(super) fn reads_local(&self, e: &Expr) -> bool {
        use datafusion::common::tree_node::TreeNode;
        e.exists(|e| {
            Ok(matches!(e, Expr::LambdaVariable(v) if self.locals.iter().any(|l| l.id == v.name)))
        })
        .unwrap_or(false)
    }

    /// Keep a subquery's final projection inside the lexical scope. The scalar
    /// subquery returns its inputs in a struct. A null struct means no row,
    /// distinct from a row in which every column is null.
    pub(super) fn with_subquery(
        &mut self,
        plan: &LogicalPlan,
        range: TextRange,
    ) -> Option<Option<Expr>> {
        use datafusion::{
            common::tree_node::{Transformed, TreeNode},
            logical_expr::lit,
        };
        if self.locals.is_empty() {
            return None;
        }
        let LogicalPlan::Projection(p) = plan else {
            return None;
        };
        let value = p.expr.first()?.clone().unalias();
        if !self.reads_local(&value) {
            return None;
        }
        // Lifting the projection would strand an inner query's references
        // to its immediate parent. Reject that shape before decorrelation.
        let nested_correlation = value
            .exists(|e| {
                Ok(match e {
                    Expr::ScalarSubquery(q) => !q.outer_ref_columns.is_empty(),
                    Expr::Exists(q) => !q.subquery.outer_ref_columns.is_empty(),
                    Expr::InSubquery(q) => !q.subquery.outer_ref_columns.is_empty(),
                    _ => false,
                })
            })
            .unwrap_or(false);
        if nested_correlation || !plan.all_out_ref_exprs().is_empty() {
            self.error(
                range,
                "A subquery reading a WITH variable cannot also be correlated",
            );
            return Some(None);
        }
        let id = format!("$row_{}", usize::from(range.start()));
        let build = || -> datafusion::common::Result<_> {
            let mut fields = vec![lit("present"), lit(true)];
            let refs = value.column_refs();
            let schema = p.input.schema();
            for (i, column) in schema.columns().into_iter().enumerate() {
                if refs.contains(&column) {
                    fields.extend([lit(format!("c{i}")), Expr::Column(column)]);
                }
            }
            let rows = LogicalPlanBuilder::from(p.input.as_ref().clone())
                .project(vec![core::named_struct(fields).alias(&id)])?
                .build()?;
            let row = variable(&id, rows.schema().field(0).data_type().clone());
            let value = value
                .transform_up(|e| match e {
                    Expr::Column(c) => Ok(Transformed::yes(core::get_field(
                        row.clone(),
                        format!("c{}", schema.index_of_column(&c)?),
                    ))),
                    _ => Ok(Transformed::no(e)),
                })?
                .data;
            let body = datafusion::logical_expr::case(row.is_not_null())
                .when(lit(true), value)
                .end()?;
            Ok(bind(
                id,
                library::subquery::nullable(Expr::ScalarSubquery(subquery(rows))),
                body,
            ))
        };
        Some(build().map_err(|e| self.datafusion_error(range, e)).ok())
    }

    /// A transform over a singleton list gives the body one lexical slot per row.
    /// The input is evaluated even when the lambda ignores it, and remains inside
    /// the surrounding CASE branch. A later binding can close over earlier slots.
    pub(super) fn with_expr(&mut self, w: &ast::WithExpr, scope: Scope) -> Option<Expr> {
        use datafusion::common::tree_node::TreeNode;
        let frame = self.locals.len();
        let result = (|| {
            for binding in w.with_bindings() {
                let name = binding.name()?;
                let at = name.syntax().text_range();
                let value = self.child(binding.expr(), scope)?;
                let column = model::Column {
                    name: name.text()?,
                    qualifiers: vec![],
                    definition: Some(at),
                    ty: Some(self.type_of(&value, scope)?),
                    description: None,
                };
                self.use_name(at, Definition::Column(column.clone()));
                self.locals.push(Local {
                    column,
                    id: format!("$with_{}_{}", usize::from(at.start()), self.locals.len()),
                    value,
                    frame,
                    bodies: self.bodies,
                    depth: self.outers.len(),
                });
            }
            let mut body = self.child(w.expr(), scope)?;
            while self.locals.len() > frame {
                let local = self.locals.pop().expect("binding of this WITH");
                let illegal = body
                    .exists(|e| {
                        if matches!(e, Expr::AggregateFunction(_) | Expr::WindowFunction(_)) {
                            e.exists(|v| {
                                Ok(matches!(v, Expr::LambdaVariable(v) if v.name == local.id))
                            })
                        } else {
                            Ok(false)
                        }
                    })
                    .unwrap_or(false);
                if illegal {
                    let name = &local.column.name;
                    let message = format!("WITH variable {name} cannot be used in an aggregate or analytic function argument");
                    self.error(w.syntax().text_range(), message);
                    return None;
                }
                body = bind(local.id, local.value, body);
            }
            Some(body)
        })();
        self.locals.truncate(frame);
        result
    }

    pub(super) fn local_path(
        &mut self,
        names: &[String],
        refs: &[ast::NameRef],
        scope: Scope,
    ) -> Option<Option<Expr>> {
        let first = &names[0];
        let local = self
            .locals
            .iter()
            .rev()
            .find(|local| {
                local.bodies == self.bodies && local.column.name.eq_ignore_ascii_case(first)
            })
            .filter(|local| {
                local.depth == self.outers.len()
                    || !(self.outers.iter().skip(local.depth + 1).any(|s| {
                        s.columns.iter().any(|c| c.name.eq_ignore_ascii_case(first))
                            || s.vars.iter().any(|v| v.name.eq_ignore_ascii_case(first))
                    }) || scope
                        .columns
                        .iter()
                        .any(|c| c.name.eq_ignore_ascii_case(first))
                        || scope
                            .vars
                            .iter()
                            .any(|v| v.name.eq_ignore_ascii_case(first)))
            })?;
        let at = refs[0].syntax().text_range();
        if self.locals[local.frame..]
            .iter()
            .filter(|other| {
                other.frame == local.frame && other.column.name.eq_ignore_ascii_case(first)
            })
            .count()
            > 1
        {
            self.error(at, format!("WITH variable {first} is ambiguous"));
            return Some(None);
        }
        let expr = variable(&local.id, local.column.ty.clone()?);
        self.use_name(at, Definition::Column(local.column.clone()));
        Some(
            names
                .iter()
                .zip(refs)
                .skip(1)
                .try_fold(expr, |expr, (name, reference)| {
                    self.field(expr, name, reference.syntax().text_range(), scope)
                }),
        )
    }
}
