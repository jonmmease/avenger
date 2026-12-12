//! Mount the test schema explicitly for queries that use its fixtures.
#![allow(dead_code)]
use avenger_sql::{analysis::Lifted, catalog::ModuleMount};
use datafusion::{common::Result, dataframe::DataFrame, prelude::SessionContext};

pub async fn fixture(ctx: &SessionContext) -> Result<ModuleMount> {
    ModuleMount::from_schema(ctx, vec!["fixture".into()], "public").await
}

pub fn script(query: &str) -> String {
    if query.starts_with("IMPORT MODULE fixture.*;") {
        query.to_owned()
    } else {
        format!("IMPORT MODULE fixture.*;\n{query}")
    }
}

pub async fn sql(ctx: &SessionContext, query: &str) -> Result<DataFrame> {
    avenger_sql::sql_with_mounts(ctx, &script(query), &[fixture(ctx).await?]).await
}
pub async fn lift(ctx: &SessionContext, query: &str) -> Result<Lifted> {
    avenger_sql::lift_with_mounts(&script(query), &[fixture(ctx).await?])
}
