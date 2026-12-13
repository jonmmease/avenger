//! Project entries with host-owned, read-only Parquet contents.
use avenger_sql_project::{FileSource, ProjectFiles};
use bytes::Bytes;
use datafusion::object_store::{path::Path, *};
use futures::{
    channel::oneshot,
    stream::{self, BoxStream},
    StreamExt,
};
use std::{
    collections::{HashMap, HashSet},
    fmt,
    sync::Arc,
};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(catch, js_name = avengerReadRange)]
    async fn read_range(
        request: u32,
        id: u32,
        start: f64,
        end: f64,
    ) -> std::result::Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = avengerCancelRead)]
    fn cancel_read(request: u32);
}

#[derive(Debug, serde::Deserialize)]
pub(crate) struct Mount {
    path: String,
    id: u32,
    size: u64,
}

/// Empty entries put remote files in the same directory listing as local files.
/// Only the host knows the source URLs. It returns bytes on demand.
pub(crate) async fn open(
    name: &str,
    mut entries: Vec<(String, Vec<u8>)>,
    mounts: Vec<Mount>,
) -> std::result::Result<crate::project::Queries, String> {
    let mut remote = HashMap::new();
    let mut ids = HashSet::new();
    let local_paths = entries
        .iter()
        .map(|(path, _)| {
            path.split('/')
                .filter(|s| !matches!(*s, "" | "."))
                .collect::<Vec<_>>()
                .join("/")
        })
        .collect::<HashSet<_>>();
    for mount in mounts {
        let path = Path::parse(&mount.path).map_err(|e| e.to_string())?;
        if local_paths.contains(path.as_ref())
            || path.as_ref() != mount.path
            || !mount.path.ends_with(".parquet")
            || mount.size == 0
            || mount.size > 9_007_199_254_740_991
            || !ids.insert(mount.id)
            || remote.contains_key(&path)
        {
            return Err("Invalid or duplicate Parquet mount".into());
        }
        entries.push((mount.path.clone(), Vec::new()));
        remote.insert(path, mount);
    }

    let local = FileSource::embedded(name, entries)
        .await
        .map_err(|e| e.to_string())?;
    let paths = remote.keys().cloned().collect::<HashSet<_>>();
    let store = Mounted {
        inner: local.store().clone(),
        remote: Arc::new(remote),
        slots: tokio::sync::Semaphore::new(16),
        sequence: std::sync::atomic::AtomicU32::new(0),
    };
    let source =
        FileSource::new(Arc::new(store), local.base().clone()).map_err(|e| e.to_string())?;
    let files = ProjectFiles::open(source)
        .await
        .map_err(|e| e.to_string())?;
    if paths.iter().any(|p| {
        files.manifest().data.under_root(p.as_ref()).is_none()
            || !files.files().iter().any(|f| f == p.as_ref())
    }) {
        return Err("Parquet mounts must have distinct paths under the data directory".into());
    }
    let config = datafusion::prelude::SessionConfig::new()
        .with_extension(Arc::new(avenger_sql::data::ExactParquetMetadata(paths)));
    crate::project::Queries::with_config(files, config).await
}

#[derive(Debug)]
struct Mounted {
    inner: Arc<dyn ObjectStore>,
    remote: Arc<HashMap<Path, Mount>>,
    slots: tokio::sync::Semaphore,
    sequence: std::sync::atomic::AtomicU32,
}
impl fmt::Display for Mounted {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "read-only project store")
    }
}

fn err(reason: &'static str) -> Error {
    Error::Generic {
        store: "IDE",
        source: reason.into(),
    }
}
impl Mounted {
    fn fix(remote: &HashMap<Path, Mount>, mut m: ObjectMeta) -> ObjectMeta {
        if let Some(mount) = remote.get(&m.location) {
            m.size = mount.size;
            m.e_tag = None;
        }
        m
    }
}
#[async_trait::async_trait]
impl ObjectStore for Mounted {
    async fn get_ranges(&self, path: &Path, ranges: &[std::ops::Range<u64>]) -> Result<Vec<Bytes>> {
        if !self.remote.contains_key(path) {
            return self.inner.get_ranges(path, ranges).await;
        }
        coalesce_ranges(ranges, |range| self.get_range(path, range), 0).await
    }
    async fn get_opts(&self, path: &Path, opt: GetOptions) -> Result<GetResult> {
        let Some(mount) = self.remote.get(path) else {
            return self.inner.get_opts(path, opt).await;
        };
        let id = mount.id;
        let meta = Self::fix(&self.remote, self.inner.head(path).await?);
        opt.check_preconditions(&meta)?;
        let range = match opt.range {
            Some(ref r) => r.as_range(mount.size).map_err(|_| err("invalid range"))?,
            None if opt.head => 0..mount.size,
            None => return Err(err("unbounded read refused")),
        };
        let payload = if opt.head || range.is_empty() {
            Bytes::new()
        } else {
            let (start, end) = (range.start, range.end);
            // Share the host's 16 concurrent reads and 256 MiB limit across scans.
            let units = (end - start).div_ceil(16 * 1024 * 1024);
            if units > 16 {
                return Err(err("Parquet range exceeds the session limit"));
            }
            let _permit = self
                .slots
                .acquire_many(units as u32)
                .await
                .map_err(|_| err("closed"))?;
            let request = self
                .sequence
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                + 1;
            let (mut tx, rx) = oneshot::channel();
            // ObjectStore needs Send futures. Keep JS handles on the local task.
            wasm_bindgen_futures::spawn_local(async move {
                use futures::future::{select, Either};
                let read = read_range(request, id, start as f64, end as f64);
                futures::pin_mut!(read);
                let result = match select(read, tx.cancellation()).await {
                    Either::Left((reply, _)) => reply,
                    Either::Right(_) => {
                        cancel_read(request);
                        return;
                    }
                }
                .map_err(|_| err("host rejected read"))
                .and_then(|v| {
                    let buffer = v
                        .dyn_into::<js_sys::ArrayBuffer>()
                        .map_err(|_| err("expected a range buffer"))?;
                    let bytes = js_sys::Uint8Array::new(&buffer);
                    if u64::from(bytes.length()) != end - start {
                        return Err(err("wrong byte count"));
                    }
                    Ok(Bytes::from(bytes.to_vec()))
                });
                let _ = tx.send(result);
            });
            rx.await.map_err(|_| err("closed"))??
        };
        Ok(GetResult {
            meta,
            range,
            attributes: Default::default(),
            payload: GetResultPayload::Stream(stream::once(async move { Ok(payload) }).boxed()),
        })
    }
    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        let remote = self.remote.clone();
        self.inner
            .list(prefix)
            .map(move |r| r.map(|m| Self::fix(&remote, m)))
            .boxed()
    }
    async fn list_with_delimiter(&self, p: Option<&Path>) -> Result<ListResult> {
        let mut r = self.inner.list_with_delimiter(p).await?;
        r.objects = r
            .objects
            .into_iter()
            .map(|m| Self::fix(&self.remote, m))
            .collect();
        Ok(r)
    }
    async fn put_opts(&self, _: &Path, _: PutPayload, _: PutOptions) -> Result<PutResult> {
        Err(err("read only"))
    }
    async fn put_multipart_opts(
        &self,
        _: &Path,
        _: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        Err(err("read only"))
    }
    fn delete_stream(
        &self,
        _: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
        stream::once(async { Err(err("read only")) }).boxed()
    }
    async fn copy_opts(&self, _: &Path, _: &Path, _: CopyOptions) -> Result<()> {
        Err(err("read only"))
    }
}
