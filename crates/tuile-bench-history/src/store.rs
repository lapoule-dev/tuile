// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The bench's store, read and never written.
//!
//! Three calls are made on it and no others: a listing with a delimiter (to
//! walk the key's levels without an index file, §3.2), an object's size, and a
//! byte range of an object. The credential it is given should allow no write,
//! and nothing here would use one.
//!
//! The endpoint, the bucket and the credential all come from the environment
//! at deploy time: no name of a store, a bucket or a host is in this
//! repository.

use std::ops::Range;
use std::sync::Arc;

use object_store::aws::AmazonS3Builder;
use object_store::path::Path as StorePath;
use object_store::ObjectStore;

use crate::summary::{self, Footer, MetadataIndex, TAIL};

/// Reading the store went wrong.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the store: {0}")]
    Store(#[from] object_store::Error),
    #[error("{key}: {source}")]
    Malformed {
        key: String,
        #[source]
        source: summary::Malformed,
    },
    #[error("{0}")]
    Refused(String),
}

/// What the server was told about the store, all of it from the environment.
#[derive(Debug, Clone)]
pub struct Config {
    /// The S3-compatible endpoint.
    pub endpoint: String,
    /// The bucket holding `runs/`, `scenes/` and `corridors/`.
    pub bucket: String,
    pub region: String,
}

impl Config {
    /// Read the configuration, saying exactly what is missing rather than
    /// starting without it.
    ///
    /// # Errors
    /// The names that are not set.
    pub fn from_env() -> Result<Self, String> {
        let get = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let endpoint = get("BENCH_STORE_ENDPOINT");
        let bucket = get("BENCH_STORE_BUCKET");
        let missing: Vec<&str> = [
            ("BENCH_STORE_ENDPOINT", &endpoint),
            ("BENCH_STORE_BUCKET", &bucket),
        ]
        .iter()
        .filter(|(_, v)| v.is_none())
        .map(|(n, _)| *n)
        .collect();
        if !missing.is_empty() {
            return Err(format!("not set: {}", missing.join(", ")));
        }
        Ok(Self {
            endpoint: endpoint.unwrap_or_default(),
            bucket: bucket.unwrap_or_default(),
            region: get("BENCH_STORE_REGION").unwrap_or_else(|| "auto".to_owned()),
        })
    }
}

/// The store, read-only.
#[derive(Clone)]
pub struct Store {
    inner: Arc<dyn ObjectStore>,
}

impl Store {
    /// The store the configuration names. The credential is read from the
    /// environment by the builder (`AWS_ACCESS_KEY_ID`,
    /// `AWS_SECRET_ACCESS_KEY`), so it never passes through this crate's own
    /// values and cannot be printed by it.
    ///
    /// # Errors
    /// Whatever the builder refuses.
    pub fn open(config: &Config) -> Result<Self, Error> {
        let inner = AmazonS3Builder::from_env()
            .with_endpoint(&config.endpoint)
            .with_bucket_name(&config.bucket)
            .with_region(&config.region)
            .build()?;
        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    /// A store already built, for a test.
    #[must_use]
    pub fn over(inner: Arc<dyn ObjectStore>) -> Self {
        Self { inner }
    }

    /// The names one level under `prefix`, without their trailing separator.
    ///
    /// This is how every level of a key is walked: there is no index file, so
    /// a reader lists by prefix with `/` as the delimiter and two parallel
    /// runs never race over one.
    ///
    /// # Errors
    /// Whatever the store answers.
    pub async fn children(&self, prefix: &str) -> Result<Vec<String>, Error> {
        let path = StorePath::from(prefix);
        let listed = self.inner.list_with_delimiter(Some(&path)).await?;
        let mut out: Vec<String> = listed
            .common_prefixes
            .iter()
            .filter_map(|p| p.parts().next_back().map(|part| part.as_ref().to_owned()))
            .collect();
        out.sort();
        Ok(out)
    }

    /// An object's size, or `None` when there is no such object.
    ///
    /// # Errors
    /// Whatever the store answers, other than "no such object".
    pub async fn size(&self, key: &str) -> Result<Option<u64>, Error> {
        match self.inner.head(&StorePath::from(key)).await {
            Ok(meta) => Ok(Some(meta.size)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Bytes `range` of an object.
    ///
    /// # Errors
    /// Whatever the store answers.
    pub async fn range(&self, key: &str, range: Range<u64>) -> Result<Vec<u8>, Error> {
        let bytes = self.inner.get_range(&StorePath::from(key), range).await?;
        Ok(bytes.to_vec())
    }

    /// Whether a run's session is finished, and its manifest if it is: the
    /// three ranged reads of §3.2, never the file.
    ///
    /// `None` means the run is still being written, or is not there at all —
    /// either way every reader ignores it.
    ///
    /// # Errors
    /// Whatever the store answers, and a session that does not read as the
    /// contract says.
    pub async fn manifest(&self, session_key: &str) -> Result<Option<serde_json::Value>, Error> {
        let Some(total) = self.size(session_key).await? else {
            return Ok(None);
        };
        if total < TAIL {
            return Ok(None);
        }
        let tail = self.range(session_key, total - TAIL..total).await?;
        let footer: Footer = match summary::footer(&tail) {
            Ok(f) => f,
            // A file still being written is not an error to report: it is a
            // run that has not finished, and it is passed over in silence.
            Err(summary::Malformed::NoMagic) => return Ok(None),
            Err(source) => {
                return Err(Error::Malformed {
                    key: session_key.to_owned(),
                    source,
                })
            }
        };
        if !footer.has_summary() {
            return Ok(None);
        }
        let section = self
            .range(session_key, footer.summary_start..total - TAIL)
            .await?;
        let indexes = summary::metadata_indexes(&section).map_err(|source| Error::Malformed {
            key: session_key.to_owned(),
            source,
        })?;
        let Some(index) = indexes
            .into_iter()
            .find(|i: &MetadataIndex| i.name == summary::MANIFEST)
        else {
            return Ok(None);
        };
        let record = self
            .range(session_key, index.offset..index.offset + index.length)
            .await?;
        let (_, map) = summary::metadata(&record).map_err(|source| Error::Malformed {
            key: session_key.to_owned(),
            source,
        })?;
        summary::manifest_json(&map)
            .map(Some)
            .map_err(Error::Refused)
    }
}
