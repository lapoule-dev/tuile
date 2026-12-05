// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Writes a camera path through waypoints: the curve, the look and the
//! speed made from them ([`tuile_tape::waypoints`]).
//!
//! ```text
//! cargo run -p tuile-tape --bin tuile-tape -- path path.mcap \
//!     <seconds|natural> <fps> <fovy-deg> <start-utc|none> \
//!     <waypoint> <waypoint> [<waypoint>...]
//! ```
//!
//! A waypoint is `<lon>,<lat>,<height>:<heading>,<pitch>[:<speed>]`:
//! degrees, metres over the WGS84 ellipsoid, a heading from north through
//! east and a pitch over the horizon in degrees, a speed in metres a
//! second. The first and the last state a speed, zero for a camera at rest.
//! The speeds are all scaled by one factor so that the film lasts the
//! seconds asked for; `natural` asks for the duration at which they hold as
//! stated. The factor and the natural duration are printed. With a start —
//! an ISO 8601 UTC instant or Unix seconds — the tape states its frames'
//! instants ([`tuile_tape::Clock`]), a second of sky for each second of
//! film; `none` leaves the film unlit by any hour.

use tuile_tape::waypoints::{Length, Waypoint, WaypointPath};
use tuile_tape::Tape;

const USAGE: &str = "usage: tuile-tape path <path> <seconds|natural> <fps> <fovy-deg> \
                     <start-utc|none> <waypoint> <waypoint> [<waypoint>...]\n  \
                     a waypoint is <lon>,<lat>,<height>:<heading>,<pitch>[:<speed m/s>]";

/// `args` are the arguments after the subcommand's name.
pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let (out, path) = parse(args)?;
    let plan = path.plan()?;
    let mut tape = Tape::recording(&out)?;
    if let Some(clock) = path.clock() {
        tape.set_clock(clock)?;
    }
    for camera in plan.cameras() {
        tape.push(camera);
    }
    let written = tape.finish()?;
    println!(
        "{out}: {written} frames, {} s at {} fps over {:.2} m; natural duration {} s, \
         speeds × {}",
        plan.duration_s(),
        path.fps,
        plan.length_m(),
        plan.natural_s(),
        plan.speed_scale()
    );
    Ok(())
}

/// The tape's path and the camera path the words state.
fn parse(args: &[String]) -> Result<(String, WaypointPath), String> {
    if args.len() < 7 {
        return Err(USAGE.to_owned());
    }
    let number = |n: usize, what: &str| -> Result<f64, String> {
        args[n]
            .parse::<f64>()
            .map_err(|_| format!("{what} is not a number: {}", args[n]))
    };
    let start_utc = match args[4].as_str() {
        "none" => None,
        start => Some(
            tuile_tape::timelapse::parse_utc(start)
                .ok_or_else(|| format!("not an instant: {start}"))?,
        ),
    };
    let waypoints = args[5..]
        .iter()
        .map(|w| Waypoint::parse(w))
        .collect::<Result<Vec<_>, _>>()?;
    let path = WaypointPath {
        waypoints,
        length: Length::parse(&args[1])?,
        fps: number(2, "the frames a second")?,
        fovy_deg: number(3, "the field of view")?,
        start_utc,
    };
    path.check()?;
    Ok((args[0].clone(), path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    /// The words, in order: the length in seconds or `natural`, the start
    /// an instant or `none`, then the waypoints.
    #[test]
    fn a_path_is_read_from_its_words() {
        let (out, p) = parse(&words(
            "p.mcap natural 30 60 2026-06-21T11:56:00Z \
             1,45,300:90,0:0 1.001,45,300:90,0:5 1.002,45.001,320:120,-10:0",
        ))
        .expect("parsed");
        assert_eq!(out, "p.mcap");
        assert_eq!(p.length, Length::Natural);
        assert_eq!((p.fps, p.fovy_deg), (30.0, 60.0));
        assert!(p.clock().is_some());
        assert_eq!(p.waypoints.len(), 3);
        let (_, p) = parse(&words(
            "p.mcap 12 30 45 none 1,45,300:90,0:1 1.001,45,300:90,0:1",
        ))
        .expect("parsed");
        assert_eq!((p.length, p.start_utc), (Length::Seconds(12.0), None));
        // A height over the ground needs a ground, which this command has none of.
        let p = parse(&words(
            "p.mcap 12 30 45 none 1,45,agl=120:90,0:1 1.001,45,agl=120:90,0:1",
        ))
        .expect("parsed")
        .1;
        let refused = p.plan().err().expect("refused");
        assert!(
            refused.contains("needs a ground") && refused.contains("plan_over"),
            "{refused}"
        );
        for wrong in [
            "p.mcap 12 30 45 none 1,45,300:90,0:1",
            "p.mcap 12 30 45 yesterday 1,45,300:90,0:1 1.001,45,300:90,0:1",
            "p.mcap long 30 45 none 1,45,300:90,0:1 1.001,45,300:90,0:1",
            "p.mcap 12 30 45 none 1,45,300:90,0:1 1.001,45,300:90,0",
        ] {
            assert!(parse(&words(wrong)).is_err(), "{wrong}");
        }
    }
}
