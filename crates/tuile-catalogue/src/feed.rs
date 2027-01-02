// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A catalogue served at a URL, asked again while the host runs.
//!
//! A dataset server renders its catalogue from a database and changes it
//! while clients run. A [`Feed`] holds the catalogue it last read and the
//! validator the server gave with it (`ETag` or `Last-Modified`), and
//! [`Feed::refresh`] asks again with that validator: the server answers
//! that nothing changed, or with a new document, and the feed says which
//! entries were added, changed and removed.
//!
//! **Nothing is ever lost on the way.** A fetch that fails, or a document
//! refused whole, leaves the catalogue held as it was, and the error is
//! returned for the host to report. Entries refused in a new document are
//! refused by name and the rest of it is taken.
//!
//! How often to ask is the server's to say, not this crate's: the lifetime
//! the answer carried (`Cache-Control: max-age`) is
//! [`Feed::fresh_for`]; a host whose server gives none states its own.
//!
//! The fetch is the host's: [`DocumentFetcher`] over its transport. A
//! transport that sends no validators is still a feed —
//! [`Unconditional`] — whose unchanged documents are told by their digest.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use tuile_contracts::fetch::{FetchError, TileFetcher};
use url::Url;

use crate::document::{Catalogue, Changes, DocumentError, Refusal};

/// What a server said to identify a document, to be sent back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Validator {
    /// `ETag`, sent back as `If-None-Match`.
    ETag(String),
    /// `Last-Modified`, sent back as `If-Modified-Since`.
    LastModified(String),
}

/// A server's answer to a conditional request.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    /// `304 Not Modified`.
    Unchanged { fresh_for: Option<Duration> },
    /// A document, its validator and how long it is fresh.
    Document {
        bytes: Bytes,
        validator: Option<Validator>,
        fresh_for: Option<Duration>,
    },
}

/// Fetches a document, conditionally when given a validator. The host's,
/// over its transport.
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
pub trait DocumentFetcher: Send + Sync {
    async fn fetch_document(
        &self,
        url: &Url,
        validator: Option<&Validator>,
    ) -> Result<Answer, FetchError>;
}

/// Any [`TileFetcher`] as a [`DocumentFetcher`] that sends no validator: a
/// file, a test double, a transport whose own cache revalidates. Every
/// answer is a document; the feed tells an unchanged one by its digest.
pub struct Unconditional<F>(pub Arc<F>);

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<F: TileFetcher> DocumentFetcher for Unconditional<F> {
    async fn fetch_document(&self, url: &Url, _: Option<&Validator>) -> Result<Answer, FetchError> {
        let fetched = self.0.fetch_cacheable(url).await?;
        Ok(Answer::Document {
            bytes: fetched.value,
            validator: None,
            fresh_for: fetched.ttl,
        })
    }
}

/// Why a refresh changed nothing.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum FeedError {
    #[error("the catalogue at {url} could not be fetched: {message}")]
    Fetch { url: Url, message: String },
    #[error("the catalogue at {url} was refused: {error}")]
    Document { url: Url, error: DocumentError },
}

/// What a refresh found.
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    /// The same catalogue: the server said so, or sent the same bytes.
    Unchanged,
    /// A new catalogue, and how it differs from the one before (all added,
    /// the first time).
    Changed {
        changes: Changes,
        refusals: Vec<Refusal>,
    },
}

/// A catalogue at a URL: see the module.
pub struct Feed {
    url: Url,
    catalogue: Option<Catalogue>,
    refusals: Vec<Refusal>,
    validator: Option<Validator>,
    fresh_for: Option<Duration>,
}

impl Feed {
    /// A feed of the catalogue at `url`, not yet read.
    pub fn new(url: Url) -> Self {
        Self {
            url,
            catalogue: None,
            refusals: Vec::new(),
            validator: None,
            fresh_for: None,
        }
    }

    /// Where it is read from.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// The catalogue last read, if one has been.
    pub fn catalogue(&self) -> Option<&Catalogue> {
        self.catalogue.as_ref()
    }

    /// The entries the catalogue held refused.
    pub fn refusals(&self) -> &[Refusal] {
        &self.refusals
    }

    /// How long the last answer said the catalogue is fresh, if it said.
    pub fn fresh_for(&self) -> Option<Duration> {
        self.fresh_for
    }

