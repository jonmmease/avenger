//! How each read of the built-in table of events, [`super::EVENTS`], runs while a host keeps the
//! script open: the outcome of each read, and a warning for each cause for which a query of the
//! events does not run incrementally, or runs incrementally at a cost that grows.
//!
//! avenger-streaming decides, as it does for the graph that runs the plans: `split` gives the
//! fronts of a plan or the reasons for which it has none, and `hazards` gives the costs of a
//! plan that splits. The analysis gives each of them a place in the text: the pipe operator
//! whose plan first holds the node of the cause, or the read.

use std::collections::{HashMap, HashSet};

use avenger_datafusion_shared::{cheap, SharedNode};
use avenger_sql_syntax::TextRange;
use avenger_streaming::{
    split::{Front, Split},
    Class, Hazard, HazardKind, Param, Reason,
};
use datafusion::{
    common::{tree_node::TreeNodeRecursion, TableReference},
    logical_expr::{Expr, LogicalPlan, TableScan},
};

use super::{
    scheduled_reads, selection, Diagnostic, DiagnosticCode, Every, Pass, Statement, StatementPlan,
    WidgetVariable,
};

/// How a read of the table of events runs at each frame of events, from the best to the worst.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EventOutcome {
    /// The read has a front, and the analysis found no cost that grows.
    Fast,
    /// The read has a front, and a cost that the analysis names grows with the session, or a
    /// frame pays it again.
    Grows,
    /// The query of the read has no split, so each frame reads every event again.
    Batch,
}

impl EventOutcome {
    /// The name of the outcome, which does not change between versions.
    pub fn name(self) -> &'static str {
        match self {
            EventOutcome::Fast => "fast",
            EventOutcome::Grows => "grows",
            EventOutcome::Batch => "batch",
        }
    }
}

/// The front that reduces the rows of a read of the events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventFront {
    /// An `AGGREGATE`, with the names of its group keys.
    Aggregate {
        keys: Vec<String>,
    },
    Distinct,
    /// An `ORDER BY ... LIMIT`.
    Limit,
    /// A `MATCH_RECOGNIZE`, which keeps only the latest matches for a rest that starts with an
    /// `ORDER BY ... LIMIT`, and every match otherwise.
    MatchRecognize {
        latest: bool,
    },
}

impl EventFront {
    /// The name of the kind of the front, which does not change between versions.
    pub fn name(&self) -> &'static str {
        match self {
            EventFront::Aggregate { .. } => "aggregate",
            EventFront::Distinct => "distinct",
            EventFront::Limit => "limit",
            EventFront::MatchRecognize { .. } => "match-recognize",
        }
    }

    fn text(&self) -> String {
        match self {
            EventFront::Aggregate { keys } if keys.is_empty() => "AGGREGATE front".to_string(),
            EventFront::Aggregate { keys } => format!("AGGREGATE front by {}", keys.join(", ")),
            EventFront::Distinct => "DISTINCT front".to_string(),
            EventFront::Limit => "ORDER BY ... LIMIT front".to_string(),
            EventFront::MatchRecognize { latest: true } => {
                "MATCH_RECOGNIZE front, the rest keeps the latest match".to_string()
            }
            EventFront::MatchRecognize { latest: false } => {
                "MATCH_RECOGNIZE front, keeps every match".to_string()
            }
        }
    }
}

/// What a cause of an outcome is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventCauseClass {
    /// A reason for `batch`: the result holds a row for each event, so no front bounds it.
    Grows,
    /// A reason for `batch`: a shape that does not run incrementally today.
    Unsupported,
    /// A cost of a read that splits.
    Hazard,
}

impl EventCauseClass {
    /// The name of the class, which does not change between versions.
    pub fn name(self) -> &'static str {
        match self {
            EventCauseClass::Grows => "grows",
            EventCauseClass::Unsupported => "unsupported",
            EventCauseClass::Hazard => "hazard",
        }
    }
}

