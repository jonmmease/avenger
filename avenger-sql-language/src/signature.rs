//! Signature help: the forms of the function whose arguments hold a cursor.

use std::ops::Range;

use avenger_sql::{
    data::options_description,
    library::{Accept, Arity, FormArg, Function, Label},
};
use avenger_sql_syntax::{
    ast::{self, AstNode, CreateStmt},
    SyntaxKind, SyntaxNode,
};

use crate::{
    collapse,
    hover::{callee, STRINGS},
    statements, Document, Offset,
};

/// The forms of a call's function, and the form and the parameter at the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureHelp {
    pub signatures: Vec<SignatureInfo>,
    /// The index of the form that the call takes, among `signatures`.
    pub active_signature: usize,
}

/// A form of a function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureInfo {
    /// The form as GoogleSQL writes it, such as `SUBSTR(value: STRING, position: INT64[,
    /// length: INT64]) -> STRING`.
    pub label: String,
    /// The function's summary.
    pub documentation: Option<String>,
    pub parameters: Vec<ParameterInfo>,
    /// The index of the parameter at the cursor, among `parameters`, when the form has one there.
    pub active_parameter: Option<usize>,
}

/// A parameter of a form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParameterInfo {
    /// The byte range of the parameter in the form's label.
    pub range: Range<usize>,
    pub documentation: Option<String>,
}

/// Where the cursor is among the arguments of a call.
struct At {
    /// The index of the argument among the call's positional arguments, when it is positional.
    position: Option<usize>,
    /// The name of a named argument, in lower case.
    name: Option<String>,
    /// The names of the call's named arguments, in lower case.
    named: Vec<String>,
    after_named: bool,
    /// The number of the call's positional arguments, with the one at the cursor.
    positional: usize,
    lambdas: Vec<(usize, usize)>,
}

impl Document {
    // An incomplete call may not resolve yet. NULL accepts a named mode
    // even though the one-argument overload defaults to INT64.
    pub(crate) fn byte_mask(&self, list: &ast::ArgList, call: &SyntaxNode, end: Offset) -> bool {
        let Some(ast::Argument::Arg(arg)) = list.arguments().next() else {
            return false;
        };
        if arg.range().end() > end {
            return false;
        }
        self.model().byte_masks.contains(&call.text_range())
    }

    /// The forms of the function of the call, table function, or pipe `CALL` whose argument list
    /// holds `offset`, when its function is a function of the library or a temporary function.
    pub fn signature_help(&self, offset: Offset) -> Option<SignatureHelp> {
        let offset = self.clamp(offset);
        let root = self.root();
        let (list, call) = call_at(&root, offset)?;
        let name = callee(&call)?;
        // A constructor of a chart's option comes before a temporary function of its name.
        let called = self.called(&call);
        let contextual = called.as_ref().is_some_and(|called| called.fills.is_some());
        if let (false, Some(header)) = (contextual, temporary_header(&root, &name, offset)) {
            return Some(function_help(
                &header,
                &name,
                &list,
                offset,
                self.model().call_at(call.text_range()),
            ));
        }
        let mut at = at(&list, offset);
        let called = called?;
        let function = called.function;
        let mut resolved = (self.model().calls.iter())
            .rfind(|form| form.range == call.text_range())
            .and_then(|form| form.index);
        // The ordering clause belongs to the array even when it is the receiver.
        if function.name == "ARRAY_SORT"
            && list.order_by().is_some_and(|o| o.range().start() <= offset)
        {
            at.position = Some(0);
            at.positional = 1;
        }
        // A trailing comma can extend an already resolved one-flag call.
        if function.name == "ARRAY_SORT"
            && resolved.is_some_and(|i| function.forms[i].signature.args.len() < at.positional)
        {
            resolved = None;
        }
        // A comma after the zip lambda or mode can only start the other
        // option. The call may already resolve without that option.
        if function.name == "ARRAY_ZIP" && at.name.is_none() {
            if at
                .lambdas
                .first()
                .is_some_and(|(i, _)| at.position == Some(i + 1))
            {
                at.position = None;
                at.positional -= 1;
            }
            if at.position.is_none() {
                if at.lambdas.is_empty() && at.named == ["mode"] {
                    at.name = Some("transformation".into());
                    at.named.push("transformation".into());
                    resolved = None;
                } else if !at.lambdas.is_empty() && !at.named.iter().any(|n| n == "mode") {
                    at.name = Some("mode".into());
                }
            }
        }
        if function.name == "ARRAY_REDUCE"
            && at
                .lambdas
                .last()
                .is_some_and(|(i, _)| at.position == Some(i + 1))
        {
            // A comma after the reducer can introduce a finisher. After
            // the finisher the only remaining argument is named.
            if at.lambdas.len() == 2 {
                at.position = None;
                at.positional -= 1;
                at.name = Some("ignore_nulls".into());
            } else {
                resolved = None;
            }
        }
        if matches!(function.name.as_str(), "BIT_AND" | "BIT_OR" | "BIT_XOR")
            && at.position == Some(1)
            && self.byte_mask(&list, &call, offset)
        {
            at.position = None;
            at.positional = 1;
            at.name = Some("mode".into());
            resolved = Some(1);
        }
        let active_signature = resolved
            .or_else(|| {
                (function.forms.iter())
                    .position(|form| takes(&function.name, &form.signature.args, &at))
            })
            .unwrap_or(0);
        let signatures = (function.forms.iter())
            .zip(function.signatures_named(&called.name))
            .map(|(form, label)| SignatureInfo {
                parameters: (form.signature.args.iter())
                    .zip(label.args)
                    .map(|(arg, range)| ParameterInfo {
                        range,
                        documentation: function_doc(function, arg),
                    })
                    .collect(),
                active_parameter: active(&form.signature.args, &at),
                label: label.text,
                documentation: Some(function.summary.clone()),
            })
            .collect();
        Some(SignatureHelp {
            signatures,
            active_signature,
        })
    }
}

