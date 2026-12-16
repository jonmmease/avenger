//! Lexical bindings for scalar WITH expressions and array lambda parameters.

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

enum LambdaResult {
    Predicate,
    Map,
}

enum Binding {
    With(Expr),
    Parameter(Expr),
}

impl Local {
    fn expr(&self) -> Option<Expr> {
        Some(match &self.kind {
            Binding::With(_) => variable(&self.id, self.column.ty.clone()?),
            Binding::Parameter(value) => value.clone(),
        })
    }
}

pub(super) struct Local {
    column: model::Column,
    id: String,
    kind: Binding,
    frame: usize,
    bodies: usize,
    depth: usize,
}

impl Pass<'_> {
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
                    kind: Binding::With(value),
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
                let Binding::With(value) = local.kind else {
                    unreachable!("WITH bindings only")
                };
                body = bind(local.id, value, body);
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
            ),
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
            clause: "an array lambda",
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
                    Some(field.clone()),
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
                    let value = core::get_field(element.clone(), f.name().as_str());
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
                            Some(param.clone()),
                        ));
                    (id, param, value)
                };
                let column = model::Column {
                    name,
                    qualifiers: vec![],
                    definition: Some(at),
                    ty: Some(param.data_type().clone()),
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
            let body_range = TextRange::new(
                lambda.thin_arrow()?.text_range().start(),
                lambda.syntax().text_range().end(),
            );
            self.place(body_range, model::PlaceKind::Argument, &body_scope, None);
            let syntax = lambda.expr()?;
            let at = syntax.syntax().text_range();
            let mut body = self.expr(&syntax, body_scope)?;
            let (_, out) = body
                .to_field(scope.schema?)
                .map_err(|e| self.datafusion_error(at, e))
                .ok()?;
            let mapped = matches!(result_type, LambdaResult::Map);
            if out.data_type() == &DataType::Null {
                body = library::cast(
                    body,
                    if mapped {
                        DataType::Int64
                    } else {
                        DataType::Boolean
                    },
                );
            } else if !mapped && Ty::of_arrow(out.data_type()) != Some(Ty::Bool) {
                self.error(at, format!("{} requires a BOOL predicate", function));
                return None;
            } else if !mapped && out.data_type() != &DataType::Boolean {
                body = library::cast(body, DataType::Boolean);
            } else if element_field(out.data_type()).is_some() {
                self.error(
                    at,
                    format!(
                        "{function} cannot produce an array of arrays. Wrap the array in a STRUCT"
                    ),
                );
                return None;
            } else if library::array::contains_chart(&out) {
                self.error(at, "An array lambda cannot return a chart");
                return None;
            } else if Ty::of_arrow(out.data_type()).is_none() {
                self.error(at, "Unsupported array lambda result type");
                return None;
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
                let at = match (lambda.l_paren(), lambda.r_paren()) {
                    (Some(left), Some(right)) => left.text_range().cover(right.text_range()),
                    _ => lambda.names().next().map_or(lambda.range(), |n| n.range()),
                };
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
            form: format!("ARRAY_ZIP({}) -> {}", args.join(", "), ty(&output)),
        });
        Some(value)
    }
}
