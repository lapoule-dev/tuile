// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::stream::{self, StreamExt, TryStreamExt};
use object_store::aws::AmazonS3Builder;
use object_store::local::LocalFileSystem;
use object_store::path::Path as ObjectPath;
use object_store::{GetOptions, GetRange, ObjectStore, ObjectStoreExt, PutPayload, WriteMultipart};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub mod assemble;
pub mod composite;
pub mod compress;
pub mod concat;
pub mod executor;
pub mod job;
pub mod jobs;
pub mod launch;
pub mod produce;
pub mod progress;

/// What went wrong, in terms a job script can act on.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The key is not there. Distinct from every other failure because a
    /// caller often wants to know it — "is the pack baked yet?" — rather than
    /// die of it.
    #[error("not found: {0}")]
    NotFound(String),
    /// The bytes that arrived are not the bytes that were promised: a short
    /// read, a size that changed underneath a download.
    #[error("{key}: expected {expected} bytes, got {got}")]
    Truncated {
        key: String,
        expected: u64,
        got: u64,
    },
    #[error("configuration: {0}")]
    Config(String),
    #[error("{key}: {source}")]
    Store {
        key: String,
        #[source]
        source: object_store::Error,
    },
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl StoreError {
    fn store(key: &str, source: object_store::Error) -> Self {
        match source {
            object_store::Error::NotFound { .. } => StoreError::NotFound(key.to_string()),
            source => StoreError::Store {
                key: key.to_string(),
                source,
            },
        }
    }

    fn io(path: &Path, source: std::io::Error) -> Self {
        StoreError::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// One object in a listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub key: String,
    pub size: u64,
}

/// The repository. Keys are `/`-separated and relative to the store's root.
///
/// Files, not buffers, for the whole objects: a pack is gigabytes, and the
/// question of how much of it sits in memory at once belongs to the
/// implementation (a bounded window of parts), not to every caller.
#[async_trait]
pub trait RunStore: Send + Sync {
    /// Downloads `key` into `dest`, whole or not at all: the bytes land in a
    /// sibling file and are renamed into place once complete and of the
    /// announced size. Returns the size.
    async fn get(&self, key: &str, dest: &Path) -> Result<u64>;

    /// The bytes of `range` within `key`.
    async fn get_range(&self, key: &str, range: Range<u64>) -> Result<Bytes>;

    /// Uploads `src` to `key`, replacing whatever was there. Returns the size.
    async fn put(&self, src: &Path, key: &str) -> Result<u64>;

    /// Every object whose key starts with the directory `prefix`, sorted by
    /// key.
    async fn list(&self, prefix: &str) -> Result<Vec<Entry>>;

    /// Whether `key` exists. Any failure other than absence is an error, not
    /// a `false`: a store that cannot be reached must not read as "not baked
    /// yet" and send a bake off for nothing.
    async fn exists(&self, key: &str) -> Result<bool>;
}

/// How a transfer is cut up.
#[derive(Debug, Clone, Copy)]
pub struct Tuning {
    /// Size of one ranged read and of one uploaded part.
    ///
    /// S3 refuses parts under 5 MiB except the last, and a bucket that holds
    /// parts to an equal size wants them constant — which `WriteMultipart`
    /// guarantees.
    pub part_bytes: usize,
    /// Transfers in flight at once, in each direction. Memory held is about
    /// `part_bytes × concurrency`: 16 × 16 MiB = 256 MiB.
    pub concurrency: usize,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            part_bytes: 16 << 20,
            concurrency: 16,
        }
    }
}

impl Tuning {
    /// The defaults, overridden by `TUILE_STORE_PART_MB` and
    /// `TUILE_STORE_CONCURRENCY` — a knob for measuring, not for everyday use.
    pub fn from_env() -> Self {
        let mut t = Tuning::default();
        if let Some(mb) = env_number("TUILE_STORE_PART_MB") {
            t.part_bytes = mb.max(5) << 20;
        }
        if let Some(n) = env_number("TUILE_STORE_CONCURRENCY") {
            t.concurrency = n.max(1);
        }
        t
    }
}