/// A cause of the outcome of a read that is not `fast`, which a warning of the analysis states.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventCause {
    /// The kind of the cause, as the code of its warning holds it.
    pub code: &'static str,
    pub class: EventCauseClass,
    /// The place of its warning: the pipe operator that causes it, or a read.
    pub range: TextRange,
    pub message: String,
    pub help: String,
    /// The cost in a few words, for a hazard.
    summary: &'static str,
}

/// A read of the table of events, with how it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventRead {
    /// The range of the read, or of the call that plans it, for a read in a body.
    pub range: TextRange,
    /// The prefix of the messages of a read in a body, as `In counter: `, and none otherwise.
    pub prefix: String,
    /// The worst outcome of the plans that hold the read.
    pub outcome: EventOutcome,
    /// The front of the read, or `None` for a read that is `batch`. A `MATCH_RECOGNIZE` front
    /// of a read in several plans keeps the latest matches when it does so in each plan.
    pub front: Option<EventFront>,
    /// The variables that the stages and the front of the read read, in any of its plans.
    pub variables: Vec<String>,
    /// The variables among them that the read reads only as a lower bound of `seq` or of a
    /// timestamp of the events, in each of its plans that reads them.
    pub bounds: Vec<String>,
    /// The reasons of a `batch` read, also those of another read of its query, and the hazards
    /// of a read that `grows`.
    pub causes: Vec<EventCause>,
}

impl EventRead {
    /// The read in one line: its outcome, then the prefix of a read in a body, then its front
    /// and what the analysis found, or the causes with their places, which `place` writes, as
    /// `2:4`.
    pub fn line(&self, place: impl Fn(TextRange) -> String) -> String {
        self.text(Some(&place))
    }

    /// The line of the read without the places of its causes, as `batch: window`, for a host
    /// that shows it at the read.
    pub fn summary(&self) -> String {
        self.text(None)
    }

    fn text(&self, place: Option<&dyn Fn(TextRange) -> String>) -> String {
        let front = (self.front.as_ref()).map_or_else(String::new, EventFront::text);
        let reads = |bound: bool| {
            let names: Vec<String> = (self.variables.iter())
                .filter(|name| self.bounds.contains(name) == bound)
                .map(|name| format!("`{name}`"))
                .collect();
            match names.len() {
                0 => String::new(),
                1 if bound => format!(", reads {} as a bound", names[0]),
                _ if bound => format!(", reads {} as bounds", names.join(" and ")),
                _ => format!(", reads {}", names.join(" and ")),
            }
        };
        let reads = format!("{}{}", reads(false), reads(true));
        let what = match self.outcome {
            EventOutcome::Fast => format!("{front}{reads}"),
            EventOutcome::Grows => {
                let mut costs: Vec<&str> = Vec::new();
                for cause in &self.causes {
                    if !costs.contains(&cause.summary) {
                        costs.push(cause.summary);
                    }
                }
                format!("{front}{reads}, {}", costs.join(", "))
            }
            EventOutcome::Batch => {
                let causes: Vec<String> = (self.causes.iter())
                    .map(|cause| match place {
                        Some(place) => format!("{} at {}", cause.code, place(cause.range)),
                        None => cause.code.to_string(),
                    })
                    .collect();
                causes.join(", ")
            }
        };
        format!("{}: {}{what}", self.outcome.name(), self.prefix)
    }
}

/// A read of the events of the pass: the name of its scan, its range, and its prefix.
type Read = (TableReference, TextRange, String);

