//! JavaScript definitions authorized separately from the graph.
use crate::guest::{self, Access, Guest};
use avenger_sql_js_functions::{Call, Definition, Kind, Policy};
use datafusion::{
    common::{plan_err, Result},
    execution::context::SessionState,
    logical_expr::{Expr, LogicalPlan},
};
use std::{collections::BTreeMap, sync::Arc};
pub type Modules = BTreeMap<String, Arc<Definition>>;
pub(crate) type Registry = guest::Registry<Call>;
pub(crate) fn inventory<'a>(plans: impl Iterator<Item = &'a LogicalPlan>) -> Result<Modules> {
    guest::inventory::<Call>(plans)
}
use avenger_sql_js_functions::{PROJECT_LIMIT, SOURCE_LIMIT};
use sha2::{Digest, Sha256};
pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

impl Guest for Call {
    type Def = Definition;
    type Policy = Policy;
    const PREFIX: &'static [u8] = b"\xfaAVJ\x01";
    const CODEC: &'static str = "avenger-javascript-v1";
    fn table(
        def: &Arc<Definition>,
    ) -> Result<Arc<dyn avenger_sql_external_functions::table::Function>> {
        Ok(Arc::new(def.call(false)))
    }
    fn same_definition(a: &Self::Def, b: &Self::Def) -> bool {
        let mut source = b.clone();
        source.layouts.clone_from(&a.layouts);
        *a == source
    }
    fn publish_layouts(
        def: &mut Arc<Definition>,
        layouts: Vec<avenger_sql_external_functions::table::Layout>,
    ) {
        Arc::make_mut(def).layouts = layouts;
    }
    fn of(expr: &Expr) -> Option<&Self> {
        Call::of(expr)
    }
    fn info(&self) -> (&Arc<Definition>, String, bool) {
        (&self.definition, self.definition.id(), self.respect_nulls)
    }
    fn call(def: &Arc<Definition>, name: &str, kind: Kind, respect: bool) -> Result<Self> {
        if def.name != name || def.kind != kind {
            return plan_err!("Invalid JavaScript reference for {name}");
        }
        Ok(def.call(respect))
    }
    fn validate(modules: &Modules) -> Result<()> {
        let mut left = PROJECT_LIMIT;
        for (id, def) in modules {
            def.validate()?;
            let size = def.source.byte_len();
            if matches!(def.origin, avenger_sql_js_functions::Source::Pending(_))
                || id != &def.id()
                || size > SOURCE_LIMIT
                || size > left
            {
                return plan_err!("Invalid JavaScript module or source limit exceeded");
            }
            left -= size;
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
