// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What the server answers and what the page reads, written once.
//!
//! The server and the page are both Rust and both build this module, so the
//! two cannot drift: a field renamed here does not compile on one side until
//! it compiles on the other. That is the whole reason the page is not in
//! another language.
//!
//! ```text
//! GET /api/v1/flights                    Flights: what the store holds runs of
//! GET /api/v1/runs/{half}/{relief}/{scenario}/{digest}
//!                                        FlightRuns: every finished run, by version
//! GET /api/v1/compare?before=&next=      Comparison, or a Refusal with 409
//! GET /api/v1/strips/{…six segments…}    Strips: one run's per-frame rows
//! GET /healthz                           "ok"
//! ```
//!
//! `before` and `next` are **version paths** —
//! `{half}/{relief}/{scenario}/{digest}/{version}` — because a figure is read
//! over a version's repetitions and never over one run (§6). They are two
//! whole paths rather than one flight and two versions so that a reader can
//! ask for a pair the server must refuse, and be told why instead of being
//! unable to ask.
//!
//! Every answer of a **finished run** is immutable: a run is written once and
//! never overwritten (§3.2), so its key is a sufficient cache key and nothing
//! here carries a time or a version of its own.

use serde::{Deserialize, Serialize};

use crate::compare::Report;

/// The prefix every route of the API sits under.
pub const API_ROOT: &str = "/api/v1";

/// An error, as every route reports one: a readable sentence, and nothing a
/// caller has to decode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
}

/// One flight the store holds runs of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlightEntry {
    /// `viewer`; the only half that records a session (`crate::key`).
    pub half: String,
    pub relief: String,
    /// How the relief is named to a reader.
    pub relief_name: String,
    pub scenario: String,
    pub digest: String,
    /// `{half}/{relief}/{scenario}/{digest}`, the path a route takes.
    pub path: String,
}

/// What the store holds runs of, one prefix listing per level of the key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flights {
    pub flights: Vec<FlightEntry>,
}

/// One finished run of one version, as a listing shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunEntry {
    /// The run id, which sorts by start.
    pub run: String,
    /// The six segments a strips route takes.
    pub path: String,
    pub valid: bool,
    /// Why the bench refused it (§4).
    pub reasons: Vec<String>,
    /// What the bench could not judge (§4): not measured, which is not
    /// measured and right.
    pub unevaluated: Vec<String>,
    /// The adapter and the driver together (§6).
    pub gpu_class: String,
    /// The digest of the tile identities the run was answered with (§3.1).
    pub read_digest: Option<String>,
    /// Whether its session carries `/anomalies`: a run the checker has read.
    pub checked: bool,
    /// The run's five figures, in the order of [`crate::compare::FIGURES`].
    pub figures: Vec<Option<f64>>,
}

/// One engine version's finished runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VersionRuns {
    pub version: String,
    /// `{half}/{relief}/{scenario}/{digest}/{version}`, what `compare` takes.
    pub path: String,
    pub runs: Vec<RunEntry>,
}

/// Every finished run of one flight, by engine version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlightRuns {
    pub flight: FlightEntry,
    /// Versions in key order, which is the order they were released in.
    pub versions: Vec<VersionRuns>,
}

/// Why a pair is not served at all (`crate::key::NotComparable`).
///
/// This is the server's answer, with the reason written out: the page shows
/// the statement and invents nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    /// A short name, for a caller that branches on it.
    pub refused: String,
    /// Why, in words, as a reader is shown it.
    pub statement: String,
}

/// Two versions set against each other.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Comparison {
    pub flight: FlightEntry,
    pub report: Report,
}

/// One detector's per-frame rows, as columns of equal length.
///
/// Columns rather than a row per frame because the page draws a strip, which
/// is a column read from end to end, and because a run of ten thousand frames
/// costs a fifth as many bytes this way.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DetectorRows {
    /// The detector's name, one of `crate::compare::FIGURES`.
    pub id: String,
    /// The share of the aux plane flagged at each drawn frame.
    pub fraction: Vec<f64>,
    /// The detector's own unit at the worst flagged pixel, `None` where
    /// nothing is flagged (§3.7).
    pub magnitude: Vec<Option<f64>>,
    /// Separate flagged regions at that frame; on `download_delay`, how many
    /// tiles the present view wants and has not been drawn.
    pub events: Vec<u32>,
}