fn env_number(name: &str) -> Option<usize> {
    std::env::var(name).ok()?.trim().parse().ok()
}

/// Segments fetched from the store at once to join a film, unless
/// `TUILE_ASSEMBLE_SEGMENTS` says. Each is itself fetched in
/// [`Tuning::concurrency`] parallel ranges.
pub const ASSEMBLE_SEGMENTS: usize = 4;

/// [`ASSEMBLE_SEGMENTS`], or what `TUILE_ASSEMBLE_SEGMENTS` says, read once.
pub(crate) fn assemble_segments() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        positive_count(
            std::env::var("TUILE_ASSEMBLE_SEGMENTS").ok().as_deref(),
            ASSEMBLE_SEGMENTS,
        )
    })
}

/// A positive count from `raw`, or `default` when it is absent, unparsable
/// or zero — nothing in flight would never finish.
fn positive_count(raw: Option<&str>, default: usize) -> usize {
    raw.and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(default)
}

/// [`RunStore`] on any [`ObjectStore`].
pub struct ObjectRunStore {
    store: Arc<dyn ObjectStore>,
    tuning: Tuning,
    /// Printed in progress lines, so a log says where the bytes went.
    label: String,
}

/// Where a bucket is and how to sign for it.
#[derive(Debug, Clone)]
pub struct BucketConfig {
    pub endpoint: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub region: String,
}

impl BucketConfig {
    /// From `TUILE_STORE_ENDPOINT`, `TUILE_STORE_BUCKET`,
    /// `TUILE_STORE_ACCESS_KEY_ID`, `TUILE_STORE_SECRET_ACCESS_KEY` and
    /// optionally `TUILE_STORE_REGION` (default `auto`).
    pub fn from_env() -> Result<Self> {
        let var = |name: &str| {
            std::env::var(name)
                .ok()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| StoreError::Config(format!("{name} is not set")))
        };
        Ok(BucketConfig {
            endpoint: var("TUILE_STORE_ENDPOINT")?,
            bucket: var("TUILE_STORE_BUCKET")?,
            access_key_id: var("TUILE_STORE_ACCESS_KEY_ID")?,
            secret_access_key: var("TUILE_STORE_SECRET_ACCESS_KEY")?,
            region: std::env::var("TUILE_STORE_REGION").unwrap_or_else(|_| "auto".into()),
        })
    }
}

impl ObjectRunStore {
    /// An S3-compatible bucket.
    pub fn bucket(config: &BucketConfig, tuning: Tuning) -> Result<Self> {
        let store = AmazonS3Builder::new()
            .with_endpoint(&config.endpoint)
            .with_region(&config.region)
            .with_bucket_name(&config.bucket)
            .with_access_key_id(&config.access_key_id)
            .with_secret_access_key(&config.secret_access_key)
            .build()
            .map_err(|e| StoreError::Config(e.to_string()))?;
        Ok(ObjectRunStore {
            store: Arc::new(store),
            tuning,
            label: format!("bucket {}", config.bucket),
        })
    }

    /// A directory, created if absent.
    pub fn local(root: &Path, tuning: Tuning) -> Result<Self> {
        std::fs::create_dir_all(root).map_err(|e| StoreError::io(root, e))?;
        let store = LocalFileSystem::new_with_prefix(root)
            .map_err(|e| StoreError::Config(e.to_string()))?;
        Ok(ObjectRunStore {
            store: Arc::new(store),
            tuning,
            label: format!("dir {}", root.display()),
        })
    }

