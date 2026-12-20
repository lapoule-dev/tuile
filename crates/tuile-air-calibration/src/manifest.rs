// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The datasets' manifest (`data/manifest.toml`) and its licence gate.
//!
//! Every dataset carries its licence as found, the date it was read, and a
//! verdict: **C** (committed, with its licence and citation), **D**
//! (derived numbers only, fetched by digest), **F** (fit allowed, data
//! never shipped: terms that restrict the data itself, not numbers fitted
//! from it), **L** (local only, never an input of the committed defaults)
//! or **X** (not used). A verdict the owner has not settled counts as
//! **L**. The committed defaults are made from approved **C**, **D** and
//! **F** inputs, each fetchable without an account; the raw data of an
//! **F** input never enters the repository, a pull request, a CI artifact
//! or a shared cache, so a fit that reads one runs on one machine. A fitted
//! file records which inputs fed each value ([`Sources`]).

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
    /// Fit allowed, data never shipped: the terms restrict the data
    /// (no commercial use, no passing to third parties), and what ships is
    /// the fit's result. The data stays on the machine that fits.
    F,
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
    /// Its files, each with the SHA-256 recorded when it was first fetched
    /// with the owner's agreement.
    #[serde(default)]
    pub files: Vec<DataFile>,
    /// The owner agreed to fetch it.
    #[serde(default)]
    pub fetch_agreed: bool,
    /// Its digests are recorded and it may feed the defaults: fetched with
    /// the owner's agreement.
    pub approved: bool,
    /// When its terms were read, `YYYY-MM-DD`.
    pub terms_read: String,
    /// A decision of the owner's on it, or what is left to him.
    pub note: String,
    /// What its own documentation states about its quality.
    pub quality: Quality,
}

/// One file of a dataset: where it is fetched from, the name it is kept
/// under, and its SHA-256 (empty until first fetched).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataFile {
    pub name: String,
    pub url: String,
    pub sha256: String,
}

/// What a dataset's documentation states about its quality, each field
/// "not documented" where it says nothing, and the page it was read on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Quality {
    pub uncertainty: String,
    pub traceability: String,
    pub resolution: String,
    pub coverage: String,
    pub years: String,
    pub url: String,
}

/// One quantity the fit adjusts, and what it rests on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Quantity {
    pub name: String,
    /// The sources it is fitted to.
    pub reference: Vec<String>,
    /// The sources it is only compared with.
    pub cross_checks: Vec<String>,
    /// False: no reference-grade source in the manifest; a fitted value
    /// resting on it says so in the fitted file.
    pub reference_grade: bool,
    pub why: String,
}

impl Dataset {
    /// The verdict that holds today: an unsettled one is local only.
    pub fn effective(&self) -> Verdict {
        if self.owner && matches!(self.verdict, Verdict::C | Verdict::D | Verdict::F) {
            Verdict::L
        } else {
            self.verdict
        }
    }

    /// May it be an input of the committed defaults: approved, a C or D
    /// that holds, fetchable without an account.
    pub fn may_feed_the_defaults(&self) -> bool {
        self.approved
            && matches!(self.effective(), Verdict::C | Verdict::D | Verdict::F)
            && !self.account
    }

    /// May its data, or an extract, be committed.
    pub fn may_enter_the_repository(&self) -> bool {
        self.effective() == Verdict::C
    }

    /// May its data be fetched in CI or kept in a shared cache or artifact.
    pub fn may_enter_ci(&self) -> bool {
        matches!(self.effective(), Verdict::C | Verdict::D)
    }
}

/// The manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema: String,
    #[serde(rename = "dataset")]
    pub datasets: Vec<Dataset>,
    #[serde(rename = "quantity")]
    pub quantities: Vec<Quantity>,
}

impl Manifest {
    /// The committed manifest.
    pub fn committed() -> Result<Self, String> {
        Self::parse(MANIFEST)
    }

