//! How the queries of the events of an example project run. For each chart script and document
//! that reads `avenger.events`, itself or through a call of a module, the census lists each read
//! with the line that `avenger check --events` prints for it, and the plans of the graph of the
//! file's charts that run over the whole log after each frame of events. Its last lines count
//! the reads by outcome, and the causes of the reads that are not `fast` by kind, so a shape
//! that starts to run incrementally shows as a count that drops.
//!
//! The analysis and the graph decide by one function, and the census holds them to it: the
//! kinds of the reasons of a file's batch plans are the kinds of the reasons of its `batch`
//! reads.
//!
//! The test writes the census to `tests/output/events_census.txt` and compares it with
//! `tests/baselines/events_census.txt`. A copy of the output over the baseline accepts a change.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    path::Path,
};

use avenger_sql::analysis::{EventCauseClass, EventOutcome, Overrides};
use avenger_sql_project::{qmd::Qmd, Analysis, ChartQuery, FileSource, Loader, Part, ProjectFiles};
use avenger_sql_syntax::{ast, ast::AstNode, TextRange};
use datafusion::prelude::SessionContext;

/// The example projects of the census, by the names of their directories. `quarto-events` holds
/// the scripts that read the events, and it calls each function of the standard library that
/// reads them.
const PROJECTS: [&str; 1] = ["quarto-events"];

/// The line and the column of `offset` in `text`, from 1, with the column in bytes.
fn place(text: &str, offset: usize) -> String {
    let before = &text[..offset];
    let line = before.matches('\n').count() + 1;
    let column = offset - before.rfind('\n').map_or(0, |at| at + 1) + 1;
    format!("{line}:{column}")
}

/// The first line of the text of `error`.
fn first_line(error: &dyn std::fmt::Display) -> String {
    let text = error.to_string();
    text.lines().next().unwrap_or_default().to_string()
}

/// The part of the value of each cell of `document` that has one: the last query of the cell,
/// which runs as a part of the document's script.
fn cell_parts(document: &Qmd) -> Vec<Part> {
    let script = &document.script;
    let parse = avenger_sql_syntax::parse_cells(&script.text, &script.cell_starts());
    let Some(root) = ast::Script::cast(parse.syntax()) else {
        return Vec::new();
    };
    let mut values: Vec<Option<TextRange>> = vec![None; document.cells.len()];
    for stmt in root.stmts() {
        if !matches!(stmt, ast::Stmt::Query(_)) {
            continue;
        }
        let first = (stmt.syntax().descendants_with_tokens())
            .filter_map(|element| element.into_token())
            .find(|token| !token.kind().is_trivia());
        let cell = first.and_then(|token| script.cell_at(usize::from(token.text_range().start())));
        if let Some(cell) = cell {
            values[cell] = Some(stmt.syntax().text_range());
        }
    }
    (values.into_iter().enumerate())
        .filter_map(|(cell, statement)| {
            let range = script.cells.get(cell)?.as_ref()?;
            let cell = TextRange::new((range.start as u32).into(), (range.end as u32).into());
            Some(Part {
                statement: Some(statement?),
                cell: Some(cell),
            })
        })
        .collect()
}

/// The counts of a census: the reads by outcome, and the causes by kind, the reasons of the
/// `batch` reads apart from the hazards of the reads that split.
#[derive(Default)]
struct Counts {
    outcomes: BTreeMap<&'static str, usize>,
    reasons: BTreeMap<&'static str, usize>,
    hazards: BTreeMap<&'static str, usize>,
}

impl Counts {
    /// The lines of the counts, with only the kinds that a read has.
    fn write(&self, census: &mut String) {
        let line = |counts: &BTreeMap<&'static str, usize>| {
            let counts: Vec<String> = (counts.iter())
                .map(|(name, count)| format!("{name} {count}"))
                .collect();
            match counts.is_empty() {
                true => "none".to_string(),
                false => counts.join(", "),
            }
        };
        writeln!(census, "counts").unwrap();
        writeln!(census, "  reads: {}", line(&self.outcomes)).unwrap();
        writeln!(census, "  reasons: {}", line(&self.reasons)).unwrap();
        writeln!(census, "  hazards: {}", line(&self.hazards)).unwrap();
    }
}

