// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The bench's store, read and never written.
//!
//! Three requests are made on it and no others: a listing with a prefix and a
//! delimiter (to walk the key's levels, there being no index file, §3.2), an
//! object's size, and a byte range of an object. They are signed here
//! ([`crate::sign`]) over the HTTP client the workspace already carries, which
//! is why there is no cloud SDK among this crate's dependencies: three requests
//! do not pay for a dependency tree in a workspace this size, and read calls
//! this plain are better read than wrapped.
//!
//! Path style (`<endpoint>/<bucket>/<key>`), which every S3-compatible store
//! answers. The endpoint, the bucket and the credential all come from the
//! environment at deploy time: no name of a store, a bucket or a host is in
//! this repository.

use std::fmt;
use std::ops::Range;

use crate::summary::{self, Footer, TAIL};

/// Reading the store went wrong.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("reaching the store: {0}")]
    Http(#[from] reqwest::Error),
    #[error("the store answered {status} to {what}")]
    Answered { status: u16, what: String },
    #[error("the store's listing of {prefix} does not parse: {source}")]
    Listing {
        prefix: String,
        #[source]
        source: roxmltree::Error,
    },
    #[error("{key}: {source}")]
    Malformed {
        key: String,
        #[source]
        source: summary::Malformed,
    },
    #[error("{0}")]
    Refused(String),
}

/// What the server was told about the store.
///
/// It carries the credential, so it has no derived `Debug`: a struct printed
/// into a log or a panic is how a secret leaves a process.
#[derive(Clone)]
pub struct Config {
    /// The S3-compatible endpoint, e.g. `https://…`.
    pub endpoint: String,
    /// The bucket holding `runs/`, `scenes/` and `corridors/`.
    pub bucket: String,
    pub region: String,
    access_key_id: String,
    secret_access_key: String,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("credential", &"<not shown>")
            .finish()
    }
}

impl Config {
    /// The configuration, all of it from the environment, saying exactly what
    /// is missing rather than starting without it.
    ///
    /// # Errors
    /// The names that are not set.
    pub fn from_env() -> Result<Self, String> {
        let get = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let names = [
            "BENCH_STORE_ENDPOINT",
            "BENCH_STORE_BUCKET",
            "BENCH_STORE_ACCESS_KEY_ID",
            "BENCH_STORE_SECRET_ACCESS_KEY",
        ];
        let values: Vec<Option<String>> = names.iter().map(|n| get(n)).collect();
        let missing: Vec<&str> = names
            .iter()
            .zip(&values)
            .filter(|(_, v)| v.is_none())
            .map(|(n, _)| *n)
            .collect();
        if !missing.is_empty() {
            return Err(format!("not set: {}", missing.join(", ")));
        }
        let mut values = values.into_iter().flatten();
        let endpoint = values.next().unwrap_or_default();
        let bucket = values.next().unwrap_or_default();
        let access_key_id = values.next().unwrap_or_default();
        let secret_access_key = values.next().unwrap_or_default();
        Ok(Self {
            endpoint,
            bucket,
            region: get("BENCH_STORE_REGION").unwrap_or_else(|| "auto".to_owned()),
            access_key_id,
            secret_access_key,
        })
    }

    /// A configuration made by hand, for a test against a local store.
    #[must_use]
    pub fn new(
        endpoint: &str,
        bucket: &str,
        region: &str,
        access_key_id: &str,
        secret_access_key: &str,
    ) -> Self {
        Self {
            endpoint: endpoint.to_owned(),
            bucket: bucket.to_owned(),
            region: region.to_owned(),
            access_key_id: access_key_id.to_owned(),
            secret_access_key: secret_access_key.to_owned(),
        }
    }

    /// The endpoint's scheme, `https` unless it says otherwise.
    #[must_use]
    pub fn scheme(&self) -> &str {
        self.endpoint
            .split_once("://")
            .map_or("https", |(scheme, _)| scheme)
    }

