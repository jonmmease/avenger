//! The pass over a script's syntax tree, which plans each query as a DataFusion plan and records
//! its semantic model: what each operator reads and writes, and what each name refers to.
//!
//! The pass resolves names by GoogleSQL's rules, and each construct against forms: a call through
//! the function [`Library`], and an operator through the library's operators, so GoogleSQL's
//! coercion, not DataFusion's, decides each type. It tolerates errors: an operator with an error
//! reports a [`Diagnostic`] at its text, and the operators after it see the columns that its
//! syntax gives, without types and without a plan, so the model still holds their names.
//!
//! [`analyze`] runs the pass over a script. Its tables come from a [`Catalog`], which
//! [`crate::catalog::references`] tells what to load.

mod build;
mod javascript;
pub use javascript::JavaScriptInputs;
mod argument_title;
mod component;
mod dag;
mod data;
#[cfg(test)]
mod ddl;
mod events;
mod expr;
mod formats;
mod generic;
pub(crate) use generic::symbolic;
mod group_rows;
mod held;
mod highlight;
mod inputs;
mod insert;
mod lifting;
mod locals;
mod match_recognize;
mod model;
mod module;
mod nested;
mod panels;
mod pipe_case;
mod pipe_if;
mod print;
mod query;
mod records;
mod recursive;
mod relations;
mod replace;
mod reshape;
mod rows;
mod script;
mod selection;
mod streams;
pub use selection::reads as selection_reads;
mod selection_checks;
mod selection_set;
pub use selection_set::{ClauseCondition, ClausePlan, ClauseTest};
mod initial;
mod set;
mod transforms;
mod writer;
pub use writer::{BoundClause, PlannedWriter};

use std::sync::Arc;

use avenger_sql_syntax::{ast, ast::AstNode, Fix, SyntaxNode, TextEdit, TextRange};
use datafusion::{
    common::{DFSchema, DataFusionError, ExprSchema},
    logical_expr::{Expr, LogicalPlan},
};

pub(crate) use data::StatementTarget;
pub use events::{EventFacet, EventMark};
pub use held::{
    reads_new_events, reads_origin, replace_held, scheduled_reads, stream_of, Held, NewEvents,
    ScheduledRows, Tick, PREVIOUS,
};
pub use insert::TICK_ORIGIN_PLACEHOLDER;
pub use model::{
    match_recognize_part, AliasTemplate, CallArgument, CallForm, CallSignature, Column,
    ConstructorUse, Definition, EnumValue, FieldBase, MatchRecognizePart, Model, ModuleItem,
    NameUse, OperatorScope, Place, PlaceKind, RangeVariable,
};
pub(crate) use module::analyze_standard;
pub use module::{analyze_module, Member, MemberKind, ModuleAnalysis};
pub use print::{Lifted, LiftedOperator};
pub use script::{
    is_variable_placeholder, previous_placeholder, statement_placeholder, variable_placeholder,
    Every,
};
pub use selection::{placeholder as selection_placeholder, resolution_name, Selection};

use crate::{catalog::Catalog, library::Library};
use data::DataScript;
use rows::{Col, Qualifiers, RangeVar, Rows};

/// The options of an analysis.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// The default time zone, of the functions that take one and of `TIMESTAMP` literals without
    /// one.
    pub time_zone: String,
    /// The default locale of the format and parse functions, the full name of a bundled locale,
    /// such as `fr-FR`. Without one, the functions use GoogleSQL's names.
    pub locale: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            time_zone: crate::types::UTC.to_string(),
            locale: None,
        }
    }
}

/// An error of the analysis of a script, at the range of its text, with help and the edits that
/// fix it, as an error of the parse has them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub range: TextRange,
    pub message: String,
    pub help: Option<String>,
    pub fixes: Vec<Fix>,
    /// The kind of the error, for a host that handles errors of a kind itself, or `None` for an
    /// error of no such kind.
    pub code: Option<DiagnosticCode>,
}

impl Diagnostic {
    /// The error `message` at `range`, with no help, no fix, and no kind.
    pub fn new(range: TextRange, message: impl Into<String>) -> Self {
        Self {
            range,
            message: message.into(),
            help: None,
            fixes: Vec::new(),
            code: None,
        }
    }

    /// Sets the help of the diagnostic.
    pub fn help(&mut self, help: impl Into<String>) -> &mut Self {
        self.help = Some(help.into());
        self
    }

    /// Adds a fix: its label and its edits.
    pub fn fix(&mut self, label: impl Into<String>, edits: Vec<TextEdit>) -> &mut Self {
        self.fixes.push(Fix {
            label: label.into(),
            edits,
        });
        self
    }
}

/// A kind of error of an analysis that a host can tell apart from the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticCode {
    /// The files of a statement whose catalog reads no files, so that the files have no schema.
    NoFiles,
    /// An event source used outside a stream declaration.
    Events(&'static str),
}

/// The result of an analysis: the plans of the script's statements, the plan of its last query,
/// its semantic model, and its diagnostics, in the order in which the pass found them. The plan
/// is `None` when the last query has an error or the script has no query.
#[derive(Clone, Debug)]
pub struct Analysis {
    panels: Vec<panels::Template>,
    /// Stylesheet imports in cascade order, including repeated imports.
    pub stylesheets: Vec<(String, TextRange)>,
    pub statements: Vec<Statement>,
    pub plan: Option<LogicalPlan>,
    pub model: Model,
    /// The reads of tables of the catalog, in the order of the text, whether the catalog holds
    /// them or not: not those of pipe `WITH` names and temporary tables. A read in the body of a
    /// function is at the call that plans it, and for a function of a module, at the import that
    /// checks it too.
    pub reads: Vec<crate::catalog::Reference>,
    pub diagnostics: Vec<Diagnostic>,
    /// The pipe `AGGREGATE`s that hold lifted calls, which [`Analysis::lift`] prints.
    pub lifted: Vec<LiftedOperator>,
    /// The script's own tables of files, in the order of the text: each `CREATE EXTERNAL
    /// TABLE` and `LOAD DATA ... TEMP TABLE`, analyzed as a data script's statement is. A read of
    /// one plans a scan of the [`ScriptTable`] of its definition, which a loader replaces with
    /// the table of its files before the plans run, as [`Analysis::planned_statement`] does.
    ///
    /// [`ScriptTable`]: crate::data::ScriptTable
    pub file_tables: Vec<crate::data::Definition>,
    /// The script's selections, by their `DECLARE`s, in the order of the text.
    pub selections: Vec<Selection>,
    /// The warnings of the analysis: texts that run but likely do not do what they mean, such as
    /// a mark that filters by a selection that it writes.
    pub warnings: Vec<Diagnostic>,
    /// Sources and stages at their declaration or enclosing call, for `check --events`.
    pub event_descriptions: Vec<(TextRange, String)>,
    /// Ranges of raw inputs and unread scans in source order.
    pub event_reads: Vec<TextRange>,
    /// Statements that retain state without a timer, in script order.
    pub input_statements: Vec<InputStatement>,
    /// The marks of the script that have an `id`, in the order of the text: a read of [`EVENTS`]
    /// holds the fields of those that its statement names in `keys`, `inverted`, and `domain`.
    pub event_marks: Vec<EventMark>,
    /// The facets of the script that have an `id`, in the order of the text: a read of
    /// [`EVENTS`] holds the fields of those that its statement names in `facet`.
    pub event_facets: Vec<EventFacet>,
    /// The variables of the script whose `SET`s with a schedule ask for the rows of their new
    /// values, each with its name, as its `DECLARE` writes it, and its type: a read of
    /// [`EVENTS`] holds the values of those that its statement names in `value`.
    pub event_variables: Vec<(String, datafusion::arrow::datatypes::DataType)>,
    /// What the script's charts write and what its statements read of the names that its parts
    /// share, in the order of their kinds: each tool and SET that writes a selection,
    /// each read of a selection, and each widget that sets a variable. They tell the parts of
    /// a script that change each other: see [`PlannedQuery::written_selections`].
    pub shared: Vec<SharedUse>,
    /// The definitions of the script that the bodies and the views of the instances of its
    /// components read, which the model leaves out, each at the range of the read, or of a call
    /// of its instance.
    instance_reads: Vec<(TextRange, TextRange)>,
    /// All streams needed by the runtime (named writable/derived, inline, `STREAM_CHANGES`).
    pub streams: Vec<Arc<avenger_streaming::declaration::Stream>>,
    /// Instance IDs by instance index, used during grouped panel expansion to identify
    /// instance-private streams.
    root_instance_ids: Vec<String>,
    /// Expanded statement positions in declaration order for each SQL-written selection.
    writer_positions: std::collections::BTreeMap<String, Vec<usize>>,
    /// Statement indices expanded from component/tool bodies (whose ranges are not in the script).
    instance_statements: std::collections::BTreeSet<usize>,
}

/// A use of a name that the parts of a script share: the name, what the use does with it, and
/// the range of the use, the call of a mark or of a widget, or a read of a selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedUse {
    // A module range alone identifies neither an instance nor its caller.
    statement: usize,
    // Position of the clause that a writer-only host must still evaluate.
    producer: Option<usize>,
    pub name: String,
    pub kind: SharedUseKind,
    pub range: TextRange,
}

/// What a [`SharedUse`] does with its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharedUseKind {
    /// A SET or a select tool writes the selection.
    WritesSelection,
    /// A query reads the selection, or a mark restyles by it.
    ReadsSelection,
    /// A widget sets the variable.
    SetsVariable,
    /// An INSERT INTO or component OUT stream writes the stream.
    WritesStream,
    /// A STREAM_NEW or STREAM_REDUCE reads the stream.
    ReadsStream,
}

/// The name of the built-in table of one row and no columns, which a query reads where it needs
/// a row and no data, as a control of a fixed domain does under `FROM one_row |> AGGREGATE`. A
/// path of this one name, without regard to case, is the built-in table when no pipe `WITH`, no
/// temporary table, no table of a data script, and no table of the catalog has the name. The
/// table reads no source, so a query over it runs where no table is at hand.
pub const ONE_ROW: &str = "one_row";

/// The path of the built-in table of the events of a document's charts, in the reserved schema
/// `avenger`: a row for each event that the apps of the charts capture, in the order of arrival.
/// A read of it has the columns of [`avenger_chart::events::SCRIPT_COLUMNS`] after `seq`. A host
/// that captures events gives the catalog the table of its log under this path, and without one
/// the table has no row.
pub const EVENTS: [&str; 2] = ["avenger", "events"];

/// Values of a script's variables, by name, that take the place of their own values.
pub type Overrides = std::collections::HashMap<String, datafusion::scalar::ScalarValue>;

/// The rule of a value that a widget set, for a host that keeps such values: the value as a
/// value of its variable, or `None` for a value of another type, which no run casts, as after
/// an edit of the `DECLARE` of the variable.
pub use avenger_chart_datafusion::functions::variable_value;

/// The value that a widget set for the variable `name`, as a run takes it for the variable. The
/// change of a chart reports the value as an array of one value, which can be null, and an array
/// of another length is an error. A window and a page read the changes of their charts through
/// this function, so a value means the same in both.
pub fn widget_value(
    name: &str,
    value: &datafusion::arrow::array::ArrayRef,
) -> Result<datafusion::scalar::ScalarValue, String> {
    let scalar = match value.len() {
        1 => datafusion::scalar::ScalarValue::try_from_array(value, 0)
            .map_err(|error| error.to_string()),
        count => Err(format!("a widget sets one value, not {count}")),
    };
    scalar.map_err(|error| format!("the value of the variable `{name}`: {error}"))
}

/// How one input-driven statement reacts. A tuple has one set of triggers.
#[derive(Clone, Debug)]
pub struct InputStatement {
    pub range: TextRange,
    pub names: Vec<String>,
    pub initial_only: bool,
}

/// A statement of a script and its plan.
#[derive(Clone, Debug)]
pub struct Statement {
    pub range: TextRange,
    pub plan: StatementPlan,
    /// The index of the statement that planned it, among the statements of the script and of
    /// the bodies of its components' instances: the plans of one statement share it, where two
    /// instances of one body give their statements one range.
    pub index: usize,
}

/// What a statement of a script does when it runs.
#[derive(Clone, Debug)]
pub enum StatementPlan {
    /// The rows of a query.
    Query(LogicalPlan),
    /// An external writer, with separately planned guard and operands.
    Clause(ClausePlan),
    /// The value of a script variable, by a `DECLARE` or a `SET`: a plan of one row and one
    /// column, whose value the plans after it read as the placeholder `id`, as in
    /// `LogicalPlan::with_param_values`. A runner evaluates each in order and binds its value
    /// into the plans after it.
    Variable {
        name: String,
        id: String,
        plan: LogicalPlan,
        /// The schedule of a `SET` with `OPTIONS (every = ...)`, which a host that keeps the
        /// script open runs again. The plans of one such `SET` of several variables stand side
        /// by side with one schedule and the range of their statement.
        every: Option<Every>,
        /// Whether the schedule asks for a row of the table of events for each new value,
        /// with `events = TRUE`.
        events: bool,
        /// Whether the schedule asks for a run in the tick where the statement is enabled,
        /// with `immediate = TRUE`.
        immediate: bool,
        /// The plan of the condition `enabled` of the schedule, of one row and one column of
        /// a `BOOL`, as the plan of the value is, or `None` for a statement that is always
        /// enabled. A host computes it at each tick, at the place of the statement, and runs
        /// the statement only while it is true. A period starts in the tick where it turns
        /// true.
        enabled: Option<LogicalPlan>,
        /// Whether the statement is a `DECLARE`, whose value a host computes once, when the
        /// script opens, and never again. A `SET` is reactive: a host that keeps the script
        /// open computes it again when a value that it reads changes.
        default: bool,
        /// When true (unscheduled `STREAM_REDUCE` / `WITH STREAM`), skip tick-0 evaluation
        /// when the source stream has 0 unread rows and preserve `avenger.previous`.
        skip_initial_if_empty: bool,
    },
    /// A table holds the rows from one evaluation until its inputs change or its timer fires.
    Table {
        name: String,
        /// The declared or inferred columns of the table.
        schema: datafusion::arrow::datatypes::SchemaRef,
        plan: LogicalPlan,
        every: Every,
        /// Whether the schedule asks for a run in the tick where the statement is enabled,
        /// with `immediate = TRUE`.
        immediate: bool,
        /// The plan of the condition `enabled` of the schedule, as that of a `SET` is.
        enabled: Option<LogicalPlan>,
    },
    /// An `INSERT [INTO]` statement appending rows to a writable stream.
    Insert {
        target: String,
        plan: LogicalPlan,
        has_origin_col: bool,
        writer_order: u64,
        every: Option<Every>,
        immediate: bool,
        enabled: Option<LogicalPlan>,
    },
    /// A `STREAM_CHANGES(expr)` emitter appending distinct scalar changes to a change stream.
    Changes { target: String, plan: LogicalPlan },
    /// A statement that defines a name for the statements after it: a view, a
    /// temporary function, or an import, which the pass inlines, or a table of files, which
    /// [`Analysis::file_tables`] holds.
    Definition,
}

impl StatementPlan {
    /// The plans of the statement: its plan, and the plan of each option of its schedule
    /// that is an expression. A statement reads what each of them reads.
    pub(crate) fn plans(&self) -> impl Iterator<Item = &LogicalPlan> {
        let (plan, every, enabled) = match self {
            StatementPlan::Query(plan) => (Some(plan), None, None),
            StatementPlan::Variable {
                plan,
                every,
                enabled,
                ..
            } => (Some(plan), every.as_ref(), enabled.as_ref()),
            StatementPlan::Table {
                plan,
                every,
                enabled,
                ..
            } => (Some(plan), Some(every), enabled.as_ref()),
            StatementPlan::Insert {
                plan,
                every,
                enabled,
                ..
            } => (Some(plan), every.as_ref(), enabled.as_ref()),
            StatementPlan::Changes { plan, .. } => (Some(plan), None, None),
            StatementPlan::Definition | StatementPlan::Clause(_) => (None, None, None),
        };
        let every = every.and_then(|every| match every {
            Every::Plan(plan) => Some(plan),
            Every::Input | Every::Millis(_) | Every::Frame | Every::OnChange => None,
        });
        let clause = match self {
            Self::Clause(clause) => Some(clause),
            _ => None,
        };
        plan.into_iter()
            .chain(every)
            .chain(enabled)
            .chain(clause.into_iter().flat_map(ClausePlan::plans))
    }
}

/// A temporary table with a schedule, as the pass knows it before it plans a statement: its
/// name, the index of its statement, the range of its name there, and the stand-ins of its
/// rows, which have the columns of its column list.
#[derive(Clone, Debug)]
pub(crate) struct ScheduledTable {
    name: String,
    statement: usize,
    definition: TextRange,
    /// Whether the statement gives the columns of the table. A read of a table without them
    /// has an error at the statement, and none of its own.
    typed: bool,
    /// The descriptions of the columns of its column list, which takes no other option of a
    /// column.
    options: Vec<crate::catalog::ColumnOptions>,
    now: Arc<dyn datafusion::catalog::TableProvider>,
    previous: Arc<dyn datafusion::catalog::TableProvider>,
}

/// The temporary tables with a schedule of `stmts`, from their column lists, before the pass:
/// a statement above a table reads the rows of its tick before, and each round of the pass
/// reads the same columns. The first table of a name is the table of the name.
fn scheduled_tables(
    aliases: &crate::aliases::Resolver,
    entries: &[component::Entry],
    instances: &mut [component::Instance],
    active: &pipe_if::Active,
) -> Vec<ScheduledTable> {
    use avenger_sql_syntax::ast::CreateStmt;
    // Previous rows need a schema even when their reader precedes the definition.
    // Inspect only relation paths, in the scope of the expanded statement.
    let mut previous = std::collections::BTreeSet::new();
    for entry in entries {
        // The final query is evaluated by the caller and has no body entry.
        // Its previous-row reads need the same private schema as a SET.
        let stmt = match entry {
            component::Entry::Head(i) => instances[*i]
                .body
                .as_ref()
                .and_then(|body| component::split_view(body).1)
                .map(ast::Stmt::Query),
            _ => entry.statement().cloned(),
        };
        let Some(stmt) = stmt else { continue };
        if matches!(stmt, ast::Stmt::CreateComponentStmt(_)) {
            continue;
        }
        let active = active.scoped(instances, entry.instance());
        for source in stmt
            .syntax()
            .descendants()
            .filter_map(ast::TableSource::cast)
            .filter(|source| active.contains(source.syntax()))
        {
            let Some(path) = source.path().and_then(|p| p.names()) else {
                continue;
            };
            if path.len() >= 3
                && path[0].eq_ignore_ascii_case("avenger")
                && path[1].eq_ignore_ascii_case("previous")
            {
                previous.insert((entry.instance(), path[2..].join(".").to_ascii_lowercase()));
            }
        }
    }
    let mut tables = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (statement, entry) in entries.iter().enumerate() {
        let Some(ast::Stmt::CreateTableStmt(create)) = entry.statement() else {
            continue;
        };
        let Some(path) = create.name_path() else {
            continue;
        };
        let Some(names) = path.names() else {
            continue;
        };
        let local = names.join(".");
        if !create
            .options()
            .is_some_and(|o| script::names_every(o.syntax()))
            && (create.column_list().is_none()
                || !previous.contains(&(entry.instance(), local.to_ascii_lowercase())))
        {
            continue;
        }
        let name = match entry.instance() {
            Some(i) => component::own_name(&instances[i].id, &local),
            None => local,
        };
        if !seen.insert(name.to_ascii_lowercase()) {
            continue;
        }
        let schedule = TableSchedule {
            statement,
            name,
            definition: path.range(),
            list: create.column_list(),
        };
        if let Some(i) = entry.instance() {
            instances[i].schedules.push(schedule);
        } else {
            tables.push(schedule.bind(aliases, &generic::TypeScope::default()));
        }
    }
    tables
}