/// The argument list that holds `offset`, between its parentheses, and its call, table function,
/// or pipe `CALL`.
pub(crate) fn call_at(root: &SyntaxNode, offset: Offset) -> Option<(ast::ArgList, SyntaxNode)> {
    // Trailing spaces of an unfinished call can belong to the script
    // instead of the argument list.
    let mut token = root.token_at_offset(offset).left_biased()?;
    if token.kind().is_trivia() {
        token = crate::token_before(root, offset)?;
    }
    let list = (token.parent_ancestors())
        .filter_map(ast::ArgList::cast)
        .find(|list| {
            let open = list.l_paren().map(|paren| paren.text_range().end());
            let close = list.r_paren().map(|paren| paren.text_range().start());
            open.is_some_and(|open| open <= offset) && close.is_none_or(|close| offset <= close)
        })?;
    let call = list.syntax().parent()?;
    Some((list, call))
}

/// The header of a SQL function, component, or tool, whose parameters a call takes: what signature
/// help and the completion of a call's parameters read.
#[derive(Clone, Debug)]
pub(crate) struct Header {
    pub(crate) path: Option<ast::Path>,
    generics: Option<ast::GenericList>,
    pub(crate) aliases: Vec<(avenger_sql_syntax::TextRange, String)>,
    window: bool,
    pub(crate) call_options: &'static [avenger_sql::library::standard::ComponentOption],
    pub(crate) params: Option<ast::ParamList>,
    pub(crate) returns: Option<ast::ReturnsClause>,
    pub(crate) options: Option<ast::Options>,
    pub(crate) is_component: bool,
}

impl From<&ast::CreateFunctionStmt> for Header {
    fn from(create: &ast::CreateFunctionStmt) -> Self {
        Header {
            path: create.name_path(),
            window: create.caller_window().is_some(),
            call_options: &[],
            generics: create.generic_list(),
            aliases: Vec::new(),
            params: create.param_list(),
            returns: create.returns_clause(),
            options: create.options(),
            is_component: false,
        }
    }
}

impl From<&ast::CreateComponentStmt> for Header {
    fn from(create: &ast::CreateComponentStmt) -> Self {
        Header {
            path: create.path(),
            window: false,
            call_options: avenger_sql::library::standard::component_options(create.kind()),
            generics: create.generic_list(),
            aliases: Vec::new(),
            params: create.param_list(),
            returns: None,
            options: create.options(),
            is_component: true,
        }
    }
}

/// The signature help of a call whose argument list `list` holds `offset`, of the function,
/// component, or tool of `header`, which the call names `name`, as a qualified name of a module's
/// member.
pub(crate) fn function_help(
    header: &Header,
    name: &str,
    list: &ast::ArgList,
    offset: Offset,
    resolved: Option<&avenger_sql::analysis::CallForm>,
) -> SignatureHelp {
    let mut signature = header.signature(name, resolved);
    signature.active_parameter = active_declared(header, list, offset);
    SignatureHelp {
        signatures: vec![signature],
        active_signature: 0,
    }
}

