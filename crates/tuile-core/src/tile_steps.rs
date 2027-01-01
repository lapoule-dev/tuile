// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! How many steps a relief source's terrain tiles take along a side.
//!
//! A reader that makes its tiles from a grid of heights (an elevation
//! image, a survey's float grid, a model on disk) lays a regular grid of
//! `steps + 1` vertices along each side of every tile. A source declares
//! its steps once, by level or level range, in its declaration (the
//! catalogue entry's `tile_steps`, a bake's layer description); where it
//! says nothing, [`DEFAULT_TILE_STEPS`] applies.
//!
//! A tile served as a quantized mesh by a server has its own vertices and is
//! never resampled: the declaration is for the readers that build meshes
//! from height grids, and only for them.
//!
//! **One count per level.** Every tile of a level has the same steps: two
//! neighbours of one source then put their vertices at the same places
//! along their shared edge, and nothing has to join them. Between levels,
//! and between sources, the edges are put on one line where tiles are drawn
//! ([`crate::stitch`]), whatever their counts.
//!
//! **No vertex finer than a sample.** A survey states its sample spacing
//! (`sample_spacing_m`): at a level whose tile is `W` metres from south to
//! north, the steps are `min(declared, ⌊W / spacing⌋)`, and at least one.
//! Deeper than where that bites, a tile carries no detail its parent did not
//! and costs vertices for nothing. `W` is the tile's extent along a
//! meridian, the same at every latitude: the steps are a function of the
//! level alone, as they must be for neighbours to agree. Along a parallel a
//! tile shrinks with the cosine of the latitude, so there vertices may come
//! closer than samples, by that cosine at most.
//!
//! ```toml
//! tile_steps = 128                                  # every level
//! tile_steps = { steps = 152, sample_spacing_m = 0.5 }
//! tile_steps = { steps = 76, levels = [{ from = 15, to = 18, steps = 128 }] }
//! ```

use serde::{Deserialize, Serialize};

use crate::geo::WGS84_A;

/// Steps along a tile's side where a source says nothing: 77 vertices, about
/// 8 m apart in a level-15 tile.
pub const DEFAULT_TILE_STEPS: u32 = 76;

/// The most steps a declaration may give a tile's side.
///
/// At 256 a tile holds 257² = 66,049 vertices, past the 65,536 a quantized
/// mesh numbers in 16 bits: its indices are written in 32 (the format's own
/// rule, which the quantized-mesh encoder and decoder follow). Its mesh
/// weighs about 7 MB in the graphics budget ([`grid_mesh_cost`]), ten times
/// a tile of the default; past that, a level further down at
/// the same density is the cheaper way to more detail, for it is loaded
/// only where it is looked at.
pub const MAX_TILE_STEPS: u32 = 256;

/// One level range's steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LevelSteps {
    /// Its first level.
    pub from: u32,
    /// Its last level, included.
    pub to: u32,
    /// The steps along a tile's side at those levels.
    pub steps: u32,
}

/// A source's steps along a terrain tile's side, by level: see the module.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Written", into = "Table")]
pub struct TileSteps {
    steps: u32,
    levels: Vec<LevelSteps>,
    sample_spacing_m: Option<f64>,
}

impl Default for TileSteps {
    fn default() -> Self {
        Self::uniform(DEFAULT_TILE_STEPS)
    }
}

impl TileSteps {
    /// `steps` at every level, held to `1..=MAX_TILE_STEPS`.
    pub fn uniform(steps: u32) -> Self {
        Self {
            steps: steps.clamp(1, MAX_TILE_STEPS),
            levels: Vec::new(),
            sample_spacing_m: None,
        }
    }

