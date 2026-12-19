//! Host types, SQL constants and Arrow conversions for external functions.
pub mod codec;
pub mod decimal;
pub mod nested;
pub mod table;
pub mod time;
pub mod visit;
use datafusion::{
    arrow::datatypes::{DataType, Field},
    common::{exec_err, Result},
};
use serde::{Deserialize, Serialize};
use std::{fmt, sync::Arc};
pub const MAX_BYTES: usize = 64 << 20;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Kind {
    Scalar,
    Aggregate,
    Window,
    Table,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Parameter {
    pub name: String,
    pub ty: ValueType,
    pub constant: bool,
    pub allowed: Option<Vec<Vec<u8>>>,
}

/// SQL types as seen by guest functions. Physical Arrow layouts are resolved at invocation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ValueType {
    Boolean,
    Int64,
    Float64,
    String,
    Numeric,
    BigNumeric,
    Bytes,
    Date,
    Timestamp,
    Array(Box<ValueType>),
    Struct(#[serde(deserialize_with = "read_fields")] Vec<(String, ValueType)>),
}

// Limit wide signatures while serde_json is decoding the publication. Its
// recursion limit also applies before the complete definition is validated.
fn read_fields<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<(String, ValueType)>, D::Error> {
    struct Fields;
    impl<'de> serde::de::Visitor<'de> for Fields {
        type Value = Vec<(String, ValueType)>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("named external function struct fields")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut fields = Vec::new();
            let mut left = 1023;
            while let Some((name, ty)) = seq.next_element::<(String, ValueType)>()? {
                ty.validate(2, &mut left)
                    .map_err(serde::de::Error::custom)?;
                fields.push((name, ty));
            }
            Ok(fields)
        }
    }
    d.deserialize_seq(Fields)
}

impl ValueType {
    pub fn arrow(&self) -> DataType {
        match self {
            Self::Boolean => DataType::Boolean,
            Self::Int64 => DataType::Int64,
            Self::Float64 => DataType::Float64,
            Self::Numeric => DataType::Decimal128(38, 9),
            Self::BigNumeric => DataType::Decimal256(76, 38),
            Self::Bytes => DataType::Binary,
            Self::Date => DataType::Date32,
            Self::Timestamp => DataType::Timestamp(
                datafusion::arrow::datatypes::TimeUnit::Microsecond,
                Some("UTC".into()),
            ),
            Self::Array(t) => DataType::List(Arc::new(Field::new("item", t.arrow(), true))),
            Self::Struct(fields) => DataType::Struct(
                fields
                    .iter()
                    .map(|(name, t)| Field::new(name, t.arrow(), true))
                    .collect(),
            ),
            Self::String => DataType::Utf8View,
        }
    }

