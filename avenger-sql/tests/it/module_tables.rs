use crate::pass;

const LIB: &str = "MODULE shop.east;
CREATE PUBLIC VIEW sales.latest AS FROM held;
CREATE PRIVATE TABLE held AS FROM UNNEST([1, 2]) AS x |> SELECT x;
CREATE PUBLIC SCHEMA sales;";

#[tokio::test]
async fn a_module_view_reads_a_later_private_table() {
    let catalog = pass::catalog().with_module(&["shop", "east"], LIB);
    let batches = pass::run_in(
        &pass::session(),
        &catalog,
        "IMPORT MODULE shop.east; FROM east.sales.latest",
    )
    .await
    .unwrap();
    assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 2);
    assert!(
        !pass::analysis_in(&catalog, "IMPORT MODULE shop.east; FROM east.held")
            .diagnostics
            .is_empty()
    );
}

#[test]
fn two_aliases_share_a_provider_only_within_one_direct_analysis() {
    use datafusion::{
        common::tree_node::TreeNodeRecursion, datasource::source_as_provider,
        logical_expr::LogicalPlan,
    };
    use std::sync::Arc;

    let catalog = pass::catalog().with_module(
        &["sales"],
        "MODULE sales; CREATE PUBLIC TABLE t AS FROM one_row |> SELECT RAND() AS n;",
    );
    let analyze = || {
        let analysis = pass::analysis_in(&catalog,
            "IMPORT MODULE sales AS a; IMPORT MODULE sales AS b; FROM a.t AS x JOIN b.t AS y ON x.n = y.n |> SELECT x.n");
        let mut scans = Vec::new();
        analysis
            .plan
            .unwrap()
            .apply_with_subqueries(|plan| {
                if let LogicalPlan::TableScan(scan) = plan {
                    scans.push(source_as_provider(&scan.source)?);
                }
                Ok(TreeNodeRecursion::Continue)
            })
            .unwrap();
        assert_eq!(scans.len(), 2);
        assert!(Arc::ptr_eq(&scans[0], &scans[1]));
        scans.pop().unwrap()
    };
    assert!(!Arc::ptr_eq(&analyze(), &analyze()));
}

#[test]
fn a_module_checks_its_own_schema_and_dependencies() {
    for (decl, reason) in [
        (
            "CREATE PUBLIC VIEW live AS FROM avenger.events",
            "runtime events",
        ),
        (
            "CREATE PUBLIC VIEW s.v AS FROM UNNEST([1]) AS x |> SELECT x",
            "Declare schema",
        ),
        (
            "CREATE PRIVATE SCHEMA s; CREATE PUBLIC VIEW s.v AS FROM UNNEST([1]) AS x |> SELECT x",
            "public schema",
        ),
        (
            "CREATE PUBLIC SCHEMA s; CREATE PRIVATE SCHEMA S",
            "Duplicate",
        ),
        (
            "CREATE PUBLIC VIEW a AS FROM b; CREATE PRIVATE TABLE b AS FROM a",
            "Circular dependency",
        ),
    ] {
        let catalog = pass::catalog().with_module(&["m"], &format!("MODULE m; {decl}"));
        let a = pass::analysis_in(&catalog, "IMPORT MODULE m; FROM UNNEST([0])");
        assert!(
            a.diagnostics.iter().any(|d| d.message.contains(reason)),
            "{decl}: {:?}",
            a.diagnostics
        );
    }
}

#[tokio::test]
async fn imports_bind_a_schema_its_items_or_one_table() {
    let catalog = pass::catalog().with_module(&["shop", "east"], LIB);
    for (import, read) in [
        ("shop.east.sales", "sales.latest"),
        ("shop.east.sales AS s", "s.latest"),
        ("shop.east.sales.*", "latest"),
        ("shop.east.sales.latest AS v", "v"),
        ("shop.east.*", "sales.latest"),
    ] {
        let text = format!("IMPORT MODULE {import}; FROM {read}");
        let batches = pass::run_in(&pass::session(), &catalog, &text)
            .await
            .unwrap_or_else(|e| panic!("{text}: {e:?}"));
        assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 2);
    }
}

