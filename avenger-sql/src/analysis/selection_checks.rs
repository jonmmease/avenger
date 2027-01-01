//! Check selection fields, writer exclusions and part IDs across statements
//! and Quarto cells. Warn if a control filters its own input rows.

use super::{
    lifting::{self, Written},
    selection::{named, single_name},
    Diagnostic, Pass,
};
use avenger_sql_syntax::{
    ast::{self, AstNode},
    SyntaxNode, TextRange,
};
use datafusion::{
    arrow::datatypes::DataType,
    common::DFSchema,
    logical_expr::{Expr, ExprSchemable},
};

/// The positional channels, whose columns a box or a lasso tests when its tool names none.
const POSITIONS: [&str; 6] = ["x", "y", "theta", "radius", "longitude", "latitude"];

/// A selection writer declared by a mark or a SET statement.
#[derive(Clone, Debug)]
pub(super) struct Write {
    pub selection: String,
    /// The columns that the writer's clauses test, or `None` when it does not name them, as a
    /// point tool without keys.
    pub fields: Option<Vec<String>>,
    /// The explicit or generated ID of the writer.
    pub id: Option<String>,
    pub statement: usize,
    /// The source range of the writer.
    pub mark: TextRange,
    /// The instance whose body or view holds the writer, so two instances of a component
    /// with an anonymous mark never deduplicate against each other.
    pub instance: Option<usize>,
    pub writer: Writer,
}

/// The id of a call of a mark, a composition, or a widget, which names a part of its chart.
#[derive(Clone, Debug)]
pub(super) struct OwnerId {
    pub id: String,
    pub owner: Owner,
    /// The range of the call.
    pub call: TextRange,
    /// The range of the `id` that the call writes, or of the call for an id that the pass
    /// generated.
    pub at: TextRange,
    /// The instance whose body or view holds the call, when inside a component or tool.
    pub instance: Option<usize>,
}

/// What an id names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Owner {
    Mark,
    Layer,
    /// A concat or a facet.
    Composition,
    Set,
    Component,
    Tool,
}

impl Owner {
    fn name(self) -> &'static str {
        match self {
            Owner::Component => "component",
            Owner::Tool => "tool",
            Owner::Mark => "mark",
            Owner::Layer => "layer",
            Owner::Composition => "composition",
            Owner::Set => "selection SET",
        }
    }
}

/// What writes a selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Writer {
    Set,
    /// A select tool of a mark.
    Tool,
}

/// A read of a selection.
#[derive(Clone, Debug)]
pub(super) struct Read {
    pub selection: String,
    pub range: TextRange,
    /// The columns of the rows that the read tests: the rows in scope of a query's read, and the
    /// items of its mark for a restyle, or `None` until the mark's channels are known.
    pub columns: Option<Vec<(String, Option<DataType>)>>,
    /// Whether the read restyles a mark.
    pub restyle: bool,
    /// The ids of `exclude`, each with its range.
    pub excluded: Vec<(String, TextRange)>,
    /// The writer ids whose clauses are skipped only for the matching partition.
    pub partition_ids: Vec<(String, TextRange)>,
    pub statement: usize,
    /// The instance whose body or view reads the selection, as the instances of a component plan
    /// one body.
    pub instance: Option<usize>,
}

