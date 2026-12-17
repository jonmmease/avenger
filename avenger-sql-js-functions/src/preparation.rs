//! Visit function calls across the provider boundaries that DataFusion
//! does not include in its logical plan traversal.
use super::*;
use avenger_datafusion_shared::materialized::Materialized;
use datafusion::{
    catalog::TableProvider,
    common::{plan_err, tree_node::Transformed},
    datasource::{provider_as_source, source_as_provider, ViewTable},
};
use std::collections::{BTreeMap, HashMap, HashSet};

pub type Definitions = BTreeMap<String, Arc<Definition>>;

use avenger_sql_external_functions::visit::inner;
fn visit(
    plan: &LogicalPlan,
    seen: &mut HashSet<usize>,
    f: &mut impl FnMut(&Call) -> bool,
) -> Result<bool> {
    avenger_sql_external_functions::visit::visit(plan, seen, Call::of, f)
}
pub fn contains_js(plan: &LogicalPlan) -> Result<bool> {
    visit(plan, &mut HashSet::new(), &mut |_| true)
}

pub fn pending<'a>(plans: impl IntoIterator<Item = &'a LogicalPlan>) -> Result<Definitions> {
    let mut seen = HashSet::new();
    let mut defs = Definitions::new();
    let mut validation = Ok(());
    for plan in plans {
        visit(plan, &mut seen, &mut |call| {
            if matches!(call.definition.origin, Source::Pending(_)) {
                validation = call.definition.validate();
                if validation.is_err() {
                    return true;
                }
                defs.entry(call.definition.id())
                    .or_insert_with(|| call.definition.clone());
            }
            false
        })?;
        if validation.is_err() {
            break;
        }
    }
    validation?;
    Ok(defs)
}

struct ProviderEntry {
    // Keep the identity alive across successive replacements.
    _original: Arc<dyn TableProvider>,
    prepared: Option<Arc<dyn TableProvider>>,
}

/// A run owns its replacement providers. An old materialization may contain
/// values from a different lock snapshot, even when the SQL is unchanged.
pub struct Prepared<'a> {
    defs: &'a Definitions,
    providers: HashMap<usize, ProviderEntry>,
}
impl<'a> Prepared<'a> {
    pub fn new(defs: &'a Definitions) -> Self {
        Self {
            defs,
            providers: HashMap::new(),
        }
    }
    fn provider(&mut self, provider: Arc<dyn TableProvider>) -> Result<Arc<dyn TableProvider>> {
        let Some(plan) = inner(provider.as_ref()) else {
            return Ok(provider);
        };
        let key = Arc::as_ptr(&provider) as *const () as usize;
        if let Some(old) = self.providers.get(&key) {
            return old.prepared.clone().ok_or_else(|| {
                datafusion::common::DataFusionError::Plan(
                    "Circular JavaScript table dependency".into(),
                )
            });
        }
        self.providers.insert(
            key,
            ProviderEntry {
                _original: provider.clone(),
                prepared: None,
            },
        );
        let mapped = self.map(plan.clone())?;
        let result: Arc<dyn TableProvider> = if !mapped.transformed {
            provider
        } else if provider.downcast_ref::<Materialized>().is_some() {
            Arc::new(Materialized::new(mapped.data))
        } else {
            Arc::new(ViewTable::new(
                mapped.data,
                provider.get_table_definition().map(str::to_owned),
            ))
        };
        self.providers.get_mut(&key).unwrap().prepared = Some(result.clone());
        Ok(result)
    }
    pub fn replace(&mut self, plan: &mut LogicalPlan) -> Result<()> {
        *plan = self.map(plan.clone())?.data;
        Ok(())
    }
    fn prepare(&self, call: &mut Call) -> Result<()> {
        call.definition.validate()?;
        let Some(def) = self.defs.get(&call.definition.id()) else {
            return plan_err!("Missing prepared function {}", call.definition.name);
        };
        let mut expected = call.definition.as_ref().clone();
        expected.origin = Source::Bundle;
        expected.source = def.source.clone();
        if &expected != def.as_ref() {
            return plan_err!("Invalid prepared function {}", call.definition.name);
        }
        call.definition = def.clone();
        Ok(())
    }
    fn map(&mut self, plan: LogicalPlan) -> Result<Transformed<LogicalPlan>> {
        plan.transform_up_with_subqueries(|mut node| {
            let mut changed = false;
            if let Some(table) = relation::Node::of(&node) {
                if let Some(call) = table
                    .function
                    .as_any()
                    .downcast_ref::<Call>()
                    .filter(|c| matches!(c.definition.origin, Source::Pending(_)))
                {
                    let mut call = call.clone();
                    self.prepare(&mut call)?;
                    node = table.replace(Arc::new(call))?;
                    changed = true;
                }
            }
            if let LogicalPlan::TableScan(scan) = &mut node {
                if let Ok(old) = source_as_provider(&scan.source) {
                    let next = self.provider(old.clone())?;
                    if !Arc::ptr_eq(&next, &old) {
                        scan.source = provider_as_source(next);
                        changed = true;
                    }
                }
            }
            let mut result = node.map_expressions(|expr| {
                expr.transform_up(|mut expr| {
                    let Some(call) = Call::of(&expr) else {
                        return Ok(Transformed::no(expr));
                    };
                    if !matches!(call.definition.origin, Source::Pending(_)) {
                        return Ok(Transformed::no(expr));
                    }
                    let mut call = call.clone();
                    self.prepare(&mut call)?;
                    call.install(&mut expr);
                    Ok(Transformed::yes(expr))
                })
            })?;
            result.transformed |= changed;
            Ok(result)
        })
    }
}
