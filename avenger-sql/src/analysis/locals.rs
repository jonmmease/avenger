//! Lexical bindings for scalar WITH expressions and lambda parameters.

mod sort;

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
    arrow::datatypes::{DataType, Field, FieldRef},
    common::ExprSchema,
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

pub(super) fn variable_field(id: &str, field: &Field) -> Expr {
    use datafusion::logical_expr::expr::LambdaVariable;
    Expr::LambdaVariable(LambdaVariable::new(
        id.to_owned(),
        Some(field.clone().with_name(id).with_nullable(true).into()),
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

fn header(lambda: &ast::LambdaArg) -> TextRange {
    match (lambda.l_paren(), lambda.r_paren()) {
        (Some(left), Some(right)) => left.text_range().cover(right.text_range()),
        _ => lambda.names().next().map_or(lambda.range(), |n| n.range()),
    }
}

// The seed fixes every field by position. A struct constructor may use
// literal coercions in individual fields. Array element types must match
// exactly, except for struct field names and Avenger's interval promotion.
fn fits_state(actual: &library::Ty, expr: Option<&Expr>, target: &library::Ty) -> bool {
    use library::Ty;
    match (actual, target) {
        (Ty::Struct(from), Ty::Struct(to)) => {
            from.len() == to.len()
                && from
                    .iter()
                    .zip(to)
                    .enumerate()
                    .all(|(i, ((_, a), (_, b)))| {
                        let field = match expr {
                            Some(Expr::ScalarFunction(f)) if f.name() == "named_struct" => {
                                f.args.get(2 * i + 1)
                            }
                            _ => None,
                        };
                        fits_state(a, field, b)
                    })
        }
        (Ty::Array(a), Ty::Array(b)) if a.contains_struct() && b.contains_struct() => {
            a.generalize()
                .arrow()
                .equals_datatype(&b.generalize().arrow())
                && fits_state(a, None, b)
        }
        _ => library::inference::Input::new(actual.clone(), expr)
            .cost(target)
            .is_some(),
    }
}

enum LambdaResult {
    State { seeded: bool },
    Finish,
    Apply,
    Predicate,
    Map,
}

#[derive(Clone)]
enum Binding {
    With(Expr, Field),
    Parameter(Expr),
}

impl Local {
    fn expr(&self) -> Option<Expr> {
        Some(match &self.kind {
            Binding::With(_, field) => crate::library::form::preserve_field(
                variable(&self.id, field.data_type().clone()),
                field,
            ),
            Binding::Parameter(value) => value.clone(),
        })
    }
}

#[derive(Clone)]
pub(super) struct Local {
    column: model::Column,
    id: String,
    kind: Binding,
    frame: usize,
    bodies: usize,
    depth: usize,
}

impl Pass<'_> {
    pub(super) fn push_match_local(
        &mut self,
        name: String,
        at: TextRange,
        expr: Expr,
        field: Field,
        frame: usize,
    ) {
        let column = model::Column {
            name,
            qualifiers: vec![],
            definition: Some(at),
            ty: Some(field),
            description: None,
        };
        self.use_name(at, Definition::Column(column.clone()));
        self.locals.push(Local {
            column,
            id: format!("$match_{}_{}", usize::from(at.start()), self.locals.len()),
            kind: Binding::Parameter(expr),
            frame,
            bodies: self.bodies,
            depth: self.outers.len(),
        });
    }

    pub(super) fn unexpected_lambda(&mut self, arg: &ast::LambdaArg) {
        let at = arg
            .thin_arrow()
            .map_or_else(|| arg.syntax().text_range(), |token| token.text_range());
        self.error(at, "This argument does not accept a lambda. Use a lambda in a call such as ARRAY_FILTER(items, x -> x IS NOT NULL)");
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
        self.with_expr_typed(w, None, scope)
    }

    pub(super) fn with_expr_typed(
        &mut self,
        w: &ast::WithExpr,
        expected: Option<super::expr::Expected<'_>>,
        scope: Scope,
    ) -> Option<Expr> {
        use datafusion::common::tree_node::TreeNode;
        let frame = self.locals.len();
        let saved_narrowing = self.narrowing_stack.clone();
        let mut scoped_narrow = scope.narrowings.cloned();
        let result = (|| {
            for binding in w.with_bindings() {
                let name = binding.name()?;
                let at = name.syntax().text_range();
                let cur_scope = Scope {
                    narrowings: scoped_narrow.as_ref().filter(|n| !n.is_empty()),
                    ..scope
                };
                let value = self.child(binding.expr(), cur_scope)?;
                let value_field = self.field_of(&value, cur_scope)?;
                let name_text = name.text()?;
                let column = model::Column {
                    name: name_text.clone(),
                    qualifiers: vec![],
                    definition: Some(at),
                    ty: Some(value_field.clone()),
                    description: None,
                };
                self.use_name(at, Definition::Column(column.clone()));
                self.locals.push(Local {
                    column,
                    id: format!("$with_{}_{}", usize::from(at.start()), self.locals.len()),
                    kind: Binding::With(value, value_field),
                    frame,
                    bodies: self.bodies,
                    depth: self.outers.len(),
                });
                if let Some(n) = &mut scoped_narrow {
                    n.shadow([name_text.as_str()]);
                }
                for frame_n in &mut self.narrowing_stack {
                    frame_n.shadow([name_text.as_str()]);
                }
            }
            let body_scope = Scope {
                narrowings: scoped_narrow.as_ref().filter(|n| !n.is_empty()),
                ..scope
            };
            let mut body = w
                .expr()
                .and_then(|e| self.typed_child(&e, expected, body_scope))?;
            let body_field = self.field_of(&body, body_scope);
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
                let Binding::With(value, _) = local.kind else {
                    unreachable!("WITH bindings only")
                };
                body = bind(local.id, value, body);
            }
            if let Some(bf) = body_field.as_ref() {
                body = crate::library::form::preserve_field(body, bf);
            }
            Some(body)
        })();
        self.locals.truncate(frame);
        self.narrowing_stack = saved_narrowing;
        result
    }

    pub(super) fn has_local(&self, name: &str) -> bool {
        self.locals.iter().any(|local| {
            local.bodies == self.bodies && local.column.name.eq_ignore_ascii_case(name)
        })
    }

    fn find_local(&self, name: &str, scope: Scope) -> Option<&Local> {
        self.locals
            .iter()
            .rev()
            .find(|local| {
                local.bodies == self.bodies && local.column.name.eq_ignore_ascii_case(name)
            })
            .filter(|local| {
                local.depth == self.outers.len()
                    || !(self.outers.iter().skip(local.depth + 1).any(|s| {
                        s.columns.iter().any(|c| c.named(name))
                            || s.vars.iter().any(|v| v.name.eq_ignore_ascii_case(name))
                    }) || scope.columns.iter().any(|c| c.named(name))
                        || scope.vars.iter().any(|v| v.name.eq_ignore_ascii_case(name)))
            })
    }

    pub(super) fn local_expr_by_name(&self, name: &str, scope: Scope) -> Option<Expr> {
        self.find_local(name, scope)?.expr()
    }

    pub(super) fn local_path(
        &mut self,
        names: &[String],
        refs: &[ast::NameRef],
        scope: Scope,
    ) -> Option<Option<Expr>> {
        let first = &names[0];
        let local = self.find_local(first, scope)?;
        let at = refs[0].syntax().text_range();
        if self.locals[local.frame..]
            .iter()
            .filter(|other| {
                other.frame == local.frame && other.column.name.eq_ignore_ascii_case(first)
            })
            .count()
            > 1
        {
            let noun = if matches!(local.kind, Binding::Parameter(_)) {
                "Array element field"
            } else {
                "WITH variable"
            };
            self.error(at, format!("{noun} {first} is ambiguous"));
            return Some(None);
        }
        let expr = local.expr()?;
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

impl Pass<'_> {
    pub(super) fn in_lambda(&self) -> bool {
        self.locals
            .iter()
            .any(|local| matches!(local.kind, Binding::Parameter(_)))
    }

    pub(super) fn apply_lambda(
        &mut self,
        call: &ast::CallExpr,
        safe: bool,
        scope: Scope,
    ) -> Option<Expr> {
        use crate::types::googlesql_name as ty;
        use datafusion::logical_expr::{expr::Lambda, ExprSchemable};
        use library::Ty;
        let mut args = call.arg_list()?.arguments();
        let (Some(ast::Argument::Arg(input)), Some(ast::Argument::LambdaArg(lambda)), None) =
            (args.next(), args.next(), args.next())
        else {
            self.error(
                call.range(),
                "APPLY takes two positional arguments, as in APPLY(value, x -> x + 1)",
            );
            return None;
        };
        if input.amp().is_some() || input.replacement_path().is_some() {
            self.error(input.range(), "APPLY expects a value expression");
            return None;
        }
        if lambda.name_ref().is_some() || lambda.names().count() != 1 {
            self.error(
                header(&lambda),
                "APPLY takes a positional lambda with one parameter, as in x -> x + 1",
            );
            return None;
        }
        let mut value = self.child(input.expr(), scope)?;
        let (_, field) = value
            .to_field(scope.schema?)
            .map_err(|e| self.datafusion_error(input.range(), e))
            .ok()?;
        let Some(t) = library::observed_type(&value, field.data_type())
            .filter(|_| !library::array::contains_chart(&field))
        else {
            self.error(input.range(), "Unsupported APPLY input type");
            return None;
        };
        if t == Ty::Null || matches!(&t, Ty::Array(x) if **x == Ty::Null) {
            self.error(
                input.range(),
                "Cannot infer the APPLY parameter type. Use CAST(NULL AS INT64) or ARRAY<INT64>[]",
            );
            return None;
        }
        let decoded = library::array::decoded_field(&field);
        if decoded != field {
            value = library::cast(value, decoded.data_type().clone());
        }
        let input_ty = ty(decoded.data_type());
        let (ids, body, out, _) = self.lambda_body(
            &lambda,
            "APPLY",
            &[library::apply::parameter(&decoded)],
            LambdaResult::Apply,
            safe,
            scope,
        )?;
        let output = ty(&out);
        self.model.calls.push(model::CallForm {
            range: call.range(),
            index: Some(0),
            form: format!("APPLY({input_ty}, ({input_ty}) -> {output}) -> {output}").into(),
        });
        Some(library::apply::call(
            value,
            Expr::Lambda(Lambda::new(ids, body)),
            safe,
        ))
    }

    pub(super) fn array_lambda(
        &mut self,
        call: &ast::CallExpr,
        function: &library::Function,
        safe: bool,
        scope: Scope,
    ) -> Option<Expr> {
        use datafusion::logical_expr::ExprSchemable;
        use library::{array::lambda::Operation, Accept};
        let range = call.syntax().text_range();
        let args: Vec<_> = call.arg_list()?.arguments().collect();
        let [ast::Argument::Arg(input), ast::Argument::LambdaArg(lambda), rest @ ..] =
            args.as_slice()
        else {
            let at = args
                .iter()
                .find(|arg| matches!(arg, ast::Argument::LambdaArg(_)))
                .or_else(|| args.get(1))
                .map_or(range, |a| a.syntax().text_range());
            self.error(
                at,
                format!(
                    "{} expects an array and a lambda, for example {}(items, x -> x IS NOT NULL)",
                    function.name, function.name
                ),
            );
            return None;
        };
        if let Some(label) = lambda.name_ref() {
            self.error(
                label.range(),
                format!(
                    "{} takes a positional lambda. Omit the argument name",
                    function.name
                ),
            );
            return None;
        }
        if input.amp().is_some() || input.replacement_path().is_some() {
            self.error(input.syntax().text_range(), "Expected an array expression");
            return None;
        }
        let names = lambda.names().collect::<Vec<_>>();
        let Some((index, op)) = function.forms.iter().enumerate().find_map(|(i, form)| {
            let op = form.lambda()?;
            let Accept::Lambda { params, .. } = &form.signature.args[1].accept else {
                return None;
            };
            (names.len() == params.len()).then_some((i, op))
        }) else {
            let count = if function
                .forms
                .iter()
                .filter_map(library::Form::lambda)
                .count()
                == 1
            {
                "one parameter"
            } else {
                "one or two parameters"
            };
            self.error(
                lambda.syntax().text_range(),
                format!(
                    "No matching signature for function {}. Expected a lambda with {count}",
                    function.name
                ),
            );
            return None;
        };
        let (array, field) = self.lambda_input(input, true, scope)?;
        let list = DataType::List(field.clone());
        let result = self.lambda_body(
            lambda,
            &function.name,
            &[
                field.clone(),
                Field::new("index", DataType::Int64, false).into(),
            ],
            if op == Operation::Transform {
                LambdaResult::Map
            } else {
                LambdaResult::Predicate
            },
            safe,
            scope,
        );

        // Analyze the mode outside the lambda. Keep the body's bindings and
        // diagnostics available to editors even while the mode is incomplete.
        if let Some(extra) = rest.get(usize::from(op.has_mode())) {
            self.error(
                extra.syntax().text_range(),
                format!("Too many arguments for {}", function.name),
            );
            return None;
        }
        let last = match rest.first() {
            None => Some(false),
            Some(ast::Argument::Arg(arg))
                if arg.amp().is_none() && arg.replacement_path().is_none() =>
            {
                // Check operators and names in the caller's scope, as for a
                // value search, before normalizing the literal.
                let mode = arg.expr()?;
                self.expr(&mode, scope)?;
                let last = self.find_mode(&mode)?;
                if let Some(range) = super::expr::string_literal(&mode) {
                    self.model.enum_values.push(model::EnumValue {
                        range,
                        param: "find_mode".into(),
                    });
                }
                last
            }
            Some(arg) => {
                self.error(
                    arg.syntax().text_range(),
                    "Expected a positional find mode, 'FIRST' or 'LAST'",
                );
                return None;
            }
        };
        let (ids, body, body_ty, at) = result?;
        let value = op.call(safe, array, ids, body, last);
        let output = value
            .get_type(scope.schema?)
            .map_err(|e| self.datafusion_error(at, e))
            .ok()?;
        let ty = crate::types::googlesql_name;
        let args = if names.len() == 1 {
            ty(field.data_type())
        } else {
            format!("({}, INT64)", ty(field.data_type()))
        };
        self.model.calls.push(model::CallForm {
            range,
            index: Some(index),
            form: format!(
                "{}({}, FUNCTION<{}->{}>{}) -> {}",
                function.name,
                ty(&list),
                args,
                ty(&body_ty),
                if rest.is_empty() {
                    ""
                } else {
                    ", ARRAY_FIND_MODE"
                },
                ty(&output)
            )
            .into(),
        });
        Some(value)
    }

    fn lambda_input(
        &mut self,
        input: &ast::Arg,
        infer: bool,
        scope: Scope,
    ) -> Option<(Expr, datafusion::arrow::datatypes::FieldRef)> {
        use library::{array::element_field, Ty};
        let at = input.syntax().text_range();
        let mut array = self.child(input.expr(), scope)?;
        let ty = self.type_of(&array, scope)?;
        let observed = library::observed_type(&array, &ty);
        if infer
            && (matches!(observed, Some(Ty::Array(t)) if *t == Ty::Null) || ty == DataType::Null)
        {
            self.error(
                at,
                "Cannot infer the element type. Use ARRAY<INT64>[] or CAST(NULL AS ARRAY<INT64>)",
            );
            return None;
        }
        if ty == DataType::Null {
            let ty = Ty::Array(Box::new(Ty::Int64)).arrow();
            return Some((
                library::cast(array, ty.clone()),
                element_field(&ty)?.clone(),
            ));
        }
        let Some(field) = element_field(&ty) else {
            self.error(at, "Expected an array");
            return None;
        };
        if library::array::contains_chart(field) || Ty::of_arrow(field.data_type()).is_none() {
            self.error(at, "Unsupported array element type");
            return None;
        }
        let field = library::array::decoded_field(field);
        let list = DataType::List(field.clone());
        if ty != list {
            array = library::cast(array, list.clone())
        }
        Some((array, field))
    }

    fn lambda_body(
        &mut self,
        lambda: &ast::LambdaArg,
        function: &str,
        params: &[FieldRef],
        result_type: LambdaResult,
        safe: bool,
        scope: Scope,
    ) -> Option<(Vec<String>, Expr, DataType, TextRange)> {
        use datafusion::logical_expr::ExprSchemable;
        use library::{
            array::{element_field, lambda},
            Ty,
        };
        let field = &params[0];
        let names = lambda.names().collect::<Vec<_>>();
        let frame = self.locals.len();
        let body_scope = Scope {
            aggregates: false,
            windows: false,
            marked: false,
            clause: if matches!(result_type, LambdaResult::Apply) {
                "an APPLY lambda"
            } else {
                "an array lambda"
            },
            ..scope
        };
        let result = (|| {
            let mut ids = vec![];
            let zipped = match field.data_type() {
                DataType::Struct(fields) if function == "ARRAY_ZIP" => Some(fields),
                _ => None,
            };
            let element_id = format!("$lambda_{}_{}", usize::from(lambda.range().start()), frame);
            let element =
                Expr::LambdaVariable(datafusion::logical_expr::expr::LambdaVariable::new(
                    element_id.clone(),
                    Some(std::sync::Arc::new(
                        field.as_ref().clone().with_name(&element_id),
                    )),
                ));
            ids.push(element_id.clone());
            for (i, name) in names.iter().enumerate() {
                let at = name.syntax().text_range();
                let name = name.text()?;
                if self.locals[frame..]
                    .iter()
                    .any(|l| l.column.name.eq_ignore_ascii_case(&name))
                {
                    self.error(at, format!("Duplicate lambda parameter {name}"));
                    return None;
                }
                let (id, param, value) = if let Some(fields) = zipped {
                    let f = fields[i].clone();
                    let raw = core::get_field(element.clone(), f.name().as_str());
                    let value = library::form::preserve_field(raw, &f);
                    (element_id.clone(), f, value)
                } else if i == 0 {
                    (element_id.clone(), field.clone(), element.clone())
                } else {
                    let id = format!("$lambda_{}_{}", usize::from(at.start()), self.locals.len());
                    let param = params[i].clone();
                    ids.push(id.clone());
                    let value =
                        Expr::LambdaVariable(datafusion::logical_expr::expr::LambdaVariable::new(
                            id.clone(),
                            Some(std::sync::Arc::new(param.as_ref().clone().with_name(&id))),
                        ));
                    (id, param, value)
                };
                let column = model::Column {
                    name,
                    qualifiers: vec![],
                    definition: Some(at),
                    ty: Some(param.as_ref().clone()),
                    description: None,
                };
                self.use_name(at, Definition::Column(column.clone()));
                self.locals.push(Local {
                    column,
                    id,
                    kind: Binding::Parameter(value),
                    frame,
                    bodies: self.bodies,
                    depth: self.outers.len(),
                });
            }
            let saved_narrowing = self.narrowing_stack.clone();
            let mut shadowed_scope_narrow = body_scope.narrowings.cloned();
            let lambda_names: Vec<String> = self.locals[frame..]
                .iter()
                .map(|l| l.column.name.clone())
                .collect();
            if let Some(n) = &mut shadowed_scope_narrow {
                n.shadow(lambda_names.iter().map(String::as_str));
            }
            for frame_n in &mut self.narrowing_stack {
                frame_n.shadow(lambda_names.iter().map(String::as_str));
            }
            let body_scope = Scope {
                narrowings: shadowed_scope_narrow.as_ref().filter(|n| !n.is_empty()),
                ..body_scope
            };
            let body_range = TextRange::new(
                lambda.thin_arrow()?.text_range().start(),
                lambda.syntax().text_range().end(),
            );
            self.place(body_range, model::PlaceKind::Argument, &body_scope, None);
            let syntax = lambda.expr()?;
            let at = syntax.syntax().text_range();
            let expected_target = match result_type {
                LambdaResult::State { .. } => Ty::of_field(field).filter(|t| {
                    matches!(t, Ty::Union(_) | Ty::StringLiteral(_))
                        || matches!(
                            &syntax,
                            ast::Expr::StructExpr(s) if s.lt().is_none() && s.braced_fields().is_some()
                        )
                }),
                _ => None,
            };
            let body_res = self.typed_child(
                &syntax,
                expected_target.as_ref().map(super::expr::Expected::ty),
                body_scope,
            );
            self.narrowing_stack = saved_narrowing;
            let mut body = body_res?;
            let (_, out) = body
                .to_field(scope.schema?)
                .map_err(|e| self.datafusion_error(at, e))
                .ok()?;
            let Some(actual) = library::observed_field(&body, &out) else {
                self.error(at, "Unsupported lambda result type");
                return None;
            };
            if library::array::contains_chart(&out) {
                self.error(at, "A lambda cannot return a chart");
                return None;
            }
            match result_type {
                LambdaResult::State { seeded } => {
                    let target = Ty::of_field(field)?;
                    // The accumulator has a fixed physical layout. A nested
                    // empty array must already have that element type.
                    let layout = Ty::of_field(&out)?;
                    let state = if matches!(actual, Ty::Struct(_)) {
                        &layout
                    } else {
                        &actual
                    };
                    if !fits_state(state, Some(&body), &target) {
                        if let Some(reason) = super::script::interval_mismatch(&target, &actual, "")
                        {
                            self.error(at, format!("{reason} in {function}. For mixed units use an initial value with both families, such as INTERVAL 1 MONTH + INTERVAL 0 DAY"));
                            return None;
                        }
                        let source = if seeded {
                            "initial value"
                        } else {
                            "array element"
                        };
                        self.error(
                            at,
                            format!("{function} reducer returns {actual}, but the {source} sets the state type to {target}. Use a compatible initial value or cast the result"),
                        );
                        return None;
                    }
                    self.contextual_literal(syntax, &actual, &target, &mut body, at)?;
                    body = self.conform_to(body, &target, field.data_type(), body_scope)?;
                }
                LambdaResult::Predicate => {
                    if !matches!(actual, Ty::Bool | Ty::Null) {
                        self.error(at, format!("{function} requires a BOOL predicate"));
                        return None;
                    }
                    if out.data_type() != &DataType::Boolean {
                        body = library::cast(body, DataType::Boolean);
                    }
                }
                LambdaResult::Map | LambdaResult::Finish | LambdaResult::Apply => {
                    if actual == Ty::Null {
                        body = library::cast(body, DataType::Int64);
                    } else if matches!(result_type, LambdaResult::Map)
                        && element_field(out.data_type()).is_some()
                    {
                        self.error(at,format!("{function} cannot produce an array of arrays. Wrap the array in a STRUCT"));
                        return None;
                    }
                }
            }
            if matches!(
                result_type,
                LambdaResult::State { .. } | LambdaResult::Finish | LambdaResult::Apply
            ) {
                body = library::array::fold::check_arithmetic(body, scope.schema?)
                    .map_err(|e| self.datafusion_error(at, e))
                    .ok()?;
            }
            let body_ty = self.type_of(&body, body_scope)?;
            if safe {
                body = library::error::check_builtins(body)
                    .map_err(|e| self.datafusion_error(at, e))
                    .ok()?;
            }
            let body = lambda::defer_casts(body, &ids, element)
                .map_err(|e| self.datafusion_error(at, e))
                .ok()?;
            Some((ids, body, body_ty, at))
        })();
        self.locals.truncate(frame);

        result
    }

    pub(super) fn array_reduce(
        &mut self,
        call: &ast::CallExpr,
        function: &library::Function,
        safe: bool,
        scope: Scope,
    ) -> Option<Expr> {
        use crate::types::googlesql_name as ty;
        use datafusion::logical_expr::{expr::Lambda, lit, ExprSchemable};
        use library::{array::fold, Accept, Ty};
        let mut args = Vec::new();
        let mut flag = None;
        for arg in call.arg_list()?.arguments() {
            if let Some(label) = arg.label() {
                if !label.text()?.eq_ignore_ascii_case("ignore_nulls") {
                    self.error(
                        label.range(),
                        "Only ignore_nulls can be named in ARRAY_REDUCE. Pass the array, initial value and lambdas positionally",
                    );
                    return None;
                }
                if flag.is_some() {
                    self.error(
                        label.range(),
                        "Duplicate ARRAY_REDUCE argument ignore_nulls",
                    );
                    return None;
                }
                let ast::Argument::NamedArg(value) = arg else {
                    self.error(arg.range(), "Expected a BOOL expression for ignore_nulls");
                    return None;
                };
                if value.amp().is_some() {
                    self.error(value.range(), "Expected a BOOL expression for ignore_nulls");
                    return None;
                }
                flag = Some(value);
            } else {
                if flag.is_some() {
                    self.error(
                        arg.range(),
                        "Positional arguments must come before ignore_nulls",
                    );
                    return None;
                }
                if let ast::Argument::Arg(a) = &arg {
                    if a.amp().is_some() || a.replacement_path().is_some() {
                        self.error(a.range(), "Expected a value expression in ARRAY_REDUCE");
                        return None;
                    }
                }
                args.push(arg);
            }
        }
        let [ast::Argument::Arg(input), rest @ ..] = args.as_slice() else {
            self.error(
                call.range(),
                "ARRAY_REDUCE expects an array and a reducer, for example ARRAY_REDUCE(items, (s, x) -> s + x)",
            );
            return None;
        };
        let (initial, rest) = match rest {
            [ast::Argument::Arg(seed), tail @ ..] => (Some(seed), tail),
            _ => (None, rest),
        };
        let [ast::Argument::LambdaArg(step), tail @ ..] = rest else {
            self.error(
                rest.first().map_or(call.range(), |arg| arg.range()),
                "ARRAY_REDUCE needs a reducer such as (state, element) -> state + element",
            );
            return None;
        };
        let indexed = match step.names().count() {
            2 => false,
            3 => true,
            _ => {
                self.error(
                    header(step),
                    "ARRAY_REDUCE expects (state, element) -> ... or (state, element, i) -> ...",
                );
                return None;
            }
        };
        let (array, child) = self.lambda_input(input, true, scope)?;
        let (array, seed, state) = if let Some(arg) = initial {
            let expr = self.child(arg.expr(), scope)?;
            let (_, field) = expr
                .to_field(scope.schema?)
                .map_err(|e| self.datafusion_error(arg.range(), e))
                .ok()?;
            let Some(t) = library::observed_type(&expr, field.data_type())
                .filter(|_| !library::array::contains_chart(&field))
            else {
                self.error(arg.range(), "Unsupported ARRAY_REDUCE initial value type");
                return None;
            };
            if t == Ty::Null || matches!(&t, Ty::Array(x) if **x == Ty::Null) {
                self.error(
                    arg.range(),
                    "Cannot infer the ARRAY_REDUCE state type. Use a typed initial value such as CAST(NULL AS INT64) or ARRAY<INT64>[]",
                );
                return None;
            }
            let seed = self.conform_to(expr, &t, &t.arrow(), scope)?;
            (array, Some(seed), t)
        } else {
            let t = Ty::of_arrow(child.data_type())?;
            let list = Ty::Array(Box::new(t.clone()));
            (
                self.conform_to(array, &list, &list.arrow(), scope)?,
                None,
                t,
            )
        };
        let state_field = FieldRef::new(state.field("state"));
        let element = if seed.is_some() {
            child
        } else {
            state_field.clone()
        };
        let params = [
            state_field.clone(),
            element.clone(),
            Field::new("index", DataType::Int64, false).into(),
        ];
        // Bind the sibling scopes independently so an invalid reducer
        // does not hide the finisher's fields from the language service.
        let reducer = self.lambda_body(
            step,
            &function.name,
            &params,
            LambdaResult::State {
                seeded: seed.is_some(),
            },
            safe,
            scope,
        );
        let state = ty(state_field.data_type());
        let mut types = vec![format!("ARRAY<{}>", ty(element.data_type()))];
        if seed.is_some() {
            types.push(state.clone());
        }
        let idx = if indexed { ", INT64" } else { "" };
        types.push(format!(
            "FUNCTION<({state}, {}{idx})->{state}>",
            ty(element.data_type())
        ));
        let finish = match tail {
            [] => None,
            [ast::Argument::LambdaArg(f), extra @ ..] => {
                if f.names().count() != 1 {
                    self.error(
                        header(f),
                        "ARRAY_REDUCE expects a finisher with one parameter, such as state -> state.total",
                    );
                    return None;
                }
                let (ids, body, out, _) = self.lambda_body(
                    f,
                    &function.name,
                    &[state_field],
                    LambdaResult::Finish,
                    safe,
                    scope,
                )?;
                if let Some(arg) = extra.first() {
                    self.error(
                        arg.range(),
                        "Unexpected ARRAY_REDUCE argument. Use ignore_nulls => TRUE to skip null elements",
                    );
                    return None;
                }
                types.push(format!("FUNCTION<{state}->{}>", ty(&out)));
                Some(Expr::Lambda(Lambda::new(ids, body)))
            }
            [arg, ..] => {
                self.error(
                    arg.range(),
                    "Expected a finisher state -> result or ignore_nulls => TRUE",
                );
                return None;
            }
        };
        let ignore = if let Some(arg) = flag {
            let expr = self.child(arg.expr(), scope)?;
            if !matches!(
                Ty::of_arrow(&self.type_of(&expr, scope)?),
                Some(Ty::Bool | Ty::Null)
            ) {
                self.error(
                    arg.range(),
                    "ARRAY_REDUCE ignore_nulls requires a BOOL expression",
                );
                return None;
            }
            types.push("ignore_nulls => BOOL".into());
            self.conform_to(expr, &Ty::Bool, &DataType::Boolean, scope)?
        } else {
            lit(false)
        };
        let (ids, body, _, _) = reducer?;
        let reducer = Expr::Lambda(Lambda::new(ids, body));
        let reducer_index = 1 + usize::from(seed.is_some());
        let index = function.forms.iter().position(|form| {
            let params = &form.signature.args;
            params.len() == args.len() + 1
                && matches!(&params[reducer_index].accept, Accept::Lambda { params, .. }
                    if params.len() == step.names().count())
        });
        let value = fold::call(array, seed, reducer, finish, ignore, safe);
        let out = value
            .get_type(scope.schema?)
            .map_err(|e| self.datafusion_error(call.range(), e))
            .ok()?;
        self.model.calls.push(model::CallForm {
            range: call.range(),
            index,
            form: format!("ARRAY_REDUCE({}) -> {}", types.join(", "), ty(&out)).into(),
        });
        Some(value)
    }

    /// Lower `STREAM_REDUCE(source, initial, reducer [, finisher])` to
    /// `ARRAY(FROM STREAM_NEW(source) |> ORDER BY seq |> SELECT STRUCT(c1, ...)).ARRAY_REDUCE(initial, reducer [, finisher])`.
    pub(super) fn stream_reduce(
        &mut self,
        call: &ast::CallExpr,
        safe: bool,
        expected: Option<super::expr::Expected<'_>>,
        scope: Scope,
    ) -> Option<Expr> {
        use crate::types::googlesql_name as ty;
        use datafusion::logical_expr::{
            expr::{AggregateFunction, Lambda},
            lit, ExprSchemable, SortExpr,
        };
        use library::{array::fold, Ty};

        let range = call.syntax().text_range();
        let mut args = Vec::new();
        for arg in call.arg_list()?.arguments() {
            if let Some(label) = arg.label() {
                self.error(
                    label.range(),
                    "STREAM_REDUCE takes positional arguments: STREAM_REDUCE(source, initial, (state, row) -> next [, state -> out])",
                );
                return None;
            }
            if let ast::Argument::Arg(a) = &arg {
                if a.amp().is_some() || a.replacement_path().is_some() {
                    self.error(a.range(), "Unexpected & or AS in STREAM_REDUCE argument");
                    return None;
                }
            }
            args.push(arg);
        }
        let [ast::Argument::Arg(src_arg), ast::Argument::Arg(init_arg), ast::Argument::LambdaArg(step), tail @ ..] =
            args.as_slice()
        else {
            self.error(
                range,
                "STREAM_REDUCE expects (source, initial, (state, row) -> next [, state -> out])",
            );
            return None;
        };
        if step.names().count() != 2 {
            self.error(
                header(step),
                "STREAM_REDUCE reducer expects two parameters: (state, row) -> ...",
            );
            return None;
        }
        if tail.len() > 1 {
            self.error(tail[1].range(), "Too many arguments for STREAM_REDUCE");
            return None;
        }
        let src_expr = src_arg.expr()?;
        let resolved = self.resolve_stream_source_expr(&src_expr)?;
        let rows = self.scan_unread_stream(resolved, src_arg.range(), None, "STREAM_NEW");
        self.streams.used_reduce = true;
        let (array, element_field) = self.stream_rows_struct_array(rows, src_arg.range())?;

        // Initial value fixes the state type, unless there is no finisher lambda and a
        // contextual target union type (e.g. from DECLARE/SET) widens the initial variant.
        let state_hint = tail
            .is_empty()
            .then_some(expected)
            .flatten()
            .filter(|e| matches!(e.ty, Ty::Union(_) | Ty::StringLiteral(_)));
        let init_expr = init_arg
            .expr()
            .and_then(|e| self.typed_child(&e, state_hint, scope))?;
        let (_, init_field) = init_expr
            .to_field(scope.schema?)
            .map_err(|e| self.datafusion_error(init_arg.range(), e))
            .ok()?;
        let Some(init_ty) = library::observed_field(&init_expr, &init_field)
            .filter(|_| !library::array::contains_chart(&init_field))
        else {
            self.error(
                init_arg.range(),
                "Unsupported STREAM_REDUCE initial value type",
            );
            return None;
        };
        let state_ty = match state_hint {
            Some(hint)
                if library::inference::Input::new(init_ty.clone(), Some(&init_expr))
                    .cost(hint.ty)
                    .is_some() =>
            {
                hint.ty.clone()
            }
            _ => init_ty,
        };
        if state_ty == Ty::Null || matches!(&state_ty, Ty::Array(x) if **x == Ty::Null) {
            self.error(
                init_arg.range(),
                "Cannot infer the STREAM_REDUCE state type. Use a typed initial value such as CAST(NULL AS INT64) or ARRAY<INT64>[]",
            );
            return None;
        }
        let seed = self.conform_to(init_expr, &state_ty, &state_ty.arrow(), scope)?;
        let state_field = FieldRef::new(state_ty.field("state"));
        let params = [state_field.clone(), element_field.clone()];

        let reducer = self.lambda_body(
            step,
            "STREAM_REDUCE",
            &params,
            LambdaResult::State { seeded: true },
            safe,
            scope,
        );
        let state_name = ty(state_field.data_type());
        let row_name = ty(element_field.data_type());
        let mut sig_parts = vec![
            format!("STREAM<{row_name}>"),
            state_name.clone(),
            format!("FUNCTION<({state_name}, {row_name})->{state_name}>"),
        ];
        let finish = match tail {
            [] => None,
            [ast::Argument::LambdaArg(f)] => {
                if f.names().count() != 1 {
                    self.error(
                        header(f),
                        "STREAM_REDUCE expects a finisher with one parameter, such as state -> state.total",
                    );
                    return None;
                }
                let (ids, body, out, _) = self.lambda_body(
                    f,
                    "STREAM_REDUCE",
                    std::slice::from_ref(&state_field),
                    LambdaResult::Finish,
                    safe,
                    scope,
                )?;
                sig_parts.push(format!("FUNCTION<{state_name}->{}>", ty(&out)));
                Some(Expr::Lambda(Lambda::new(ids, body)))
            }
            [arg] => {
                self.error(arg.range(), "Expected a finisher lambda state -> result");
                return None;
            }
            _ => unreachable!(),
        };
        let (ids, body, _, _) = reducer?;
        let reducer = Expr::Lambda(Lambda::new(ids, body));
        let value = fold::call(array, Some(seed), reducer, finish, lit(false), safe);
        let value = if tail.is_empty() {
            crate::library::form::preserve_field(value, &state_field)
        } else {
            value
        };
        let out = value
            .get_type(scope.schema?)
            .map_err(|e| self.datafusion_error(range, e))
            .ok()?;
        self.model.calls.push(model::CallForm {
            range,
            index: Some(0),
            form: format!("STREAM_REDUCE({}) -> {}", sig_parts.join(", "), ty(&out)).into(),
        });
        let _ = (AggregateFunction::new_udf, SortExpr::new);
        Some(value)
    }

    /// Lower the synthetic reducer for `DECLARE x T ... WITH STREAM [REDUCE (cur, next) -> expr]`.
    pub(super) fn with_stream_reduce(
        &mut self,
        stream: std::sync::Arc<avenger_streaming::declaration::Stream>,
        var_name: &str,
        var_ty: &Field,
        custom: Option<&ast::LambdaArg>,
        at: TextRange,
    ) -> Option<Expr> {
        use datafusion::{
            common::DFSchema,
            logical_expr::{expr::Lambda, lit},
        };
        use library::{array::fold, Ty};

        let resolved = super::streams::ResolvedStream::Stream(stream);
        let rows = self.scan_unread_stream(resolved, at, None, "STREAM_NEW");
        self.streams.used_reduce = true;
        let (array, element_field) = self.stream_value_array(rows, at)?;

        let empty = DFSchema::empty();
        let scope = Scope::constant(&empty, "WITH STREAM REDUCE");
        self.previous_reads
            .push((var_name.to_owned(), at, self.instance));
        let prev_id = format!("${}", super::script::previous_placeholder(var_name));
        let seed_raw = Self::variable_read(prev_id, var_ty);
        let state_ty = Ty::of_field(var_ty)?;
        let seed = self.conform_to(seed_raw, &state_ty, &state_ty.arrow(), scope)?;
        let state_field = FieldRef::new(state_ty.field("state"));

        let reducer = match custom {
            Some(lambda) => {
                if lambda.names().count() != 2 {
                    self.error(
                        header(lambda),
                        "WITH STREAM REDUCE expects two parameters: (cur, next) -> expr",
                    );
                    return None;
                }
                let (ids, body, _, _) = self.lambda_body(
                    lambda,
                    "WITH STREAM REDUCE",
                    &[state_field, element_field],
                    LambdaResult::State { seeded: true },
                    false,
                    scope,
                )?;
                Expr::Lambda(Lambda::new(ids, body))
            }
            None => {
                let state_id = format!("$ws_s_{}", usize::from(at.start()));
                let elem_id = format!("$ws_e_{}", usize::from(at.start()));
                let elem_var = variable_field(&elem_id, &element_field);
                let next_val = if element_field.data_type() != state_field.data_type() {
                    library::cast(elem_var, state_field.data_type().clone())
                } else {
                    elem_var
                };
                Expr::Lambda(Lambda::new(vec![state_id, elem_id], next_val))
            }
        };
        let value = fold::call(array, Some(seed), reducer, None, lit(false), false);
        Some(crate::library::form::preserve_field(value, var_ty))
    }

    /// Build `COALESCE(ARRAY(FROM stream |> ORDER BY seq |> SELECT value), ARRAY<T>[])`
    /// for a single-column `DECLARE x T WITH STREAM`, returning the array expression and
    /// its decoded element field `T`.
    fn stream_value_array(
        &mut self,
        rows: super::rows::Rows,
        at: TextRange,
    ) -> Option<(Expr, FieldRef)> {
        use library::Ty;

        let plan = rows.plan?;
        let seq_col = rows.columns.first()?.column.clone();
        let val_col = rows.columns.get(1)?;
        let field = plan.schema().field_from_column(&val_col.column).ok()?;
        let elem_ty = Ty::of_field(field)?;
        let elem_expr = Expr::Column(val_col.column.clone());
        self.aggregate_stream_array(plan, seq_col, elem_expr, elem_ty, at)
    }

    /// Build `COALESCE(ARRAY(FROM stream |> ORDER BY seq |> SELECT STRUCT(c1, c2, ...)), ARRAY<STRUCT<...>>[])`
    /// excluding `seq`, returning the array expression and its decoded element field.
    fn stream_rows_struct_array(
        &mut self,
        rows: super::rows::Rows,
        at: TextRange,
    ) -> Option<(Expr, FieldRef)> {
        use datafusion::logical_expr::lit;
        use library::Ty;

        let plan = rows.plan?;
        let seq_col = rows.columns.first()?.column.clone();
        let data_cols = &rows.columns[1..];
        if data_cols.is_empty() {
            self.error(at, "Stream has no data columns to reduce");
            return None;
        }
        let mut struct_args = Vec::with_capacity(data_cols.len() * 2);
        let mut ty_fields = Vec::with_capacity(data_cols.len());
        for col in data_cols {
            let field = plan.schema().field_from_column(&col.column).ok()?;
            let ty = Ty::of_field(field)?;
            struct_args.push(lit(col.name.clone()));
            struct_args.push(Expr::Column(col.column.clone()));
            ty_fields.push((col.name.clone(), ty));
        }
        let struct_expr = core::named_struct(struct_args);
        self.aggregate_stream_array(plan, seq_col, struct_expr, Ty::Struct(ty_fields), at)
    }

    fn aggregate_stream_array(
        &mut self,
        plan: LogicalPlan,
        seq_col: datafusion::common::Column,
        elem_expr: Expr,
        elem_ty: library::Ty,
        at: TextRange,
    ) -> Option<(Expr, FieldRef)> {
        use datafusion::logical_expr::{expr::AggregateFunction, SortExpr};
        use library::Ty;

        let order = vec![SortExpr::new(Expr::Column(seq_col), true, true)];
        let agg = Expr::AggregateFunction(AggregateFunction::new_udf(
            datafusion::functions_aggregate::array_agg::array_agg_udaf(),
            vec![elem_expr],
            false,
            None,
            order,
            None,
        ));
        let agg_plan = LogicalPlanBuilder::from(plan)
            .aggregate(Vec::<Expr>::new(), vec![agg.alias("$stream_rows")])
            .and_then(|b| b.build())
            .map_err(|e| self.datafusion_error(at, e))
            .ok()?;

        let list_ty = Ty::Array(Box::new(elem_ty)).arrow();
        let empty = super::build::cast(make_array(Vec::new()), list_ty.clone());
        let mut array = super::build::cast(
            core::coalesce(vec![Expr::ScalarSubquery(subquery(agg_plan)), empty]),
            list_ty.clone(),
        );
        let raw_elem = library::array::element_field(&list_ty)?;
        let decoded = library::array::decoded_field(raw_elem);
        let decoded_list = DataType::List(decoded.clone());
        if list_ty != decoded_list {
            array = library::cast(array, decoded_list);
        }
        Some((array, decoded))
    }

    pub(super) fn array_zip(
        &mut self,
        call: &ast::CallExpr,
        function: &library::Function,
        safe: bool,
        scope: Scope,
    ) -> Option<Expr> {
        use super::expr::{inferred_name, literal_operand, string_literal};
        use crate::types::googlesql_name as ty;
        use library::array::{
            lambda::Operation,
            zip::{Mode, Options},
        };
        let mut inputs = vec![];
        let mut transform = None;
        let mut mode = None;
        let mut named = false;
        for arg in call.arg_list()?.arguments() {
            let label = arg
                .label()
                .and_then(|l| l.text())
                .map(|n| n.to_ascii_lowercase());
            if named && label.is_none() {
                self.error(
                    arg.range(),
                    "Positional arguments must come before named arguments",
                );
                return None;
            }
            named |= label.is_some();
            let at = arg.range();
            match (arg, label.as_deref()) {
                (ast::Argument::Arg(input), None)
                    if input.amp().is_none() && transform.is_none() && inputs.len() < 4 =>
                {
                    inputs.push(input)
                }
                (ast::Argument::LambdaArg(body), None | Some("transformation"))
                    if transform.is_none() =>
                {
                    transform = Some(body)
                }
                (ast::Argument::NamedArg(arg), Some("mode"))
                    if mode.is_none() && arg.amp().is_none() =>
                {
                    mode = Some(arg)
                }
                (_, Some(label)) => {
                    self.error(at, format!("Unexpected or repeated ARRAY_ZIP argument {label}. Use transformation => (x, y) -> ... or mode => 'PAD'"));
                    return None;
                }
                _ => {
                    self.error(
                        at,
                        "ARRAY_ZIP takes two to four arrays, an optional lambda and a named mode",
                    );
                    return None;
                }
            }
        }
        if inputs.len() < 2 {
            self.error(call.range(), "ARRAY_ZIP needs two to four arrays");
            return None;
        }
        let mut names = vec![];
        let mut arrays = vec![];
        let mut items = vec![];
        for (i, arg) in inputs.iter().enumerate() {
            let name = if let Some(alias) = arg.replacement_path() {
                if transform.is_some() {
                    self.error(
                        alias.range(),
                        "Omit AS aliases when ARRAY_ZIP has a transformation",
                    );
                    return None;
                }
                alias.path()?.names()?.first()?.clone()
            } else if transform.is_some() {
                format!("_zip{i}")
            } else {
                let inferred = inferred_name(&arg.expr()?);
                if inferred.is_empty() {
                    format!("_field_{}", i + 1)
                } else {
                    inferred
                }
            };
            let (array, item) = self.lambda_input(arg, transform.is_some(), scope)?;
            names.push(name);
            arrays.push(array);
            items.push(item);
        }
        let body = if let Some(lambda) = &transform {
            if lambda.names().count() != inputs.len() {
                let at = header(lambda);
                self.error(
                    at,
                    format!(
                        "ARRAY_ZIP needs one parameter per array. Expected {} parameters",
                        inputs.len()
                    ),
                );
                return None;
            }
            let field = library::array::zip::element(&names, &items);
            Some(self.lambda_body(
                lambda,
                &function.name,
                &[field],
                LambdaResult::Map,
                safe,
                scope,
            ))
        } else {
            None
        };
        let mode_given = mode.is_some();
        let mode = if let Some(arg) = mode {
            let expr = arg.expr()?;
            self.expr(&expr, scope)?;
            let parsed = if let ast::Expr::Literal(lit) = literal_operand(expr.clone())? {
                if lit.kind() == Some(ast::LiteralKind::Null) {
                    Some(Mode::Null)
                } else {
                    match (lit.int_value(), lit.string_value().as_deref()) {
                        (Some(1), _) | (_, Some("PAD")) => Some(Mode::Pad),
                        (Some(2), _) | (_, Some("TRUNCATE")) => Some(Mode::Truncate),
                        (Some(3), _) | (_, Some("STRICT")) => Some(Mode::Strict),
                        _ => None,
                    }
                }
            } else {
                None
            };
            if let Some(range) = string_literal(&expr) {
                self.model.enum_values.push(model::EnumValue {
                    range,
                    param: "mode".into(),
                });
            }
            let Some(mode) = parsed else {
                self.error(
                    expr.range(),
                    "ARRAY_ZIP mode must be a literal 'PAD', 'TRUNCATE' or 'STRICT' (1, 2 or 3)",
                );
                return None;
            };
            mode
        } else {
            Mode::Strict
        };
        let zip = Options {
            names,
            mode: mode as i32,
            safe,
        }
        .udf()
        .map_err(|e| self.datafusion_error(call.range(), e))
        .ok()?
        .call(arrays);
        let index = function.forms.iter().position(|form| {
            form.signature.args.len() == inputs.len() + 1 + usize::from(transform.is_some())
                && form
                    .signature
                    .args
                    .iter()
                    .any(|a| matches!(a.accept, library::Accept::Lambda { .. }))
                    == transform.is_some()
        })?;
        let mut args = items
            .iter()
            .map(|f| format!("ARRAY<{}>", ty(f.data_type())))
            .collect::<Vec<_>>();
        let value = if let Some(body) = body {
            let (ids, body, result, _) = body?;
            let params = items
                .iter()
                .map(|f| ty(f.data_type()))
                .collect::<Vec<_>>()
                .join(", ");
            args.push(format!("FUNCTION<({params})->{}>", ty(&result)));
            Operation::Transform.call(safe, zip, ids, body, None)
        } else {
            zip
        };
        if mode_given {
            args.push("mode => ARRAY_ZIP_MODE".into());
        }
        let output = self.type_of(&value, scope)?;
        self.model.calls.push(model::CallForm {
            range: call.range(),
            index: Some(index),
            form: format!("ARRAY_ZIP({}) -> {}", args.join(", "), ty(&output)).into(),
        });
        Some(value)
    }
}