    pub fn validate(&self, depth: usize, left: &mut usize) -> Result<()> {
        if depth > 32 || *left == 0 {
            return exec_err!("external function signature exceeds nesting or field limit");
        }
        *left -= 1;
        match self {
            Self::Array(t) => {
                if matches!(**t, Self::Array(_)) {
                    return exec_err!(
                        "external function SQL arrays cannot directly contain arrays"
                    );
                }
                t.validate(depth + 1, left)?;
            }
            Self::Struct(fields) => {
                let mut seen = std::collections::HashSet::new();
                if fields.is_empty() {
                    return exec_err!("Empty external function struct");
                }
                for (name, t) in fields {
                    if name.is_empty() || !seen.insert(name.to_ascii_lowercase()) {
                        return exec_err!("external function structs require unique named fields");
                    }
                    t.validate(depth + 1, left)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    pub fn accepts(&self, physical: &DataType) -> bool {
        if let DataType::Dictionary(_, value) = physical {
            return self.accepts(value);
        }
        match self {
            Self::Array(element) => match physical {
                DataType::List(f)
                | DataType::LargeList(f)
                | DataType::ListView(f)
                | DataType::LargeListView(f)
                | DataType::FixedSizeList(f, _) => element.accepts(f.data_type()),
                _ => false,
            },
            Self::Struct(fields) => {
                matches!(physical,DataType::Struct(cols) if cols.len()==fields.len() && fields.iter().zip(cols).all(|((_,t),c)| t.accepts(c.data_type())))
            }
            Self::Int64 => physical.is_integer(),
            Self::Float64 => physical.is_floating(),
            Self::Numeric => matches!(
                physical,
                DataType::Decimal32(..) | DataType::Decimal64(..) | DataType::Decimal128(..)
            ),
            Self::BigNumeric => matches!(physical, DataType::Decimal256(..)),
            Self::Bytes => matches!(
                physical,
                DataType::Binary
                    | DataType::BinaryView
                    | DataType::LargeBinary
                    | DataType::FixedSizeBinary(_)
            ),
            Self::Date => matches!(physical, DataType::Date32 | DataType::Date64),
            Self::Timestamp => matches!(physical, DataType::Timestamp(_, Some(_))),
            Self::String => matches!(
                physical,
                DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View
            ),
            _ => self.arrow() == *physical,
        }
    }
}
mod options;
pub use options::*;

/// An execution shares cancellation and the active deadline across languages.
#[derive(Clone, Debug, Default)]
pub struct Budget {
    pub state_bytes: Arc<std::sync::atomic::AtomicUsize>,
    pub cancelled: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    pub start: Arc<std::sync::OnceLock<std::time::Instant>>,
}

/// The number of guest calls that run at once: the threads of the guest runtime, and the Wasm
/// instances that are live together.
#[cfg(not(target_arch = "wasm32"))]
pub fn parallelism() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// Always reserve a JS slot first in mixed jobs. These permits bound
/// blocking coordinators. Wasmtime separately bounds live instances.
#[cfg(not(target_arch = "wasm32"))]
pub async fn admit(js: bool, wasm: bool) -> impl Send {
    use tokio::sync::Semaphore;
    static JS: Semaphore = Semaphore::const_new(2);
    static WASM: Semaphore = Semaphore::const_new(4);
    let a = if js {
        Some(JS.acquire().await.expect("permanent pool"))
    } else {
        None
    };
    let b = if wasm {
        Some(WASM.acquire().await.expect("permanent pool"))
    } else {
        None
    };
    (a, b)
}

/// The result of `work`, the planning or the execution of a plan with JavaScript calls (`js`),
/// Wasm calls (`wasm`), or both, as a task of the guest runtime, once the guests admit it. Each
/// partition of the plan is a task of that runtime, so its guest calls run in parallel. The
/// task stops at its next wait when the caller drops this future.
#[cfg(not(target_arch = "wasm32"))]
pub async fn on_guest_runtime<T, F>(js: bool, wasm: bool, work: F) -> Result<T>
where
    T: Send + 'static,
    F: std::future::Future<Output = Result<T>> + Send + 'static,
{
    struct Abort<T>(tokio::task::JoinHandle<T>);
    impl<T> Drop for Abort<T> {
        fn drop(&mut self) {
            self.0.abort()
        }
    }
    let slot = admit(js, wasm).await;
    let mut task = Abort(guest_runtime()?.spawn(async move {
        let _slot = slot;
        work.await
    }));
    (&mut task.0)
        .await
        .map_err(|e| datafusion::common::DataFusionError::External(Box::new(e)))?
}

/// The runtime of every plan with guest calls, with a worker for each core. It starts at the
/// first such plan and lives as long as the process.
#[cfg(not(target_arch = "wasm32"))]
fn guest_runtime() -> Result<&'static tokio::runtime::Runtime> {
    static RUNTIME: std::sync::OnceLock<std::result::Result<tokio::runtime::Runtime, String>> =
        std::sync::OnceLock::new();
    let runtime = RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(parallelism())
            .thread_name("avenger-guest")
            .enable_all()
            .build()
            .map_err(|e| e.to_string())
    });
    match runtime {
        Ok(runtime) => Ok(runtime),
        Err(e) => datafusion::common::exec_err!("The guest runtime did not start: {e}"),
    }
}

/// The result of `call`, a synchronous guest call. On a worker of a multi-thread runtime the
/// worker gives its other tasks to another thread first, so a call that waits or runs long
/// does not hold up the tasks that feed and drain the plan's partitions.
pub fn blocking<T>(call: impl FnOnce() -> T) -> T {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use tokio::runtime::{Handle, RuntimeFlavor};
        if Handle::try_current().is_ok_and(|h| h.runtime_flavor() == RuntimeFlavor::MultiThread) {
            return tokio::task::block_in_place(call);
        }
    }
    call()
}
