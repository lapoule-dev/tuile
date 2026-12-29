// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A bucket served over HTTP, read by the browser's own requests, by range:
//! the tile store a page's render reads its pack's tiles in. A key is a path
//! below the base address. Nothing is listed: a store is read by the names
//! its catalog and manifests give.

use std::ops::Range;

use async_trait::async_trait;
use js_sys::{Reflect, Uint8Array};
use tuile_repository::{Entry, Listing, Objects, RepoError};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Request, RequestInit, Response};

use crate::opfs::said;

/// The objects below an address.
///
/// `Send + Sync` as the contract asks, and soundly so: it holds its address,
/// never a JavaScript object.
#[derive(Debug, Clone)]
pub struct Ranged {
    base: String,
}

impl Ranged {
    /// The objects below `base`, an address the page may fetch from (the
    /// same origin, or one that allows it and exposes `Content-Length`,
    /// `Content-Range` and `ETag`).
    pub fn new(base: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
        }
    }

    fn url(&self, key: &str) -> String {
        format!("{}/{}", self.base, key.trim_start_matches('/'))
    }

    async fn fetch(
        &self,
        key: &str,
        method: &str,
        range: Option<Range<u64>>,
    ) -> Result<Response, RepoError> {
        let fail = |e: JsValue| RepoError::Store(format!("{key}: {}", said(&e)));
        let init = RequestInit::new();
        init.set_method(method);
        let request = Request::new_with_str_and_init(&self.url(key), &init).map_err(fail)?;
        if let Some(range) = &range {
            request
                .headers()
                .set("Range", &format!("bytes={}-{}", range.start, range.end - 1))
                .map_err(fail)?;
        }
        let global = js_sys::global();
        let fetch: js_sys::Function = Reflect::get(&global, &"fetch".into())
            .map_err(fail)?
            .dyn_into()
            .map_err(fail)?;
        let promise: js_sys::Promise = fetch
            .call1(&global, &request)
            .map_err(fail)?
            .dyn_into()
            .map_err(fail)?;
        let response: Response = JsFuture::from(promise)
            .await
            .map_err(fail)?
            .dyn_into()
            .map_err(fail)?;
        match response.status() {
            404 | 410 => Err(RepoError::NotFound(key.to_string())),
            200..=299 => Ok(response),
            status => Err(RepoError::Store(format!("{key}: HTTP {status}"))),
        }
    }

    async fn bytes(key: &str, response: Response) -> Result<Vec<u8>, RepoError> {
        let fail = |e: JsValue| RepoError::Store(format!("{key}: {}", said(&e)));
        let buffer = JsFuture::from(response.array_buffer().map_err(fail)?)
            .await
            .map_err(fail)?;
        Ok(Uint8Array::new(&buffer).to_vec())
    }
}

#[async_trait(?Send)]
impl Objects for Ranged {
    fn label(&self) -> String {
        self.base.clone()
    }

    async fn list(&self, prefix: &str) -> Result<Vec<Entry>, RepoError> {
        Err(RepoError::Store(format!(
            "{}: an address lists nothing (asked for {prefix:?})",
            self.base
        )))
    }

    async fn browse(&self, _prefix: &str) -> Result<Listing, RepoError> {
        Ok(Listing::default())
    }

    async fn size(&self, key: &str) -> Result<u64, RepoError> {
        Ok(self.stat(key).await?.0)
    }

    async fn stat(&self, key: &str) -> Result<(u64, Option<String>), RepoError> {
        let response = self.fetch(key, "HEAD", None).await?;
        let headers = response.headers();
        let size = headers
            .get("Content-Length")
            .ok()
            .flatten()
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or_else(|| RepoError::Store(format!("{key}: no Content-Length")))?;
        Ok((size, headers.get("ETag").ok().flatten()))
    }

    async fn read(&self, key: &str, range: Range<u64>) -> Result<Vec<u8>, RepoError> {
        if range.start >= range.end {
            return Ok(Vec::new());
        }
        let response = self.fetch(key, "GET", Some(range.clone())).await?;
        let whole = response.status() == 200;
        let bytes = Self::bytes(key, response).await?;
        // A server that ignores the range sends the whole object.
        let bytes = if whole {
            bytes
                .get(range.start as usize..range.end as usize)
                .ok_or_else(|| RepoError::Store(format!("{key}: shorter than {}", range.end)))?
                .to_vec()
        } else {
            bytes
        };
        if bytes.len() as u64 != range.end - range.start {
            return Err(RepoError::Store(format!(
                "{key}: {} bytes read of {}",
                bytes.len(),
                range.end - range.start
            )));
        }
        Ok(bytes)
    }

    async fn read_all(&self, key: &str) -> Result<Vec<u8>, RepoError> {
        let response = self.fetch(key, "GET", None).await?;
        Self::bytes(key, response).await
    }
}