/// Where `offset` is among the arguments of `list`.
fn at(list: &ast::ArgList, offset: Offset) -> At {
    let mut at = At {
        position: None,
        name: None,
        named: Vec::new(),
        after_named: false,
        positional: usize::from(list.receiver().is_some()),
        lambdas: Vec::new(),
    };
    // The argument at the cursor is the one after the commas before it.
    let index = (list.syntax().children_with_tokens())
        .filter(|element| {
            element.kind() == SyntaxKind::COMMA && element.text_range().end() <= offset
        })
        .count();
    let mut at_cursor = false;
    for (i, argument) in list.written_arguments().enumerate() {
        let here = i == index;
        at_cursor |= here;
        if let ast::Argument::LambdaArg(lambda) = &argument {
            at.lambdas.push((at.positional, lambda.names().count()));
        }
        if let Some(label) = argument.label() {
            let name = label.text().map(|name| name.to_ascii_lowercase());
            if here {
                at.name = name.clone();
            }
            at.named.extend(name);
        } else if !at.named.is_empty() {
            // The label under construction has no arrow yet.
            if !here {
                at.after_named = true;
            }
        } else {
            if here {
                at.position = Some(at.positional);
            }
            at.positional += 1;
        }
    }
    // Inside an inline `GROUP BY` modifier, keep the call signature visible without highlighting
    // a positional or named argument.
    let in_group_by = list
        .call_group_by()
        .is_some_and(|gb| gb.syntax().text_range().start() <= offset);
    // A trailing comma starts another positional argument only before named arguments.
    if !in_group_by && !at_cursor && at.named.is_empty() {
        at.position = Some(at.positional);
        at.positional += 1;
    }
    if in_group_by {
        at.position = None;
        at.name = None;
    }
    at
}

/// The index of the argument of a form with `args` at the cursor `at`.
fn active(args: &[FormArg], at: &At) -> Option<usize> {
    if let Some(name) = &at.name {
        return (args.iter()).position(|arg| arg.param.eq_ignore_ascii_case(name));
    }
    let position = at.position?;
    let positional: Vec<usize> = (args.iter().enumerate())
        .filter(|(_, arg)| !arg.named_only)
        .map(|(index, _)| index)
        .collect();
    match positional.get(position) {
        Some(&index) => Some(index),
        None => (positional.last().copied()).filter(|&index| args[index].arity == Arity::Repeated),
    }
}

/// Whether a form with `args` takes the call's positional arguments and its named arguments.
fn takes(name: &str, args: &[FormArg], at: &At) -> bool {
    use avenger_sql::library::binding::{prefix, Slot};
    let slots = args
        .iter()
        .map(|a| Slot::library(name, a))
        .collect::<Vec<_>>();
    let labels = std::iter::repeat_n(None, at.positional)
        .chain(at.named.iter().map(|n| Some(n.as_str())))
        .collect::<Vec<_>>();
    if at.after_named || prefix(&slots, &labels).is_err() {
        return false;
    }
    let positional: Vec<&FormArg> = args.iter().filter(|arg| !arg.named_only).collect();
    if at.named.iter().any(|n| n == "transformation") {
        // The label selects the form even while editing the lambda's header.
        if positional
            .get(at.positional)
            .is_none_or(|arg| arg.param != "transformation")
        {
            return false;
        }
    } else {
        // An earlier value cannot fill a lambda slot. For instance, in
        // ARRAY_REDUCE(xs, 0, s -> ...) the 0 rules out an unseeded fold.
        for (i, arg) in positional.iter().take(at.positional).enumerate() {
            if Some(i) != at.position
                && matches!(arg.accept, Accept::Lambda { .. })
                && !at.lambdas.iter().any(|&(index, _)| index == i)
            {
                return false;
            }
        }
        for &(i, n) in &at.lambdas {
            let Some(Accept::Lambda { params, .. }) = positional.get(i).map(|a| &a.accept) else {
                return false;
            };
            if n != params.len() {
                return false;
            }
        }
    }
    let fits = positional.len() >= at.positional
        || positional
            .last()
            .is_some_and(|arg| arg.arity == Arity::Repeated);
    fits && (at.named.iter())
        .all(|name| args.iter().any(|arg| arg.param.eq_ignore_ascii_case(name)))
}

/// The doc of the parameter of `arg`, when the function has one.
fn function_doc(function: &Function, arg: &FormArg) -> Option<String> {
    let param = function.param_named(&arg.param)?;
    Some(match param.forms(Some(STRINGS)) {
        Some(forms) => format!("{}\n\n{}", param.doc, forms.markdown()),
        None => param.doc.clone(),
    })
}

