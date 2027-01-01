// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Every run in the store, by half, relief, scenario and engine version.
//!
//! There is no index file (§3.2): each level of the key is one prefix listing,
//! so two runs written at once never race over an index, and a reader that
//! wants one corner of the matrix asks for one prefix.
//!
//! A run appears only when it is **finished** — its `session.mcap` closed and
//! carrying the manifest — told by three ranged reads and never a download. An
//! unfinished run is passed over in silence rather than shown as an empty row:
//! a listing that shows a run which has not run teaches the reader something
//! false about the matrix.
//!
//! Only the halves that record a session are walked
//! ([`Half::records_a_session`]): the film records none, so listing it would
//! ask the store for a file that does not exist by definition.

use crate::compare::RunFigures;
use crate::key::{FlightKey, Half, Relief, RunKey, RUNS, SESSION_FILE};
use crate::store::{Error, Records, Store};
use crate::wire::{FlightEntry, RunEntry, VersionRuns};

/// One finished run, as the listing shows it.
#[derive(Debug, Clone)]
pub struct Listed {
    pub key: RunKey,
    /// What the run says about itself: its manifest (§3.3) and its summary
    /// figures (§3.7), read from its own metadata records.
    pub records: Records,
}

impl Listed {
    /// The manifest as the run's own checker wrote it (§3.3).
    #[must_use]
    pub fn manifest(&self) -> &serde_json::Value {
        &self.records.manifest
    }

    /// The five figures as the checker measured them (§3.7), when it wrote
    /// them.
    #[must_use]
    pub fn summary(&self) -> Option<&serde_json::Value> {
        self.records.summary.as_ref()
    }

