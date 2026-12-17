//! Plan the actual event examples, including every chart cell in a document.
//! This catches errors in private streams that a module never instantiates on its own.
use avenger_sql::analysis::Overrides;
use avenger_sql_project::{qmd::Qmd, Analysis, ChartQuery, FileSource, Loader, Part, ProjectFiles};
use avenger_sql_syntax::{ast, ast::AstNode, TextRange};
use datafusion::prelude::SessionContext;
use std::path::Path;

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

#[tokio::test]
async fn the_event_examples_build_one_graph_per_document() {
    for name in ["quarto-events", "selection-set"] {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../examples")
            .join(name);
        project_census(&root.canonicalize().unwrap()).await;
    }
}

async fn project_census(root: &Path) {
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
        let qmd = analysis.qmd(path);
        let parts = match qmd {
            Some(qmd) => cell_parts(qmd),
            None => vec![Part::default()],
        };
        let overrides = Overrides::new();
        let queries = loader
            .run_parts(path, document.text(), &parts, &overrides)
            .await
            .unwrap_or_else(|e| panic!("{path} {e}"));
        assert!(!queries.is_empty(), "{path}");
        let graph = ChartQuery::chart_graph_of(&queries).unwrap_or_else(|e| panic!("{path} {e}"));
        eprintln!(
            "{path}: {} cells, reads events: {}",
            queries.len(),
            graph.reads_events()
        );
        if path.ends_with("events.av.qmd") || path.ends_with("stdlib_demo.av.sql") {
            assert!(graph.reads_events(), "{path}");
        }
    }
}
