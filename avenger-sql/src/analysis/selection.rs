//! Selections: a `DECLARE name SELECTION`, which a select tool writes, and its reads, which are
//! true for the rows that it selects.
//!
//! A selection is not a value: a read of it lowers to a call of avenger-selection-datafusion's
//! `selected` on a placeholder of its state, `$__sel_<name>`, which a run binds with
//! `bind_selections` before it binds the values of the variables. A read needs rows, so a
//! selection can't stand where a constant does, and its SET accepts a predicate, never a scalar assignment.

use avenger_selection::Resolution;
use avenger_sql_syntax::{
    ast::{self, AstNode},
    TextRange,
};
use datafusion::{
    arrow::datatypes::DataType,
    common::{
        tree_node::{TreeNode, TreeNodeRecursion},
        ExprSchema, ScalarValue,
    },
    logical_expr::{
        expr::{Placeholder, ScalarFunction},
        Expr,
    },
};

use super::{expr::Scope, model::Definition, selection_checks::Read, Pass, StatementPlan};

/// A selection of a script, by its `DECLARE`.
#[derive(Clone, Debug, PartialEq)]
pub struct Selection {
    pub name: String,
    /// How the selection combines the clauses of its owners, `'intersect'` by default.
    pub resolution: Resolution,
    /// The `description` of its `OPTIONS`.
    pub description: Option<String>,
    /// The range of its name in its `DECLARE`.
    pub definition: TextRange,
    /// The columns that the clauses of the script's tools that write the selection test: none
    /// when no tool of the script writes it, and `None` when a tool's columns are unknown, such
    /// as a point tool's without keys.
    pub fields: Option<Vec<String>>,
}

/// The name of the placeholder of the state of the selection `name`, without its `$`, as a run
/// binds it.
pub fn placeholder(name: &str) -> String {
    format!("{PLACEHOLDER}{name}")
}

/// The prefix of the name of the placeholder of a selection's state.
const PLACEHOLDER: &str = "__sel_";

/// The names of the selections whose states `plan` reads, by the placeholders of its `selected`
/// calls.
pub fn reads(plan: &datafusion::logical_expr::LogicalPlan) -> std::collections::BTreeSet<String> {
    let mut names = std::collections::BTreeSet::new();
    let _ = plan.apply_with_subqueries(|node| {
        node.apply_expressions(|expr| {
            expr.apply(|expr| {
                if let Expr::Placeholder(Placeholder { id, .. }) = expr {
                    if let Some(name) = id.trim_start_matches('$').strip_prefix(PLACEHOLDER) {
                        names.insert(name.to_string());
                    }
                }
                Ok(datafusion::common::tree_node::TreeNodeRecursion::Continue)
            })
        })
    });
    names
}

/// The resolutions of a selection, by the values of the option `resolution`.
const RESOLUTIONS: [(&str, Resolution); 3] = [
    ("global", Resolution::Global),
    ("union", Resolution::Union),
    ("intersect", Resolution::Intersect),
];

/// The resolution of the value `text` of the option `resolution`.
fn resolution(text: &str) -> Option<Resolution> {
    (RESOLUTIONS.iter())
        .find(|(name, _)| name.eq_ignore_ascii_case(text))
        .map(|(_, resolution)| *resolution)
}

/// The value of the option `resolution` of `resolution`.
pub fn resolution_name(resolution: Resolution) -> &'static str {
    (RESOLUTIONS.iter())
        .find(|(_, other)| *other == resolution)
        .map(|(name, _)| *name)
        .expect("every resolution has a name")
}

/// Whether `expr` reads a selection directly, as a selection's name or a `selected` call does.
pub(super) fn is_read(expr: &Expr) -> bool {
    matches!(expr, Expr::ScalarFunction(call) if call.func.name() == "selected")
}