impl Pass<'_> {
    /// Gives each read of the events its outcome, and a warning for each reason for which a
    /// query of the events has no split and for each hazard of a query that has one, at the
    /// pipe operator that causes it or at the read. Each plan of a statement can read the
    /// events: a query, a value, the rows of a table with a schedule, and an option of a
    /// schedule.
    ///
    /// The split takes what the placeholder of each variable holds where the statements have
    /// come to, as a graph of the script's charts binds it. `widgets` holds the variables that
    /// the widgets of the script set, whose values change when a reader moves a widget. The
    /// value of a statement with a schedule, and of a `SET` that reads the events, the rows of a
    /// table with a schedule, or such a value, changes with the frames. The value of a statement
    /// with a schedule of each frame, and of a `SET` that reads such a value, changes at every
    /// frame. Every other variable that reads no value of a widget is a constant, which the
    /// plan that runs holds as a literal. The state of a selection is no scalar value.
    pub(super) fn check_event_queries(
        &mut self,
        statements: &[Statement],
        widgets: &[WidgetVariable],
    ) -> Vec<EventRead> {
        let Some(events) = self.events.clone() else {
            return Vec::new();
        };
        let key = |id: &str| id.trim_start_matches('$').to_string();
        let mut kinds: HashMap<String, Param> = HashMap::new();
        let mut table_schedules: HashMap<String, Param> = HashMap::new();
        let mut warned = HashSet::new();
        let mut outcomes: Vec<EventRead> = Vec::new();
        for statement in statements {
            // The plans of a statement with a schedule read the values that a graph holds of
            // its variables, their own among them.
            if let StatementPlan::Variable {
                every: Some(every), ..
            } = &statement.plan
            {
                for other in statements.iter().filter(|s| s.index == statement.index) {
                    if let StatementPlan::Variable { name, id, .. } = &other.plan {
                        let kind = scheduled(every);
                        kinds.insert(key(id), kind);
                        kinds.insert(super::previous_placeholder(name), kind);
                    }
                }
            }
            if let StatementPlan::Table { name, every, .. } = &statement.plan {
                table_schedules.insert(name.clone(), scheduled(every));
            }
            let param = |name: &str| match kinds.get(name) {
                Some(kind) => *kind,
                None if selection::is_placeholder(name) => Param::State,
                None => Param::Value,
            };
            for plan in statement.plan.plans() {
                if !avenger_streaming::reads_events(plan, &events) {
                    continue;
                }
                let reads: Vec<Read> = {
                    let scans = scans(plan);
                    let reads = self.event_reads.iter();
                    reads
                        .filter(|read| scans.contains(&read.0))
                        .cloned()
                        .collect()
                };
                let found = match avenger_streaming::split(plan, &events, &param) {
                    Err(reasons) => self.batch_reads(&reads, &reasons),
                    Ok(split) => {
                        let mut hazards = avenger_streaming::hazards(&split, &param);
                        hazards.retain(|hazard| !inlined_shared(hazard));
                        self.split_reads(&reads, &split, &hazards)
                    }
                };
                for read in found {
                    for cause in &read.causes {
                        let warning = (cause.range, cause.message.clone());
                        if warned.insert(warning) {
                            let mut diagnostic = Diagnostic::new(cause.range, &cause.message);
                            diagnostic.help(&cause.help);
                            diagnostic.code = Some(DiagnosticCode::Events(cause.code));
                            self.warnings.push(diagnostic);
                        }
                    }
                    merge(&mut outcomes, read);
                }
            }
            let StatementPlan::Variable {
                name,
                id,
                plan,
                every,
                default,
                ..
            } = &statement.plan
            else {
                continue;
            };
            let widget = widgets.iter().any(|widget| widget.name == *name);
            // The kind of the value of a `SET` without a schedule, by what its plan reads.
            let read = || {
                let reads = crate::bake::variable_placeholders(plan);
                let reads: Vec<Param> = reads.iter().map(|name| param(name)).collect();
                let tables = scheduled_reads(plan);
                let table_each_frame = tables
                    .iter()
                    .any(|(name, _)| table_schedules.get(name) == Some(&Param::EachFrame));
                let each_frame = reads.contains(&Param::EachFrame) || table_each_frame;
                let frames = avenger_streaming::reads_events(plan, &events)
                    || !tables.is_empty()
                    || reads.contains(&Param::Frame);
                match (each_frame, frames) {
                    (true, _) => Param::EachFrame,
                    (false, true) => Param::Frame,
                    (false, false) if reads.contains(&Param::Value) => Param::Value,
                    (false, false) => Param::Constant,
                }
            };
            let kind = match (widget, *default, every) {
                (true, ..) => Param::Value,
                (false, true, _) => Param::Constant,
                (false, false, Some(every)) => scheduled(every),
                (false, false, None) => read(),
            };
            kinds.insert(key(id), kind);
            if every.is_some() {
                kinds.insert(super::previous_placeholder(name), kind);
            }
        }
        outcomes.sort_by_key(|read| read.range.start());
        outcomes
    }

    /// The reads `reads` of a plan without a split, each with the reasons that concern it, or
    /// with every reason of the plan when another read causes them all.
    fn batch_reads(&self, reads: &[Read], reasons: &[Reason]) -> Vec<EventRead> {
        // Each reason with the names of the scans that it concerns, at each of its places.
        let mut causes: Vec<(Option<Vec<TableReference>>, String, EventCause)> = Vec::new();
        for reason in reasons {
            let class = match reason.kind.class() {
                Class::Grows => EventCauseClass::Grows,
                Class::Unsupported => EventCauseClass::Unsupported,
            };
            let concerns = match (&reason.node, &reason.read) {
                (Some(node), _) => Some(scans(node)),
                (None, Some(read)) => Some(vec![read.clone()]),
                (None, None) => None,
            };
            let under = |read: &&Read| match &concerns {
                Some(names) => names.contains(&read.0),
                None => true,
            };
            let operator = (reason.node.as_ref()).and_then(|node| self.operator_of(node));
            let places: Vec<(TextRange, String)> = match operator {
                Some(place) => vec![place],
                None => {
                    let places = reads.iter().filter(under);
                    places
                        .map(|(_, range, prefix)| (*range, prefix.clone()))
                        .collect()
                }
            };
            for (range, prefix) in places {
                let cause = EventCause {
                    code: reason.kind.code(),
                    class,
                    range,
                    message: format!("{prefix}{}", display_names(&reason.message)),
                    help: reason.kind.help().to_string(),
                    summary: "",
                };
                causes.push((concerns.clone(), prefix, cause));
            }
        }
        let read = |(name, range, prefix): &Read| {
            // A cause at a read stands at each read under its node, so a read takes the cause
            // of its own place.
            let own =
                |(concerns, at, cause): &&(Option<Vec<TableReference>>, String, EventCause)| {
                    let concerned = (concerns.as_ref()).is_none_or(|names| names.contains(name));
                    let elsewhere = reads.iter().any(|other| {
                        other.1 == cause.range
                            && other.2 == *at
                            && (other.1, &other.2) != (*range, prefix)
                    });
                    concerned && !elsewhere
                };
            let mut found: Vec<EventCause> = (causes.iter().filter(own))
                .map(|(_, _, cause)| cause.clone())
                .collect();
            if found.is_empty() {
                found = causes.iter().map(|(_, _, cause)| cause.clone()).collect();
            }
            found.dedup();
            EventRead {
                range: *range,
                prefix: prefix.clone(),
                outcome: EventOutcome::Batch,
                front: None,
                variables: Vec::new(),
                bounds: Vec::new(),
                causes: found,
            }
        };
        reads.iter().map(read).collect()
    }

    /// The reads `reads` of a plan with the split `split`, each with its front and with the
    /// hazards `hazards` of its front.
    fn split_reads(&self, reads: &[Read], split: &Split, hazards: &[Hazard]) -> Vec<EventRead> {
        let read = |(name, range, prefix): &Read| {
            let front = (split.fronts.iter()).find(|front| front.scan.table_name == *name);
            let causes: Vec<EventCause> = (hazards.iter())
                .filter(|hazard| hazard.read == *name)
                .map(|hazard| {
                    let operator = (hazard.node.as_ref()).and_then(|node| self.operator_of(node));
                    let (at, prefix) = operator.unwrap_or((*range, prefix.clone()));
                    EventCause {
                        code: hazard.kind.code(),
                        class: EventCauseClass::Hazard,
                        range: at,
                        message: format!("{prefix}{}", display_names(&hazard.message)),
                        help: hazard.kind.help().to_string(),
                        summary: hazard.kind.summary(),
                    }
                })
                .collect();
            EventRead {
                range: *range,
                prefix: prefix.clone(),
                outcome: match causes.is_empty() {
                    true => EventOutcome::Fast,
                    false => EventOutcome::Grows,
                },
                front: front.map(|front| match &front.front {
                    Front::Aggregate { aggregates, .. } if aggregates.is_empty() => {
                        EventFront::Distinct
                    }
                    Front::Aggregate { groups, .. } => EventFront::Aggregate {
                        keys: groups.iter().map(key_name).collect(),
                    },
                    Front::Limit { .. } => EventFront::Limit,
                    Front::MatchRecognize(_) => EventFront::MatchRecognize {
                        latest: front.latest.is_some(),
                    },
                }),
                variables: front.map_or_else(Vec::new, |front| {
                    let mut read_names = front.reads();
                    if let Some(latest) = &front.latest {
                        read_names.extend(latest.reads());
                    }
                    let mut names: Vec<String> = Vec::new();
                    for name in read_names.iter().map(|name| display_name(name)) {
                        if !names.contains(&name) {
                            names.push(name);
                        }
                    }
                    names
                }),
                bounds: front.map_or_else(Vec::new, |front| {
                    // A variable can have several placeholders in one plan.
                    let bounds = front.lower_bound_reads();
                    let latest_reads = front
                        .latest
                        .as_ref()
                        .map(|latest| latest.reads())
                        .unwrap_or_default();
                    let mut reads = front.reads();
                    reads.extend(latest_reads.iter().cloned());
                    let mut names: Vec<String> = Vec::new();
                    for name in bounds.iter().map(|id| display_name(id)) {
                        let mut ids = reads.iter().filter(|id| display_name(id) == name);
                        if ids.all(|id| bounds.contains(id) && !latest_reads.contains(id))
                            && !names.contains(&name)
                        {
                            names.push(name);
                        }
                    }
                    names
                }),
                causes,
            }
        };
        reads.iter().map(read).collect()
    }

    /// The place of the pipe operator that first gave a plan with the node `node`, and the
    /// prefix of its messages: the operator that wrote the node, or the call of the body that
    /// holds it. `None` for a node that no operator of the script's text wrote alone, as the
    /// aggregate of a lifted call.
    fn operator_of(&self, node: &LogicalPlan) -> Option<(TextRange, String)> {
        let holds = |plan: &LogicalPlan| {
            let mut found = false;
            let _ = plan.apply_with_subqueries(|other| {
                found |= other == node;
                Ok(match found {
                    true => TreeNodeRecursion::Stop,
                    false => TreeNodeRecursion::Continue,
                })
            });
            found
        };
        (self.event_operators.iter())
            .find(|(_, _, plan)| holds(plan))
            .map(|(range, prefix, _)| (*range, prefix.clone()))
    }
}

