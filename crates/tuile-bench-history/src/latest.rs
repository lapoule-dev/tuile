// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The latest runs, newest first, across every flight.
//!
//! This is the way in. The rest of the API is navigation — pick a flight, pick
//! a version, pick a run — which is the right shape for a comparison and the
//! wrong shape for arriving: a reader who has just broken something does not
//! know which flight to look in, and a reader who has broken nothing wants to
//! see that at a glance.
//!
//! # How it stays cheap
//!
//! A run's **identity alone** says when it started: the key's last segment is
//! `<ISO instant>-r<n>-<short digest>` (§3.2), so sorting run ids descending
//! sorts by start time across every flight, without opening one session. Only
//! the page's worth of runs is then read, and each of those by the usual three
//! ranged reads of its tail.
//!
//! # Why the cursor is a key and not a count
//!
//! A page is "the runs older than this one", never "rows 20 to 40". Runs are
//! written while somebody is reading, and a new run is always *newer* than
//! every row already shown: with an offset it would push the list down and the
//! next page would repeat a row or skip one. With the key, the next page is
//! the same runs whenever it is asked for.

use crate::key::{FlightKey, RunKey};
use crate::runs::{flight_entry, Listed};
use crate::store::{Error, Store};
use crate::wire::{LatestRun, LatestRuns};

/// How many runs a page of the list holds.
///
/// Twenty because that is what a reader can take in without the list becoming
/// a thing to search through: a row carries a flight, a version, a verdict and
/// a figure, and twenty of those fill the list's own scrolling area on a
/// laptop screen with the page's heading and controls still in view above it.
/// Small enough that the first paint is one short read per row; large enough
/// that a day's runs are one or two pages, not ten.
pub const PAGE: usize = 20;

/// The most runs one request may ask for, whatever it asks for.
///
/// A bound the caller cannot raise, because every row costs a read of its
/// session's tail: a request for ten thousand runs is a request for ten
/// thousand reads, and that is a way to make the store refuse us rather than a
/// way to see more.
pub const PAGE_MAX: usize = 100;

/// How many runs' records are read at once.
///
/// Same reasoning as the chunk quota in [`crate::session`]: the rows are
/// independent, so reading them one after another makes the page cost its
/// length in round trips.
const ROW_READS_IN_FLIGHT: usize = 16;

/// A run's key and the flight it belongs to, before anything is read of it.
struct Candidate {
    key: RunKey,
    flight: FlightKey,
}

/// The latest runs, newest first, optionally older than `after`.
///
/// `bound` is clamped to [`PAGE_MAX`]. `after` is a run id: the answer holds
/// runs strictly older than it.
///
/// # Errors
/// Whatever the store answers. A single run whose session does not read as the
/// contract says is left out rather than failing the page: one bad file must
/// not empty the list.
pub async fn latest(store: &Store, bound: usize, after: Option<&str>) -> Result<LatestRuns, Error> {
    let bound = bound.clamp(1, PAGE_MAX);
    let mut candidates = candidates(store).await?;

    // Newest first. The run id carries the instant, so this is by start time;
    // the path breaks a tie between two runs that began in the same second,
    // and breaks it the same way every time.
    candidates.sort_by(|a, b| {
        b.key
            .run
            .cmp(&a.key.run)
            .then_with(|| b.key.path().cmp(&a.key.path()))
    });
    if let Some(after) = after {
        candidates.retain(|c| c.key.run.as_str() < after);
    }

    // Read in batches until the page is full: an unfinished run is passed over
    // (§3.2), so a batch does not always yield a row, and a page that came back
    // short because of one unfinished run would look like the end of the list.
    let mut rows = Vec::with_capacity(bound);
    let mut seen = 0usize;
    while rows.len() < bound && seen < candidates.len() {
        let take = (bound - rows.len()).max(1) * 2;
        let batch = candidates
            .get(seen..(seen + take).min(candidates.len()))
            .unwrap_or_default();
        seen += batch.len();
        for row in read_rows(store, batch).await {
            rows.push(row);
            if rows.len() == bound {
                break;
            }
        }
    }

    // A next page exists only if a candidate older than the last row is left.
    // Told from the candidates rather than from a count, so it is right even
    // when unfinished runs sat between the pages.
    let next = rows
        .last()
        .filter(|last| {
            candidates
                .iter()
                .any(|c| c.key.run.as_str() < last.run.as_str())
        })
        .map(|last| last.run.clone());

    Ok(LatestRuns {
        runs: rows,
        next,
        bound,
    })
}