#[tokio::test]
async fn public_imports_keep_the_defining_relations_and_path_segments() {
    let catalog = pass::catalog()
        .with_module(&["shop", "east"], LIB)
        .with_module(
            &["shop.east"],
            "MODULE `shop.east`; IMPORT PUBLIC MODULE shop.east.sales.latest;",
        )
        .with_module(
            &["reports"],
            "MODULE reports;
            IMPORT PUBLIC MODULE shop.east.sales AS monthly;
            IMPORT PUBLIC MODULE shop.east.sales.latest AS current_sales;
            CREATE PUBLIC TABLE `monthly.latest` AS FROM one_row |> SELECT 42 AS x;",
        )
        .with_module(
            &["all_reports"],
            "MODULE all_reports; IMPORT PUBLIC MODULE reports.*;",
        );
    for (sql, rows) in [
        ("IMPORT MODULE `shop.east` AS s; FROM s.latest", 2),
        (
            "IMPORT MODULE all_reports; FROM all_reports.monthly.latest",
            2,
        ),
        ("IMPORT MODULE all_reports.monthly.*; FROM latest", 2),
        ("IMPORT MODULE all_reports.monthly.latest AS t; FROM t", 2),
        ("IMPORT MODULE all_reports.`monthly.latest` AS t; FROM t", 1),
        (
            "IMPORT MODULE all_reports.current_sales; FROM current_sales",
            2,
        ),
        (
            "IMPORT MODULE reports.*; IMPORT MODULE all_reports.*; FROM current_sales",
            2,
        ),
        (
            "IMPORT MODULE reports.monthly.*; CREATE VIEW latest AS FROM one_row; FROM latest",
            1,
        ),
    ] {
        let batches = pass::run_in(&pass::session(), &catalog, sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
        assert_eq!(
            batches.iter().map(|b| b.num_rows()).sum::<usize>(),
            rows,
            "{sql}"
        );
    }
    let catalog = catalog.with_module(
        &["west"],
        "MODULE west; CREATE PUBLIC VIEW current_sales AS FROM one_row;",
    );
    for (sql, error) in [
        (
            "IMPORT MODULE all_reports; FROM all_reports.held",
            "Table not found",
        ),
        (
            "IMPORT MODULE reports.*; IMPORT MODULE west.*; FROM current_sales",
            "Ambiguous table",
        ),
    ] {
        let analysis = pass::analysis_in(&catalog, sql);
        assert!(
            analysis
                .diagnostics
                .iter()
                .any(|d| d.message.contains(error)),
            "{sql}: {:?}",
            analysis.diagnostics
        );
    }
}

#[tokio::test]
async fn mounted_providers_require_an_import() {
    use avenger_sql::{
        catalog::{ModuleMount, Table},
        sql_with_mounts,
    };
    let ctx = pass::session();
    let (batch, _) = pass::small();
    let single = ModuleMount::from_batch("movies", "box.office", batch.clone()).unwrap();
    assert!(ModuleMount::from_batch("avenger", "hidden", batch.clone()).is_err());
    let frame = sql_with_mounts(
        &ctx,
        "IMPORT MODULE movies; FROM movies.`box.office`",
        &[single],
    )
    .await
    .unwrap();
    assert_eq!(frame.count().await.unwrap(), batch.num_rows());
    ctx.register_batch("hidden", batch).unwrap();
    let provider = ctx.table_provider("hidden").await.unwrap();
    let mount = ModuleMount::new(
        vec!["shop".into()],
        vec![Table {
            names: vec!["store".into(), "sales".into()],
            provider,
        }],
    )
    .unwrap();
    let mounts = &[mount];
    assert!(sql_with_mounts(&ctx, "FROM hidden", mounts).await.is_err());
    assert!(sql_with_mounts(&ctx, "FROM shop.store.sales", mounts)
        .await
        .is_err());
    let frame = sql_with_mounts(&ctx, "IMPORT MODULE shop.store.*; FROM sales", mounts)
        .await
        .unwrap();
    assert!(frame.count().await.unwrap() > 0);
}

#[tokio::test]
async fn a_quoted_name_is_one_part_of_an_import() {
    let catalog = pass::catalog().with_module(
        &["quoted"],
        "MODULE quoted; CREATE PUBLIC TABLE `a.b` AS FROM one_row |> SELECT 1 AS n;",
    );
    let query = "IMPORT MODULE quoted.`a.b` AS t; FROM t |> SELECT n";
    let rows = pass::run_in(&pass::session(), &catalog, query)
        .await
        .unwrap();
    assert_eq!(rows[0].num_rows(), 1);
    let invalid = pass::analysis_in(&catalog, "IMPORT MODULE quoted.a.b AS t; FROM t");
    assert!(!invalid.diagnostics.is_empty());
}

#[test]
fn a_private_relation_import_names_the_defining_module() {
    let catalog = pass::catalog().with_module(&["shop", "east"], LIB);
    let script = pass::analysis_in(&catalog, "IMPORT MODULE shop.east.held; FROM one_row");
    assert!(
        script.diagnostics.iter().any(|d| d
            .help
            .as_ref()
            .is_some_and(|h| h.contains("private") && h.contains("shop.east"))),
        "{:?}",
        script.diagnostics
    );
}