/// The `CREATE FUNCTION` of the script's temporary function `name` before `offset`, the last
/// one when the script replaces it.
pub(crate) fn temporary_function(
    root: &SyntaxNode,
    name: &str,
    offset: Offset,
) -> Option<ast::CreateFunctionStmt> {
    statements(root)
        .filter_map(|stmt| match stmt {
            ast::Stmt::CreateFunctionStmt(create) => Some(create),
            _ => None,
        })
        .filter(|create| create.syntax().text_range().end() <= offset)
        .filter(|create| {
            (create.name_path().and_then(|path| path.names()))
                .is_some_and(|names| names.join(".").eq_ignore_ascii_case(name))
        })
        .last()
}

/// The header of the local function, component or tool visible at `offset`.
pub(crate) fn temporary_header(root: &SyntaxNode, name: &str, offset: Offset) -> Option<Header> {
    if let Some(create) = temporary_function(root, name, offset) {
        return Some(Header::from(&create));
    }
    statements(root)
        .filter_map(|stmt| match stmt {
            ast::Stmt::CreateComponentStmt(create) => Some(create),
            _ => None,
        })
        .filter(|create| create.syntax().text_range().end() <= offset)
        .find(|create| {
            (create.path().and_then(|path| path.names()))
                .is_some_and(|names| names.join(".").eq_ignore_ascii_case(name))
        })
        .map(|create| Header::from(&create))
}

fn active_declared(header: &Header, list: &ast::ArgList, offset: Offset) -> Option<usize> {
    let mut at = at(list, offset);
    if list
        .syntax()
        .parent()
        .is_some_and(|call| call.kind() == SyntaxKind::PIPE_CALL)
    {
        let table = header.params.as_ref().and_then(|list| {
            list.parameters()
                .position(|p| matches!(p.param_type(), Some(ast::ParamType::AnyTable(_))))
        });
        if let (Some(slot), Some(index)) = (table, at.position.as_mut()) {
            if *index >= slot {
                *index += 1;
            }
        }
    }

    let params = header.params.as_ref()?;
    if let Some(name) = at.name {
        return params
            .parameters()
            .position(|p| {
                p.name()
                    .and_then(|n| n.text())
                    .is_some_and(|n| n.eq_ignore_ascii_case(&name))
            })
            .or_else(|| {
                header
                    .call_options
                    .iter()
                    .position(|o| o.name.eq_ignore_ascii_case(&name))
                    .map(|i| params.parameters().count() + i)
            });
    }
    at.position.filter(|&p| p < params.parameters().count())
}

impl Header {
    // Replace only resolved type occurrences. Field and parameter names can
    // use exactly the same spelling as an alias.
    fn text(&self, syntax: &SyntaxNode) -> String {
        let mut text = syntax.to_string();
        let span = syntax.text_range();
        for (range, replacement) in self.aliases.iter().rev() {
            if span.contains_range(*range) {
                let start = usize::from(range.start() - span.start());
                text.replace_range(start..start + usize::from(range.len()), replacement);
            }
        }
        collapse(&text)
    }
    pub(crate) fn parameter_label(&self, p: &ast::Parameter) -> String {
        let name = p.name().and_then(|n| n.text()).unwrap_or_default();
        let write = p
            .mode()
            .is_some_and(|t| matches!(t.kind(), SyntaxKind::OUT_KW | SyntaxKind::INOUT_KW));
        let mut text = format!(
            "{}{name}: {}",
            if write { "&" } else { "" },
            p.param_type()
                .map(|t| self.text(t.syntax()))
                .unwrap_or_default()
        );
        if p.column_kw().is_some() {
            text.push_str(" COLUMN");
        }
        if p.aggregate_kw().is_some() {
            text.push_str(" NOT AGGREGATE");
        }
        if let Some(default) = p.expr() {
            text.push_str(&format!(" DEFAULT {}", self.text(default.syntax())));
        }
        text
    }
    pub(crate) fn signature(
        &self,
        name: &str,
        call: Option<&avenger_sql::analysis::CallForm>,
    ) -> SignatureInfo {
        let mut label = Label::new(name);
        let mut parameters = Vec::new();
        for param in self.params.iter().flat_map(|p| p.parameters()) {
            let optional = param.expr().is_some()
                || param.mode().is_some_and(|m| m.kind() == SyntaxKind::OUT_KW);
            label.parameter(
                &self.parameter_label(&param),
                if optional {
                    Arity::Optional
                } else {
                    Arity::Required
                },
            );
            parameters.push(ParameterInfo {
                range: label.args.last().unwrap().clone(),
                documentation: crate::hover::parameter_doc(&param),
            });
        }
        for option in self.call_options {
            label.parameter(
                &format!("{} => {}", option.name, option.ty),
                Arity::Optional,
            );
            parameters.push(ParameterInfo {
                range: label.args.last().unwrap().clone(),
                documentation: Some(option.doc.into()),
            });
        }
        label.text.push(')');
        let result = self
            .returns
            .as_ref()
            .map(|r| {
                if let Some(ty) = r.ty() {
                    return self.text(ty.syntax());
                }
                self.text(r.syntax())
                    .split_once(' ')
                    .map(|(_, t)| t.to_owned())
                    .unwrap_or_default()
            })
            .filter(|result| !result.is_empty())
            .or_else(|| (!self.call_options.is_empty()).then(|| "CHART".into()))
            .or_else(|| match &call?.form {
                avenger_sql::analysis::CallSignature::Bound { result, .. }
                    if !result.is_empty() =>
                {
                    Some(result.clone())
                }
                _ => None,
            });
        if let Some(result) = result {
            label.text.push_str(&format!(" -> {result}"));
        }
        if self.window {
            label.text.push_str(" OVER (...)");
        }
        let bounds = self
            .generics
            .iter()
            .flat_map(|g| g.generic_params())
            .filter_map(|g| {
                let name = g.name()?.text()?;
                let types = g.types().map(|t| self.text(t.syntax())).collect::<Vec<_>>();
                Some(format!(
                    "{name}: {}",
                    if types.is_empty() {
                        "ANY".into()
                    } else {
                        types.join(" | ")
                    }
                ))
            })
            .collect::<Vec<_>>();
        if !bounds.is_empty() {
            label
                .text
                .push_str(&format!(" where {}", bounds.join(", ")));
        }
        SignatureInfo {
            label: label.text,
            documentation: self.options.as_ref().and_then(options_description),
            parameters,
            active_parameter: None,
        }
    }