    /// The entry `id`.
    pub fn dataset(&self, id: &str) -> Result<&Dataset, String> {
        self.datasets
            .iter()
            .find(|d| d.id == id)
            .ok_or_else(|| format!("no dataset {id:?} in the manifest"))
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
            if !is_date(&d.terms_read) {
                return Err(format!(
                    "{}: terms_read {:?} is no date",
                    d.id, d.terms_read
                ));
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
            let q = &d.quality;
            if [
                &q.uncertainty,
                &q.traceability,
                &q.resolution,
                &q.coverage,
                &q.years,
            ]
            .iter()
            .any(|f| f.trim().is_empty())
            {
                return Err(format!(
                    "{}: a quality field left empty (\"not documented\")",
                    d.id
                ));
            }
            if d.files.iter().any(|f| !f.sha256.is_empty()) && !d.fetch_agreed {
                return Err(format!(
                    "{}: a digest recorded without the owner's agreement to fetch",
                    d.id
                ));
            }
            if d.approved && !d.fetch_agreed {
                return Err(format!(
                    "{}: approved without the owner's agreement to fetch",
                    d.id
                ));
            }
            if d.approved && (d.files.is_empty() || d.files.iter().any(|f| f.sha256.len() != 64)) {
                return Err(format!(
                    "{}: approved without the SHA-256 of what was agreed",
                    d.id
                ));
            }
        }
        for q in &self.quantities {
            if q.reference.is_empty() {
                return Err(format!("{}: rests on nothing", q.name));
            }
            for id in q.reference.iter().chain(&q.cross_checks) {
                let d = self
                    .datasets
                    .iter()
                    .find(|d| &d.id == id)
                    .ok_or_else(|| format!("{}: {id} is not in the manifest", q.name))?;
                if q.reference.contains(id) && d.effective() == Verdict::X {
                    return Err(format!("{}: rests on {id}, which is excluded", q.name));
                }
            }
        }
        Ok(())
    }

    /// The quantities no reference-grade source holds: a fitted value of
    /// one says so in the fitted file.
    pub fn weak_quantities(&self) -> Vec<&str> {
        self.quantities
            .iter()
            .filter(|q| !q.reference_grade)
            .map(|q| q.name.as_str())
            .collect()
    }
}

/// `YYYY-MM-DD`.
fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

/// Which inputs fed each value of a fitted file, by the value's key path
/// (`medium.aerosol.turbidity`): what a fitted `air-defaults.toml` records
/// under `[provenance.sources]`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Sources(pub std::collections::BTreeMap<String, Vec<String>>);

