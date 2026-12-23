// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The kinds of lift, by the values of the `aerialway` key, and what each
//! looks like when the document says nothing more: how tall its pylons
//! stand, how far apart its two strands run, how many ropes a strand has,
//! how much they hang.

/// A kind of aerial lift: the value of a line's `aerialway` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// `cable_car`: a reversible aerial tramway — two cabins, each on its
    /// own track of two track ropes, pulled by a haul rope.
    CableCar,
    /// `gondola`: one loop of rope, cabins clipped to it.
    Gondola,
    /// `mixed_lift`: a gondola's rope carrying cabins and chairs.
    MixedLift,
    /// `chair_lift`.
    ChairLift,
    /// `drag_lift`, `t-bar`, `j-bar`, `platter`: a loop of rope low over the
    /// snow.
    DragLift,
    /// `rope_tow`: a rope a person holds, a metre over the snow.
    RopeTow,
    /// `zip_line`: one rope, no loop.
    ZipLine,
    /// `goods`: a material ropeway.
    Goods,
}

/// How a kind is drawn when the document does not say: the defaults a line
/// starts from. Lengths in metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Build {
    /// Height of a pylon's top over its foot.
    pub pylon_height: f64,
    /// Half the width of a pylon's shaft at its foot, and at its top.
    pub pylon_foot: f64,
    pub pylon_head: f64,
    /// Distance between the two strands (the two tracks of a cable car, the
    /// two sides of a loop); 0 for one strand.
    pub strand_spacing: f64,
    /// Where each rope of a strand runs, from the strand's line: across
    /// (metres to the right looking along the line) and up.
    pub ropes: &'static [[f64; 2]],
    /// A rope's diameter.
    pub rope_diameter: f64,
    /// How far a rope hangs at the middle of a span below the straight line
    /// between its two supports, as a share of the span's horizontal length.
    pub sag: f64,
    /// A station's length along the line, width across it and height.
    pub station: [f64; 3],
    /// Height of the ropes over the ground at a station.
    pub station_rope_height: f64,
}

/// Two track ropes side by side and the haul rope under them.
const TRAMWAY_ROPES: &[[f64; 2]] = &[[-0.4, 0.0], [0.4, 0.0], [0.0, -1.2]];
const ONE_ROPE: &[[f64; 2]] = &[[0.0, 0.0]];

impl Kind {
    /// The kind a value of `aerialway` names, `None` for a value that is not
    /// a lift drawn in the air (`station`, `pylon`, `magic_carpet`, …) or
    /// that this crate does not know.
    pub fn named(value: &str) -> Option<Kind> {
        Some(match value {
            "cable_car" => Kind::CableCar,
            "gondola" => Kind::Gondola,
            "mixed_lift" => Kind::MixedLift,
            "chair_lift" => Kind::ChairLift,
            "drag_lift" | "t-bar" | "j-bar" | "platter" => Kind::DragLift,
            "rope_tow" => Kind::RopeTow,
            "zip_line" => Kind::ZipLine,
            "goods" => Kind::Goods,
            _ => return None,
        })
    }