/// Whether the hazard is a shared input of the rest that the optimizer computes again in place
/// of sharing it, so the plan that runs holds none.
fn inlined_shared(hazard: &Hazard) -> bool {
    if hazard.kind != HazardKind::RestPlansEachFrame {
        return false;
    }
    let Some(LogicalPlan::Extension(extension)) = &hazard.rest else {
        return false;
    };
    (extension.node.as_any().downcast_ref::<SharedNode>())
        .is_some_and(|shared| cheap_inlined(&shared.input))
}

/// Whether `plan` is cheap to compute again after bottom-up inlining of nested cheap
/// [`SharedNode`]s, matching `InlineCheapShared`.
fn cheap_inlined(plan: &LogicalPlan) -> bool {
    if plan.expressions().iter().any(Expr::is_volatile) {
        return false;
    }
    match plan {
        LogicalPlan::Projection(_) | LogicalPlan::Filter(_) | LogicalPlan::SubqueryAlias(_) => {
            cheap_inlined(plan.inputs()[0])
        }
        LogicalPlan::Extension(extension) => (extension.node.as_any().downcast_ref::<SharedNode>())
            .is_some_and(|shared| cheap_inlined(&shared.input)),
        _ => cheap(plan).unwrap_or(false),
    }
}

/// The names of the scans of `plan`, in its subqueries too.
fn scans(plan: &LogicalPlan) -> Vec<TableReference> {
    let mut scans = Vec::new();
    let _ = plan.apply_with_subqueries(|node| {
        if let LogicalPlan::TableScan(TableScan { table_name, .. }) = node {
            scans.push(table_name.clone());
        }
        Ok(TreeNodeRecursion::Continue)
    });
    scans
}