/// Adds to `census` the lines of the project `name` at `root`: for each chart script and
/// document whose analysis reads the events, its reads and the batch plans of its graph. Adds
/// its reads and their causes to `counts`.
async fn project_census(root: &Path, name: &str, census: &mut String, counts: &mut Counts) {
    let files = ProjectFiles::open(FileSource::directory(root).unwrap())
        .await
        .unwrap();
    let mut analysis = Analysis::new(&files).await.unwrap();
    let (loader, state) = Loader::load(files.clone(), SessionContext::new())
        .await
        .unwrap();
    analysis.apply(&state);
    let mut paths: Vec<&String> = (files.chart_scripts().iter())
        .chain(files.documents())
        .collect();
    paths.sort();
    for path in paths {
        let document = analysis.project().document(path).expect("an analyzed file");
        let Some(script) = document.analysis() else {
            continue;
        };
        if script.event_outcomes.is_empty() {
            continue;
        }
        let qmd = analysis.qmd(path);
        // The place in the file of an offset of the script, which for a document is the text
        // of its cells.
        let at = |offset: usize| match qmd {
            Some(qmd) => place(&qmd.text, qmd.script.to_document(offset)),
            None => place(document.text(), offset),
        };
        writeln!(census, "{name}/{path}").unwrap();
        // The causes of the file, each once, though several reads can hold it.
        let mut causes = BTreeSet::new();
        for read in &script.event_outcomes {
            let start = at(usize::from(read.range.start()));
            let line = read.line(|range| at(usize::from(range.start())));
            writeln!(census, "  {start}: events: {line}").unwrap();
            *counts.outcomes.entry(read.outcome.name()).or_default() += 1;
            for cause in &read.causes {
                let hazard = cause.class == EventCauseClass::Hazard;
                causes.insert((hazard, cause.code, usize::from(cause.range.start())));
            }
        }
        for (hazard, code, _) in &causes {
            let kinds = match hazard {
                true => &mut counts.hazards,
                false => &mut counts.reasons,
            };
            *kinds.entry(code).or_default() += 1;
        }
        let batch: BTreeSet<&str> = (script.event_outcomes.iter())
            .filter(|read| read.outcome == EventOutcome::Batch)
            .flat_map(|read| &read.causes)
            .filter(|cause| cause.class != EventCauseClass::Hazard)
            .map(|cause| cause.code)
            .collect();
        let parts = match qmd {
            Some(qmd) => cell_parts(qmd),
            None => vec![Part::default()],
        };
        let overrides = Overrides::new();
        let mut queries = Vec::new();
        for part in parts {
            match (loader.run_part(path, document.text(), part, &overrides)).await {
                Ok(query) => queries.push(query),
                Err(error) => {
                    let place = part.statement.map(|range| at(usize::from(range.start())));
                    let place = place.unwrap_or_else(|| "the last query".to_string());
                    writeln!(census, "  query {place}: no run: {}", first_line(&error)).unwrap();
                }
            }
        }
        match ChartQuery::chart_graph_of(&queries) {
            Ok(graph) => {
                let count = queries.len();
                let reads = graph.reads_events();
                writeln!(
                    census,
                    "  graph of {count} queries, reads the events: {reads}"
                )
                .unwrap();
                let mut kinds = BTreeSet::new();
                for plan in graph.batch_plans() {
                    let reasons: Vec<&str> = plan
                        .reasons
                        .iter()
                        .map(|reason| reason.kind.code())
                        .collect();
                    writeln!(
                        census,
                        "  batch plan: {}: {}",
                        plan.owner,
                        reasons.join(", ")
                    )
                    .unwrap();
                    kinds.extend(reasons);
                }
                assert_eq!(
                    kinds, batch,
                    "{name}/{path}: the kinds of the reasons of the graph's batch plans, and \
                     those of the reads that the analysis gives the outcome `batch`"
                );
            }
            Err(error) => writeln!(census, "  no graph: {}", first_line(&error)).unwrap(),
        }
    }
}

#[tokio::test]
async fn the_reads_of_the_events_of_the_examples_run_as_the_baseline_tells() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut census = String::new();
    let mut counts = Counts::default();
    for name in PROJECTS {
        let root = manifest.join("../examples").join(name);
        project_census(
            &root.canonicalize().unwrap(),
            name,
            &mut census,
            &mut counts,
        )
        .await;
    }
    counts.write(&mut census);
    let output = manifest.join("tests/output");
    std::fs::create_dir_all(&output).unwrap();
    std::fs::write(output.join("events_census.txt"), &census).unwrap();
    let baseline = manifest.join("tests/baselines/events_census.txt");
    let baseline = std::fs::read_to_string(baseline).unwrap_or_default();
    assert!(
        census == baseline,
        "the census differs from tests/baselines/events_census.txt: the new one is in \
         tests/output/events_census.txt, and a copy of it over the baseline accepts it"
    );
}

