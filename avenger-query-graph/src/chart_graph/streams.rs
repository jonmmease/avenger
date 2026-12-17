//! Serialized producer definitions contain only schema scans and expressions.
//! A graph always starts with new queues, counters and matcher state.
use super::*;
use avenger_datafusion_transforms::codec::{decode_pattern, encode_pattern};
use avenger_streaming::{
    declaration::{MatchOutput, Recognition, Stream},
    producer::Producers,
};
use datafusion::datasource::empty::EmptyTable;
use proto::{RecognitionFile, StreamFile, StreamPlanFile, StreamReaderFile};

struct Plans<'a>(&'a SessionState);
impl Plans<'_> {
    fn encode(&self, plan: &LogicalPlan) -> Result<StreamPlanFile> {
        let mut provider = None;
        let plan = plan
            .clone()
            .transform_up(|node| match node {
                LogicalPlan::TableScan(ref scan) => {
                    if provider.is_some() {
                        return plan_err!("Only one input per stream stage");
                    }
                    provider = Some(source_as_provider(&scan.source)?);
                    Ok(Transformed::no(node))
                }
                LogicalPlan::EmptyRelation(e) => {
                    if provider.is_some() {
                        return plan_err!("Only one input per stream stage");
                    }
                    let fields = e
                        .schema
                        .fields()
                        .iter()
                        .enumerate()
                        .map(|(i, f)| f.as_ref().clone().with_name(format!("c{i}")))
                        .collect::<Vec<_>>();
                    let source = Arc::new(EmptyTable::new(Arc::new(Schema::new(fields))));
                    provider = Some(source.clone());
                    let plan = datafusion::logical_expr::LogicalPlanBuilder::scan(
                        "_output",
                        provider_as_source(source),
                        None,
                    )?
                    .project(e.schema.columns().into_iter().enumerate().map(|(i, c)| {
                        Expr::Column(Column::new(Some("_output"), format!("c{i}")))
                            .alias_qualified(c.relation, c.name)
                    }))?
                    .build()?;
                    Ok(Transformed::yes(plan))
                }
                _ => Ok(Transformed::no(node)),
            })?
            .data;
        let provider = provider.ok_or_else(|| invalid("missing stream input"))?;
        let input = schema_bytes(&provider.schema())?;
        let codec = PlanCodec::new(Hosts::of(self.0.config()), vec![]);
        let plan = codec.encode(&plan)?;
        Ok(StreamPlanFile { input, plan })
    }
    fn decode(&self, file: Option<&StreamPlanFile>, aggregate: bool) -> Result<LogicalPlan> {
        let file = file.ok_or_else(|| invalid("missing stream program"))?;
        let schema = schema_of(&file.input)?;
        let codec = PlanCodec::new(Hosts::of(self.0.config()), vec![]);
        let plan = codec.decode(&file.plan, &TaskContext::from(self.0))?;
        let mut scans = 0;
        plan.apply_with_subqueries(|node| {
            match node {
                LogicalPlan::Projection(_) | LogicalPlan::Filter(_) => (),
                LogicalPlan::Aggregate(_) if aggregate => (),
                LogicalPlan::TableScan(scan)
                    if source_as_provider(&scan.source)?
                        .downcast_ref::<EmptyTable>()
                        .is_some()
                        && scan.source.schema() == schema
                        && scan.projection.is_none()
                        && scan.filters.is_empty()
                        && scan.fetch.is_none() =>
                {
                    scans += 1
                }
                _ => {
                    return Err(invalid(format!(
                        "invalid operation in an event stream: {}",
                        node.display()
                    )))
                }
            }
            for expression in node.expressions() {
                expression.apply(|e| {
                    match e {
                        Expr::ScalarFunction(f)
                            if f.func.signature().volatility != Volatility::Immutable =>
                        {
                            return Err(invalid("mutable stream function"))
                        }
                        Expr::AggregateFunction(f)
                            if !aggregate
                                || !matches!(
                                    f.func.name().to_ascii_lowercase().as_str(),
                                    "first_value"
                                        | "last_value"
                                        | "min"
                                        | "max"
                                        | "count"
                                        | "first"
                                        | "last"
                                ) =>
                        {
                            return Err(invalid("invalid measure"))
                        }
                        Expr::Placeholder(_)
                        | Expr::ScalarVariable(..)
                        | Expr::OuterReferenceColumn(..)
                        | Expr::WindowFunction(_)
                        | Expr::Unnest(_)
                        | Expr::ScalarSubquery(_)
                        | Expr::InSubquery(_)
                        | Expr::Exists(_) => return Err(invalid("invalid stream expression")),
                        _ => (),
                    }
                    Ok(TreeNodeRecursion::Continue)
                })?;
            }
            Ok(TreeNodeRecursion::Continue)
        })?;
        if scans != 1 {
            return Err(invalid("expected one stream input"));
        }
        Ok(plan)
    }
}