impl Sources {
    /// Every input named must be in `manifest` and allowed to feed the
    /// committed defaults.
    pub fn check(&self, manifest: &Manifest) -> Result<(), String> {
        for (key, ids) in &self.0 {
            if ids.is_empty() {
                return Err(format!("{key}: fitted from no input"));
            }
            for id in ids {
                let d = manifest
                    .datasets
                    .iter()
                    .find(|d| &d.id == id)
                    .ok_or_else(|| format!("{key}: {id} is not in the manifest"))?;
                if !d.may_feed_the_defaults() {
                    return Err(format!("{key}: {id} may not feed the defaults"));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Approved, with one file and its digest.
    fn agree(d: &mut Dataset) {
        d.fetch_agreed = true;
        d.approved = true;
        d.files = vec![DataFile {
            name: "a".into(),
            url: "https://example.org/a".into(),
            sha256: "0".repeat(64),
        }];
    }

    #[test]
    fn the_committed_manifest_holds_and_only_what_the_owner_agreed_is_fetched() {
        let m = Manifest::committed().unwrap_or_else(|e| panic!("{e}"));
        assert!(m.datasets.len() >= 20);
        // What feeds the defaults has a digest for every file.
        assert!(m
            .datasets
            .iter()
            .all(|d| !d.may_feed_the_defaults() || d.files.iter().all(|f| f.sha256.len() == 64)));
        // The owner agreed to fetch seven entries (20 Dec.); six were
        // fetched (Bucholtz 1995 is behind a paywall) and only they feed.
        let mut feeding: Vec<&str> = m
            .datasets
            .iter()
            .filter(|d| d.may_feed_the_defaults())
            .map(|d| d.id.as_str())
            .collect();
        feeding.sort();
        assert_eq!(
            feeding,
            [
                "bodhaine-1999",
                "opac-4",
                "ozone-cross-sections-serdyuchenko",
                "rolo-lunar-model",
                "sky-measurements-2014",
                "us-standard-atmosphere-1976",
            ]
        );
        let agreed = m.datasets.iter().filter(|d| d.fetch_agreed).count();
        assert_eq!(agreed, 7);
        // Nothing needing an account was agreed.
        assert!(m.datasets.iter().all(|d| !(d.fetch_agreed && d.account)));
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
            agree(d);
        })
        .is_err());
        assert!(with(&|d| {
            d.verdict = Verdict::X;
            d.approved = true;
            agree(d);
        })
        .is_err());
        // Approved means a digest of what was agreed, and a digest means
        // the owner agreed to the fetch.
        assert!(with(&|d| {
            d.files.clear();
            d.approved = true;
        })
        .is_err());
        assert!(with(&|d| d.fetch_agreed = false).is_err());
        assert!(with(&|d| {
            d.fetch_agreed = false;
            d.approved = false;
        })
        .is_err());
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
        agree(d);
        assert!(ok.check().is_ok());
        assert!(ok.datasets[0].may_feed_the_defaults());
    }

    #[test]
    fn data_restricted_by_its_terms_may_feed_the_fit_and_never_ships() {
        let base = Manifest::committed().unwrap_or_else(|e| panic!("{e}"));
        let mut m = base.clone();
        let i = m
            .datasets
            .iter()
            .position(|d| d.id == "bsrn")
            .unwrap_or_else(|| panic!("bsrn"));
        assert_eq!(m.datasets[i].verdict, Verdict::F);
        // Today it needs an account and the owner's word: it feeds nothing.
        assert!(!m.datasets[i].may_feed_the_defaults());
        // Settled, reachable, approved with its digest: it feeds the fit,
        // its data never enters the repository nor CI.
        let d = &mut m.datasets[i];
        d.owner = false;
        d.account = false;
        d.approved = true;
        agree(d);
        assert!(m.check().is_ok());
        let d = &m.datasets[i];
        assert!(d.may_feed_the_defaults());
        assert!(!d.may_enter_the_repository());
        assert!(!d.may_enter_ci());
        // A fitted value names its inputs, each allowed.
        let mut sources = Sources::default();
        sources
            .0
            .insert("medium.aerosol.turbidity".into(), vec!["bsrn".into()]);
        assert!(sources.check(&m).is_ok());
        assert!(sources.check(&base).is_err());
        sources.0.insert("planet.ground_albedo".into(), vec![]);
        assert!(sources.check(&m).is_err());
        let mut unknown = Sources::default();
        unknown
            .0
            .insert("planet.ground_albedo".into(), vec!["nowhere".into()]);
        assert!(unknown.check(&m).is_err());
    }

    #[test]
    fn every_quantity_rests_on_listed_sources_and_the_weak_ones_are_named() {
        let base = Manifest::committed().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(base.quantities.len(), 8);
        assert_eq!(
            base.weak_quantities(),
            ["twilight", "horizon contrast and visual range"]
        );
        let mut m = base.clone();
        m.quantities[0].reference.push("nowhere".into());
        assert!(m.check().is_err());
        let mut m = base.clone();
        m.quantities[0].reference.clear();
        assert!(m.check().is_err());
        let mut m = base.clone();
        m.datasets[0].quality.years = String::new();
        assert!(m.check().is_err());
    }

    #[test]
    fn the_owners_decisions_on_restricted_and_unlicensed_data() {
        let m = Manifest::committed().unwrap_or_else(|e| panic!("{e}"));
        let get = |id: &str| {
            m.datasets
                .iter()
                .find(|d| d.id == id)
                .unwrap_or_else(|| panic!("{id}"))
        };
        // No licence stated: the owner lets it feed the fit, never shipped.
        let unlicensed = get("analytic-sky-model-2012");
        assert_eq!(unlicensed.effective(), Verdict::F);
        assert!(!unlicensed.may_enter_the_repository() && !unlicensed.may_enter_ci());
        // Restrictive terms and an account: F, still the owner's.
        assert_eq!(get("bsrn").verdict, Verdict::F);
        assert_eq!(get("bsrn").effective(), Verdict::L);
        // No data licence, not decided: the owner's.
        assert_eq!(get("fitted-sky-model-2021").effective(), Verdict::L);
    }

    #[test]
    fn every_entry_says_when_its_terms_were_read() {
        let base = Manifest::committed().unwrap_or_else(|e| panic!("{e}"));
        let mut m = base.clone();
        m.datasets[0].terms_read = "soon".into();
        assert!(m.check().is_err());
    }

    #[test]
    fn an_undecided_dataset_without_a_data_licence_feeds_nothing() {
        let m = Manifest::committed().unwrap_or_else(|e| panic!("{e}"));
        let d = m
            .datasets
            .iter()
            .find(|d| d.id == "fitted-sky-model-2021")
            .unwrap_or_else(|| panic!("fitted-sky-model-2021"));
        assert!(!d.may_feed_the_defaults());
        assert!(matches!(d.effective(), Verdict::L | Verdict::X));
    }
}