impl Pass<'_> {
    fn check_bounds(
        &mut self,
        c: &super::ClauseCondition,
        column: &DataType,
        selection: &str,
        instance: Option<usize>,
        range: TextRange,
    ) {
        for operand in &c.operands {
            let ty = super::selection_set::input_type(c.test, operand);
            if compatible(ty, column) || exact_literal(operand, column) {
                continue;
            }
            if matches!(
                plain_type(ty),
                DataType::Interval(_) | DataType::Duration(_)
            ) && matches!(
                plain_type(column),
                DataType::Interval(_) | DataType::Duration(_)
            ) {
                let (at, message) = self.check_span(instance, range, format!(
                    "Selection `{selection}` requires one INTERVAL family for `{}`. Calendar months, fixed durations and mixed or unknown units cannot be compared.", c.field));
                self.error(at, message);
                break;
            }
            let expected = crate::types::googlesql_name(column);
            let found = crate::types::googlesql_name(ty);
            let (at, message) = self.check_span(
                instance, range,
                format!("Selection `{selection}` tests `{}` with {found}, which cannot be converted losslessly to {expected}", c.field),
            );
            self.report(at, message).help(format!(
                "Use a bound of type {expected} in SET or convert the reader's column explicitly"
            ));
            break;
        }
    }

    /// Records `read`, once for its range, as a lifted call plans its arguments again.
    pub(super) fn read(&mut self, read: Read) {
        if self.defining {
            return;
        }
        let known = (self.selection_reads.iter()).any(|other| {
            other.range == read.range
                && other.selection == read.selection
                && other.instance == read.instance
        });
        if !known {
            self.selection_reads.push(read);
        }
    }

    /// The reads of selections inside `range`, the value of a channel that a restyle tests: they
    /// test the items of their mark, or none after the restyle's error.
    pub(super) fn restyle_reads(&mut self, range: TextRange, restyled: bool) {
        match restyled {
            true => {
                for read in &mut self.selection_reads {
                    if range.contains_range(read.range) && read.instance == self.instance {
                        read.restyle = true;
                        read.columns = None;
                    }
                }
            }
            false => {
                let instance = self.instance;
                (self.selection_reads)
                    .retain(|read| !range.contains_range(read.range) || read.instance != instance)
            }
        }
    }

    /// Checks the `keys` of the mark call whose arguments are `list` and whose channels are
    /// `written`, over rows of `schema`: each key is a column of the rows that the mark draws. A
    /// mark whose channels compute statistics draws one row for each of its groups, so its keys
    /// are columns of its channels.
    pub(super) fn mark_keys(
        &mut self,
        list: Option<&ast::ArgList>,
        written: &[Written],
        schema: Option<&DFSchema>,
    ) {
        let Some(keys) = named(list, "keys") else {
            return;
        };
        let range = keys.syntax().text_range();
        // A call that lifts plans its arguments again, over the rows of its groups.
        if self.diagnostics.iter().any(|known| known.range == range) {
            return;
        }
        let lifted = lifting::lifts(written).then(|| lifting::lifted_names(written));
        for key in strings(&keys).unwrap_or_default() {
            // The type of the key's column: of the value of its channel, or of its column of
            // the rows.
            let data_type = schema.and_then(|rows| match &lifted {
                Some(columns) => {
                    let (value, _) = columns.iter().find(|(_, column)| *column == key)?;
                    value.get_type(rows).ok()
                }
                None => {
                    let field = rows.field_with_unqualified_name(&key).ok()?;
                    Some(field.data_type().clone())
                }
            });
            if let Some(ty) = data_type.as_ref().and_then(crate::library::Ty::of_arrow) {
                self.interval_key(&ty, range, "Mark keys");
            }
            let held = match &data_type {
                Some(data_type) if avenger_chart::lump::is_lump(data_type) => Some("lumps"),
                Some(data_type) if avenger_chart::span::is_span(data_type) => Some("bins"),
                _ => None,
            };
            if let Some(held) = held {
                self.error(
                    range,
                    format!(
                        "`{key}` is a column of {held}, which a key does not name: select \
                         through the channel that draws it, as `point(channels => ['x'])` does"
                    ),
                );
                continue;
            }
            let message = match &lifted {
                Some(columns) if !columns.iter().any(|(_, column)| *column == key) => format!(
                    "`{key}` is not a column of the rows of this mark, which computes statistics \
                     and draws one row for each of its groups: a key of such a mark is the \
                     column of one of its channels"
                ),
                None if schema
                    .is_some_and(|rows| rows.field_with_unqualified_name(&key).is_err()) =>
                {
                    format!("`{key}` is not a column of the rows of this mark")
                }
                _ => continue,
            };
            self.error(range, message);
        }
    }

    /// Records the select tools of the mark call at `range`, whose arguments are `list` and
    /// whose channels are `written`, and gives its restyles the columns of its items.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn mark_selections(
        &mut self,
        list: Option<&ast::ArgList>,
        forwarded_selects: &[super::component::ForwardedSelect],
        forwarded_restyles: &[(TextRange, Option<usize>)],
        written: &[Written],
        generated: Option<&str>,
        range: TextRange,
        scope: super::expr::Scope,
    ) {
        let schema = scope.schema;
        // A call that lifts draws each channel from a column that the lift names, as it draws
        // `bin(body_mass_g)` from a column `body_mass_g`, and a tool's clause tests that column.
        let lifted = lifting::lifts(written).then(|| lifting::lifted_names(written));
        let column = |channel: &Written| {
            let lifted = lifted.as_ref().and_then(|names| {
                let named = names.iter().find(|(value, _)| value == &channel.value);
                named.map(|(_, name)| name.clone())
            });
            lifted.unwrap_or_else(|| crate::functions::declaration::column_name(&channel.value))
        };
        // The column that a clause through each channel tests, which a restyle of the mark's
        // items tests too. The items of a channel of spans, such as bins, test whether a range
        // of that column covers them.
        let columns: Vec<(String, String)> = (written.iter())
            .map(|channel| {
                let column = (selection_field(list, &channel.channel))
                    .or_else(|| channel.selection_field.clone())
                    .unwrap_or_else(|| column(channel));
                (channel.channel.clone(), column)
            })
            .collect();
        let resolved_columns: Vec<(String, Option<DataType>)> = columns
            .iter()
            .zip(written)
            .map(|((_, column), channel)| {
                let ty = schema.and_then(|s| channel.value.get_type(s).ok());
                (column.clone(), ty)
            })
            .collect();
        let caller_columns: Option<Vec<(String, Option<DataType>)>> =
            if !forwarded_restyles.is_empty() {
                let fields = self
                    .instance
                    .and_then(|inst| self.bindings[inst].as_ref())
                    .map(|b| b.fields.as_slice())
                    .unwrap_or(&[]);
                Some(
                    resolved_columns
                        .iter()
                        .map(|(col, ty)| {
                            let mapped = fields
                                .iter()
                                .find(|f| f.param.eq_ignore_ascii_case(col))
                                .and_then(|f| f.source.as_ref().map(|(src, _)| src.clone()))
                                .unwrap_or_else(|| col.clone());
                            (mapped, ty.clone())
                        })
                        .collect(),
                )
            } else {
                None
            };
        for read in &mut self.selection_reads {
            if !read.restyle || read.columns.is_some() {
                continue;
            }
            if range.contains_range(read.range) && read.instance == self.instance {
                read.columns = Some(resolved_columns.clone());
            } else if forwarded_restyles
                .iter()
                .any(|&(caller_range, caller_inst)| {
                    caller_range.contains_range(read.range) && read.instance == caller_inst
                })
            {
                read.columns = caller_columns.clone();
            }
        }
        self.record_tool_selections(
            list,
            forwarded_selects,
            generated,
            range,
            scope,
            |pass, select, is_navigate| {
                let column = |channel: &str| {
                    (columns.iter())
                        .find(|(name, _)| name == channel)
                        .map(|(_, column)| column.clone())
                };
                let positions = || {
                    Some(
                        POSITIONS
                            .iter()
                            .filter_map(|channel| column(channel))
                            .collect(),
                    )
                };
                if is_navigate {
                    return match named(select.arg_list().as_ref(), "channels")
                        .and_then(|channels| strings(&channels))
                    {
                        Some(channels) if !channels.is_empty() => {
                            channels.iter().map(|channel| column(channel)).collect()
                        }
                        _ => positions(),
                    };
                }
                let kind = named(select.arg_list().as_ref(), "type");
                let kind = kind.as_ref().and_then(|kind| match kind {
                    ast::Expr::CallExpr(call) => Some((call_name(call)?, call.arg_list())),
                    _ => None,
                });
                match kind {
                    None => positions(),
                    Some((name, list)) if name == "interval" => {
                        match named(list.as_ref(), "channels")
                            .and_then(|channels| strings(&channels))
                        {
                            Some(channels) => {
                                channels.iter().map(|channel| column(channel)).collect()
                            }
                            None => positions(),
                        }
                    }
                    // A click and a lasso select through their channels. Without them, a click and
                    // a keyed lasso select by the keys of their mark, and another lasso by both
                    // positions.
                    Some((name, options)) if name == "point" || name == "lasso" => {
                        let channels =
                            named(options.as_ref(), "channels").and_then(|items| strings(&items));
                        let keyed = name == "point"
                            || named(options.as_ref(), "keyed").is_some_and(|keyed| {
                                keyed
                                    .syntax()
                                    .text()
                                    .to_string()
                                    .eq_ignore_ascii_case("true")
                            });
                        match channels {
                            Some(channels) => {
                                channels.iter().map(|channel| column(channel)).collect()
                            }
                            None if keyed => {
                                let keys = named(list, "keys").and_then(|keys| strings(&keys));
                                if keys.is_none() {
                                    pass.error(
                                        select.syntax().text_range(),
                                        format!(
                                            "{name}() selects instances by the `keys` of its mark, \
                                             which names none: name the `channels` that it selects \
                                             through, or give the mark its `keys`, as \
                                             `keys => ['id']`"
                                        ),
                                    );
                                }
                                keys
                            }
                            None => positions(),
                        }
                    }
                    Some(_) => None,
                }
            },
        );
    }

    /// Records the plot-level `select(...)` tools attached to a `layer(...)` call.
    pub(super) fn layer_selections(
        &mut self,
        list: Option<&ast::ArgList>,
        forwarded_selects: &[super::component::ForwardedSelect],
        generated: Option<&str>,
        range: TextRange,
        scope: super::expr::Scope,
    ) {
        self.record_tool_selections(
            list,
            forwarded_selects,
            generated,
            range,
            scope,
            |_, _, _| None,
        );
    }

    /// Records `select(...)` and `navigate(selection => ...)` tool writes (direct and forwarded)
    /// for a mark or `layer(...)` call. Deduplicates by `(mark, instance)` so two instances of a
    /// component with an anonymous mark each record their own write.
    fn record_tool_selections(
        &mut self,
        list: Option<&ast::ArgList>,
        forwarded_selects: &[super::component::ForwardedSelect],
        generated: Option<&str>,
        range: TextRange,
        scope: super::expr::Scope,
        mut fields_for: impl FnMut(&mut Self, &ast::CallExpr, bool) -> Option<Vec<String>>,
    ) {
        let known = (self.selection_writes.iter())
            .any(|write| write.mark == range && write.instance == self.instance);
        if self.defining || known {
            return;
        }
        let id = (named(list, "id")
            .and_then(|expr| string(&expr))
            .or_else(|| generated.map(str::to_string)))
        .map(|id| self.instance_qualified(&id));
        let selects = self
            .selection_tool_calls(list)
            .into_iter()
            .map(|(call, is_navigate)| (call, None, is_navigate))
            .chain(
                forwarded_selects
                    .iter()
                    .map(|fs| (fs.call.clone(), fs.selection.clone(), fs.is_navigate)),
            );
        for (select, pre_resolved, is_navigate) in selects {
            let arg_expr = if is_navigate {
                named(select.arg_list().as_ref(), "selection")
            } else {
                select
                    .arg_list()
                    .and_then(|list| list.arguments().next())
                    .and_then(|arg| match arg {
                        ast::Argument::Arg(arg) => arg.expr(),
                        _ => None,
                    })
                    .or_else(|| named(select.arg_list().as_ref(), "selection"))
            };
            let Some((selection, _)) = arg_expr.and_then(|expr| single_name(&expr)) else {
                continue;
            };
            let fields = fields_for(self, &select, is_navigate);
            // Inside a component body, only selections bound through the instance's targets are in
            // scope; do not fall back to outer script selections. Forwarded `select(...)` calls
            // already resolved their selection in the caller's scope.
            let bound = match pre_resolved {
                Some(sel) => sel,
                None => match self.instance {
                    Some(instance) => {
                        let Some(bound) = self.instance_variable(instance, &selection) else {
                            continue;
                        };
                        bound
                    }
                    None => selection.to_string(),
                },
            };
            let selection = (self.selections.iter())
                .find(|declared| declared.name.eq_ignore_ascii_case(&bound))
                .map_or(bound, |declared| declared.name.clone());
            if let Some(owner) = &id {
                self.record_panel(&selection, owner, scope);
            }
            self.selection_writes.push(Write {
                selection,
                fields,
                id: id.clone(),
                statement: self.statement,
                mark: range,
                instance: self.instance,
                writer: Writer::Tool,
            });
        }
    }

    /// Records the id of the call at `range`, whose arguments are `list`, as the id of `owner`:
    /// the `id` that the call writes, or `generated`, once for its `(range, instance)`, as a
    /// lifted call plans its arguments again. Inside an instance, the id is qualified by the
    /// instance's id so distinct instances and script calls never collide falsely.
    pub(super) fn owner_id(
        &mut self,
        list: Option<&ast::ArgList>,
        generated: Option<&str>,
        owner: Owner,
        range: TextRange,
    ) {
        if self
            .owner_ids
            .iter()
            .any(|known| known.call == range && known.instance == self.instance)
        {
            return;
        }
        let written =
            named(list, "id").and_then(|expr| Some((string(&expr)?, expr.syntax().text_range())));
        let id = written.or_else(|| Some((generated?.to_string(), range)));
        if let Some((id, at)) = id {
            let id = self.instance_qualified(&id);
            self.owner_ids.push(OwnerId {
                id,
                owner,
                call: range,
                at,
                instance: self.instance,
            });
        }
    }

    /// Maps a post-pass diagnostic range and message for `instance` to the script file's call
    /// site so ranges inside a component (especially one from a module file) never point into
    /// another file's byte offsets.
    pub(super) fn check_span(
        &self,
        instance: Option<usize>,
        at: TextRange,
        message: String,
    ) -> (TextRange, String) {
        match instance {
            Some(instance) => {
                let (prefix, call) = self.instance_errors(instance);
                (call, format!("{prefix}{message}"))
            }
            None => (at, message),
        }
    }

    /// The script-space range of `at` in `instance`: the instance's call range for an instance,
    /// or `at` for a script statement.
    fn check_span_range(&self, instance: Option<usize>, at: TextRange) -> TextRange {
        match instance {
            Some(instance) => self.instances[self.root_instance(instance)].range(),
            None => at,
        }
    }

    /// Every chart part has a unique ID for styling and interaction.
    pub(super) fn check_ids(&mut self) {
        let mut ids = std::mem::take(&mut self.owner_ids);
        ids.sort_by_key(|id| {
            let script = self.check_span_range(id.instance, id.call);
            (script.start(), script.end(), id.call.start(), id.call.end())
        });
        for (index, later) in ids.iter().enumerate() {
            let earlier = ids[..index].iter().find(|earlier| {
                use Owner::*;
                match (earlier.owner, later.owner) {
                    (Component, Component | Tool) | (Tool, Component) | (Set, _) | (_, Set) => {
                        earlier.id.eq_ignore_ascii_case(&later.id)
                    }
                    (Component, _) | (_, Component) => earlier.id == later.id,
                    _ => false,
                }
            });
            if let Some(earlier) = earlier {
                if earlier.owner == Owner::Component && later.owner == Owner::Component {
                    let (at, message) = self.check_span(
                        later.instance,
                        later.at,
                        format!(
                            "The {} ID `{}` is already declared in this scope",
                            earlier.owner.name(),
                            earlier.id
                        ),
                    );
                    let first = self.check_span_range(earlier.instance, earlier.at);
                    self.report(at, message).help(format!("The first declaration starts at byte {}. Place one control beside the plots and read its output in each.", usize::from(first.start())));
                    continue;
                }
                let (other, this) = (earlier.owner.name(), later.owner.name());
                let (at, message) = self.check_span(
                    later.instance,
                    later.at,
                    format!(
                        "the id `{}` names a {other} and this {this}, and an id names one \
                         part of the charts of a script: give this {this} another `id`",
                        later.id
                    ),
                );
                self.error(at, message);
            }
        }
    }

    /// Check fields, exclusions and filters that depend on their own inputs.
    pub(super) fn check_selections(
        &mut self,
        root: &SyntaxNode,
        statements: &mut [super::Statement],
    ) {
        let reads = std::mem::take(&mut self.selection_reads);
        let mut writes = std::mem::take(&mut self.selection_writes);
        let mut clauses: Vec<_> = statements
            .iter_mut()
            .filter_map(|stmt| match &mut stmt.plan {
                super::StatementPlan::Clause(plan) => {
                    let writer = writes
                        .iter_mut()
                        .find(|w| w.statement == stmt.index && matches!(w.writer, Writer::Set))?;
                    if let Some(i) = writer.instance {
                        let fields = &self.bindings[i].as_ref()?.fields;
                        for c in &mut plan.conditions {
                            if let Some((name, ty)) = fields
                                .iter()
                                .find(|f| f.param.eq_ignore_ascii_case(&c.field))
                                .and_then(|f| f.source.clone())
                            {
                                c.field = name;
                                c.data_type = Some(plain_type(&ty).clone());
                            }
                        }
                        writer.fields =
                            Some(plan.conditions.iter().map(|c| c.field.clone()).collect());
                    }
                    Some((writer.instance, plan))
                }
                _ => None,
            })
            .collect();
        for (instance, plan) in &clauses {
            for c in &plan.conditions {
                if let Some(column) = &c.data_type {
                    self.check_bounds(c, column, &plan.selection, *instance, c.range);
                }
            }
        }
        for selection in &mut self.selections {
            let mut fields = Some(Vec::<String>::new());
            for write in (writes.iter())
                .filter(|write| write.selection.eq_ignore_ascii_case(&selection.name))
            {
                let (Some(known), Some(written)) = (&mut fields, &write.fields) else {
                    fields = None;
                    break;
                };
                for field in written {
                    if !known.iter().any(|known| known.eq_ignore_ascii_case(field)) {
                        known.push(field.clone());
                    }
                }
            }
            selection.fields = fields;
        }
        for read in &reads {
            let writers: Vec<&Write> = (writes.iter())
                .filter(|write| write.selection.eq_ignore_ascii_case(&read.selection))
                .collect();
            for (id, at) in &read.partition_ids {
                if !writers
                    .iter()
                    .any(|w| w.id.as_ref().is_some_and(|owner| self.excludes(id, owner)))
                {
                    let (at, msg) = self.check_span(
                        read.instance,
                        *at,
                        format!(
                            "`exclude_partition` needs the id of a writer of `{}`, found `{id}`",
                            read.selection
                        ),
                    );
                    self.error(at, msg);
                }
            }
            let included = |write: &Write| {
                !matches!(write.writer, Writer::Set)
                    || !read.excluded.iter().any(|(id, _)| {
                        write
                            .id
                            .as_ref()
                            .is_some_and(|owner| self.excludes(id, owner))
                    })
            };
            let fields: Vec<&String> = (writers.iter())
                .filter(|w| included(w))
                .flat_map(|write| write.fields.iter().flatten())
                .collect();
            if let Some(columns) = &read.columns {
                let lacks = |field: &&String| {
                    !columns
                        .iter()
                        .any(|(column, _)| column.eq_ignore_ascii_case(field))
                };
                if let Some(field) = fields.iter().copied().find(lacks) {
                    let name = &read.selection;
                    let from_set = writers.iter().filter(|w| included(w)).any(|w| {
                        matches!(w.writer, Writer::Set)
                            && w.fields
                                .iter()
                                .flatten()
                                .any(|s| s.eq_ignore_ascii_case(field))
                    });
                    let message = match read.restyle {
                        false if from_set => format!(
                            "`{name}` tests `{field}`, which these rows lack. Keep `{field}` in the query or change the field in SET"
                        ),
                        true => format!(
                            "`{name}` tests `{field}`, which the items of this mark lack, so it \
                             can't restyle them: filter the rows with `WHERE {name}` before the \
                             mark reads them, or restyle by a column that its items carry"
                        ),
                        false => format!(
                            "`{name}` tests `{field}`, which these rows lack: read it where the \
                             rows carry `{field}`, or name the column that they carry with the \
                             `selection_field` of the tool's channel"
                        ),
                    };
                    let (at, message) = self.check_span(read.instance, read.range, message);
                    self.error(at, message);
                }
                for (_, plan) in &mut clauses {
                    if plan.selection != read.selection
                        || read
                            .excluded
                            .iter()
                            .any(|(id, _)| self.excludes(id, &plan.id))
                    {
                        continue;
                    }
                    for c in &mut plan.conditions {
                        let Some((name, Some(column))) = columns
                            .iter()
                            .find(|(name, _)| name.eq_ignore_ascii_case(&c.field))
                        else {
                            continue;
                        };
                        // Arrow resolves names exactly. All readers share the same clause.
                        if c.data_type.is_some() && name != &c.field {
                            let field = &c.field;
                            let selection = &read.selection;
                            let (at, msg) = self.check_span(read.instance, read.range, format!(
                                "Selection `{selection}` needs the same column spelling in every reader. Alias `{name}` as `{field}`"
                            ));
                            self.error(at, msg);
                            continue;
                        }
                        c.field.clone_from(name);
                        let column = plain_type(column);
                        if c.data_type
                            .as_ref()
                            .is_none_or(|old| compatible(column, old))
                        {
                            c.data_type = Some(column.clone());
                        }
                        self.check_bounds(c, column, &read.selection, read.instance, read.range);
                    }
                }
            }
            // A selection that no tool of the script writes has no ids to check.
            for (id, at) in read.excluded.iter().filter(|_| !writers.is_empty()) {
                let writes_it = (writers.iter()).any(|write| {
                    write
                        .id
                        .as_deref()
                        .is_some_and(|owner| self.excludes(id, owner))
                });
                if !writes_it {
                    if writers.iter().any(|w| matches!(w.writer, Writer::Set)) {
                        let (at, message) = self.check_span(
                            read.instance,
                            *at,
                            format!(
                                "`{id}` does not name a SET or mark writing `{}`",
                                read.selection
                            ),
                        );
                        self.report(at, message).help("Give the selection SET an id with OPTIONS (id = 'range') and use that id in exclude");
                        continue;
                    }
                    let (at, message) = self.check_span(
                        read.instance,
                        *at,
                        format!(
                            "`{id}` is not the `id` of a mark whose select tool writes `{}`, which `exclude` names",
                            read.selection
                        ),
                    );
                    self.error(at, message);
                }
            }
            if read.restyle {
                continue;
            }
            // A read filters the rows of a mark when it comes before the mark in the mark's own
            // pipe query, and not in a query that the mark's query joins or reads otherwise. For a
            // read inside a component instance, search that component's body tree rather than the
            // script root so module TextRanges never touch the script's syntax tree.
            let tree = match read.instance {
                Some(instance) => self.instances[instance].body.as_ref().map(|b| b.syntax()),
                None => Some(root),
            };
            let Some(tree) = tree else {
                continue;
            };
            let pipeline = query_of(tree, read.range);
            let filters = |write: &&&Write| {
                write.instance == read.instance
                    && write.statement == read.statement
                    && read.range.start() < write.mark.start()
                    && query_of(tree, write.mark) == pipeline
            };
            for write in writers.iter().filter(filters) {
                let skipped = read
                    .excluded
                    .iter()
                    .chain(&read.partition_ids)
                    .any(|(id, _)| {
                        write
                            .id
                            .as_deref()
                            .is_some_and(|owner| self.excludes(id, owner))
                    });
                if skipped {
                    continue;
                }
                let name = &read.selection;
                let skip = match &write.id {
                    Some(id) => {
                        format!("skip its clauses with `selected({name}, exclude => '{id}')`")
                    }
                    None => format!(
                        "give the mark an `id` and skip its clauses with `selected({name}, \
                         exclude => ...)`"
                    ),
                };
                let message = match write.writer {
                    Writer::Tool => format!(
                        "`{name}` filters the rows of the mark that writes it, so its rows change \
                         under the pointer: {skip}"
                    ),
                    Writer::Set => continue,
                };
                let (at, message) = self.check_span(read.instance, read.range, message);
                self.warnings.push(Diagnostic::new(at, message));
            }
        }
        // Excluded writers still produce a clause. Check their operands here,
        // even if no reader supplies the column type.
        for (instance, plan) in clauses {
            for i in 0..plan.conditions.len() {
                let c = &plan.conditions[i];
                if c.data_type.is_some() {
                    continue;
                }
                let field = &c.field;
                let operands: Vec<_> = plan
                    .conditions
                    .iter()
                    .filter(|c| c.field == *field)
                    .flat_map(|c| {
                        c.operands
                            .iter()
                            .map(|p| (super::selection_set::input_type(c.test, p), p))
                    })
                    .collect();
                let ty = operands
                    .iter()
                    .map(|(ty, _)| plain_type(ty))
                    .find(|ty| {
                        operands
                            .iter()
                            .all(|(input, p)| compatible(input, ty) || exact_literal(p, ty))
                    })
                    .cloned()
                    .unwrap_or_else(|| {
                        let (at, msg) = self.check_span(
                            instance,
                            c.range,
                            if operands.iter().all(|(ty,_)| matches!(plain_type(ty), DataType::Interval(_) | DataType::Duration(_))) {
                                format!("Incompatible INTERVAL bounds for selection field `{field}`. Cannot compare calendar months with fixed durations.")
                            } else {
                                format!("Incompatible bounds for selection field `{field}`")
                            },
                        );
                        self.error(at, msg);
                        DataType::Null
                    });
                let field = field.clone();
                for c in plan.conditions.iter_mut().filter(|c| c.field == field) {
                    c.data_type = Some(ty.clone());
                }
            }
            if let Some(fields) = self
                .selections
                .iter_mut()
                .find(|s| s.name == plan.selection)
                .and_then(|s| s.fields.as_mut())
            {
                for c in &plan.conditions {
                    if let Some(name) = fields
                        .iter_mut()
                        .find(|name| name.eq_ignore_ascii_case(&c.field))
                    {
                        name.clone_from(&c.field);
                    }
                }
            }
        }
    }
}