pub(super) fn encode(
    sources: &[Arc<Producer>],
    readers: &[&NewEvents],
    state: &SessionState,
) -> Result<(Vec<StreamFile>, Vec<StreamReaderFile>)> {
    let codec = Plans(state);
    let index = |source: &Arc<Producer>| {
        sources
            .iter()
            .position(|s| Arc::ptr_eq(s, source))
            .map(|i| i as u32)
            .ok_or_else(|| invalid("missing stream"))
    };
    let mut streams = vec![];
    for source in sources {
        let s = &source.spec;
        let recognition = match &s.recognition {
            Some(m) => {
                let (live, classifier, measures) = match &m.output {
                    MatchOutput::Live { classifier } => (true, classifier.clone(), None),
                    MatchOutput::Completed(plan) => (false, None, Some(codec.encode(plan)?)),
                };
                Some(RecognitionFile {
                    input: Some(codec.encode(&m.input)?),
                    predicates: Some(codec.encode(&m.defined)?),
                    previous: m.previous.iter().map(|&i| i as u32).collect(),
                    labels: m.names.clone(),
                    pattern: encode_pattern(&m.pattern),
                    measures,
                    live,
                    classifier,
                })
            }
            None => None,
        };
        streams.push(StreamFile {
            name: s.name.clone(),
            sources: source.inputs().iter().map(index).collect::<Result<_>>()?,
            alignment: s
                .align
                .iter()
                .map(|plan| codec.encode(plan))
                .collect::<Result<_>>()?,
            projection: Some(codec.encode(&s.plan)?),
            schema: schema_bytes(&s.schema)?,
            recognition,
        });
    }
    let readers = readers
        .iter()
        .map(|r| {
            Ok(StreamReaderFile {
                source: r.source.as_ref().map(index).transpose()?,
            })
        })
        .collect::<Result<_>>()?;
    Ok((streams, readers))
}

pub(super) fn decode(
    files: &[StreamFile],
    readers: &[StreamReaderFile],
    log: Option<&EventQueue>,
    state: &SessionState,
) -> Result<Vec<NewEvents>> {
    if files.is_empty() && readers.is_empty() {
        return Ok(vec![]);
    }
    let log = log.ok_or_else(|| invalid("a stream graph needs a raw source"))?;
    let codec = Plans(state);
    let mut names = BTreeSet::new();
    let mut sources = Vec::<Arc<Stream>>::new();
    for file in files {
        if file.name.is_empty() || !names.insert(file.name.to_ascii_lowercase()) {
            return Err(invalid("duplicate stream name"));
        }
        let mut seen = BTreeSet::new();
        let inputs = file
            .sources
            .iter()
            .map(|&i| {
                if !seen.insert(i) {
                    return Err(invalid("duplicate source in a merge"));
                }
                sources
                    .get(i as usize)
                    .cloned()
                    .ok_or_else(|| invalid("stream inputs must precede the declaration"))
            })
            .collect::<Result<Vec<_>>>()?;
        let align = file
            .alignment
            .iter()
            .map(|p| codec.decode(Some(p), false))
            .collect::<Result<Vec<_>>>()?;
        if (inputs.len() > 1 && align.len() != inputs.len())
            || (inputs.len() <= 1 && !align.is_empty())
        {
            return Err(invalid("invalid merge projections"));
        }
        let plan = codec.decode(file.projection.as_ref(), false)?;
        let schema = schema_of(&file.schema)?;
        if schema.fields().len() != plan.schema().fields().len() + 1
            || schema.field(0).name() != "seq"
            || schema.field(0).is_nullable()
            || schema.field(0).data_type() != &DataType::Int64
            || schema.fields()[1..]
                .iter()
                .zip(plan.schema().fields())
                .any(|(a, b)| a.data_type() != b.data_type())
        {
            return Err(invalid("stream schema and projection disagree"));
        }
        let recognition = match &file.recognition {
            None => None,
            Some(m) => {
                let input = codec.decode(m.input.as_ref(), false)?;
                let defined = codec.decode(m.predicates.as_ref(), false)?;
                let previous = m.previous.iter().map(|&i| i as usize).collect::<Vec<_>>();
                if previous.iter().any(|&i| i >= input.schema().fields().len())
                    || defined.schema().fields().len() != m.labels.len()
                    || defined
                        .schema()
                        .fields()
                        .iter()
                        .any(|f| f.data_type() != &DataType::Boolean)
                {
                    return Err(invalid("invalid event matcher columns"));
                }
                let pattern = decode_pattern(&m.pattern, m.labels.len())?;
                let output = match (m.live, &m.measures, &m.classifier) {
                    (true, None, classifier) => MatchOutput::Live {
                        classifier: classifier.clone(),
                    },
                    (false, Some(p), None) => MatchOutput::Completed(codec.decode(Some(p), true)?),
                    _ => return Err(invalid("inconsistent matcher output")),
                };
                Some(Recognition {
                    input,
                    defined,
                    previous,
                    names: m.labels.clone(),
                    pattern,
                    output,
                })
            }
        };
        sources.push(Arc::new(Stream {
            name: file.name.clone(),
            inputs,
            align,
            plan,
            schema,
            recognition,
        }));
    }
    let mut producers = Producers::default();
    let mut order = vec![];
    let result = readers
        .iter()
        .map(|reader| match reader.source {
            None => NewEvents::new(log),
            Some(index) => {
                let spec = sources
                    .get(index as usize)
                    .ok_or_else(|| invalid("invalid unread stream index"))?;
                let source = producers.resolve(spec)?;
                source.register(&mut order);
                NewEvents::derived(source)
            }
        })
        .collect::<Result<Vec<_>>>()?;
    if order.len() != sources.len() {
        return Err(invalid("unreachable stream in graph"));
    }
    Ok(result)
}