    /// `steps` at every level no range names, `levels` at theirs, no
    /// vertex finer than `sample_spacing_m` when given. Refused, in words,
    /// where the numbers make no tile: steps outside `1..=MAX_TILE_STEPS`,
    /// a range ending before it starts or overlapping another, a spacing
    /// that is not a positive distance.
    pub fn new(
        steps: u32,
        mut levels: Vec<LevelSteps>,
        sample_spacing_m: Option<f64>,
    ) -> Result<Self, String> {
        let within = |s: u32| (1..=MAX_TILE_STEPS).contains(&s);
        if !within(steps) {
            return Err(format!("steps are 1 to {MAX_TILE_STEPS}, not {steps}"));
        }
        levels.sort_by_key(|r| r.from);
        for r in &levels {
            if r.from > r.to {
                return Err(format!("levels {} to {} are none", r.from, r.to));
            }
            if !within(r.steps) {
                return Err(format!(
                    "levels {} to {}: steps are 1 to {MAX_TILE_STEPS}, not {}",
                    r.from, r.to, r.steps
                ));
            }
        }
        if let Some(pair) = levels.windows(2).find(|p| p[1].from <= p[0].to) {
            return Err(format!(
                "levels {} to {} and {} to {} overlap",
                pair[0].from, pair[0].to, pair[1].from, pair[1].to
            ));
        }
        if let Some(s) = sample_spacing_m {
            if !(s.is_finite() && s > 0.0) {
                return Err(format!("sample_spacing_m is a distance, not {s}"));
            }
        }
        Ok(Self {
            steps,
            levels,
            sample_spacing_m,
        })
    }

    /// The steps declared for `level`, before the sample spacing trims them.
    pub fn declared(&self, level: u32) -> u32 {
        self.levels
            .iter()
            .find(|r| (r.from..=r.to).contains(&level))
            .map_or(self.steps, |r| r.steps)
    }

    /// The steps along a side of a tile at `level`: the declared ones, no
    /// more than the samples across the tile when a spacing is given, and at
    /// least one.
    pub fn at(&self, level: u32) -> u32 {
        let declared = self.declared(level);
        match self.sample_spacing_m {
            Some(spacing) => declared.min(samples_across(level, spacing)).max(1),
            None => declared,
        }
    }

    /// The vertices along a side of a tile at `level`: [`Self::at`] plus one.
    pub fn vertices_per_side(&self, level: u32) -> usize {
        self.at(level) as usize + 1
    }

    /// The survey's sample spacing, metres, if declared.
    pub fn sample_spacing_m(&self) -> Option<f64> {
        self.sample_spacing_m
    }

    /// The samples along a side of a tile at `level` that the source's data
    /// holds, where it says how finely it is sampled: `None` where it says
    /// nothing, and then its declaration is all that is known of it.
    ///
    /// This is what a reader may ask for and no more — a declaration of
    /// 152 steps with 0.5 m samples holds thousands across a tile at
    /// level 13, and twenty across one at level 21.
    pub fn samples_held(&self, level: u32) -> Option<u32> {
        self.sample_spacing_m
            .map(|spacing| samples_across(level, spacing))
    }

    /// The geometric error (metres) of a tile at `level` built on this
    /// declaration: [`grid_geometric_error`] of the steps it gives there.
    pub fn geometric_error(&self, level: u32) -> f64 {
        grid_geometric_error(level, self.at(level))
    }
}

/// What a tile whose mesh is a grid of `vertices_per_side²` vertices costs a
/// consumer, by the budget's shared estimator: its surface and a skirt along
/// each side, interleaved at [`VERTEX_STRIDE`], with the CPU copy a ground
/// tile is kept with for stitching ([`DecodedTileContent::cost`]). What the
/// budget counts a tile at before it lands, when its source declares its
/// grid; once it lands, the mesh's own count.
///
/// A skirt is counted whether or not the consumer hangs one: before it
/// lands, a tile is counted at no less than it may cost.
///
/// [`VERTEX_STRIDE`]: crate::content::VERTEX_STRIDE
/// [`DecodedTileContent::cost`]: crate::content::DecodedTileContent::cost
pub fn grid_mesh_cost(vertices_per_side: u64) -> crate::budget::cost::Cost {
    let n = vertices_per_side.max(2);
    let steps = n - 1;
    let vertices = n * n + 4 * n;
    let indices = 6 * steps * steps + 4 * 6 * steps;
    crate::budget::cost::mesh_cost(vertices, crate::content::VERTEX_STRIDE, indices, true)
}