/// The range of the innermost query of `root` that holds `range`.
fn query_of(root: &SyntaxNode, range: TextRange) -> Option<TextRange> {
    if !root.text_range().contains_range(range) {
        return None;
    }
    let element = root.covering_element(range);
    let node = element.as_node().cloned().or_else(|| element.parent())?;
    (node.ancestors().find_map(ast::Query::cast)).map(|query| query.syntax().text_range())
}

/// The name of the function that `call` calls, in lower case, when it has one name.
fn call_name(call: &ast::CallExpr) -> Option<String> {
    match call.path()?.names()?.as_slice() {
        [name] => Some(name.to_ascii_lowercase()),
        _ => None,
    }
}

/// The text of the string literal `expr`.
fn string(expr: &ast::Expr) -> Option<String> {
    match expr {
        ast::Expr::Literal(literal) => literal.string_value(),
        _ => None,
    }
}

/// The texts of the string literals of the array `expr`.
fn strings(expr: &ast::Expr) -> Option<Vec<String>> {
    match expr {
        ast::Expr::ArrayExpr(array) => array.exprs().map(|element| string(&element)).collect(),
        _ => None,
    }
}

/// The `selection_field` of the channel function of the channel `channel` of the call `list`,
/// which names the column of its clauses.
fn selection_field(list: Option<&ast::ArgList>, channel: &str) -> Option<String> {
    match named(list, channel)? {
        ast::Expr::CallExpr(call) if call_name(&call).as_deref() == Some(channel) => {
            named(call.arg_list().as_ref(), "selection_field").and_then(|field| string(&field))
        }
        _ => None,
    }
}