impl ChartGraph {
    /// Compare the resolved inputs and model, excluding presentation plans.
    /// Include the expression trees after expansion, reader ownership, merge
    /// order and panel bindings. No cursor or current model value belongs here.
    pub(super) fn stream_identity(&self) -> Vec<String> {
        let mut identity = vec![
            format!("{:?}", self.selections),
            format!("{:?}", self.variables),
        ];
        let show = |p: &LogicalPlan| p.display_indent_schema().to_string();
        let mut sources = self.producers().to_vec();
        sources.sort_by(|a, b| a.spec.name.cmp(&b.spec.name));
        for p in sources {
            let s = &p.spec;
            let upstream = s.inputs.iter().map(|u| u.name.as_str()).collect::<Vec<_>>();
            identity.push(format!(
                "{:?} {:?} {:?} {}",
                s.name,
                upstream,
                s.schema,
                show(&s.plan)
            ));
            identity.extend(s.align.iter().map(show));
            if let Some(m) = &s.recognition {
                identity.push(format!(
                    "{:?} {:?} {:?} {} {}",
                    m.names,
                    m.pattern,
                    m.previous,
                    show(&m.input),
                    show(&m.defined)
                ));
                identity.push(match &m.output {
                    MatchOutput::Completed(plan) => show(plan),
                    MatchOutput::Live { classifier } => format!("live {classifier:?}"),
                });
            }
        }
        let reader = |r: &Option<NewEvents>| {
            r.as_ref()
                .map(|r| r.source.as_ref().map(|s| s.spec.name.clone()))
        };
        for v in &self.values {
            identity.push(format!(
                "{} {} {:?} {:?} {:?}",
                v.name,
                v.placeholder,
                v.schedule,
                reader(&v.new_events),
                v.first
            ));
        }
        for t in &self.tables {
            identity.push(format!(
                "{} {:?} {:?} {:?}",
                t.name,
                t.schedule,
                reader(&t.new_events),
                t.rows.schema()
            ));
        }
        for w in &self.writers {
            identity.push(format!(
                "{:?} {} {}",
                w.recipe, w.values_before, w.tables_before
            ));
        }
        match &self.source {
            Source::Live {
                values, scheduled, ..
            } => identity.extend(values.iter().chain(scheduled).map(show)),
            Source::Baked {
                values, scheduled, ..
            } => identity.extend(values.iter().chain(scheduled).flatten().map(show)),
        }
        identity
    }
}