/// One segment of the scenario, on the tape axis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    /// `hold`, `path`, `zoom`, `orbit`, or a kind this server does not know,
    /// which it passes on by name and never refuses a run for (§3.4).
    pub kind: String,
    pub start_s: f64,
    pub end_s: f64,
}

/// One run's per-frame rows: the "where" of the question.
///
/// The frames are in drawn order and every column has one entry per drawn
/// frame. `tape_s` is the axis two runs share (§6) — never the frame number.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Strips {
    /// The six segments of the run's key.
    pub path: String,
    /// The drawn frame's ordinal, from 0.
    pub frame: Vec<u32>,
    /// The tape instant each frame drew.
    pub tape_s: Vec<f64>,
    /// Seconds since the first drawn frame, on the run's wall clock.
    pub wall_s: Vec<f64>,
    /// Each frame's wall duration, until the next drawn frame.
    pub frame_s: Vec<f64>,
    /// The five strip detectors, in the order of `crate::compare::FIGURES`.
    /// Empty when the session carries no `/anomalies`.
    pub detectors: Vec<DetectorRows>,
    /// The scenario's segments, when the session carries its flight. Empty
    /// when it does not.
    pub segments: Vec<Segment>,
    /// What this run cannot show, and why, in words. A reader is told rather
    /// than shown an empty strip that reads as "nothing wrong here".
    pub notes: Vec<String>,
}

impl Strips {
    /// How many drawn frames it covers.
    #[must_use]
    pub fn frames(&self) -> usize {
        self.frame.len()
    }

    /// One detector's rows, by name.
    #[must_use]
    pub fn detector(&self, id: &str) -> Option<&DetectorRows> {
        self.detectors.iter().find(|d| d.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The page reads exactly what the server wrote: one module, one shape.
    #[test]
    fn an_answer_is_written_and_read_back_the_same() {
        let strips = Strips {
            path: "viewer/ground/s/d/v/r".to_owned(),
            frame: vec![0, 1],
            tape_s: vec![0.0, 1.0 / 60.0],
            wall_s: vec![0.0, 0.017],
            frame_s: vec![0.017, 0.017],
            detectors: vec![DetectorRows {
                id: "holes".to_owned(),
                fraction: vec![0.0, 0.25],
                magnitude: vec![None, Some(12.0)],
                events: vec![0, 1],
            }],
            segments: vec![Segment {
                kind: "hold".to_owned(),
                start_s: 0.0,
                end_s: 3.0,
            }],
            notes: vec![],
        };
        let json = serde_json::to_string(&strips).expect("it serialises");
        let back: Strips = serde_json::from_str(&json).expect("it reads back");
        assert_eq!(back, strips);
        assert_eq!(back.frames(), 2);
        assert_eq!(back.detector("holes").map(|d| d.fraction[1]), Some(0.25));
        assert_eq!(back.detector("flicker"), None);
    }

    #[test]
    fn a_refusal_carries_its_reason_and_not_only_its_name() {
        let refusal = Refusal {
            refused: "relief".to_owned(),
            statement: "they flew over a different relief".to_owned(),
        };
        let json = serde_json::to_string(&refusal).expect("it serialises");
        assert!(json.contains("different relief"), "{json}");
    }
}

/// One row of the landing list: a run, named by where it came from and by what
/// it measured, without anybody having picked a flight first.
///
/// It carries the figures rather than a verdict about them, because the row's
/// job is to be scanned: a number, a mark and a name. What it deliberately does
/// **not** carry is the run's per-frame rows — those are a read of the
/// session's chunks, and twenty of them would make the list cost what a run
/// view costs. The row's picture is drawn from the figure it already has; the
/// frames are one click away, where they are worth their read.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct LatestRun {
    /// The run's id, which is also its instant and its order in the list.
    pub run: String,
    /// The six segments that name it.
    pub path: String,
    /// When it started, from its id, when the id carries an instant.
    pub started: Option<String>,
    /// Which flight it flew.
    pub flight: FlightEntry,
    /// Which engine version flew it.
    pub version: String,
    /// The bench's own verdict (§4).
    pub valid: bool,
    /// Why the bench refused it, when it did: the row says the reason, not
    /// just "invalid".
    pub reasons: Vec<String>,
    /// What the bench could not judge at all. Not the same state as a check
    /// that ran and failed, and the row keeps them apart.
    pub unevaluated: Vec<String>,
    /// Whether the checker has read the run. An unchecked run has no rows, and
    /// saying so is not the same as saying it was clean.
    pub checked: bool,
    /// The adapter and driver it drew through.
    pub gpu_class: String,
    /// The digest of every tile it was answered with (§3.1).
    pub read_digest: Option<String>,
    /// The five figures, in the order of [`crate::compare::FIGURES`]. A figure
    /// the run did not measure is `null`, which is not zero and is not drawn
    /// as zero.
    pub figures: Vec<Option<f64>>,
    /// Per figure, whether the bench's checker **evaluated** that detector.
    ///
    /// Not the same as whether the figure has a value, and the difference is
    /// the one a reader acts on. A detector the checker ran and which found
    /// nothing is a **result** — the ground was whole — while a detector that
    /// could not run is an **absence**: nobody looked. Today's bench writes no
    /// figure in both cases, so the figure alone cannot tell them apart, and
    /// reading a flawless run as an unchecked one is the worse of the two
    /// mistakes on a project whose first rule is that missing ground is a bug.
    ///
    /// So this is taken from the checker's own account of itself: a run it
    /// checked, with a detector it does not name under `unevaluated`, is a
    /// detector that ran.
    pub measured: Vec<bool>,
    /// How many frames it drew, when the manifest says.
    pub frames: Option<u64>,
}

/// A page of the landing list.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct LatestRuns {
    /// The runs, newest first.
    pub runs: Vec<LatestRun>,
    /// The id to ask for the next, older page with, or nothing when this is
    /// the last one. A key rather than a count, so a run written while
    /// somebody is reading never shifts the page under them.
    pub next: Option<String>,
    /// How many rows this page was allowed.
    pub bound: usize,
}