    /// The endpoint's host, as the signature signs it.
    ///
    /// # Errors
    /// An endpoint that names no host.
    pub fn host(&self) -> Result<String, String> {
        let rest = self
            .endpoint
            .split_once("://")
            .map_or(self.endpoint.as_str(), |(_, rest)| rest);
        let host = rest.split('/').next().unwrap_or_default();
        if host.is_empty() {
            return Err(format!("{} names no host", self.endpoint));
        }
        Ok(host.to_owned())
    }
}

/// What one listing answered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    /// Keys one level under the prefix, each ending in the delimiter.
    pub prefixes: Vec<String>,
    /// Objects directly under the prefix, with their sizes.
    pub objects: Vec<(String, u64)>,
    /// Where the next page starts, when the store truncated this one.
    pub cursor: Option<String>,
}

/// Read a `ListObjectsV2` answer.
///
/// # Errors
/// XML that does not parse. A listing that cannot be read is refused rather
/// than taken for an empty one, which would read as "no runs".
pub fn parse_listing(body: &str) -> Result<Listing, roxmltree::Error> {
    let doc = roxmltree::Document::parse(body)?;
    fn text(node: roxmltree::Node<'_, '_>, tag: &str) -> Option<String> {
        node.children()
            .find(|c| c.has_tag_name(tag))
            .and_then(|c| c.text())
            .map(str::to_owned)
    }
    let mut listing = Listing::default();
    for node in doc.descendants() {
        if node.has_tag_name("CommonPrefixes") {
            if let Some(prefix) = text(node, "Prefix") {
                listing.prefixes.push(prefix);
            }
        } else if node.has_tag_name("Contents") {
            if let Some(key) = text(node, "Key") {
                let size = text(node, "Size")
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                listing.objects.push((key, size));
            }
        }
    }
    let root = doc.root_element();
    if text(root, "IsTruncated").as_deref() == Some("true") {
        listing.cursor = text(root, "NextContinuationToken");
    }
    Ok(listing)
}

/// The store, read-only.
#[derive(Debug, Clone)]
pub struct Store {
    config: Config,
    client: reqwest::Client,
}

impl Store {
    /// The store the configuration names.
    #[must_use]
    pub fn new(config: Config) -> Self {
        Self {
            config,
            client: reqwest::Client::new(),
        }
    }