// A reader can precede the declaration. Private schemas become available
// at the instance head, before the first such reader.
#[derive(Clone, Debug)]
struct TableSchedule {
    name: String,
    statement: usize,
    definition: TextRange,
    list: Option<ast::ColumnList>,
}

impl TableSchedule {
    fn bind(
        self,
        aliases: &crate::aliases::Resolver,
        types: &generic::TypeScope,
    ) -> ScheduledTable {
        let Self {
            statement,
            name,
            definition,
            list,
        } = self;
        // The declaration reports column errors in its own scope.
        let columns = list
            .as_ref()
            .map(|list| {
                crate::data::column_list_with(list, &mut Vec::new(), |ty| {
                    types.state_type(aliases, ty)
                })
            })
            .unwrap_or_default();
        let options = (columns.iter())
            .filter_map(|column| {
                let description = column.description.as_deref()?;
                Some(crate::catalog::ColumnOptions::described(
                    column.field.name(),
                    description,
                ))
            })
            .collect();
        let fields: Vec<_> = (columns.into_iter())
            .map(|column| column.field.with_nullable(true))
            .collect();
        let schema = Arc::new(datafusion::arrow::datatypes::Schema::new(fields));
        let rows = |tick| -> Arc<dyn datafusion::catalog::TableProvider> {
            Arc::new(ScheduledRows::new(name.clone(), tick, schema.clone()))
        };
        ScheduledTable {
            statement,
            definition,
            typed: list.is_some(),
            options,
            now: rows(Tick::Now),
            previous: rows(Tick::Previous),
            name,
        }
    }
}

impl Analysis {
    /// The rows of the last query of the script, as a DataFrame of `ctx`: each variable that
    /// the query reads evaluates in `ctx` in order and binds its value into the plans after
    /// it, as [`Analysis::planned_statement`] plans a part. The queries before the last don't
    /// run. A script without a query is an error.
    pub async fn dataframe(
        &self,
        ctx: &datafusion::prelude::SessionContext,
    ) -> datafusion::common::Result<datafusion::dataframe::DataFrame> {
        self.dataframe_with(ctx, &Overrides::new()).await
    }

    /// The rows of the last query of the script, as [`Analysis::dataframe`] plans them, with the
    /// value of each variable that `overrides` names in place of its own: of its `DECLARE` and of
    /// each of its `SET`s, as a debugger sets a variable.
    pub async fn dataframe_with(
        &self,
        ctx: &datafusion::prelude::SessionContext,
        overrides: &Overrides,
    ) -> datafusion::common::Result<datafusion::dataframe::DataFrame> {
        self.planned_query(&crate::data::ScriptTables::default(), ctx, overrides)
            .await?
            .dataframe(ctx)
            .await
    }

    /// The last query of the script, ready to run, as [`Analysis::planned_statement`] plans a
    /// statement, with the script's own tables of files `tables`. A script without a query is
    /// an error.
    pub async fn planned_query(
        &self,
        tables: &crate::data::ScriptTables,
        ctx: &datafusion::prelude::SessionContext,
        overrides: &Overrides,
    ) -> datafusion::common::Result<PlannedQuery> {
        use datafusion::common::plan_err;
        let Some(last) = self.last_query() else {
            return plan_err!("The script has no query");
        };
        self.planned_statement(self.statements[last].range, tables, ctx, overrides)
            .await
    }

    /// The query at `statement`, the range of a statement of the script, ready to run: a part
    /// of the script, which is one statement with what it reads. The part holds the plan of the
    /// query, and the values of the variables that the plan depends on, as the statements
    /// before the query leave them: each `DECLARE` and each `SET` before the query of a variable
    /// that the plan reads, or that the value of such a variable reads in turn, evaluated in
    /// `ctx` in order with the values before it bound, or the value of `overrides` for a
    /// variable that it names. No other variable evaluates, so a `SET` after the query does not
    /// apply, and a variable that the query does not depend on costs nothing and cannot fail
    /// it. The selections and the widget variables are those of the whole script.
    ///
    /// The plans read `tables`, the script's own tables of files, in place of their
    /// placeholders, as [`crate::data::ScriptTables::replace`] replaces them, so `tables` holds
    /// the tables that [`Analysis::part_file_tables`] names.
    ///
    /// A range of no query of the script, or of a query with an error, is an error.
    pub async fn planned_statement(
        &self,
        statement: TextRange,
        tables: &crate::data::ScriptTables,
        ctx: &datafusion::prelude::SessionContext,
        overrides: &Overrides,
    ) -> datafusion::common::Result<PlannedQuery> {
        self.planned_statement_with_inspection(statement, None, tables, ctx, overrides)
            .await
    }

    /// As [Self::planned_statement], with the variables in the optional inspection
    /// range as additional outputs of a chart. Only prior assignments are visible.
    pub async fn planned_statement_with_inspection(
        &self,
        statement: TextRange,
        inspect: Option<TextRange>,
        tables: &crate::data::ScriptTables,
        ctx: &datafusion::prelude::SessionContext,
        overrides: &Overrides,
    ) -> datafusion::common::Result<PlannedQuery> {
        let mut queries = self
            .planned_statements(&[(statement, inspect)], tables, ctx, overrides)
            .await?;
        Ok(queries.pop().expect("one statement"))
    }

    /// Plan outputs of one document together. Only producers are shared. Each
    /// output still reads the assignments preceding its own statement.
    pub async fn planned_statements(
        &self,
        ranges: &[(TextRange, Option<TextRange>)],
        tables: &crate::data::ScriptTables,
        ctx: &datafusion::prelude::SessionContext,
        overrides: &Overrides,
    ) -> datafusion::common::Result<Vec<PlannedQuery>> {
        let expanded;
        let analysis = if self.panels.is_empty() {
            self
        } else {
            expanded = self.expand_panels(tables, ctx).await?;
            &expanded
        };
        analysis
            .bound_statements(ranges, tables, ctx, overrides)
            .await
    }

    async fn bound_statements(
        &self,
        ranges: &[(TextRange, Option<TextRange>)],
        tables: &crate::data::ScriptTables,
        ctx: &datafusion::prelude::SessionContext,
        overrides: &Overrides,
    ) -> datafusion::common::Result<Vec<PlannedQuery>> {
        let mut needed = std::collections::BTreeSet::new();
        let mut outputs = Vec::with_capacity(ranges.len());
        for &(range, inspect) in ranges {
            let Some(at) = self.query_at(range) else {
                return datafusion::common::plan_err!(
                    "The statement is no query of the script, or it has an error"
                );
            };
            let part = self.query_part(at, inspect);
            let scheduled = self.scheduled(&part.statements);
            let stream_ops = self.stream_ops(&part.statements);
            needed.extend(&part.statements);
            for (plans, before) in &scheduled {
                needed.extend(before);
                needed.extend(plans.clone());
            }
            for (pos, before) in &stream_ops {
                needed.extend(before);
                needed.insert(*pos);
            }
            outputs.push((at, part, scheduled, stream_ops));
        }
        let indices: Vec<usize> = needed
            .into_iter()
            .filter(|&i| {
                matches!(
                    self.statements[i].plan,
                    StatementPlan::Variable { .. }
                        | StatementPlan::Table { .. }
                        | StatementPlan::Insert { .. }
                        | StatementPlan::Changes { .. }
                        | StatementPlan::Clause(_)
                )
            })
            .collect();
        let (bound, deferred) = self
            .bind(
                indices.iter().map(|&i| &self.statements[i]),
                tables,
                ctx,
                overrides,
            )
            .await?;
        outputs
            .into_iter()
            .map(|(at, part, scheduled, stream_ops)| {
                let schedules = Self::schedules(&scheduled, &indices, &bound);
                let (inserts, changes) =
                    self.build_stream_ops(&stream_ops, &indices, &bound, tables)?;
                let mut writers = Vec::new();
                let mut variables = Vec::new();
                let mut held = Vec::new();
                let mut cutoff = None;
                for (&index, value) in indices.iter().zip(&bound) {
                    if !part.statements.contains(&index) {
                        continue;
                    }
                    if index > at {
                        cutoff.get_or_insert((variables.len(), held.len()));
                    }
                    match value {
                        Bound::Writer(writer) => writers.push(writer::PlannedWriter {
                            variables_before: variables.len(),
                            tables_before: held.len(),
                            position: index,
                            ..writer.clone()
                        }),
                        Bound::Variable(variable) => variables.push(variable.clone()),
                        Bound::Table(table) => held.push(PlannedTable {
                            before: variables.len(),
                            ..table.clone()
                        }),
                        Bound::StreamOp => {}
                    }
                }
                let later = cutoff
                    .map(|(v, t)| (variables.split_off(v), held.split_off(t)))
                    .unwrap_or_default();
                let StatementPlan::Query(plan) = &self.statements[at].plan else {
                    unreachable!("a query");
                };
                let plan = with_tables(plan, tables)?;
                let mut selections = writer::empty_states(&self.selections);
                for writer in &writers {
                    if let Some(state) = selections.get_mut(&writer.plan.recipe.selection) {
                        state.write(writer.output.clone());
                    }
                }
                let fields = (self.selections.iter())
                    .map(|selection| (selection.name.clone(), selection.fields.clone()))
                    .collect();
                // The selections that the statements of the part name.
                let mut named_selections: std::collections::BTreeSet<_> = (part.statements.iter())
                    .map(|index| self.statements[*index].range)
                    .flat_map(|range| {
                        (self.model.names.iter())
                            .filter(move |name| range.contains_range(name.range))
                    })
                    .filter_map(|name| match &name.definition {
                        Definition::Selection { name, .. } => Some(name.clone()),
                        _ => None,
                    })
                    .collect();
                // What the statements of the part write and read of the names that the parts share.
                let uses = |kind: SharedUseKind| -> std::collections::BTreeSet<String> {
                    (self.shared.iter())
                        .filter(|shared| shared.kind == kind)
                        .filter(|shared| {
                            (part.statements.iter())
                                .any(|index| self.statements[*index].index == shared.statement)
                        })
                        .map(|shared| shared.name.clone())
                        .collect()
                };
                let written_selections = uses(SharedUseKind::WritesSelection);
                let mut read_selections = uses(SharedUseKind::ReadsSelection);
                // The widget's own chart stays constant when only a separate
                // producer reads its variable. Grouping still follows that producer.
                let output_reads = variable_reads(&self.statements[..at], &plan);
                let mut dependencies = output_reads.clone();
                for &index in &part.statements {
                    let producer = &self.statements[index].plan;
                    // A reader of a component output includes its producers, but
                    // may omit the calling chart where the filter was written.
                    if !self.selections.is_empty()
                        && matches!(
                            producer,
                            StatementPlan::Variable { default: false, .. }
                                | StatementPlan::Table { .. }
                        )
                    {
                        read_selections.extend(producer.plans().flat_map(selection::reads));
                    }
                    if matches!(
                        producer,
                        StatementPlan::Clause(_)
                            | StatementPlan::Table {
                                every: Every::OnChange | Every::Input,
                                ..
                            }
                    ) {
                        for operand in producer.plans() {
                            dependencies.extend(variable_reads(&self.statements[..index], operand));
                        }
                    }
                }
                named_selections.extend(written_selections.union(&read_selections).cloned());
                Ok(PlannedQuery {
                    deferred,
                    params: param_values(&last_values(&variables)),
                    selections,
                    named_selections,
                    written_selections,
                    read_selections,
                    set_variables: uses(SharedUseKind::SetsVariable),
                    written_streams: uses(SharedUseKind::WritesStream),
                    read_streams: uses(SharedUseKind::ReadsStream),
                    fields,
                    variable_reads: dependencies,
                    output_reads,
                    plan,
                    variables,
                    tables: held,
                    writers,
                    later,
                    schedules,
                    streams: self.streams.clone(),
                    inserts,
                    changes,
                })
            })
            .collect()
    }

    /// The statements of the script with a schedule, its `SET`s and its temporary tables, by
    /// the indices of the first and past the last plan of each, with the indices of the
    /// statements before it that it reads: those of its part, and every statement of its own
    /// variables with their parts.
    fn scheduled(
        &self,
        reachable: &std::collections::BTreeSet<usize>,
    ) -> Vec<(std::ops::Range<usize>, std::collections::BTreeSet<usize>)> {
        let mut scheduled = Vec::new();
        let mut first = 0;
        while first < self.statements.len() {
            let statement = &self.statements[first];
            if !matches!(
                &statement.plan,
                StatementPlan::Variable { every: Some(_), .. } | StatementPlan::Table { .. }
            ) {
                first += 1;
                continue;
            }
            let plans = if matches!(statement.plan, StatementPlan::Table { .. }) {
                1
            } else {
                (self.statements[first..].iter())
                    .take_while(|other| {
                        other.index == statement.index
                            && matches!(other.plan, StatementPlan::Variable { .. })
                    })
                    .count()
            };
            let mut before = std::collections::BTreeSet::new();
            for at in first..first + plans {
                before.extend(self.part(at).statements);
                let StatementPlan::Variable { name, .. } = &self.statements[at].plan else {
                    continue;
                };
                for (index, earlier) in self.statements[..first].iter().enumerate() {
                    let own = matches!(
                        &earlier.plan,
                        StatementPlan::Variable { name: other, .. } if other == name
                    );
                    if own {
                        before.extend(self.part(index).statements);
                    }
                }
            }
            before.retain(|index| *index < first);
            scheduled.push((first..first + plans, before));
            first += plans;
        }
        let mut required = reachable.clone();
        for (plans, before) in &scheduled {
            if !matches!(
                self.statements[plans.start].plan,
                StatementPlan::Table {
                    every: Every::OnChange,
                    ..
                }
            ) {
                required.extend(before);
            }
        }
        scheduled.retain(|(plans, _)| {
            required.contains(&plans.start)
                || !matches!(
                    self.statements[plans.start].plan,
                    StatementPlan::Table {
                        every: Every::OnChange,
                        ..
                    }
                )
        });
        scheduled
    }

    /// Collect all reachable (or timer-scheduled) `Insert` and `Changes` statements
    /// along with the variable statements preceding each one.
    fn stream_ops(
        &self,
        reachable: &std::collections::BTreeSet<usize>,
    ) -> Vec<(usize, std::collections::BTreeSet<usize>)> {
        let mut ops = Vec::new();
        for (pos, stmt) in self.statements.iter().enumerate() {
            let include = match &stmt.plan {
                StatementPlan::Insert { every, .. } => reachable.contains(&pos) || every.is_some(),
                StatementPlan::Changes { .. } => reachable.contains(&pos),
                _ => false,
            };
            if !include {
                continue;
            }
            let mut before = self.part(pos).statements;
            before.retain(|i| *i < pos);
            ops.push((pos, before));
        }
        ops
    }

    fn build_stream_ops(
        &self,
        ops: &[(usize, std::collections::BTreeSet<usize>)],
        indices: &[usize],
        bound: &[Bound],
        tables: &crate::data::ScriptTables,
    ) -> datafusion::common::Result<(Vec<PlannedInsert>, Vec<PlannedChanges>)> {
        let mut inserts = Vec::new();
        let mut changes = Vec::new();
        for (pos, before) in ops {
            let variables: Vec<PlannedVariable> = indices
                .iter()
                .zip(bound)
                .filter(|(idx, _)| before.contains(idx))
                .filter_map(|(_, b)| match b {
                    Bound::Variable(v) => Some(v.clone()),
                    _ => None,
                })
                .collect();
            match &self.statements[*pos].plan {
                StatementPlan::Insert {
                    target,
                    plan,
                    has_origin_col,
                    writer_order,
                    every,
                    immediate,
                    enabled,
                } => {
                    let plan = with_tables(plan, tables)?;
                    let enabled = enabled
                        .as_ref()
                        .map(|e| with_tables(e, tables))
                        .transpose()?;
                    let every = match every {
                        Some(Every::Plan(p)) => Some(Every::Plan(with_tables(p, tables)?)),
                        other => other.clone(),
                    };
                    let skip_initial_if_empty = every.is_none() && reads_new_events(&plan);
                    inserts.push(PlannedInsert {
                        position: *pos,
                        target: target.clone(),
                        plan,
                        has_origin_col: *has_origin_col,
                        writer_order: *writer_order,
                        every,
                        immediate: *immediate,
                        enabled,
                        skip_initial_if_empty,
                        variables,
                    });
                }
                StatementPlan::Changes { target, plan } => {
                    let plan = with_tables(plan, tables)?;
                    changes.push(PlannedChanges {
                        position: *pos,
                        target: target.clone(),
                        plan,
                        variables,
                    });
                }
                _ => {}
            }
        }
        Ok((inserts, changes))
    }

    /// The statements of the script with a schedule, as [`PlannedQuery::schedules`] holds
    /// them. One run evaluates the statements that they read, and each of them that runs at
    /// the first tick, once, in the order of the script.
    fn schedules(
        scheduled: &[(std::ops::Range<usize>, std::collections::BTreeSet<usize>)],
        indices: &[usize],
        bound: &[Bound],
    ) -> Vec<PlannedSchedule> {
        let of = |wanted: &dyn Fn(usize) -> bool| -> Vec<PlannedVariable> {
            (indices.iter().zip(bound))
                .filter(|(index, _)| wanted(**index))
                .filter_map(|(_, bound)| match bound {
                    Bound::Variable(variable) => Some(variable.clone()),
                    Bound::Table(_) | Bound::Writer(_) | Bound::StreamOp => None,
                })
                .collect()
        };
        let table = |at: usize| {
            (indices.iter().zip(bound)).find_map(|(index, bound)| match bound {
                Bound::Table(table) if *index == at => Some(table.clone()),
                _ => None,
            })
        };
        scheduled
            .iter()
            .map(|(plans, before)| {
                let variables = of(&|index| before.contains(&index));
                match table(plans.start) {
                    Some(table) => PlannedSchedule {
                        position: plans.start,
                        every: table.every.clone(),
                        enabled: table.enabled.clone(),
                        immediate: table.immediate,
                        events: false,
                        skip_initial_if_empty: false,
                        variables,
                        sets: Vec::new(),
                        table: Some(table),
                    },
                    None => {
                        let sets = of(&|index| plans.contains(&index));
                        PlannedSchedule {
                            position: plans.start,
                            every: sets[0].every.clone().expect("the SET has a schedule"),
                            enabled: sets[0].enabled.clone(),
                            immediate: sets[0].immediate,
                            events: sets[0].events,
                            skip_initial_if_empty: sets[0].skip_initial_if_empty,
                            variables,
                            sets,
                            table: None,
                        }
                    }
                }
            })
            .collect()
    }

