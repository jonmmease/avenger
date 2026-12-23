//! Select dependencies at the same boundary as statement and variable binding.
use super::{Analysis, Every, StatementPlan};
use crate::data::DefinitionKind;
use avenger_sql_js_functions::{Definitions, Prepared};
use avenger_sql_syntax::TextRange;
use datafusion::{common::Result, logical_expr::LogicalPlan};
use std::collections::BTreeSet;

pub struct JavaScriptInputs {
    statements: BTreeSet<usize>,
    tables: BTreeSet<usize>,
    pub functions: Definitions,
}

impl Analysis {
    /// Pass the ranges to be executed, including the last query if selected.
    /// None selects only the inputs of Analysis::variables.
    pub fn javascript_inputs(
        &self,
        ranges: Option<&[(TextRange, Option<TextRange>)]>,
        wanted: &[usize],
    ) -> Result<JavaScriptInputs> {
        let mut statements = BTreeSet::new();
        if let Some(ranges) = ranges {
            for &(range, inspect) in ranges {
                let Some(at) = self.query_at(range) else {
                    return datafusion::common::plan_err!("Invalid query range");
                };
                statements.insert(at);
                let part = self.query_part(at, inspect);
                for (plans, before) in self.scheduled(&part.statements) {
                    statements.extend(before);
                    statements.extend(plans);
                }
                statements.extend(part.statements);
            }
        } else {
            statements.extend(
                (0..self.last_query().unwrap_or(self.statements.len()))
                    .filter(|&i| !matches!(self.statements[i].plan, StatementPlan::Query(_))),
            );
        }
        let mut tables = BTreeSet::new();
        let mut todo = wanted.to_vec();
        while let Some(i) = todo.pop() {
            if !tables.insert(i) {
                continue;
            }
            match &self.file_tables[i].kind {
                DefinitionKind::View { plan: Some(p) }
                | DefinitionKind::TableAs { plan: Some(p) } => {
                    todo.extend(crate::data::script_tables(p))
                }
                DefinitionKind::LoadData {
                    appends: Some(t), ..
                } => todo.push(*t),
                _ => {}
            }
        }
        let plans = statements
            .iter()
            .flat_map(|&i| self.statements[i].plan.plans());
        let sources = tables
            .iter()
            .filter_map(|&i| match &self.file_tables[i].kind {
                DefinitionKind::View { plan } | DefinitionKind::TableAs { plan } => plan.as_ref(),
                _ => None,
            });
        let functions = avenger_sql_js_functions::pending(plans.chain(sources))?;
        Ok(JavaScriptInputs {
            statements,
            tables,
            functions,
        })
    }

    /// Substitute into a private execution copy. Leave the diagnostic model alone.
    pub fn prepare_javascript(
        &mut self,
        inputs: JavaScriptInputs,
        modules: &Definitions,
    ) -> Result<()> {
        let mut prepared = Prepared::new(modules);
        for i in inputs.tables {
            if let DefinitionKind::View { plan: Some(p) }
            | DefinitionKind::TableAs { plan: Some(p) } = &mut self.file_tables[i].kind
            {
                prepared.replace(p)?
            }
        }
        let last = self.last_query();
        for i in inputs.statements {
            let schedule = |mapped: &mut Prepared<'_>,
                            every: Option<&mut Every>,
                            enabled: &mut Option<LogicalPlan>|
             -> Result<()> {
                if let Some(Every::Plan(p)) = every {
                    mapped.replace(p)?
                }
                if let Some(p) = enabled {
                    mapped.replace(p)?
                }
                Ok(())
            };
            match &mut self.statements[i].plan {
                StatementPlan::Query(p) => {
                    prepared.replace(p)?;
                    if Some(i) == last {
                        self.plan = Some(p.clone())
                    }
                }
                StatementPlan::Variable {
                    plan,
                    every,
                    enabled,
                    ..
                } => {
                    prepared.replace(plan)?;
                    schedule(&mut prepared, every.as_mut(), enabled)?
                }
                StatementPlan::Table {
                    plan,
                    every,
                    enabled,
                    ..
                } => {
                    prepared.replace(plan)?;
                    schedule(&mut prepared, Some(every), enabled)?
                }
                StatementPlan::Clause(c) => {
                    for p in c
                        .guard
                        .iter_mut()
                        .chain(c.conditions.iter_mut().flat_map(|c| &mut c.operands))
                    {
                        prepared.replace(p)?
                    }
                }
                StatementPlan::Insert {
                    plan,
                    every,
                    enabled,
                    ..
                } => {
                    prepared.replace(plan)?;
                    schedule(&mut prepared, every.as_mut(), enabled)?
                }
                StatementPlan::Changes { plan, .. } => {
                    prepared.replace(plan)?;
                }
                StatementPlan::Definition => {}
            }
        }
        Ok(())
    }
}