    /// `TUILE_STORE_DIR` if set; otherwise `TUILE_STORE_BUCKET`, a Google
    /// Cloud Storage bucket when it is `gs://<bucket>` (signed for by the
    /// machine's own identity, [`Self::gcs`]: no endpoint, no key), an
    /// S3-compatible one at `TUILE_STORE_ENDPOINT` with its keys otherwise;
    /// under `TUILE_STORE_PREFIX` when it is set.
    pub fn from_env() -> Result<Self> {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    /// [`Self::from_env`], each variable read through `var`.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let tuning = Tuning::from_env();
        let set = |name: &str| {
            var(name)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let store = match (set("TUILE_STORE_DIR"), set("TUILE_STORE_BUCKET")) {
            (Some(dir), _) => Self::local(Path::new(&dir), tuning)?,
            (None, Some(bucket)) if bucket.starts_with("gs://") => {
                Self::gcs(bucket["gs://".len()..].trim_end_matches('/'), tuning)?
            }
            _ => {
                let need = |name: &str| {
                    set(name).ok_or_else(|| StoreError::Config(format!("{name} is not set")))
                };
                let config = BucketConfig {
                    endpoint: need("TUILE_STORE_ENDPOINT")?,
                    bucket: need("TUILE_STORE_BUCKET")?,
                    access_key_id: need("TUILE_STORE_ACCESS_KEY_ID")?,
                    secret_access_key: need("TUILE_STORE_SECRET_ACCESS_KEY")?,
                    region: set("TUILE_STORE_REGION").unwrap_or_else(|| "auto".into()),
                };
                Self::bucket(&config, tuning)?
            }
        };
        Ok(store.under(&set("TUILE_STORE_PREFIX").unwrap_or_default()))
    }

    /// A Google Cloud Storage bucket, signed for by the machine's own
    /// identity (on Cloud Run, its service account through the metadata
    /// server; elsewhere `GOOGLE_APPLICATION_CREDENTIALS`).
    pub fn gcs(bucket: &str, tuning: Tuning) -> Result<Self> {
        let store = object_store::gcp::GoogleCloudStorageBuilder::from_env()
            .with_bucket_name(bucket)
            .build()
            .map_err(|e| StoreError::Config(e.to_string()))?;
        Ok(ObjectRunStore {
            store: Arc::new(store),
            tuning,
            label: format!("gs://{bucket}"),
        })
    }

    /// The store that keeps a render's mezzanine — its segments, read only
    /// by the final stage — as `TUILE_MEZZANINE_STORE` names it: `gs://<bucket>`
    /// (kept in the region of the cards that write and read it, so that its
    /// bytes never cross a paid network), or a directory. `None` when it is
    /// not set: the mezzanine is then kept in the run store, as everything
    /// else.
    pub fn mezzanine_from_env() -> Result<Option<Self>> {
        Self::mezzanine_at(std::env::var("TUILE_MEZZANINE_STORE").ok().as_deref())
    }

    /// [`Self::mezzanine_from_env`] for the value given.
    pub fn mezzanine_at(at: Option<&str>) -> Result<Option<Self>> {
        Self::named_at("TUILE_MEZZANINE_STORE", at)
    }

    /// The store a variable names, `variable` being its name in what is
    /// said: `gs://<bucket>` or a directory; `None` when it is unset or
    /// blank.
    pub fn named_at(variable: &str, at: Option<&str>) -> Result<Option<Self>> {
        let Some(at) = at.map(str::trim).filter(|v| !v.is_empty()) else {
            return Ok(None);
        };
        let tuning = Tuning::from_env();
        let store = match at.strip_prefix("gs://") {
            Some(bucket) => Self::gcs(bucket.trim_end_matches('/'), tuning)?,
            None if at.contains("://") => {
                return Err(StoreError::Config(format!(
                    "{variable} is gs://<bucket> or a directory, not {at}"
                )))
            }
            None => Self::local(Path::new(at), tuning)?,
        };
        Ok(Some(store))
    }

    /// The same store, every key under `prefix`: a trial's objects kept
    /// apart from a production's in one bucket. An empty prefix changes
    /// nothing.
    pub fn under(self, prefix: &str) -> Self {
        let prefix = prefix.trim_matches('/');
        if prefix.is_empty() {
            return self;
        }
        ObjectRunStore {
            store: Arc::new(object_store::prefix::PrefixStore::new(self.store, prefix)),
            tuning: self.tuning,
            label: format!("{} under {prefix}", self.label),
        }
    }

    /// The same store, its objects read and written through what `wrap`
    /// puts in front of them: tiers of copies, a counter.
    pub fn wrapped(
        self,
        wrap: impl FnOnce(Arc<dyn ObjectStore>) -> Arc<dyn ObjectStore>,
        said: &str,
    ) -> Self {
        ObjectRunStore {
            store: wrap(self.store),
            tuning: self.tuning,
            label: format!("{} {said}", self.label),
        }
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    /// The client underneath, for a reader that speaks `object_store` itself
    /// (the tile store does).
    pub fn object_store(&self) -> Arc<dyn ObjectStore> {
        self.store.clone()
    }

    /// One level of the store: the "directories" directly under `prefix` and
    /// the objects in it. What a browser of the bucket shows — [`RunStore::list`]
    /// walks everything below a prefix, which on a large bucket is millions.
    pub async fn browse(&self, prefix: &str) -> Result<(Vec<String>, Vec<Entry>)> {
        let prefix = prefix.trim_matches('/');
        let path = if prefix.is_empty() {
            None
        } else {
            Some(key_path(prefix)?)
        };
        let listed = self
            .store
            .list_with_delimiter(path.as_ref())
            .await
            .map_err(|e| StoreError::store(prefix, e))?;
        let mut dirs: Vec<String> = listed
            .common_prefixes
            .iter()
            .map(|p| p.to_string())
            .collect();
        let mut files: Vec<Entry> = listed
            .objects
            .into_iter()
            .map(|meta| Entry {
                key: meta.location.to_string(),
                size: meta.size,
            })
            .collect();
        dirs.sort();
        files.sort_by(|a, b| a.key.cmp(&b.key));
        Ok((dirs, files))
    }

    /// A whole object and the store's validator for it — or `None` if it is
    /// still the one `known` names, in which case nothing was transferred.
    pub async fn get_if_changed(
        &self,
        key: &str,
        known: Option<&str>,
    ) -> Result<Option<(Bytes, Option<String>)>> {
        let options = GetOptions {
            if_none_match: known.map(str::to_string),
            ..GetOptions::default()
        };
        match self.store.get_opts(&key_path(key)?, options).await {
            Ok(found) => {
                let etag = found.meta.e_tag.clone();
                let bytes = found.bytes().await.map_err(|e| StoreError::store(key, e))?;
                Ok(Some((bytes, etag)))
            }
            Err(object_store::Error::NotModified { .. }) => Ok(None),
            Err(e) => Err(StoreError::store(key, e)),
        }
    }

    /// An object's size, or `NotFound`.
    pub async fn size(&self, key: &str) -> Result<u64> {
        self.store
            .head(&key_path(key)?)
            .await
            .map(|meta| meta.size)
            .map_err(|e| StoreError::store(key, e))
    }

    /// An object's size and the bucket's validator for it, or `NotFound`.
    pub async fn stat(&self, key: &str) -> Result<(u64, Option<String>)> {
        self.store
            .head(&key_path(key)?)
            .await
            .map(|meta| (meta.size, meta.e_tag))
            .map_err(|e| StoreError::store(key, e))
    }

    /// The body of [`RunStore::get`], into `tmp`.
    async fn download(
        &self,
        key: &str,
        path: &ObjectPath,
        meta: &object_store::ObjectMeta,
        tmp: &Path,
    ) -> Result<()> {
        let size = meta.size;
        let part = self.tuning.part_bytes as u64;
        let mut file = tokio::fs::File::create(tmp)
            .await
            .map_err(|e| StoreError::io(tmp, e))?;

        // Every range is read against the ETag the HEAD returned. An object
        // replaced halfway through a download would otherwise stitch the first
        // half of one pack onto the second half of another, both the right
        // size — a corruption nothing downstream could see.
        let ranges: Vec<Range<u64>> = (0..size)
            .step_by(part.max(1) as usize)
            .map(|s| s..(s + part).min(size))
            .collect();
        let e_tag = meta.e_tag.clone();
        // `buffered`, not `buffer_unordered`: parts arrive in order, so the
        // file is written front to back with at most `concurrency` parts in
        // memory, and never needs preallocating or seeking.
        let mut parts = stream::iter(ranges)
            .map(|range| {
                let store = Arc::clone(&self.store);
                let path = path.clone();
                let e_tag = e_tag.clone();
                async move {
                    let expected = range.end - range.start;
                    let options = GetOptions {
                        range: Some(GetRange::Bounded(range)),
                        if_match: e_tag,
                        ..Default::default()
                    };
                    let bytes = store.get_opts(&path, options).await?.bytes().await?;
                    Ok::<_, object_store::Error>((expected, bytes))
                }
            })
            .buffered(self.tuning.concurrency);

        let mut written = 0u64;
        while let Some(next) = parts.next().await {
            let (expected, bytes) = next.map_err(|e| StoreError::store(key, e))?;
            if bytes.len() as u64 != expected {
                return Err(StoreError::Truncated {
                    key: key.to_string(),
                    expected: written + expected,
                    got: written + bytes.len() as u64,
                });
            }
            file.write_all(&bytes)
                .await
                .map_err(|e| StoreError::io(tmp, e))?;
            written += bytes.len() as u64;
        }
        file.flush().await.map_err(|e| StoreError::io(tmp, e))?;
        file.sync_all().await.map_err(|e| StoreError::io(tmp, e))?;
        if written != size {
            return Err(StoreError::Truncated {
                key: key.to_string(),
                expected: size,
                got: written,
            });
        }
        Ok(())
    }
}

fn key_path(key: &str) -> Result<ObjectPath> {
    ObjectPath::parse(key).map_err(|e| StoreError::Config(format!("key {key:?}: {e}")))
}

/// `dest` with `.part` appended, in the same directory so the rename is
/// atomic.
fn partial_path(dest: &Path) -> PathBuf {
    let mut name = dest
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".part");
    dest.with_file_name(name)
}

fn rate(bytes: u64, started: Instant) -> String {
    let secs = started.elapsed().as_secs_f64().max(1e-3);
    format!(
        "{:.1} MB in {secs:.1} s ({:.0} MB/s)",
        bytes as f64 / 1e6,
        bytes as f64 / 1e6 / secs
    )
}

#[async_trait]
impl RunStore for ObjectRunStore {
    async fn get(&self, key: &str, dest: &Path) -> Result<u64> {
        let started = Instant::now();
        let path = key_path(key)?;
        let meta = self
            .store
            .head(&path)
            .await
            .map_err(|e| StoreError::store(key, e))?;
        let tmp = partial_path(dest);
        if let Some(dir) = dest.parent().filter(|d| !d.as_os_str().is_empty()) {
            tokio::fs::create_dir_all(dir)
                .await
                .map_err(|e| StoreError::io(dir, e))?;
        }
        let result = self.download(key, &path, &meta, &tmp).await;
        if result.is_err() {
            // Half a pack must never sit where a retry could mistake it for one.
            let _ = tokio::fs::remove_file(&tmp).await;
        }
        result?;
        tokio::fs::rename(&tmp, dest)
            .await
            .map_err(|e| StoreError::io(dest, e))?;
        tracing::info!(
            key,
            bytes = meta.size,
            "GET {key} ← {}: {}",
            self.label,
            rate(meta.size, started)
        );
        Ok(meta.size)
    }

