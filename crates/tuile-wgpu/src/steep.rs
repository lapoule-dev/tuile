// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! [`SteepFaces`]: how the imagery of a steep face is read.

use crate::prepare::GROUND_PERIOD_M;

/// How the imagery draped over a steep face is read: an aerial photograph
/// sees a cliff edge on, and its few pixels over the face are stretched down
/// it into streaks. The face is read blurred, and given a grain in place of
/// the detail the blur takes.
///
/// Every number here is a matter of taste set by eye, on flyovers of an
/// alpine massif over a relief of one to four metres; the defaults are what
/// looked right there. None is measured.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SteepFaces {
    /// The slope the change starts at, degrees from level. Under it a
    /// photograph is left alone: at 65° it still has 40 % of the pixels it
    /// has over level ground. Lower, and wooded slopes and scree, which a
    /// photograph shows well, go soft.
    pub from_deg: f32,
    /// The slope the change is whole at, degrees from level: at 83° an
    /// eighth of the pixels are left, which is what `blur_levels` gives up.
    pub full_deg: f32,
    /// How many mip levels coarser a wholly steep face is read. Each level
    /// halves the detail: 3 averages eight texels across, enough for a
    /// streak to become a tone while the face keeps its own colour. 0
    /// leaves the photograph as it is.
    pub blur_levels: f32,
    /// The grain, as a share of the face's brightness each way: rock is not
    /// a smooth wash. 0.16 reads as rock; past about 0.3 it reads as noise.
    /// 0 draws none.
    pub grain: f32,
    /// The grain's two cells, metres: the blocks of a face, and what breaks
    /// them up at half the weight. As large as the features a face shows
    /// from where it is seen; much smaller than a pixel, they are not seen
    /// at all. Each is held to a divisor of [`GROUND_PERIOD_M`], so that the
    /// grain has no seam ([`Self::uniform`]).
    pub grain_cells_m: [f32; 2],
}

impl Default for SteepFaces {
    fn default() -> Self {
        Self {
            from_deg: 65.0,
            full_deg: 83.0,
            blur_levels: 3.0,
            grain: 0.16,
            grain_cells_m: [4.0, 1.0],
        }
    }
}

/// The most mip levels a face is read coarser by: a 256-texel tile has
/// eight, and is one colour past them.
const MAX_BLUR_LEVELS: f32 = 8.0;

impl SteepFaces {
    /// Every photograph read as it is, on a cliff as on the level.
    pub const OFF: Self = Self {
        from_deg: 65.0,
        full_deg: 83.0,
        blur_levels: 0.0,
        grain: 0.0,
        grain_cells_m: [4.0, 1.0],
    };

    /// Whether nothing is changed.
    pub fn is_off(&self) -> bool {
        self.blur_levels == 0.0 && self.grain == 0.0
    }

    /// These numbers, or the sentence that says which cannot be drawn.
    pub fn checked(self) -> Result<Self, String> {
        let within = |what: &str, v: f32, low: f32, high: f32| {
            if v.is_finite() && v >= low && v <= high {
                Ok(())
            } else {
                Err(format!("{what} is a number from {low} to {high}, not {v}"))
            }
        };
        within("from", self.from_deg, 0.0, 90.0)?;
        within("full", self.full_deg, 0.0, 90.0)?;
        if self.from_deg >= self.full_deg {
            return Err(format!(
                "from is a gentler slope than full, not {} and {}",
                self.from_deg, self.full_deg
            ));
        }
        within("blur", self.blur_levels, 0.0, MAX_BLUR_LEVELS)?;
        within("grain", self.grain, 0.0, 1.0)?;
        within("coarse", self.grain_cells_m[0], 0.1, GROUND_PERIOD_M as f32)?;
        within("fine", self.grain_cells_m[1], 0.1, GROUND_PERIOD_M as f32)?;
        Ok(self)
    }

    /// As the shader reads it (`view.steep` in `shader.wgsl`): the cosines
    /// of the two slopes, the blur and the grain; then how many of each
    /// cell a period holds, whole numbers.
    pub(crate) fn uniform(&self) -> [[f32; 4]; 2] {
        let cells = |size: f32| (GROUND_PERIOD_M as f32 / size).round().max(1.0);
        [
            [
                self.from_deg.to_radians().cos(),
                self.full_deg.to_radians().cos(),
                self.blur_levels,
                self.grain,
            ],
            [
                cells(self.grain_cells_m[0]),
                cells(self.grain_cells_m[1]),
                0.0,
                0.0,
            ],
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The grain's cells fill its period exactly, whatever is asked: else
    /// it would have a seam every four kilometres.
    #[test]
    fn the_grain_has_no_seam_whatever_its_cells() {
        for size in [0.1, 0.7, 1.0, 3.0, 4.0, 5.5, 4096.0] {
            let steep = SteepFaces {
                grain_cells_m: [size, size],
                ..SteepFaces::default()
            };
            let [_, cells] = steep.uniform();
            assert_eq!(cells[0], cells[0].round(), "{size}");
            assert!(cells[0] >= 1.0, "{size}");
            let drawn = GROUND_PERIOD_M as f32 / cells[0];
            assert!((drawn / size - 1.0).abs() < 0.01, "{size} drawn {drawn}");
        }
        assert_eq!(SteepFaces::default().uniform()[1][..2], [1024.0, 4096.0]);
    }

    /// The defaults can be drawn, `OFF` changes nothing, and what cannot be
    /// drawn is refused by name.
    #[test]
    fn what_cannot_be_drawn_is_refused_by_name() {
        let d = SteepFaces::default();
        assert_eq!(d.checked(), Ok(d));
        assert!(!d.is_off());
        assert!(SteepFaces::OFF.is_off());
        assert_eq!(SteepFaces::OFF.checked(), Ok(SteepFaces::OFF));
        for (what, bad) in [
            (
                "from",
                SteepFaces {
                    from_deg: 91.0,
                    ..d
                },
            ),
            (
                "from",
                SteepFaces {
                    from_deg: 83.0,
                    ..d
                },
            ),
            (
                "full",
                SteepFaces {
                    full_deg: f32::NAN,
                    ..d
                },
            ),
            (
                "blur",
                SteepFaces {
                    blur_levels: -1.0,
                    ..d
                },
            ),
            ("grain", SteepFaces { grain: 2.0, ..d }),
            (
                "fine",
                SteepFaces {
                    grain_cells_m: [4.0, 0.0],
                    ..d
                },
            ),
        ] {
            let why = bad.checked().expect_err(what);
            assert!(why.starts_with(what), "{what}: {why}");
        }
    }
}
