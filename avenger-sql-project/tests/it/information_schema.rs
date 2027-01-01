//! The tables of `INFORMATION_SCHEMA` of a project: a schema with a description, external tables
//! with and without a column list, a Hive layout, a `LOAD DATA` with partition columns, a view, a
//! struct column, and a module with a public function of each kind, a public constant, and the
//! private definitions that have no rows.

use std::path::Path;

use avenger_sql::catalog::InformationSchema;
use avenger_sql::catalog::Table;
use avenger_sql_project::{information_schema, Analysis, Loader, ProjectFiles};
use datafusion::{
    arrow::util::display::{ArrayFormatter, FormatOptions},
    prelude::SessionContext,
};

const FILES: &[(&str, &str)] = &[
    (
        "avenger.toml",
        "[project]\nname = \"info-test\"\nformat = 1\n",
    ),
    ("data/sales.csv", "region,amount\nnorth,1\nsouth,2\n"),
    ("data/readings/year=2025/a.csv", "value\n1\n"),
    ("data/parts/year=2024/p.csv", "part\nbolt\n"),
    (
        "modules/store.av.sql",
        "MODULE store; CREATE PUBLIC SCHEMA shop OPTIONS (description = 'The shop');
CREATE PUBLIC EXTERNAL TABLE shop.sales
OPTIONS (format = 'CSV', uris = ['sales.csv'], description = 'Monthly \"sales\"');
CREATE PUBLIC VIEW shop.big AS (FROM shop.sales |> WHERE amount > 1);
CREATE PUBLIC EXTERNAL TABLE readings WITH PARTITION COLUMNS
OPTIONS (format = 'CSV', uris = ['readings/'], hive_partition_uri_prefix = 'readings/');
CREATE PRIVATE TYPE PartitionYear AS INT64;
CREATE PUBLIC EXTERNAL TABLE parts (part STRING NOT NULL OPTIONS (description = 'The part'))
WITH PARTITION COLUMNS (year PartitionYear) OPTIONS (format = 'CSV', uris = ['parts/'], hive_partition_uri_prefix = 'parts/', skip_leading_rows = 1);
CREATE PUBLIC TABLE nested AS (
  FROM shop.sales
  |> SELECT STRUCT(region AS name, STRUCT(amount AS value) AS amounts) AS detail
);
CREATE PRIVATE TABLE hidden AS (FROM shop.sales)",
    ),
    (
        "modules/util.av.sql",
        "MODULE util OPTIONS (description = 'Helpers');
CREATE PUBLIC FUNCTION twice(x INT64) AS (x * 2) OPTIONS (description = 'Doubles', examples = [('twice(2)', '4')]);
CREATE PUBLIC FUNCTION add_any(x ANY TYPE, y ANY TYPE) AS (x + y);
CREATE PUBLIC TYPE Amount<T = FLOAT64> AS T;
CREATE PUBLIC AGGREGATE FUNCTION total(x Amount<Amount>) RETURNS Amount<FLOAT64> AS (SUM(x));
CREATE PUBLIC FUNCTION change(v FLOAT64, n INT64 NOT AGGREGATE OPTIONS (description = 'Steps')) OVER w AS (v - LAG(v, n) OVER w) OPTIONS (mark_window = 'series');
CREATE PUBLIC TABLE FUNCTION above(t ANY TABLE, amount COLUMN OF t, n INT64) AS (FROM t |> WHERE amount > n);
CREATE PRIVATE FUNCTION secret() AS (1);
CREATE PUBLIC CONSTANT ten = 10 OPTIONS (description = 'Ten');
CREATE PRIVATE CONSTANT hidden = 1;",
    ),
];