fn plain_type(ty: &DataType) -> &DataType {
    match ty {
        DataType::Dictionary(_, inner) => plain_type(inner),
        _ => ty,
    }
}

// Only a literal whose exact value is available at analysis may narrow.
// Cast back through Arrow (checked on overflow), including the i64::MAX boundary.
fn exact_literal(plan: &datafusion::logical_expr::LogicalPlan, target: &DataType) -> bool {
    use datafusion::logical_expr::LogicalPlan;
    let LogicalPlan::Projection(p) = plan else {
        return false;
    };
    let [Expr::Alias(alias)] = p.expr.as_slice() else {
        return false;
    };
    let exact = |expr: &Expr| {
        let Some(value) = super::script::literal_value(expr) else {
            return false;
        };
        let source = value.data_type();
        compatible(&source, target)
            || (source.is_numeric()
                && target.is_numeric()
                && value
                    .cast_to(target)
                    .and_then(|v| v.cast_to(&source))
                    .is_ok_and(|v| v == value))
    };
    // An array literal lowers to a list cast over make_array. Inspect
    // its elements individually, just as for a parenthesized IN list.
    match alias.expr.as_ref() {
        Expr::Cast(cast) if matches!(cast.field.data_type(), DataType::List(_)) => {
            matches!(cast.expr.as_ref(), Expr::ScalarFunction(f)
                if f.func.name() == "make_array" && f.args.iter().all(exact))
        }
        expr => exact(expr),
    }
}

