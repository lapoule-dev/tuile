// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A run's place in the store, and which runs may be set against each other.
//!
//! The key (`docs/23-flight-bench.md` §3.2) names, in order, the scene flown,
//! its digest, the **mode** that flew it, the **variant** it flew over, the
//! engine version and the run:
//!
//! ```text
//! runs/<scene>/<digest>/<mode>/<variant>/<version>/<run>/session.mcap
//! ```
//!
//! Mode and variant are segments of the key rather than fields of the
//! manifest because every listing is a prefix listing: a reader that wants the
//! LiDAR films of one scene asks for one prefix, and never opens a run to find
//! out it flew something else.

use std::fmt;

/// A run's one file, under its key (§3.2).
pub const SESSION_FILE: &str = "session.mcap";

/// The prefix every run sits under.
pub const RUNS: &str = "runs";

/// What flew the scene.
///
/// The two are measurements of different things and never compare: the
/// interactive viewer runs on the wall clock and waits for no tile, the film
/// waits for every tile by design.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Mode {
    /// The interactive flight: the session, the budget and the fetchers a
    /// window uses, paced by the wall.
    Viewer,
    /// The offline render: each frame waits for its tiles.
    Film,
}

impl Mode {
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

    /// The mode a key's segment names, or `None` for anything else.
    #[must_use]
    pub fn from_segment(s: &str) -> Option<Self> {
        match s {
            "viewer" => Some(Self::Viewer),
            "film" => Some(Self::Film),
            _ => None,
        }
    }

    /// Both modes, in the order they are listed.
    pub const ALL: [Self; 2] = [Self::Viewer, Self::Film];
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.segment())
    }
}

/// The relief a run flew over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Variant {
    /// The world terrain, as quantized mesh.
    Ground,
    /// Survey LiDAR at its own resolution.
    Lidar,
    /// OGC 3D Tiles content.
    Tiles3d,
}

impl Variant {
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
            Self::Lidar => "LiDAR HD",
            Self::Tiles3d => "3D Tiles",
        }
    }

    /// The variant a key's segment names, or `None` for anything else.
    #[must_use]
    pub fn from_segment(s: &str) -> Option<Self> {
        match s {
            "ground" => Some(Self::Ground),
            "lidar" => Some(Self::Lidar),
            "tiles3d" => Some(Self::Tiles3d),
            _ => None,
        }
    }

    /// Every variant, in the order they are listed.
    pub const ALL: [Self; 3] = [Self::Ground, Self::Lidar, Self::Tiles3d];
}

impl fmt::Display for Variant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.segment())
    }
}

/// A run's key, taken apart.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RunKey {
    /// The scene document flown, by name.
    pub scene: String,
    /// Its digest: a changed scene is a different flight, and its runs do not
    /// compare with the old ones.
    pub digest: String,
    pub mode: Mode,
    pub variant: Variant,
    /// `v<workspace version>-<12 hex of the commit>`.
    pub version: String,
    /// `<start, UTC>-r<repetition>-<6 hex>`; it sorts by start.
    pub run: String,
}

/// A segment of a key: letters, digits, `.`, `_` and `-`, and never `.` or `..`.
///
/// Checked on the way in so that a request can never name another key of the
/// bucket — no scene file, no corridor archive, no climb out of `runs/`.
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
    /// segment, or names a mode or a variant that does not exist.
    #[must_use]
    pub fn new(
        scene: &str,
        digest: &str,
        mode: &str,
        variant: &str,
        version: &str,
        run: &str,
    ) -> Option<Self> {
        let plain = [scene, digest, version, run];
        if !plain.iter().all(|s| valid_segment(s)) {
            return None;
        }
        Some(Self {
            scene: scene.to_owned(),
            digest: digest.to_owned(),
            mode: Mode::from_segment(mode)?,
            variant: Variant::from_segment(variant)?,
            version: version.to_owned(),
            run: run.to_owned(),
        })
    }

    /// The key a path under `runs/` names, or `None` when it is not a run's.
    #[must_use]
    pub fn parse(path: &str) -> Option<Self> {
        let rest = path
            .strip_prefix(&format!("{RUNS}/"))
            .unwrap_or(path)
            .trim_end_matches('/');
        let rest = rest.strip_suffix(SESSION_FILE).unwrap_or(rest);
        let rest = rest.trim_end_matches('/');
        let parts: Vec<&str> = rest.split('/').collect();
        let [scene, digest, mode, variant, version, run] = parts.as_slice() else {
            return None;
        };
        Self::new(scene, digest, mode, variant, version, run)
    }

    /// The run's prefix in the store, without the file.
    #[must_use]
    pub fn prefix(&self) -> String {
        format!(
            "{RUNS}/{}/{}/{}/{}/{}/{}",
            self.scene,
            self.digest,
            self.mode.segment(),
            self.variant.segment(),
            self.version,
            self.run
        )
    }

    /// The run's one file.
    #[must_use]
    pub fn session(&self) -> String {
        format!("{}/{SESSION_FILE}", self.prefix())
    }
}

/// Why two runs may not be set against each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotComparable {
    /// One is an interactive flight and the other a film.
    Mode { before: Mode, next: Mode },
    /// They flew over a different relief.
    Variant { before: Variant, next: Variant },
    /// They are not the same flight at all.
    Scene,
}