/// Every run the store holds, as keys: prefix listings only, no session read.
async fn candidates(store: &Store) -> Result<Vec<Candidate>, Error> {
    let mut out = Vec::new();
    for flight in crate::runs::flights(store).await? {
        let root = crate::runs::corner_prefix(
            flight.half,
            flight.relief,
            &flight.scenario,
            &flight.digest,
        );
        for version in store.children(&root).await? {
            for run in store.children(&format!("{root}/{version}")).await? {
                if let Some(key) = RunKey::new(
                    flight.half.segment(),
                    flight.relief.segment(),
                    &flight.scenario,
                    &flight.digest,
                    &version,
                    &run,
                ) {
                    out.push(Candidate {
                        key,
                        flight: flight.clone(),
                    });
                }
            }
        }
    }
    Ok(out)
}

/// Read what each candidate says about itself, together rather than in turn.
/// A run that is unfinished, or that does not read, yields no row.
async fn read_rows(store: &Store, batch: &[Candidate]) -> Vec<LatestRun> {
    use futures_util::StreamExt;

    let mut pending = Vec::with_capacity(batch.len());
    for candidate in batch {
        pending.push(read_row(store, candidate));
    }
    let rows: Vec<Option<LatestRun>> = futures_util::stream::iter(pending)
        .buffered(ROW_READS_IN_FLIGHT)
        .collect()
        .await;
    rows.into_iter().flatten().collect()
}

/// What one run says about itself, or nothing when it is unfinished or will
/// not read.
async fn read_row(store: &Store, candidate: &Candidate) -> Option<LatestRun> {
    let session = candidate.key.session();
    match store.records(&session).await {
        Ok(Some(records)) => {
            let listed = Listed {
                key: candidate.key.clone(),
                records,
            };
            Some(row(&listed, &candidate.flight))
        }
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(key = %session, error = %e, "a run is left out of the list");
            None
        }
    }
}

/// One row of the list, from what the run says about itself.
fn row(listed: &Listed, flight: &FlightKey) -> LatestRun {
    let entry = listed.entry();
    LatestRun {
        started: started(&listed.key.run),
        flight: flight_entry(flight),
        version: listed.key.version.clone(),
        frames: listed.manifest()["counts"]["frames_drawn"].as_u64(),
        run: entry.run,
        path: entry.path,
        valid: entry.valid,
        reasons: entry.reasons,
        measured: crate::compare::FIGURES
            .iter()
            .map(|figure| entry.checked && !entry.unevaluated.iter().any(|u| u == figure.id))
            .collect(),
        unevaluated: entry.unevaluated,
        checked: entry.checked,
        gpu_class: entry.gpu_class,
        read_digest: entry.read_digest,
        figures: entry.figures,
    }
}

/// The instant in a run's id, as it is written there (§3.2:
/// `<ISO instant>-r<n>-<short digest>`), or nothing if the id does not carry
/// one — in which case the row shows the id and claims no time, rather than
/// inventing one from the object's own timestamps, which say when it was
/// *written*.
#[must_use]
pub fn started(run: &str) -> Option<String> {
    let stamp = run.split('-').next()?;
    let bytes = stamp.as_bytes();
    if stamp.len() != 16 || bytes.get(8) != Some(&b'T') || bytes.last() != Some(&b'Z') {
        return None;
    }
    if !bytes
        .iter()
        .enumerate()
        .all(|(i, b)| i == 8 || i == 15 || b.is_ascii_digit())
    {
        return None;
    }
    let (date, rest) = stamp.split_at(8);
    let time = rest.get(1..7)?;
    Some(format!(
        "{}-{}-{} {}:{}:{}Z",
        date.get(0..4)?,
        date.get(4..6)?,
        date.get(6..8)?,
        time.get(0..2)?,
        time.get(2..4)?,
        time.get(4..6)?
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_runs_id_says_when_it_started() {
        assert_eq!(
            started("20270101T143137Z-r1-395de3").as_deref(),
            Some("2027-01-01 14:31:37Z")
        );
    }

    /// An id that does not carry an instant claims none. The row shows the id
    /// instead; it never falls back to when the object was written, which is a
    /// different fact wearing the same clothes.
    #[test]
    fn an_id_without_an_instant_claims_none() {
        for id in [
            "r1-395de3",
            "20270101-r1-395de3",
            "2027010IT143137Z-r1-395de3",
            "",
            "20270101T143137-r1",
        ] {
            assert_eq!(started(id), None, "{id} is not an instant");
        }
    }

    /// The page size is a bound the caller cannot raise, and cannot be zero.
    #[test]
    fn the_page_is_bounded_at_both_ends() {
        const { assert!(PAGE <= PAGE_MAX) };
        assert_eq!(0_usize.clamp(1, PAGE_MAX), 1);
        assert_eq!(10_000_usize.clamp(1, PAGE_MAX), PAGE_MAX);
    }
}
