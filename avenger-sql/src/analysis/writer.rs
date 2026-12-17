//! First-draw evaluation of a selection SET. Keep each operand plan separate:
//! executing an operand before its guard can run an erroneous scalar subquery.
use super::{one_value, selection, with_rows, with_tables, ClausePlan, PlannedTable, Selection};
use avenger_selection::{Clause, ClauseRecipe, ClauseTerm, SelectionState};
use datafusion::{
    common::{plan_err, DataFusionError, Result, ScalarValue},
    logical_expr::LogicalPlan,
    prelude::SessionContext,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

type States = BTreeMap<String, SelectionState>;

pub(super) fn empty_states(selections: &[Selection]) -> States {
    selections
        .iter()
        .map(|s| (s.name.clone(), SelectionState::new(s.resolution, vec![])))
        .collect()
}

pub(super) fn bind_reads(plan: LogicalPlan, selections: &States) -> Result<LogicalPlan> {
    if selection::reads(&plan).is_empty() {
        return Ok(plan);
    }
    let ids: Vec<_> = selections
        .iter()
        .map(|(name, state)| (selection::placeholder(name), state))
        .collect();
    let states: Vec<_> = ids
        .iter()
        .map(|(name, state)| (name.as_str(), *state))
        .collect();
    avenger_selection_datafusion::bind_selections(plan, &states)
}

/// A writer captures scalar versions and table providers at its own position.
/// These can differ from those in either query that reads its contribution.
#[derive(Clone, Debug)]
pub struct PlannedWriter {
    /// Expanded position, in the same coordinate system as PlannedSchedule.
    pub position: usize,
    pub plan: std::sync::Arc<BoundClause>,
    pub output: Clause,
    pub variables_before: usize,
    pub tables_before: usize,
}

impl PlannedWriter {
    pub(super) async fn bind(
        plan: &ClausePlan,
        tables: &crate::data::ScriptTables,
        held: &[PlannedTable],
        values: &HashMap<String, ScalarValue>,
        ctx: &SessionContext,
        initial: &States,
        deferred: bool,
    ) -> Result<Self> {
        let plan = BoundClause::bind(plan, tables)?;
        let output = if deferred {
            plan.recipe.clear()
        } else {
            plan.evaluate(ctx, initial, values, held).await?
        };
        Ok(Self {
            position: 0,
            output,
            plan: plan.into(),
            variables_before: 0,
            tables_before: 0,
        })
    }

    pub(super) fn reads(&self) -> BTreeSet<String> {
        self.plan.plans().flat_map(selection::reads).collect()
    }

    /// Only changed contributions can displace a newer native winner. No
    /// producer can observe a SQL-written selection during this pass.
    pub(super) async fn refresh(
        &mut self,
        ctx: &SessionContext,
        states: &mut States,
        values: &HashMap<String, ScalarValue>,
        held: &[PlannedTable],
    ) -> Result<bool> {
        let output = self.plan.evaluate(ctx, states, values, held).await?;
        if output.fingerprint() == self.output.fingerprint() {
            return Ok(false);
        }
        states
            .get_mut(&self.plan.recipe.selection)
            .expect("declared selection")
            .write(output.clone());
        self.output = output;
        Ok(true)
    }
}

/// The typed recipe and its input plans, shared by all outputs of one binding.
#[derive(Clone, Debug)]
pub struct BoundClause {
    pub recipe: ClauseRecipe,
    pub guard: Option<LogicalPlan>,
    operands: Vec<LogicalPlan>,
}

impl BoundClause {
    fn bind(plan: &ClausePlan, tables: &crate::data::ScriptTables) -> Result<Self> {
        let guard = plan
            .guard
            .as_ref()
            .map(|p| with_tables(p, tables))
            .transpose()?;
        let mut terms = Vec::with_capacity(plan.conditions.len());
        let mut operands = Vec::new();
        for c in &plan.conditions {
            let Some(data_type) = c.data_type.clone() else {
                return plan_err!("No type for selection field '{}'", c.field);
            };
            let start = operands.len();
            for operand in &c.operands {
                operands.push(with_tables(operand, tables)?);
            }
            terms.push(ClauseTerm {
                field: c.field.clone(),
                data_type,
                test: c.test,
                slots: start..operands.len(),
            });
        }
        Ok(Self {
            recipe: ClauseRecipe {
                partition: plan.partition.clone(),
                selection: plan.selection.clone(),
                owner: plan.id.clone(),
                terms,
            },
            guard,
            operands,
        })
    }

    /// Graph inputs put the optional guard before the recipe's operand slots.
    pub fn plans(&self) -> impl Iterator<Item = &LogicalPlan> {
        self.guard.iter().chain(&self.operands)
    }

    async fn evaluate(
        &self,
        ctx: &SessionContext,
        states: &States,
        values: &HashMap<String, ScalarValue>,
        held: &[PlannedTable],
    ) -> Result<Clause> {
        let scalar = async |plan: &LogicalPlan| {
            let plan = bind_reads(with_rows(plan, held)?, states)?;
            one_value(&plan, None, values, ctx).await
        };
        if let Some(guard) = &self.guard {
            if scalar(guard).await? != ScalarValue::Boolean(Some(true)) {
                return Ok(self.recipe.clear());
            }
        }
        let mut inputs = Vec::with_capacity(self.operands.len());
        for operand in &self.operands {
            inputs.push(scalar(operand).await?.to_array()?);
        }
        self.recipe.evaluate(&inputs).map_err(|e| {
            DataFusionError::Execution(format!("selection SET '{}': {e}", self.recipe.owner))
        })
    }
}

impl super::PlannedQuery {
    /// A writer sees its own scalar prefix, which can extend beyond this query.
    pub fn selection_writers(
        &self,
    ) -> impl Iterator<Item = (&PlannedWriter, Vec<super::PlannedVariable>)> {
        self.writers.iter().map(|writer| {
            let before = self
                .variables
                .iter()
                .chain(&self.later.0)
                .take(writer.variables_before);
            if writer.plan.recipe.partition.is_empty() {
                return (writer, before.cloned().collect());
            }
            // A panel writer rarely reads its siblings. Avoid copying and
            // planning every preceding panel's event query for each writer.
            // Preserve earlier assignments of the same name for numbering.
            let mut ids: std::collections::HashSet<_> =
                writer.plan.plans().flat_map(super::placeholders).collect();
            let mut names = std::collections::HashSet::new();
            let mut variables = Vec::new();
            for variable in before.collect::<Vec<_>>().into_iter().rev() {
                if ids.contains(&variable.id)
                    || ids.contains(&super::previous_id(&variable.name))
                    || names.contains(&variable.name)
                {
                    names.insert(variable.name.clone());
                    ids.extend(super::placeholders(&variable.plan));
                    variables.push(variable.clone());
                }
            }
            variables.reverse();
            (writer, variables)
        })
    }
}
