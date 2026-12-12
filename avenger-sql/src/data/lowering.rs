//! Lower script file statements to local providers.

use std::sync::Arc;

use datafusion::{
    arrow::{array::RecordBatch, datatypes::SchemaRef},
    catalog::TableProvider,
    common::{
        tree_node::{Transformed, TreeNodeRecursion},
        Column, Result,
    },
    datasource::{provider_as_source, source_as_provider, MemTable, ViewTable},
    logical_expr::{cast, Expr, LogicalPlan, TableScan},
    prelude::SessionContext,
};

use super::{Definition, DefinitionKind, Files, ScriptTable};
use crate::catalog::Catalog;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoweringError {
    /// The index of the definition in the supplied file definitions.
    pub definition: usize,
    pub message: String,
}

/// The tables of the definitions of a chart script's own tables of files, as
/// [`Analysis::file_tables`] gives them, which the script's plans read in place of their
/// placeholders. They register in no session, so no other script reads them.
#[derive(Clone, Debug, Default)]
pub struct ScriptTables {
    /// The table of each definition, as the reads after it see it.
    tables: Vec<Option<Arc<dyn TableProvider>>>,
    /// The schema of each definition, which the scans of its placeholder keep.
    schemas: Vec<Option<SchemaRef>>,
    /// The rows of each definition that keeps rows, a `LOAD DATA` or a `CREATE TABLE ... AS`,
    /// with the rows of the loads before it for an append.
    rows: Vec<Option<Vec<Vec<RecordBatch>>>>,
}

impl ScriptTables {
    /// Builds the table of each of `definitions`, in the order of the text, as [`lower`] builds
    /// a data script's: the table of the files of an external table, which `catalog` gives as
    /// [`Catalog::files`] gave it to the analysis, and a `MemTable` of the rows of a `LOAD DATA`,
    /// which it reads now. The error is that of each definition that fails.
    pub async fn build(
        ctx: &SessionContext,
        definitions: &[Definition],
        catalog: &dyn Catalog,
    ) -> std::result::Result<ScriptTables, Vec<LoweringError>> {
        Ok(Lowering::run(ctx, definitions, catalog).await?.tables)
    }

    /// Builds the tables of the definitions at `wanted` of `definitions` that these tables
    /// lack, as [`ScriptTables::build`] builds them, and keeps the tables that they hold, so a
    /// host that runs the parts of a script builds the tables that each part reads, each once.
    /// An append of `LOAD DATA INTO` builds with the table that it appends to and the appends
    /// before it. Tables of other definitions than `definitions`, by their count, start again.
    /// The error is that of each definition that fails, which stays without a table.
    pub async fn build_more(
        &mut self,
        ctx: &SessionContext,
        definitions: &[Definition],
        catalog: &dyn Catalog,
        wanted: &[usize],
    ) -> std::result::Result<(), Vec<LoweringError>> {
        if self.tables.len() != definitions.len() {
            *self = ScriptTables::empty(definitions);
        }
        let mut needed = std::collections::BTreeSet::new();
        for &index in wanted {
            needed.insert(index);
            if let Some(root) = definitions[index].appends() {
                needed.insert(root);
                let earlier = |other: &usize| definitions[*other].appends() == Some(root);
                needed.extend((root..index).filter(earlier));
            }
        }
        let mut lowering = Lowering {
            tables: std::mem::take(self),
        };
        let mut errors = Vec::new();
        for index in needed {
            if lowering.tables.tables[index].is_some() {
                continue;
            }
            match lowering.definition(ctx, catalog, definitions, index).await {
                Ok(table) => lowering.tables.tables[index] = table,
                Err(message) => errors.push(LoweringError {
                    definition: index,
                    message,
                }),
            }
        }
        *self = lowering.tables;
        match errors.is_empty() {
            true => Ok(()),
            false => Err(errors),
        }
    }

    /// The tables of `definitions` before any builds.
    fn empty(definitions: &[Definition]) -> ScriptTables {
        ScriptTables {
            tables: vec![None; definitions.len()],
            schemas: (definitions.iter())
                .map(|definition| definition.schema.clone())
                .collect(),
            rows: vec![None; definitions.len()],
        }
    }

    /// The table of the definition at `definition`, as the reads after it see it: a temporary
    /// table, and the table of a `LOAD DATA INTO` with the loads before it, included. `None` for
    /// a definition without a table, such as a schema, or past those that built.
    pub fn table(&self, definition: usize) -> Option<Arc<dyn TableProvider>> {
        self.tables.get(definition).cloned().flatten()
    }