    /// The value of `aerialway` that names it (the first, for a kind that
    /// several name).
    pub fn name(self) -> &'static str {
        match self {
            Kind::CableCar => "cable_car",
            Kind::Gondola => "gondola",
            Kind::MixedLift => "mixed_lift",
            Kind::ChairLift => "chair_lift",
            Kind::DragLift => "drag_lift",
            Kind::RopeTow => "rope_tow",
            Kind::ZipLine => "zip_line",
            Kind::Goods => "goods",
        }
    }

    /// How it is drawn when the document says nothing more.
    pub fn build(self) -> Build {
        match self {
            Kind::CableCar => Build {
                pylon_height: 30.0,
                pylon_foot: 3.0,
                pylon_head: 1.2,
                strand_spacing: 10.0,
                ropes: TRAMWAY_ROPES,
                rope_diameter: 0.06,
                sag: 0.04,
                station: [28.0, 18.0, 14.0],
                station_rope_height: 9.0,
            },
            Kind::Gondola | Kind::MixedLift => Build {
                pylon_height: 18.0,
                pylon_foot: 0.9,
                pylon_head: 0.6,
                strand_spacing: 6.0,
                ropes: ONE_ROPE,
                rope_diameter: 0.05,
                sag: 0.03,
                station: [32.0, 14.0, 9.0],
                station_rope_height: 5.0,
            },
            Kind::ChairLift => Build {
                pylon_height: 12.0,
                pylon_foot: 0.6,
                pylon_head: 0.4,
                strand_spacing: 5.0,
                ropes: ONE_ROPE,
                rope_diameter: 0.045,
                sag: 0.025,
                station: [16.0, 9.0, 6.0],
                station_rope_height: 4.0,
            },
            Kind::DragLift => Build {
                pylon_height: 8.0,
                pylon_foot: 0.35,
                pylon_head: 0.25,
                strand_spacing: 3.0,
                ropes: ONE_ROPE,
                rope_diameter: 0.03,
                sag: 0.02,
                station: [6.0, 4.0, 4.0],
                station_rope_height: 4.0,
            },
            Kind::RopeTow => Build {
                pylon_height: 1.5,
                pylon_foot: 0.15,
                pylon_head: 0.1,
                strand_spacing: 1.5,
                ropes: ONE_ROPE,
                rope_diameter: 0.02,
                sag: 0.01,
                station: [3.0, 2.0, 2.0],
                station_rope_height: 1.0,
            },
            Kind::ZipLine => Build {
                pylon_height: 10.0,
                pylon_foot: 0.4,
                pylon_head: 0.3,
                strand_spacing: 0.0,
                ropes: ONE_ROPE,
                rope_diameter: 0.02,
                sag: 0.03,
                station: [4.0, 4.0, 5.0],
                station_rope_height: 4.0,
            },
            Kind::Goods => Build {
                pylon_height: 10.0,
                pylon_foot: 0.4,
                pylon_head: 0.3,
                strand_spacing: 3.0,
                ropes: ONE_ROPE,
                rope_diameter: 0.03,
                sag: 0.03,
                station: [6.0, 5.0, 5.0],
                station_rope_height: 3.0,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_is_named_back_by_its_own_name() {
        for kind in [
            Kind::CableCar,
            Kind::Gondola,
            Kind::MixedLift,
            Kind::ChairLift,
            Kind::DragLift,
            Kind::RopeTow,
            Kind::ZipLine,
            Kind::Goods,
        ] {
            assert_eq!(Kind::named(kind.name()), Some(kind));
        }
    }

    #[test]
    fn what_is_not_a_lift_in_the_air_is_not_a_kind() {
        for value in ["station", "pylon", "magic_carpet", "yes", "", "Gondola"] {
            assert_eq!(Kind::named(value), None, "{value}");
        }
        assert_eq!(Kind::named("t-bar"), Some(Kind::DragLift));
        assert_eq!(Kind::named("platter"), Some(Kind::DragLift));
    }

    #[test]
    fn a_cable_car_has_two_tracks_of_three_ropes_and_a_gondola_one_rope_a_side() {
        let tram = Kind::CableCar.build();
        assert_eq!(tram.ropes.len(), 3);
        assert!(tram.strand_spacing > 0.0);
        let gondola = Kind::Gondola.build();
        assert_eq!(gondola.ropes.len(), 1);
        assert!(gondola.strand_spacing > 0.0);
        assert_eq!(Kind::ZipLine.build().strand_spacing, 0.0);
    }

    #[test]
    fn the_ropes_hang_by_a_small_share_of_the_span() {
        for kind in [
            Kind::CableCar,
            Kind::Gondola,
            Kind::ChairLift,
            Kind::DragLift,
        ] {
            let sag = kind.build().sag;
            assert!(sag > 0.0 && sag <= crate::catenary::MOST_SAG, "{kind:?}");
        }
    }
}
