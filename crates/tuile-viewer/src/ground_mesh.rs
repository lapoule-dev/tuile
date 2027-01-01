// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! How far a tile's ground mesh may depart from the grid its source samples:
//! the viewer's setting over [`tuile_terrain::Simplification`].
//!
//! A source that lays a regular grid — a national survey read box by box, a
//! relief read from elevation pictures — states 152 steps a side at every
//! level it serves, which is 46 208 triangles a tile whether the ground
//! bends or not. The quadtree already knows what such a tile claims to say
//! about the ground: its geometric error. A mesh built to that error says
//! the same thing in, measured over real survey tiles, about seven times
//! fewer triangles.
//!
//! Two things are the person's to set, and they are the same two in every
//! host — this menu, the command line (`--ground-mesh`), a film's settings:
//!
//! - **the tolerance**: off, or a multiple of the tile's own error. `1`
//!   takes nothing the picture was promised; above it trades the promise
//!   for triangles, below it spends triangles on ground finer than the tile
//!   claims to state.
//! - **the pass** that fills the errors: measured against every sample
//!   (`exact`), or bounded a point at a time (`fast`) — five times quicker
//!   to build and some tens of a percent more triangles. Both keep the
//!   promise.
//!
//! The default is `exact` at the tile's own error: a triangle not drawn is
//! paid back on every frame the tile is on screen, and the pass runs once,
//! where the tile is decoded, off whatever thread draws. Nothing here is
//! per-device.
//!
//! # Why a change takes hold when the viewer next opens
//!
//! For the same reason a survey's own switch does
//! ([`crate::survey_terrain`]): the mesh is part of the terrain, the
//! terrain is read through sources built when the globe is composed, and
//! the tiles already standing were built to the tolerance that was asked
//! for then. Re-cutting them in place asks the decoded tiles to keep the
//! error table they were cut from, which they do not yet; until they do, a
//! change is recorded and takes hold with the next globe.

use tuile_terrain::{Pass, Simplification, Tolerance};

/// What the viewer says when the ground mesh is set: the globe in front of
/// the person was built to the tolerance that was asked for then.
pub(crate) const TAKES_EFFECT_NEXT_SESSION: &str =
    "the ground mesh is built from the next time this viewer opens";

/// The choices the Relief menu offers, in the order it lists them: the
/// default first, then looser ones, then the quicker pass, then off.
///
/// A short list of named rungs rather than a free number, because a menu is
/// switches; a command line and a film's settings take any multiple.
pub(crate) const OFFERED: [(&str, Simplification); 6] = [
    ("Tile's own error (exact)", at(1.0, Pass::Exact)),
    ("Twice the tile's error (exact)", at(2.0, Pass::Exact)),
    ("Four times the tile's error (exact)", at(4.0, Pass::Exact)),
    ("Tile's own error (fast)", at(1.0, Pass::Fast)),
    ("Twice the tile's error (fast)", at(2.0, Pass::Fast)),
    ("Off — the source's full grid", OFF),
];

const fn at(times: f32, pass: Pass) -> Simplification {
    Simplification {
        tolerance: Tolerance::TimesOwnError(times),
        pass,
    }
}

const OFF: Simplification = Simplification {
    tolerance: Tolerance::Off,
    pass: Pass::Exact,
};

/// `off`, `exact`, `fast`, or either pass with the multiple of the tile's
/// own error to build to: `exact:2`, `fast:0.5`. Anything else is the
/// sentence that says what it takes.
pub(crate) fn named(text: &str) -> Result<Simplification, String> {
    let text = text.trim().to_ascii_lowercase();
    let (pass, times) = match text.split_once(':') {
        Some((pass, times)) => (pass.trim(), Some(times.trim())),
        None => (text.as_str(), None),
    };
    let pass = match pass {
        "off" | "0" | "false" | "no" | "none" => return Ok(OFF),
        "exact" | "on" | "true" | "yes" => Pass::Exact,
        "fast" | "bounded" => Pass::Fast,
        _ => return Err(wanted(&text)),
    };
    let times = match times {
        None => 1.0,
        Some(times) => times.parse::<f32>().map_err(|_| wanted(&text))?,
    };
    if !times.is_finite() || times <= 0.0 || times > 64.0 {
        return Err(wanted(&text));
    }
    Ok(Simplification {
        tolerance: Tolerance::TimesOwnError(times),
        pass,
    })
}