impl Pass<'_> {
    /// The selections of a `DECLARE ... SELECTION`, which plans nothing: each name's selection,
    /// with the resolution of its `OPTIONS`.
    pub(super) fn declare_selection(&mut self, declare: &ast::DeclareStmt) -> Vec<StatementPlan> {
        if self.instance.is_some() {
            self.report(
                declare.syntax().text_range(),
                "a component's body declares no SELECTION: its tools and SET statements write a \
                 selection of the caller, through a target",
            )
            .help("give the component an `INOUT name SELECTION` target, and the call `&name`");
            return Vec::new();
        }
        if let Some(expr) = declare.expr() {
            self.error(
                expr.syntax().text_range(),
                "a SELECTION takes no DEFAULT: it starts empty, and its tools write it",
            );
            return Vec::new();
        }
        let (description, resolved) =
            crate::data::selection_options(declare.options().as_ref(), &mut self.diagnostics);
        let resolved = (resolved.as_deref())
            .and_then(resolution)
            .unwrap_or(Resolution::Intersect);
        for name in declare.names() {
            let (Some(text), at) = (name.text(), name.syntax().text_range()) else {
                continue;
            };
            if self.declared(&text) {
                self.error(at, format!("Variable '{text}' redeclaration"));
                continue;
            }
            self.selections.push(Selection {
                name: text,
                resolution: resolved,
                description: description.clone(),
                definition: at,
                fields: Some(Vec::new()),
            });
        }
        Vec::new()
    }

    /// Whether the script declares a variable or a selection of the name `name`.
    pub(super) fn declared(&self, name: &str) -> bool {
        let named = |other: &str| other.eq_ignore_ascii_case(name);
        (self.variables.iter()).any(|variable| named(&variable.name))
            || (self.selections.iter()).any(|selection| named(&selection.name))
    }

    /// The selection `name`, as the name at `range` of the model, when the script declares one.
    pub(super) fn use_selection(&mut self, name: &str, range: TextRange) -> Option<Selection> {
        // In a component's body or view, a name reads the instance's names alone.
        let bound;
        let name = match self.instance {
            Some(instance) => {
                bound = self.instance_variable(instance, name)?;
                bound.as_str()
            }
            None => name,
        };
        let selection = (self.selections.iter())
            .find(|selection| selection.name.eq_ignore_ascii_case(name))
            .cloned()?;
        self.use_name(
            range,
            Definition::Selection {
                name: selection.name.clone(),
                definition: Some(selection.definition),
                resolution: selection.resolution,
                description: selection.description.clone(),
            },
        );
        Some(selection)
    }

    /// The read of `selection` at `range` in `scope`, whether it selects each row, with what an
    /// empty selection selects and the ids of the marks whose clauses it skips, or `None` after
    /// the error of a scope without rows.
    pub(super) fn read_selection(
        &mut self,
        selection: &Selection,
        range: TextRange,
        scope: Scope,
        empty: Option<&str>,
        excluded: Vec<(String, TextRange)>,
        partition_ids: Vec<(String, TextRange)>,
    ) -> Option<Expr> {
        if !has_rows(&scope) && !scope.restyle_allowed {
            self.error(range, not_a_value(&selection.name, scope.clause));
            return None;
        }
        let mut excluded: Vec<_> = excluded
            .into_iter()
            .map(|(id, at)| (self.excluded_id(&id), at))
            .collect();
        let mut without: Vec<_> = excluded.iter().map(|(id, _)| id.clone()).collect();
        let partition_ids: Vec<_> = partition_ids
            .into_iter()
            .map(|(id, at)| (self.excluded_id(&id), at))
            .collect();
        let mut owners = Vec::new();
        let mut partition = None;
        if !partition_ids.is_empty() {
            self.used_known = true;
            let mut schema = None;
            for (id, at) in &partition_ids {
                let writers = self
                    .known
                    .panels
                    .iter()
                    .filter(|w| w.selection == selection.name && self.excludes(id, &w.owner))
                    .cloned()
                    .collect::<Vec<_>>();
                for writer in writers {
                    let Some(keys) = writer.keys else {
                        self.error(*at,format!("Cannot infer the panel of `{id}`. Group by named columns or use `exclude` to skip all panels"));
                        continue;
                    };
                    if keys.is_empty() {
                        excluded.push((writer.owner.clone(), *at));
                        without.push(writer.owner);
                        continue;
                    }
                    if schema.as_ref().is_some_and(|known| known != &keys) {
                        self.error(
                            *at,
                            "The writers in `exclude_partition` need the same panel columns and types",
                        );
                        continue;
                    }
                    if schema.is_none() {
                        let mut args = Vec::new();
                        for (name, ty) in &keys {
                            let columns: Vec<_> =
                                scope.columns.iter().filter(|c| c.named(name)).collect();
                            match columns.as_slice() {
                                [col]
                                    if scope.schema.and_then(|s| s.data_type(&col.column).ok())
                                        == Some(ty) =>
                                {
                                    args.push(datafusion::logical_expr::lit(name.clone()));
                                    args.push(Expr::Column(col.column.clone()));
                                }
                                _ => {
                                    self.report(*at, format!("`exclude_partition` for `{id}` needs one panel column `{name}` of type {}",crate::types::googlesql_name(ty)))
                                        .help("Carry the panel columns through the input or use `exclude` to skip every panel");
                                    return None;
                                }
                            }
                        }
                        partition = Some(datafusion::functions::core::expr_fn::named_struct(args));
                        schema = Some(keys);
                    }
                    if !owners.contains(&writer.owner) {
                        owners.push(writer.owner);
                    }
                }
            }
        }
        let columns = scope
            .columns
            .iter()
            .map(|col| {
                let ty = scope
                    .schema
                    .and_then(|s| s.data_type(&col.column).ok())
                    .cloned();
                (col.name.clone(), ty)
            })
            .collect();
        self.read(Read {
            selection: selection.name.clone(),
            range,
            columns: Some(columns),
            restyle: false,
            excluded,
            partition_ids,
            statement: self.statement,
            instance: self.instance,
        });
        Some(selected(selection, empty, &without, &owners, partition))
    }

    /// A call of `selected(selection, empty => ..., exclude => ...)`: the read of the selection,
    /// with what an empty selection selects and the ids of the marks whose clauses it skips.
    pub(super) fn selected_call(
        &mut self,
        call: &ast::CallExpr,
        scope: Scope,
        range: TextRange,
    ) -> Option<Expr> {
        let list = call.arg_list();
        let clauses = list.as_ref().is_some_and(|list| {
            list.distinct_kw().is_some()
                || list.star_arg().is_some()
                || list.null_treatment().is_some()
                || list.call_where().is_some()
                || list.order_by().is_some()
                || list.having_clause().is_some()
                || list.call_group_by().is_some()
                || list.call_limit().is_some()
        });
        if clauses || call.over_clause().is_some() {
            self.error(
                range,
                "selected takes its selection and named arguments, and no other clause",
            );
            return None;
        }
        let args = self.arguments(list.iter().flat_map(|list| list.arguments()), "selected")?;
        let reference = match args.positional.as_slice() {
            [(value, _)] => single_name(value),
            _ => None,
        };
        let Some((name, at)) = reference else {
            let at = args.positional.first().map_or(range, |(_, at)| *at);
            self.error(
                at,
                "`selected` takes one selection first, as `selected(brush)`",
            );
            return None;
        };
        let Some(selection) = self.use_selection(&name, at) else {
            self.error(at, format!("`{name}` is not a selection of the script"));
            return None;
        };
        let mut empty = None;
        let mut excluded = Vec::new();
        let mut partition_ids = Vec::new();
        for (param, value, at) in &args.named {
            match param.as_str() {
                "empty" => {
                    let text = match value {
                        ast::Expr::Literal(literal) => literal.string_value(),
                        _ => None,
                    };
                    match text.map(|text| text.to_ascii_lowercase()) {
                        Some(text) if text == "all" || text == "none" => empty = Some(text),
                        _ => {
                            self.error(*at, "`empty` is 'all' or 'none'");
                            return None;
                        }
                    }
                }
                "exclude" | "exclude_partition" => {
                    match ids(value) {
                        Some(ids) if param == "exclude_partition" => partition_ids = ids,
                        Some(ids) => excluded = ids,
                        None => {
                            self.error(
                            *at,
                            format!("`{param}` takes the id of a mark, as 'scatter', or an array of \
                             them, as ['scatter', 'bars']"),
                        );
                            return None;
                        }
                    }
                }
                other => {
                    self.error(
                        *at,
                        format!(
                            "`selected` takes the options `empty`, `exclude` and `exclude_partition`, not `{other}`"
                        ),
                    );
                    return None;
                }
            }
        }
        self.read_selection(
            &selection,
            range,
            scope,
            empty.as_deref(),
            excluded,
            partition_ids,
        )
    }
}