/// A tile's extent along a meridian at `level` of the geographic tiling
/// (two root tiles, each 180° a side), metres.
pub fn tile_side_m(level: u32) -> f64 {
    std::f64::consts::PI * WGS84_A / 2f64.powi(level.min(62) as i32)
}

/// The geometric error (metres) of a tile at `level` whose grid takes
/// `steps` along its side: a quarter of the distance between two of its
/// vertices.
///
/// **A quarter of the spacing** is the convention every quantized-mesh
/// terrain is authored under, and the quantity it stands for is real: a grid
/// of samples cannot show relief shorter than its own spacing, and what it
/// misses between two samples is about a quarter of that distance on the
/// terrain it was measured over.
///
/// The one thing the convention usually leaves out is the grid. A level's
/// error is written as if every tile took 64 steps a side — the 65 × 65
/// heightmap the format grew up with — so two sources laying 76 and 152
/// steps at one level are priced alike, and the denser of the two is
/// refined as though it were the sparser. It is not: 152 steps at a level
/// put a vertex exactly where 76 steps one level deeper would, so a tile of
/// it already carries the detail the level below would have been asked for.
/// Hence the steps, by level, from the source's own declaration
/// ([`TileSteps::at`]).
pub fn grid_geometric_error(level: u32, steps: u32) -> f64 {
    0.25 * tile_side_m(level) / f64::from(steps.max(1))
}

/// The samples `spacing` metres apart across a tile at `level`, rounded
/// down.
fn samples_across(level: u32, spacing: f64) -> u32 {
    let across = (tile_side_m(level) / spacing).floor();
    if across >= f64::from(u32::MAX) {
        u32::MAX
    } else {
        across as u32
    }
}

/// A declaration as written: a number for every level, or a table.
#[derive(Deserialize)]
#[serde(untagged)]
enum Written {
    Uniform(u32),
    Table(Table),
}

/// The table form, and the canonical form a declaration is written back in.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    #[serde(default)]
    steps: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    levels: Vec<LevelSteps>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sample_spacing_m: Option<f64>,
}

impl TryFrom<Written> for TileSteps {
    type Error = String;

    fn try_from(w: Written) -> Result<Self, String> {
        match w {
            Written::Uniform(steps) => TileSteps::new(steps, Vec::new(), None),
            Written::Table(t) => TileSteps::new(
                t.steps.unwrap_or(DEFAULT_TILE_STEPS),
                t.levels,
                t.sample_spacing_m,
            ),
        }
    }
}

