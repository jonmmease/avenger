//! Graph references are typed, independent of the session that issued them.
use avenger_chart_datafusion::codec::{HostCodec, Hosts};
use avenger_sql_external_functions::{table, Kind};
use datafusion::logical_expr::UserDefinedLogicalNode;
use datafusion::{
    common::{plan_err, Result},
    execution::context::SessionState,
    logical_expr::{AggregateUDF, Expr, LogicalPlan, ScalarUDF, WindowUDF},
};
use std::{
    collections::{BTreeMap, HashSet},
    fmt::Debug,
    sync::Arc,
};
pub(crate) trait Guest: Debug + Send + Sync + Sized + 'static {
    type Def: Debug + Send + Sync + Eq + 'static;
    type Policy: Send + Sync + 'static;
    const PREFIX: &'static [u8];
    const CODEC: &'static str;
    fn table(_def: &Arc<Self::Def>) -> Result<Arc<dyn table::Function>> {
        plan_err!("Unsupported guest table definition")
    }
    fn same_definition(a: &Self::Def, b: &Self::Def) -> bool {
        a == b
    }
    fn publish_layouts(_def: &mut Arc<Self::Def>, _layouts: Vec<table::Layout>) {}
    fn of(expr: &Expr) -> Option<&Self>;
    fn info(&self) -> (&Arc<Self::Def>, String, bool);
    fn call(def: &Arc<Self::Def>, name: &str, kind: Kind, respect: bool) -> Result<Self>;
    fn validate(modules: &BTreeMap<String, Arc<Self::Def>>) -> Result<()>;
}
type Modules<G> = BTreeMap<String, Arc<<G as Guest>::Def>>;
pub(crate) fn inventory<'a, G: Guest>(
    plans: impl Iterator<Item = &'a LogicalPlan>,
) -> Result<Modules<G>> {
    let mut modules = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut conflict = false;
    let mut layouts: BTreeMap<String, Vec<table::Layout>> = BTreeMap::new();
    for plan in plans {
        avenger_sql_external_functions::visit::with_layout(
            plan,
            &mut seen,
            G::of,
            &mut |call, layout| {
                let (def, id, _) = call.info();
                if let Some(layout) = layout {
                    let readers = layouts.entry(id.clone()).or_default();
                    if !readers.contains(layout) {
                        readers.push(layout.clone());
                    }
                }
                if modules.entry(id).or_insert_with(|| def.clone()) != def {
                    conflict = true;
                    return true;
                }
                false
            },
        )?;
        if conflict {
            return plan_err!("Conflicting definitions for one guest ID");
        }
    }
    for (id, layouts) in layouts {
        if let Some(def) = modules.get_mut(&id) {
            G::publish_layouts(def, layouts);
        }
    }
    G::validate(&modules)?;
    Ok(modules)
}
#[derive(Debug)]
pub(crate) struct Registry<G: Guest> {
    modules: Modules<G>,
    access: Access,
}

#[derive(Debug)]
pub(crate) enum Access {
    Export,
    Graph(String),
    #[cfg(target_arch = "wasm32")]
    Published,
}

impl<G: Guest> Registry<G> {
    pub(crate) fn matches(&self, ids: &[String], bytes: &[u8]) -> bool {
        self.modules.keys().eq(ids)
            && match &self.access {
                Access::Export => false,
                Access::Graph(expected) => expected == &crate::javascript::digest(bytes),
                #[cfg(target_arch = "wasm32")]
                Access::Published => true,
            }
    }
    pub(crate) fn exports(&self, modules: &Modules<G>) -> bool {
        matches!(self.access, Access::Export) && &self.modules == modules
    }
    fn encode(&self, c: &G) -> Result<Vec<u8>> {
        if !matches!(self.access, Access::Export) {
            return plan_err!("Guest references require export permission");
        }
        let (def, id, respect) = c.info();
        if self.modules.get(&id) != Some(def) {
            return plan_err!("Unknown guest definition");
        }
        let mut bytes = G::PREFIX.to_vec();
        bytes.push(u8::from(respect));
        bytes.extend(id.as_bytes());
        Ok(bytes)
    }
    fn decode(&self, name: &str, kind: Kind, bytes: &[u8]) -> Result<G> {
        let Some((&respect, id)) = bytes.split_first() else {
            return plan_err!("Missing guest reference");
        };
        let Some(def) = std::str::from_utf8(id)
            .ok()
            .and_then(|id| self.modules.get(id))
        else {
            return plan_err!("Unapproved guest reference");
        };
        if respect > 1 || (respect == 1 && kind != Kind::Aggregate) {
            return plan_err!("Invalid guest null treatment");
        }
        G::call(def, name, kind, respect == 1)
    }
}

