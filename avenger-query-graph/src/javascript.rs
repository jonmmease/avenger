//! A graph can refer to checked modules by digest. A session must separately
//! approve those exact modules and the graph bytes before it can resolve them.
use avenger_chart_datafusion::codec::{HostCodec, Hosts};
use avenger_js::{Call, Definition, Kind, Policy, PROJECT_LIMIT, SOURCE_LIMIT};
use datafusion::{
    common::{
        plan_err,
        tree_node::{TreeNode, TreeNodeRecursion},
        Result,
    },
    execution::context::SessionState,
    logical_expr::{AggregateUDF, LogicalPlan, ScalarUDF, WindowUDF},
};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc};

pub type Modules = BTreeMap<String, Arc<Definition>>;
const PREFIX: &[u8] = b"\xfaAVJ\x01";
pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn inventory<'a>(plans: impl Iterator<Item = &'a LogicalPlan>) -> Result<Modules> {
    let mut modules = Modules::new();
    for plan in plans {
        plan.apply_with_subqueries(|node| {
            node.apply_expressions(|expr| {
                expr.apply(|e| {
                    if let Some(call) = Call::of(e) {
                        let def = &call.definition;
                        def.validate()?;
                        modules.entry(def.id()).or_insert_with(|| def.clone());
                    }
                    Ok(TreeNodeRecursion::Continue)
                })
            })
        })?;
    }
    validate(&modules)?;
    Ok(modules)
}

fn validate(modules: &Modules) -> Result<()> {
    let mut left = PROJECT_LIMIT;
    for (id, def) in modules {
        def.validate()?;
        let size = def.source.byte_len();
        if matches!(def.origin, avenger_js::Source::Pending(_))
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

#[derive(Debug)]
pub(crate) struct Registry {
    modules: Modules,
    graph: Option<String>,
}

impl Registry {
    pub(crate) fn matches(&self, ids: &[String], bytes: &[u8]) -> bool {
        self.graph.as_deref() == Some(&digest(bytes)) && self.modules.keys().eq(ids)
    }
    pub(crate) fn exports(&self, modules: &Modules) -> bool {
        self.graph.is_none() && &self.modules == modules
    }
    fn encode(&self, c: &Call) -> Result<Vec<u8>> {
        let id = c.definition.id();
        if self.modules.get(&id) != Some(&c.definition) {
            return plan_err!("Unknown JavaScript definition");
        }
        let mut bytes = PREFIX.to_vec();
        bytes.push(u8::from(c.respect_nulls));
        bytes.extend(id.as_bytes());
        Ok(bytes)
    }
    fn decode(&self, name: &str, kind: Kind, bytes: &[u8]) -> Result<Call> {
        let Some((&respect, id)) = bytes.split_first() else {
            return plan_err!("Missing JavaScript reference");
        };
        let Some(def) = std::str::from_utf8(id)
            .ok()
            .and_then(|id| self.modules.get(id))
        else {
            return plan_err!("Unapproved JavaScript reference");
        };
        if respect > 1
            || def.name != name
            || def.kind != kind
            || (respect == 1 && kind != Kind::Aggregate)
        {
            return plan_err!("Invalid JavaScript reference for {name}");
        }
        Ok(def.call(respect == 1))
    }
}

macro_rules! codec {
    ($enc:ident, $dec:ident, $ty:ident, $kind:ident) => {
        fn $enc(&self, f: &$ty) -> Option<Result<Vec<u8>>> {
            Some(self.encode(f.inner().downcast_ref::<Call>()?))
        }
        fn $dec(&self, name: &str, bytes: &[u8]) -> Option<Result<Arc<$ty>>> {
            Some(
                self.decode(name, Kind::$kind, bytes.strip_prefix(PREFIX)?)
                    .map(|call| Arc::new($ty::from(call))),
            )
        }
    };
}
impl HostCodec for Registry {
    fn name(&self) -> &str {
        "avenger-javascript-v1"
    }
    codec!(encode_udf, decode_udf, ScalarUDF, Scalar);
    codec!(encode_udaf, decode_udaf, AggregateUDF, Aggregate);
    codec!(encode_udwf, decode_udwf, WindowUDF, Window);
}

/// Install on a fresh destination session. Pass None for an exporter, or
/// the SHA-256 from the host's trusted manifest for one permitted file.
pub fn install(
    state: &mut SessionState,
    modules: Modules,
    graph: Option<String>,
    policy: Policy,
) -> Result<()> {
    validate(&modules)?;
    let registry = Arc::new(Registry { modules, graph });

    if state.config().get_extension::<Registry>().is_some() {
        return plan_err!("JavaScript registry already installed");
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

/// Chart capabilities admitted by an isolated JavaScript publication.
/// The renderer must not resolve external resources on a guest's behalf.
pub fn publication_safe(chart: &avenger_chart::Chart) -> bool {
    use avenger_chart::proto::{self, node::Node, plot::Coord};
    fn plot(p: &proto::Plot) -> bool {
        let local = match &p.coord {
            Some(Coord::Cartesian(c)) => c
                .layers
                .iter()
                .all(|l| !matches!(&l.mark, Some(proto::cartesian_layer::Mark::Image(_)))),
            Some(Coord::Geo(g)) => {
                g.options.as_ref().is_none_or(|o| o.tiles.is_none())
                    && g.layers
                        .iter()
                        .all(|l| !matches!(&l.mark, Some(proto::geo_layer::Mark::Image(_))))
            }
            Some(Coord::Polar(_)) => true,
            None => false,
        };
        local && p.guides.iter().all(plot)
    }
    fn node(n: &proto::Node) -> bool {
        match &n.node {
            Some(Node::Plot(p)) => plot(p),
            Some(Node::Concat(c)) => c.children.iter().all(node),
            Some(Node::Wrap(w)) => w.children.iter().all(node),
            Some(Node::Widget(_) | Node::Empty(_)) => true,
            None => false,
        }
    }
    node(chart.root())
}