    /// `plan` with each scan of a [`ScriptTable`] reading the table of its definition, including
    /// the scans of its subqueries, or the error of a scan whose definition has no table or a
    /// table of other columns.
    pub fn replace(&self, plan: &LogicalPlan) -> std::result::Result<LogicalPlan, String> {
        let mut failed = None;
        let plan = (plan.clone().transform_down_with_subqueries(|node| {
            let LogicalPlan::TableScan(scan) = &node else {
                return Ok(Transformed::no(node));
            };
            let Ok(provider) = source_as_provider(&scan.source) else {
                return Ok(Transformed::no(node));
            };
            let Some(script) = provider.downcast_ref::<ScriptTable>() else {
                return Ok(Transformed::no(node));
            };
            let name = script.names().join(".");
            let index = script.definition();
            let Some(table) = self.tables.get(index).cloned().flatten() else {
                failed.get_or_insert_with(|| {
                    format!("{name} is a table whose earlier statement of this script failed")
                });
                return Ok(Transformed::no(node));
            };
            // The parents of the scan keep the schema of the placeholder.
            if (self.schemas.get(index).cloned().flatten())
                .is_some_and(|schema| schema != table.schema())
            {
                failed.get_or_insert_with(|| {
                    format!("The table of {name} has columns other than those of its statement")
                });
                return Ok(Transformed::no(node));
            }
            let LogicalPlan::TableScan(scan) = node else {
                unreachable!("the node is a scan")
            };
            Ok(Transformed::yes(LogicalPlan::TableScan(TableScan {
                source: provider_as_source(table),
                ..scan
            })))
        }))
        .map_err(|error| error.to_string())?
        .data;
        match failed {
            Some(error) => Err(error),
            None => Ok(plan),
        }
    }
}

/// The definitions whose tables `plan` scans, in its subqueries too, by the indices that its
/// scans of [`ScriptTable`]s hold.
pub(crate) fn script_tables(plan: &LogicalPlan) -> Vec<usize> {
    let mut definitions = Vec::new();
    plan.apply_with_subqueries(|node| {
        if let LogicalPlan::TableScan(scan) = node {
            let provider = source_as_provider(&scan.source).ok();
            let script = provider
                .as_ref()
                .and_then(|provider| provider.downcast_ref::<ScriptTable>());
            definitions.extend(script.map(|script| script.definition()));
        }
        Ok(TreeNodeRecursion::Continue)
    })
    .expect("the walk does not fail");
    definitions
}

/// The state of the lowering of a script, by the index of each definition.
struct Lowering {
    /// The table and the schema of each definition, as the reads after it see it.
    tables: ScriptTables,
}

impl Lowering {
    /// Builds the table of each of `definitions` in `ctx`, in the order of the text, or gives the
    /// error of each that fails.
    async fn run(
        ctx: &SessionContext,
        definitions: &[Definition],
        catalog: &dyn Catalog,
    ) -> std::result::Result<Lowering, Vec<LoweringError>> {
        let mut lowering = Lowering {
            tables: ScriptTables::empty(definitions),
        };
        let mut errors = Vec::new();
        for index in 0..definitions.len() {
            match lowering.definition(ctx, catalog, definitions, index).await {
                Ok(table) => lowering.tables.tables[index] = table,
                Err(message) => errors.push(LoweringError {
                    definition: index,
                    message,
                }),
            }
        }
        match errors.is_empty() {
            true => Ok(lowering),
            false => Err(errors),
        }
    }

