//! Resolve a REPLACE_FIELDS call once, including nested paths and coercions.
use super::{
    expr::Scope,
    model::{CallForm, Definition, FieldBase},
    Pass,
};
use crate::{
    library::{
        replace::{replacement_type, udf, Path},
        Ty,
    },
    types,
};
use avenger_sql_syntax::{
    ast::{self, AstNode},
    TextRange,
};
use datafusion::{
    arrow::datatypes::{DataType, Field},
    logical_expr::Expr,
};

impl Pass<'_> {
    pub(super) fn resolve_replace_path(
        &mut self,
        root_field: &Field,
        path_range: TextRange,
        parts: &[ast::NameRef],
        existing: &[Path],
        open_bound: Option<&Ty>,
        overlap_label: &str,
    ) -> Option<(Path, Field)> {
        let mut current_field: &Field = root_field;
        let mut bound = open_bound.cloned();
        let mut fields = Vec::new();
        for part in parts {
            let name = part.text()?;
            let at = part.syntax().text_range();
            let next_bound = self.check_open_bound_field(bound.as_ref(), &name, at)?;
            if types::is_union(current_field) {
                self.error(
                    at,
                    format!(
                        "Cannot replace fields inside union type {}",
                        types::field_name(current_field)
                    ),
                );
                return None;
            }
            let DataType::Struct(children) = current_field.data_type() else {
                self.error(
                    at,
                    format!(
                        "Cannot access field {name} on {}",
                        types::field_name(current_field)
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
            current_field = field.as_ref();
            bound = next_bound;
            self.use_name(
                at,
                Definition::Field {
                    name: field.name().clone(),
                    ty: Some(current_field.clone()),
                },
            );
            self.model.field_bases.push(FieldBase {
                range: TextRange::new(path_range.start(), at.end()),
                ty: current_field.clone(),
            });
        }
        if fields.is_empty() {
            return None;
        }
        if existing
            .iter()
            .any(|p| fields.starts_with(&p.fields) || p.fields.starts_with(&fields))
        {
            self.error(
                path_range,
                format!("{overlap_label} path overlaps an earlier replacement"),
            );
            return None;
        }
        Some((Path { fields }, current_field.clone()))
    }

    pub(super) fn coerce_replacement_value(
        &mut self,
        expr: Expr,
        field: &Field,
        at: TextRange,
        scope: Scope,
    ) -> Option<Expr> {
        if let Some(expected_lit) = types::literal_value(field) {
            let input = self.call_input(&expr, None, scope)?;
            let valid = match &input.ty {
                Ty::StringLiteral(s) => *s == expected_lit,
                Ty::String => input.string_literal.as_deref() == Some(expected_lit.as_str()),
                _ => false,
            };
            if !valid {
                self.error(
                    at,
                    format!(
                        "Cannot replace literal field {} with {}",
                        types::format_string_literal(&expected_lit),
                        input.ty
                    ),
                );
                return None;
            }
        }
        let expr = self.value_of_field(expr, field, at, scope)?;
        let target_dt = replacement_type(field.data_type());
        let target_field = field.clone().with_data_type(target_dt);
        Some(self.cast_matching_field(expr, &target_field, scope))
    }

    pub(super) fn replace_fields(&mut self, call: &ast::CallExpr, scope: Scope) -> Option<Expr> {
        let range = call.syntax().text_range();
        let list = call.arg_list()?;
        if list.distinct_kw().is_some()
            || list.star_arg().is_some()
            || list.null_treatment().is_some()
            || list.call_where().is_some()
            || list.having_clause().is_some()
            || list.call_group_by().is_some()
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
        let root_syntax = input.expr()?;
        let open_bound = self.expr_open_bound(&root_syntax, scope);
        let root = self.expr(&root_syntax, scope)?;
        let root_field = self.field_of(&root, scope)?;
        if types::is_union(&root_field) || !matches!(root_field.data_type(), DataType::Struct(_)) {
            self.error(
                input.syntax().text_range(),
                format!(
                    "REPLACE_FIELDS requires a STRUCT, found {}",
                    types::field_name(&root_field)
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
            self.model.field_bases.push(FieldBase {
                range: target.as_kw()?.text_range(),
                ty: root_field.clone(),
            });
            let path = target.path()?;
            let parts: Vec<ast::NameRef> = path.name_refs().collect();
            let (resolved_path, field) = self.resolve_replace_path(
                &root_field,
                path.syntax().text_range(),
                &parts,
                &paths,
                open_bound.as_ref(),
                &format!("REPLACE_FIELDS {}", path.syntax()),
            )?;
            let value = arg.expr()?;
            let target_ty = Ty::of_field(&field);
            let expr = self.typed_child(
                &value,
                target_ty.as_ref().map(super::expr::Expected::ty),
                scope,
            )?;
            let expr =
                self.coerce_replacement_value(expr, &field, value.syntax().text_range(), scope)?;
            args.push(expr);
            paths.push(resolved_path);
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
                types::field_name(&root_field)
            )
            .into(),
            index: Some(0),
        });
        Some(udf(paths).call(args))
    }
}