/// One access unit of a run's video: the drawn frame it is, whether a decoder
/// can start on it, and its bytes as the session stored them.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct PictureUnit {
    /// The drawn frame this unit decodes to.
    pub frame: u64,
    /// Whether a decoder can start here.
    pub key_frame: bool,
    /// The unit, base64 as the session's JSON holds it. Passed through rather
    /// than decoded and re-encoded: the page turns it into bytes once.
    pub data: String,
}

/// What a reader needs to show one frame of a run, and nothing more.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Picture {
    /// The run.
    pub path: String,
    /// The frame that was asked for.
    pub asked: u64,
    /// The frame that will come out. The same as `asked` unless the run never
    /// drew it, in which case a note says so — the answer never returns one
    /// number over a different picture.
    pub frame: u64,
    /// The codec the run was recorded with (`h264`, `av1`), from its manifest.
    pub codec: Option<String>,
    /// What a browser's decoder is configured with, from the manifest. The
    /// page asks the browser whether it can decode it; this server does not
    /// guess on the browser's behalf.
    pub codec_string: Option<String>,
    /// The units to decode, in order, from an entry point through `frame`.
    pub units: Vec<PictureUnit>,
    /// Anything a reader must know to read the picture honestly.
    pub notes: Vec<String>,
    /// How many frames the run drew.
    pub frames: u64,
}

impl Picture {
    /// What the page should say about a picture before it has drawn anything.
    ///
    /// Pure, so the sentences are tested without a browser.
    #[must_use]
    pub fn standing(&self) -> Option<String> {
        let picture = self;
        if picture.units.is_empty() {
            return Some(picture.notes.first().cloned().unwrap_or_else(|| {
                "This run kept no pictures, so there is nothing to show at this frame.".to_owned()
            }));
        }
        None
    }

    /// Whether the units handed over can decode to the frame that was asked for,
    /// judged from the answer alone.
    ///
    /// The server promises it; this checks. A promise that is never checked is a
    /// promise that quietly stops being kept.
    #[must_use]
    pub fn reaches_the_frame(&self) -> bool {
        let picture = self;
        let Some(first) = picture.units.first() else {
            return false;
        };
        let Some(last) = picture.units.last() else {
            return false;
        };
        first.key_frame && last.frame == picture.frame
    }

    /// A run that kept no pictures: a state with a sentence, not a failure and
    /// not a blank rectangle.
    #[must_use]
    pub fn without_pictures(path: String, why: &str) -> Self {
        Self {
            path,
            asked: 0,
            frame: 0,
            codec: None,
            codec_string: None,
            units: Vec::new(),
            notes: vec![why.to_owned()],
            frames: 0,
        }
    }
}