    /// The index among the statements of the query whose statement has the range `statement`.
    fn query_at(&self, statement: TextRange) -> Option<usize> {
        (self.statements.iter()).position(|planned| {
            planned.range == statement && matches!(planned.plan, StatementPlan::Query(_))
        })
    }

    /// The part of the statement at the index `at`: the statement, and the statements with
    /// plans before it that it reads, in turn.
    ///
    /// A statement reads a variable when its plan holds the placeholder of a `DECLARE` or a
    /// `SET` of the variable, as a value or as the target of a widget. Follow each
    /// table to its own statement and each variable to the assignments before the
    /// read. Views and functions expand in place. A statement reads a
    /// definition, such as a temporary table, a temporary function, or a selection, when the
    /// model resolves a name of its text to the definition.
    fn part(&self, at: usize) -> Part {
        self.query_part(at, None)
    }

    fn query_part(&self, at: usize, inspect: Option<TextRange>) -> Part {
        let mut part = Part {
            statements: std::collections::BTreeSet::from([at]),
        };
        let mut queue = vec![at];
        // Only widen the chart's dependencies. A read-only inspection query
        // still needs just the statements referenced by its own expressions.
        if let Some(scope) = inspect.filter(|_| match &self.statements[at].plan {
            StatementPlan::Query(plan) => plan
                .schema()
                .fields()
                .iter()
                .any(|field| crate::functions::composition::is_chart(field)),
            _ => false,
        }) {
            for (index, statement) in self.statements[..at].iter().enumerate() {
                if scope.contains(statement.range.start())
                    && matches!(statement.plan, StatementPlan::Variable { .. })
                {
                    part.statements.insert(index);
                    queue.push(index);
                }
            }
        }
        while let Some(index) = queue.pop() {
            let statement = &self.statements[index];
            // Unlike scalar names a selection can be written after its reader.
            // Follow each writer from its own position in the document.
            if !self.writer_positions.is_empty() {
                for usage in self
                    .shared
                    .iter()
                    .filter(|usage| usage.statement == statement.index)
                {
                    let readers = (usage.kind == SharedUseKind::ReadsSelection)
                        .then(|| self.writer_positions.get(&usage.name))
                        .flatten();
                    for pos in usage
                        .producer
                        .into_iter()
                        .chain(readers.into_iter().flatten().copied())
                    {
                        if part.statements.insert(pos) {
                            queue.push(pos);
                        }
                    }
                }
            }
            for plan in statement.plan.plans() {
                // Follow stream reads (`STREAM_NEW` / `STREAM_REDUCE`) back to all
                // upstream `INSERT INTO` and `STREAM_CHANGES` producers.
                if let Some(stream) = held::stream_of(plan) {
                    let mut written = std::collections::HashSet::new();
                    let mut visited = std::collections::HashSet::new();
                    let mut stack = vec![stream];
                    while let Some(s) = stack.pop() {
                        let key = s.name.to_ascii_lowercase();
                        if !visited.insert(key.clone()) {
                            continue;
                        }
                        match s.source {
                            avenger_streaming::declaration::StreamSource::Writable
                            | avenger_streaming::declaration::StreamSource::Changes => {
                                written.insert(key);
                            }
                            avenger_streaming::declaration::StreamSource::Derived => {
                                for inp in &s.inputs {
                                    let in_key = inp.name.to_ascii_lowercase();
                                    if let Some(resolved) = self
                                        .streams
                                        .iter()
                                        .find(|st| st.name.eq_ignore_ascii_case(&in_key))
                                    {
                                        stack.push(resolved.clone());
                                    } else {
                                        stack.push(inp.clone());
                                    }
                                }
                            }
                        }
                    }
                    for (pos, before) in self.statements[..index].iter().enumerate() {
                        let writes_it = match &before.plan {
                            StatementPlan::Insert { target, .. }
                            | StatementPlan::Changes { target, .. } => {
                                written.contains(&target.to_ascii_lowercase())
                            }
                            _ => false,
                        };
                        if writes_it && part.statements.insert(pos) {
                            queue.push(pos);
                        }
                    }
                }
                for (name, tick) in held::scheduled_reads(plan) {
                    if tick != Tick::Now {
                        continue;
                    }
                    if let Some(source) = self.statements[..index].iter().rposition(
                        |s| matches!(&s.plan,StatementPlan::Table{name:other,..} if other==&name),
                    ) {
                        if part.statements.insert(source) {
                            queue.push(source);
                        }
                    }
                }
                for read in placeholders(plan) {
                    let variable = self.statements[..index]
                        .iter()
                        .find_map(|before| match &before.plan {
                            StatementPlan::Variable { name, id, .. } if *id == read => {
                                Some((name, false))
                            }
                            StatementPlan::Variable { name, .. } if previous_id(name) == read => {
                                Some((name, true))
                            }
                            _ => None,
                        });
                    let Some((variable, is_prev)) = variable else {
                        continue;
                    };
                    // A `avenger.previous.x` read needs only the initial DEFAULT of `x`,
                    // not its current-tick SET. A plain `x` read needs all its assignments.
                    for (index, before) in self.statements[..index].iter().enumerate() {
                        let names = matches!(
                            &before.plan,
                            StatementPlan::Variable { name, default, .. }
                                if name == variable && (!is_prev || *default)
                        );
                        if names && part.statements.insert(index) {
                            queue.push(index);
                        }
                    }
                }
            }
            if !self.instance_statements.contains(&statement.index) {
                let reads = (self.instance_reads.iter())
                    .filter(|(read, _)| statement.range.contains_range(*read))
                    .map(|(_, definition)| *definition);
                let definitions = (self.model.names.iter())
                    .filter(|name| statement.range.contains_range(name.range))
                    .filter_map(|name| name.definition.range())
                    .chain(reads);
                for definition in definitions {
                    for (index, before) in self.statements.iter().enumerate() {
                        if self.instance_statements.contains(&before.index) {
                            continue;
                        }
                        // A SET defines no name. Its module offsets can coincide
                        // with a declaration in the importing script.
                        let defines = !matches!(before.plan, StatementPlan::Clause(_))
                            && before.range != statement.range
                            && before.range.contains_range(definition);
                        if defines && part.statements.insert(index) {
                            queue.push(index);
                        }
                    }
                }
            }
        }
        part
    }

    /// The ranges of the statements of the part of the statement whose range is `statement`:
    /// the statement, and the statements with plans that it reads, in turn, as
    /// [`Analysis::planned_statement`] describes a part. A range of a statement without a plan
    /// gives none.
    pub fn part_statements(&self, statement: TextRange) -> Vec<TextRange> {
        let Some(at) = (self.statements.iter()).position(|planned| planned.range == statement)
        else {
            return Vec::new();
        };
        let mut ranges: Vec<TextRange> = (self.part(at).statements.into_iter())
            .map(|index| self.statements[index].range)
            .collect();
        ranges.dedup();
        ranges
    }

    /// The script's own tables of files that the part of the query at `statement` reads, by
    /// their indices in [`Analysis::file_tables`], in order: each table that the plan of the
    /// query, or the plan of a variable of its part, scans.
    pub fn part_file_tables(&self, statement: TextRange) -> Vec<usize> {
        self.part_file_tables_with_inspection(statement, None)
    }

    /// File tables for a query, including the dependencies of any inspected variables.
    pub fn part_file_tables_with_inspection(
        &self,
        statement: TextRange,
        inspect: Option<TextRange>,
    ) -> Vec<usize> {
        let Some(at) = self.query_at(statement) else {
            return Vec::new();
        };
        let mut tables = std::collections::BTreeSet::new();
        // The part of the query, and the `SET`s with a schedule, which every query plans.
        let part = self.query_part(at, inspect);
        let scheduled = (self.scheduled(&part.statements).into_iter())
            .flat_map(|(plans, before)| before.into_iter().chain(plans));
        let stream_ops = (self.stream_ops(&part.statements).into_iter())
            .flat_map(|(pos, before)| before.into_iter().chain(std::iter::once(pos)));
        for index in part
            .statements
            .into_iter()
            .chain(scheduled)
            .chain(stream_ops)
        {
            for plan in self.statements[index].plan.plans() {
                tables.extend(crate::data::script_tables(plan));
            }
        }
        tables.into_iter().collect()
    }

    /// The variables of the script and their values as its last query reads them: each variable
    /// of a `DECLARE` before the last query, by its name, with the value of its last `SET`
    /// before the query, or of its `DECLARE`, evaluated in `ctx` as [`Analysis::dataframe`]
    /// evaluates them, in the order of their `DECLARE`s, or the value of `overrides` for a
    /// variable that it names, as [`Analysis::dataframe_with`] binds it. A script without a query
    /// has its variables after all its statements. The plans read `tables`, the script's own
    /// tables of files, in place of their placeholders: the tables that
    /// [`Analysis::variable_file_tables`] names.
    pub async fn variables(
        &self,
        tables: &crate::data::ScriptTables,
        ctx: &datafusion::prelude::SessionContext,
        overrides: &Overrides,
    ) -> datafusion::common::Result<Vec<(String, datafusion::scalar::ScalarValue)>> {
        let expanded;
        let analysis = if self.panels.is_empty() {
            self
        } else {
            expanded = self.expand_panels(tables, ctx).await?;
            &expanded
        };
        let last = analysis.last_query().unwrap_or(analysis.statements.len());
        let statements = &analysis.statements[..last];
        let mut variables: Vec<(String, datafusion::scalar::ScalarValue)> = Vec::new();
        let (bound, _) = analysis
            .bind(statements.iter(), tables, ctx, overrides)
            .await?;
        for PlannedVariable { name, value, .. } in Bound::split(bound).0 {
            // A `SET` gives the variable of its `DECLARE` a new value, in its place.
            match variables.iter_mut().find(|(other, _)| *other == name) {
                Some((_, current)) => *current = value,
                None => variables.push((name, value)),
            }
        }
        Ok(variables)
    }

    /// The script's own tables of files that the plans of the variables of
    /// [`Analysis::variables`] scan, by their indices in [`Analysis::file_tables`], in order.
    pub fn variable_file_tables(&self) -> Vec<usize> {
        let last = self.last_query().unwrap_or(self.statements.len());
        let mut tables = std::collections::BTreeSet::new();
        for statement in &self.statements[..last] {
            if matches!(statement.plan, StatementPlan::Query(_)) {
                continue;
            }
            for plan in statement.plan.plans() {
                tables.extend(crate::data::script_tables(plan));
            }
        }
        tables.into_iter().collect()
    }

    /// The index of the script's last query among its statements.
    fn last_query(&self) -> Option<usize> {
        (self.statements.iter())
            .rposition(|statement| matches!(statement.plan, StatementPlan::Query(_)))
    }

