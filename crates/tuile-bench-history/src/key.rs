// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A run's place in the store, and which runs may be set against each other.
//!
//! The key (`docs/23-flight-bench.md` §3.2) names, in order, the **half** that
//! flew the scenario, the **relief** it flew over, the scenario, its digest,
//! the engine version and the run:
//!
//! ```text
//! runs/<half>/<relief>/<scenario>/<digest>/<engine-version>/<run-id>/session.mcap
//! ```
//!
//! This is the key the job writes (`crates/tuile-farm/src/bin/tuile-bench-job.rs`),
//! and the reading half reads what the writing half writes.
//!
//! The half and the relief lead the key rather than sit in the manifest
//! because every listing is a prefix listing: a reader that wants the LiDAR
//! runs of one scenario asks for one prefix, and never opens a run to find out
//! it flew something else.
//!
//! **Only the interactive viewer records a session.** A `session.mcap` is a
//! recording against the wall clock — when a frame was drawn, when a tile
//! arrived, when the budget decided something. The film has no wall clock: it
//! waits for every tile by design and each frame takes as long as it takes, so
//! a timeline of a film measures the machine it ran on and nothing about the
//! engine. The film is therefore not a half this server refuses to compare; it
//! is a half with nothing here to read, and [`Half::records_a_session`] is
//! what says so.

use std::fmt;

/// A run's one file, under its key (§3.2).
pub const SESSION_FILE: &str = "session.mcap";

/// The prefix every run sits under.
pub const RUNS: &str = "runs";

/// What flew the scenario.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Half {
    /// The interactive flight: the session, the budget and the fetchers a
    /// window uses, paced by the wall. This is the half that records a
    /// `session.mcap`.
    Viewer,
    /// The offline render. It records no session, by definition: see the
    /// module's documentation.
    Film,
}

impl Half {
    /// The segment it is written as in a key.
    #[must_use]
    pub fn segment(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Film => "film",
        }
    }

    /// How it is named to a reader.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Viewer => "Interactive viewer",
            Self::Film => "Film",
        }
    }

    /// Whether this half records a `session.mcap` — a recording of a session
    /// against the wall clock, which is the only thing this server reads.
    ///
    /// False for the film, which has no wall clock to record against. If the
    /// film is ever measured it will be by aggregate figures — total render
    /// time, cost per frame, tiles read, peak memory — which is a different
    /// kind of record, not a timeline.
    #[must_use]
    pub fn records_a_session(self) -> bool {
        matches!(self, Self::Viewer)
    }

    /// The half a key's segment names, or `None` for anything else.
    #[must_use]
    pub fn from_segment(s: &str) -> Option<Self> {
        match s {
            "viewer" => Some(Self::Viewer),
            "film" => Some(Self::Film),
            _ => None,
        }
    }

    /// Every half the key knows, in the order they are listed.
    pub const ALL: [Self; 2] = [Self::Viewer, Self::Film];

    /// The halves this server has anything to read for.
    pub const RECORDED: [Self; 1] = [Self::Viewer];
}

impl fmt::Display for Half {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.segment())
    }
}

/// The relief a run flew over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Relief {
    /// The world terrain, as quantized mesh.
    Ground,
    /// Survey LiDAR at its own resolution.
    Lidar,
    /// OGC 3D Tiles content.
    Tiles3d,
}

impl Relief {
    /// The segment it is written as in a key.
    #[must_use]
    pub fn segment(self) -> &'static str {
        match self {
            Self::Ground => "ground",
            Self::Lidar => "lidar",
            Self::Tiles3d => "tiles3d",
        }
    }

    /// How it is named to a reader.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Ground => "World terrain",
            Self::Lidar => "LiDAR survey",
            Self::Tiles3d => "3D Tiles",
        }
    }

    /// The relief a key's segment names, or `None` for anything else.
    #[must_use]
    pub fn from_segment(s: &str) -> Option<Self> {
        match s {
            "ground" => Some(Self::Ground),
            "lidar" => Some(Self::Lidar),
            "tiles3d" => Some(Self::Tiles3d),
            _ => None,
        }
    }

    /// Every relief, in the order they are listed.
    pub const ALL: [Self; 3] = [Self::Ground, Self::Lidar, Self::Tiles3d];
}

impl fmt::Display for Relief {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.segment())
    }
}

