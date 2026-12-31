//! Serialized producer definitions contain only schema scans and expressions.
//! A graph always starts with new queues, counters and matcher state.
use super::*;
use avenger_datafusion_transforms::codec::{decode_pattern, encode_pattern};
use avenger_streaming::{
    declaration::{Debounce, MatchOutput, Recognition, Stream, StreamSource},
    producer::Producers,
};
use datafusion::datasource::empty::EmptyTable;
use proto::{
    DebounceFile, PreviousColumn, RecognitionFile, StreamFile, StreamPlanFile, StreamReaderFile,
    StreamSourceKind,
};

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
                        Expr::AggregateFunction(f) => {
                            let name = f.func.name().to_ascii_lowercase();
                            let allowed_name = matches!(
                                name.as_str(),
                                "first_value"
                                    | "last_value"
                                    | "min"
                                    | "max"
                                    | "count"
                                    | "sum"
                                    | "avg"
                                    | "first"
                                    | "last"
                            );
                            let ordered_ok = matches!(
                                name.as_str(),
                                "first_value" | "last_value" | "first" | "last"
                            ) || (f.params.order_by.is_empty()
                                && f.params.null_treatment.is_none());
                            if !aggregate || !allowed_name || f.params.distinct || !ordered_ok {
                                return Err(invalid("invalid measure"));
                            }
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
        let source_kind = match s.source {
            StreamSource::Derived => StreamSourceKind::StreamSourceDerived,
            StreamSource::Writable => StreamSourceKind::StreamSourceWritable,
            StreamSource::Changes => StreamSourceKind::StreamSourceChanges,
        };
        if s.source != StreamSource::Derived {
            streams.push(StreamFile {
                name: s.name.clone(),
                sources: vec![],
                alignment: vec![],
                projection: None,
                schema: schema_bytes(&s.schema)?,
                recognition: None,
                debounce: None,
                source_kind: source_kind.into(),
            });
            continue;
        }
        let recognition = match &s.recognition {
            Some(m) => {
                let (live, measures) = match &m.output {
                    MatchOutput::Live(plan) => {
                        (true, plan.as_ref().map(|p| codec.encode(p)).transpose()?)
                    }
                    MatchOutput::Completed(plan) => (false, Some(codec.encode(plan)?)),
                };
                Some(RecognitionFile {
                    input: Some(codec.encode(&m.input)?),
                    predicates: Some(codec.encode(&m.defined)?),
                    previous: m
                        .previous
                        .iter()
                        .map(|&(column, offset)| PreviousColumn {
                            column: column as u32,
                            offset: offset as u32,
                        })
                        .collect(),
                    labels: m.names.clone(),
                    pattern: encode_pattern(&m.pattern),
                    measures,
                    live,
                    partition: m.partition.as_ref().map(|p| codec.encode(p)).transpose()?,
                })
            }
            None => None,
        };
        let debounce = match &s.debounce {
            Some(d) => Some(DebounceFile {
                wait_ms: d.wait_ms,
                max_wait_ms: d.max_wait_ms,
                leading: d.leading,
                trailing: d.trailing,
                partition: d.partition.as_ref().map(|p| codec.encode(p)).transpose()?,
                flush: d.flush.as_ref().map(|p| codec.encode(p)).transpose()?,
                max_partitions: d.max_partitions as u32,
            }),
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
            debounce,
            source_kind: source_kind.into(),
        });
    }
    let readers = readers
        .iter()
        .map(|r| {
            Ok(StreamReaderFile {
                source: r.source.as_ref().map(index).transpose()?,
                with_origin: r.with_origin(),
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
) -> Result<(Vec<Arc<Producer>>, Vec<NewEvents>)> {
    if files.is_empty() && readers.is_empty() {
        return Ok((vec![], vec![]));
    }
    let codec = Plans(state);
    let mut names = BTreeSet::new();
    let mut sources = Vec::<Arc<Stream>>::new();
    for file in files {
        if file.name.is_empty() || !names.insert(file.name.to_ascii_lowercase()) {
            return Err(invalid("duplicate stream name"));
        }
        let source_kind = match StreamSourceKind::try_from(file.source_kind) {
            Ok(StreamSourceKind::StreamSourceDerived) => StreamSource::Derived,
            Ok(StreamSourceKind::StreamSourceWritable) => StreamSource::Writable,
            Ok(StreamSourceKind::StreamSourceChanges) => StreamSource::Changes,
            Err(_) => return Err(invalid("unknown stream source kind")),
        };
        let schema = schema_of(&file.schema)?;
        if schema.fields().is_empty()
            || schema.field(0).name() != "seq"
            || schema.field(0).is_nullable()
            || schema.field(0).data_type() != &DataType::Int64
        {
            return Err(invalid("stream schema must start with non-null INT64 seq"));
        }
        if source_kind != StreamSource::Derived {
            if !file.sources.is_empty()
                || !file.alignment.is_empty()
                || file.projection.is_some()
                || file.recognition.is_some()
                || file.debounce.is_some()
            {
                return Err(invalid(
                    "writable or change stream cannot carry derived plans",
                ));
            }
            let spec = match source_kind {
                StreamSource::Writable => Stream::writable(file.name.clone(), schema),
                StreamSource::Changes => Stream::changes(file.name.clone(), schema),
                StreamSource::Derived => unreachable!(),
            };
            sources.push(Arc::new(spec));
            continue;
        }
        if file.sources.is_empty() && log.is_none() {
            return Err(invalid(
                "a stream graph reading raw events needs a raw source",
            ));
        }
        let inputs = file
            .sources
            .iter()
            .map(|&i| {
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
        if schema.fields().len() != plan.schema().fields().len() + 1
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
                let partition = m
                    .partition
                    .as_ref()
                    .map(|p| codec.decode(Some(p), false))
                    .transpose()?;
                if let Some(part) = &partition {
                    if !partition_input_matches(part, &input)
                        || avenger_streaming::producer::partition_key_converter(
                            part.schema().as_arrow(),
                        )
                        .is_err()
                    {
                        return Err(invalid("invalid event matcher partition keys"));
                    }
                }
                let defined = codec.decode(m.predicates.as_ref(), false)?;
                let previous = m
                    .previous
                    .iter()
                    .map(|p| (p.column as usize, p.offset as usize))
                    .collect::<Vec<_>>();
                let mut seen_prev = BTreeSet::new();
                if previous.iter().any(|&(col, offset)| {
                    col >= input.schema().fields().len()
                        || !(1..=avenger_streaming::declaration::MAX_PREV_OFFSET).contains(&offset)
                        || !seen_prev.insert((col, offset))
                }) || !defined_input_matches(&defined, &input, &previous)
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
                let output = match (m.live, &m.measures) {
                    (true, None) => MatchOutput::Live(None),
                    (true, Some(p)) => {
                        let measures = codec.decode(Some(p), true)?;
                        if !measures_input_matches(&measures, &input, partition.as_ref(), true) {
                            return Err(invalid("invalid event matcher measures input"));
                        }
                        MatchOutput::Live(Some(measures))
                    }
                    (false, Some(p)) => {
                        let measures = codec.decode(Some(p), true)?;
                        if !measures_input_matches(&measures, &input, partition.as_ref(), false) {
                            return Err(invalid("invalid event matcher measures input"));
                        }
                        MatchOutput::Completed(measures)
                    }
                    (false, None) => return Err(invalid("inconsistent matcher output")),
                };
                if !matcher_output_matches_plan(&plan, &input, &output) {
                    return Err(invalid(
                        "stream projection disagrees with event matcher output",
                    ));
                }
                Some(Recognition {
                    input,
                    partition,
                    defined,
                    previous,
                    names: m.labels.clone(),
                    pattern,
                    output,
                })
            }
        };
        let debounce = match &file.debounce {
            None => None,
            Some(d) => {
                if recognition.is_some() {
                    return Err(invalid("stream cannot combine recognition and debounce"));
                }
                if inputs.len() > 1 {
                    return Err(invalid("debounce expects a single input stream"));
                }
                if !d.leading && !d.trailing {
                    return Err(invalid("debounce requires leading or trailing"));
                }
                if let Some(mw) = d.max_wait_ms {
                    if mw < d.wait_ms {
                        return Err(invalid("debounce max_wait_ms must be >= wait_ms"));
                    }
                }
                if d.max_partitions == 0 {
                    return Err(invalid("debounce max_partitions must be >= 1"));
                }
                let expected_fields = if let Some(input) = inputs.first() {
                    input.schema.fields()
                } else {
                    let mut node = &plan;
                    while let [child] = node.inputs().as_slice() {
                        node = child;
                    }
                    node.schema().as_arrow().fields()
                };
                let partition = d
                    .partition
                    .as_ref()
                    .map(|p| codec.decode(Some(p), false))
                    .transpose()?;
                if let Some(part) = &partition {
                    if !debounce_program_input_matches(part, expected_fields)
                        || part.schema().fields().len() != 1
                        || avenger_streaming::producer::partition_key_converter(
                            part.schema().as_arrow(),
                        )
                        .is_err()
                    {
                        return Err(invalid("invalid debounce partition plan"));
                    }
                }
                let flush = d
                    .flush
                    .as_ref()
                    .map(|p| codec.decode(Some(p), false))
                    .transpose()?;
                if let Some(fl) = &flush {
                    if !debounce_program_input_matches(fl, expected_fields)
                        || fl.schema().fields().len() != 1
                        || !matches!(
                            fl.schema().field(0).data_type(),
                            DataType::Boolean | DataType::Null
                        )
                    {
                        return Err(invalid("invalid debounce flush plan"));
                    }
                }
                Some(Debounce {
                    wait_ms: d.wait_ms,
                    max_wait_ms: d.max_wait_ms,
                    leading: d.leading,
                    trailing: d.trailing,
                    partition,
                    flush,
                    max_partitions: d.max_partitions as usize,
                })
            }
        };
        sources.push(Arc::new(Stream {
            name: file.name.clone(),
            source: StreamSource::Derived,
            inputs,
            align,
            plan,
            schema,
            recognition,
            debounce,
        }));
    }
    let mut producers = Producers::default();
    let mut resolved = Vec::with_capacity(sources.len());
    for spec in &sources {
        resolved.push(producers.resolve(spec)?);
    }
    let result = readers
        .iter()
        .map(|reader| match reader.source {
            None => {
                let log = log.ok_or_else(|| invalid("a stream graph needs a raw source"))?;
                NewEvents::new_with_origin(log, reader.with_origin)
            }
            Some(index) => {
                let source = resolved
                    .get(index as usize)
                    .cloned()
                    .ok_or_else(|| invalid("invalid unread stream index"))?;
                NewEvents::derived_with_origin(source, reader.with_origin)
            }
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((resolved, result))
}

fn defined_input_matches(
    defined: &LogicalPlan,
    input: &LogicalPlan,
    previous: &[(usize, usize)],
) -> bool {
    let mut node = defined;
    while let [child] = node.inputs().as_slice() {
        node = child;
    }
    let scan_fields = node.schema().fields();
    let in_fields = input.schema().fields();
    if scan_fields.len() != in_fields.len() + previous.len() {
        return false;
    }
    for (scan_field, in_field) in scan_fields.iter().zip(in_fields.iter()) {
        if scan_field.data_type() != in_field.data_type() {
            return false;
        }
    }
    for (scan_field, &(col, _)) in scan_fields[in_fields.len()..].iter().zip(previous.iter()) {
        if scan_field.data_type() != in_fields[col].data_type() || !scan_field.is_nullable() {
            return false;
        }
    }
    true
}

fn partition_input_matches(partition: &LogicalPlan, input: &LogicalPlan) -> bool {
    let mut node = partition;
    loop {
        match node {
            LogicalPlan::Projection(p) => node = &p.input,
            LogicalPlan::TableScan(_) => break,
            _ => return false,
        }
    }
    let scan_fields = node.schema().fields();
    let in_fields = input.schema().fields();
    scan_fields.len() == in_fields.len()
        && scan_fields
            .iter()
            .zip(in_fields.iter())
            .all(|(s, i)| s.data_type() == i.data_type() && (s.is_nullable() || !i.is_nullable()))
}

fn debounce_program_input_matches(
    program: &LogicalPlan,
    in_fields: &datafusion::arrow::datatypes::Fields,
) -> bool {
    let mut node = program;
    loop {
        match node {
            LogicalPlan::Projection(p) => node = &p.input,
            LogicalPlan::TableScan(_) => break,
            _ => return false,
        }
    }
    let scan_fields = node.schema().as_arrow().fields();
    scan_fields.len() == in_fields.len()
        && scan_fields
            .iter()
            .zip(in_fields.iter())
            .all(|(s, i)| s.data_type() == i.data_type() && (s.is_nullable() || !i.is_nullable()))
}

fn measures_input_matches(
    measures: &LogicalPlan,
    input: &LogicalPlan,
    partition: Option<&LogicalPlan>,
    live: bool,
) -> bool {
    let mut node = measures;
    while let [child] = node.inputs().as_slice() {
        node = child;
    }
    let scan_fields = node.schema().fields();
    let in_fields = input.schema().fields();
    let p_len = in_fields.len();
    if scan_fields.len() < p_len
        || scan_fields[..p_len]
            .iter()
            .zip(in_fields.iter())
            .any(|(a, b)| a.data_type() != b.data_type())
    {
        return false;
    }
    match (live, partition) {
        (true, _) | (false, None) => {
            scan_fields.len() == p_len + 3
                && scan_fields[p_len].data_type() == &DataType::Int64
                && !scan_fields[p_len].is_nullable()
                && scan_fields[p_len + 1].data_type() == &DataType::Int64
                && !scan_fields[p_len + 1].is_nullable()
                && scan_fields[p_len + 2].data_type() == &DataType::Utf8
                && !scan_fields[p_len + 2].is_nullable()
        }
        (false, Some(part)) => {
            let part_fields = part.schema().fields();
            let k = part_fields.len();
            scan_fields.len() == p_len + k + 4
                && scan_fields[p_len..p_len + k]
                    .iter()
                    .zip(part_fields.iter())
                    .all(|(a, b)| {
                        a.data_type() == b.data_type() && (a.is_nullable() || !b.is_nullable())
                    })
                && scan_fields[p_len + k].data_type() == &DataType::Int64
                && !scan_fields[p_len + k].is_nullable()
                && scan_fields[p_len + k + 1].data_type() == &DataType::Int64
                && !scan_fields[p_len + k + 1].is_nullable()
                && scan_fields[p_len + k + 2].data_type() == &DataType::Utf8
                && !scan_fields[p_len + k + 2].is_nullable()
                && scan_fields[p_len + k + 3].data_type() == &DataType::Int64
                && !scan_fields[p_len + k + 3].is_nullable()
        }
    }
}

fn matcher_output_matches_plan(
    plan: &LogicalPlan,
    input: &LogicalPlan,
    output: &MatchOutput,
) -> bool {
    let mut node = plan;
    while let [child] = node.inputs().as_slice() {
        node = child;
    }
    let plan_in = node.schema().fields();
    match output {
        MatchOutput::Live(None) => {
            let expected = input.schema().fields();
            plan_in.len() == expected.len()
                && plan_in
                    .iter()
                    .zip(expected.iter())
                    .all(|(a, b)| a.data_type() == b.data_type())
        }
        MatchOutput::Live(Some(measures)) => {
            let in_fields = input.schema().fields();
            let m_fields = measures.schema().fields();
            plan_in.len() == in_fields.len() + m_fields.len()
                && plan_in
                    .iter()
                    .zip(in_fields.iter().chain(m_fields.iter()))
                    .all(|(a, b)| a.data_type() == b.data_type())
        }
        MatchOutput::Completed(measures) => {
            let m_fields = measures.schema().fields();
            if m_fields.is_empty() {
                return false;
            }
            let visible = &m_fields[..m_fields.len() - 1];
            plan_in.len() == visible.len()
                && plan_in
                    .iter()
                    .zip(visible.iter())
                    .all(|(a, b)| a.data_type() == b.data_type())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use avenger_datafusion_transforms::match_recognize::Pattern;
    use datafusion::logical_expr::{col, LogicalPlanBuilder};

    fn sample_stream(
        state: &SessionState,
        previous: Vec<PreviousColumn>,
        extra_nullable: bool,
        extra_count: usize,
    ) -> StreamFile {
        let codec = Plans(state);
        let base_schema = Arc::new(Schema::new(vec![
            Field::new("seq", DataType::Int64, false),
            Field::new("x", DataType::Int64, true),
        ]));
        let input = LogicalPlanBuilder::scan(
            "t",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .build()
        .unwrap();
        let mut def_fields = base_schema.fields().to_vec();
        for i in 0..extra_count {
            def_fields.push(Arc::new(Field::new(
                format!("p{i}"),
                DataType::Int64,
                extra_nullable,
            )));
        }
        let defined = LogicalPlanBuilder::scan(
            "d",
            provider_as_source(Arc::new(EmptyTable::new(Arc::new(Schema::new(def_fields))))),
            None,
        )
        .unwrap()
        .project(vec![col("x").is_not_null().alias("a")])
        .unwrap()
        .build()
        .unwrap();
        let projection = LogicalPlanBuilder::scan(
            "o",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .project(vec![col("x")])
        .unwrap()
        .build()
        .unwrap();
        StreamFile {
            name: "s".into(),
            sources: vec![],
            alignment: vec![],
            projection: Some(codec.encode(&projection).unwrap()),
            schema: schema_bytes(&base_schema).unwrap(),
            recognition: Some(RecognitionFile {
                input: Some(codec.encode(&input).unwrap()),
                predicates: Some(codec.encode(&defined).unwrap()),
                previous,
                labels: vec!["a".into()],
                pattern: encode_pattern(&Pattern::Variable(0)),
                measures: None,
                live: true,
                partition: None,
            }),
            debounce: None,
            source_kind: StreamSourceKind::StreamSourceDerived.into(),
        }
    }

    #[test]
    fn decode_validates_previous_column_offsets_duplicates_and_defined_schema() {
        let ctx = datafusion::prelude::SessionContext::new();
        let state = ctx.state();
        let log = EventQueue::new(Arc::new(Schema::new(vec![Field::new(
            "x",
            DataType::Int64,
            true,
        )])))
        .unwrap();
        let readers = [StreamReaderFile {
            source: Some(0),
            with_origin: false,
        }];

        let ok = sample_stream(
            &state,
            vec![
                PreviousColumn {
                    column: 1,
                    offset: 3,
                },
                PreviousColumn {
                    column: 1,
                    offset: 16,
                },
            ],
            true,
            2,
        );
        assert!(decode(&[ok], &readers, Some(&log), &state).is_ok());

        for bad in [
            sample_stream(
                &state,
                vec![PreviousColumn {
                    column: 1,
                    offset: 0,
                }],
                true,
                1,
            ),
            sample_stream(
                &state,
                vec![PreviousColumn {
                    column: 1,
                    offset: 17,
                }],
                true,
                1,
            ),
            sample_stream(
                &state,
                vec![PreviousColumn {
                    column: 2,
                    offset: 1,
                }],
                true,
                1,
            ),
            sample_stream(
                &state,
                vec![
                    PreviousColumn {
                        column: 1,
                        offset: 2,
                    },
                    PreviousColumn {
                        column: 1,
                        offset: 2,
                    },
                ],
                true,
                2,
            ),
            sample_stream(
                &state,
                vec![PreviousColumn {
                    column: 1,
                    offset: 2,
                }],
                false,
                1,
            ),
            sample_stream(
                &state,
                vec![PreviousColumn {
                    column: 1,
                    offset: 2,
                }],
                true,
                0,
            ),
        ] {
            assert!(
                decode(&[bad], &readers, Some(&log), &state).is_err(),
                "expected invalid RecognitionFile to be rejected"
            );
        }
    }

    #[test]
    fn decode_rejects_disallowed_measure_aggregates_and_modifiers() {
        use datafusion::{
            functions_aggregate::{average::avg_udaf, first_last::first_value_udaf, sum::sum_udaf},
            logical_expr::{
                expr::{AggregateFunction, AggregateFunctionParams, NullTreatment},
                SortExpr,
            },
        };
        let ctx = datafusion::prelude::SessionContext::new();
        let state = ctx.state();
        let codec = Plans(&state);
        let schema = Arc::new(Schema::new(vec![
            Field::new("m", DataType::Int64, false),
            Field::new("x", DataType::Int64, true),
        ]));
        let plan_with = |agg: AggregateFunction| {
            let scan = LogicalPlanBuilder::scan(
                "t",
                provider_as_source(Arc::new(EmptyTable::new(schema.clone()))),
                None,
            )
            .unwrap()
            .aggregate(vec![col("m")], vec![Expr::AggregateFunction(agg)])
            .unwrap()
            .build()
            .unwrap();
            codec.encode(&scan).unwrap()
        };

        // Allowed: SUM(x), AVG(x), FIRST_VALUE(x ORDER BY m IGNORE NULLS)
        for ok_agg in [
            AggregateFunction::new_udf(sum_udaf(), vec![col("x")], false, None, vec![], None),
            AggregateFunction::new_udf(avg_udaf(), vec![col("x")], false, None, vec![], None),
            AggregateFunction {
                func: first_value_udaf(),
                params: AggregateFunctionParams {
                    args: vec![col("x")],
                    distinct: false,
                    filter: None,
                    order_by: vec![SortExpr::new(col("m"), true, true)],
                    null_treatment: Some(NullTreatment::IgnoreNulls),
                },
            },
        ] {
            assert!(codec.decode(Some(&plan_with(ok_agg)), true).is_ok());
        }

        // Rejected: SUM(DISTINCT x), SUM(x ORDER BY m), SUM(x IGNORE NULLS), FIRST_VALUE(DISTINCT x)
        for bad_agg in [
            AggregateFunction::new_udf(sum_udaf(), vec![col("x")], true, None, vec![], None),
            AggregateFunction::new_udf(
                sum_udaf(),
                vec![col("x")],
                false,
                None,
                vec![SortExpr::new(col("m"), true, true)],
                None,
            ),
            AggregateFunction::new_udf(
                sum_udaf(),
                vec![col("x")],
                false,
                None,
                vec![],
                Some(NullTreatment::IgnoreNulls),
            ),
            AggregateFunction::new_udf(
                first_value_udaf(),
                vec![col("x")],
                true,
                None,
                vec![SortExpr::new(col("m"), true, true)],
                Some(NullTreatment::IgnoreNulls),
            ),
        ] {
            assert!(
                codec.decode(Some(&plan_with(bad_agg)), true).is_err(),
                "expected invalid stream measure aggregate to be rejected"
            );
        }
    }

    #[test]
    fn decode_validates_live_measure_plans_and_schemas() {
        use datafusion::functions_aggregate::sum::sum_udaf;
        use datafusion::logical_expr::{expr::AggregateFunction, lit};

        let ctx = datafusion::prelude::SessionContext::new();
        let state = ctx.state();
        let codec = Plans(&state);
        let log = EventQueue::new(Arc::new(Schema::new(vec![Field::new(
            "x",
            DataType::Int64,
            true,
        )])))
        .unwrap();
        let readers = [StreamReaderFile {
            source: Some(0),
            with_origin: false,
        }];

        let base_schema = Arc::new(Schema::new(vec![
            Field::new("seq", DataType::Int64, false),
            Field::new("x", DataType::Int64, true),
        ]));
        let input = LogicalPlanBuilder::scan(
            "t",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .build()
        .unwrap();
        let defined = LogicalPlanBuilder::scan(
            "d",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .project(vec![col("x").is_not_null().alias("a")])
        .unwrap()
        .build()
        .unwrap();
        let m_in_schema = Arc::new(Schema::new(vec![
            Field::new("seq", DataType::Int64, false),
            Field::new("x", DataType::Int64, true),
            Field::new("pos", DataType::Int64, false),
            Field::new("num", DataType::Int64, false),
            Field::new("cls", DataType::Utf8, false),
        ]));
        let m_scan = || {
            LogicalPlanBuilder::scan(
                "m",
                provider_as_source(Arc::new(EmptyTable::new(m_in_schema.clone()))),
                None,
            )
            .unwrap()
        };
        let sum_expr = Expr::AggregateFunction(AggregateFunction::new_udf(
            sum_udaf(),
            vec![col("x")],
            false,
            None,
            vec![],
            None,
        ))
        .alias("sum_x");
        let valid_live_measures = m_scan()
            .aggregate(vec![col("num"), col("pos"), col("cls")], vec![sum_expr])
            .unwrap()
            .project(vec![col("cls").alias("phase"), col("sum_x").alias("total")])
            .unwrap()
            .build()
            .unwrap();
        let zero_agg_live_measures = m_scan()
            .aggregate(vec![col("num"), col("pos"), col("cls")], Vec::<Expr>::new())
            .unwrap()
            .project(vec![col("cls").alias("phase")])
            .unwrap()
            .build()
            .unwrap();
        let filtered_live_measures = m_scan()
            .filter(col("pos").gt(lit(0i64)))
            .unwrap()
            .aggregate(vec![col("num"), col("pos"), col("cls")], Vec::<Expr>::new())
            .unwrap()
            .project(vec![col("cls").alias("phase")])
            .unwrap()
            .build()
            .unwrap();

        let make_stream = |measures: Option<&LogicalPlan>, live: bool, proj_fields: Vec<Field>| {
            let proj_in = Arc::new(Schema::new(proj_fields));
            let projection = LogicalPlanBuilder::scan(
                "o",
                provider_as_source(Arc::new(EmptyTable::new(proj_in))),
                None,
            )
            .unwrap()
            .project(vec![col("x")])
            .unwrap()
            .build()
            .unwrap();
            StreamFile {
                name: "s".into(),
                sources: vec![],
                alignment: vec![],
                projection: Some(codec.encode(&projection).unwrap()),
                schema: schema_bytes(&base_schema).unwrap(),
                recognition: Some(RecognitionFile {
                    input: Some(codec.encode(&input).unwrap()),
                    predicates: Some(codec.encode(&defined).unwrap()),
                    previous: vec![],
                    labels: vec!["a".into()],
                    pattern: encode_pattern(&Pattern::Variable(0)),
                    measures: measures.map(|p| codec.encode(p).unwrap()),
                    live,
                    partition: None,
                }),
                debounce: None,
                source_kind: StreamSourceKind::StreamSourceDerived.into(),
            }
        };

        // Valid live with aggregates and valid live with zero aggregates
        assert!(decode(
            &[make_stream(
                Some(&valid_live_measures),
                true,
                vec![
                    Field::new("seq", DataType::Int64, false),
                    Field::new("x", DataType::Int64, true),
                    Field::new("phase", DataType::Utf8, false),
                    Field::new("total", DataType::Int64, true),
                ],
            )],
            &readers,
            Some(&log),
            &state,
        )
        .is_ok());
        assert!(decode(
            &[make_stream(
                Some(&zero_agg_live_measures),
                true,
                vec![
                    Field::new("seq", DataType::Int64, false),
                    Field::new("x", DataType::Int64, true),
                    Field::new("phase", DataType::Utf8, false),
                ],
            )],
            &readers,
            Some(&log),
            &state,
        )
        .is_ok());

        // Reject Filter below Aggregate, live=false with measures=None,
        // mismatched projection input schema, and mismatched measures input schema.
        let bad_m_in = LogicalPlanBuilder::scan(
            "m",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .aggregate(vec![col("seq")], Vec::<Expr>::new())
        .unwrap()
        .project(vec![col("seq").alias("n")])
        .unwrap()
        .build()
        .unwrap();
        for bad in [
            make_stream(
                Some(&filtered_live_measures),
                true,
                vec![
                    Field::new("seq", DataType::Int64, false),
                    Field::new("x", DataType::Int64, true),
                    Field::new("phase", DataType::Utf8, false),
                ],
            ),
            make_stream(
                None,
                false,
                vec![
                    Field::new("seq", DataType::Int64, false),
                    Field::new("x", DataType::Int64, true),
                ],
            ),
            make_stream(
                Some(&zero_agg_live_measures),
                true,
                vec![
                    Field::new("seq", DataType::Int64, false),
                    Field::new("x", DataType::Int64, true),
                ],
            ),
            make_stream(
                Some(&bad_m_in),
                true,
                vec![
                    Field::new("seq", DataType::Int64, false),
                    Field::new("x", DataType::Int64, true),
                    Field::new("n", DataType::Int64, false),
                ],
            ),
        ] {
            assert!(
                decode(&[bad], &readers, Some(&log), &state).is_err(),
                "expected invalid live RecognitionFile to be rejected"
            );
        }
    }

    #[test]
    fn decode_validates_partitioned_live_and_completed_recognition_files() {
        use datafusion::arrow::datatypes::{Fields, IntervalUnit};
        use datafusion::functions_aggregate::sum::sum_udaf;
        use datafusion::logical_expr::{expr::AggregateFunction, lit};

        let ctx = datafusion::prelude::SessionContext::new();
        let state = ctx.state();
        let codec = Plans(&state);
        let log = EventQueue::new(Arc::new(Schema::new(vec![
            Field::new("k", DataType::Utf8, true),
            Field::new("x", DataType::Int64, true),
        ])))
        .unwrap();
        let readers = [StreamReaderFile {
            source: Some(0),
            with_origin: false,
        }];
        let base_schema = Arc::new(Schema::new(vec![
            Field::new("seq", DataType::Int64, false),
            Field::new("k", DataType::Utf8, true),
            Field::new("x", DataType::Int64, true),
        ]));
        let input = LogicalPlanBuilder::scan(
            "t",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .build()
        .unwrap();
        let defined = LogicalPlanBuilder::scan(
            "d",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .project(vec![col("x").is_not_null().alias("a")])
        .unwrap()
        .build()
        .unwrap();
        let valid_part = LogicalPlanBuilder::scan(
            "p",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .project(vec![col("k").alias("$part0")])
        .unwrap()
        .build()
        .unwrap();
        let out_schema = Arc::new(Schema::new(vec![
            Field::new("seq", DataType::Int64, false),
            Field::new("x", DataType::Int64, true),
        ]));
        let make_stream = |partition: Option<&LogicalPlan>,
                           measures: Option<&LogicalPlan>,
                           live: bool,
                           proj_in_fields: Vec<Field>,
                           proj_expr: Expr| {
            let proj_in = Arc::new(Schema::new(proj_in_fields));
            let projection = LogicalPlanBuilder::scan(
                "o",
                provider_as_source(Arc::new(EmptyTable::new(proj_in))),
                None,
            )
            .unwrap()
            .project(vec![proj_expr])
            .unwrap()
            .build()
            .unwrap();
            StreamFile {
                name: "s".into(),
                sources: vec![],
                alignment: vec![],
                projection: Some(codec.encode(&projection).unwrap()),
                schema: schema_bytes(&out_schema).unwrap(),
                recognition: Some(RecognitionFile {
                    input: Some(codec.encode(&input).unwrap()),
                    predicates: Some(codec.encode(&defined).unwrap()),
                    previous: vec![],
                    labels: vec!["a".into()],
                    pattern: encode_pattern(&Pattern::Variable(0)),
                    measures: measures.map(|p| codec.encode(p).unwrap()),
                    live,
                    partition: partition.map(|p| codec.encode(p).unwrap()),
                }),
                debounce: None,
                source_kind: StreamSourceKind::StreamSourceDerived.into(),
            }
        };

        // Valid partitioned Live without MEASURES.
        assert!(decode(
            &[make_stream(
                Some(&valid_part),
                None,
                true,
                base_schema
                    .fields()
                    .iter()
                    .map(|f| f.as_ref().clone())
                    .collect(),
                col("x"),
            )],
            &readers,
            Some(&log),
            &state,
        )
        .is_ok());

        // Valid partitioned Live with MEASURES (3 metadata cols).
        let live_m_schema = Arc::new(Schema::new(vec![
            Field::new("seq", DataType::Int64, false),
            Field::new("k", DataType::Utf8, true),
            Field::new("x", DataType::Int64, true),
            Field::new("pos", DataType::Int64, false),
            Field::new("num", DataType::Int64, false),
            Field::new("cls", DataType::Utf8, false),
        ]));
        let sum_x = Expr::AggregateFunction(AggregateFunction::new_udf(
            sum_udaf(),
            vec![col("x")],
            false,
            None,
            vec![],
            None,
        ))
        .alias("sum_x");
        let live_measures = LogicalPlanBuilder::scan(
            "m",
            provider_as_source(Arc::new(EmptyTable::new(live_m_schema))),
            None,
        )
        .unwrap()
        .aggregate(
            vec![col("num"), col("pos"), col("cls")],
            vec![sum_x.clone()],
        )
        .unwrap()
        .project(vec![col("sum_x").alias("total")])
        .unwrap()
        .build()
        .unwrap();
        assert!(decode(
            &[make_stream(
                Some(&valid_part),
                Some(&live_measures),
                true,
                vec![
                    Field::new("seq", DataType::Int64, false),
                    Field::new("k", DataType::Utf8, true),
                    Field::new("x", DataType::Int64, true),
                    Field::new("total", DataType::Int64, true),
                ],
                col("total").alias("x"),
            )],
            &readers,
            Some(&log),
            &state,
        )
        .is_ok());

        // Valid partitioned Completed with MEASURES (k + 4 metadata cols, non-null settlement).
        let comp_m_schema = Arc::new(Schema::new(vec![
            Field::new("seq", DataType::Int64, false),
            Field::new("k", DataType::Utf8, true),
            Field::new("x", DataType::Int64, true),
            Field::new("$part0", DataType::Utf8, true),
            Field::new("pos", DataType::Int64, false),
            Field::new("num", DataType::Int64, false),
            Field::new("cls", DataType::Utf8, false),
            Field::new("settle", DataType::Int64, false),
        ]));
        let comp_measures = LogicalPlanBuilder::scan(
            "m",
            provider_as_source(Arc::new(EmptyTable::new(comp_m_schema))),
            None,
        )
        .unwrap()
        .aggregate(vec![col("$part0"), col("num"), col("settle")], vec![sum_x])
        .unwrap()
        .project(vec![
            col("$part0").alias("k"),
            col("sum_x").alias("total"),
            col("settle").alias("$stream_ordinal"),
        ])
        .unwrap()
        .build()
        .unwrap();
        assert!(decode(
            &[make_stream(
                Some(&valid_part),
                Some(&comp_measures),
                false,
                vec![
                    Field::new("k", DataType::Utf8, true),
                    Field::new("total", DataType::Int64, true),
                ],
                col("total").alias("x"),
            )],
            &readers,
            Some(&log),
            &state,
        )
        .is_ok());

        // Invalid: filtered partition plan.
        let filtered_part = LogicalPlanBuilder::scan(
            "p",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .filter(col("x").gt(lit(0i64)))
        .unwrap()
        .project(vec![col("k").alias("$part0")])
        .unwrap()
        .build()
        .unwrap();

        // Invalid: empty partition output schema.
        let empty_part = LogicalPlanBuilder::scan(
            "p",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .project(Vec::<Expr>::new())
        .unwrap()
        .build()
        .unwrap();

        // Invalid: mismatched partition input schema.
        let wrong_in_part = LogicalPlanBuilder::scan(
            "p",
            provider_as_source(Arc::new(EmptyTable::new(out_schema.clone()))),
            None,
        )
        .unwrap()
        .project(vec![col("x").alias("$part0")])
        .unwrap()
        .build()
        .unwrap();

        // Invalid: top-level and nested general Interval(MonthDayNano) partition key.
        let bad_interval_schema = Arc::new(Schema::new(vec![
            Field::new("seq", DataType::Int64, false),
            Field::new("k", DataType::Utf8, true),
            Field::new("x", DataType::Int64, true),
        ]));
        let flat_interval_part = LogicalPlanBuilder::scan(
            "p",
            provider_as_source(Arc::new(EmptyTable::new(bad_interval_schema.clone()))),
            None,
        )
        .unwrap()
        .project(vec![
            lit(ScalarValue::IntervalMonthDayNano(None)).alias("$part0")
        ])
        .unwrap()
        .build()
        .unwrap();
        let nested_interval_part = LogicalPlanBuilder::scan(
            "p",
            provider_as_source(Arc::new(EmptyTable::new(bad_interval_schema))),
            None,
        )
        .unwrap()
        .project(vec![lit(ScalarValue::Struct(Arc::new(
            datafusion::arrow::array::StructArray::new_null(
                Fields::from(vec![Field::new(
                    "d",
                    DataType::Interval(IntervalUnit::MonthDayNano),
                    true,
                )]),
                1,
            ),
        )))
        .alias("$part0")])
        .unwrap()
        .build()
        .unwrap();

        // Invalid: partitioned Completed measures missing $settlement (only 3 metadata cols).
        let missing_settle_schema = Arc::new(Schema::new(vec![
            Field::new("seq", DataType::Int64, false),
            Field::new("k", DataType::Utf8, true),
            Field::new("x", DataType::Int64, true),
            Field::new("pos", DataType::Int64, false),
            Field::new("num", DataType::Int64, false),
            Field::new("cls", DataType::Utf8, false),
        ]));
        let missing_settle_measures = LogicalPlanBuilder::scan(
            "m",
            provider_as_source(Arc::new(EmptyTable::new(missing_settle_schema))),
            None,
        )
        .unwrap()
        .aggregate(vec![col("num")], Vec::<Expr>::new())
        .unwrap()
        .project(vec![
            col("num").alias("total"),
            col("num").alias("$stream_ordinal"),
        ])
        .unwrap()
        .build()
        .unwrap();

        for bad in [
            make_stream(
                Some(&filtered_part),
                None,
                true,
                base_schema
                    .fields()
                    .iter()
                    .map(|f| f.as_ref().clone())
                    .collect(),
                col("x"),
            ),
            make_stream(
                Some(&empty_part),
                None,
                true,
                base_schema
                    .fields()
                    .iter()
                    .map(|f| f.as_ref().clone())
                    .collect(),
                col("x"),
            ),
            make_stream(
                Some(&wrong_in_part),
                None,
                true,
                base_schema
                    .fields()
                    .iter()
                    .map(|f| f.as_ref().clone())
                    .collect(),
                col("x"),
            ),
            make_stream(
                Some(&flat_interval_part),
                None,
                true,
                base_schema
                    .fields()
                    .iter()
                    .map(|f| f.as_ref().clone())
                    .collect(),
                col("x"),
            ),
            make_stream(
                Some(&nested_interval_part),
                None,
                true,
                base_schema
                    .fields()
                    .iter()
                    .map(|f| f.as_ref().clone())
                    .collect(),
                col("x"),
            ),
            make_stream(
                Some(&valid_part),
                Some(&missing_settle_measures),
                false,
                vec![Field::new("total", DataType::Int64, false)],
                col("total").alias("x"),
            ),
        ] {
            assert!(
                decode(&[bad], &readers, Some(&log), &state).is_err(),
                "expected invalid partitioned RecognitionFile to be rejected"
            );
        }
    }

    #[test]
    fn debounce_decode_rejects_invalid_partition_and_flush_plans() {
        use datafusion::functions_aggregate::sum::sum_udaf;
        use datafusion::logical_expr::{expr::AggregateFunction, lit};

        let base_schema = Arc::new(Schema::new(vec![
            Field::new("seq", DataType::Int64, false),
            Field::new("k", DataType::Utf8, true),
            Field::new("f", DataType::Boolean, true),
            Field::new("x", DataType::Int64, true),
        ]));
        let log = EventQueue::new(Arc::new(Schema::new(vec![
            Field::new("k", DataType::Utf8, true),
            Field::new("f", DataType::Boolean, true),
            Field::new("x", DataType::Int64, true),
        ])))
        .unwrap();
        let state = avenger_sql::bake::baked_session().unwrap().state();
        let codec = Plans(&state);
        let projection = LogicalPlanBuilder::scan(
            "s",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .project(vec![col("k"), col("f"), col("x")])
        .unwrap()
        .build()
        .unwrap();

        let make_stream = |part: Option<&LogicalPlan>, flush: Option<&LogicalPlan>| StreamFile {
            name: "deb".into(),
            sources: vec![],
            alignment: vec![],
            projection: Some(codec.encode(&projection).unwrap()),
            schema: schema_bytes(&base_schema).unwrap(),
            recognition: None,
            debounce: Some(DebounceFile {
                wait_ms: 100,
                max_wait_ms: None,
                leading: false,
                trailing: true,
                partition: part.map(|p| codec.encode(p).unwrap()),
                flush: flush.map(|p| codec.encode(p).unwrap()),
                max_partitions: 16,
            }),
            source_kind: StreamSourceKind::StreamSourceDerived.into(),
        };

        let valid_part = LogicalPlanBuilder::scan(
            "p",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .project(vec![col("k").alias("__partition")])
        .unwrap()
        .build()
        .unwrap();
        let valid_flush = LogicalPlanBuilder::scan(
            "fl",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .project(vec![col("f").alias("__flush")])
        .unwrap()
        .build()
        .unwrap();
        assert!(decode(
            &[make_stream(Some(&valid_part), Some(&valid_flush))],
            &[],
            Some(&log),
            &state,
        )
        .is_ok());

        let filtered_part = LogicalPlanBuilder::scan(
            "p",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .filter(col("x").gt(lit(0i64)))
        .unwrap()
        .project(vec![col("k").alias("__partition")])
        .unwrap()
        .build()
        .unwrap();
        let filtered_flush = LogicalPlanBuilder::scan(
            "fl",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .filter(col("x").gt(lit(0i64)))
        .unwrap()
        .project(vec![col("f").alias("__flush")])
        .unwrap()
        .build()
        .unwrap();
        let sum_x = Expr::AggregateFunction(AggregateFunction::new_udf(
            sum_udaf(),
            vec![col("x")],
            false,
            None,
            vec![],
            None,
        ))
        .alias("sum_x");
        let agg_part = LogicalPlanBuilder::scan(
            "p",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .aggregate(Vec::<Expr>::new(), vec![sum_x.clone()])
        .unwrap()
        .project(vec![col("sum_x").alias("__partition")])
        .unwrap()
        .build()
        .unwrap();
        let agg_flush = LogicalPlanBuilder::scan(
            "fl",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .aggregate(Vec::<Expr>::new(), vec![sum_x])
        .unwrap()
        .project(vec![col("sum_x").gt(lit(0i64)).alias("__flush")])
        .unwrap()
        .build()
        .unwrap();
        let wrong_schema = Arc::new(Schema::new(vec![
            Field::new("seq", DataType::Int64, false),
            Field::new("k", DataType::Int64, true),
            Field::new("f", DataType::Boolean, true),
            Field::new("x", DataType::Int64, true),
        ]));
        let wrong_in_part = LogicalPlanBuilder::scan(
            "p",
            provider_as_source(Arc::new(EmptyTable::new(wrong_schema.clone()))),
            None,
        )
        .unwrap()
        .project(vec![col("k").alias("__partition")])
        .unwrap()
        .build()
        .unwrap();
        let wrong_in_flush = LogicalPlanBuilder::scan(
            "fl",
            provider_as_source(Arc::new(EmptyTable::new(wrong_schema))),
            None,
        )
        .unwrap()
        .project(vec![col("f").alias("__flush")])
        .unwrap()
        .build()
        .unwrap();
        let wrong_flush_type = LogicalPlanBuilder::scan(
            "fl",
            provider_as_source(Arc::new(EmptyTable::new(base_schema.clone()))),
            None,
        )
        .unwrap()
        .project(vec![col("x").alias("__flush")])
        .unwrap()
        .build()
        .unwrap();

        for (label, bad) in [
            (
                "filtered partition",
                make_stream(Some(&filtered_part), None),
            ),
            ("filtered flush", make_stream(None, Some(&filtered_flush))),
            ("aggregate partition", make_stream(Some(&agg_part), None)),
            ("aggregate flush", make_stream(None, Some(&agg_flush))),
            (
                "wrong partition schema",
                make_stream(Some(&wrong_in_part), None),
            ),
            (
                "wrong flush schema",
                make_stream(None, Some(&wrong_in_flush)),
            ),
            (
                "wrong flush type",
                make_stream(None, Some(&wrong_flush_type)),
            ),
        ] {
            assert!(
                decode(&[bad], &[], Some(&log), &state).is_err(),
                "expected invalid DebounceFile ({label}) to be rejected"
            );
        }
    }
}