    async fn get_range(&self, key: &str, range: Range<u64>) -> Result<Bytes> {
        self.store
            .get_range(&key_path(key)?, range)
            .await
            .map_err(|e| StoreError::store(key, e))
    }

    async fn put(&self, src: &Path, key: &str) -> Result<u64> {
        let started = Instant::now();
        let path = key_path(key)?;
        let size = tokio::fs::metadata(src)
            .await
            .map_err(|e| StoreError::io(src, e))?
            .len();
        let part = self.tuning.part_bytes;
        let mut file = tokio::fs::File::open(src)
            .await
            .map_err(|e| StoreError::io(src, e))?;

        if size <= part as u64 {
            // One request is one request: multipart for a log tarball would
            // be three round trips to say the same thing.
            let mut data = Vec::with_capacity(size as usize);
            file.read_to_end(&mut data)
                .await
                .map_err(|e| StoreError::io(src, e))?;
            self.store
                .put(&path, PutPayload::from(data))
                .await
                .map_err(|e| StoreError::store(key, e))?;
        } else {
            let upload = self
                .store
                .put_multipart(&path)
                .await
                .map_err(|e| StoreError::store(key, e))?;
            let mut writer = WriteMultipart::new_with_chunk_size(upload, part);
            let mut buf = vec![0u8; part];
            loop {
                let n = read_full(&mut file, &mut buf)
                    .await
                    .map_err(|e| StoreError::io(src, e))?;
                if n == 0 {
                    break;
                }
                // Back-pressure: never more than `concurrency` parts on the
                // wire, whatever the file's size.
                if let Err(e) = writer.wait_for_capacity(self.tuning.concurrency).await {
                    let _ = writer.abort().await;
                    return Err(StoreError::store(key, e));
                }
                writer.write(&buf[..n]);
            }
            writer
                .finish()
                .await
                .map_err(|e| StoreError::store(key, e))?;
        }
        tracing::info!(
            key,
            bytes = size,
            "PUT {key} → {}: {}",
            self.label,
            rate(size, started)
        );
        Ok(size)
    }