impl From<TileSteps> for Table {
    fn from(s: TileSteps) -> Self {
        Table {
            steps: Some(s.steps),
            levels: s.levels,
            sample_spacing_m: s.sample_spacing_m,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(json: &str) -> Result<TileSteps, String> {
        serde_json::from_str(json).map_err(|e| e.to_string())
    }

    #[test]
    fn unstated_is_todays_grid() {
        let s = TileSteps::default();
        for level in 0..30 {
            assert_eq!(s.at(level), 76);
            assert_eq!(s.vertices_per_side(level), 77);
        }
    }

    #[test]
    fn a_range_has_its_steps_and_the_rest_the_default() {
        let s = read(r#"{"steps": 64, "levels": [{"from": 15, "to": 17, "steps": 128}]}"#)
            .expect("a declaration");
        assert_eq!(s.at(14), 64);
        assert_eq!(s.at(15), 128);
        assert_eq!(s.at(17), 128);
        assert_eq!(s.at(18), 64);
        assert_eq!(read("100").expect("a number").at(3), 100);
        let table = read(r#"{"levels": [{"from": 2, "to": 2, "steps": 9}]}"#).unwrap();
        assert_eq!((table.at(1), table.at(2)), (76, 9));
    }

    /// At 0.5 m a sample, a level-18 tile (76 m) holds 152 samples and a
    /// level-20 one 38: the steps follow the samples down, never finer.
    #[test]
    fn no_vertex_is_finer_than_a_sample() {
        let s = read(r#"{"steps": 152, "sample_spacing_m": 0.5}"#).unwrap();
        assert_eq!(s.at(12), 152);
        assert_eq!(s.at(18), 152);
        assert_eq!(s.at(19), 76);
        assert_eq!(s.at(20), 38);
        assert_eq!(s.at(40), 1, "at least one step");
        for level in 0..30 {
            let spacing = tile_side_m(level) / f64::from(s.at(level));
            assert!(spacing >= 0.5 || s.at(level) == 1, "{level}: {spacing}");
        }
        // About 10 m a sample: at level 17 (153 m) fourteen steps.
        let coarse = read(r#"{"sample_spacing_m": 10.3}"#).unwrap();
        assert_eq!(coarse.at(14), 76);
        assert_eq!(coarse.at(17), 14);
    }

    #[test]
    fn numbers_no_tile_is_made_with_are_refused() {
        for bad in [
            "0",
            "257",
            r#"{"steps": 0}"#,
            r#"{"levels": [{"from": 5, "to": 4, "steps": 9}]}"#,
            r#"{"levels": [{"from": 1, "to": 5, "steps": 9}, {"from": 5, "to": 6, "steps": 9}]}"#,
            r#"{"levels": [{"from": 1, "to": 5, "steps": 300}]}"#,
            r#"{"sample_spacing_m": 0.0}"#,
            r#"{"sample_spacing_m": -1.0}"#,
            r#"{"step": 9}"#,
        ] {
            assert!(read(bad).is_err(), "{bad} was read");
        }
        assert_eq!(read("256").unwrap().at(0), MAX_TILE_STEPS);
    }

    /// A denser grid costs more: a 153-vertex side (152 steps) about four
    /// times the default's, a 257-vertex side about ten times; a grid's
    /// mesh costs at least what the decoded grid itself does.
    #[test]
    fn a_denser_grid_costs_more() {
        let at = |n: u64| grid_mesh_cost(n).gpu.0;
        let default = at(77);
        assert!(
            at(153) > 3 * default && at(153) < 5 * default,
            "{}",
            at(153)
        );
        assert!(
            at(257) > 9 * default && at(257) < 12 * default,
            "{}",
            at(257)
        );
        let surface = crate::budget::cost::mesh_cost(
            77 * 77,
            crate::content::VERTEX_STRIDE,
            76 * 76 * 6,
            true,
        );
        assert!(default >= surface.gpu.0);
    }

    /// A tile's error is a quarter of its own vertex spacing, so a level's
    /// error is a function of the grid and not of the level alone: 152 steps
    /// at a level are the same spacing — and the same error — as 76 steps
    /// one level deeper, which is why refining the denser of the two buys
    /// detail it already has.
    #[test]
    fn the_error_follows_the_grid_and_not_the_level_alone() {
        for level in 0..24 {
            assert!(
                (grid_geometric_error(level, 152) - grid_geometric_error(level + 1, 76)).abs()
                    < 1e-12
            );
            // A quarter of the spacing, which is what the convention says.
            let spacing = tile_side_m(level) / 152.0;
            assert!((grid_geometric_error(level, 152) - spacing / 4.0).abs() < 1e-12);
            // Twice the steps, half the error.
            assert!(
                (grid_geometric_error(level, 76) / grid_geometric_error(level, 152) - 2.0).abs()
                    < 1e-9
            );
        }
        // Nought steps make no tile; it is priced as one step rather than
        // as an infinity.
        assert_eq!(
            grid_geometric_error(3, 0),
            grid_geometric_error(3, 1),
            "no tile has nought steps"
        );
        // And through a declaration: the sample spacing trims the steps
        // past level 18, so the error stops shrinking there.
        let survey = read(r#"{"steps": 152, "sample_spacing_m": 0.5}"#).unwrap();
        assert!((survey.geometric_error(18) - grid_geometric_error(18, 152)).abs() < 1e-12);
        assert!((survey.geometric_error(19) - survey.geometric_error(18)).abs() < 1e-12);
    }

    #[test]
    fn a_declaration_writes_back_as_it_reads() {
        let s = read(r#"{"steps": 64, "levels": [{"from": 15, "to": 17, "steps": 128}], "sample_spacing_m": 1.0}"#)
            .unwrap();
        let again: TileSteps = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        assert_eq!(again, s);
    }
}