impl Pass<'_> {
    /// Checks the marker `&` of `value`, the target that a call of `fname` writes: an error with
    /// a fix that adds it when the target is a name without one, and otherwise a marker that
    /// `check_markers` keeps. A target that is no name has the error of its target.
    pub(super) fn target_marker(
        &mut self,
        marker: Option<&avenger_sql_syntax::SyntaxToken>,
        value: &ast::Expr,
        fname: &str,
    ) {
        if let Some(marker) = marker {
            self.target_markers.push(marker.text_range());
            return;
        }
        if single_name(value).is_none() {
            return;
        }
        let range = value.syntax().text_range();
        let target = value.syntax().text().to_string();
        self.report(
            range,
            format!(
                "`{target}` is the target that {fname} writes, and a call marks what it writes \
                 with `&`"
            ),
        )
        .help(format!("write `&{target}`"))
        .fix(
            "Add &",
            vec![avenger_sql_syntax::TextEdit::new(
                TextRange::empty(range.start()),
                "&",
            )],
        );
    }

    /// The errors of the markers `&` of the arguments of the script that mark no target: each
    /// `&` that `target_marker` did not keep, in arguments whose own call reported no error on
    /// the argument or its callee, outside the body of a function or a component that the pass did
    /// not plan, where no call reaches it.
    pub(super) fn check_markers(&mut self, root: &avenger_sql_syntax::SyntaxNode) {
        use avenger_sql_syntax::SyntaxKind;
        let markers = std::mem::take(&mut self.target_markers);
        let planned = std::mem::take(&mut self.planned_bodies);
        let unplanned = |node: &avenger_sql_syntax::SyntaxNode| {
            (node.ancestors()).any(|ancestor| {
                let name = match ast::Stmt::cast(ancestor) {
                    Some(ast::Stmt::CreateFunctionStmt(create)) => {
                        ast::CreateStmt::name_path(&create)
                    }
                    Some(ast::Stmt::CreateComponentStmt(create)) => create.path(),
                    _ => return false,
                };
                name.is_some_and(|name| !planned.contains(&name.syntax().text_range()))
            })
        };
        let stray: Vec<(TextRange, TextRange, Option<TextRange>, Option<TextRange>)> = (root
            .descendants())
        .filter(|node| !unplanned(node) && self.active.contains(node))
        .filter(|node| matches!(node.kind(), SyntaxKind::ARG | SyntaxKind::NAMED_ARG))
        .filter_map(|node| {
            let amp = marker(&node)?;
            let call = node
                .ancestors()
                .find(|node| node.kind() == SyntaxKind::CALL_EXPR);
            let callee = call
                .as_ref()
                .and_then(|call| call.first_child())
                .map(|callee| callee.text_range());
            let call_range = call.map(|call| call.text_range());
            Some((amp, node.text_range(), callee, call_range))
        })
        .filter(|(amp, ..)| !markers.contains(amp))
        .collect();
        // The errors of the pass, and not those of the markers below.
        let errors = self.diagnostics.len();
        for (amp, arg, callee, call) in stray {
            let reported = (self.diagnostics[..errors].iter()).any(|found| {
                found.range.intersect(arg).is_some()
                    || callee.is_some_and(|callee| found.range.intersect(callee).is_some())
                    || call.is_some_and(|call| found.range == call)
            });
            if reported {
                continue;
            }
            self.report(
                amp,
                "`&` marks the variable or the selection that a call writes, as the target of a \
                 widget, the selection of `select`, or a target of a component, and this argument \
                 is no target",
            )
            .help("remove the `&`")
            .fix("Remove &", vec![avenger_sql_syntax::TextEdit::new(amp, "")]);
        }
    }

    /// The name of the selection that `value` writes (the target of a `select` or `navigate`
    /// tool): a selection that the script declares, by its name.
    pub(super) fn written_selection(
        &mut self,
        value: &ast::Expr,
        is_navigate: bool,
    ) -> Option<String> {
        let reference = single_name(value);
        let selection = reference.and_then(|(name, at)| self.use_selection(&name, at));
        if selection.is_none() {
            let message = if is_navigate {
                "a navigate tool writes a selection that the script declares, as \
                 `navigate(selection => &vp)` after `DECLARE vp SELECTION`"
            } else {
                "a select tool writes a selection that the script declares, as `select(&brush)` \
                 after `DECLARE brush SELECTION`"
            };
            self.error(value.syntax().text_range(), message);
        }
        selection.map(|selection| selection.name)
    }

    /// The id of the mark call `fname` at `range`, whose arguments are `list`, when it has a
    /// selection-writing tool (`select(...)` or `navigate(selection => ...)`) and no `id`: the
    /// mark's name and the call's number among the calls of the script that take a generated id,
    /// the marks with selection tools and the widgets, so it stays while the script keeps those
    /// calls in their order.
    pub(super) fn generated_id(
        &mut self,
        list: Option<&ast::ArgList>,
        forwarded_selects: &[super::component::ForwardedSelect],
        fname: &str,
        range: TextRange,
    ) -> Option<String> {
        if named(list, "id").is_some()
            || (self.selection_tool_calls(list).is_empty() && forwarded_selects.is_empty())
        {
            return None;
        }
        Some(self.next_id(fname, range))
    }

    /// The id that the pass generates for the call `fname` at `range`: the function's name and
    /// the call's number among the calls that take a generated id, once for its `(module, range)`,
    /// as a lifted call plans its arguments again without colliding across files.
    pub(super) fn next_id(&mut self, fname: &str, range: TextRange) -> String {
        let module = self.module_context.last().cloned();
        if let Some((_, _, id)) = self
            .generated_ids
            .iter()
            .find(|(file, at, _)| *file == module && *at == range)
        {
            return id.clone();
        }
        // Component IDs are allocated before the pass visits widgets and marks.
        // A component and a native widget can share a name across modules.
        let mut number = self.generated_ids.len() + 1;
        let mut id = format!("{fname}_{number}");
        while self.instances.iter().any(|instance| {
            instance.parent == self.instance && instance.local.eq_ignore_ascii_case(&id)
        }) || self.generated_ids.iter().any(|(_, _, used)| used == &id)
        {
            number += 1;
            id = format!("{fname}_{number}");
        }
        self.generated_ids.push((module, range, id.clone()));
        id
    }
}