fn wanted(text: &str) -> String {
    format!(
        "the ground mesh is \"off\", \"exact\", \"fast\", or a pass and the \
         multiple of the tile's own error to build to, as \"exact:2\" — not {text:?}"
    )
}

/// What [`named`] reads back.
pub(crate) fn name(simplify: &Simplification) -> String {
    let pass = match simplify.pass {
        Pass::Exact => "exact",
        Pass::Fast => "fast",
    };
    match simplify.tolerance {
        Tolerance::Off => "off".to_owned(),
        // The multiple is left out where it is one: "exact", not "exact:1".
        Tolerance::TimesOwnError(times) => {
            if times == 1.0 {
                pass.to_owned()
            } else {
                format!("{pass}:{times}")
            }
        }
    }
}

/// How the setting reads in a sentence to the person.
pub(crate) fn said(simplify: &Simplification) -> String {
    OFFERED
        .iter()
        .find(|(_, offered)| offered == simplify)
        .map_or_else(|| name(simplify), |(title, _)| (*title).to_owned())
}

/// The setting a session opens with: what was said for it, else what the
/// person last chose (`kept`), else each tile at its own error, measured.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn chosen(
    said: Option<Simplification>,
    kept: impl FnOnce() -> Option<Simplification>,
) -> Simplification {
    said.or_else(kept).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **The default states each tile at its own error, measured** — the
    /// same default in every host, and no per-device rung.
    #[test]
    fn the_default_is_the_tiles_own_error_measured() {
        assert_eq!(chosen(None, || None), Simplification::default());
        assert_eq!(name(&Simplification::default()), "exact");
        assert_eq!(OFFERED[0].1, Simplification::default());
        assert_eq!(
            chosen(None, || Some(OFF)),
            OFF,
            "the kept choice stands over the default"
        );
        assert_eq!(
            chosen(Some(Simplification::default()), || Some(OFF)),
            Simplification::default(),
            "what was said stands over the kept choice"
        );
    }

    /// Every choice is read back as it was written, and anything else is a
    /// sentence that says what it takes.
    #[test]
    fn a_choice_is_read_as_it_is_written() {
        for (text, back) in [
            ("off", "off"),
            (" OFF ", "off"),
            ("no", "off"),
            ("exact", "exact"),
            ("on", "exact"),
            ("exact:1", "exact"),
            ("exact:2", "exact:2"),
            ("fast", "fast"),
            ("fast:0.5", "fast:0.5"),
            ("FAST : 4 ", "fast:4"),
        ] {
            let choice = named(text).unwrap_or_else(|e| panic!("{text:?}: {e}"));
            assert_eq!(name(&choice), back, "{text:?}");
            assert_eq!(named(&name(&choice)), Ok(choice), "{text:?}");
        }
        for wrong in [
            "",
            "   ",
            "exact:0",
            "exact:-1",
            "exact:a",
            "fast:1000",
            "sharp",
        ] {
            assert!(named(wrong).is_err(), "{wrong:?}");
        }
    }

    /// **Every rung the menu offers is one the command line can name**, so
    /// a person who switched it in the menu can say the same thing to a
    /// film or a run.
    #[test]
    fn every_offered_rung_has_a_name() {
        for (title, offered) in &OFFERED {
            assert_eq!(named(&name(offered)), Ok(*offered), "{title}");
            assert_eq!(said(offered), *title);
        }
        assert_eq!(
            OFFERED.iter().filter(|(_, o)| !o.cuts()).count(),
            1,
            "one rung is off, and it is the only one"
        );
    }
}
