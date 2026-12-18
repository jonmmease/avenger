//! Signature help: the forms of the function whose arguments hold a cursor.

use std::ops::Range;

use avenger_sql::{
    data::options_description,
    library::{Accept, Arity, FormArg, Function},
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
            return Some(SignatureHelp {
                signatures: vec![temporary_signature(&header, &list, offset)],
                active_signature: 0,
            });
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
            .or_else(|| (function.forms.iter()).position(|form| takes(&form.signature.args, &at)))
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
    generics: Option<ast::GenericList>,
    pub(crate) path: Option<ast::Path>,
    pub(crate) params: Option<ast::ParamList>,
    pub(crate) returns: Option<ast::ReturnsClause>,
    pub(crate) options: Option<ast::Options>,
}

impl From<&ast::CreateFunctionStmt> for Header {
    fn from(create: &ast::CreateFunctionStmt) -> Self {
        Header {
            generics: create.generic_list(),
            path: create.name_path(),
            params: create.param_list(),
            returns: create.returns_clause(),
            options: create.options(),
        }
    }
}

impl From<&ast::CreateComponentStmt> for Header {
    fn from(create: &ast::CreateComponentStmt) -> Self {
        Header {
            generics: create.generic_list(),
            path: create.path(),
            params: create.param_list(),
            returns: None,
            options: create.options(),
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
) -> SignatureHelp {
    let mut signature = temporary_signature(header, list, offset);
    let written = (header.path.as_ref())
        .map(|path| path.syntax().to_string())
        .unwrap_or_default();
    // The label starts with the name that the call writes, and the parameters' ranges move.
    let shift = name.len() as isize - written.len() as isize;
    signature.label = format!("{name}{}", &signature.label[written.len()..]);
    for parameter in &mut signature.parameters {
        let range = &mut parameter.range;
        *range = (range.start as isize + shift) as usize..(range.end as isize + shift) as usize;
    }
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
        } else {
            if here {
                at.position = Some(at.positional);
            }
            at.positional += 1;
        }
    }
    // A trailing comma starts another positional argument only before named arguments.
    if !at_cursor && at.named.is_empty() {
        at.position = Some(at.positional);
        at.positional += 1;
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
fn takes(args: &[FormArg], at: &At) -> bool {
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

/// The signature of a temporary function, component, or tool, as its `CREATE` writes its
/// parameters.
fn temporary_signature(header: &Header, list: &ast::ArgList, offset: Offset) -> SignatureInfo {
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

    let name = (header.path.as_ref())
        .map(|path| path.syntax().to_string())
        .unwrap_or_default();
    let generic = header
        .generics
        .as_ref()
        .map(|g| collapse(&g.syntax().to_string()))
        .unwrap_or_default();
    let mut label = format!("{name}{generic}(");
    let mut parameters = Vec::new();
    let mut names = Vec::new();
    for (index, parameter) in (header.params.iter())
        .flat_map(|list| list.parameters())
        .enumerate()
    {
        if index > 0 {
            label.push_str(", ");
        }
        let text = crate::hover::parameter_text(&parameter);
        parameters.push(ParameterInfo {
            range: label.len()..label.len() + text.len(),
            documentation: crate::hover::parameter_doc(&parameter),
        });
        label.push_str(&text);
        names.push(
            parameter
                .name()
                .and_then(|name| name.text())
                .unwrap_or_default(),
        );
    }
    label.push(')');
    if let Some(returns) = &header.returns {
        label.push(' ');
        label.push_str(&collapse(&returns.syntax().to_string()));
    }
    let active_parameter = match &at.name {
        Some(name) => names
            .iter()
            .position(|param| param.eq_ignore_ascii_case(name)),
        None => at.position.filter(|&position| position < parameters.len()),
    };
    SignatureInfo {
        label,
        documentation: header.options.as_ref().and_then(options_description),
        parameters,
        active_parameter,
    }
}