    /// The variables and the tables with a schedule of `statements`, one for each `DECLARE`,
    /// each `SET`, and each table, in their order. A variable has its value, evaluated in
    /// `ctx` with the values before it bound, or the value of `overrides` for a variable that
    /// it names. A `DEFAULT`, which a host computes once, reads the values that the variables
    /// before it have without `overrides`. A table has the rows of one run of its query, which
    /// reads no row of a tick before, and the plans after it read those rows. The plans read
    /// `tables` in place of the placeholders of the script's own tables of files.
    ///
    /// The run is the first tick of the script, so a statement with a schedule runs only
    /// when [`Every::runs_first`] holds for it and its condition `enabled` is true, with the
    /// values and the rows above it. A `SET` that does not run gives its variable the value
    /// that the variable has before it, and a table that does not run has no row.
    async fn bind<'a>(
        &self,
        statements: impl Iterator<Item = &'a Statement>,
        tables: &crate::data::ScriptTables,
        ctx: &datafusion::prelude::SessionContext,
        overrides: &Overrides,
    ) -> datafusion::common::Result<(Vec<Bound>, bool)> {
        use datafusion::scalar::ScalarValue;
        let mut values: std::collections::HashMap<String, ScalarValue> = Default::default();
        let mut variables = Vec::new();
        // The tables of the statements so far, as the plans after them read their rows.
        let mut held: Vec<PlannedTable> = Vec::new();
        let initial_selections = writer::empty_states(&self.selections);
        // The values of the statement at hand, which the plans after the statement read: the
        // values of one `SET` of several variables all read the values before the statement.
        let mut assigned: Vec<(String, ScalarValue)> = Vec::new();
        // The values and the assigned values that the variables have without `overrides`, which
        // a `DEFAULT` reads, by their placeholders, and the last of each variable, by its name.
        let mut initial: std::collections::HashMap<String, ScalarValue> = Default::default();
        let mut initial_assigned: Vec<(String, ScalarValue)> = Vec::new();
        let mut initial_last: std::collections::HashMap<String, ScalarValue> = Default::default();
        let mut at = None;
        // Whether the statement at hand is enabled, which its plans share.
        let mut on = true;
        // Graph startup owns the complete delivery when a timer can publish
        // at frame zero. Bind types and defaults here without sampling live
        // input or running a dependent expression against a partial snapshot.
        let statements: Vec<_> = statements.collect();
        let defer_eval = overrides.is_empty()
            && statements.iter().any(|statement| match &statement.plan {
                StatementPlan::Variable {
                    every: Some(every),
                    events: true,
                    immediate,
                    ..
                } => every.runs_first(*immediate),
                _ => false,
            });
        let deferred = defer_eval
            || (overrides.is_empty()
                && statements.iter().any(|statement| match &statement.plan {
                    StatementPlan::Insert {
                        plan,
                        every,
                        immediate,
                        ..
                    } => match every {
                        Some(every) => every.runs_first(*immediate),
                        None => !reads_new_events(plan),
                    },
                    _ => false,
                }));
        // Tick-0 in-memory writable streams for standalone `Analysis::run` / `Analysis::dataframe`
        // execution (so `INSERT INTO s VALUES (...)` -> `STREAM_NEW(s)` / `STREAM_REDUCE(s, ...)` works
        // even without constructing a `ChartGraph`).
        let mut tick0_streams: std::collections::HashMap<
            String,
            (
                datafusion::arrow::datatypes::SchemaRef,
                Vec<datafusion::arrow::array::RecordBatch>,
                i64,
            ),
        > = Default::default();
        let mut dynamic = std::collections::HashSet::new();
        for statement in statements {
            if at != Some(statement.index) {
                values.extend(assigned.drain(..));
                initial.extend(initial_assigned.drain(..));
                at = Some(statement.index);
                on = !defer_eval
                    && match &statement.plan {
                        StatementPlan::Variable {
                            enabled: Some(enabled),
                            ..
                        }
                        | StatementPlan::Insert {
                            enabled: Some(enabled),
                            ..
                        } => {
                            let enabled = with_rows(&with_tables(enabled, tables)?, &held)?;
                            holds(
                                writer::bind_reads(enabled, &initial_selections)?,
                                &values,
                                ctx,
                            )
                            .await?
                        }
                        StatementPlan::Table {
                            name,
                            schema,
                            enabled: Some(enabled),
                            ..
                        } => {
                            // The table of the statement has no row before its first run.
                            let mut held = held.clone();
                            held.push(PlannedTable {
                                before: 0,
                                provider: std::sync::Arc::new(
                                    datafusion::datasource::MemTable::try_new(
                                        schema.clone(),
                                        vec![vec![]],
                                    )?,
                                ),
                                name: name.clone(),
                                schema: schema.clone(),
                                plan: enabled.clone(),
                                every: Every::Frame,
                                immediate: false,
                                enabled: None,
                                rows: Vec::new(),
                            });
                            let enabled = with_rows(&with_tables(enabled, tables)?, &held)?;
                            holds(
                                writer::bind_reads(enabled, &initial_selections)?,
                                &values,
                                ctx,
                            )
                            .await?
                        }
                        _ => true,
                    };
            }
            if let StatementPlan::Clause(plan) = &statement.plan {
                let writer = writer::PlannedWriter::bind(
                    plan,
                    tables,
                    &held,
                    &values,
                    ctx,
                    &initial_selections,
                    deferred,
                )
                .await?;
                variables.push(Bound::Writer(writer));
            }
            if let StatementPlan::Insert {
                target,
                plan,
                has_origin_col,
                every,
                immediate,
                ..
            } = &statement.plan
            {
                let should_run = on
                    && match every {
                        Some(every) => every.runs_first(*immediate),
                        None => {
                            !reads_new_events(plan)
                                || stream_of(plan).is_some_and(|s| {
                                    tick0_streams
                                        .get(&s.name.to_ascii_lowercase())
                                        .is_some_and(|(_, b, _)| !b.is_empty())
                                })
                        }
                    };
                if should_run {
                    let bound = with_tick0_streams(
                        &with_rows(&with_tables(plan, tables)?, &held)?,
                        &tick0_streams,
                    )?;
                    let bound = writer::bind_reads(bound, &initial_selections)?;
                    let mut pmap = values.clone();
                    if *has_origin_col {
                        pmap.insert(
                            format!("${TICK_ORIGIN_PLACEHOLDER}"),
                            avenger_streaming::Provenance::reactive(0).scalar(),
                        );
                    }
                    let bound = bound.with_param_values(param_values(&pmap))?;
                    let batches = initial_rows(ctx, bound).await?;
                    if let Some(stream) = self
                        .streams
                        .iter()
                        .find(|s| s.name.eq_ignore_ascii_case(target))
                    {
                        let key = target.to_ascii_lowercase();
                        let entry = tick0_streams
                            .entry(key)
                            .or_insert_with(|| (stream.schema.clone(), Vec::new(), 1));
                        let payload_cols = stream.schema.fields().len() - 1;
                        for batch in batches {
                            if batch.num_rows() == 0 {
                                continue;
                            }
                            let seq_vals: Vec<i64> =
                                (entry.2..entry.2 + batch.num_rows() as i64).collect();
                            entry.2 += batch.num_rows() as i64;
                            let mut cols: Vec<datafusion::arrow::array::ArrayRef> =
                                Vec::with_capacity(payload_cols + 1);
                            cols.push(Arc::new(datafusion::arrow::array::Int64Array::from(
                                seq_vals,
                            )));
                            cols.extend(batch.columns().iter().take(payload_cols).cloned());
                            let with_seq = datafusion::arrow::array::RecordBatch::try_new(
                                stream.schema.clone(),
                                cols,
                            )?;
                            entry.1.push(with_seq);
                        }
                    }
                }
                variables.push(Bound::StreamOp);
                continue;
            }
            if let StatementPlan::Changes { .. } = &statement.plan {
                variables.push(Bound::StreamOp);
                continue;
            }
            if let StatementPlan::Variable {
                name,
                id,
                plan,
                every,
                events,
                immediate,
                enabled,
                default,
                skip_initial_if_empty,
            } = &statement.plan
            {
                let plan = with_tables(plan, tables)?;
                let has_tick0_rows = stream_of(&plan).is_some_and(|s| {
                    tick0_streams
                        .get(&s.name.to_ascii_lowercase())
                        .is_some_and(|(_, b, _)| !b.is_empty())
                });
                // The value of the variable before a `SET` that waits for its first period,
                // or that is not enabled, or an unscheduled `STREAM_REDUCE` with 0 initial rows.
                let runs = |every: &Every| on && every.runs_first(*immediate);
                let waits = (*skip_initial_if_empty && !has_tick0_rows)
                    || every.as_ref().is_some_and(|every| !runs(every));
                let before = (variables.iter().rev())
                    .find_map(|bound| match bound {
                        Bound::Variable(variable) if variable.name == *name => {
                            Some(&variable.value)
                        }
                        _ => None,
                    })
                    .filter(|_| waits);
                let held_plan = writer::bind_reads(
                    with_tick0_streams(&with_rows(&plan, &held)?, &tick0_streams)?,
                    &initial_selections,
                )?;
                // The value without `overrides`, when they could change it.
                let unchanged = match overrides.is_empty() {
                    true => None,
                    false => {
                        let before = initial_last.get(name).filter(|_| waits);
                        Some(one_value(&held_plan, before, &initial, ctx).await?)
                    }
                };
                let dependent = defer_eval
                    && !*default
                    && (!scheduled_reads(&plan).is_empty()
                        || reads_new_events(&plan)
                        || self
                            .event_reads
                            .iter()
                            .any(|&r| statement.range.contains_range(r))
                        || placeholders(&plan).iter().any(|p| dynamic.contains(p))
                        || !selection::reads(&plan).is_empty());
                if defer_eval && (every.is_some() || dependent) {
                    dynamic.insert(id.clone());
                    dynamic.insert(previous_id(name));
                }
                let value = match (overrides.get(name), &unchanged) {
                    _ if dependent && every.is_none() => {
                        ScalarValue::try_from(plan.schema().field(0).data_type())?
                    }
                    (Some(value), _) => value.clone(),
                    (None, Some(unchanged)) if *default => unchanged.clone(),
                    (None, _) => one_value(&held_plan, before, &values, ctx).await?,
                };
                let unchanged = unchanged.unwrap_or_else(|| value.clone());
                for (assigned, value) in
                    [(&mut assigned, &value), (&mut initial_assigned, &unchanged)]
                {
                    assigned.push((id.clone(), value.clone()));
                    if every.is_none() || *default {
                        // The value of the tick before, before the first tick of a schedule.
                        assigned.push((previous_id(name), value.clone()));
                    }
                }
                initial_last.insert(name.clone(), unchanged);
                variables.push(Bound::Variable(PlannedVariable {
                    statement: statement.index,
                    overridden: overrides.contains_key(name),
                    name: name.clone(),
                    id: id.clone(),
                    plan,
                    value,
                    every: every.clone(),
                    events: *events,
                    immediate: *immediate,
                    enabled: enabled.clone(),
                    default: *default,
                    skip_initial_if_empty: *skip_initial_if_empty,
                }));
            }
            if let StatementPlan::Table {
                name,
                schema,
                plan,
                every,
                immediate,
                enabled,
            } = &statement.plan
            {
                let plan = with_tables(plan, tables)?;
                let batches = match on && every.runs_first(*immediate) {
                    true => {
                        let bound = with_tick0_streams(&with_rows(&plan, &held)?, &tick0_streams)?;
                        let bound = writer::bind_reads(bound, &initial_selections)?;
                        let bound = bound.with_param_values(param_values(&values))?;
                        initial_rows(ctx, bound).await?
                    }
                    false => Vec::new(),
                };
                let rows = (batches.into_iter())
                    .filter(|batch| batch.num_rows() > 0)
                    .map(|batch| {
                        datafusion::arrow::array::RecordBatch::try_new(
                            schema.clone(),
                            batch.columns().to_vec(),
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let table = PlannedTable {
                    before: 0,
                    provider: std::sync::Arc::new(datafusion::datasource::MemTable::try_new(
                        schema.clone(),
                        vec![rows.clone()],
                    )?),
                    name: name.clone(),
                    schema: schema.clone(),
                    plan,
                    every: every.clone(),
                    immediate: *immediate,
                    enabled: enabled.clone(),
                    rows,
                };
                held.push(table.clone());
                variables.push(Bound::Table(table));
            }
        }
        Ok((variables, deferred))
    }

    /// The rows of the last query of the script, as [`Analysis::dataframe`] plans them, or no
    /// rows for a script without a query.
    pub async fn run(
        &self,
        ctx: &datafusion::prelude::SessionContext,
    ) -> datafusion::common::Result<Vec<datafusion::arrow::array::RecordBatch>> {
        let has_query = (self.statements.iter())
            .any(|statement| matches!(statement.plan, StatementPlan::Query(_)));
        match has_query {
            true => self.dataframe(ctx).await?.collect().await,
            false => Ok(Vec::new()),
        }
    }
}

/// A query of a script, ready to run, as [`Analysis::planned_statement`] gives it, and
/// [`Analysis::planned_query`] for the last query: its plan, unoptimized, whose placeholders
/// read the values of the variables that it reads and the states of the script's selections,
/// those values, and those states. A host that runs the plan
/// itself, such as a cache of results keyed by plans, binds each state to the placeholder that
/// [`selection_placeholder`] names, and then `params` as the plan's parameters.
#[derive(Clone, Debug)]
pub struct PlannedQuery {
    deferred: bool,
    writers: Vec<writer::PlannedWriter>,
    // Producers used only by a writer after this output. They participate in
    // snapshot refresh but never replace this query's scalar or table versions.
    later: (Vec<PlannedVariable>, Vec<PlannedTable>),
    /// The plan of the query, with a placeholder for each variable and each selection that it
    /// reads.
    pub plan: LogicalPlan,
    /// The value of each variable that the query reads, by the name of its placeholder.
    pub params: datafusion::common::ParamValues,
    /// The state of each selection of the script, by the selection's name: empty, with the
    /// selection's resolution, until a host sets it.
    pub selections: std::collections::BTreeMap<String, avenger_selection::SelectionState>,
    /// The names of the selections that the statements of the query's part name: those that a
    /// tool or a widget of its charts writes, that a mark restyles by, and that the query
    /// reads. Each chart of a script declares every selection that the script declares before
    /// it, so a host that shows the charts of several parts, as a page of a document does,
    /// tells by these names the charts that act on a selection from the charts that only
    /// declare one.
    pub named_selections: std::collections::BTreeSet<String>,
    /// The names of the selections that a select tool or a widget of the statements of the
    /// query's part writes. With [`PlannedQuery::read_selections`] and
    /// [`PlannedQuery::set_variables`], they tell a host that shows the charts of several parts
    /// the parts that change each other: a part that writes a selection changes each part that
    /// reads it, and a part whose widget sets a variable changes each part whose rows depend
    /// on the variable, as [`PlannedQuery::variable_reads`] tells.
    pub written_selections: std::collections::BTreeSet<String>,
    /// The names of the selections that the statements of the query's part read: in a query,
    /// which filters by them, or in a channel of a mark, which restyles by them.
    pub read_selections: std::collections::BTreeSet<String>,
    /// The names of the variables that the widgets of the statements of the query's part set.
    pub set_variables: std::collections::BTreeSet<String>,
    /// The names of writable streams written by this query's part (for Quarto cell linking).
    pub written_streams: std::collections::BTreeSet<String>,
    /// The names of streams read by this query's part (for Quarto cell linking).
    pub read_streams: std::collections::BTreeSet<String>,
    /// The columns that each selection's clauses test, by the selection's name, as the script's
    /// tools that write it name them: none when no tool of the script writes it, and `None`
    /// when a tool's columns are unknown. A host that sends the query's plan to a page ships
    /// these columns of the tables below each read of the selection.
    pub fields: std::collections::BTreeMap<String, Option<Vec<String>>>,
    /// The names of the variables whose values the rows of the query depend on: each variable
    /// that the query reads, and each that the `DECLARE` or a `SET` of such a variable reads in
    /// turn. The target of a widget is not such a read, since the widget sets its variable. A
    /// host that follows the widgets of the script runs the query again when one of them sets a
    /// variable among these, and not when it sets another.
    pub variable_reads: std::collections::BTreeSet<String>,
    /// Variables read by the output plan itself, excluding its producers.
    pub output_reads: std::collections::BTreeSet<String>,
    /// The variables that the query reads, as the target of a widget too, and those that their
    /// values read in turn: one for each `DECLARE` and each `SET` of such a variable before
    /// the query, in the order of the script, each with the plan of its value and the value
    /// that the run bound. A host
    /// that holds the plans of several queries at once, as a graph of a document's charts does,
    /// computes the value of a `SET` again from these plans when a widget sets a variable that
    /// it reads, and keeps the value of a `DEFAULT` that the run bound.
    pub variables: Vec<PlannedVariable>,
    /// The tables that this query reads directly or indirectly, in statement
    /// order. [`PlannedQuery::run_plan`] reads the rows from the initial run.
    pub tables: Vec<PlannedTable>,
    /// All timers plus the tables that this query or a timer needs.
    /// Linked queries share producers at the same statement position.
    pub schedules: Vec<PlannedSchedule>,
    /// All streams needed by the runtime graph.
    pub streams: Vec<Arc<avenger_streaming::declaration::Stream>>,
    /// All reachable or scheduled `INSERT INTO` statements in topological order.
    pub inserts: Vec<PlannedInsert>,
    /// All reachable `STREAM_CHANGES(expr)` emitters in topological order.
    pub changes: Vec<PlannedChanges>,
}

/// A planned `INSERT [INTO]` statement ready to wire into `ChartGraph`.
#[derive(Clone, Debug)]
pub struct PlannedInsert {
    pub position: usize,
    pub target: String,
    pub plan: LogicalPlan,
    pub has_origin_col: bool,
    pub writer_order: u64,
    pub every: Option<Every>,
    pub immediate: bool,
    pub enabled: Option<LogicalPlan>,
    pub skip_initial_if_empty: bool,
    pub variables: Vec<PlannedVariable>,
}

/// A planned `STREAM_CHANGES(expr)` emitter ready to wire into `ChartGraph`.
#[derive(Clone, Debug)]
pub struct PlannedChanges {
    pub position: usize,
    pub target: String,
    pub plan: LogicalPlan,
    pub variables: Vec<PlannedVariable>,
}

/// The value that a `DECLARE` or a `SET` before a query gives a variable.
#[derive(Clone, Debug)]
pub struct PlannedVariable {
    /// All targets of a simultaneous assignment share one statement index.
    pub statement: usize,
    /// The name of the variable, as its `DECLARE` writes it.
    pub name: String,
    /// The id of the placeholder of the variable, by which the plans after the statement read
    /// the value, until the next `SET` of the variable.
    pub id: String,
    /// The plan of the value: one row of one column, which reads the values of the variables
    /// before it by their placeholders.
    pub plan: LogicalPlan,
    /// The value that the run bound: of the plan, or of an override of the variable.
    pub value: datafusion::scalar::ScalarValue,
    /// Whether the caller supplied a fixed value for this run.
    pub overridden: bool,
    /// The schedule of the statement, a `SET` with `OPTIONS (every = ...)`. The run bound the
    /// value of one run of it when it runs at the first tick, as [`Every::runs_first`] tells,
    /// and otherwise the value that the variable has before it.
    pub every: Option<Every>,
    /// Whether the schedule asks for a row of the table of events for each new value.
    pub events: bool,
    /// Whether the schedule asks for a run in the tick where the statement is enabled, with
    /// `immediate = TRUE`.
    pub immediate: bool,
    /// The plan of the condition `enabled` of the schedule, as
    /// [`StatementPlan::Variable`] holds it.
    pub enabled: Option<LogicalPlan>,
    /// Whether the statement is a `DECLARE`, whose value a host computes once, as
    /// [`StatementPlan::Variable`] tells.
    pub default: bool,
    /// When true (unscheduled `STREAM_REDUCE` / `WITH STREAM`), skip tick-0 evaluation
    /// when the source stream has 0 unread rows.
    pub skip_initial_if_empty: bool,
}

/// A materialized script table and the plan that produces its rows.
#[derive(Clone, Debug)]
pub struct PlannedTable {
    provider: std::sync::Arc<datafusion::datasource::MemTable>,
    // Number of variable assignments before this table in the query's slice.
    before: usize,
    /// The name of the table, as its statement writes it.
    pub name: String,
    /// The declared or inferred columns of the table.
    pub schema: datafusion::arrow::datatypes::SchemaRef,
    /// The plan of the query of the table, which reads the values of the variables by their
    /// placeholders, and the rows of the tables with a schedule through [`ScheduledRows`].
    pub plan: LogicalPlan,
    pub every: Every,
    /// Whether the schedule asks for a run in the tick where the statement is enabled, with
    /// `immediate = TRUE`.
    pub immediate: bool,
    /// The plan of the condition `enabled` of the schedule, as
    /// [`StatementPlan::Variable`] holds it.
    pub enabled: Option<LogicalPlan>,
    /// The rows of one run of the plan, before which no table held a row, when the statement
    /// runs at the first tick, as [`Every::runs_first`] tells, and no row otherwise.
    pub rows: Vec<datafusion::arrow::array::RecordBatch>,
}

/// What [`Analysis::bind`] gives for a statement.
#[derive(Clone, Debug)]
enum Bound {
    Writer(writer::PlannedWriter),
    Variable(PlannedVariable),
    Table(PlannedTable),
    StreamOp,
}

impl Bound {
    /// The variables and the tables of `bound`, each in their order.
    fn split(bound: Vec<Bound>) -> (Vec<PlannedVariable>, Vec<PlannedTable>) {
        let (mut variables, mut tables) = (Vec::new(), Vec::new());
        for bound in bound {
            match bound {
                Bound::Writer(_) | Bound::StreamOp => {}
                Bound::Variable(variable) => variables.push(variable),
                Bound::Table(mut table) => {
                    table.before = variables.len();
                    tables.push(table);
                }
            }
        }
        (variables, tables)
    }
}

/// During replay the first values are evaluated before the graph takes over.
async fn initial_rows(
    ctx: &datafusion::prelude::SessionContext,
    plan: LogicalPlan,
) -> datafusion::common::Result<Vec<datafusion::arrow::record_batch::RecordBatch>> {
    let start = ctx
        .state_ref()
        .read()
        .config()
        .get_extension::<avenger_chart_datafusion::ReplayStart>();
    if let Some(start) = start {
        let mut state = ctx.state();
        state.execution_props_mut().query_execution_start_time = Some(start.0);
        return datafusion::dataframe::DataFrame::new(state, plan)
            .collect()
            .await;
    }
    ctx.execute_logical_plan(plan).await?.collect().await
}

/// The value of the variable whose plan is `plan`, of one row and one column: `before`, the
/// value that the variable has before a `SET` that does not run, or the value of `plan` with the
/// values `values` of the variables, in `ctx`, which is null for a plan without a row.
async fn one_value(
    plan: &LogicalPlan,
    before: Option<&datafusion::scalar::ScalarValue>,
    values: &std::collections::HashMap<String, datafusion::scalar::ScalarValue>,
    ctx: &datafusion::prelude::SessionContext,
) -> datafusion::common::Result<datafusion::scalar::ScalarValue> {
    use datafusion::scalar::ScalarValue;
    let ty = plan.schema().field(0).data_type();
    if let Some(before) = before {
        return before.cast_to(ty);
    }
    let bound = plan.clone().with_param_values(param_values(values))?;
    let batches = initial_rows(ctx, bound).await?;
    match batches.iter().find(|batch| batch.num_rows() > 0) {
        Some(batch) => ScalarValue::try_from_array(batch.column(0), 0),
        None => ScalarValue::try_from(ty),
    }
}

/// Whether the condition `plan` of a schedule, of one row and one column, is true with the
/// values `values` of the variables, in `ctx`. A null is false.
async fn holds(
    plan: LogicalPlan,
    values: &std::collections::HashMap<String, datafusion::scalar::ScalarValue>,
    ctx: &datafusion::prelude::SessionContext,
) -> datafusion::common::Result<bool> {
    use datafusion::scalar::ScalarValue;
    let bound = plan.with_param_values(param_values(values))?;
    let batches = initial_rows(ctx, bound).await?;
    let Some(batch) = batches.iter().find(|batch| batch.num_rows() > 0) else {
        return Ok(false);
    };
    let value = ScalarValue::try_from_array(batch.column(0), 0)?;
    Ok(value == ScalarValue::Boolean(Some(true)))
}

/// `plan` with each read of the rows that a table of `tables` holds reading the rows of the
/// table's one run. A read of the rows of a tick before stays, and gives no row.
fn with_rows(
    plan: &LogicalPlan,
    tables: &[PlannedTable],
) -> datafusion::common::Result<LogicalPlan> {
    if tables.is_empty() {
        return Ok(plan.clone());
    }
    replace_held(plan, |held| {
        let Held::Rows(rows) = held else {
            return None;
        };
        let table =
            (tables.iter()).find(|table| rows.tick() == Tick::Now && table.name == rows.name())?;
        Some(table.provider.clone())
    })
}

fn with_tick0_streams(
    plan: &LogicalPlan,
    streams: &std::collections::HashMap<
        String,
        (
            datafusion::arrow::datatypes::SchemaRef,
            Vec<datafusion::arrow::array::RecordBatch>,
            i64,
        ),
    >,
) -> datafusion::common::Result<LogicalPlan> {
    if streams.is_empty() {
        return Ok(plan.clone());
    }
    replace_held(plan, |held| {
        let Held::NewEvents(ne) = held else {
            return None;
        };
        let stream = ne.stream.as_ref()?;
        let (schema, batches, _) = streams.get(&stream.name.to_ascii_lowercase())?;
        if batches.is_empty() || ne.with_origin {
            return None;
        }
        datafusion::datasource::MemTable::try_new(schema.clone(), vec![batches.clone()])
            .ok()
            .map(|m| Arc::new(m) as Arc<dyn datafusion::catalog::TableProvider>)
    })
}

/// The id of the placeholder of the value that the variable `name` held when the latest tick
/// began, with its `$`.
fn previous_id(name: &str) -> String {
    format!("${}", previous_placeholder(name))
}

/// A timer or a table that follows its inputs. The first pass runs tables
/// without a timer, frame schedules and enabled timers with `immediate`.
/// The remaining timers wait for their first period.
#[derive(Clone, Debug)]
pub struct PlannedSchedule {
    /// Position in the analysis, shared by linked queries with different read sets.
    pub position: usize,
    pub every: Every,
    /// The plan of `enabled`, as [`StatementPlan::Variable`] holds it, bound as the plans
    /// of the statement are.
    pub enabled: Option<LogicalPlan>,
    pub immediate: bool,
    /// Whether a host that keeps the events of the script adds a row of
    /// [`avenger_chart::events::types::SET`] to them for each new value of a variable of the
    /// `SET`, which its `OPTIONS` ask for with `events = TRUE`.
    pub events: bool,
    /// When true (unscheduled `STREAM_REDUCE` / `WITH STREAM`), skip tick-0 evaluation
    /// when the source stream has 0 unread rows.
    pub skip_initial_if_empty: bool,
    /// The statements before the `SET` that it reads, and those that their values read in
    /// turn, with every statement of its own variables: one for each `DECLARE` and each `SET`,
    /// in the order of the script, as [`PlannedQuery::variables`] holds those of a query. The
    /// value of a variable of the `SET` before its first run is the value of its `DECLARE`
    /// here.
    pub variables: Vec<PlannedVariable>,
    /// The values that the `SET` assigns, one for each of its variables. Their plans all read
    /// the values before the statement, and each holds the value that the first tick gives
    /// its variable. A table has none.
    pub sets: Vec<PlannedVariable>,
    /// The table and its initial rows. A scheduled assignment has no table.
    pub table: Option<PlannedTable>,
}

impl PlannedQuery {
    /// The initial model needs a graph delivery before it can be drawn.
    pub fn needs_initial_delivery(&self) -> bool {
        self.deferred
    }

    /// Whether this output depends on a SQL-written selection.
    pub fn has_selection_writers(&self) -> bool {
        !self.writers.is_empty()
    }

    /// The names of the selections whose states the query reads, as a filter or another test of
    /// its rows does, so a new state of another selection leaves its rows as they are.
    pub fn reads(&self) -> std::collections::BTreeSet<String> {
        let mut reads = selection::reads(&self.plan);
        for writer in &self.writers {
            reads.extend(writer.reads());
        }
        for variable in self.variables.iter().chain(&self.later.0) {
            if !variable.default && matches!(variable.every, None | Some(Every::Input)) {
                reads.extend(selection::reads(&variable.plan));
            }
        }
        for table in self.tables.iter().chain(&self.later.1) {
            reads.extend(selection::reads(&table.plan));
        }
        reads
    }

    /// Accept native contributions from a host snapshot. SQL owners in a
    /// returned full snapshot can be stale. Only a changed writer can reclaim
    /// a global selection after a native owner has replaced it.
    pub fn accept_native_clauses(
        &mut self,
        name: &str,
        clauses: &[avenger_selection::Clause],
    ) -> bool {
        let Some(state) = self.selections.get_mut(name) else {
            return false;
        };
        let sql = |c: &avenger_selection::Clause| {
            self.writers
                .iter()
                .any(|w| w.plan.recipe.reserves(name, &c.owner))
        };
        let mut next = state.clone();
        next.replace_native(clauses.iter().filter(|c| !sql(c)), sql);
        if avenger_selection::same_clauses(&state.clauses, &next.clauses) {
            return false;
        }
        *state = next;
        true
    }

    /// Refresh the tables downstream of an edited selection for a one-shot
    /// query. A clone keeps its original providers and its original rows.
    pub async fn refresh_selection_tables(
        &mut self,
        ctx: &datafusion::prelude::SessionContext,
        changed: &std::collections::BTreeSet<String>,
    ) -> datafusion::common::Result<bool> {
        let cutoff = (self.variables.len(), self.tables.len());
        self.variables.append(&mut self.later.0);
        self.tables.append(&mut self.later.1);
        let result = self.refresh_producers(ctx, changed).await;
        self.later = (
            self.variables.split_off(cutoff.0),
            self.tables.split_off(cutoff.1),
        );
        if matches!(result, Ok(true)) {
            self.params = param_values(&last_values(&self.variables));
        }
        result
    }

    async fn refresh_producers(
        &mut self,
        ctx: &datafusion::prelude::SessionContext,
        changed: &std::collections::BTreeSet<String>,
    ) -> datafusion::common::Result<bool> {
        if self.writers.is_empty()
            && !self.variables.iter().any(|v| {
                !v.default && v.every.is_none() && !selection::reads(&v.plan).is_disjoint(changed)
            })
            && !self.tables.iter().any(|t| {
                t.every == Every::OnChange && !selection::reads(&t.plan).is_disjoint(changed)
            })
        {
            return Ok(false);
        }
        let mut replaced = std::collections::BTreeSet::new();
        let mut values = std::collections::HashMap::new();
        let mut invalidate = false;
        let mut writers = self.writers.iter_mut().peekable();
        let mut updates = std::collections::HashSet::new();
        let mut next = 0;
        // A SET between tables can carry the change to the next table. Walk
        // the assignments and tables in the same order as the original run.
        for i in 0..=self.tables.len() {
            let end = self
                .tables
                .get(i)
                .map_or(self.variables.len(), |t| t.before);
            let depends = |plan: &LogicalPlan, updates: &std::collections::HashSet<String>| {
                scheduled_reads(plan)
                    .iter()
                    .any(|(name, tick)| *tick == Tick::Now && replaced.contains(name))
                    || (!updates.is_empty() && !placeholders(plan).is_disjoint(updates))
            };
            // Tables and writers can have the same number of preceding assignments.
            // Check both cutoffs before advancing to the next statement.
            loop {
                while let Some(writer) =
                    writers.next_if(|w| w.tables_before == i && w.variables_before == next)
                {
                    invalidate |= changed.contains(&writer.plan.recipe.selection);
                    if !writer.reads().is_disjoint(changed)
                        || writer.plan.plans().any(|p| depends(p, &updates))
                    {
                        invalidate |= writer
                            .refresh(ctx, &mut self.selections, &values, &self.tables[..i])
                            .await?;
                    }
                }
                if next == end {
                    break;
                }
                let group = self.variables[next..end]
                    .chunk_by_mut(|a, b| a.statement == b.statement)
                    .next()
                    .expect("nonempty assignment");
                next += group.len();
                // All right-hand sides see the same pre-assignment snapshot.
                let mut assigned = Vec::new();
                for variable in group {
                    let mut edited = false;
                    if !variable.overridden
                        && !variable.default
                        && variable.every.is_none()
                        && (!selection::reads(&variable.plan).is_disjoint(changed)
                            || depends(&variable.plan, &updates))
                    {
                        let plan = writer::bind_reads(
                            with_rows(&variable.plan, &self.tables[..i])?,
                            &self.selections,
                        )?;
                        let value = one_value(&plan, None, &values, ctx).await?;
                        edited = value != variable.value;
                        variable.value = value;
                    }
                    assigned.push((variable.id.clone(), variable.value.clone(), edited));
                    if variable.every.is_none() {
                        assigned.push((
                            previous_id(&variable.name),
                            variable.value.clone(),
                            edited,
                        ));
                    }
                }
                for (id, value, edited) in assigned {
                    if edited {
                        updates.insert(id.clone());
                    } else {
                        updates.remove(&id);
                    }
                    values.insert(id, value);
                }
            }
            let (earlier, current) = self.tables.split_at_mut(i);
            let Some(table) = current.first_mut() else {
                break;
            };
            if table.every != Every::OnChange
                || (selection::reads(&table.plan).is_disjoint(changed)
                    && !depends(&table.plan, &updates))
            {
                continue;
            }
            let plan = with_rows(&table.plan, earlier)?;
            let plan = writer::bind_reads(plan, &self.selections)?
                .with_param_values(param_values(&values))?;
            let batches = ctx.execute_logical_plan(plan).await?.collect().await?;
            let rows = batches
                .into_iter()
                .filter(|b| b.num_rows() > 0)
                .map(|b| {
                    datafusion::arrow::array::RecordBatch::try_new(
                        table.schema.clone(),
                        b.columns().to_vec(),
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            if table.rows == rows {
                continue;
            }
            table.provider = std::sync::Arc::new(datafusion::datasource::MemTable::try_new(
                table.schema.clone(),
                vec![rows.clone()],
            )?);
            table.rows = rows;
            replaced.insert(table.name.clone());
        }
        debug_assert!(writers.next().is_none());
        Ok(invalidate || !replaced.is_empty() || !updates.is_empty())
    }

    /// The rows of the query, with the states of its selections and the values of its variables
    /// bound, as a DataFrame of `ctx`, unrun.
    pub async fn dataframe(
        &self,
        ctx: &datafusion::prelude::SessionContext,
    ) -> datafusion::common::Result<datafusion::dataframe::DataFrame> {
        let plan = writer::bind_reads(self.run_plan()?, &self.selections)?;
        let plan = plan.with_param_values(self.params.clone())?;
        ctx.execute_logical_plan(plan).await
    }

    /// The plan of the query for a run that happens once: its plan, in which each read of the
    /// rows of a temporary table with a schedule reads the rows that the first tick gives the
    /// table, as [`PlannedQuery::tables`] holds them. A host that steps the tables itself, as a graph
    /// of the document's charts does, takes [`PlannedQuery::plan`].
    pub fn run_plan(&self) -> datafusion::common::Result<LogicalPlan> {
        self.initial_plan(with_rows(&self.plan, &self.tables)?)
    }
}

/// The names of the variables that the rows of `plan` depend on, after the statements
/// `statements` before it: each variable whose placeholder the plan reads, and each variable
/// that the value of such a placeholder was computed from by the `SET`s before the plan. A
/// `DECLARE` is computed once, so its value depends on no variable but its own.
fn variable_reads(
    statements: &[Statement],
    plan: &LogicalPlan,
) -> std::collections::BTreeSet<String> {
    // The variables that the value of each placeholder depends on, with its own.
    let mut depends: std::collections::HashMap<&str, std::collections::BTreeSet<String>> =
        Default::default();
    // The same for the placeholder of the value of the tick before of each variable.
    let mut previous: std::collections::HashMap<String, std::collections::BTreeSet<String>> =
        Default::default();
    for statement in statements {
        if let StatementPlan::Variable {
            name,
            id,
            plan,
            default,
            ..
        } = &statement.plan
        {
            let mut names = std::collections::BTreeSet::from([name.clone()]);
            let reads = if *default {
                Default::default()
            } else {
                placeholders(plan)
            };
            for read in reads {
                let read = depends.get(read.as_str()).or_else(|| previous.get(&read));
                names.extend(read.into_iter().flatten().cloned());
            }
            previous.insert(previous_id(name), names.clone());
            depends.insert(id, names);
        }
    }
    (placeholders(plan).iter())
        .filter_map(|id| depends.get(id.as_str()).or_else(|| previous.get(id)))
        .flatten()
        .cloned()
        .collect()
}

/// The indices of the statements that contribute to a result.
struct Part {
    statements: std::collections::BTreeSet<usize>,
}

/// The ids of the placeholders of `plan`, in its subqueries too.
pub(super) fn placeholders(plan: &LogicalPlan) -> std::collections::HashSet<String> {
    use datafusion::common::tree_node::{TreeNode, TreeNodeRecursion};
    let mut ids = std::collections::HashSet::new();
    plan.apply_with_subqueries(|plan| {
        plan.apply_expressions(|expr| {
            expr.apply(|expr| {
                if let datafusion::logical_expr::Expr::Placeholder(placeholder) = expr {
                    ids.insert(placeholder.id.clone());
                }
                Ok(TreeNodeRecursion::Continue)
            })
        })
    })
    .expect("the walk does not fail");
    ids
}

/// `plan` with each scan of a script's own table of files reading its table of `tables`.
fn with_tables(
    plan: &LogicalPlan,
    tables: &crate::data::ScriptTables,
) -> datafusion::common::Result<LogicalPlan> {
    tables.replace(plan).map_err(DataFusionError::Plan)
}

/// The value of each of `variables` after its last statement, by the id of its placeholder.
fn last_values(
    variables: &[PlannedVariable],
) -> std::collections::HashMap<String, datafusion::scalar::ScalarValue> {
    let mut values = std::collections::HashMap::new();
    for variable in variables {
        values.insert(variable.id.clone(), variable.value.clone());
        if variable.every.is_none() {
            // The value of the tick before, before the first tick of a schedule.
            values.insert(previous_id(&variable.name), variable.value.clone());
        }
    }
    values
}

/// The values `values` of variables, by the ids of their placeholders, as the parameters of a
/// plan.
fn param_values(
    values: &std::collections::HashMap<String, datafusion::scalar::ScalarValue>,
) -> datafusion::common::ParamValues {
    let map: std::collections::HashMap<String, _> = (values.iter())
        .map(|(id, value)| (id.trim_start_matches('$').to_string(), value.clone().into()))
        .collect();
    datafusion::common::ParamValues::Map(map)
}

/// Plans each query of the script `root`, a [`avenger_sql_syntax::SyntaxKind::SCRIPT`] node, and
/// records its model. The tables of the script come from `catalog`, and its functions from
/// `library`.
pub fn analyze(
    root: &SyntaxNode,
    catalog: &dyn Catalog,
    library: &Library,
    options: &Options,
) -> Analysis {
    let stmts: Option<Vec<ast::Stmt>> =
        ast::Script::cast(root.clone()).map(|script| script.stmts().collect());
    // The pass runs over the script in rounds, so a read of the events holds the fields of a mark
    // that a statement below it defines: a statement that names such a mark waits for the record
    // of the mark, which a round gives the next. The result is the first round in which no
    // statement waits, so a script that names no mark below a read has one round. Where the
    // records stop and a statement still waits, the result is a round in which a missing record
    // is an error.
    let mut records = events::Records::default();
    let mut strict = false;
    let mut rounds = 0;
    let mut active = pipe_if::Active::default();
    let aliases = std::rc::Rc::new(crate::aliases::Resolver::new(|path| catalog.module(path)));
    let round = loop {
        rounds += 1;
        let round = Round::run(
            stmts.as_deref(),
            root,
            catalog,
            library,
            options,
            (&records, strict),
            (&active, aliases.clone()),
        );
        if active.discover(&round.pass.active_arms) {
            records = events::Records::default();
            rounds = 0;
            strict = false;
            continue;
        }
        let settled =
            round.waits == 0 && (!round.pass.used_known || round.pass.recorded == records);
        if strict || settled {
            break round;
        }
        let grew = round.pass.recorded.grew(&records);
        strict = (round.waits > 0 && !grew) || rounds > round.instances.len() + 1;
        records = round.pass.recorded;
    };
    let Round {
        instances,
        mut pass,
        mut statements,
        plan,
        data,
        ..
    } = round;
    // The uses of the names that the parts share, before the checks take them.
    let mut shared = Vec::new();
    let mut record = |instance: Option<usize>, statement, range, name: &str, kind, producer| {
        let mut add = |statement, range| {
            let usage = SharedUse {
                statement,
                range,
                name: name.to_owned(),
                kind,
                producer,
            };
            if !shared.contains(&usage) {
                shared.push(usage);
            }
        };
        if let Some(i) = instance {
            let root = pass.root_instance(i);
            let root = &pass.instances[root];
            if let Some(index) = root.statement {
                add(index, root.range());
            }
        } else {
            add(statement, range);
        }
    };
    for w in &pass.selection_writes {
        let producer = if w.instance.is_some() && matches!(w.writer, selection_checks::Writer::Set)
        {
            statements
                .iter()
                .position(|s| s.index == w.statement && matches!(s.plan, StatementPlan::Clause(_)))
        } else {
            None
        };
        record(
            w.instance,
            w.statement,
            w.mark,
            &w.selection,
            SharedUseKind::WritesSelection,
            producer,
        );
    }
    for r in &pass.selection_reads {
        record(
            r.instance,
            r.statement,
            r.range,
            &r.selection,
            SharedUseKind::ReadsSelection,
            None,
        );
    }
    for t in &pass.component_targets {
        let inst = &pass.instances[t.instance];
        if inst.parent.is_none() {
            if let Some(statement) = inst.statement {
                record(
                    Some(t.instance),
                    statement,
                    inst.range(),
                    &t.variable,
                    SharedUseKind::SetsVariable,
                    None,
                );
            }
        }
    }
    // Record shared stream writes & reads so multi-cell hosts (Quarto) link cells sharing streams.
    for stmt in &statements {
        let inst = instances.get(stmt.index).copied().flatten();
        match &stmt.plan {
            StatementPlan::Insert { target, .. } | StatementPlan::Changes { target, .. } => {
                let is_with_stream = pass.streams.is_with_stream_var(target);
                record(
                    inst,
                    stmt.index,
                    stmt.range,
                    target,
                    SharedUseKind::WritesStream,
                    None,
                );
                if is_with_stream {
                    record(
                        inst,
                        stmt.index,
                        stmt.range,
                        target,
                        SharedUseKind::SetsVariable,
                        None,
                    );
                }
                if let Some(inst_idx) = inst {
                    let root_idx = pass.root_instance(inst_idx);
                    if let Some(root_stmt) = pass.instances[root_idx].statement {
                        let root_range = pass.instances[root_idx].range();
                        record(
                            Some(root_idx),
                            root_stmt,
                            root_range,
                            target,
                            SharedUseKind::WritesStream,
                            None,
                        );
                        if is_with_stream {
                            record(
                                Some(root_idx),
                                root_stmt,
                                root_range,
                                target,
                                SharedUseKind::SetsVariable,
                                None,
                            );
                        }
                    }
                }
            }
            _ => {}
        }
        for plan in stmt.plan.plans() {
            if let Some(stream) = held::stream_of(plan) {
                record(
                    inst,
                    stmt.index,
                    stmt.range,
                    &stream.name,
                    SharedUseKind::ReadsStream,
                    None,
                );
            }
        }
    }
    pass.check_selections(root, &mut statements);
    let mut writer_positions = std::collections::BTreeMap::<String, Vec<usize>>::new();
    for (pos, stmt) in statements.iter().enumerate() {
        if let StatementPlan::Clause(writer) = &stmt.plan {
            writer_positions
                .entry(writer.selection.clone())
                .or_default()
                .push(pos);
        }
    }
    // A SQL-produced selection is published only after the producer pass.
    // Checking each producer's inputs also catches a chain through a materialized table.
    if !writer_positions.is_empty() {
        for statement in &statements {
            if !matches!(
                statement.plan,
                StatementPlan::Variable { .. }
                    | StatementPlan::Table { .. }
                    | StatementPlan::Clause(_)
                    | StatementPlan::Insert { .. }
                    | StatementPlan::Changes { .. }
            ) {
                continue;
            }
            for name in statement.plan.plans().flat_map(selection::reads) {
                if writer_positions.contains_key(&name) {
                    let (at,msg)=pass.check_span(instances[statement.index],statement.range,format!("This statement reads selection `{name}` before its SET writers have finished"));
                    pass.report(at,msg)
                        .help("Filter the output query instead, or use an independent selection for the input");
                }
            }
        }
    }
    pass.check_markers(root);
    pass.check_ids();
    let instance_reads = pass.instance_reads();
    pass.expose_input_names();
    pass.check_variables();
    let input_statements = pass.input_statements(&statements, &instances);
    generic::record_names(&mut pass.model, root);
    pass.finish_aliases(root);
    let event_variables = pass.row_variables();
    let instance_statements = instances
        .iter()
        .enumerate()
        .filter_map(|(i, inst)| inst.is_some().then_some(i))
        .collect();
    let root_instance_ids = pass.instances.iter().map(|i| i.id.clone()).collect();
    let streams = pass.streams.all_streams();
    Analysis {
        input_statements,
        panels: pass.panels,
        streams,
        root_instance_ids,
        writer_positions,
        instance_statements,
        stylesheets: stylesheet_imports(root),
        statements,
        plan,
        model: pass.model,
        reads: pass.reads,
        diagnostics: pass.diagnostics,
        lifted: pass.lifted,
        file_tables: data.definitions,
        selections: pass.selections,
        warnings: pass.warnings,
        shared,
        event_descriptions: pass.streams.descriptions,
        event_reads: {
            let mut reads: Vec<TextRange> = pass
                .event_reads
                .into_iter()
                .chain(pass.new_event_reads)
                .collect();
            reads.sort_by_key(|range| range.start());
            reads
        },
        event_marks: pass.marks,
        event_facets: pass.facets,
        event_variables,
        instance_reads,
    }
}

/// A round of the pass over the statements of a script.
struct Round<'a> {
    instances: Vec<Option<usize>>,
    pass: Pass<'a>,
    statements: Vec<Statement>,
    plan: Option<LogicalPlan>,
    data: DataScript,
    /// The number of the statements that wait for the record of a mark below them, or for a name
    /// that such a statement defines.
    waits: usize,
}

impl<'a> Round<'a> {
    /// A round over `stmts`, the statements of the script `root`, which holds the records `known`
    /// of the round before it. In a round that is not `strict`, a statement that names a mark
    /// below it without a record waits. In a `strict` round, the missing record is an error.
    fn run(
        stmts: Option<&[ast::Stmt]>,
        root: &SyntaxNode,
        catalog: &'a dyn Catalog,
        library: &'a Library,
        options: &'a Options,
        (known, strict): (&events::Records, bool),
        (active, aliases): (&pipe_if::Active, std::rc::Rc<crate::aliases::Resolver<'a>>),
    ) -> Self {
        let mut pass = Pass::with_aliases(root, catalog, library, options, aliases);
        pass.active = active.clone();
        pass.known = known.clone();
        pass.strict = strict;
        let mut round = Round {
            instances: Vec::new(),
            pass,
            statements: Vec::new(),
            plan: None,
            data: DataScript::default(),
            waits: 0,
        };
        let Some(stmts) = stmts else {
            round.pass.error(
                root.text_range(),
                "avenger-sql analyzes scripts, not modules: a module is read by an IMPORT MODULE",
            );
            return round;
        };
        let ordered_stmts = reorder_scope_statements(stmts);
        let stmts = ordered_stmts.as_slice();
        let pass = &mut round.pass;
        round.data = DataScript::new(stmts);
        round.data.local = true;
        // The statements of the loop: the script's, and the heads and the bodies of the
        // instances of its components above the statements that call them.
        let modules = |names: &[String]| pass.module_text(names);
        let callables = component::callables(stmts, &modules);
        let callables = component::reached(callables, stmts, library);
        // A body calls the components of its scope: the script's, or those of its module.
        let scope = |callable: &component::Callable| match &callable.module {
            None => callables.clone(),
            Some(module) => component::module_callables(module, &modules, library),
        };
        let (mut instances, mut entries) = component::instances(stmts, &callables, &scope, active);
        reorder_body_entries(&mut entries);
        pass.scheduled = scheduled_tables(&pass.aliases, &entries, &mut instances, active);
        pass.written_ids = component::written_ids(stmts, &instances, &entries, library, active);
        pass.bindings = vec![None; instances.len()];
        pass.selection_set_ids = selection_set::Ids::reserve(stmts, &instances, active);
        pass.instances = instances;
        round.instances = entries.iter().map(component::Entry::instance).collect();
        pass.next_synth_index = entries.len();
        pass.row_variables = events::row_variables(stmts);
        if strict {
            pass.shapes = (entries.iter())
                .map(|entry| match entry.statement() {
                    Some(stmt) => events::shapes(
                        std::slice::from_ref(stmt),
                        &active.scoped(&pass.instances, entry.instance()),
                    )
                    .remove(0),
                    None => events::Shape::default(),
                })
                .collect();
        }
        // Pre-register typed script-level DECLARE variables so cyclic DEFAULTs
        // (e.g. `DECLARE a INT64 DEFAULT b; DECLARE b INT64 DEFAULT a;`) resolve
        // and are reported cleanly by `dag::sort_defaults`.
        for stmt in stmts {
            if let ast::Stmt::DeclareStmt(declare) = stmt {
                if !crate::data::declares_selection(declare) {
                    if let Some(ty_ast) = declare.ty() {
                        if let Ok(ty) = pass.aliases.resolve(&ty_ast) {
                            for name in declare.names() {
                                if let Some(text) = name.text() {
                                    pass.predeclared_variables.push(script::Variable {
                                        id: format!("${}", variable_placeholder(&text)),
                                        name: text,
                                        ty: ty.clone(),
                                        definition: name.range(),
                                        description: None,
                                    });
                                }
                            }
                        }
                    }
                }
            } else if let ast::Stmt::CreateFunctionStmt(func) = stmt {
                if let Some(names) = ast::CreateStmt::name_path(func).and_then(|p| p.names()) {
                    pass.predeclared_script_functions.push(names.join("."));
                }
            }
        }
        let mut script_index = 0;
        for (index, entry) in entries.iter().enumerate() {
            round.data.later(pass, script_index);
            pass.plan_entry(index, entry, &mut round.data, &mut round.plan);
            if matches!(entry, component::Entry::Script(_)) {
                script_index += 1;
            }
        }
        // Plan synthetic reducers for all `DECLARE ... WITH STREAM [REDUCE ...]` declarations.
        // Ensure `round.instances` covers any synthetic `Changes` indices allocated during planning.
        while round.instances.len() < pass.next_synth_index {
            let idx = round.instances.len();
            round
                .instances
                .push(pass.synth_instances.get(&idx).copied());
        }
        pass.flush_with_streams(&mut round.instances, &mut entries);
        round.waits = pass.waits;
        round.statements = std::mem::take(&mut pass.planned);
        round.statements.sort_by_key(|stmt| stmt.index);
        pass.check_input_feedback(&round.statements);
        pass.infer_schedules(&mut round.statements, &entries);
        pass.check_and_sort_dag(&mut round.statements, &round.instances);
        for (entry_index, inst) in round.instances.iter().enumerate() {
            if let Some(i) = *inst {
                let root = pass.root_instance(i);
                for panel in &mut pass.panels {
                    if panel.roots.contains(&root) {
                        panel.entries.insert(entry_index);
                    }
                }
            }
        }
        for writer in &pass.selection_writes {
            if let Some(owner) = &writer.id {
                if !pass
                    .recorded
                    .panels
                    .iter()
                    .any(|w| w.owner == *owner && w.selection == writer.selection)
                {
                    pass.recorded.panels.push(selection::PanelWriter {
                        selection: writer.selection.clone(),
                        owner: owner.clone(),
                        keys: Some(
                            pass.panels
                                .iter()
                                .find(|p| p.entries.contains(&writer.statement))
                                .map(|p| p.keys.clone())
                                .unwrap_or_default(),
                        ),
                    });
                }
            }
        }
        round
    }
}

/// The state of the pass over a script.
#[derive(Clone)]
pub(crate) struct Pass<'a> {
    aliases: std::rc::Rc<crate::aliases::Resolver<'a>>,
    table_columns: script::table::Columns,
    type_args: generic::TypeScope,
    static_args: Vec<(String, pipe_if::Origin)>,
    conditional_bodies: bool,
    /// Number of independent diagnostics before a formal postponed a schema.
    deferred: Option<usize>,
    inline_depth: usize,
    guard_errors: Vec<(usize, TextRange)>,
    active_arms: Vec<pipe_if::Reached>,
    active: pipe_if::Active,
    inputs: inputs::Inputs,
    planned: Vec<Statement>,
    waits: usize,
    panels: Vec<panels::Template>,
    /// A project shares the generation across charts. A direct call shares it across imports.
    module_tables: crate::data::ModuleTables,
    catalog: &'a dyn Catalog,
    library: &'a Library,
    options: &'a Options,
    /// The temporary tables with a schedule of the script, above the statement that the pass
    /// plans and below it.
    scheduled: Vec<ScheduledTable>,
    /// The ranges of the reads of `NEW_EVENTS(source)`: of the statement that the pass plans, which
    /// `script_statement` checks, and of the statements so far.
    statement_new_events: Vec<TextRange>,
    streams: streams::Streams,
    new_event_reads: Vec<TextRange>,
    /// Names of `CREATE VIEW` relations (lowercase), so `avenger.previous.<view>` reports a clear error.
    view_names: std::collections::HashSet<String>,
    /// Deferred `DECLARE ... WITH STREAM [REDUCE ...]` reducers planned after all declarations.
    pending_with_streams: Vec<script::PendingWithStream>,
    /// Monotonic declaration-order tie-breaker for `INSERT INTO` statements.
    next_writer_order: u64,
    /// Next unique statement index for synthetic `StatementPlan::Changes` nodes.
    next_synth_index: usize,
    /// Owning component instance for each synthetic statement index (`StatementPlan::Changes`).
    synth_instances: std::collections::HashMap<usize, usize>,
    /// The reads of the values of the tick before of variables, each with the name of its
    /// variable, its range, and the instance whose body reads it, which `check_variables`
    /// checks after the pass.
    previous_reads: Vec<(String, TextRange, Option<usize>)>,
    /// The `DEFAULT`s of the script's variables, each with the name of its variable, the
    /// range of its expression, and the instance whose body declares it, which
    /// `check_variables` checks after the pass.
    defaults: Vec<(String, TextRange, Option<usize>)>,
    /// The markers `&` of the targets of the script's calls, which `check_markers` checks
    /// after the pass: an `&` of another argument is an error.
    target_markers: Vec<TextRange>,
    /// The ranges of the names of the functions and the components of the script whose bodies
    /// the pass plans, whose markers `check_markers` checks.
    planned_bodies: Vec<TextRange>,
    /// The script's components, by their `CREATE`s.
    components: Vec<component::Component>,
    /// The instances of the calls of the script's components, in the order of their first
    /// calls, with what their heads bound.
    instances: Vec<component::Instance>,
    bindings: Vec<Option<component::Bindings>>,
    /// The instance whose body or view the pass plans, whose names its variables read.
    instance: Option<usize>,
    /// The targets of the instances and of their parts, each with the script's variable that it
    /// binds, the name that its call writes, and its instance, which `check_variables` checks
    /// after the pass.
    component_targets: Vec<component::Target>,
    /// Whether the pass plans the view of an instance that draws as a guide of a plot, whose
    /// guide plot holds no guides of its own.
    in_guide: bool,
    /// The names of the temporary tables of the bodies of instances, which only the names of
    /// their instances read.
    private_tables: Vec<String>,
    /// Whether the pass plans the body of a SQL function at its definition, for its errors and
    /// its type, apart from a call: the body's select tools, widgets, and reads of selections
    /// record nothing then, since their fields follow the arguments of each call.
    defining: bool,
    qualifiers: Qualifiers,
    diagnostics: Vec<Diagnostic>,
    model: Model,
    /// The number of `?` parameters so far, which become `$1`, `$2` and so on.
    positional: usize,
    /// The named windows of the `WINDOW` clause of the operator that the pass plans.
    windows: Vec<(String, expr::WindowSyntax)>,
    /// The scopes of the queries that enclose the query that the pass plans, outermost first.
    outers: Vec<expr::Outer>,
    /// The names of the pipe `WITH`s in scope, innermost last.
    with_names: Vec<WithName>,
    /// The script variables, by their `DECLARE`s.
    variables: Vec<script::Variable>,
    /// Typed `DECLARE`s pre-registered for cycle resolution among `DEFAULT` expressions.
    predeclared_variables: Vec<script::Variable>,
    predeclared_script_functions: Vec<String>,
    /// The script's selections, by their `DECLARE`s.
    selections: Vec<Selection>,
    /// Canonical names for selection SET statements, including forward references.
    selection_set_ids: selection_set::Ids,
    /// The ids that the pass generated for the mark calls with select tools and the widget calls
    /// without an `id`, keyed by `(module, range)` so calls in different files never collide.
    generated_ids: Vec<(Option<String>, TextRange, String)>,
    /// The select tools of the script's marks and its widgets, and the reads of its selections,
    /// which `check_selections` checks after the pass.
    selection_writes: Vec<selection_checks::Write>,
    selection_reads: Vec<selection_checks::Read>,
    /// The names that the script's `SET`s assign, each with its range and the instance whose
    /// body holds the `SET`, which `check_variables` checks after the pass.
    variable_sets: Vec<(String, TextRange, Option<usize>)>,
    /// The names that the statements and the views of the bodies of instances read, by their
    /// instances, which the model leaves out, and which `check_variables` checks after the pass.
    instance_names: Vec<(usize, model::NameUse)>,
    /// The `SET`s of the script with a schedule, which `check_variables` checks after the
    /// pass.
    scheduled_sets: Vec<script::ScheduledSet>,
    /// Whether the pass plans an option of the schedule of a statement, which reads the rows
    /// that the table of the statement holds by the plain name of the table.
    option: bool,
    /// The ids of the script's marks, layers, and widgets, which `check_ids` checks after the
    /// pass.
    owner_ids: Vec<selection_checks::OwnerId>,
    /// The index of the statement that the pass plans.
    statement: usize,
    warnings: Vec<Diagnostic>,
    event_reads: Vec<TextRange>,
    /// The marks and the facets with an `id` of the statements so far, whose fields a read of
    /// the events holds.
    marks: Vec<EventMark>,
    facets: Vec<EventFacet>,
    /// The ids that the mark calls and the facet calls of the script write, each with the index
    /// of its statement.
    written_ids: Vec<(String, usize, events::Part)>,
    /// The names of the variables of the script's `SET`s that ask for their rows of the
    /// events, as the statements write them, which the pass finds before it plans a
    /// statement.
    row_variables: Vec<String>,
    /// The marks and the facets of the statements that the pass analyzed without an error, of
    /// which a read holds those of the statements above it.
    recorded: events::Records,
    /// The marks and the facets that the round before this one recorded, of which a read holds
    /// those of the statements below it, and whether a read of this round holds one.
    known: events::Records,
    used_known: bool,
    /// Whether a missing record of a mark below a read is an error, and not a wait.
    strict: bool,
    /// Whether the statement that the pass plans waits: it names a mark below it whose record
    /// the pass does not hold, or reads a name that a statement that waits does not define.
    waited: bool,
    /// The variables without a type and the temporary tables without columns of the statements
    /// that wait, which define no name in this round.
    waiting_variables: Vec<String>,
    waiting_tables: Vec<String>,
    /// What each statement of the script defines without a type and the names that it holds,
    /// for the errors of a strict round.
    shapes: Vec<events::Shape>,
    /// The names after the struct columns of the events in the paths of the statement that the
    /// pass plans, and those of them that gave a read no field, each with the reason.
    named: Vec<events::Named>,
    missing: Vec<(events::Named, String)>,
    /// The temporary tables, and the table arguments of a table function's body.
    temp_tables: Vec<WithName>,
    /// The temporary functions, and the functions of the imported modules under the keys of
    /// their imports.
    functions: Vec<script::TempFunction>,
    /// The constants of the imported modules under the keys of their imports.
    constants: Vec<script::Constant>,
    /// The imports of the script and of the imported modules.
    imports: Vec<script::ScopeImport>,
    /// The functions and the constants of the imported modules, from their declarations, with
    /// whether the pass has resolved them.
    relations: Vec<relations::Relation>,
    pending: Vec<script::Pending>,
    /// The pending items that the pass resolves, outermost first.
    resolving: Vec<usize>,
    /// What the resolutions of the pending items of the modules add, until their modules end.
    resolved: script::Resolved,
    /// The arguments of the parameters of the body of a function that the pass inlines.
    params: Vec<(String, datafusion::logical_expr::Expr)>,
    /// Open-struct bounds of inlined SQL function and component value parameters.
    param_bounds: Vec<(String, crate::library::Ty)>,
    /// Lexical bindings introduced by scalar WITH, in declaration order.
    locals: Vec<locals::Local>,
    /// The record of each parameter of the body of the function that the pass inlines, by its
    /// name, beside `params`.
    param_records: Vec<(String, usize)>,
    /// Arguments of an inlined SQL function, used to diagnose captures at the call.
    captures: Vec<(String, TextRange)>,
    capture_error: Option<(usize, TextRange)>,
    capture_clause: Option<match_recognize::Clause>,
    /// The number of the bodies of SQL functions that the pass plans, one inside another, in
    /// which no call wraps a title.
    bodies: usize,
    /// The records of the arguments of the calls of SQL functions, which a record's index names.
    records: Vec<records::Record>,
    /// The keys of the imports of the modules whose bodies the pass plans, innermost last. A
    /// body reads the names of the last one, or of the script when there is none.
    module_context: Vec<String>,
    /// The paths of the modules whose imports the pass plans, outermost first: a
    /// module that imports one of them imports itself.
    importing: Vec<Vec<String>>,
    /// The depth of the calls of temporary functions that the pass inlines.
    call_depth: usize,
    /// While the pass plans the body of a window function, the window of its call, which the
    /// body reads by the name of its `OVER`.
    caller_window: Option<script::CallerWindow>,
    /// While the pass plans the `keep` of a `lump`, whose windows run over the categories, the
    /// order of its window `ranked`.
    categories: Option<Vec<datafusion::logical_expr::SortExpr>>,
    /// The clauses of the `MATCH_RECOGNIZE`s whose expressions the pass plans, innermost last.
    match_recognize: Vec<match_recognize::Frame>,
    /// The mark calls whose channels compute statistics, in the items of the pipe `AGGREGATE`s
    /// that the pass plans, which each operator takes when it plans its items.
    liftings: Vec<lifting::Lifting>,
    /// The pipe `AGGREGATE`s that hold lifted calls, for the printer of the stages.
    lifted: Vec<print::LiftedOperator>,
    /// The tables that the earlier statements of a data script define, latest last.
    data_tables: Vec<data::DataTable>,
    /// The paths of the tables that the later statements of a data script define, which a
    /// statement can't read yet.
    later_tables: Vec<Vec<String>>,
    /// The reads of tables that are not pipe `WITH` names, temporary tables, or tables of a data
    /// script, in the order of the text: the reads of the catalog.
    reads: Vec<crate::catalog::Reference>,
    /// The recursions whose terms the pass plans, innermost last.
    recursions: Vec<recursive::Recursion>,
    /// The depth of the expression subqueries that the pass plans.
    subqueries: usize,
    /// The frames of the items of the pipe `AGGREGATE`s that the pass plans, innermost last,
    /// whose subqueries read `GROUP ROWS`.
    group_rows: Vec<group_rows::Frame>,
    /// Key qualifiers remain visible through arguments when a function hides the caller's frames.
    caller_group_keys: Vec<String>,
    /// A hash of the text of the script, which the names of its pipe `CASE`s hold: the plan of a
    /// view of another script can meet a plan of this one, and the names of their `CASE`s differ.
    script: String,
    /// The pipe `CASE`s whose branches the pass plans over an input that holds the reference of a
    /// recursion, innermost last: the names of their leaves, and where the term reads the
    /// reference.
    if_references: Vec<(String, TextRange)>,
    /// The pipe `CASE`s whose results the pass planned: the qualifier of the columns of each result,
    /// and the names of the range variables of its input, which a read after the `CASE` lacks.
    ended_vars: Vec<(String, Vec<String>)>,
}

/// A name of a pipe `WITH`, and the rows of its query.
#[derive(Clone, Debug)]
struct WithName {
    name: String,
    definition: TextRange,
    rows: Rows,
    /// For the alias of a recursive union in its term, the index of its recursion: the name reads
    /// the rows of the recursion's last run.
    recursion: Option<usize>,
}

impl<'a> Pass<'a> {
    /// The pass of the script `root`.
    fn new(
        root: &SyntaxNode,
        catalog: &'a dyn Catalog,
        library: &'a Library,
        options: &'a Options,
    ) -> Self {
        Self::with_aliases(
            root,
            catalog,
            library,
            options,
            std::rc::Rc::new(crate::aliases::Resolver::new(move |path| {
                catalog.module(path)
            })),
        )
    }

    fn with_aliases(
        root: &SyntaxNode,
        catalog: &'a dyn Catalog,
        library: &'a Library,
        options: &'a Options,
        aliases: std::rc::Rc<crate::aliases::Resolver<'a>>,
    ) -> Self {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        root.text().to_string().hash(&mut hasher);
        let mut pass = Pass {
            aliases,
            table_columns: Default::default(),
            type_args: generic::TypeScope::default(),
            static_args: Vec::new(),
            conditional_bodies: pipe_if::has_conditional_body(root),
            deferred: None,
            inline_depth: 0,
            guard_errors: Vec::new(),
            active_arms: Vec::new(),
            active: pipe_if::Active::default(),
            inputs: Default::default(),
            planned: Vec::new(),
            waits: 0,
            module_tables: catalog.module_tables(),
            script: format!("{:08x}", hasher.finish() as u32),
            catalog,
            library,
            options,
            scheduled: Vec::new(),
            statement_new_events: Vec::new(),
            streams: Default::default(),
            new_event_reads: Vec::new(),
            view_names: Default::default(),
            pending_with_streams: Vec::new(),
            next_writer_order: 0,
            next_synth_index: 0,
            synth_instances: std::collections::HashMap::new(),
            previous_reads: Vec::new(),
            defaults: Vec::new(),
            target_markers: Vec::new(),
            planned_bodies: Vec::new(),
            components: Vec::new(),
            instances: Vec::new(),
            bindings: Vec::new(),
            instance: None,
            component_targets: Vec::new(),
            in_guide: false,
            private_tables: Vec::new(),
            defining: false,
            qualifiers: Qualifiers::default(),
            diagnostics: Vec::new(),
            model: Model::default(),
            positional: 0,
            windows: Vec::new(),
            outers: Vec::new(),
            with_names: Vec::new(),
            variables: Vec::new(),
            predeclared_variables: Vec::new(),
            predeclared_script_functions: Vec::new(),
            selections: Vec::new(),
            selection_set_ids: Default::default(),
            generated_ids: Vec::new(),
            selection_writes: Vec::new(),
            selection_reads: Vec::new(),
            variable_sets: Vec::new(),
            instance_names: Vec::new(),
            scheduled_sets: Vec::new(),
            option: false,
            owner_ids: Vec::new(),
            statement: 0,
            warnings: Vec::new(),
            event_reads: Vec::new(),
            marks: Vec::new(),
            facets: Vec::new(),
            written_ids: Vec::new(),
            row_variables: Vec::new(),
            panels: Vec::new(),
            recorded: events::Records::default(),
            known: events::Records::default(),
            used_known: false,
            strict: false,
            waited: false,
            waiting_variables: Vec::new(),
            waiting_tables: Vec::new(),
            shapes: Vec::new(),
            named: Vec::new(),
            missing: Vec::new(),
            temp_tables: Vec::new(),
            functions: Vec::new(),
            constants: Vec::new(),
            imports: Vec::new(),
            relations: Vec::new(),
            pending: Vec::new(),
            resolving: Vec::new(),
            resolved: script::Resolved::default(),
            params: Vec::new(),
            param_bounds: Vec::new(),
            locals: Vec::new(),
            param_records: Vec::new(),
            captures: Vec::new(),
            capture_error: None,
            capture_clause: None,
            bodies: 0,
            records: Vec::new(),
            module_context: Vec::new(),
            importing: Vec::new(),
            call_depth: 0,
            caller_window: None,
            categories: None,
            match_recognize: Vec::new(),
            liftings: Vec::new(),
            lifted: Vec::new(),
            data_tables: Vec::new(),
            later_tables: Vec::new(),
            reads: Vec::new(),
            recursions: Vec::new(),
            subqueries: 0,
            group_rows: Vec::new(),
            caller_group_keys: Vec::new(),
            if_references: Vec::new(),
            ended_vars: Vec::new(),
        };
        pass.import_prelude(None);
        pass
    }
}

impl Pass<'_> {
    fn input_statements(
        &self,
        statements: &[Statement],
        instances: &[Option<usize>],
    ) -> Vec<InputStatement> {
        use std::collections::HashSet;
        let mut result = Vec::new();
        if !statements.iter().any(|s| {
            matches!(
                s.plan,
                StatementPlan::Variable {
                    every: Some(Every::Input),
                    ..
                } | StatementPlan::Table {
                    every: Every::Input,
                    ..
                }
            )
        }) {
            return result;
        }
        // Propagate possible changes through ordinary assignments and tables.
        // Register the whole tuple only after checking its current reads.
        let mut variables = HashSet::new();
        let mut timed_previous = HashSet::new();
        let mut tables = HashSet::new();
        for group in statements.chunk_by(|a, b| a.index == b.index) {
            let mut names = Vec::new();
            let mut changing = false;
            let mut outputs = Vec::new();
            let mut table = None;
            for stmt in group {
                match &stmt.plan {
                    StatementPlan::Variable {
                        name, every, id, ..
                    } => {
                        if matches!(every, Some(Every::Input)) {
                            names.push(name.clone());
                        } else if every.is_some() {
                            timed_previous.insert(previous_placeholder(name));
                            changing = true;
                        }
                        outputs.push(id.trim_start_matches('$'));
                    }
                    StatementPlan::Table { name, every, .. } => {
                        if *every == Every::Input {
                            names.push(name.clone());
                        }
                        table = Some(name);
                        changing |= !matches!(every, Every::Input | Every::OnChange);
                    }
                    _ => continue,
                }
            }
            if outputs.is_empty() && table.is_none() {
                continue;
            }
            changing |= group.iter().flat_map(|s| s.plan.plans()).any(|plan| {
                reads_new_events(plan)
                    || !selection::reads(plan).is_empty()
                    || scheduled_reads(plan).iter().any(|(name, tick)| {
                        (*tick == Tick::Now || names.is_empty()) && tables.contains(name)
                    })
                    || crate::bake::variable_placeholders(plan).iter().any(|id| {
                        let name = id.trim_start_matches('$');
                        variables.contains(name)
                            || (names.is_empty() && timed_previous.contains(name))
                    })
            });
            if changing {
                variables.extend(outputs);
                if let Some(name) = table {
                    tables.insert(name.clone());
                }
            }
            if names.is_empty() {
                continue;
            }
            let initial_only = !changing;
            let stmt = &group[0];
            let range = instances[stmt.index].map_or(stmt.range, |i| {
                self.instances[self.root_instance(i)].range()
            });
            result.push(InputStatement {
                range,
                names,
                initial_only,
            });
        }
        result
    }

    /// Body entries that need a caller projection resume from `row_view`. Keep
    /// the original entry indices for schedules, tuples and dependency slicing.
    fn plan_entry(
        &mut self,
        index: usize,
        entry: &component::Entry,
        data: &mut DataScript,
        query_plan: &mut Option<LogicalPlan>,
    ) {
        if self.defer_entry(index, entry) {
            return;
        }
        let pass = self;
        let errors = pass.diagnostics.len();
        pass.statement = index;
        pass.instance = entry.instance();

        let (range, planned) = match entry {
            component::Entry::Head(instance) => {
                // The head reads the caller's names: those of the script, or of the instance
                // whose view calls it, whose body it is part of.
                let parent = pass.instances[*instance].parent;
                pass.instance = parent;
                let planned = match parent {
                    None => pass.instance_head(*instance),
                    // The head of a call of a body that binds nothing plans nothing.
                    Some(parent) if pass.bindings[parent].is_none() => Vec::new(),
                    Some(parent) => {
                        let (prefix, at) = pass.instance_errors(parent);
                        let params = (pass.bindings[parent].as_ref())
                            .map(|bindings| bindings.params.clone())
                            .unwrap_or_default();
                        let bounds = (pass.bindings[parent].as_ref())
                            .map(|bindings| bindings.param_bounds.clone())
                            .unwrap_or_default();
                        let saved = std::mem::replace(&mut pass.params, params);
                        let saved_bounds = std::mem::replace(&mut pass.param_bounds, bounds);
                        let planned = pass.in_component_scope(parent, |pass| {
                            pass.inlined(&prefix, at, |pass| pass.instance_head(*instance))
                        });
                        pass.param_bounds = saved_bounds;
                        pass.params = saved;
                        planned
                    }
                };
                pass.instance = None;
                if let Some(bindings) = &pass.bindings[*instance] {
                    for table in std::mem::take(&mut pass.instances[*instance].schedules) {
                        pass.scheduled
                            .push(table.bind(&pass.aliases, &bindings.early_types));
                    }
                }
                pass.await_input(*instance);
                let rows = pass.instance_row_variables(*instance);
                pass.row_variables.extend(rows);
                if pass.diagnostics.len() == errors {
                    let range = pass.instances[*instance].range();
                    (pass.planned).extend(planned.into_iter().map(|plan| Statement {
                        range,
                        plan,
                        index,
                    }));
                }
                return;
            }
            component::Entry::Body(instance, stmt) => {
                // The head reported the errors of a call that binds nothing, and the body,
                // whose names would be unbound, reports none of its own.
                if pass.bindings[*instance].is_none() {
                    pass.instance = None;
                    return;
                }
                pass.named = events::named_parts(
                    stmt.syntax(),
                    &pass.active.scoped(&pass.instances, pass.instance),
                );
                let (prefix, at) = pass.instance_errors(*instance);
                // The body reads the values of the instance's parameters.
                let params = (pass.bindings[*instance].as_ref())
                    .map(|bindings| bindings.params.clone())
                    .unwrap_or_default();
                let bounds = (pass.bindings[*instance].as_ref())
                    .map(|bindings| bindings.param_bounds.clone())
                    .unwrap_or_default();
                let saved = std::mem::replace(&mut pass.params, params);
                let saved_bounds = std::mem::replace(&mut pass.param_bounds, bounds);

                let planned = pass.in_state_scope(*instance, |pass| {
                    pass.inlined(&prefix, at, |pass| pass.script_statement(stmt, data))
                });
                pass.param_bounds = saved_bounds;
                pass.params = saved;
                pass.check_input_read(*instance, stmt, &planned);
                (stmt.syntax().text_range(), planned)
            }
            component::Entry::Script(stmt) => {
                pass.named = events::named_parts(
                    stmt.syntax(),
                    &pass.active.scoped(&pass.instances, pass.instance),
                );
                let planned = pass.script_statement(stmt, data);
                (stmt.syntax().text_range(), planned)
            }
        };
        pass.instance = None;
        let stmt = entry
            .statement()
            .expect("a statement of the script or of a body");
        if std::mem::take(&mut pass.waited) {
            // A statement of a body waits with the names of its instance.
            pass.instance = entry.instance();
            if let Some(i) = pass.instance {
                pass.in_state_scope(i, |pass| pass.wait(stmt));
            } else {
                pass.wait(stmt);
            }
            pass.instance = None;
            pass.waits += 1;
            return;
        }
        pass.event_field_errors(errors);
        if pass.diagnostics.len() != errors {
            if matches!(stmt, ast::Stmt::Query(_)) {
                *query_plan = None;
            }
            return;
        }
        let marks = pass.marks.iter().filter(|mark| mark.statement == index);
        pass.recorded.marks.extend(marks.cloned());
        let facets = pass.facets.iter().filter(|facet| facet.statement == index);
        pass.recorded.facets.extend(facets.cloned());
        for planned in planned {
            if let StatementPlan::Query(query) = &planned {
                *query_plan = Some(query.clone());
            }
            let stmt_index = if matches!(planned, StatementPlan::Changes { .. }) {
                let fresh = pass.next_synth_index;
                pass.next_synth_index += 1;
                if let Some(inst) = entry.instance() {
                    pass.synth_instances.insert(fresh, inst);
                }
                fresh
            } else {
                index
            };
            pass.planned.push(Statement {
                range,
                plan: planned,
                index: stmt_index,
            });
        }
    }

    /// The plans of the statement `stmt` of a script, whose tables of files `data` analyzes.
    fn script_statement(&mut self, stmt: &ast::Stmt, data: &mut DataScript) -> Vec<StatementPlan> {
        let before = self.diagnostics.len();
        self.streams.used_reduce = false;
        let mut plans = self.statement_plans(stmt, data);
        // Prepend any synthetic `StatementPlan::Changes` emitted while lowering `STREAM_CHANGES(expr)`.
        if !self.streams.changes_plans.is_empty() {
            let mut changes: Vec<StatementPlan> = self
                .streams
                .changes_plans
                .drain(..)
                .map(|(_, plan)| plan)
                .collect();
            changes.append(&mut plans);
            plans = changes;
        }
        // The events since the last tick are those of a statement that keeps stream state.
        let reads = std::mem::take(&mut self.statement_new_events);
        self.streams.reader = None;
        self.streams.used_reduce = false;
        if self.diagnostics.len() == before
            && !self.waited
            && !script::has_schedule(stmt)
            && !matches!(
                stmt,
                ast::Stmt::SetStmt(_) | ast::Stmt::CreateTableStmt(_) | ast::Stmt::InsertStmt(_)
            )
            && !plans.iter().any(|p| {
                matches!(
                    p,
                    StatementPlan::Table { .. }
                        | StatementPlan::Variable { default: false, .. }
                        | StatementPlan::Insert { .. }
                )
            })
        {
            for range in &reads {
                self.error(
                    *range,
                    "STREAM_NEW and STREAM_REDUCE are only allowed in SET, CREATE TABLE, and INSERT INTO",
                );
            }
        }
        self.new_event_reads.extend(reads);
        plans
    }

    /// Plan synthetic reducers for every `DECLARE ... WITH STREAM [REDUCE ...]` recorded in this round.
    fn flush_with_streams(
        &mut self,
        round_instances: &mut Vec<Option<usize>>,
        entries: &mut Vec<component::Entry>,
    ) {
        let pending = std::mem::take(&mut self.pending_with_streams);
        for item in pending {
            let inst = item.instance;
            let range = item.range;
            let errors = self.diagnostics.len();
            let synth_index = self.next_synth_index;
            self.next_synth_index += 1;
            self.statement = synth_index;
            self.instance = inst;
            let planned = match inst {
                None => self.plan_with_stream_reducer(item),
                Some(i) => {
                    if self.bindings[i].is_none() {
                        self.instance = None;
                        continue;
                    }
                    let (prefix, at) = self.instance_errors(i);
                    let params = self.bindings[i]
                        .as_ref()
                        .map(|b| b.params.clone())
                        .unwrap_or_default();
                    let saved = std::mem::replace(&mut self.params, params);
                    let plan = self.in_state_scope(i, |pass| {
                        pass.inlined(&prefix, at, |pass| pass.plan_with_stream_reducer(item))
                    });
                    self.params = saved;
                    plan
                }
            };
            self.streams.reader = None;
            self.streams.used_reduce = false;
            self.new_event_reads
                .extend(std::mem::take(&mut self.statement_new_events));
            self.instance = None;
            if self.diagnostics.len() == errors {
                if let Some(plan) = planned {
                    while round_instances.len() < synth_index {
                        round_instances.push(None);
                    }
                    round_instances.push(inst);
                    while entries.len() < synth_index {
                        entries.push(component::Entry::Script(
                            entries[0]
                                .statement()
                                .cloned()
                                .expect("at least one statement"),
                        ));
                    }
                    entries.push(match inst {
                        Some(i) => component::Entry::Head(i),
                        None => component::Entry::Script(
                            // Placeholder entry never re-read as a statement; only `entry.instance()` is inspected.
                            entries[0]
                                .statement()
                                .cloned()
                                .expect("at least one statement"),
                        ),
                    });
                    self.planned.push(Statement {
                        range,
                        plan,
                        index: synth_index,
                    });
                }
            }
        }
    }

    /// The plans of `stmt`, as [`Pass::script_statement`] gives them.
    fn statement_plans(&mut self, stmt: &ast::Stmt, data: &mut DataScript) -> Vec<StatementPlan> {
        match stmt {
            ast::Stmt::Query(query) => self
                .statement(query)
                .map(StatementPlan::Query)
                .into_iter()
                .collect(),
            ast::Stmt::DeclareStmt(declare) => self.declare(declare),
            ast::Stmt::SetStmt(set) => self.set_variable(set),
            ast::Stmt::CreateTableStmt(create) => vec![self.create_table(create)],
            ast::Stmt::CreateStreamStmt(create) => vec![self.create_stream(create)],
            ast::Stmt::InsertStmt(insert) => self.insert_into(insert),
            ast::Stmt::CreateFunctionStmt(create) => {
                self.create_function(create, None);
                vec![StatementPlan::Definition]
            }
            ast::Stmt::CreateTypeStmt(alias) => {
                self.check_alias(alias);
                vec![StatementPlan::Definition]
            }
            ast::Stmt::ImportStylesheetStmt(_) => vec![StatementPlan::Definition],
            ast::Stmt::ImportStmt(import) => {
                self.import(import, None);
                vec![StatementPlan::Definition]
            }
            ast::Stmt::CreateConstantStmt(constant) => {
                self.error(
                    constant.syntax().text_range(),
                    "A CONSTANT goes in a module, which a script imports",
                );
                Vec::new()
            }
            ast::Stmt::CreateComponentStmt(create) => {
                self.component(create);
                Vec::new()
            }
            // A script's own tables of files, which a script's parse reports without `TEMP`.
            ast::Stmt::CreateExternalTableStmt(_) | ast::Stmt::LoadDataStmt(_) => {
                data.statement(self, stmt);
                vec![StatementPlan::Definition]
            }
            // The other statements of a data script, which a script's parse reports already.
            ast::Stmt::CreateViewStmt(view) => vec![self.create_view(view)],
            ast::Stmt::CreateSchemaStmt(_)
            | ast::Stmt::AlterTableStmt(_)
            | ast::Stmt::AlterViewStmt(_) => Vec::new(),
        }
    }

    /// The plan of the query statement `query`, sorted in its order, or `None` after an error.
    fn statement(&mut self, query: &ast::Query) -> Option<LogicalPlan> {
        let errors = self.diagnostics.len();
        let rows = self.query(query);
        match rows::finish(&mut self.qualifiers, rows) {
            Ok(plan) if self.diagnostics.len() == errors => plan,
            Ok(_) => None,
            Err(error) => {
                self.datafusion_error(query.syntax().text_range(), error);
                None
            }
        }
    }

    pub(crate) fn error(&mut self, range: TextRange, message: impl Into<String>) {
        self.report(range, message);
    }

    /// Reports the error `message` at `range`, and gives it, for its help and its fixes.
    pub(crate) fn report(
        &mut self,
        range: TextRange,
        message: impl Into<String>,
    ) -> &mut Diagnostic {
        self.diagnostics.push(Diagnostic::new(range, message));
        self.diagnostics.last_mut().expect("the diagnostic")
    }

    /// Reports an error of DataFusion at `range`, which it shouldn't give for a query that the pass
    /// accepts, without its backtrace.
    pub(crate) fn datafusion_error(&mut self, range: TextRange, error: DataFusionError) {
        self.error(range, error.strip_backtrace());
    }

    /// The model's record of the column `col`, which the range variables `vars` hold, of the
    /// type that `schema` gives it.
    fn column_info(col: &Col, vars: &[RangeVar], schema: Option<&DFSchema>) -> Column {
        Column {
            name: col.name.clone(),
            qualifiers: (vars.iter())
                .filter(|var| var.columns.iter().any(|c| c.column == col.column))
                .map(|var| var.name.clone())
                .collect(),
            definition: col.definition,
            ty: schema
                .and_then(|schema| schema.field_from_column(&col.column).ok())
                .map(|field| field.data_type().clone()),
            description: col.description.as_deref().map(str::to_string),
        }
    }

    fn columns_info(rows: &Rows) -> Vec<Column> {
        (rows.columns.iter())
            .filter(|col| !col.selector_only())
            .map(|col| Self::column_info(col, &rows.vars, rows.schema()))
            .collect()
    }

    /// Records the scope of the operator at `range`, from `input` to `output`.
    fn record_operator(&mut self, range: TextRange, input: Option<&Rows>, output: &Rows) {
        let scope_rows = input.unwrap_or(output);
        self.model.operators.push(OperatorScope {
            range,
            input: input.map(Self::columns_info).unwrap_or_default(),
            range_variables: Self::range_variables_info(&scope_rows.vars, scope_rows.schema()),
            output: Self::columns_info(output),
            queries: self.queries_in_scope(),
            outer: self.outer_columns(),
            outer_range_variables: self.outer_range_variables(),
        });
    }

    /// The range variables `vars`, each with its columns, whose types `schema` gives.
    fn range_variables_info(vars: &[RangeVar], schema: Option<&DFSchema>) -> Vec<RangeVariable> {
        (vars.iter())
            .map(|var| RangeVariable {
                name: var.name.clone(),
                definition: var.definition,
                columns: (var.columns.iter())
                    .filter(|col| !col.selector_only())
                    .map(|col| Column {
                        qualifiers: vec![var.name.clone()],
                        ..Self::column_info(col, vars, schema)
                    })
                    .collect(),
            })
            .collect()
    }

    /// The enclosing queries whose columns a subquery reads, innermost first: not those of a
    /// `MATCH_RECOGNIZE` clause, whose columns its subqueries can't read.
    fn readable_outers(&self) -> impl Iterator<Item = &expr::Outer> {
        (self.outers.iter().rev()).filter(|outer| outer.match_recognize.is_none())
    }

    /// The columns of the enclosing queries that a subquery reads, innermost first, and the
    /// parameters of the function whose body the pass plans, which its queries read.
    pub(crate) fn outer_columns(&self) -> Vec<Column> {
        let params = self.params.iter().map(|(name, arg)| Column {
            name: name.clone(),
            qualifiers: Vec::new(),
            definition: None,
            ty: match arg {
                Expr::Placeholder(placeholder) => {
                    (placeholder.field.as_ref()).map(|field| field.data_type().clone())
                }
                Expr::Cast(cast) => Some(cast.field.data_type().clone()),
                _ => None,
            },
            description: None,
        });
        let outer = self.readable_outers().flat_map(|outer| {
            (outer.columns.iter())
                .filter(|col| !col.selector_only())
                .map(|col| Self::column_info(col, &outer.vars, outer.schema.as_ref()))
        });
        outer.chain(params).collect()
    }

    /// The range variables of the enclosing queries that a subquery reads, innermost first.
    pub(crate) fn outer_range_variables(&self) -> Vec<RangeVariable> {
        self.readable_outers()
            .flat_map(|outer| Self::range_variables_info(&outer.vars, outer.schema.as_ref()))
            .collect()
    }

    /// The names of the pipe `WITH`s and the temporary tables in scope.
    pub(crate) fn queries_in_scope(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for with in self.with_names.iter().chain(&self.temp_tables) {
            if !names
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&with.name))
            {
                names.push(with.name.clone());
            }
        }
        names
    }

    /// Records the place `range` of the kind `kind`, where the pass plans expressions in
    /// `scope`, with the type of its value when the pass knows it.
    pub(crate) fn place(
        &mut self,
        range: TextRange,
        kind: model::PlaceKind,
        scope: &expr::Scope,
        expected: Option<datafusion::arrow::datatypes::DataType>,
    ) {
        use model::PlaceKind;
        let match_recognize = self.mr_frame().and_then(|frame| frame.clause.part());
        let expected = expected.or_else(|| {
            matches!(kind, PlaceKind::Filter | PlaceKind::Define)
                .then_some(datafusion::arrow::datatypes::DataType::Boolean)
        });
        self.model.places.push(model::Place {
            range,
            kind,
            // The body of a function reads its parameters as names, and a subquery the columns of
            // the queries around it.
            columns: !scope.columns.is_empty()
                || !self.params.is_empty()
                || !self.outers.is_empty(),
            aggregates: scope.aggregates,
            windows: scope.windows,
            match_recognize,
            expected,
        });
    }

    /// Records the place `range` that holds names of the input's columns only, as
    /// `CORRESPONDING BY (...)`, or a constant, which reads no columns.
    pub(crate) fn place_without_scope(&mut self, range: TextRange, kind: model::PlaceKind) {
        self.model.places.push(model::Place {
            range,
            kind,
            columns: kind == model::PlaceKind::ColumnList,
            aggregates: false,
            windows: false,
            match_recognize: None,
            expected: None,
        });
    }

    fn use_name(&mut self, range: TextRange, definition: Definition) {
        self.model.names.push(NameUse { range, definition });
    }
}

/// Script styles apply to the whole document, including charts before an import.
pub fn stylesheet_imports(root: &SyntaxNode) -> Vec<(String, TextRange)> {
    root.children()
        .filter_map(ast::ImportStylesheetStmt::cast)
        .filter_map(|s| {
            let literal = s.literal()?;
            Some((literal.string_value()?, literal.syntax().text_range()))
        })
        .collect()
}

impl Pass<'_> {
    fn finish_aliases(&mut self, root: &SyntaxNode) {
        self.aliases.record_names(root, &mut self.model);
        if self.diagnostics.len() < 2 {
            return;
        }
        // A cached failure points back to its declaration. Each reference still
        // needs to fail analysis, but show the author the error only once.
        let declarations: Vec<_> = root
            .children()
            .filter_map(ast::CreateTypeStmt::cast)
            .map(|decl| decl.range())
            .collect();
        let mut seen = std::collections::HashSet::new();
        self.diagnostics.retain(|d| {
            !declarations
                .iter()
                .any(|range| range.contains_range(d.range))
                || seen.insert((d.range, d.message.clone()))
        });
    }

    fn check_alias(&mut self, alias: &ast::CreateTypeStmt) {
        crate::data::description(alias.options().as_ref(), "a type", &mut self.diagnostics);
        if let Err(e) = self.aliases.validate(alias) {
            self.error(e.range, e.message);
        }
    }
}