/// The name of the one name that `value` reads, and its range.
pub(super) fn single_name(value: &ast::Expr) -> Option<(String, TextRange)> {
    let ast::Expr::PathExpr(path) = value else {
        return None;
    };
    match path.path()?.name_refs().collect::<Vec<_>>().as_slice() {
        [name] => Some((name.text()?, name.syntax().text_range())),
        _ => None,
    }
}

/// The value of the named argument `name` of the call whose arguments are `list`.
pub(super) fn named(list: Option<&ast::ArgList>, name: &str) -> Option<ast::Expr> {
    (list.into_iter().flat_map(|list| list.arguments())).find_map(|argument| match argument {
        ast::Argument::NamedArg(arg)
            if (arg.name_ref().and_then(|name| name.text()))
                .is_some_and(|text| text.eq_ignore_ascii_case(name)) =>
        {
            arg.expr()
        }
        _ => None,
    })
}

impl Pass<'_> {
    /// The calls of `avenger.tools.select(...)` and `avenger.tools.navigate(selection => ...)`
    /// (by any imported form) in the `tools` of the mark call whose arguments are `list`, each
    /// paired with `is_navigate`. Plain `navigate()` without `selection` is excluded.
    pub(super) fn selection_tool_calls(
        &self,
        list: Option<&ast::ArgList>,
    ) -> Vec<(ast::CallExpr, bool)> {
        let tools = named(list, "tools");
        (tools
            .into_iter()
            .flat_map(|tools| tools.syntax().descendants()))
        .filter_map(ast::CallExpr::cast)
        .filter_map(|call| {
            let names = call
                .path()
                .and_then(|path| path.names())
                .unwrap_or_default();
            let builtin = self.imported_builtin(&names)?;
            if !builtin.is_tool() {
                return None;
            }
            if builtin.name == "select" {
                Some((call, false))
            } else if builtin.name == "navigate"
                && named(call.arg_list().as_ref(), "selection").is_some()
            {
                Some((call, true))
            } else {
                None
            }
        })
        .collect()
    }

    /// The channel argument `expr` of a mark, at `at`, with a searched `CASE` or an `IF` over
    /// selections as a restyle that the renderer tests, or `None` after the error of another read
    /// of a selection in the channel, which a conditional encoding can't hold. Selection reads
    /// inside an aggregate's `WHERE` modifier evaluate in SQL and bypass restyle lowering.
    pub(super) fn restyle(&mut self, expr: Expr, at: TextRange) -> Option<Expr> {
        if !reads_selection_outside_agg_filter(&expr) {
            return Some(expr);
        }
        let mut error = None;
        let restyled = crate::functions::kind::map_value(&expr, &mut |value| {
            restyled(value).unwrap_or_else(|message| {
                error = Some(message);
                value.clone()
            })
        });
        self.restyle_reads(at, error.is_none());
        match error {
            Some(message) => {
                self.error(at, message);
                None
            }
            None => Some(restyled),
        }
    }
}