    /// The table of the definition at `index` of `definitions`, or `None` for a schema.
    async fn definition(
        &mut self,
        ctx: &SessionContext,
        catalog: &dyn Catalog,
        definitions: &[Definition],
        index: usize,
    ) -> std::result::Result<Option<Arc<dyn TableProvider>>, String> {
        let definition = &definitions[index];
        let name = definition.names.join(".");
        let table: Arc<dyn TableProvider> = match &definition.kind {
            DefinitionKind::Schema => return Ok(None),
            DefinitionKind::ExternalTable { files } => files_table(catalog, files)?,
            DefinitionKind::View { plan } => {
                let plan = plan
                    .as_ref()
                    .ok_or_else(|| format!("The query of the view {name} has errors"))?;
                Arc::new(ViewTable::new(self.tables.replace(plan)?, None))
            }
            DefinitionKind::TableAs { plan } => {
                let (Some(plan), Some(schema)) = (plan, &definition.schema) else {
                    return Err(format!("The query of the table {name} has errors"));
                };
                let rows = run(ctx, self.tables.replace(plan)?, schema).await?;
                self.keep(index, schema, rows)?
            }
            DefinitionKind::LoadData { files, appends, .. } => {
                let schema = (definition.schema.as_ref())
                    .ok_or_else(|| format!("The files of {name} have no schema"))?;
                let mut rows = match appends {
                    None => Vec::new(),
                    Some(root) => {
                        // The last load of the table before this one holds its rows.

                        let last = ((*root..index).rev())
                            .find(|other| definitions[*other].appends() == Some(*root))
                            .unwrap_or(*root);
                        self.tables.rows[last].clone().ok_or_else(|| {
                            format!(
                                "LOAD DATA INTO {name} appends to a table whose earlier statement failed"
                            )
                        })?
                    }
                };
                rows.extend(load(ctx, files_table(catalog, files)?, schema).await?);
                self.keep(index, schema, rows)?
            }
        };
        Ok(Some(table))
    }

    /// A `MemTable` of the rows `rows`, of the schema `schema`, which the definition at `index`
    /// keeps.
    fn keep(
        &mut self,
        index: usize,
        schema: &SchemaRef,
        rows: Vec<Vec<RecordBatch>>,
    ) -> std::result::Result<Arc<dyn TableProvider>, String> {
        let mut partitions = rows.clone();
        if partitions.is_empty() {
            partitions.push(Vec::new());
        }
        let table =
            MemTable::try_new(schema.clone(), partitions).map_err(|error| error.to_string())?;
        self.tables.rows[index] = Some(rows);
        Ok(Arc::new(table))
    }
}

/// The table of the files `files` that `catalog` gives.
fn files_table(
    catalog: &dyn Catalog,
    files: &Option<Files>,
) -> std::result::Result<Arc<dyn TableProvider>, String> {
    let files = files
        .as_ref()
        .ok_or_else(|| "The options of the files have errors".to_string())?;
    catalog
        .files(files)
        .unwrap_or_else(|| Err("The catalog of the loader reads no files".to_string()))
}

/// The rows of `plan` in the partitions of its run in `ctx`, of the schema `schema`.
async fn run(
    ctx: &SessionContext,
    plan: LogicalPlan,
    schema: &SchemaRef,
) -> std::result::Result<Vec<Vec<RecordBatch>>, String> {
    let rows = async {
        let partitions = ctx
            .execute_logical_plan(plan)
            .await?
            .collect_partitioned()
            .await?;
        with_schema(schema, partitions)
    };
    rows.await.map_err(|error| error.to_string())
}

/// The rows of the table `files`, a table of files, with the columns of `schema`, which the
/// table's columns of the same names, without regard to case, cast to.
async fn load(
    ctx: &SessionContext,
    files: Arc<dyn TableProvider>,
    schema: &SchemaRef,
) -> std::result::Result<Vec<Vec<RecordBatch>>, String> {
    let rows = async {
        let source = files.schema();
        let mut frame = ctx.read_table(files)?;
        if source != *schema {
            let columns = (schema.fields().iter())
                .map(|field| {
                    let name = (source.fields().iter())
                        .find(|column| column.name().eq_ignore_ascii_case(field.name()))
                        .map_or(field.name(), |column| column.name());
                    cast(
                        Expr::Column(Column::new_unqualified(name)),
                        field.data_type().clone(),
                    )
                    .alias(field.name())
                })
                .collect::<Vec<_>>();
            frame = frame.select(columns)?;
        }
        with_schema(schema, frame.collect_partitioned().await?)
    };
    rows.await.map_err(|error| error.to_string())
}

/// `partitions` with the schema `schema`, whose columns they have in its order.
fn with_schema(
    schema: &SchemaRef,
    partitions: Vec<Vec<RecordBatch>>,
) -> Result<Vec<Vec<RecordBatch>>> {
    (partitions.into_iter())
        .map(|batches| {
            (batches.into_iter())
                .map(|batch| {
                    Ok(RecordBatch::try_new(
                        schema.clone(),
                        batch.columns().to_vec(),
                    )?)
                })
                .collect()
        })
        .collect()
}
