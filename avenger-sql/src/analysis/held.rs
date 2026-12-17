//! Plans scan stand-ins for materialized tables and events. A one-shot
//! query substitutes the initial rows. A live graph replaces each stand-in
//! with a provider that it updates on input changes or timer ticks.
//! Only timed tables expose previous rows.

use std::sync::Arc;

use datafusion::{
    arrow::datatypes::SchemaRef,
    catalog::{Session, TableProvider},
    common::{
        plan_err,
        tree_node::{Transformed, TreeNodeRecursion},
        Result,
    },
    datasource::{provider_as_source, source_as_provider},
    logical_expr::{Expr, LogicalPlan, TableScan, TableType},
    physical_plan::{empty::EmptyExec, ExecutionPlan},
};

/// The schema `avenger` and its name `previous`: `avenger.previous.name` is the rows of the
/// temporary table `name` with a schedule, or the value of the variable `name` with a schedule,
/// as the latest tick began.
pub const PREVIOUS: [&str; 2] = ["avenger", "previous"];

/// The path of the built-in table of the events since the last tick of the statement with a
/// schedule that reads it, with the columns of [`super::EVENTS`].
pub const NEW_EVENTS: [&str; 2] = ["avenger", "new_events"];

/// Which rows of a materialized table a read takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tick {
    /// The rows that the table holds, which its plain name reads.
    Now,
    /// The rows that the table held when the latest tick began, which `avenger.previous` reads.
    Previous,
}

/// The stand-in of the rows of a materialized table in the plans of an analysis:
/// the name of the table, which rows the read takes, and the columns of the table.
///
/// A scan of the rows of the tick before gives no row, as before the first tick. A scan of the
/// rows of now is an error, since a host computes them before a plan reads them.
#[derive(Clone, Debug)]
pub struct ScheduledRows {
    name: String,
    tick: Tick,
    schema: SchemaRef,
}

impl ScheduledRows {
    pub(crate) fn new(name: String, tick: Tick, schema: SchemaRef) -> Self {
        Self { name, tick, schema }
    }

    /// The name of the table, as its statement writes it.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn tick(&self) -> Tick {
        self.tick
    }
}

#[async_trait::async_trait]
impl TableProvider for ScheduledRows {
    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn table_type(&self) -> TableType {
        TableType::Temporary
    }

    async fn scan(
        &self,
        _state: &dyn Session,
        projection: Option<&Vec<usize>>,
        _filters: &[Expr],
        _limit: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        match self.tick {
            Tick::Previous => {
                let schema = match projection {
                    Some(projection) => Arc::new(self.schema.project(projection)?),
                    None => self.schema.clone(),
                };
                Ok(Arc::new(EmptyExec::new(schema)))
            }
            Tick::Now => plan_err!(
                "the query needs the rows of `{}` before it can run",
                self.name
            ),
        }
    }
}

/// The stand-in of [`NEW_EVENTS`] in the plan of a statement with a schedule: a scan of it
/// reads the table `log` of every event so far, as the first tick of the statement does.
#[derive(Clone, Debug)]
pub struct NewEvents {
    log: Arc<dyn TableProvider>,
    pub stream: Option<Arc<avenger_streaming::declaration::Stream>>,
}

impl NewEvents {
    pub(crate) fn new(log: Arc<dyn TableProvider>) -> Self {
        Self { log, stream: None }
    }
    pub(crate) fn derived(stream: Arc<avenger_streaming::declaration::Stream>) -> Self {
        Self {
            log: Arc::new(datafusion::datasource::empty::EmptyTable::new(
                stream.schema.clone(),
            )),
            stream: Some(stream),
        }
    }
}

#[async_trait::async_trait]
impl TableProvider for NewEvents {
    fn schema(&self) -> SchemaRef {
        self.log.schema()
    }

    fn table_type(&self) -> TableType {
        self.log.table_type()
    }