/// Whether `expr` reads a selection.
pub(super) fn reads_selection(expr: &Expr) -> bool {
    expr.exists(|expr| Ok(is_read(expr))).unwrap_or(false)
}

/// Whether `expr` reads a selection anywhere outside an `AggregateFunction`'s `FILTER` clause.
fn reads_selection_outside_agg_filter(expr: &Expr) -> bool {
    let mut found = false;
    let _ = expr.apply(|node| match node {
        Expr::AggregateFunction(af) => {
            if af
                .params
                .args
                .iter()
                .any(reads_selection_outside_agg_filter)
                || af
                    .params
                    .order_by
                    .iter()
                    .any(|sort| reads_selection_outside_agg_filter(&sort.expr))
            {
                found = true;
                return Ok(TreeNodeRecursion::Stop);
            }
            Ok(TreeNodeRecursion::Jump)
        }
        other if is_read(other) => {
            found = true;
            Ok(TreeNodeRecursion::Stop)
        }
        _ => Ok(TreeNodeRecursion::Continue),
    });
    found
}

/// The restyle of the channel value `value`, a searched `CASE` over selections, as `IF` plans
/// too: a call of `restyle` with the value of its `ELSE`, and the predicate and the value of each
/// `WHEN`, in their order.
fn restyled(value: &Expr) -> Result<Expr, String> {
    use prost::Message;
    let Expr::Case(case) = value else {
        return Err(
            "a channel reads a selection through a CASE WHEN or an IF of selections, which the \
             renderer tests, as `color => CASE WHEN brush THEN species ELSE value('lightgray') \
             END`: to compute with a selection, filter by it with `WHERE brush`"
                .into(),
        );
    };
    if case.expr.is_some() {
        return Err(
            "a restyle by selections is a searched CASE, CASE WHEN brush THEN ..., which tests \
             each selection in its WHEN"
                .into(),
        );
    }
    // The pass gives a CASE without an ELSE a NULL one, cast to the type of its values.
    let default = (case.else_expr.as_ref()).filter(|default| {
        let uncast = match default.as_ref() {
            Expr::Cast(cast) => cast.expr.as_ref(),
            default => default,
        };
        !matches!(uncast, Expr::Literal(value, _) if value.is_null())
    });
    let Some(default) = default else {
        return Err(
            "a CASE of a channel over selections takes an ELSE: the value of the rows that no \
             selection selects"
                .into(),
        );
    };
    let values = (case.when_then_expr.iter()).map(|(_, then)| then.as_ref());
    if values.chain([default.as_ref()]).any(reads_selection) {
        return Err(
            "the values of a restyle are values of the channel, which read no selection".into(),
        );
    }
    let mut conditions = Vec::with_capacity(case.when_then_expr.len());
    for (when, then) in &case.when_then_expr {
        conditions.push((predicate(when)?.encode_to_vec(), (**then).clone()));
    }
    Ok(crate::functions::kind::restyle(
        (**default).clone(),
        conditions,
    ))
}