    /// One signed read. `path` is already canonical.
    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(String, String)],
        extra: &[(String, String)],
    ) -> Result<reqwest::Response, Error> {
        let host = self.config.host().map_err(Error::Refused)?;
        let amz_date = crate::sign::stamp(chrono::Utc::now());
        let call = crate::sign::Call {
            method: method.as_str(),
            host: &host,
            path,
            query,
            extra,
            region: &self.config.region,
            amz_date: &amz_date,
        };
        let signed = crate::sign::headers(
            &call,
            &self.config.access_key_id,
            &self.config.secret_access_key,
        );
        let mut url = format!("{}://{host}{path}", self.config.scheme());
        if !query.is_empty() {
            let pairs: Vec<String> = query
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{}={}",
                        crate::sign::encode_segment(k),
                        crate::sign::encode_segment(v)
                    )
                })
                .collect();
            url.push('?');
            url.push_str(&pairs.join("&"));
        }
        let mut request = self.client.request(method, &url);
        for (name, value) in &signed {
            request = request.header(name.as_str(), value.as_str());
        }
        Ok(request.send().await?)
    }

    /// The canonical path of a key in this bucket.
    fn object_path(&self, key: &str) -> String {
        crate::sign::canonical_path(&format!("{}/{key}", self.config.bucket))
    }

    /// The names one level under `prefix`, without their trailing separator.
    ///
    /// This is how every level of a key is walked: there is no index file, so
    /// a reader lists by prefix with `/` as the delimiter and two runs written
    /// at once never race over an index.
    ///
    /// # Errors
    /// Whatever the store answers, and a listing that does not parse.
    pub async fn children(&self, prefix: &str) -> Result<Vec<String>, Error> {
        let prefix = if prefix.ends_with('/') {
            prefix.to_owned()
        } else {
            format!("{prefix}/")
        };
        let bucket = crate::sign::canonical_path(&self.config.bucket);
        let path = format!("{bucket}/");
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut query = vec![
                ("list-type".to_owned(), "2".to_owned()),
                ("prefix".to_owned(), prefix.clone()),
                ("delimiter".to_owned(), "/".to_owned()),
            ];
            if let Some(token) = &cursor {
                query.push(("continuation-token".to_owned(), token.clone()));
            }
            let response = self.send(reqwest::Method::GET, &path, &query, &[]).await?;
            let status = response.status();
            if !status.is_success() {
                return Err(Error::Answered {
                    status: status.as_u16(),
                    what: format!("a listing of {prefix}"),
                });
            }
            let body = response.text().await?;
            let listing = parse_listing(&body).map_err(|source| Error::Listing {
                prefix: prefix.clone(),
                source,
            })?;
            for p in listing.prefixes {
                let name = p
                    .strip_prefix(prefix.as_str())
                    .unwrap_or(&p)
                    .trim_end_matches('/')
                    .to_owned();
                if !name.is_empty() {
                    out.push(name);
                }
            }
            match listing.cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        out.sort();
        Ok(out)
    }

    /// An object's size, or `None` when there is no such object.
    ///
    /// # Errors
    /// Whatever the store answers, other than "no such object".
    pub async fn size(&self, key: &str) -> Result<Option<u64>, Error> {
        let response = self
            .send(reqwest::Method::HEAD, &self.object_path(key), &[], &[])
            .await?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(Error::Answered {
                status: status.as_u16(),
                what: format!("the size of {key}"),
            });
        }
        Ok(response
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok()))
    }

    /// Bytes `range` of an object, or `None` when there is no such object.
    ///
    /// # Errors
    /// Whatever the store answers.
    pub async fn range(&self, key: &str, range: Range<u64>) -> Result<Option<Vec<u8>>, Error> {
        if range.end <= range.start {
            return Ok(Some(Vec::new()));
        }
        // `bytes=a-b` is inclusive at both ends.
        let extra = [(
            "range".to_owned(),
            format!("bytes={}-{}", range.start, range.end - 1),
        )];
        let response = self
            .send(reqwest::Method::GET, &self.object_path(key), &[], &extra)
            .await?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(Error::Answered {
                status: status.as_u16(),
                what: format!("bytes {}-{} of {key}", range.start, range.end - 1),
            });
        }
        Ok(Some(response.bytes().await?.to_vec()))
    }

    /// Whether a run's session is finished, and what its own records say if it
    /// is: the ranged reads of §3.2, never the file.
    ///
    /// `None` means the run is still being written, or is not there at all —
    /// either way every reader ignores it (§3.2).
    ///
    /// # Errors
    /// Whatever the store answers, and a session that does not read as the
    /// contract says.
    pub async fn records(&self, session_key: &str) -> Result<Option<Records>, Error> {
        let malformed = |source| Error::Malformed {
            key: session_key.to_owned(),
            source,
        };
        let Some(total) = self.size(session_key).await? else {
            return Ok(None);
        };
        if total < TAIL {
            return Ok(None);
        }
        let Some(tail) = self.range(session_key, total - TAIL..total).await? else {
            return Ok(None);
        };
        let footer: Footer = match summary::footer(&tail) {
            Ok(f) => f,
            // A file still being written is not an error to report: it is a
            // run that has not finished, and it is passed over in silence.
            Err(summary::Malformed::NoMagic) => return Ok(None),
            Err(source) => return Err(malformed(source)),
        };
        if !footer.has_summary() {
            return Ok(None);
        }
        let Some(section) = self
            .range(session_key, footer.summary_start..total - TAIL)
            .await?
        else {
            return Ok(None);
        };
        let indexes = summary::metadata_indexes(&section).map_err(malformed)?;
        // No manifest record: the run has not finished, whatever else is there.
        let Some(index) = indexes.iter().find(|i| i.name == summary::MANIFEST) else {
            return Ok(None);
        };
        let Some(record) = self
            .range(session_key, index.offset..index.offset + index.length)
            .await?
        else {
            return Ok(None);
        };
        let (_, map) = summary::metadata(&record).map_err(malformed)?;
        let manifest = summary::manifest_json(&map).map_err(Error::Refused)?;

        // The figures, when the checker wrote them. A run whose checker left a
        // figure out has no summary record for it, and that is not a refusal:
        // the run is shown with the figures it has.
        let mut figures = None;
        if let Some(index) = indexes.iter().find(|i| i.name == summary::SUMMARY) {
            if let Some(record) = self
                .range(session_key, index.offset..index.offset + index.length)
                .await?
            {
                let (_, map) = summary::metadata(&record).map_err(malformed)?;
                match summary::record_json(summary::SUMMARY, &map) {
                    Ok(json) => figures = Some(json),
                    Err(why) => {
                        tracing::warn!(key = %session_key, why, "a run's summary record is left out")
                    }
                }
            }
        }
        Ok(Some(Records {
            bytes: total,
            manifest,
            summary: figures,
        }))
    }

    /// A run's manifest alone, for a reader that wants only to know it
    /// finished. See [`Store::records`].
    ///
    /// # Errors
    /// As [`Store::records`].
    pub async fn manifest(&self, session_key: &str) -> Result<Option<serde_json::Value>, Error> {
        Ok(self.records(session_key).await?.map(|r| r.manifest))
    }
}