/// What the variable of a statement with the schedule `every` holds: a value that changes at
/// every frame, or at the frames where a period ends.
fn scheduled(every: &Every) -> Param {
    match every {
        Every::Frame => Param::EachFrame,
        Every::Millis(_) | Every::Plan(_) => Param::Frame,
    }
}

/// Adds `read` to `outcomes`, or gives the entry of its place the worse of the two outcomes,
/// with its front, and the causes of both.
fn merge(outcomes: &mut Vec<EventRead>, read: EventRead) {
    let known = (outcomes.iter_mut())
        .find(|known| known.range == read.range && known.prefix == read.prefix);
    let Some(known) = known else {
        outcomes.push(read);
        return;
    };
    let other = match read.outcome > known.outcome {
        true => std::mem::replace(known, read),
        false => read,
    };
    // A front keeps only the latest matches when it does so in each plan of the read.
    if let (
        Some(EventFront::MatchRecognize { latest }),
        Some(EventFront::MatchRecognize { latest: false }),
    ) = (&mut known.front, &other.front)
    {
        *latest = false;
    }
    if known.outcome != EventOutcome::Batch {
        // A variable is a bound of the read when it is one in each plan that reads it.
        known
            .bounds
            .retain(|name| !other.variables.contains(name) || other.bounds.contains(name));
        for name in other.bounds {
            if !known.variables.contains(&name) {
                known.bounds.push(name);
            }
        }
        for name in other.variables {
            if !known.variables.contains(&name) {
                known.variables.push(name);
            }
        }
    } else {
        known.bounds.clear();
        known.variables.clear();
    }
    for cause in other.causes {
        if known.outcome == EventOutcome::Batch && cause.class == EventCauseClass::Hazard {
            continue;
        }
        if !known.causes.contains(&cause) {
            known.causes.push(cause);
        }
    }
}

/// The name of a group key of a front: its alias, its column, or its text.
fn key_name(key: &Expr) -> String {
    match key {
        Expr::Alias(alias) => alias.name.clone(),
        Expr::Column(column) => column.name.clone(),
        other => other.schema_name().to_string(),
    }
}

/// The name of the variable or of the selection of the placeholder `id`, without `$`, as the
/// script writes it.
fn display_name(id: &str) -> String {
    super::script::placeholder_variable(id)
        .or_else(|| selection::placeholder_name(id))
        .unwrap_or(id)
        .to_string()
}

/// `message` with each placeholder that it names, as `` `$__var_n` ``, as the name that the
/// script writes, as `` `n` ``.
fn display_names(message: &str) -> String {
    let mut out = String::new();
    let mut rest = message;
    while let Some(at) = rest.find("`$") {
        let (before, after) = rest.split_at(at);
        out.push_str(before);
        let after = &after[2..];
        let end = after.find('`').unwrap_or(after.len());
        out.push('`');
        out.push_str(&display_name(&after[..end]));
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}