/// Reorder statements in one scope (script or component body) into order-independent
/// planning stages while preserving relative source order for independent statements:
/// 1. Setup: imports, type aliases, data/external tables, components, selections
/// 2. Declarations & definitions: `DECLARE`, writable `CREATE STREAM (...)`, `CREATE FUNCTION`,
///    derived `CREATE STREAM AS`, `CREATE VIEW`, `CREATE TABLE` (topo-sorted together by
///    syntactic references while preserving original source order for independent statements)
/// 3. Reactive updates: `SET`, `INSERT INTO`
/// 4. Output queries: `Query`
fn reorder_scope_statements(stmts: &[ast::Stmt]) -> Vec<ast::Stmt> {
    use avenger_sql_syntax::ast::CreateStmt;
    let mut setup_other = Vec::new();
    let mut components = Vec::new();
    let mut selections = Vec::new();
    let mut defs = Vec::new();
    let mut updates = Vec::new();
    let mut queries = Vec::new();

    for stmt in stmts {
        match stmt {
            ast::Stmt::ImportStmt(_)
            | ast::Stmt::ImportStylesheetStmt(_)
            | ast::Stmt::CreateTypeStmt(_)
            | ast::Stmt::CreateSchemaStmt(_)
            | ast::Stmt::CreateExternalTableStmt(_)
            | ast::Stmt::LoadDataStmt(_)
            | ast::Stmt::AlterTableStmt(_)
            | ast::Stmt::AlterViewStmt(_)
            | ast::Stmt::CreateConstantStmt(_) => setup_other.push(stmt.clone()),
            ast::Stmt::CreateComponentStmt(_) => components.push(stmt.clone()),
            ast::Stmt::DeclareStmt(d) if crate::data::declares_selection(d) => {
                selections.push(stmt.clone())
            }
            ast::Stmt::DeclareStmt(_)
            | ast::Stmt::CreateStreamStmt(_)
            | ast::Stmt::CreateFunctionStmt(_)
            | ast::Stmt::CreateViewStmt(_)
            | ast::Stmt::CreateTableStmt(_) => defs.push(stmt.clone()),
            ast::Stmt::SetStmt(_) | ast::Stmt::InsertStmt(_) => updates.push(stmt.clone()),
            ast::Stmt::Query(_) => queries.push(stmt.clone()),
        }
    }

    // Topo-sort components by syntactic call references in their views.
    let components = topo_sort_stmts(
        components,
        |stmt| match stmt {
            ast::Stmt::CreateComponentStmt(c) => c
                .path()
                .and_then(|p| p.names())
                .map(|n| vec![n.join(".").to_ascii_lowercase()])
                .unwrap_or_default(),
            _ => Vec::new(),
        },
        |stmt| match stmt {
            ast::Stmt::CreateComponentStmt(c) => c
                .component_body()
                .map(|b| syntactic_path_refs(b.syntax()))
                .unwrap_or_default(),
            _ => Vec::new(),
        },
    );

    // Topo-sort declarations, writable streams, functions, derived streams, views, and tables
    // together so forward references work in any direction (e.g., functions reading temp tables,
    // tables/defaults calling functions, tables reading declared variables or streams).
    let defs = topo_sort_stmts(
        defs,
        |stmt| match stmt {
            ast::Stmt::DeclareStmt(d) => d
                .names()
                .filter_map(|n| n.text().map(|t| t.to_ascii_lowercase()))
                .collect(),
            ast::Stmt::CreateFunctionStmt(f) => f
                .name_path()
                .and_then(|p| p.names())
                .map(|n| vec![n.join(".").to_ascii_lowercase()])
                .unwrap_or_default(),
            ast::Stmt::CreateStreamStmt(s) => s
                .path()
                .and_then(|p| p.names())
                .map(|n| vec![n.join(".").to_ascii_lowercase()])
                .unwrap_or_default(),
            ast::Stmt::CreateViewStmt(v) => v
                .name_path()
                .and_then(|p| p.names())
                .map(|n| vec![n.join(".").to_ascii_lowercase()])
                .unwrap_or_default(),
            ast::Stmt::CreateTableStmt(t) => t
                .name_path()
                .and_then(|p| p.names())
                .map(|n| vec![n.join(".").to_ascii_lowercase()])
                .unwrap_or_default(),
            _ => Vec::new(),
        },
        |stmt| match stmt {
            ast::Stmt::DeclareStmt(d) => d
                .expr()
                .map(|e| syntactic_path_refs(e.syntax()))
                .unwrap_or_default(),
            ast::Stmt::CreateFunctionStmt(f) => f
                .function_body()
                .map(|b| {
                    let mut refs = syntactic_path_refs(b.syntax());
                    refs.extend(syntactic_relation_refs(b.syntax()));
                    refs
                })
                .unwrap_or_default(),
            ast::Stmt::CreateStreamStmt(s) => s
                .query()
                .map(|q| {
                    let mut refs = syntactic_path_refs(q.syntax());
                    refs.extend(syntactic_relation_refs(q.syntax()));
                    refs
                })
                .unwrap_or_default(),
            ast::Stmt::CreateViewStmt(v) => v
                .query()
                .map(|q| {
                    let mut refs = syntactic_path_refs(q.syntax());
                    refs.extend(syntactic_relation_refs(q.syntax()));
                    refs
                })
                .unwrap_or_default(),
            ast::Stmt::CreateTableStmt(t) => t
                .query()
                .map(|q| {
                    let mut refs = syntactic_path_refs(q.syntax());
                    refs.extend(syntactic_relation_refs(q.syntax()));
                    refs
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        },
    );

    let mut out = Vec::with_capacity(stmts.len());
    out.extend(setup_other);
    out.extend(components);
    out.extend(selections);
    out.extend(defs);
    out.extend(updates);
    out.extend(queries);
    out
}

/// Reorder contiguous `Entry::Body(instance, stmt)` runs using `reorder_scope_statements`.
fn reorder_body_entries(entries: &mut [component::Entry]) {
    let mut i = 0;
    while i < entries.len() {
        let component::Entry::Body(inst, _) = entries[i] else {
            i += 1;
            continue;
        };
        let start = i;
        while i < entries.len()
            && matches!(entries[i], component::Entry::Body(other, _) if other == inst)
        {
            i += 1;
        }
        let body_stmts: Vec<ast::Stmt> = entries[start..i]
            .iter()
            .filter_map(|e| e.statement().cloned())
            .collect();
        let ordered = reorder_scope_statements(&body_stmts);
        for (slot, stmt) in entries[start..i].iter_mut().zip(ordered) {
            *slot = component::Entry::Body(inst, stmt);
        }
    }
}

fn syntactic_path_refs(node: &SyntaxNode) -> Vec<String> {
    node.descendants()
        .filter_map(ast::Path::cast)
        .filter_map(|p| {
            let names = p.names()?;
            if names.len() >= 3
                && names[0].eq_ignore_ascii_case("avenger")
                && names[1].eq_ignore_ascii_case("previous")
            {
                return None;
            }
            Some(names[0].to_ascii_lowercase())
        })
        .collect()
}

fn syntactic_relation_refs(node: &SyntaxNode) -> Vec<String> {
    node.descendants()
        .filter_map(ast::Path::cast)
        .filter_map(|p| {
            let names = p.names()?;
            if names.len() >= 3
                && names[0].eq_ignore_ascii_case("avenger")
                && names[1].eq_ignore_ascii_case("previous")
            {
                return None;
            }
            Some(names.join(".").to_ascii_lowercase())
        })
        .collect()
}

/// Stable topological sort (Kahn with min-heap on original index) over a slice of statements.
/// Cycles stay in original order so semantic analysis reports them accurately.
fn topo_sort_stmts(
    stmts: Vec<ast::Stmt>,
    defines: impl Fn(&ast::Stmt) -> Vec<String>,
    reads: impl Fn(&ast::Stmt) -> Vec<String>,
) -> Vec<ast::Stmt> {
    use std::{
        cmp::Reverse,
        collections::{BTreeSet, BinaryHeap, HashMap},
    };
    let n = stmts.len();
    if n <= 1 {
        return stmts;
    }
    let mut def_map: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, stmt) in stmts.iter().enumerate() {
        for name in defines(stmt) {
            def_map.entry(name).or_default().push(i);
        }
    }
    let mut deps: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, stmt) in stmts.iter().enumerate() {
        for r in reads(stmt) {
            if let Some(producers) = def_map.get(&r) {
                for &producer in producers {
                    if producer != i && deps[i].insert(producer) {
                        dependents[producer].push(i);
                    }
                }
            }
        }
    }
    let mut indegree: Vec<usize> = deps.iter().map(BTreeSet::len).collect();
    let mut ready: BinaryHeap<Reverse<usize>> = BinaryHeap::new();
    for (i, &deg) in indegree.iter().enumerate() {
        if deg == 0 {
            ready.push(Reverse(i));
        }
    }
    let mut order = Vec::with_capacity(n);
    while let Some(Reverse(i)) = ready.pop() {
        order.push(i);
        for &next in &dependents[i] {
            indegree[next] -= 1;
            if indegree[next] == 0 {
                ready.push(Reverse(next));
            }
        }
    }
    if order.len() < n {
        for (i, &deg) in indegree.iter().enumerate() {
            if deg > 0 {
                order.push(i);
            }
        }
    }
    let mut slots: Vec<Option<ast::Stmt>> = stmts.into_iter().map(Some).collect();
    order.into_iter().filter_map(|i| slots[i].take()).collect()
}