/// The predicate of the condition `when` of a restyle: selections, `selected(...)` calls, and
/// their combinations with `AND`, `OR`, and `NOT`.
fn predicate(when: &Expr) -> Result<avenger_chart::proto::Predicate, String> {
    use avenger_chart::proto::{predicate::Predicate, EmptySelection, PredicateList, Selected};
    use datafusion::logical_expr::{BinaryExpr, Operator};
    let list = |exprs: [&Expr; 2]| -> Result<PredicateList, String> {
        Ok(PredicateList {
            predicates: exprs.into_iter().map(predicate).collect::<Result<_, _>>()?,
        })
    };
    let predicate = match when {
        Expr::ScalarFunction(call) if is_read(when) => {
            let Some(Expr::Placeholder(Placeholder { id, .. })) = call.args.first() else {
                return Err("a selection's test reads its state".into());
            };
            let selection = (id.trim_start_matches('$').strip_prefix(PLACEHOLDER))
                .expect("the state of a selection")
                .to_string();
            let literal = |index: usize| match call.args.get(index) {
                Some(Expr::Literal(value, _)) if !value.is_null() => Some(value.clone()),
                _ => None,
            };
            if literal(5).is_some() || literal(1).is_some() {
                return Err(
                    "a restyle tests every clause of its selections, so its `selected` takes no \
                     `exclude` or `exclude_partition`. Use a query filter instead"
                        .into(),
                );
            }
            let none = literal(4).is_some_and(|empty| empty == ScalarValue::from("none"));
            Predicate::Selected(Selected {
                selection,
                empty: match none {
                    true => EmptySelection::None,
                    false => EmptySelection::All,
                } as i32,
                exclude_own: false,
            })
        }
        Expr::BinaryExpr(BinaryExpr {
            left,
            op: Operator::And,
            right,
        }) => Predicate::All(list([left, right])?),
        Expr::BinaryExpr(BinaryExpr {
            left,
            op: Operator::Or,
            right,
        }) => Predicate::Any(list([left, right])?),
        Expr::Not(inner) => Predicate::Negate(Box::new(predicate(inner)?)),
        _ => {
            return Err(
                "a restyle's condition combines selections with AND, OR, and NOT, and tests \
                 nothing else of a row: compute the other test in a column and filter by it, as \
                 `|> WHERE year > 2000`"
                    .into(),
            );
        }
    };
    Ok(avenger_chart::proto::Predicate {
        predicate: Some(predicate),
    })
}