    pub(crate) fn hover(
        &self,
        name: &str,
        call: Option<&avenger_sql::analysis::CallForm>,
    ) -> String {
        let info = self.signature(name, call);
        let params = self
            .params
            .iter()
            .flat_map(|p| p.parameters())
            .map(|p| {
                let name = p.name().and_then(|n| n.text()).unwrap_or_default();
                if p.mode()
                    .is_some_and(|m| matches!(m.kind(), SyntaxKind::INOUT_KW | SyntaxKind::OUT_KW))
                {
                    format!("&{name}")
                } else {
                    name
                }
            })
            .collect::<Vec<_>>();
        let mut markdown = format!("```googlesql\n{}\n```", info.label);
        let templated = self.generics.is_some()
            || self.params.iter().flat_map(|p| p.parameters()).any(|p| {
                matches!(
                    p.param_type(),
                    Some(ast::ParamType::AnyType(_) | ast::ParamType::AnyTable(_))
                )
            });
        let table = call.is_some_and(|c| {
            matches!(&c.form,
            avenger_sql::analysis::CallSignature::Bound {columns,..} if !columns.is_empty())
        });
        if templated || table {
            markdown.push_str(&resolved_label(
                name,
                call,
                &params,
                &info.label,
                self.window,
            ));
        }
        crate::hover::describe(&mut markdown, info.documentation.as_deref());
        let names = params
            .iter()
            .map(String::as_str)
            .chain(self.call_options.iter().map(|o| o.name));
        for (param, info) in names.zip(&info.parameters) {
            if let Some(doc) = &info.documentation {
                markdown.push_str(&format!("\n\n+ `{param}`: {doc}"));
            }
        }
        markdown
    }
}

pub(crate) fn resolved_label(
    name: &str,
    call: Option<&avenger_sql::analysis::CallForm>,
    params: &[String],
    label: &str,
    window: bool,
) -> String {
    use avenger_sql::analysis::CallSignature;
    let Some(call) = call else {
        return String::new();
    };
    let CallSignature::Bound {
        arguments,
        result,
        columns,
        ..
    } = &call.form
    else {
        return String::new();
    };
    if result.is_empty() {
        return String::new();
    }
    let mut concrete = Label::new(name);
    for a in arguments {
        let Some(param) = params.get(a.slot) else {
            return String::new();
        };
        concrete.parameter(&format!("{param}: {}", a.ty), Arity::Required);
    }
    concrete.text.push_str(&format!(") -> {result}"));
    if !columns.is_empty() {
        let fields = columns
            .iter()
            .map(|(n, t)| format!("{n} {t}"))
            .collect::<Vec<_>>();
        concrete.text.push_str(&format!("<{}>", fields.join(", ")));
    }
    if window {
        concrete.text.push_str(" OVER (...)");
    }
    if concrete.text == label || concrete.text.len() > 350 {
        return String::new();
    }
    format!("\n\nResolved as `{}`", concrete.text)
}