    async fn scan(
        &self,
        state: &dyn Session,
        projection: Option<&Vec<usize>>,
        filters: &[Expr],
        limit: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        self.log.scan(state, projection, filters, limit).await
    }
}

/// A stand-in that a plan of an analysis scans.
#[derive(Clone, Copy, Debug)]
pub enum Held<'a> {
    Rows(&'a ScheduledRows),
    NewEvents(&'a NewEvents),
}

/// The stand-in that `provider` is.
fn held(provider: &Arc<dyn TableProvider>) -> Option<Held<'_>> {
    if let Some(rows) = provider.downcast_ref::<ScheduledRows>() {
        return Some(Held::Rows(rows));
    }
    provider.downcast_ref::<NewEvents>().map(Held::NewEvents)
}

/// `plan` with the table that `with` gives in place of each stand-in that it scans, in its
/// subqueries too. A stand-in for which `with` gives none stays. A table of other columns than
/// its stand-in's is an error.
pub fn replace_held(
    plan: &LogicalPlan,
    mut with: impl FnMut(Held<'_>) -> Option<Arc<dyn TableProvider>>,
) -> Result<LogicalPlan> {
    let replaced = plan.clone().transform_down_with_subqueries(|node| {
        let LogicalPlan::TableScan(scan) = &node else {
            return Ok(Transformed::no(node));
        };
        let Ok(provider) = source_as_provider(&scan.source) else {
            return Ok(Transformed::no(node));
        };
        let Some(table) = held(&provider).and_then(&mut with) else {
            return Ok(Transformed::no(node));
        };
        // The parents of the scan keep the schema of the stand-in.
        let (wanted, found) = (provider.schema(), table.schema());
        let fits = wanted.fields().len() == found.fields().len()
            && (wanted.fields().iter().zip(found.fields())).all(|(wanted, found)| {
                wanted.name() == found.name() && wanted.data_type() == found.data_type()
            });
        if !fits {
            return plan_err!(
                "the table in place of {} has the columns {found}, and not {wanted}",
                scan.table_name
            );
        }
        let LogicalPlan::TableScan(scan) = node else {
            unreachable!("the node is a scan")
        };
        Ok(Transformed::yes(LogicalPlan::TableScan(TableScan {
            source: provider_as_source(table),
            ..scan
        })))
    })?;
    Ok(replaced.data)
}

/// The materialized tables whose rows `plan` scans, in its subqueries too, each with the
/// rows that the read takes, in order and once each.
pub fn scheduled_reads(plan: &LogicalPlan) -> Vec<(String, Tick)> {
    let mut reads = std::collections::BTreeSet::new();
    each_held(plan, |held| {
        if let Held::Rows(rows) = held {
            reads.insert((rows.name.clone(), rows.tick));
        }
    });
    reads.into_iter().collect()
}

/// Whether `plan` scans [`NEW_EVENTS`], in its subqueries too.
pub fn reads_new_events(plan: &LogicalPlan) -> bool {
    let mut reads = false;
    each_held(plan, |held| reads |= matches!(held, Held::NewEvents(_)));
    reads
}

/// Calls `visit` with each stand-in that `plan` scans, in its subqueries too.
fn each_held(plan: &LogicalPlan, mut visit: impl FnMut(Held<'_>)) {
    plan.apply_with_subqueries(|node| {
        if let LogicalPlan::TableScan(scan) = node {
            if let Ok(provider) = source_as_provider(&scan.source) {
                if let Some(held) = held(&provider) {
                    visit(held);
                }
            }
        }
        Ok(TreeNodeRecursion::Continue)
    })
    .expect("the walk does not fail");
}

/// The resolved declaration for a derived unread scan. All the scans of a
/// statement share one cursor, including scans inside subqueries.
pub fn stream_of(plan: &LogicalPlan) -> Option<Arc<avenger_streaming::declaration::Stream>> {
    let mut source = None;
    each_held(plan, |held| {
        if let Held::NewEvents(reader) = held {
            source = reader.stream.clone();
        }
    });
    source
}