/// One flight, as the key names it: a half, a relief, a scenario and one
/// digest of that scenario.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FlightKey {
    pub half: Half,
    pub relief: Relief,
    pub scenario: String,
    pub digest: String,
}

impl FlightKey {
    /// A flight from its four segments, or `None` when one of them is not a
    /// segment, or names a half or a relief that does not exist.
    #[must_use]
    pub fn new(half: &str, relief: &str, scenario: &str, digest: &str) -> Option<Self> {
        if !valid_segment(scenario) || !valid_segment(digest) {
            return None;
        }
        Some(Self {
            half: Half::from_segment(half)?,
            relief: Relief::from_segment(relief)?,
            scenario: scenario.to_owned(),
            digest: digest.to_owned(),
        })
    }

    /// The four segments a link and a route carry, `runs/` left off.
    #[must_use]
    pub fn path(&self) -> String {
        format!(
            "{}/{}/{}/{}",
            self.half.segment(),
            self.relief.segment(),
            self.scenario,
            self.digest
        )
    }

    /// The flight a path of four segments names.
    #[must_use]
    pub fn parse(path: &str) -> Option<Self> {
        let rest = path
            .strip_prefix(&format!("{RUNS}/"))
            .unwrap_or(path)
            .trim_matches('/');
        let parts: Vec<&str> = rest.split('/').collect();
        let [half, relief, scenario, digest] = parts.as_slice() else {
            return None;
        };
        Self::new(half, relief, scenario, digest)
    }
}

impl fmt::Display for FlightKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.path())
    }
}

/// One engine version of one flight: the unit a comparison is made of, since a
/// figure is read over a version's repetitions and never over one run (§6).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VersionKey {
    pub flight: FlightKey,
    /// `v<workspace version>-<12 hex of the commit>`.
    pub version: String,
}

impl VersionKey {
    /// The five segments a link and a route carry, `runs/` left off.
    #[must_use]
    pub fn path(&self) -> String {
        format!("{}/{}", self.flight.path(), self.version)
    }

    /// The version a path of five segments names.
    #[must_use]
    pub fn parse(path: &str) -> Option<Self> {
        let rest = path
            .strip_prefix(&format!("{RUNS}/"))
            .unwrap_or(path)
            .trim_matches('/');
        let (flight, version) = rest.rsplit_once('/')?;
        if !valid_segment(version) {
            return None;
        }
        Some(Self {
            flight: FlightKey::parse(flight)?,
            version: version.to_owned(),
        })
    }

    /// Where this version's runs sit in the store.
    #[must_use]
    pub fn prefix(&self) -> String {
        format!("{RUNS}/{}", self.path())
    }
}

impl fmt::Display for VersionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.path())
    }
}

/// A run's key, taken apart, in the order the key writes it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RunKey {
    pub half: Half,
    pub relief: Relief,
    /// The scenario flown, by name.
    pub scenario: String,
    /// Its digest: a changed scenario is a different flight, and its runs do
    /// not compare with the old ones.
    pub digest: String,
    /// `v<workspace version>-<12 hex of the commit>`.
    pub version: String,
    /// `<start, UTC>-r<repetition>-<6 hex>`; it sorts by start.
    pub run: String,
}

