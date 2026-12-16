//! Wasm definitions authorized separately from the graph.
use crate::guest::{self, Access, Guest};
use avenger_wasm::{Call, Definition, Kind, Policy};
use datafusion::{
    common::{plan_err, Result},
    execution::context::SessionState,
    logical_expr::{Expr, LogicalPlan},
};
use std::{collections::BTreeMap, sync::Arc};
/// Separate cap for aliases and small modules that fit within the byte limit.
pub const MAX_DEFINITIONS: usize = 1024;
pub type Modules = BTreeMap<String, Arc<Definition>>;
pub(crate) type Registry = guest::Registry<Call>;
pub(crate) fn inventory<'a>(plans: impl Iterator<Item = &'a LogicalPlan>) -> Result<Modules> {
    guest::inventory::<Call>(plans)
}
impl Guest for Call {
    type Def = Definition;
    type Policy = Policy;
    const PREFIX: &'static [u8] = b"\xfaAVW\x00";
    const CODEC: &'static str = "avenger-wasm-v0";
    fn of(expr: &Expr) -> Option<&Self> {
        Call::of(expr)
    }
    fn info(&self) -> (&Arc<Definition>, String, bool) {
        (&self.definition, self.definition.id(), self.respect_nulls)
    }
    fn call(def: &Arc<Definition>, name: &str, kind: Kind, respect: bool) -> Result<Self> {
        if def.name != name || def.kind != kind {
            return plan_err!("Invalid Wasm reference for {name}");
        }
        Ok(def.call(respect))
    }
    fn validate(modules: &Modules) -> Result<()> {
        if modules.len() > MAX_DEFINITIONS {
            return plan_err!("Too many Wasm definitions");
        }
        let mut left = 64usize << 20;
        let mut seen = std::collections::HashSet::new();
        for (id, def) in modules {
            let module = def.checked()?;
            if id != &def.id() {
                return plan_err!("Invalid Wasm definition ID");
            }
            if seen.insert(module.digest()) {
                left = left.checked_sub(module.bytes().len()).ok_or_else(|| {
                    datafusion::common::plan_datafusion_err!("Wasm registry exceeds 64 MiB")
                })?;
            }
        }
        Ok(())
    }
}
/// Install on a fresh destination session. Pass None for an exporter, or
/// the SHA-256 from the host's trusted manifest for one permitted file.
pub fn install(
    state: &mut SessionState,
    modules: Modules,
    graph: Option<String>,
    policy: Policy,
) -> Result<()> {
    guest::register::<Call>(
        state,
        modules,
        graph.map_or(Access::Export, Access::Graph),
        policy,
    )
}

/// Allow the trusted browser worker to read graphs using these published definitions.
#[cfg(target_arch = "wasm32")]
pub fn install_published(state: &mut SessionState, modules: Modules, policy: Policy) -> Result<()> {
    guest::register::<Call>(state, modules, Access::Published, policy)
}
