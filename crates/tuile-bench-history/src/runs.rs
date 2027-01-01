// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Every run in the store, by scene, mode, variant and engine version.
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

use crate::key::{Mode, RunKey, Variant, RUNS, SESSION_FILE};
use crate::store::{Error, Store};

/// One finished run, as the listing shows it.
#[derive(Debug, Clone)]
pub struct Listed {
    pub key: RunKey,
    /// The manifest as the run's own checker wrote it (§3.3).
    pub manifest: serde_json::Value,
}

impl Listed {
    /// Whether the bench declared the run valid (§4). A run it did not is
    /// listed with its reasons, never dropped.
    #[must_use]
    pub fn valid(&self) -> bool {
        self.manifest["validity"]["valid"].as_bool() == Some(true)
    }

    /// Why the bench refused the run, when it did.
    #[must_use]
    pub fn reasons(&self) -> Vec<String> {
        self.manifest["validity"]["reasons"]
            .as_array()
            .map(|rs| {
                rs.iter()
                    .filter_map(|r| r.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The adapter the run drew on: two runs compare only on one GPU class.
    #[must_use]
    pub fn gpu(&self) -> Option<&str> {
        self.manifest["host"]["gpu"].as_str()
    }
}

/// One corner of the matrix: a scene's digest, a mode and a variant, with the
/// finished runs of each engine version under it.
#[derive(Debug, Clone)]
pub struct Corner {
    pub scene: String,
    pub digest: String,
    pub mode: Mode,
    pub variant: Variant,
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
pub fn corner_prefix(scene: &str, digest: &str, mode: Mode, variant: Variant) -> String {
    format!(
        "{RUNS}/{scene}/{digest}/{}/{}",
        mode.segment(),
        variant.segment()
    )
}

/// Every scene in the store, with its digests.
///
/// # Errors
/// Whatever the store answers.
pub async fn scenes(store: &Store) -> Result<Vec<(String, Vec<String>)>, Error> {
    let mut out = Vec::new();
    for scene in store.children(RUNS).await? {
        let digests = store.children(&format!("{RUNS}/{scene}")).await?;
        out.push((scene, digests));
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
    scene: &str,
    digest: &str,
    mode: Mode,
    variant: Variant,
) -> Result<Corner, Error> {
    let root = corner_prefix(scene, digest, mode, variant);
    let mut versions = Vec::new();
    for version in store.children(&root).await? {
        let mut runs = Vec::new();
        for run in store.children(&format!("{root}/{version}")).await? {
            let Some(key) = RunKey::new(
                scene,
                digest,
                mode.segment(),
                variant.segment(),
                &version,
                &run,
            ) else {
                continue;
            };
            let session = format!("{root}/{version}/{run}/{SESSION_FILE}");
            match store.manifest(&session).await {
                Ok(Some(manifest)) => runs.push(Listed { key, manifest }),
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
        scene: scene.to_owned(),
        digest: digest.to_owned(),
        mode,
        variant,
        versions,
    })
}

/// Every corner of the matrix for one scene digest: the six of
/// mode × variant, in the order they are shown, each with its finished runs.
///
/// A corner with no finished run is kept in the list, with `runs() == 0`, so
/// the page can say "not run yet" rather than leave a hole the reader reads as
/// a pass.
///
/// # Errors
/// Whatever the store answers.
pub async fn matrix(store: &Store, scene: &str, digest: &str) -> Result<Vec<Corner>, Error> {
    let mut out = Vec::new();
    for mode in Mode::ALL {
        for variant in Variant::ALL {
            out.push(corner(store, scene, digest, mode, variant).await?);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_corner_is_one_prefix() {
        assert_eq!(
            corner_prefix("soulane", "3615d44c", Mode::Film, Variant::Lidar),
            "runs/soulane/3615d44c/film/lidar"
        );
    }

    #[test]
    fn a_runs_validity_is_read_from_its_manifest() {
        let listed = Listed {
            key: RunKey::new("s", "d", "viewer", "ground", "v0.22.0-a", "r1").expect("a key"),
            manifest: serde_json::json!({
                "validity": { "valid": false, "reasons": ["frames_lost"] },
                "host": { "gpu": "NVIDIA L4" }
            }),
        };
        assert!(!listed.valid());
        assert_eq!(listed.reasons(), ["frames_lost"]);
        assert_eq!(listed.gpu(), Some("NVIDIA L4"));
    }

    /// A manifest without a validity block is not read as valid.
    #[test]
    fn a_run_that_says_nothing_about_validity_is_not_valid() {
        let listed = Listed {
            key: RunKey::new("s", "d", "viewer", "ground", "v0.22.0-a", "r1").expect("a key"),
            manifest: serde_json::json!({}),
        };
        assert!(!listed.valid());
        assert!(listed.reasons().is_empty());
    }
}