/// A segment of a key: letters, digits, `.`, `_` and `-`, and never `.` or `..`.
///
/// Checked on the way in so that a request can never name another key of the
/// bucket — no scenario file, no corridor archive, no climb out of `runs/`.
#[must_use]
pub fn valid_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl RunKey {
    /// A key from its six segments, or `None` when one of them is not a
    /// segment, or names a half or a relief that does not exist.
    #[must_use]
    pub fn new(
        half: &str,
        relief: &str,
        scenario: &str,
        digest: &str,
        version: &str,
        run: &str,
    ) -> Option<Self> {
        let plain = [scenario, digest, version, run];
        if !plain.iter().all(|s| valid_segment(s)) {
            return None;
        }
        Some(Self {
            half: Half::from_segment(half)?,
            relief: Relief::from_segment(relief)?,
            scenario: scenario.to_owned(),
            digest: digest.to_owned(),
            version: version.to_owned(),
            run: run.to_owned(),
        })
    }

    /// The key a path under `runs/` names, or `None` when it is not a run's.
    ///
    /// The leading `runs/` and the trailing `session.mcap` are both optional,
    /// so a run's prefix and its file read to the same key.
    #[must_use]
    pub fn parse(path: &str) -> Option<Self> {
        let rest = path
            .strip_prefix(&format!("{RUNS}/"))
            .unwrap_or(path)
            .trim_end_matches('/');
        let rest = rest.strip_suffix(SESSION_FILE).unwrap_or(rest);
        let rest = rest.trim_end_matches('/');
        let parts: Vec<&str> = rest.split('/').collect();
        let [half, relief, scenario, digest, version, run] = parts.as_slice() else {
            return None;
        };
        Self::new(half, relief, scenario, digest, version, run)
    }

    /// The run's prefix in the store, without the file.
    #[must_use]
    pub fn prefix(&self) -> String {
        format!(
            "{RUNS}/{}/{}/{}/{}/{}/{}",
            self.half.segment(),
            self.relief.segment(),
            self.scenario,
            self.digest,
            self.version,
            self.run
        )
    }

    /// The run's one file.
    #[must_use]
    pub fn session(&self) -> String {
        format!("{}/{SESSION_FILE}", self.prefix())
    }

    /// The key without `runs/` in front: what a link carries and a route
    /// takes, so that one string names one run.
    #[must_use]
    pub fn path(&self) -> String {
        self.prefix()
            .strip_prefix(&format!("{RUNS}/"))
            .unwrap_or_default()
            .to_owned()
    }

    /// The flight this run flew.
    #[must_use]
    pub fn flight(&self) -> FlightKey {
        FlightKey {
            half: self.half,
            relief: self.relief,
            scenario: self.scenario.clone(),
            digest: self.digest.clone(),
        }
    }

    /// The engine version of this run, as a comparison's unit.
    #[must_use]
    pub fn version_key(&self) -> VersionKey {
        VersionKey {
            flight: self.flight(),
            version: self.version.clone(),
        }
    }
}

impl fmt::Display for RunKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.path())
    }
}

/// Why two runs may not be set against each other.
///
/// Each of these is a **refusal**, not a label: the pair is never served, and
/// the answer carries the reason, which is shown as it is written here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotComparable {
    /// They flew over a different relief.
    Relief { before: Relief, next: Relief },
    /// They are not the same flight at all.
    Flight,
    /// One of them is of a half that records no session, so there is no
    /// timeline of it to set beside anything.
    NoRecording { half: Half },
    /// They are the same engine version, so there is no change between them.
    SameVersion { version: String },
}

impl NotComparable {
    /// The short name of the refusal, for an answer a page reads by machine.
    #[must_use]
    pub fn id(&self) -> &'static str {
        match self {
            Self::Relief { .. } => "relief",
            Self::Flight => "flight",
            Self::NoRecording { .. } => "no_recording",
            Self::SameVersion { .. } => "same_version",
        }
    }
}

impl fmt::Display for NotComparable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Relief { before, next } => write!(
                f,
                "{} and {} runs flew over a different relief: they are not one comparison",
                before.name(),
                next.name()
            ),
            Self::Flight => f.write_str(
                "the two runs flew different scenarios, or different digests of one: \
                 a changed scenario is a different flight and its runs do not compare \
                 with the old ones",
            ),
            Self::NoRecording { half } => write!(
                f,
                "{} runs record no session: a session is a recording against the wall clock, \
                 and the film has none — it waits for every tile by design, so a timeline of \
                 one would measure the machine it ran on and not the engine. If the film is \
                 measured it will be by aggregate figures, which are not a timeline",
                half.name()
            ),
            Self::SameVersion { version } => write!(
                f,
                "both sides are {version}: a version set against itself is not a comparison. \
                 Two runs of one version differ by what the machine and the network did that \
                 minute, which is the spread the repetitions already measure — it is not a \
                 change in the engine, and differencing it would name noise as a result",
            ),
        }
    }
}

/// Whether two runs may be set against each other, and why not when they may
/// not.
///
/// This is the rule the server refuses on, not a label the page draws. What it
/// does **not** decide is whether the two read the same world or ran on the
/// same hardware: those are read from the manifests, and they put the two runs
/// side by side under a statement rather than refusing them
/// (`crate::compare`).
///
/// # Errors
/// [`NotComparable`] when either side is of a half that records no session,
/// when the two differ in relief or in the flight they flew, or when they are
/// the same version — which is not a comparison at all.
pub fn comparable_versions(before: &VersionKey, next: &VersionKey) -> Result<(), NotComparable> {
    let (a, b) = (&before.flight, &next.flight);
    for flight in [a, b] {
        if !flight.half.records_a_session() {
            return Err(NotComparable::NoRecording { half: flight.half });
        }
    }
    if a.relief != b.relief {
        return Err(NotComparable::Relief {
            before: a.relief,
            next: b.relief,
        });
    }
    if a.scenario != b.scenario || a.digest != b.digest {
        return Err(NotComparable::Flight);
    }
    if before.version == next.version {
        return Err(NotComparable::SameVersion {
            version: before.version.clone(),
        });
    }
    Ok(())
}

