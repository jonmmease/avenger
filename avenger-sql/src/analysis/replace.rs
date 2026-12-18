//! Resolve a REPLACE_FIELDS call once, including nested paths and coercions.
use super::{
    build::cast,
    expr::Scope,
    model::{CallForm, Definition, FieldBase},
    Pass,
};
use crate::{
    library::replace::{replacement_type, udf, Path},
    types,
};
use avenger_sql_syntax::{
    ast::{self, AstNode},
    TextRange,
};
use datafusion::{arrow::datatypes::DataType, logical_expr::Expr};

impl Pass<'_> {
    pub(super) fn replace_fields(&mut self, call: &ast::CallExpr, scope: Scope) -> Option<Expr> {
        let range = call.syntax().text_range();
        let list = call.arg_list()?;
        if list.distinct_kw().is_some()
            || list.star_arg().is_some()
            || list.null_treatment().is_some()
            || list.call_where().is_some()
            || list.having_clause().is_some()
            || list.order_by().is_some()
            || list.call_limit().is_some()
            || call.over_clause().is_some()
        {
            self.error(
                range,
                "REPLACE_FIELDS takes a struct and value AS field arguments",
            );
            return None;
        }
        let mut arguments = list.arguments();
        let Some(ast::Argument::Arg(input)) = arguments.next() else {
            self.error(
                range,
                "REPLACE_FIELDS requires a struct as its first argument",
            );
            return None;
        };
        if input.replacement_path().is_some() || input.amp().is_some() {
            self.error(
                input.syntax().text_range(),
                "The first argument of REPLACE_FIELDS must be a struct expression",
            );
            return None;
        }
        let root = self.expr(&input.expr()?, scope)?;
        let ty = self.type_of(&root, scope)?;
        if !matches!(ty, DataType::Struct(_)) {
            self.error(
                input.syntax().text_range(),
                format!(
                    "REPLACE_FIELDS requires a STRUCT, found {}",
                    types::googlesql_name(&ty)
                ),
            );
            return None;
        }
        let mut args = vec![root];
        let mut paths: Vec<Path> = Vec::new();
        for argument in arguments {
            let at = argument.syntax().text_range();
            let ast::Argument::Arg(arg) = argument else {
                self.error(at, "Expected value AS field.path in REPLACE_FIELDS");
                return None;
            };
            let Some(target) = arg.replacement_path().filter(|_| arg.amp().is_none()) else {
                self.error(at, "Expected value AS field.path in REPLACE_FIELDS");
                return None;
            };
            let mut field_ty = &ty;
            let mut fields = Vec::new();
            self.model.field_bases.push(FieldBase {
                range: target.as_kw()?.text_range(),
                ty: ty.clone(),
            });
            let path = target.path()?;
            for part in path.name_refs() {
                let name = part.text()?;
                let at = part.syntax().text_range();
                let DataType::Struct(children) = field_ty else {
                    self.error(
                        at,
                        format!(
                            "Cannot access field {name} on {}",
                            types::googlesql_name(field_ty)
                        ),
                    );
                    return None;
                };
                let mut found = children
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| f.name().eq_ignore_ascii_case(&name));
                let Some((index, field)) = found.next() else {
                    self.error(at, format!("Struct has no field named {name}"));
                    return None;
                };
                if found.next().is_some() {
                    self.error(at, format!("Field name {name} is ambiguous"));
                    return None;
                }
                fields.push(index as u32);
                field_ty = field.data_type();
                self.use_name(
                    at,
                    Definition::Field {
                        name: field.name().clone(),
                        ty: Some(field_ty.clone()),
                    },
                );
                self.model.field_bases.push(FieldBase {
                    range: TextRange::new(path.syntax().text_range().start(), at.end()),
                    ty: field_ty.clone(),
                });
            }
            if fields.is_empty() {
                return None;
            }
            if paths
                .iter()
                .any(|p| fields.starts_with(&p.fields) || p.fields.starts_with(&fields))
            {
                self.error(
                    path.syntax().text_range(),
                    format!(
                        "REPLACE_FIELDS path {} overlaps an earlier replacement",
                        path.syntax()
                    ),
                );
                return None;
            }
            let value = arg.expr()?;
            let expr = self.expr(&value, scope)?;
            let expr = self.value_of_type(expr, field_ty, value.syntax().text_range(), scope)?;
            let field_ty = replacement_type(field_ty);
            let expr = if self.type_of(&expr, scope)? == field_ty {
                expr
            } else {
                cast(expr, field_ty)
            };
            args.push(expr);
            paths.push(Path { fields });
        }
        if paths.is_empty() {
            self.error(
                range,
                "REPLACE_FIELDS requires at least one value AS field.path",
            );
            return None;
        }
        self.model.calls.push(CallForm {
            range,
            form: format!(
                "REPLACE_FIELDS(input, value AS field.path, ...) -> {}",
                types::googlesql_name(&ty)
            )
            .into(),
            index: Some(0),
        });
        Some(udf(paths).call(args))
    }
}