macro_rules! codec {
    ($enc:ident, $dec:ident, $ty:ident, $kind:ident) => {
        fn $enc(&self, f: &$ty) -> Option<Result<Vec<u8>>> {
            Some(self.encode(f.inner().downcast_ref::<G>()?))
        }
        fn $dec(&self, name: &str, bytes: &[u8]) -> Option<Result<Arc<$ty>>> {
            Some(
                self.decode(name, Kind::$kind, bytes.strip_prefix(G::PREFIX)?)
                    .map(|call| Arc::new($ty::from(call))),
            )
        }
    };
}
impl<G: Guest> HostCodec for Registry<G>
where
    G: datafusion::logical_expr::ScalarUDFImpl
        + datafusion::logical_expr::AggregateUDFImpl
        + datafusion::logical_expr::WindowUDFImpl,
{
    fn name(&self) -> &str {
        G::CODEC
    }
    fn encode_node(&self, node: &dyn UserDefinedLogicalNode) -> Option<Result<Vec<u8>>> {
        let node = node.as_any().downcast_ref::<table::Node>()?;
        let call = node.function.as_any().downcast_ref::<G>()?;
        let (def, id, _) = call.info();
        Some((|| {
            let Some(approved) = self.modules.get(&id) else {
                return plan_err!("Unknown table definition");
            };
            // The publication adds its concrete layouts to the source definition.
            if !matches!(self.access, Access::Export) || !G::same_definition(def, approved) {
                return plan_err!("Unapproved table function export");
            }
            G::table(approved)?.validate(&node.call.layout)?;
            serde_json::to_vec(&(id, &node.call))
                .map_err(|e| datafusion::common::DataFusionError::Plan(e.to_string()))
        })())
    }
    fn node_exprs(&self, node: &dyn UserDefinedLogicalNode) -> Vec<Expr> {
        node.expressions()
    }
    fn decode_node(
        &self,
        bytes: &[u8],
        exprs: Vec<Expr>,
        inputs: &[LogicalPlan],
    ) -> Result<Arc<dyn UserDefinedLogicalNode>> {
        // The exporter also decodes its own plans to verify that they can travel.
        // As for scalar calls, both paths resolve only registered definitions.
        if inputs.len() > 1 {
            return plan_err!("Invalid external table input count");
        }
        let (id, call): (String, table::Call) = serde_json::from_slice(bytes)
            .map_err(|e| datafusion::common::DataFusionError::Plan(e.to_string()))?;
        let Some(def) = self.modules.get(&id) else {
            return plan_err!("Unapproved table function");
        };
        Ok(Arc::new(table::Node::try_new(
            G::table(def)?,
            call,
            inputs.first().cloned(),
            exprs,
        )?))
    }
    codec!(encode_udf, decode_udf, ScalarUDF, Scalar);
    codec!(encode_udaf, decode_udaf, AggregateUDF, Aggregate);
    codec!(encode_udwf, decode_udwf, WindowUDF, Window);
}

pub(crate) fn register<G: Guest>(
    state: &mut SessionState,
    modules: Modules<G>,
    access: Access,
    policy: G::Policy,
) -> Result<()>
where
    Registry<G>: HostCodec,
{
    G::validate(&modules)?;
    let registry = Arc::new(Registry::<G> { modules, access });

    if state.config().get_extension::<Registry<G>>().is_some()
        || state.config().get_extension::<G::Policy>().is_some()
    {
        return plan_err!("Guest registry or policy already installed");
    }
    // Some stateless codecs claim a call by name alone. Inspect our
    // concrete type or disjoint wire prefix before asking those codecs.
    let mut hosts = Hosts::of(state.config());
    hosts.0.insert(0, registry.clone());
    state.config_mut().set_extension(Arc::new(hosts));
    state.config_mut().set_extension(registry);
    state.config_mut().set_extension(Arc::new(policy));
    Ok(())
}