    /// Whether the checker has read this run at all: a run with no detector
    /// evaluated has no `/anomalies` rows and therefore no strips.
    #[must_use]
    pub fn checked(&self) -> bool {
        self.manifest()["checker"]["evaluated"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    }

    /// The run as an answer names it (`crate::wire`).
    #[must_use]
    pub fn entry(&self) -> RunEntry {
        let figures = RunFigures::read(&self.key.run, self.manifest(), self.summary());
        RunEntry {
            run: self.key.run.clone(),
            path: self.key.path(),
            valid: figures.valid,
            reasons: figures.reasons.clone(),
            unevaluated: figures.unevaluated.clone(),
            gpu_class: figures.gpu_class.clone(),
            read_digest: figures.read_digest.clone(),
            checked: self.checked(),
            figures: figures.figures,
        }
    }

    /// The run's figures, as a comparison reads them.
    #[must_use]
    pub fn figures(&self) -> RunFigures {
        RunFigures::read(&self.key.run, self.manifest(), self.summary())
    }

    /// Whether the bench declared the run valid (§4). A run it did not is
    /// listed with its reasons, never dropped.
    #[must_use]
    pub fn valid(&self) -> bool {
        self.manifest()["validity"]["valid"].as_bool() == Some(true)
    }

    /// Why the bench refused the run, when it did.
    #[must_use]
    pub fn reasons(&self) -> Vec<String> {
        strings(&self.manifest()["validity"]["reasons"])
    }

    /// What the bench could not judge. A run with anything here is not valid
    /// either (§4), and the difference matters to a reader: "not measured" is
    /// not "measured and wrong".
    #[must_use]
    pub fn unevaluated(&self) -> Vec<String> {
        strings(&self.manifest()["validity"]["unevaluated"])
    }

    /// The adapter the run drew on: two runs compare only on one GPU class.
    #[must_use]
    pub fn gpu(&self) -> Option<&str> {
        self.manifest()["host"]["gpu"].as_str()
    }

    /// The driver the run drew through; part of the class with the adapter.
    #[must_use]
    pub fn driver(&self) -> Option<&str> {
        self.manifest()["host"]["driver"].as_str()
    }

    /// The GPU class as §6 compares it: the adapter and the driver together.
    #[must_use]
    pub fn gpu_class(&self) -> String {
        format!(
            "{} | {}",
            self.gpu().unwrap_or("an unnamed adapter"),
            self.driver().unwrap_or("an unnamed driver")
        )
    }

    /// The digest of everything the run read, tile by tile (§3.1): the version
    /// each source stated, or the digest of the bytes it answered with. Two
    /// runs whose digests agree read the same world.
    #[must_use]
    pub fn read_digest(&self) -> Option<&str> {
        self.manifest()["read"]["digest"].as_str()
    }

    /// How many tiles that digest covers.
    #[must_use]
    pub fn read_tiles(&self) -> u64 {
        self.manifest()["read"]["tiles"].as_u64().unwrap_or(0)
    }

    /// Tiles answered whose source stated no identity: what the digest above
    /// does **not** cover.
    #[must_use]
    pub fn read_without_identity(&self) -> u64 {
        self.manifest()["read"]["without_identity"]
            .as_u64()
            .unwrap_or(0)
    }
}

fn strings(value: &serde_json::Value) -> Vec<String> {
    value
        .as_array()
        .map(|rs| {
            rs.iter()
                .filter_map(|r| r.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// One corner of the matrix: a half, a relief and a scenario digest, with the
/// finished runs of each engine version under it.
#[derive(Debug, Clone)]
pub struct Corner {
    pub half: Half,
    pub relief: Relief,
    pub scenario: String,
    pub digest: String,
    /// Engine version → its finished runs, each sorted by run id (by start).
    pub versions: Vec<(String, Vec<Listed>)>,
}

impl Corner {
    /// How many finished runs it holds.
    #[must_use]
    pub fn runs(&self) -> usize {
        self.versions.iter().map(|(_, rs)| rs.len()).sum()
    }
}

/// The prefix of a corner of the matrix.
#[must_use]
pub fn corner_prefix(half: Half, relief: Relief, scenario: &str, digest: &str) -> String {
    format!(
        "{RUNS}/{}/{}/{scenario}/{digest}",
        half.segment(),
        relief.segment()
    )
}

/// How a flight is named in an answer (`crate::wire`).
#[must_use]
pub fn flight_entry(flight: &FlightKey) -> FlightEntry {
    FlightEntry {
        half: flight.half.segment().to_owned(),
        relief: flight.relief.segment().to_owned(),
        relief_name: flight.relief.name().to_owned(),
        scenario: flight.scenario.clone(),
        digest: flight.digest.clone(),
        path: flight.path(),
    }
}

/// Every flight the store holds runs of, walked prefix by prefix.
///
/// A half that records no session is not walked at all: see the module's
/// documentation.
///
/// # Errors
/// Whatever the store answers.
pub async fn flights(store: &Store) -> Result<Vec<FlightKey>, Error> {
    let mut out = Vec::new();
    for half in Half::RECORDED {
        let under_half = format!("{RUNS}/{}", half.segment());
        for relief_segment in store.children(&under_half).await? {
            let Some(relief) = Relief::from_segment(&relief_segment) else {
                continue;
            };
            let under_relief = format!("{under_half}/{relief_segment}");
            for scenario in store.children(&under_relief).await? {
                for digest in store
                    .children(&format!("{under_relief}/{scenario}"))
                    .await?
                {
                    out.push(FlightKey {
                        half,
                        relief,
                        scenario: scenario.clone(),
                        digest,
                    });
                }
            }
        }
    }
    Ok(out)
}

/// The finished runs of one corner, by engine version.
///
/// # Errors
/// Whatever the store answers. A single run whose session does not read as the
/// contract says is left out of the listing rather than failing the whole
/// corner: one bad file must not hide every other run.
pub async fn corner(
    store: &Store,
    half: Half,
    relief: Relief,
    scenario: &str,
    digest: &str,
) -> Result<Corner, Error> {
    let root = corner_prefix(half, relief, scenario, digest);
    let mut versions = Vec::new();
    for version in store.children(&root).await? {
        let mut runs = Vec::new();
        for run in store.children(&format!("{root}/{version}")).await? {
            let Some(key) = RunKey::new(
                half.segment(),
                relief.segment(),
                scenario,
                digest,
                &version,
                &run,
            ) else {
                continue;
            };
            let session = format!("{root}/{version}/{run}/{SESSION_FILE}");
            match store.records(&session).await {
                Ok(Some(records)) => runs.push(Listed { key, records }),
                // Unfinished, or not there: passed over in silence.
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(key = %session, error = %e, "a run is left out of the listing")
                }
            }
        }
        runs.sort_by(|a, b| a.key.run.cmp(&b.key.run));
        if !runs.is_empty() {
            versions.push((version, runs));
        }
    }
    versions.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Corner {
        half,
        relief,
        scenario: scenario.to_owned(),
        digest: digest.to_owned(),
        versions,
    })
}

/// A corner's versions, as an answer names them (`crate::wire`).
#[must_use]
pub fn version_entries(corner: &Corner) -> Vec<VersionRuns> {
    let flight = FlightKey {
        half: corner.half,
        relief: corner.relief,
        scenario: corner.scenario.clone(),
        digest: corner.digest.clone(),
    };
    corner
        .versions
        .iter()
        .map(|(version, runs)| VersionRuns {
            version: version.clone(),
            path: format!("{}/{version}", flight.path()),
            runs: runs.iter().map(Listed::entry).collect(),
        })
        .collect()
}

/// The corner one flight sits in, with every finished run of it.
///
/// # Errors
/// Whatever the store answers.
pub async fn corner_of(store: &Store, flight: &FlightKey) -> Result<Corner, Error> {
    corner(
        store,
        flight.half,
        flight.relief,
        &flight.scenario,
        &flight.digest,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_corner_is_one_prefix() {
        assert_eq!(
            corner_prefix(Half::Viewer, Relief::Lidar, "pyrenees-low", "3615d44c"),
            "runs/viewer/lidar/pyrenees-low/3615d44c"
        );
    }

    #[test]
    fn a_runs_validity_is_read_from_its_manifest() {
        let listed = listed(serde_json::json!({
            "validity": { "valid": false, "reasons": ["frames_lost"], "unevaluated": ["topics_dropped"] },
            "host": { "gpu": "an L4", "driver": "a driver 550" },
            "read": { "tiles": 412, "digest": "aa11bb22cc33dd44", "without_identity": 3 }
        }));
        assert!(!listed.valid());
        assert_eq!(listed.reasons(), ["frames_lost"]);
        assert_eq!(listed.unevaluated(), ["topics_dropped"]);
        assert_eq!(listed.gpu(), Some("an L4"));
        assert_eq!(listed.gpu_class(), "an L4 | a driver 550");
        assert_eq!(listed.read_digest(), Some("aa11bb22cc33dd44"));
        assert_eq!(listed.read_tiles(), 412);
        assert_eq!(listed.read_without_identity(), 3);
    }

    /// A manifest without a validity block is not read as valid.
    #[test]
    fn a_run_that_says_nothing_about_validity_is_not_valid() {
        let listed = listed(serde_json::json!({}));
        assert!(!listed.valid());
        assert!(listed.reasons().is_empty());
        assert!(listed.unevaluated().is_empty());
        assert_eq!(listed.read_digest(), None);
        assert_eq!(listed.read_tiles(), 0);
    }

    fn listed(manifest: serde_json::Value) -> Listed {
        Listed {
            key: RunKey::new("viewer", "ground", "s", "d", "v0.22.0-a", "r1").expect("a key"),
            records: Records {
                bytes: 1024,
                manifest,
                summary: None,
            },
        }
    }
}