    async fn list(&self, prefix: &str) -> Result<Vec<Entry>> {
        let path = key_path(prefix)?;
        let mut entries: Vec<Entry> = self
            .store
            .list(Some(&path))
            .map_ok(|meta| Entry {
                key: meta.location.to_string(),
                size: meta.size,
            })
            .try_collect()
            .await
            .map_err(|e| StoreError::store(prefix, e))?;
        entries.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(entries)
    }

    async fn exists(&self, key: &str) -> Result<bool> {
        match self.store.head(&key_path(key)?).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(StoreError::store(key, e)),
        }
    }
}

/// Fills `buf` unless the file ends first. `read` alone may return less than
/// asked in the middle of a file, and a short part in the middle of a
/// multipart upload is refused by the bucket.
async fn read_full(file: &mut tokio::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = file.read(&mut buf[filled..]).await?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

/// The behaviour every [`RunStore`] owes its callers, as one function any
/// implementation can be run through — the directory in unit tests, the real
/// bucket in `tests/bucket.rs`.
///
/// `prefix` must be a key directory nothing else writes to; `part_bytes` is
/// the store's part size, so the sizes below straddle it.
#[doc(hidden)]
pub async fn assert_run_store_contract(store: &dyn RunStore, prefix: &str, part_bytes: usize) {
    let work = tempfile::tempdir().expect("tempdir");
    let make = |name: &str, len: usize| {
        // Not a repeating pattern: a part written at the wrong offset must
        // change the bytes, not just move identical ones around.
        let data: Vec<u8> = (0..len)
            .map(|i| ((i * 2_654_435_761) >> 13) as u8)
            .collect();
        let path = work.path().join(name);
        std::fs::write(&path, &data).expect("write fixture");
        (path, data)
    };

    // Sizes around the part boundary, including the empty file and a last
    // part shorter than the others.
    let sizes = [
        0,
        1,
        part_bytes - 1,
        part_bytes,
        part_bytes + 1,
        3 * part_bytes + 7,
    ];
    for (i, len) in sizes.iter().enumerate() {
        let (src, data) = make(&format!("in{i}"), *len);
        let key = format!("{prefix}/obj{i}.bin");
        assert_eq!(
            store.put(&src, &key).await.expect("put"),
            *len as u64,
            "put size of {len}"
        );
        let dest = work.path().join(format!("out{i}"));
        assert_eq!(
            store.get(&key, &dest).await.expect("get"),
            *len as u64,
            "get size of {len}"
        );
        let back = std::fs::read(&dest).expect("read back");
        assert!(
            back == data,
            "round trip of {len} bytes changed the content"
        );
        assert!(
            !partial_path(&dest).exists(),
            "a completed get left its .part behind"
        );
    }

    // A range inside, and a range across a part boundary.
    let big = format!("{prefix}/obj5.bin");
    let (_, data) = make("again", 3 * part_bytes + 7);
    let across = (part_bytes as u64 - 3)..(part_bytes as u64 + 5);
    let got = store
        .get_range(&big, across.clone())
        .await
        .expect("get_range");
    assert_eq!(
        &got[..],
        &data[across.start as usize..across.end as usize],
        "get_range bytes"
    );

    // Replacing an object replaces it — a shorter one included.
    let (short, short_data) = make("short", 3);
    store.put(&short, &big).await.expect("overwrite");
    let dest = work.path().join("short-back");
    store.get(&big, &dest).await.expect("get overwritten");
    assert_eq!(
        std::fs::read(&dest).expect("read"),
        short_data,
        "overwrite kept old bytes"
    );

    // Listing: everything under the prefix, sorted, with sizes; nothing from a
    // sibling that merely shares the prefix's first characters.
    let (_, _) = make("sibling", 1);
    store
        .put(
            &work.path().join("sibling"),
            &format!("{prefix}x/stray.bin"),
        )
        .await
        .expect("put");
    let listed = store.list(prefix).await.expect("list");
    let keys: Vec<&str> = listed.iter().map(|e| e.key.as_str()).collect();
    let expected: Vec<String> = (0..sizes.len())
        .map(|i| format!("{prefix}/obj{i}.bin"))
        .collect();
    assert_eq!(
        keys,
        expected.iter().map(String::as_str).collect::<Vec<_>>(),
        "list keys"
    );
    assert_eq!(listed[1].size, 1, "list size");
    assert_eq!(listed[5].size, 3, "list size after overwrite");

    assert!(
        store.exists(&big).await.expect("exists"),
        "exists on a present key"
    );
    assert!(
        !store
            .exists(&format!("{prefix}/absent"))
            .await
            .expect("exists"),
        "exists on absent"
    );
    let missing = store
        .get(&format!("{prefix}/absent"), &work.path().join("never"))
        .await;
    assert!(
        matches!(missing, Err(StoreError::NotFound(_))),
        "get of absent key: {missing:?}"
    );
    assert!(
        !work.path().join("never").exists(),
        "a failed get left a file at dest"
    );
}

/// Prints the process's `tracing` events on stderr, for a command line run
/// by hand: `RUST_LOG` filters them, `info` and above when it is unset. A
/// process that exports its events elsewhere installs its own subscriber and
/// never calls this.
pub fn log_to_stderr() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    // Already installed (a test, an embedding process): its own wins.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

#[cfg(test)]
mod tests {
    /// The mezzanine is kept where the variable says — a GCS bucket or a
    /// directory — or in the run store when it says nothing.
    #[test]
    fn the_mezzanine_store_is_a_bucket_a_directory_or_the_run_store() {
        let dir = tempfile::tempdir().expect("dir");
        assert!(ObjectRunStore::mezzanine_at(None).expect("none").is_none());
        assert!(ObjectRunStore::mezzanine_at(Some("  "))
            .expect("blank")
            .is_none());
        let local = ObjectRunStore::mezzanine_at(Some(dir.path().to_str().unwrap()))
            .expect("dir")
            .expect("a store");
        assert!(local.label.starts_with("dir "), "{}", local.label);
        let gcs = ObjectRunStore::mezzanine_at(Some("gs://stl-mezzanine/"))
            .expect("bucket")
            .expect("a store");
        assert_eq!(gcs.label, "gs://stl-mezzanine");
        assert!(ObjectRunStore::mezzanine_at(Some("s3://elsewhere")).is_err());
    }

    use super::*;

    /// The run store is a GCS bucket when `TUILE_STORE_BUCKET` says
    /// `gs://`: no endpoint and no key asked for, the machine's identity
    /// signs. An S3 bucket still wants its endpoint and keys; a directory
    /// wins over both.
    #[test]
    fn the_run_store_is_a_gcs_bucket_when_its_name_says_gs() {
        let vars = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.to_string())
            }
        };
        let gcs = ObjectRunStore::from_vars(vars(&[("TUILE_STORE_BUCKET", "gs://stl-film-work/")]))
            .expect("a GCS run store, with no endpoint nor key");
        assert_eq!(gcs.label(), "gs://stl-film-work");
        let under = ObjectRunStore::from_vars(vars(&[
            ("TUILE_STORE_BUCKET", "gs://stl-film-work"),
            ("TUILE_STORE_PREFIX", "trial"),
        ]))
        .expect("under a prefix");
        assert_eq!(under.label(), "gs://stl-film-work under trial");
        let s3 = ObjectRunStore::from_vars(vars(&[("TUILE_STORE_BUCKET", "stl-renders")]));
        assert!(
            matches!(&s3, Err(StoreError::Config(said)) if said.contains("TUILE_STORE_ENDPOINT")),
            "an S3 bucket without its endpoint"
        );
        let dir = tempfile::tempdir().expect("dir");
        let path: &'static str = Box::leak(dir.path().display().to_string().into_boxed_str());
        let pairs: &'static [(&'static str, &'static str)] = Box::leak(
            vec![("TUILE_STORE_DIR", path), ("TUILE_STORE_BUCKET", "gs://x")].into_boxed_slice(),
        );
        let local = ObjectRunStore::from_vars(vars(pairs)).expect("a directory");
        assert!(local.label().starts_with("dir "), "{}", local.label());
    }

    #[test]
    fn a_count_falls_back_to_its_default_unless_set_to_a_positive_number() {
        assert_eq!(positive_count(None, 4), 4);
        assert_eq!(positive_count(Some("four"), 4), 4);
        assert_eq!(positive_count(Some("0"), 4), 4);
        assert_eq!(positive_count(Some("-4"), 4), 4);
        assert_eq!(positive_count(Some("12"), 4), 12);
    }

    #[tokio::test]
    async fn a_store_under_a_prefix_keeps_everything_under_it_and_reads_its_own() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = ObjectRunStore::local(root.path(), Tuning::default())
            .expect("local store")
            .under("_tests/trial/");
        let src = root.path().join("src.bin");
        std::fs::write(&src, b"a pack").expect("write");
        store.put(&src, "packs/a/1-9.tuilepack").await.expect("put");
        // On disk: under the prefix, and nowhere else.
        assert!(root
            .path()
            .join("_tests/trial/packs/a/1-9.tuilepack")
            .is_file());
        assert!(!root.path().join("packs").exists());
        // Through the store: by its own key, the prefix unseen.
        assert!(store.exists("packs/a/1-9.tuilepack").await.expect("exists"));
        let listed: Vec<String> = store
            .list("packs")
            .await
            .expect("list")
            .into_iter()
            .map(|e| e.key)
            .collect();
        assert_eq!(listed, ["packs/a/1-9.tuilepack"]);
        assert!(
            store.label().ends_with("under _tests/trial"),
            "{}",
            store.label()
        );
        // No prefix, no change.
        let same = ObjectRunStore::local(root.path(), Tuning::default())
            .expect("local")
            .under("");
        assert!(same
            .exists("_tests/trial/packs/a/1-9.tuilepack")
            .await
            .expect("exists"));
    }

    #[tokio::test]
    async fn a_directory_keeps_the_contract() {
        let root = tempfile::tempdir().expect("tempdir");
        // Tiny parts, so the multipart and ranged paths run on small files.
        let tuning = Tuning {
            part_bytes: 4096,
            concurrency: 3,
        };
        let store = ObjectRunStore::local(root.path(), tuning).expect("local store");
        assert_run_store_contract(&store, "runs/r1", tuning.part_bytes).await;
    }
}
