// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The datasets' manifest (`data/manifest.toml`) and its licence gate.
//!
//! Every dataset carries its licence as found and a verdict: **C**
//! (committed, with its licence and citation), **D** (derived numbers only,
//! fetched by digest), **L** (local only, never an input of the committed
//! defaults) or **X** (not used). A verdict the owner has not settled
//! counts as **L**. The committed defaults are made from approved **C** and
//! **D** inputs only, each fetchable without an account.

use serde::{Deserialize, Serialize};

/// The manifest's schema.
pub const SCHEMA: &str = "tuile-air-calibration-manifest/1";

/// The manifest as committed.
pub const MANIFEST: &str = include_str!("../data/manifest.toml");

/// What a dataset may be used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    /// Committed, data or extract, with its licence and citation.
    C,
    /// Fetched by digest, never committed; derived numbers committed.
    D,
    /// Local only: never an input of the committed defaults.
    L,
    /// Not used.
    X,
}

/// One dataset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dataset {
    pub id: String,
    pub title: String,
    pub urls: Vec<String>,
    pub size: String,
    /// The licence as found, quoted or summarised from its source.
    pub licence: String,
    pub verdict: Verdict,
    /// The verdict waits on the owner: counted as [`Verdict::L`] until then.
    pub owner: bool,
    /// Fetching it needs an account.
    pub account: bool,
    /// What it constrains.
    pub pins: Vec<String>,
    pub citation: String,
    /// The SHA-256 of the file, once fetched with the owner's agreement.
    pub sha256: String,
    /// The owner agreed to fetch it.
    pub approved: bool,
}

impl Dataset {
    /// The verdict that holds today: an unsettled one is local only.
    pub fn effective(&self) -> Verdict {
        if self.owner && matches!(self.verdict, Verdict::C | Verdict::D) {
            Verdict::L
        } else {
            self.verdict
        }
    }

    /// May it be an input of the committed defaults: approved, a C or D
    /// that holds, fetchable without an account.
    pub fn may_feed_the_defaults(&self) -> bool {
        self.approved && matches!(self.effective(), Verdict::C | Verdict::D) && !self.account
    }
}

/// The manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema: String,
    #[serde(rename = "dataset")]
    pub datasets: Vec<Dataset>,
}

impl Manifest {
    /// The committed manifest.
    pub fn committed() -> Result<Self, String> {
        Self::parse(MANIFEST)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let m: Self = toml::from_str(text).map_err(|e| e.to_string())?;
        m.check()?;
        Ok(m)
    }

    /// What every manifest must hold to: its schema, unique ids, a licence
    /// and a citation or a source for each entry, and nothing approved that
    /// the gate refuses or that has no digest.
    pub fn check(&self) -> Result<(), String> {
        if self.schema != SCHEMA {
            return Err(format!(
                "schema {:?}: this program reads {SCHEMA:?}",
                self.schema
            ));
        }
        let mut ids = std::collections::BTreeSet::new();
        for d in &self.datasets {
            if !ids.insert(d.id.as_str()) {
                return Err(format!("{}: listed twice", d.id));
            }
            if d.licence.trim().is_empty() {
                return Err(format!("{}: no licence stated", d.id));
            }
            if d.citation.trim().is_empty() && d.urls.is_empty() && d.effective() != Verdict::L {
                return Err(format!("{}: neither a citation nor a source", d.id));
            }
            if d.approved && matches!(d.effective(), Verdict::L | Verdict::X) {
                return Err(format!(
                    "{}: approved, but its verdict {:?} keeps it out of the defaults",
                    d.id,
                    d.effective()
                ));
            }
            if d.approved && d.sha256.len() != 64 {
                return Err(format!(
                    "{}: approved without the SHA-256 of what was agreed",
                    d.id
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_committed_manifest_holds_and_nothing_is_fetched_yet() {
        let m = Manifest::committed().unwrap_or_else(|e| panic!("{e}"));
        assert!(m.datasets.len() >= 20);
        // Until the owner agrees, nothing may feed the defaults.
        assert!(m
            .datasets
            .iter()
            .all(|d| !d.approved && d.sha256.is_empty()));
        assert!(m.datasets.iter().all(|d| !d.may_feed_the_defaults()));
    }

    #[test]
    fn the_gate_refuses_what_it_must() {
        let base = Manifest::committed().unwrap_or_else(|e| panic!("{e}"));
        let with = |f: &dyn Fn(&mut Dataset)| {
            let mut m = base.clone();
            f(&mut m.datasets[0]);
            m.check()
        };
        // An unsettled verdict is local only, and local data is never
        // approved for the defaults.
        assert!(with(&|d| {
            d.owner = true;
            d.approved = true;
            d.sha256 = "0".repeat(64);
        })
        .is_err());
        assert!(with(&|d| {
            d.verdict = Verdict::X;
            d.approved = true;
            d.sha256 = "0".repeat(64);
        })
        .is_err());
        // Approved means a digest of what was agreed.
        assert!(with(&|d| d.approved = true).is_err());
        assert!(with(&|d| d.licence = String::new()).is_err());
        let mut twice = base.clone();
        twice.datasets.push(twice.datasets[0].clone());
        assert!(twice.check().is_err());
        // And a C, settled, approved with its digest, feeds them.
        let mut ok = base.clone();
        let d = &mut ok.datasets[0];
        assert_eq!(d.verdict, Verdict::C);
        d.owner = false;
        d.approved = true;
        d.sha256 = "0".repeat(64);
        assert!(ok.check().is_ok());
        assert!(ok.datasets[0].may_feed_the_defaults());
    }

    #[test]
    fn no_dataset_under_terms_that_forbid_it_feeds_the_defaults() {
        let m = Manifest::committed().unwrap_or_else(|e| panic!("{e}"));
        for id in ["bsrn", "analytic-sky-model-2012", "fitted-sky-model-2021"] {
            let d = m
                .datasets
                .iter()
                .find(|d| d.id == id)
                .unwrap_or_else(|| panic!("{id}"));
            assert!(matches!(d.effective(), Verdict::L | Verdict::X), "{id}");
        }
    }
}
