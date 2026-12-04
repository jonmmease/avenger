//! The `sql` examples of the guide and of the README, and the tables that they read, for the
//! tests that run them: of avenger-sql, and of avenger-sql-project, which includes this file by
//! its path.

#![allow(dead_code)]

use std::sync::Arc;

use datafusion::{
    arrow::datatypes::{DataType, Field, Schema},
    datasource::MemTable,
    prelude::SessionContext,
};

/// The `sql` examples of a Markdown text.
pub fn examples(text: &str) -> Vec<&str> {
    (text.split("```sql\n").skip(1))
        .map(|rest| rest.split("```").next().unwrap())
        .collect()
}

/// The examples of `text` that run as chart scripts in a session: those that parse as chart
/// scripts and have no tables of files of their own.
pub fn chart_scripts(text: &str) -> Vec<&str> {
    (examples(text).into_iter())
        .filter(|example| avenger_sql_syntax::parse(example).ok() && !reads_files(example))
        .collect()
}

/// Whether the chart script `example` has its own tables of files.
pub fn reads_files(example: &str) -> bool {
    let root = avenger_sql_syntax::parse(example).syntax();
    !avenger_sql::data::file_reads(&root, Default::default()).is_empty()
}

/// `ctx`, a session of the tests' tables, with the tables that only the examples read: the orders and
/// customers of the SPEC's joins, the prices of `MATCH_RECOGNIZE`, and the catches, sales, and
/// monthly sales of the README's transforms. These tables are empty, since those examples are not
/// charts, and their columns are those that the examples read.
pub fn session(ctx: SessionContext) -> SessionContext {
    let column = |name: &str, data_type: DataType| Field::new(name, data_type, true);
    let tables = [
        (
            "orders",
            vec![
                column("customer_id", DataType::Int64),
                column("total", DataType::Float64),
            ],
        ),
        (
            "customers",
            vec![
                column("customer_id", DataType::Int64),
                column("region", DataType::Utf8),
            ],
        ),
        (
            "prices",
            vec![
                column("symbol", DataType::Utf8),
                column("day", DataType::Date32),
                column("price", DataType::Float64),
            ],
        ),
        (
            "catches",
            vec![
                column("port", DataType::Utf8),
                column("tons", DataType::Float64),
                column("region", DataType::Utf8),
            ],
        ),
        (
            "sales",
            vec![
                column("month", DataType::Date32),
                column("region", DataType::Utf8),
                column("units", DataType::Int64),
            ],
        ),
        (
            "monthly",
            vec![
                column("month", DataType::Date32),
                column("region", DataType::Utf8),
                column("units", DataType::Int64),
            ],
        ),
        (
            "cells",
            vec![
                column("x", DataType::Int64),
                column("y", DataType::Int64),
                column("open", DataType::Boolean),
            ],
        ),
    ];
    for (name, columns) in tables {
        let table = MemTable::try_new(Arc::new(Schema::new(columns)), vec![vec![]]).unwrap();
        ctx.register_table(name, Arc::new(table)).unwrap();
    }
    ctx
}