/// The tables of the project of [`FILES`], written to `root`.
async fn tables(root: &Path) -> InformationSchema {
    for (path, text) in FILES {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let files = ProjectFiles::find(root).await.unwrap();
    let mut analysis = Analysis::new(&files).await.unwrap();
    let (_, state) = Loader::load(files, SessionContext::new()).await.unwrap();
    analysis.apply(&state);
    information_schema::tables(&analysis, &state, "info-test")
}

/// The rows of the table `name` of `tables`, each value as text, and `NULL` as `-`.
async fn rows(tables: &[Table], name: &str) -> Vec<Vec<String>> {
    let table = (tables.iter())
        .find(|table| table.names[1] == name)
        .unwrap_or_else(|| panic!("no table {name}"));
    let ctx = SessionContext::new();
    let batches = (ctx.read_table(table.provider.clone()).unwrap())
        .collect()
        .await
        .unwrap();
    let options = FormatOptions::default().with_null("-");
    let mut rows = Vec::new();
    for batch in batches {
        let formatters: Vec<ArrayFormatter> = (batch.columns().iter())
            .map(|column| ArrayFormatter::try_new(column, &options).unwrap())
            .collect();
        for row in 0..batch.num_rows() {
            rows.push(
                (formatters.iter())
                    .map(|formatter| formatter.value(row).to_string())
                    .collect(),
            );
        }
    }
    rows
}

/// The rows of the table `name` of `tables`, each with the values of the columns `columns`, by
/// their indices, joined by ` | `.
async fn table(tables: &[Table], name: &str, columns: &[usize]) -> Vec<String> {
    (rows(tables, name).await.into_iter())
        .map(|row| {
            let values: Vec<&str> = columns.iter().map(|&index| row[index].as_str()).collect();
            values.join(" | ")
        })
        .collect()
}

/// The rows of [`table`] of the module `util`.
async fn util(tables: &[Table], name: &str, columns: &[usize]) -> Vec<String> {
    let rows = rows(tables, name).await.into_iter();
    (rows.filter(|row| row[0] == "util"))
        .map(|row| {
            let values: Vec<&str> = columns.iter().map(|&index| row[index].as_str()).collect();
            values.join(" | ")
        })
        .collect()
}

#[tokio::test]
async fn the_tables_hold_public_relations_in_their_module() {
    let root = tempfile::tempdir().unwrap();
    let InformationSchema { tables, schemas } = tables(root.path()).await;
    // INFORMATION_SCHEMA accepts a module qualifier only.
    assert_eq!(
        schemas,
        [
            "store",
            "util",
            "avenger.prelude",
            "avenger.stack",
            "avenger.distribution",
            "avenger.events",
            "avenger.tools",
            "avenger.controls",
            "avenger.raster",
            "avenger.geo_raster",
        ]
    );
    let names: Vec<String> = tables.iter().map(|table| table.names.join(".")).collect();
    assert_eq!(
        names,
        [
            "SCHEMATA",
            "SCHEMATA_OPTIONS",
            "TABLES",
            "TABLE_OPTIONS",
            "COLUMNS",
            "COLUMN_FIELD_PATHS",
            "VIEWS",
            "ROUTINES",
            "ROUTINE_OPTIONS",
            "PARAMETERS",
            "MODULES",
            "MODULE_OPTIONS",
            "CONSTANTS",
            "CONSTANT_OPTIONS",
        ]
        .map(|name| format!("INFORMATION_SCHEMA.{name}"))
    );
    // The schema that holds a table without a `CREATE SCHEMA` has no `ddl`.
    assert_eq!(
        table(&tables, "SCHEMATA", &[0, 1, 2]).await,
        ["store | shop | CREATE PUBLIC SCHEMA shop OPTIONS (description = 'The shop')",]
    );
    assert_eq!(
        table(&tables, "SCHEMATA_OPTIONS", &[1, 2, 3, 4]).await,
        [r#"shop | description | STRING | "The shop""#]
    );
    // No row of a private table.
    assert_eq!(
        table(&tables, "TABLES", &[0, 1, 2, 3, 4, 6]).await,
        [
            "store | shop | sales | EXTERNAL | NO | modules/store.av.sql",
            "store | shop | big | VIEW | NO | modules/store.av.sql",
            "store |  | readings | EXTERNAL | NO | modules/store.av.sql",
            "store |  | parts | EXTERNAL | NO | modules/store.av.sql",
            "store |  | nested | BASE TABLE | NO | modules/store.av.sql",
        ]
    );
    let ddl = &rows(&tables, "TABLES").await[1][5];
    assert_eq!(
        ddl,
        "CREATE PUBLIC VIEW shop.big AS (FROM shop.sales |> WHERE amount > 1)"
    );
    // The options of the files of a `LOAD DATA`, and literals with their quotes.
    assert_eq!(
        table(&tables, "TABLE_OPTIONS", &[1, 2, 3, 4, 5]).await,
        [
            r#"shop | sales | format | STRING | "CSV""#,
            r#"shop | sales | uris | ARRAY<STRING> | ["sales.csv"]"#,
            r#"shop | sales | description | STRING | "Monthly \"sales\"""#,
            r#" | readings | format | STRING | "CSV""#,
            r#" | readings | uris | ARRAY<STRING> | ["readings/"]"#,
            r#" | readings | hive_partition_uri_prefix | STRING | "readings/""#,
            r#" | parts | format | STRING | "CSV""#,
            r#" | parts | uris | ARRAY<STRING> | ["parts/"]"#,
            r#" | parts | hive_partition_uri_prefix | STRING | "parts/""#,
            " | parts | skip_leading_rows | INT64 | 1",
        ]
    );
    // The partition columns of a list and of a Hive layout's keys.
    assert_eq!(
        table(&tables, "COLUMNS", &[2, 3, 4, 5, 6, 7, 8]).await,
        [
            "sales | region | 1 | YES | STRING | NO | NO",
            "sales | amount | 2 | YES | INT64 | NO | NO",
            "big | region | 1 | YES | STRING | NO | NO",
            "big | amount | 2 | YES | INT64 | NO | NO",
            "readings | value | 1 | YES | INT64 | NO | NO",
            "readings | year | 2 | NO | INT64 | NO | YES",
            "parts | part | 1 | NO | STRING | NO | NO",
            "parts | year | 2 | NO | INT64 | NO | YES",
            "nested | detail | 1 | YES | STRUCT<name STRING, amounts STRUCT<value INT64>> | NO | NO",
        ]
    );
    let paths = table(&tables, "COLUMN_FIELD_PATHS", &[2, 3, 4, 5, 6]).await;
    assert_eq!(
        paths[6..],
        [
            "parts | part | part | STRING | The part",
            "parts | year | year | INT64 | -",
            "nested | detail | detail | STRUCT<name STRING, amounts STRUCT<value INT64>> | -",
            "nested | detail | detail.name | STRING | -",
            "nested | detail | detail.amounts | STRUCT<value INT64> | -",
            "nested | detail | detail.amounts.value | INT64 | -",
        ]
    );
    assert_eq!(
        table(&tables, "VIEWS", &[1, 2, 3, 4]).await,
        ["shop | big | FROM shop.sales |> WHERE amount > 1 | YES"]
    );
}

#[tokio::test]
async fn the_tables_hold_the_public_definitions_of_the_modules() {
    let root = tempfile::tempdir().unwrap();
    let tables = tables(root.path()).await.tables;
    assert_eq!(
        util(&tables, "MODULES", &[0, 1, 2]).await,
        ["util | modules/util.av.sql | MODULE util OPTIONS (description = 'Helpers')"]
    );
    assert_eq!(
        util(&tables, "MODULE_OPTIONS", &[0, 1, 2, 3]).await,
        [r#"util | description | STRING | "Helpers""#]
    );
    // The type of a function with parameters of types, as the analysis infers it, also of a window
    // function, and none of a function of `ANY TYPE` or of a table function. No row of a private function.
    assert_eq!(
        util(&tables, "ROUTINES", &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]).await,
        [
            "util |  | twice | util |  | twice | FUNCTION | INT64 | SQL | x * 2 | -",
            "util |  | add_any | util |  | add_any | FUNCTION | - | SQL | x + y | -",
            "util |  | total | util |  | total | AGGREGATE FUNCTION | Amount<FLOAT64> | SQL | SUM(x) | -",
            "util |  | change | util |  | change | WINDOW FUNCTION | FLOAT64 | SQL | v - LAG(v, n) OVER w | -",
            "util |  | above | util |  | above | TABLE FUNCTION | - | SQL | FROM t |> WHERE amount > n | -",
        ]
    );
    assert_eq!(
        rows(&tables, "ROUTINES").await[0][11],
        "CREATE PUBLIC FUNCTION twice(x INT64) AS (x * 2) OPTIONS (description = 'Doubles', examples = [('twice(2)', '4')])"
    );
    assert_eq!(
        util(&tables, "ROUTINE_OPTIONS", &[2, 3, 4, 5]).await,
        [
            r#"twice | description | STRING | "Doubles""#,
            r#"twice | examples | ARRAY<STRUCT<STRING, STRING>> | [("twice(2)", "4")]"#,
            // A parameter's options are no options of its function.
            r#"change | mark_window | STRING | "series""#,
        ]
    );
    assert_eq!(
        util(&tables, "PARAMETERS", &[2, 3, 4, 5, 6]).await,
        [
            "twice | 0 | YES | - | INT64",
            "twice | 1 | NO | x | INT64",
            "add_any | 0 | YES | - | -",
            "add_any | 1 | NO | x | ANY TYPE",
            "add_any | 2 | NO | y | ANY TYPE",
            "total | 0 | YES | - | Amount<FLOAT64>",
            "total | 1 | NO | x | Amount<Amount>",
            "change | 0 | YES | - | FLOAT64",
            "change | 1 | NO | v | FLOAT64",
            "change | 2 | NO | n | INT64",
            "above | 0 | YES | - | -",
            "above | 1 | NO | t | ANY TABLE",
            "above | 2 | NO | amount | COLUMN OF t",
            "above | 3 | NO | n | INT64",
        ]
    );
    // No row of a private constant.
    assert_eq!(
        util(&tables, "CONSTANTS", &[0, 1, 2, 3, 4, 5]).await,
        ["util |  | ten | INT64 | 10 | CREATE PUBLIC CONSTANT ten = 10 OPTIONS (description = 'Ten')"]
    );
    assert_eq!(
        util(&tables, "CONSTANT_OPTIONS", &[2, 3, 4, 5]).await,
        [r#"ten | description | STRING | "Ten""#]
    );
}

#[tokio::test]
async fn the_tables_hold_the_public_definitions_of_the_standard_modules() {
    let root = tempfile::tempdir().unwrap();
    let tables = tables(root.path()).await.tables;
    let standard = |rows: Vec<String>| -> Vec<String> {
        (rows.into_iter())
            .filter(|row| row.contains("avenger."))
            .collect()
    };
    // A standard module has no file.
    assert_eq!(
        standard(table(&tables, "MODULES", &[0, 1]).await),
        [
            "avenger.prelude | -",
            "avenger.stack | -",
            "avenger.distribution | -",
            "avenger.events | -",
            "avenger.tools | -",
            "avenger.controls | -",
            "avenger.raster | -",
            "avenger.geo_raster | -",
        ]
    );
    // A routine has its rows in the module that defines it, and not in the prelude that imports it.
    assert_eq!(
        standard(table(&tables, "ROUTINES", &[0, 2, 6, 7]).await),
        [
            "avenger.stack | stack | WINDOW FUNCTION | STRUCT<start FLOAT64, end FLOAT64>",
            "avenger.distribution | mark_boxplot | AGGREGATE FUNCTION | -"
        ]
    );
    let parameters = standard(table(&tables, "PARAMETERS", &[0, 2, 3, 5]).await);
    assert_eq!(parameters[1], "avenger.stack | stack | 1 | value");
}

#[tokio::test]
async fn struct_spread_and_open_bound_signatures_in_information_schema() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (path, text) in [
        (
            "avenger.toml",
            "[project]\nname = \"struct-info\"\nformat = 1\n",
        ),
        (
            "modules/geom.av.sql",
            "MODULE geom;
CREATE PUBLIC TYPE Body AS STRUCT<x FLOAT64, y FLOAT64, r FLOAT64>;
CREATE PUBLIC FUNCTION project_3d(p STRUCT<Body.* EXCEPT (r), ...>) RETURNS STRUCT<Body.* EXCEPT (r), z FLOAT64> AS (
    STRUCT<Body.* EXCEPT (r), z FLOAT64> { x: p.x, y: p.y, z: 0.0 }
);",
        ),
    ] {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let files = ProjectFiles::find(root).await.unwrap();
    let mut analysis = Analysis::new(&files).await.unwrap();
    let (_, state) = Loader::load(files, SessionContext::new()).await.unwrap();
    analysis.apply(&state);
    let schema = information_schema::tables(&analysis, &state, "struct-info");
    let routines = table(&schema.tables, "ROUTINES", &[0, 2, 7]).await;
    assert!(
        routines
            .iter()
            .any(|row| row == "geom | project_3d | STRUCT<Body.* EXCEPT (r), z FLOAT64>"),
        "{routines:?}"
    );
    let params = table(&schema.tables, "PARAMETERS", &[0, 2, 5, 6]).await;
    assert!(
        params
            .iter()
            .any(|row| row == "geom | project_3d | p | STRUCT<Body.* EXCEPT (r), ...>"),
        "{params:?}"
    );
}
