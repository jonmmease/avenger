//! Local definitions and pipe scopes do not leak into catalog reads.
use avenger_sql::{
    catalog::{Catalog, MemoryCatalog},
    project::{table_paths, table_reads, ProjectCatalog},
};
use avenger_sql_syntax::parse;
use std::sync::Arc;

#[test]
fn navigation_keeps_local_reads() {
    let root = parse("CREATE TABLE held AS FROM input; FROM held").syntax();
    let reads = table_reads(&root);
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].names, ["input"]);
    assert_eq!(table_paths(&root).len(), 2);
}

#[test]
fn a_project_module_does_not_publish_global_tables() {
    let c = ProjectCatalog::new(Arc::new(MemoryCatalog::new())).with_module(
        vec!["sources".into()],
        "MODULE sources;CREATE PUBLIC VIEW totals AS FROM one_row;".into(),
    );
    assert!(c.module(&["sources".into()]).is_some());
    assert!(c.table(&["totals".into()]).is_none());
    assert!(c.tables().is_empty());
}

#[test]
fn a_pipe_with_name_hides_only_its_own_reads() {
    let root = parse("FROM src |> WITH x AS (FROM other) |> JOIN x USING(k); FROM x").syntax();
    let reads = table_reads(&root);
    let names: Vec<_> = reads.iter().map(|r| r.names.join(".")).collect();
    assert_eq!(names, ["src", "other", "x"]);
}
