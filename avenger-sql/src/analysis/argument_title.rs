//! Argument metadata belongs to the lexical invocation. Looking up a title
//! never resolves the parameter as a column or reads its current value.
use super::{component::Component, selection::single_name, Definition, Pass};
use avenger_sql_syntax::ast::{self, AstNode};
use datafusion::{logical_expr::Expr, scalar::ScalarValue};

const HELP: &str = "Use ARGUMENT_TITLE(target) inside a component or tool that declares target. Pass the parameter name without &.";

impl Pass<'_> {
    /// Validate even an uncalled definition, before generic types are known.
    pub(super) fn title_parameter(
        &mut self,
        call: &ast::CallExpr,
        component: &Component,
    ) -> Option<usize> {
        let list = call.arg_list()?;
        let mut args = list.arguments();
        let arg = args.next();
        let direct = match &arg {
            Some(ast::Argument::Arg(a)) if a.amp().is_none() && a.replacement_path().is_none() => {
                a.expr().as_ref().and_then(single_name)
            }
            _ => None,
        };
        let extra = args.next().is_some()
            || list.distinct_kw().is_some()
            || list.star_arg().is_some()
            || list.null_treatment().is_some()
            || list.call_where().is_some()
            || list.order_by().is_some()
            || list.having_clause().is_some()
            || list.call_limit().is_some()
            || call.over_clause().is_some()
            || call.receiver().is_some();
        let Some((name, at)) = direct.filter(|_| !extra) else {
            let at = if extra {
                list.range()
            } else {
                arg.as_ref().map_or(list.range(), |arg| arg.range())
            };
            self.report(at, "ARGUMENT_TITLE takes one direct parameter name")
                .help(HELP);
            return None;
        };
        let Some(index) = component
            .params
            .iter()
            .position(|p| p.name.eq_ignore_ascii_case(&name))
        else {
            self.report(at, format!("ARGUMENT_TITLE needs a parameter of {}. No parameter named `{name}` is declared here", component.name)).help(HELP);
            return None;
        };
        let param = &component.params[index];
        if component.module.is_none() {
            self.use_name(
                at,
                Definition::Variable {
                    name: param.name.clone(),
                    definition: Some(param.definition),
                    ty: param.ty.as_ref().map(|f| f.data_type().clone()),
                    description: None,
                },
            );
        }
        Some(index)
    }

    pub(super) fn argument_title(&mut self, call: &ast::CallExpr) -> Option<Expr> {
        let Some(instance) = self.instance.filter(|_| self.bodies == 0) else {
            self.report(
                call.range(),
                "ARGUMENT_TITLE is only available in a component or tool",
            )
            .help(HELP);
            return None;
        };
        let component = self.instances[instance].definition.as_ref()?;
        let Some((_, index)) = component
            .title_params
            .iter()
            .find(|(at, _)| *at == call.range())
        else {
            self.error(call.range(), HELP);
            return None;
        };
        self.bound_title(instance, *index)
    }

    pub(super) fn bound_title(&self, instance: usize, index: usize) -> Option<Expr> {
        let missing = || Expr::Literal(ScalarValue::Utf8View(None), None);
        let binding = self.bindings[instance].as_ref()?;
        let definition = self.instances[instance].definition.as_ref()?;
        let name = &definition.params[index].name;
        if definition.params[index].row {
            let field = binding
                .fields
                .iter()
                .find(|f| f.param.eq_ignore_ascii_case(name))?;
            return Some(match self.records[field.record].argument_title() {
                // Mark records also carry inferred labels as Arrow Utf8.
                Some(Expr::Literal(ScalarValue::Utf8(value), _)) => {
                    Expr::Literal(ScalarValue::Utf8View(value), None)
                }
                Some(title) => title,
                None => missing(),
            });
        }
        // Targets and constant inputs bind before the view. Retain the source
        // spelling, including for private locals, and stop at omitted arguments.
        let Some((source, _)) = binding.args[index]
            .as_ref()
            .and_then(|(value, _)| super::selection_set::unparen(value.clone()))
            .and_then(|value| single_name(&value))
        else {
            return Some(missing());
        };
        if let Some(parent) = self.instances[instance].parent {
            if let Some(i) = self.instances[parent]
                .definition
                .as_ref()?
                .params
                .iter()
                .position(|p| p.name.eq_ignore_ascii_case(&source))
            {
                return self.bound_title(parent, i);
            }
        }
        Some(self.string_literal(&source))
    }
}