impl fmt::Display for NotComparable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mode { before, next } => write!(
                f,
                "{} and {} runs are not comparable: the interactive viewer never waits for a tile and the film waits for every one, so the same figure does not measure the same thing on both sides",
                before.name(),
                next.name()
            ),
            Self::Variant { before, next } => write!(
                f,
                "{} and {} runs flew over a different relief: they are not one comparison",
                before.name(),
                next.name()
            ),
            Self::Scene => f.write_str("the two runs flew different scenes: they are not one comparison"),
        }
    }
}

/// Whether two runs may be set against each other, and why not when they may
/// not.
///
/// This is the rule the server refuses on, not a label the page draws: a
/// film's frame time beside a viewer's does not say something weaker than a
/// fair comparison, it says something false, so the pair is never served.
///
/// # Errors
/// [`NotComparable`] when the two runs differ in mode, in variant, or in the
/// scene they flew.
pub fn comparable(before: &RunKey, next: &RunKey) -> Result<(), NotComparable> {
    if before.mode != next.mode {
        return Err(NotComparable::Mode {
            before: before.mode,
            next: next.mode,
        });
    }
    if before.variant != next.variant {
        return Err(NotComparable::Variant {
            before: before.variant,
            next: next.variant,
        });
    }
    if before.scene != next.scene || before.digest != next.digest {
        return Err(NotComparable::Scene);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(mode: &str, variant: &str, version: &str) -> RunKey {
        RunKey::new(
            "soulane",
            "3615d44c0a1b2c3d",
            mode,
            variant,
            version,
            "20270101T120000Z-r1-abc123",
        )
        .expect("a key")
    }

    #[test]
    fn a_key_is_written_and_read_back_the_same() {
        let k = key("film", "lidar", "v0.22.0-3615d44c0a1b");
        assert_eq!(
            k.session(),
            "runs/soulane/3615d44c0a1b2c3d/film/lidar/v0.22.0-3615d44c0a1b/20270101T120000Z-r1-abc123/session.mcap"
        );
        assert_eq!(RunKey::parse(&k.session()), Some(k.clone()));
        assert_eq!(RunKey::parse(&k.prefix()), Some(k));
    }

    /// The key a finished run is actually stored under, as the job writes it
    /// (`crates/tuile-farm/src/bin/tuile-bench-job.rs`, `stored_key`): the
    /// half and the relief come first, before the scenario and its digest.
    /// The reading half reads what the writing half writes, or it lists
    /// nothing at all.
    #[test]
    fn the_reader_reads_the_key_the_job_stores_a_run_under() {
        let stored = "runs/viewer/ground/pyrenees-low-ground/4b956cc2a761cc12\
                      /v0.22.0-7a331841fb41/20270101T141621Z-r1-502bf7/session.mcap";
        let key = RunKey::parse(stored).expect("a stored run's key is a run's key");
        assert_eq!(key.session(), stored);
    }

    #[test]
    fn a_key_of_the_wrong_shape_is_no_key() {
        // Five segments: the old, two-axis key. It is not read as a run.
        assert_eq!(
            RunKey::parse("runs/soulane/3615d44c/v0.22.0/20270101T120000Z-r1-abc123/session.mcap"),
            None
        );
        assert_eq!(RunKey::parse("runs/soulane"), None);
    }

    /// A segment is checked on the way in, so a request can never climb out of
    /// `runs/` into the scenes or the corridor archives.
    #[test]
    fn a_segment_never_escapes_the_prefix() {
        assert!(!valid_segment(".."));
        assert!(!valid_segment("."));
        assert!(!valid_segment("a/b"));
        assert!(!valid_segment(""));
        assert!(valid_segment("v0.22.0-3615d44c0a1b"));
        assert_eq!(RunKey::new("..", "d", "film", "lidar", "v", "r"), None);
    }

    #[test]
    fn a_mode_or_variant_that_does_not_exist_is_no_key() {
        assert_eq!(RunKey::new("s", "d", "offline", "lidar", "v", "r"), None);
        assert_eq!(RunKey::new("s", "d", "film", "splats", "v", "r"), None);
    }

    /// The refusal that stands whatever else is unfinished: a film run and a
    /// viewer run are never put side by side.
    #[test]
    fn a_film_run_and_a_viewer_run_are_refused() {
        let before = key("viewer", "lidar", "v0.22.0-aaaaaaaaaaaa");
        let next = key("film", "lidar", "v0.23.0-bbbbbbbbbbbb");
        let refused = comparable(&before, &next).expect_err("refused");
        assert_eq!(
            refused,
            NotComparable::Mode {
                before: Mode::Viewer,
                next: Mode::Film
            }
        );
        // The reason says why, not merely that: it is shown to a reader.
        assert!(refused.to_string().contains("never waits for a tile"));
    }

    #[test]
    fn two_reliefs_are_refused() {
        let before = key("film", "ground", "v0.22.0-aaaaaaaaaaaa");
        let next = key("film", "lidar", "v0.22.0-aaaaaaaaaaaa");
        assert!(matches!(
            comparable(&before, &next),
            Err(NotComparable::Variant { .. })
        ));
    }

    #[test]
    fn two_versions_of_one_mode_and_variant_compare() {
        let before = key("viewer", "tiles3d", "v0.22.0-aaaaaaaaaaaa");
        let next = key("viewer", "tiles3d", "v0.23.0-bbbbbbbbbbbb");
        assert_eq!(comparable(&before, &next), Ok(()));
    }

    #[test]
    fn two_scenes_are_refused() {
        let before = key("viewer", "ground", "v0.22.0-aaaaaaaaaaaa");
        let mut next = before.clone();
        next.scene = "pyrenees".to_owned();
        assert_eq!(comparable(&before, &next), Err(NotComparable::Scene));
    }
}