/// The analysis and the graph agree on the plans that read every event. A count of rows from a
/// constant, or from a variable that a statement sets from constants, bounds a front in both, and
/// a count from a variable that the events set bounds none in both. A chart of two marks over the rows of the events, and a window over them, read every
/// event in both.
#[tokio::test]
async fn the_analysis_and_the_graph_give_one_answer_for_the_plans_of_a_project() {
    let root = tempfile::tempdir().unwrap();
    let write = |path: &str, text: &str| {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let shown = "|> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => ANY_VALUE(type)) AS chart\n";
    write("avenger.toml", "[project]\nname = \"reads\"\nformat = 1\n");
    write(
        "charts/constant.av.sql",
        &format!(
            "DECLARE most INT64 DEFAULT 2;\nFROM avenger.events\n|> ORDER BY seq DESC\n|> LIMIT most\n{shown}"
        ),
    );
    write(
        "charts/counted.av.sql",
        &format!(
            "DECLARE most INT64 DEFAULT 1;\nSET most = (FROM avenger.events |> AGGREGATE COUNT(*));\n\
             FROM avenger.events\n|> ORDER BY seq DESC\n|> LIMIT most\n{shown}"
        ),
    );
    write(
        "charts/set.av.sql",
        &format!(
            "DECLARE most INT64;\nSET most = 1 + 1;\nFROM avenger.events\n|> ORDER BY seq DESC\n|> LIMIT most\n{shown}"
        ),
    );
    // A count that follows a variable of each frame, through a `SET` without a schedule.
    write(
        "charts/ticked.av.sql",
        &format!(
            "DECLARE tick INT64 DEFAULT 0;\nDECLARE most INT64;\n\
             SET tick = tick + 1 OPTIONS (every = 'frame');\nSET most = 1 + MOD(tick, 3);\n\
             FROM avenger.events\n|> ORDER BY seq DESC\n|> LIMIT most\n{shown}"
        ),
    );
    write(
        "charts/window.av.sql",
        &format!("FROM avenger.events\n|> EXTEND LAG(px) OVER (ORDER BY seq) AS last\n{shown}"),
    );
    write(
        "charts/layers.av.sql",
        "FROM avenger.events\n|> WHERE type = 'click'\n|> AGGREGATE layer(\n    \
         mark_text(x => value(0.5), y => value(0.5), text => ANY_VALUE(type)),\n    \
         mark_symbol(x => MAX(px), y => MAX(py)),\n) AS chart\n",
    );
    let mut census = String::new();
    let mut counts = Counts::default();
    let path = root.path().canonicalize().unwrap();
    project_census(&path, "reads", &mut census, &mut counts).await;
    counts.write(&mut census);
    assert_eq!(
        census,
        "reads/charts/constant.av.sql
  2:6: events: fast: ORDER BY ... LIMIT front
  graph of 1 queries, reads the events: true
reads/charts/counted.av.sql
  2:18: events: fast: AGGREGATE front
  3:6: events: batch: limit-not-literal at 5:4
  graph of 1 queries, reads the events: true
  batch plan: the chart 0: limit-not-literal
reads/charts/layers.av.sql
  1:6: events: batch: shared-input at 3:4
  graph of 1 queries, reads the events: true
  batch plan: the chart 0: shared-input
reads/charts/set.av.sql
  3:6: events: fast: ORDER BY ... LIMIT front
  graph of 1 queries, reads the events: true
reads/charts/ticked.av.sql
  5:6: events: batch: limit-not-literal at 7:4
  graph of 1 queries, reads the events: true
  batch plan: the chart 0: limit-not-literal
reads/charts/window.av.sql
  1:6: events: batch: window at 2:4
  graph of 1 queries, reads the events: true
  batch plan: the chart 0: window
counts
  reads: batch 4, fast 3
  reasons: limit-not-literal 2, shared-input 1, window 1
  hazards: none
"
    );
}