    /// Asks the server again: see the module.
    pub async fn refresh(&mut self, fetcher: &dyn DocumentFetcher) -> Result<Update, FeedError> {
        let sent = self.catalogue.as_ref().and(self.validator.as_ref());
        let answer =
            fetcher
                .fetch_document(&self.url, sent)
                .await
                .map_err(|e| FeedError::Fetch {
                    url: self.url.clone(),
                    message: e.to_string(),
                })?;
        let (bytes, validator, fresh_for) = match answer {
            Answer::Unchanged { fresh_for } if self.catalogue.is_some() => {
                self.fresh_for = fresh_for;
                return Ok(Update::Unchanged);
            }
            Answer::Unchanged { .. } => {
                return Err(FeedError::Fetch {
                    url: self.url.clone(),
                    message: "the server said unchanged to a request for a first copy".to_owned(),
                })
            }
            Answer::Document {
                bytes,
                validator,
                fresh_for,
            } => (bytes, validator, fresh_for),
        };
        let loaded = Catalogue::read(&bytes).map_err(|error| FeedError::Document {
            url: self.url.clone(),
            error,
        })?;
        self.validator = validator;
        self.fresh_for = fresh_for;
        let before = self.catalogue.replace(loaded.catalogue);
        self.refusals.clone_from(&loaded.refusals);
        let after = self.catalogue.as_ref().map(Catalogue::revision);
        match before {
            Some(before) if Some(before.revision()) == after => Ok(Update::Unchanged),
            before => {
                let changes = match (&before, &self.catalogue) {
                    (Some(b), Some(a)) => b.changes_to(a),
                    (_, Some(a)) => Changes {
                        added: a.sources().iter().map(|s| s.id.clone()).collect(),
                        ..Changes::default()
                    },
                    _ => Changes::default(),
                };
                Ok(Update::Changed {
                    changes,
                    refusals: loaded.refusals,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    fn document(entries: &[(&str, &str)]) -> String {
        let mut text = String::from("schema_version = 1\n");
        for (id, template) in entries {
            text.push_str(&format!(
                "[[source]]\nid = \"{id}\"\nname = \"{id}\"\nkind = \"imagery\"\nreader = \"tile-template\"\n\
                 template = \"{template}\"\ncrs = 3857\nlicence = \"CC0-1.0\"\nattribution = \"example\"\n"
            ));
        }
        text
    }

    /// A server that answers what it is told to, and records the
    /// validators it was sent.
    struct Server {
        answers: Mutex<Vec<Result<Answer, FetchError>>>,
        sent: Mutex<Vec<Option<Validator>>>,
    }

    impl Server {
        fn answering(answers: Vec<Result<Answer, FetchError>>) -> Self {
            Self {
                answers: Mutex::new(answers.into_iter().rev().collect()),
                sent: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl DocumentFetcher for Server {
        async fn fetch_document(
            &self,
            url: &Url,
            validator: Option<&Validator>,
        ) -> Result<Answer, FetchError> {
            self.sent.lock().unwrap().push(validator.cloned());
            self.answers
                .lock()
                .unwrap()
                .pop()
                .unwrap_or_else(|| Err(FetchError::NotFound(url.clone())))
        }
    }

    fn served(text: &str, etag: &str) -> Result<Answer, FetchError> {
        Ok(Answer::Document {
            bytes: Bytes::from(text.to_owned()),
            validator: Some(Validator::ETag(etag.to_owned())),
            fresh_for: Some(Duration::from_secs(60)),
        })
    }

    fn url() -> Url {
        Url::parse("https://catalogue.example.org/sources.toml").unwrap()
    }

    /// The first read adds everything; a revalidation sends the ETag back
    /// and takes `304` as unchanged; a new document says what changed; a
    /// failed fetch and a refused document keep what was held.
    #[test]
    fn a_feed_revalidates_and_never_loses_what_it_holds() {
        let a = "https://a.example.org/{z}/{x}/{y}.png";
        let b = "https://b.example.org/{z}/{x}/{y}.png";
        let first = document(&[("one", a), ("two", a)]);
        let second = document(&[("one", b), ("three", a)]);
        let server = Server::answering(vec![
            served(&first, "v1"),
            Ok(Answer::Unchanged { fresh_for: None }),
            Err(FetchError::NotFound(url())),
            served("schema_version = 9", "v9"),
            served(&second, "v2"),
        ]);
        let mut feed = Feed::new(url());
        let run = |feed: &mut Feed| futures_executor::block_on(feed.refresh(&server));

        let Update::Changed { changes, refusals } = run(&mut feed).unwrap() else {
            panic!("the first read is a change")
        };
        assert_eq!(changes.added, ["one", "two"]);
        assert!(refusals.is_empty());
        assert_eq!(feed.fresh_for(), Some(Duration::from_secs(60)));

        assert_eq!(run(&mut feed).unwrap(), Update::Unchanged);
        assert!(matches!(run(&mut feed), Err(FeedError::Fetch { .. })));
        assert!(matches!(run(&mut feed), Err(FeedError::Document { .. })));
        assert_eq!(feed.catalogue().unwrap().sources().len(), 2, "still held");

        let Update::Changed { changes, .. } = run(&mut feed).unwrap() else {
            panic!("a new document is a change")
        };
        assert_eq!(changes.added, ["three"]);
        assert_eq!(changes.changed, ["one"]);
        assert_eq!(changes.removed, ["two"]);

        let sent = server.sent.lock().unwrap().clone();
        assert_eq!(sent[0], None, "nothing to revalidate the first time");
        assert!(
            sent[1..]
                .iter()
                .all(|v| v == &Some(Validator::ETag("v1".to_owned()))),
            "{sent:?}"
        );
    }

    /// A transport without validators: the same bytes again are unchanged.
    #[test]
    fn the_same_bytes_again_are_unchanged() {
        let text = document(&[("one", "https://a.example.org/{z}/{x}/{y}.png")]);
        let plain = |t: &str| {
            Ok(Answer::Document {
                bytes: Bytes::from(t.to_owned()),
                validator: None,
                fresh_for: None,
            })
        };
        let server = Server::answering(vec![plain(&text), plain(&text)]);
        let mut feed = Feed::new(url());
        assert!(matches!(
            futures_executor::block_on(feed.refresh(&server)),
            Ok(Update::Changed { .. })
        ));
        assert_eq!(
            futures_executor::block_on(feed.refresh(&server)).unwrap(),
            Update::Unchanged
        );
    }
}
