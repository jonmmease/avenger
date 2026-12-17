//! An execution host can prepare selected JavaScript modules before any
//! variable, table or output plan runs. Static analysis never calls it.
use avenger_sql_js_functions::Definitions;
use datafusion::common::Result;
use std::{future::Future, path::PathBuf, pin::Pin, sync::Arc};

pub type Preparation = Pin<Box<dyn Future<Output = Result<Definitions>> + Send>>;

/// Session extension. The path is present only for FileSource::directory.
/// Hosts of virtual projects can supply their own in-memory implementation.
pub struct JavaScriptPreparer(
    pub Arc<dyn Fn(Option<PathBuf>, Definitions) -> Preparation + Send + Sync>,
);