/// Whether `scope` has rows, which a read of a selection tests.
fn has_rows(scope: &Scope) -> bool {
    !(scope.columns.is_empty() && scope.vars.is_empty())
}

/// The error of a read of the selection `name` where a value goes, in the clause `clause`.
pub(super) fn not_a_value(name: &str, clause: &str) -> String {
    format!(
        "`{name}` is a selection, which tests rows, not a value: {clause} can't read it, so test \
         rows with it, as `WHERE {name}`"
    )
}

/// The string literals of `expr`, one or an array of them, each with its range.
fn ids(expr: &ast::Expr) -> Option<Vec<(String, TextRange)>> {
    let literal = |expr: &ast::Expr| match expr {
        ast::Expr::Literal(literal) => Some((literal.string_value()?, expr.syntax().text_range())),
        _ => None,
    };
    match expr {
        ast::Expr::ArrayExpr(array) => array.exprs().map(|element| literal(&element)).collect(),
        expr => Some(vec![literal(expr)?]),
    }
}

/// The call of `selected` on the state of `selection`, with what an empty selection selects,
/// and the ids of the marks and assignments whose clauses it skips.
fn selected(
    selection: &Selection,
    empty: Option<&str>,
    without: &[String],
    owners: &[String],
    partition: Option<Expr>,
) -> Expr {
    let null = || Expr::Literal(ScalarValue::Null, None);
    let state = Expr::Placeholder(Placeholder::new_with_field(
        format!("${}", placeholder(&selection.name)),
        None,
    ));
    let mut args = vec![state];
    let list = |strings: &[String]| {
        let values: Vec<ScalarValue> = strings.iter().cloned().map(ScalarValue::from).collect();
        Expr::Literal(
            ScalarValue::List(ScalarValue::new_list_nullable(&values, &DataType::Utf8)),
            None,
        )
    };
    if empty.is_some() || !without.is_empty() || partition.is_some() {
        if let Some(partition) = partition {
            args.extend([datafusion::logical_expr::lit(true), list(owners), partition]);
        } else {
            args.extend([null(), null(), null()]);
        }
        args.push(match empty {
            Some(empty) => Expr::Literal(ScalarValue::from(empty), None),
            None => null(),
        });
    }
    if !without.is_empty() {
        args.push(list(without));
    }
    Expr::ScalarFunction(ScalarFunction::new_udf(
        avenger_selection_datafusion::selected(),
        args,
    ))
}

