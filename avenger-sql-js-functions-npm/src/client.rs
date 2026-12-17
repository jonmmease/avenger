use anyhow::{Context, Result, ensure};
use avenger_lock::{MAX_BODY, MAX_BYTES, identity, module_id, satisfies, specifier};
use reqwest::{Url, header};
use std::{
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

#[derive(Default)]
pub(crate) struct Client {
    http: OnceLock<reqwest::Client>,
    count: AtomicU64,
    bytes: AtomicU64,
    #[cfg(test)]
    pub fake: Option<std::collections::BTreeMap<String, Vec<u8>>>,
}

impl Client {
    async fn fetch(&self, url: Url, metadata: bool) -> Result<Vec<u8>> {
        ensure!(
            self.count.fetch_add(1, Ordering::Relaxed) < 256,
            "More than 256 jsDelivr requests"
        );
        #[cfg(test)]
        if let Some(fake) = &self.fake {
            let data = fake
                .get(url.as_str())
                .with_context(|| format!("Unexpected request {url}"))?;
            self.charge(0, data.len())?;
            return Ok(data.clone());
        }
        if self.http.get().is_none() {
            let http = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(20))
                .no_gzip()
                .no_deflate()
                .no_brotli()
                .no_zstd()
                .build()?;
            let _ = self.http.set(http);
        }
        let mut response = self
            .http
            .get()
            .unwrap()
            .get(url.clone())
            .header(header::ACCEPT_ENCODING, "identity")
            .send()
            .await?;
        ensure!(
            response.status() == 200,
            "Unexpected HTTP {} for {url}",
            response.status()
        );
        let headers = response.headers();
        for value in headers.get_all(header::CONTENT_ENCODING) {
            ensure!(
                value.to_str()?.eq_ignore_ascii_case("identity"),
                "Encoded response from {url}"
            );
        }
        let mime = headers
            .get(header::CONTENT_TYPE)
            .context("Missing jsDelivr Content-Type")?
            .to_str()?
            .split(';')
            .next()
            .unwrap()
            .trim()
            .to_ascii_lowercase();
        ensure!(
            if metadata {
                mime == "application/json"
            } else {
                matches!(mime.as_str(), "text/javascript" | "application/javascript")
            },
            "Unexpected Content-Type {mime} for {url}"
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            self.charge(bytes.len(), chunk.len())?;
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
    fn charge(&self, len: usize, n: usize) -> Result<()> {
        ensure!(
            n as u64 <= MAX_BODY - len as u64
                && self.bytes.fetch_add(n as u64, Ordering::Relaxed) <= MAX_BYTES - n as u64,
            "jsDelivr download exceeds the size limit"
        );
        Ok(())
    }
    pub async fn resolve(&self, request: &str) -> Result<String> {
        let (name, range) = specifier(request).map_err(anyhow::Error::msg)?;
        if identity(request).is_ok() {
            return Ok(request.into());
        }
        let mut url = Url::parse(&format!(
            "https://data.jsdelivr.com/v1/packages/npm/{name}/resolved"
        ))?;
        url.query_pairs_mut()
            .append_pair("specifier", if range.is_empty() { "*" } else { range });
        let raw = self.fetch(url, true).await?;
        #[derive(serde::Deserialize)]
        struct Release {
            r#type: String,
            name: String,
            version: Option<String>,
        }
        let reply: Release = serde_json::from_slice(&raw)?;
        ensure!(
            reply.r#type == "npm" && reply.name == name,
            "Wrong jsDelivr package for {request}"
        );
        let version = reply
            .version
            .with_context(|| format!("No matching release for {request}"))?;
        let id = format!("{name}@{version}");
        satisfies(request, &id).map_err(anyhow::Error::msg)?;
        Ok(id)
    }
    pub async fn module(&self, id: &str) -> Result<Vec<u8>> {
        module_id(id).map_err(anyhow::Error::msg)?;
        self.fetch(
            Url::parse(&format!("https://cdn.jsdelivr.net/npm/{id}/+esm"))?,
            false,
        )
        .await
    }
}

#[cfg(test)]
impl Client {
    pub fn requests(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }
}