/// The same rule over two runs: see [`comparable_versions`], which is where it
/// is decided.
///
/// # Errors
/// [`NotComparable`], as [`comparable_versions`].
pub fn comparable(before: &RunKey, next: &RunKey) -> Result<(), NotComparable> {
    comparable_versions(&before.version_key(), &next.version_key())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(half: &str, relief: &str, version: &str) -> RunKey {
        RunKey::new(
            half,
            relief,
            "pyrenees-low-ground",
            "3615d44c0a1b2c3d",
            version,
            "20270101T120000Z-r1-abc123",
        )
        .expect("a key")
    }

    /// A version set against itself is not a comparison, and the server says
    /// so rather than drawing the same run twice.
    ///
    /// Found by somebody using the page: picking one version on both sides
    /// rendered two identical tables, headed "Before" and "New", with no word
    /// that there was nothing between them. Two identical tables are a worse
    /// answer than a refusal, because they look like a result.
    #[test]
    fn a_version_set_against_itself_is_refused_by_name() {
        let one = key("viewer", "ground", "v0.22.0-aaaaaaaaaaaa");
        let other = key("viewer", "ground", "v0.23.0-bbbbbbbbbbbb");
        assert_eq!(comparable(&one, &other), Ok(()));

        let refused = comparable(&one, &one).expect_err("a version against itself");
        assert_eq!(refused.id(), "same_version");
        let said = refused.to_string();
        assert!(
            said.contains("v0.22.0-aaaaaaaaaaaa"),
            "the refusal names the version: {said}"
        );
    }

    /// The key a finished run is actually stored under, as the job writes it
    /// (`crates/tuile-farm/src/bin/tuile-bench-job.rs`, `stored_key`, and
    /// `docs/23-flight-bench.md` §3.2): the half and the relief come first,
    /// before the scenario and its digest. The reading half reads what the
    /// writing half writes, or it lists nothing at all.
    #[test]
    fn the_reader_reads_the_key_the_job_stores_a_run_under() {
        let stored = "runs/viewer/ground/pyrenees-low-ground/4b956cc2a761cc12\
                      /v0.22.0-7a331841fb41/20270101T141621Z-r1-502bf7/session.mcap";
        let key = RunKey::parse(stored).expect("a stored run's key is a run's key");
        assert_eq!(key.session(), stored);
        assert_eq!(key.half, Half::Viewer);
        assert_eq!(key.relief, Relief::Ground);
        assert_eq!(key.scenario, "pyrenees-low-ground");
        assert_eq!(key.digest, "4b956cc2a761cc12");
        assert_eq!(key.version, "v0.22.0-7a331841fb41");
        assert_eq!(key.run, "20270101T141621Z-r1-502bf7");
    }

    #[test]
    fn a_key_is_written_and_read_back_the_same() {
        let k = key("viewer", "lidar", "v0.22.0-3615d44c0a1b");
        assert_eq!(
            k.session(),
            "runs/viewer/lidar/pyrenees-low-ground/3615d44c0a1b2c3d/v0.22.0-3615d44c0a1b/20270101T120000Z-r1-abc123/session.mcap"
        );
        assert_eq!(RunKey::parse(&k.session()), Some(k.clone()));
        assert_eq!(RunKey::parse(&k.prefix()), Some(k.clone()));
        // The link's form names the same run as the store's.
        assert_eq!(RunKey::parse(&k.path()), Some(k));
    }

    #[test]
    fn a_key_of_the_wrong_shape_is_no_key() {
        // Five segments: the key without its relief. It is not read as a run.
        assert_eq!(
            RunKey::parse("runs/viewer/soulane/3615d44c/v0.22.0/20270101T120000Z-r1-abc123"),
            None
        );
        assert_eq!(RunKey::parse("runs/viewer"), None);
    }

    /// A segment is checked on the way in, so a request can never climb out of
    /// `runs/` into the scenarios or the corridor archives.
    #[test]
    fn a_segment_never_escapes_the_prefix() {
        assert!(!valid_segment(".."));
        assert!(!valid_segment("."));
        assert!(!valid_segment("a/b"));
        assert!(!valid_segment(""));
        assert!(valid_segment("v0.22.0-3615d44c0a1b"));
        assert_eq!(
            RunKey::new("viewer", "ground", "..", "d", "v", "r"),
            None,
            "a scenario that climbs out of the prefix is no key"
        );
        assert_eq!(RunKey::parse("runs/viewer/ground/../d/v/r"), None);
    }

    #[test]
    fn a_half_or_relief_that_does_not_exist_is_no_key() {
        assert_eq!(RunKey::new("offline", "lidar", "s", "d", "v", "r"), None);
        assert_eq!(RunKey::new("viewer", "splats", "s", "d", "v", "r"), None);
    }

    /// The film records no session (the module's documentation), so there is
    /// nothing of one to set beside a viewer run. The refusal says that,
    /// rather than claiming the two figures disagree.
    #[test]
    fn a_half_that_records_no_session_has_nothing_to_compare() {
        assert!(Half::Viewer.records_a_session());
        assert!(!Half::Film.records_a_session());
        let before = key("viewer", "lidar", "v0.22.0-aaaaaaaaaaaa");
        let next = key("film", "lidar", "v0.23.0-bbbbbbbbbbbb");
        let refused = comparable(&before, &next).expect_err("refused");
        assert_eq!(
            refused,
            NotComparable::NoRecording { half: Half::Film },
            "the refusal names the half that has no recording"
        );
        assert_eq!(refused.id(), "no_recording");
        // The reason says why, not merely that: it is shown to a reader.
        assert!(
            refused.to_string().contains("waits for every tile"),
            "{refused}"
        );
    }

    #[test]
    fn two_reliefs_are_refused() {
        let before = key("viewer", "ground", "v0.22.0-aaaaaaaaaaaa");
        let next = key("viewer", "lidar", "v0.22.0-aaaaaaaaaaaa");
        let refused = comparable(&before, &next).expect_err("refused");
        assert_eq!(
            refused,
            NotComparable::Relief {
                before: Relief::Ground,
                next: Relief::Lidar
            }
        );
        assert_eq!(refused.id(), "relief");
    }

    #[test]
    fn two_versions_of_one_relief_compare() {
        let before = key("viewer", "tiles3d", "v0.22.0-aaaaaaaaaaaa");
        let next = key("viewer", "tiles3d", "v0.23.0-bbbbbbbbbbbb");
        assert_eq!(comparable(&before, &next), Ok(()));
    }

    /// A flight, a version and a run all read from the same key, each at its
    /// own depth: a link names one of the three and the server knows which.
    #[test]
    fn a_flight_a_version_and_a_run_read_from_the_same_key() {
        let run = key("viewer", "ground", "v0.22.0-3615d44c0a1b");
        assert_eq!(
            run.flight().path(),
            "viewer/ground/pyrenees-low-ground/3615d44c0a1b2c3d"
        );
        assert_eq!(
            run.version_key().path(),
            "viewer/ground/pyrenees-low-ground/3615d44c0a1b2c3d/v0.22.0-3615d44c0a1b"
        );
        assert_eq!(FlightKey::parse(&run.flight().path()), Some(run.flight()));
        assert_eq!(
            VersionKey::parse(&run.version_key().path()),
            Some(run.version_key())
        );
        assert_eq!(
            run.version_key().prefix(),
            "runs/viewer/ground/pyrenees-low-ground/3615d44c0a1b2c3d/v0.22.0-3615d44c0a1b"
        );
        // A path of the wrong depth is not read as one of the shallower ones.
        assert_eq!(FlightKey::parse(&run.path()), None);
        assert_eq!(VersionKey::parse(&run.flight().path()), None);
        assert_eq!(VersionKey::parse("viewer/ground/s/d/../v"), None);
    }

    #[test]
    fn two_flights_are_refused() {
        let before = key("viewer", "ground", "v0.22.0-aaaaaaaaaaaa");
        let mut next = before.clone();
        next.scenario = "tourmalet".to_owned();
        assert_eq!(comparable(&before, &next), Err(NotComparable::Flight));
        let mut digest = before.clone();
        digest.digest = "0000000000000000".to_owned();
        assert_eq!(comparable(&before, &digest), Err(NotComparable::Flight));
    }
}
