//! Bind the ordering expressions once in the array element's scope.
use super::super::{
    expr::{direction, inferred_name, literal_operand, number_token, unparen},
    model::{self, Definition},
};
use super::{Binding, Local, Pass, Scope};
use crate::library::{
    self,
    array::{
        fold, lambda,
        sort::{self, Key, Options},
    },
};
use avenger_sql_syntax::{
    ast::{self, AstNode, LiteralKind},
    TextRange,
};
use datafusion::{
    arrow::datatypes::{DataType, FieldRef},
    functions::core::expr_fn as core,
    logical_expr::{expr::LambdaVariable, Expr},
};

impl Pass<'_> {
    pub(in crate::analysis) fn array_sort(
        &mut self,
        call: &ast::CallExpr,
        function: &library::Function,
        safe: bool,
        scope: Scope,
    ) -> Option<Expr> {
        let list = call.arg_list()?;
        let order = list.order_by();
        let mut args = Vec::new();
        for arg in list.arguments() {
            let input = match arg {
                ast::Argument::Arg(input) if input.amp().is_none() => input,
                other => {
                    self.error(other.range(), "ARRAY_SORT takes positional arguments");
                    return None;
                }
            };
            if let Some(alias) = input.replacement_path() {
                if !args.is_empty() || order.is_none() {
                    self.error(
                        alias.range(),
                        "Use AS only on the array in ARRAY_SORT(xs AS x ORDER BY x)",
                    );
                    return None;
                }
            }
            args.push(input);
        }
        if args.is_empty() || args.len() > 3 || list.star_arg().is_some() {
            self.error(
                call.range(),
                "ARRAY_SORT takes an array and up to two optional flags",
            );
            return None;
        }
        let (array, field) = self.lambda_input(&args[0], false, scope)?;
        let (array, options, index) = if let Some(order) = order {
            if args.len() > 1 {
                self.error(
                    args[1].range(),
                    "Use direction and null placement on the ORDER BY keys instead of flags",
                );
                return None;
            }
            let frame = self.locals.len();
            let result = self.sort_transform(&args[0], field.clone(), order, scope, safe);
            self.locals.truncate(frame);
            let (id, body, keys) = result?;
            let decorated = lambda::Operation::Transform.call(safe, array, vec![id], body, None);
            (
                decorated,
                Options {
                    keys,
                    payload: Some(sort::Payload {
                        name: field.name().clone(),
                        nullable: field.is_nullable(),
                        metadata: field.metadata().clone().into_iter().collect(),
                    }),
                    null_flag: false,
                },
                0,
            )
        } else {
            self.sort_type(field.data_type(), args[0].range())?;
            let (options, index) = self.sort_flags(&args[1..])?;
            (array, options, index)
        };
        self.model.calls.push(model::CallForm {
            range: call.range(),
            index: Some(index),
            form: function.signatures()[index].text.clone().into(),
        });
        let udf = options
            .udf()
            .map_err(|e| self.datafusion_error(call.range(), e))
            .ok()?;
        Some(udf.call(vec![array]))
    }

    fn sort_type(&mut self, ty: &DataType, at: TextRange) -> Option<()> {
        if let Some(ty) = library::Ty::of_arrow(ty) {
            self.interval_key(&ty, at, "ARRAY_SORT")?;
        }
        if !sort::orderable(ty) {
            self.error(at, "ARRAY_SORT needs an orderable scalar key. Use ORDER BY with a scalar field or expression");
            return None;
        }
        Some(())
    }

    fn sort_flags(&mut self, flags: &[ast::Arg]) -> Option<(Options, usize)> {
        let mut descending = false;
        let mut placement = None;
        let mut null_flag = false;
        for (i, flag) in flags.iter().enumerate() {
            let invalid = "Use literal 'ASC' or 'DESC' followed by 'NULLS_FIRST' or 'NULLS_LAST'. Either flag can appear alone";
            let ast::Expr::Literal(literal) = unparen(flag.expr()?)? else {
                self.error(flag.range(), invalid);
                return None;
            };
            if literal.kind() == Some(LiteralKind::Null) {
                if flags.len() == 1 {
                    self.error(
                        flag.range(),
                        "A single NULL flag is ambiguous. Supply direction and null placement",
                    );
                    return None;
                }
                null_flag = true;
                continue;
            }
            let param = match literal.string_value().as_deref() {
                Some(s @ ("ASC" | "DESC")) if i == 0 => {
                    descending = s == "DESC";
                    "sort_order"
                }
                Some(s @ ("NULLS_FIRST" | "NULLS_LAST")) if i + 1 == flags.len() => {
                    placement = Some(s == "NULLS_FIRST");
                    "null_order"
                }
                _ => {
                    self.error(flag.range(), invalid);
                    return None;
                }
            };
            self.model.enum_values.push(model::EnumValue {
                range: literal.range(),
                param: param.into(),
            });
        }
        let index = match flags.len() {
            0 => 0,
            1 if placement.is_none() => 1,
            1 => 2,
            _ => 3,
        };
        Some((
            Options {
                keys: vec![Key {
                    descending,
                    nulls_first: placement.unwrap_or(!descending),
                }],
                payload: None,
                null_flag,
            },
            index,
        ))
    }

    fn sort_transform(
        &mut self,
        input: &ast::Arg,
        field: FieldRef,
        order: ast::OrderBy,
        scope: Scope,
        safe: bool,
    ) -> Option<(String, Expr, Vec<Key>)> {
        let frame = self.locals.len();
        let at = order.syntax().text_range();
        let id = format!("$lambda_{}_{}", usize::from(at.start()), frame);
        let element = Expr::LambdaVariable(LambdaVariable::new(id.clone(), Some(field.clone())));
        let (alias, definition) = if let Some(path) = input.replacement_path() {
            let path = path.path()?;
            (
                path.names()?.first()?.clone(),
                Some(path.syntax().text_range()),
            )
        } else {
            (inferred_name(&input.expr()?), None)
        };
        let mut bind = |name: String, definition, field: &FieldRef, value: Expr| {
            let column = model::Column {
                name,
                qualifiers: vec![],
                definition,
                ty: Some(field.data_type().clone()),
                description: None,
            };
            if let Some(at) = definition {
                self.use_name(at, Definition::Column(column.clone()));
            }
            self.locals.push(Local {
                column,
                id: id.clone(),
                kind: Binding::Parameter(value),
                frame,
                bodies: self.bodies,
                depth: self.outers.len(),
            });
        };
        // Retain the lambda boundary even for an expression with no inferred name.
        bind(alias.clone(), definition, &field, element.clone());
        if let DataType::Struct(fields) = field.data_type() {
            for f in fields {
                if !alias.eq_ignore_ascii_case(f.name()) {
                    bind(
                        f.name().clone(),
                        None,
                        f,
                        core::get_field(element.clone(), f.name().as_str()),
                    );
                }
            }
        }
        let columns = self.locals[frame..]
            .iter()
            .map(|l| l.column.clone())
            .filter(|c| !c.name.is_empty())
            .collect();
        self.model.sort_scopes.push((at, columns));
        let scope = Scope {
            aggregates: false,
            windows: false,
            marked: false,
            clause: "ARRAY_SORT ORDER BY",
            ..scope
        };
        self.place(at, model::PlaceKind::Argument, &scope, None);
        let mut fields = vec![self.string_literal("value"), element.clone()];
        let mut keys = Vec::new();
        for key in order.order_keys() {
            let syntax = key.expr()?;
            let range = syntax.syntax().text_range();
            if matches!(literal_operand(syntax.clone())?, ast::Expr::Literal(_))
                || number_token(syntax.clone()).is_some()
            {
                self.error(
                    range,
                    "ARRAY_SORT ORDER BY requires an expression, not an ordinal or untyped literal",
                );
                return None;
            }
            let value = self.expr(&syntax, scope)?;
            let ty = self.type_of(&value, scope)?;
            self.sort_type(&ty, range)?;
            fields.extend([self.string_literal(&format!("key{}", keys.len())), value]);
            let (asc, nulls_first) = direction(&key);
            keys.push(Key {
                descending: !asc,
                nulls_first,
            });
        }
        // The parser already diagnoses a missing key in an unfinished call.
        if keys.is_empty() {
            return None;
        }
        let body = fold::check_arithmetic(core::named_struct(fields), scope.schema?)
            .map_err(|e| self.datafusion_error(at, e))
            .ok()?;
        let body = if safe {
            library::error::check_builtins(body)
                .map_err(|e| self.datafusion_error(at, e))
                .ok()?
        } else {
            body
        };
        let body = lambda::defer_casts(body, std::slice::from_ref(&id), element)
            .map_err(|e| self.datafusion_error(at, e))
            .ok()?;
        Some((id, body, keys))
    }
}