/// Reject implicit narrowing. A dictionary compares its values.
fn compatible(value: &DataType, column: &DataType) -> bool {
    use DataType::*;
    match (value, column) {
        (Null, _) => true,
        (_, Dictionary(_, inner)) => compatible(value, inner),
        (Dictionary(_, inner), _) => compatible(inner, column),
        (Utf8 | Utf8View | LargeUtf8, Utf8 | Utf8View | LargeUtf8) => true,
        (UInt8, UInt16 | UInt32 | UInt64 | Int16 | Int32 | Int64 | Float32 | Float64)
        | (UInt16, UInt32 | UInt64 | Int32 | Int64 | Float32 | Float64)
        | (UInt32, UInt64 | Int64 | Float64)
        | (Int8, Int16 | Int32 | Int64 | Float32 | Float64)
        | (Int16, Int32 | Int64 | Float32 | Float64)
        | (Int32, Int64 | Float64)
        | (Float32, Float64) => true,
        (integer, Decimal128(p, s)) if *s >= 0 && integer.is_integer() => {
            let digits = match integer {
                Int8 | UInt8 => 3,
                Int16 | UInt16 => 5,
                Int32 | UInt32 => 10,
                Int64 => 19,
                _ => 20,
            };
            p.saturating_sub(*s as u8) >= digits
        }
        _ => value == column,
    }
}