/// What a finished run says about itself, read from its own metadata records.
#[derive(Debug, Clone)]
pub struct Records {
    /// The session's size, which the topic reads need to seek from its end.
    pub bytes: u64,
    /// `tuile.bench.manifest` (§3.3).
    pub manifest: serde_json::Value,
    /// `tuile.bench.summary` (§3.7), when the checker wrote one.
    pub summary: Option<serde_json::Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listing_gives_the_names_one_level_down_and_the_objects() {
        let body = r#"<?xml version="1.0"?><ListBucketResult>
            <IsTruncated>false</IsTruncated>
            <Contents><Key>runs/a/b/session.mcap</Key><Size>120</Size></Contents>
            <CommonPrefixes><Prefix>runs/a/b/viewer/</Prefix></CommonPrefixes>
            <CommonPrefixes><Prefix>runs/a/b/film/</Prefix></CommonPrefixes>
        </ListBucketResult>"#;
        let listing = parse_listing(body).expect("it parses");
        assert_eq!(listing.prefixes, ["runs/a/b/viewer/", "runs/a/b/film/"]);
        assert_eq!(listing.objects, [("runs/a/b/session.mcap".to_owned(), 120)]);
        assert_eq!(listing.cursor, None);
    }

    #[test]
    fn a_truncated_listing_says_where_the_next_page_starts() {
        let body = "<ListBucketResult><IsTruncated>true</IsTruncated>\
            <NextContinuationToken>next-page</NextContinuationToken></ListBucketResult>";
        assert_eq!(
            parse_listing(body).expect("it parses").cursor,
            Some("next-page".to_owned())
        );
    }

    /// A listing that cannot be read is refused, not taken for an empty one:
    /// "no runs" is a thing a reader would believe.
    #[test]
    fn a_listing_that_is_not_xml_is_refused() {
        assert!(parse_listing("not xml at all").is_err());
    }

    #[test]
    fn the_endpoints_host_is_read_without_its_scheme_or_path() {
        let config = Config::new("https://store.example/base", "bench", "auto", "id", "s");
        assert_eq!(config.host().expect("a host"), "store.example");
        assert_eq!(config.scheme(), "https");
        assert!(Config::new("://", "b", "auto", "i", "s").host().is_err());
    }

    /// The credential is not in what a log or a panic would print.
    #[test]
    fn the_configurations_debug_does_not_carry_the_credential() {
        let config = Config::new(
            "https://store.example",
            "bench",
            "auto",
            "AKIA",
            "the-secret",
        );
        let shown = format!("{config:?}");
        assert!(!shown.contains("the-secret"), "{shown}");
        assert!(shown.contains("bench"));
    }
}
