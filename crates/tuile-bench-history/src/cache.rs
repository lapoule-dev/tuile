// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What has been decoded, kept in memory under the run's own key.
//!
//! **A finished run is immutable.** It is written once, as one object, and
//! nothing overwrites it (`docs/23-flight-bench.md` §3.2). So a run's key is
//! its own identity: an entry filed under it can never be stale, there is
//! nothing to invalidate, and there is no expiry to get wrong. The cache holds
//! what a run's session decoded to; it never holds a listing, because a
//! listing gains runs.
//!
//! This is the only state the server has, and it is not state it owns: every
//! replica fills its own from the store, nothing is written back, and a
//! replica restarted has lost nothing but time. That is what lets the server
//! run as several replicas with no volume and nothing to back up.
//!
//! Bounded by entries rather than by bytes, and the least recently read entry
//! goes first. Entries rather than bytes because what is held is one run's
//! rows — a few hundred kilobytes, all of one order — and a bound a reader can
//! reason about ("the last N runs looked at") is worth more here than one that
//! is exactly right about memory.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

/// How many runs' decoded rows a replica holds by default.
pub const DEFAULT_BOUND: usize = 256;

/// Decoded answers, under the key of the run they were decoded from.
#[derive(Debug)]
pub struct Cache<T> {
    inner: Mutex<Inner<T>>,
}

#[derive(Debug)]
struct Inner<T> {
    held: HashMap<String, Arc<T>>,
    /// Keys, least recently read first.
    order: VecDeque<String>,
    bound: usize,
    hits: u64,
    misses: u64,
}

impl<T> Cache<T> {
    /// A cache holding at most `bound` entries. A bound of 0 holds nothing and
    /// every read goes to the store, which is what a test of the reads wants.
    #[must_use]
    pub fn new(bound: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                held: HashMap::new(),
                order: VecDeque::new(),
                bound,
                hits: 0,
                misses: 0,
            }),
        }
    }

    /// What is filed under this run's key, if anything.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<Arc<T>> {
        let mut inner = self.lock();
        match inner.held.get(key).cloned() {
            Some(value) => {
                inner.touch(key);
                inner.hits += 1;
                Some(value)
            }
            None => {
                inner.misses += 1;
                None
            }
        }
    }

    /// File a decoded answer under a run's key. Filing one that is there
    /// already replaces nothing of substance — a run's bytes do not move — and
    /// only marks it as the most recently read.
    pub fn put(&self, key: &str, value: Arc<T>) {
        let mut inner = self.lock();
        if inner.bound == 0 {
            return;
        }
        if inner.held.insert(key.to_owned(), value).is_some() {
            inner.touch(key);
            return;
        }
        inner.order.push_back(key.to_owned());
        while inner.order.len() > inner.bound {
            if let Some(oldest) = inner.order.pop_front() {
                inner.held.remove(&oldest);
            }
        }
    }

    /// How many entries are held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().held.len()
    }

    /// Whether nothing is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Reads answered from memory, and reads that went to the store.
    #[must_use]
    pub fn counts(&self) -> (u64, u64) {
        let inner = self.lock();
        (inner.hits, inner.misses)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner<T>> {
        // A panic while the lock is held would leave the cache poisoned; what
        // it holds is a copy of what the store has, so it is taken as it is
        // rather than taking the server down with it.
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl<T> Inner<T> {
    fn touch(&mut self, key: &str) {
        if let Some(at) = self.order.iter().position(|k| k == key) {
            if let Some(k) = self.order.remove(at) {
                self.order.push_back(k);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_decoded_is_answered_from_memory() {
        let cache: Cache<String> = Cache::new(4);
        assert!(cache.is_empty());
        cache.put("viewer/ground/s/d/v/r1", Arc::new("rows".to_owned()));
        assert_eq!(
            cache.get("viewer/ground/s/d/v/r1").as_deref(),
            Some(&"rows".to_owned())
        );
        assert_eq!(cache.get("viewer/ground/s/d/v/r2"), None);
        assert_eq!(cache.counts(), (1, 1));
    }

    /// The least recently read entry goes first, so the runs a reader is
    /// actually working through stay in memory.
    #[test]
    fn the_least_recently_read_entry_goes_first() {
        let cache: Cache<u32> = Cache::new(2);
        cache.put("a", Arc::new(1));
        cache.put("b", Arc::new(2));
        // Reading `a` makes `b` the oldest.
        assert_eq!(cache.get("a").as_deref(), Some(&1));
        cache.put("c", Arc::new(3));
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get("a").as_deref(), Some(&1));
        assert_eq!(cache.get("c").as_deref(), Some(&3));
        assert_eq!(cache.get("b"), None, "the oldest went");
    }

    /// A bound of zero is a server that reads the store every time: what a
    /// test of the reads wants, and never a cache that grows without one.
    #[test]
    fn a_bound_of_zero_holds_nothing() {
        let cache: Cache<u32> = Cache::new(0);
        cache.put("a", Arc::new(1));
        assert!(cache.is_empty());
        assert_eq!(cache.get("a"), None);
    }

    /// A run's bytes never move, so filing one twice is not a conflict: the
    /// key is the identity and there is nothing to invalidate.
    #[test]
    fn filing_a_run_twice_is_not_a_conflict() {
        let cache: Cache<u32> = Cache::new(2);
        cache.put("a", Arc::new(1));
        cache.put("a", Arc::new(1));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.get("a").as_deref(), Some(&1));
    }
}
