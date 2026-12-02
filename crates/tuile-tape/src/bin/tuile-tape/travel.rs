// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Writes a travelling: the camera carried in a straight line from one
//! place to another, at rest at both ends ([`tuile_tape::travel`]).
//!
//! ```text
//! cargo run -p tuile-tape --bin tuile-tape -- travel travel.mcap \
//!     <from lon,lat,height> <to lon,lat,height> <seconds> <fps> <look> \
//!     [ease-seconds | arrive:<power>] [fovy-deg] [start-utc]
//! ```
//!
//! The pace is an ease at each end, in seconds, or `arrive:<power>`: fastest
//! on the first frame, slowing all along to rest on the last
//! ([`tuile_tape::travel::Pace`]).
//!
//! Heights are metres over the WGS84 ellipsoid. The look is `ahead:<pitch>`
//! (along the travel), `heading:<heading>,<pitch>` (degrees from north
//! through east, and over the horizon) or `at:<lon>,<lat>,<height>` (a place
//! held in the middle of the picture). With a start — an ISO 8601 UTC
//! instant or Unix seconds — the tape states its frames' instants
//! ([`tuile_tape::Clock`]), a second of sky for each second of film, and
//! the film is lit by its hour.

use tuile_tape::travel::{Look, Pace, Place, Travel};
use tuile_tape::Tape;

/// Seconds to gather speed and to come to rest, unless the command line
/// says otherwise: a fifth of the travelling, at each end.
const EASE_OF_TRAVEL: f64 = 0.2;
/// The vertical field of view, degrees, unless the command line says
/// otherwise: a standard lens's.
const FOVY_DEG: f64 = 45.0;

const USAGE: &str = "usage: tuile-tape travel <path> <from lon,lat,height> <to lon,lat,height> \
                     <seconds> <fps> <look> [ease-seconds | arrive:<power>] [fovy-deg] \
                     [start-utc]";

/// `args` are the arguments after the subcommand's name.
pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let (path, travel) = parse(args)?;
    let mut tape = Tape::recording(&path)?;
    if let Some(clock) = travel.clock() {
        tape.set_clock(clock)?;
    }
    for camera in travel.cameras()? {
        tape.push(camera);
    }
    let written = tape.finish()?;
    println!(
        "{path}: {written} frames, {} s at {} fps, {:?}",
        travel.seconds, travel.fps, travel.pace
    );
    Ok(())
}

/// The tape's path and the travelling the words state.
fn parse(args: &[String]) -> Result<(String, Travel), String> {
    if args.len() > 9 {
        return Err(format!(
            "{} arguments after the subcommand, at most 9: {USAGE}",
            args.len()
        ));
    }
    let word = |n: usize| args.get(n).map(String::as_str);
    let needed = |n: usize| word(n).ok_or_else(|| USAGE.to_owned());
    let number = |n: usize, what: &str| -> Result<Option<f64>, String> {
        word(n)
            .map(|w| {
                w.parse::<f64>()
                    .map_err(|_| format!("{what} is not a number: {w}"))
            })
            .transpose()
    };
    let seconds = number(3, "the seconds")?.ok_or_else(|| USAGE.to_owned())?;
    let start_utc = match word(8) {
        Some(start) => Some(
            tuile_tape::timelapse::parse_utc(start)
                .ok_or_else(|| format!("not an instant: {start}"))?,
        ),
        None => None,
    };
    let travel = Travel {
        from: Place::parse(needed(1)?)?,
        to: Place::parse(needed(2)?)?,
        seconds,
        fps: number(4, "the frames a second")?.ok_or_else(|| USAGE.to_owned())?,
        look: Look::parse(needed(5)?)?,
        pace: match word(6).and_then(|w| w.strip_prefix("arrive:")) {
            Some(power) => Pace::Arriving {
                power: power
                    .parse()
                    .map_err(|_| format!("the arrival's power is not a number: {power}"))?,
            },
            None => Pace::Eased {
                ease_s: number(6, "the ease")?.unwrap_or(seconds * EASE_OF_TRAVEL),
            },
        },
        fovy_deg: number(7, "the field of view")?.unwrap_or(FOVY_DEG),
        start_utc,
    };
    travel.check()?;
    Ok((needed(0)?.to_owned(), travel))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    /// The words, in order; what is left out takes its default.
    #[test]
    fn a_travelling_is_read_from_its_words() {
        let (path, t) =
            parse(&words("t.mcap 1,45,300 1.01,45,200 20 30 ahead:-10")).expect("parsed");
        assert_eq!(path, "t.mcap");
        assert_eq!(t.to.height_m, 200.0);
        assert_eq!(t.pace, Pace::Eased { ease_s: 4.0 });
        assert_eq!(t.fovy_deg, FOVY_DEG);
        assert_eq!(t.start_utc, None);
        let (_, t) = parse(&words(
            "t.mcap 1,45,300 1.01,45,200 20 30 heading:90,0 2 60 2026-06-21T10:00:00Z",
        ))
        .expect("parsed");
        assert_eq!((t.pace, t.fovy_deg), (Pace::Eased { ease_s: 2.0 }, 60.0));
        assert!(t.clock().is_some());
        let (_, t) = parse(&words(
            "t.mcap 1,45,300 1.01,45,200 20 30 at:1.02,45,100 arrive:4 60",
        ))
        .expect("parsed");
        assert_eq!(t.pace, Pace::Arriving { power: 4.0 });
        for wrong in [
            "t.mcap 1,45,300 1.01,45,200 20 30 ahead:0 arrive:1",
            "t.mcap 1,45,300 1.01,45,200 20 30 ahead:0 arrive:x",
            "t.mcap 1,45,300 1.01,45,200 20",
            "t.mcap 1,45,300 1.01,45,200 20 30 sideways:3",
            "t.mcap 1,45,300 1.01,45,200 20 30 ahead:0 15",
            "t.mcap 1,45,300 1.01,45,200 20 30 ahead:0 2 60 yesterday",
            "t.mcap 1,45,300 1.01,45,200 20 30 ahead:0 2 60 2026-06-21T10:00:00Z extra",
        ] {
            assert!(parse(&words(wrong)).is_err(), "{wrong}");
        }
    }
}