/// The range of the marker `&` of `arg`, an argument of a call.
pub(super) fn marker(arg: &avenger_sql_syntax::SyntaxNode) -> Option<TextRange> {
    use avenger_sql_syntax::SyntaxKind;
    if !matches!(arg.kind(), SyntaxKind::ARG | SyntaxKind::NAMED_ARG) {
        return None;
    }
    (arg.children_with_tokens())
        .filter_map(|child| child.into_token())
        .find(|token| token.kind() == SyntaxKind::AMP)
        .map(|token| token.text_range())
}

/// The same analysis rounds that resolve event fields let a WHERE see a
/// writer below it. Keep keys even before that writer has any clauses.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PanelWriter {
    pub selection: String,
    pub owner: String,
    pub keys: Option<Vec<(String, DataType)>>,
}

impl Pass<'_> {
    pub(super) fn record_panel(&mut self, selection: &str, owner: &str, scope: Scope) {
        let keys = scope.groups.and_then(|groups| {
            groups
                .iter()
                .map(|expr| {
                    let Expr::Column(c) = expr else { return None };
                    Some((c.name.clone(), scope.schema?.data_type(c).ok()?.clone()))
                })
                .collect::<Option<Vec<_>>>()
        });
        let keys = if let Some(parent) = self.instance.and_then(|i| {
            let root = self.root_instance(i);
            self.panels.iter().find(|p| p.roots.contains(&root))
        }) {
            keys.and_then(|local| {
                let mut all = parent.keys.clone();
                for key in local {
                    if all.iter().any(|(name, _)| *name == key.0) {
                        return None;
                    }
                    all.push(key);
                }
                Some(all)
            })
        } else {
            keys
        };
        self.recorded.panels.push(PanelWriter {
            selection: selection.into(),
            owner: owner.into(),
            keys,
        });
    }
}
