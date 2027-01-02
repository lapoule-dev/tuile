// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Surveys laid over the world's relief, served as one terrain.
//!
//! The world's relief covers the planet at tens of metres; a survey covers a
//! country, or part of it, at a metre or less. [`Surveyed`] serves each tile
//! from the first survey that holds it, and from the world's relief
//! everywhere else:
//!
//! - **The finest that holds the tile.** A survey is asked for a tile its
//!   `layer.json` says it has; one that answers it has none there — a hole
//!   in its samples, ground outside its coverage (a survey reader does) — hands
//!   the tile to the next survey, then to the world's relief.
//! - **Never a hole, never black.** A survey that *fails* (its service down)
//!   fails the tile rather than handing it to the world: the client keeps
//!   drawing the coarser tile it already has and asks again, and a coarse
//!   tile is never stored in the finer one's place. Deeper than both the
//!   survey and the world hold, the client cuts the deepest tile it has, as
//!   it does for any terrain.
//! - **Deeper where a survey reaches.** The `layer.json` is the world's with
//!   every survey's tiles added, level by level: the quadtree refines inside
//!   a survey's footprint down to its last level, and only there.
//!
//! What is drawn from high and far is the coarse levels; the survey's tiles
//! are asked for only where the screen-space error selects them, near the
//! eye. A survey tile beside a world tile meets it along an edge their two
//! reliefs agree on to within the survey's departure from the world's
//! model; the skirts every tile hangs cover that seam.

use std::sync::Arc;

use tuile_core::fetch::Fetched;

use crate::layer::LayerJson;
use crate::source::{TerrainSource, TerrainSourceError};
use crate::tiling::TileCoord;

/// One survey: its tiles and the `layer.json` that says where they are and
/// who it credits.
pub struct Survey {
    pub source: Arc<dyn TerrainSource>,
    pub layer: LayerJson,
}

impl Survey {
    /// Whether its `layer.json` says it has tile `coord`.
    fn has(&self, coord: TileCoord) -> bool {
        self.layer
            .available
            .get(coord.level as usize)
            .is_some_and(|ranges| ranges.iter().any(|r| r.contains(coord.x, coord.y)))
    }
}

/// Who a `layer.json` credits, where it states anybody: a blank
/// `attribution` is no credit, which is how the standard's own documents
/// spell "none".
fn credit_of(layer: &LayerJson) -> Option<Arc<str>> {
    layer
        .attribution
        .as_deref()
        .map(str::trim)
        .filter(|credit| !credit.is_empty())
        .map(Arc::from)
}

/// Surveys over the world's relief: see the module.
pub struct Surveyed {
    world: Arc<dyn TerrainSource>,
    world_credit: Option<Arc<str>>,
    surveys: Vec<Survey>,
    layer: LayerJson,
}

impl Surveyed {
    /// `surveys`, the first that holds a tile serving it, over `world`
    /// whose `layer.json` is `world_layer`.
    ///
    /// Who each credits is read off its own `layer.json`, so nothing here
    /// has to be told: see `credit_of` and [`TerrainSource::credits_for`].
    pub fn new(
        world: Arc<dyn TerrainSource>,
        world_layer: LayerJson,
        surveys: Vec<Survey>,
    ) -> Self {
        let world_credit = credit_of(&world_layer);
        let mut layer = world_layer;
        for survey in &surveys {
            let levels = survey.layer.available.len();
            if layer.available.len() < levels {
                layer.available.resize(levels, Vec::new());
            }
            for (level, ranges) in survey.layer.available.iter().enumerate() {
                layer.available[level].extend(ranges.iter().cloned());
            }
            layer.maxzoom = layer.maxzoom.max(survey.layer.maxzoom);
        }
        Self {
            world,
            world_credit,
            surveys,
            layer,
        }
    }

    /// The `layer.json` the tiles are served under: the world's, deeper
    /// where a survey reaches.
    pub fn layer(&self) -> &LayerJson {
        &self.layer
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl TerrainSource for Surveyed {
    async fn fetch_tile(&self, coord: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
        // Which source answered, by level: the one thing a tile's own level
        // does not say, and the whole question when a survey's tiles are
        // four times the geometry of the world's
        // (`tuile_core::metrics::Metrics::survey_tiles_by_level`). Counted
        // where the choice is made, not guessed from the level afterwards.
        let m = tuile_core::metrics::metrics();
        for survey in self.surveys.iter().filter(|s| s.has(coord)) {
            match survey.source.fetch_tile(coord).await {
                Ok(tile) => {
                    m.survey_tiles_by_level.inc(coord.level);
                    return Ok(tile);
                }
                Err(none) if none.is_absence() => continue,
                Err(failed) => return Err(failed),
            }
        }
        let tile = self.world.fetch_tile(coord).await;
        if tile.is_ok() {
            m.world_tiles_by_level.inc(coord.level);
        }
        tile
    }

    /// The grid under the tile: the first survey that holds it and can say,
    /// else the world's.
    ///
    /// Asked by the graphics budget before a tile lands (what it costs) and
    /// by the quadtree (what its geometric error is), so it is answered by
    /// the same rule `fetch_tile` serves by — the first survey whose
    /// `layer.json` holds the tile — and never by the world's for ground a
    /// survey covers. Without this the whole chain answered `None` for
    /// every tile of a surveyed globe: the budget counted a survey's mesh
    /// at a default grid it does not use, and the tree priced it at a grid
    /// it does not lay.
    fn vertices_per_side(&self, coord: TileCoord) -> Option<usize> {
        self.surveys
            .iter()
            .filter(|s| s.has(coord))
            .find_map(|s| s.source.vertices_per_side(coord))
            .or_else(|| self.world.vertices_per_side(coord))
    }

    /// The world's credit where any drawn tile is the world's, then each
    /// survey that holds one, in the order they are laid.
    ///
    /// By the same rule `fetch_tile` serves by — the first survey whose
    /// `layer.json` holds the tile — so what is credited is what answered,
    /// not what was chosen. A survey chosen whose footprint the camera has
    /// left holds none of the drawn tiles and is not credited; the world
    /// under it is, because it is what is being drawn there.
    ///
    /// The answer's order does not depend on `drawn`'s, which arrives as a
    /// set: the world first, then the surveys as they are laid.
    fn credits_for(&self, drawn: &[TileCoord]) -> Vec<Arc<str>> {
        let mut laid: Vec<bool> = vec![false; self.surveys.len()];
        let mut world = false;
        for &coord in drawn {
            match self.surveys.iter().position(|s| s.has(coord)) {
                Some(at) => laid[at] = true,
                None => world = true,
            }
        }
        let mut credits: Vec<Arc<str>> = Vec::new();
        let mut add = |credit: &Option<Arc<str>>| {
            if let Some(credit) = credit {
                if !credits.iter().any(|said| said == credit) {
                    credits.push(Arc::clone(credit));
                }
            }
        };
        if world {
            add(&self.world_credit);
        }
        for (_, survey) in self.surveys.iter().enumerate().filter(|(at, _)| laid[*at]) {
            add(&credit_of(&survey.layer));
        }
        credits
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heightfield::{HeightfieldSource, Heights, Outside, TileSteps};
    use crate::tiling::{GeoRect, GeographicTilingScheme};
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A flat relief at `height` over `footprint` (degrees), holed west of
    /// `hole_west_of`.
    struct Flat {
        height: f64,
        footprint: (f64, f64, f64, f64),
        hole_west_of: f64,
    }

    impl Heights for Flat {
        fn height(&self, lon: f64, _lat: f64) -> f64 {
            if lon < self.hole_west_of {
                f64::NAN
            } else {
                self.height
            }
        }

        fn footprint(&self) -> GeoRect {
            let (w, s, e, n) = self.footprint;
            GeoRect {
                west: w.to_radians(),
                south: s.to_radians(),
                east: e.to_radians(),
                north: n.to_radians(),
            }
        }
    }

    /// A relief that answers every tile it is asked for with a failure
    /// once `down` is set.
    struct MaybeDown {
        inner: HeightfieldSource<Flat>,
        down: AtomicBool,
    }

    #[async_trait::async_trait]
    impl TerrainSource for MaybeDown {
        async fn fetch_tile(
            &self,
            coord: TileCoord,
        ) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
            if self.down.load(Ordering::SeqCst) {
                return Err(TerrainSourceError::failed("the survey's service is down"));
            }
            match self.inner.relief(coord, None) {
                Some(tile) if self.inner.tile(coord).is_ok() => Ok(Fetched::undated(tile.bytes)),
                _ => Err(TerrainSourceError::no_such_tile("a hole")),
            }
        }

        fn vertices_per_side(&self, coord: TileCoord) -> Option<usize> {
            self.inner.vertices_per_side(coord)
        }
    }

    fn relief(
        height: f64,
        footprint: (f64, f64, f64, f64),
        max: u32,
        hole_west_of: f64,
    ) -> HeightfieldSource<Flat> {
        HeightfieldSource {
            simplify: crate::Simplification::default(),
            heights: Flat {
                height,
                footprint,
                hole_west_of,
            },
            max_level: max,
            tile_steps: TileSteps::uniform(4),
            outside: Outside::NoSuchTile,
            normal_reach_m: 0.0,
        }
    }

    fn world() -> HeightfieldSource<Flat> {
        relief(100.0, (-180.0, -90.0, 180.0, 90.0), 12, -999.0)
    }

    fn surveyed(hole_west_of: f64) -> (Surveyed, Arc<MaybeDown>) {
        let world = world();
        let mut world_layer = world.layer();
        world_layer.attribution = Some("\u{a9} the world".to_owned());
        let survey = Arc::new(MaybeDown {
            inner: relief(140.0, (1.0, 43.0, 2.0, 44.0), 18, hole_west_of),
            down: AtomicBool::new(false),
        });
        let mut layer = survey.inner.layer();
        layer.attribution = Some("\u{a9} a survey".to_owned());
        let stacked = Surveyed::new(
            Arc::new(world),
            world_layer,
            vec![Survey {
                source: survey.clone(),
                layer,
            }],
        );
        (stacked, survey)
    }

    fn tile_at(level: u32, lon: f64, lat: f64) -> TileCoord {
        let n = GeographicTilingScheme::default().tiles_x(level) as f64;
        TileCoord {
            level,
            x: ((lon + 180.0) / 360.0 * n) as u64,
            y: ((lat + 90.0) / 180.0 * (n / 2.0)) as u64,
        }
    }

    /// The ground a tile states, read off the foot of its header's range.
    /// Not the top of it: a cut tile's facets are laid as supporting planes
    /// and the top carries their bulge over the body, which is a figure
    /// about the globe's curvature and not about which source answered
    /// (`tests/cut_on_the_globe.rs`).
    fn height_of(tile: &Fetched<Vec<u8>>) -> f32 {
        crate::decode(&tile.value)
            .expect("a mesh")
            .header
            .min_height
    }

    fn block<T>(f: impl std::future::Future<Output = T>) -> T {
        futures_executor::block_on(f)
    }

    /// **The relief on screen is credited, and only what is on screen.**
    ///
    /// A survey's licence is owed a line while its tiles are drawn — IGN's
    /// LiDAR HD is Etalab 2.0, which requires the attribution — and the
    /// world's relief under it is owed one too, because a survey covers part
    /// of the screen and the world covers the rest. Asked of the tiles
    /// **drawn**, so a credit appears when the survey's tiles arrive and
    /// drops when the camera leaves its footprint; a survey whose tiles are
    /// not on screen is not being shown and is not credited.
    #[test]
    fn the_relief_drawn_is_what_is_credited() {
        let (stacked, _) = surveyed(-999.0);
        let credits = |drawn: &[TileCoord]| -> Vec<String> {
            stacked
                .credits_for(drawn)
                .into_iter()
                .map(|c| c.to_string())
                .collect()
        };
        assert!(
            credits(&[]).is_empty(),
            "nothing drawn, nothing to credit, and no bar"
        );
        // Over the survey's footprint at a level it reaches.
        let inside = tile_at(14, 1.44, 43.6);
        assert_eq!(
            credits(&[inside]),
            ["\u{a9} a survey"],
            "a survey's tile drawn credits the survey"
        );
        // Away from it: the world alone, and the survey's credit is gone.
        let outside = tile_at(12, 5.0, 43.6);
        assert_eq!(
            credits(&[outside]),
            ["\u{a9} the world"],
            "ground the survey does not reach credits the world alone"
        );
        // Both on screen at once, as they are along the footprint's edge:
        // the world first, then the survey, as the menu lists them.
        assert_eq!(
            credits(&[inside, outside]),
            ["\u{a9} the world", "\u{a9} a survey"],
            "both drawn, both credited, each once"
        );
        // And never twice, however many of its tiles are drawn.
        let also_inside = tile_at(14, 1.45, 43.61);
        assert_eq!(credits(&[inside, also_inside]), ["\u{a9} a survey"]);
    }

    /// **The survey where it holds the tile, the world elsewhere**, and the
    /// quadtree deeper inside the survey's footprint only.
    #[test]
    fn the_survey_serves_its_tiles_and_the_world_the_rest() {
        let (stacked, _) = surveyed(-999.0);
        let inside = block(stacked.fetch_tile(tile_at(14, 1.44, 43.6))).expect("a tile");
        assert!((height_of(&inside) - 140.0).abs() < 0.01);
        let outside = block(stacked.fetch_tile(tile_at(12, 5.0, 43.6))).expect("a tile");
        assert!((height_of(&outside) - 100.0).abs() < 0.01);
        let deep = block(stacked.fetch_tile(tile_at(17, 1.44, 43.6))).expect("a tile");
        assert!((height_of(&deep) - 140.0).abs() < 0.01);
        let layer = stacked.layer();
        assert_eq!(layer.maxzoom, 18);
        let has = |c: TileCoord| {
            layer.available[c.level as usize]
                .iter()
                .any(|r| r.contains(c.x, c.y))
        };
        assert!(has(tile_at(17, 1.44, 43.6)));
        assert!(
            !has(tile_at(17, 5.0, 43.6)),
            "no deeper tiles outside the survey"
        );
    }

    /// **A hole in the survey is the world's ground**, never black.
    #[test]
    fn a_hole_in_the_survey_is_the_worlds_ground() {
        let (stacked, _) = surveyed(1.5);
        let holed = block(stacked.fetch_tile(tile_at(12, 1.2, 43.6))).expect("the world's tile");
        assert!((height_of(&holed) - 100.0).abs() < 0.01);
    }

    /// **Which source answered is counted, by level.** A frame's geometry is
    /// read by level, and a survey's tile at a level is four times the
    /// world's at the same one: without this, nothing says which of the two
    /// a level's triangles came from.
    /// The counters are the *process's*, and the other tests of this file
    /// run beside this one: it reads only levels none of them fetches (16
    /// inside the survey, 11 and 10 outside it), so no two tests count into
    /// the same slot.
    #[test]
    fn which_source_answered_is_counted_by_level() {
        let m = tuile_core::metrics::metrics();
        let (stacked, _) = surveyed(-999.0);
        let inside = tile_at(16, 1.44, 43.6);
        let outside = tile_at(11, 5.0, 43.6);
        block(stacked.fetch_tile(inside)).expect("the survey's tile");
        block(stacked.fetch_tile(outside)).expect("the world's tile");
        assert_eq!(
            (
                m.survey_tiles_by_level.get(16),
                m.world_tiles_by_level.get(11),
                m.world_tiles_by_level.get(16),
                m.survey_tiles_by_level.get(11),
            ),
            (1, 1, 0, 0)
        );
        // A tile the survey holes is the world's, and counted as the
        // world's: the count follows the answer, never the footprint.
        let (holed, _) = surveyed(1.5);
        block(holed.fetch_tile(tile_at(10, 1.2, 43.6))).expect("the world's tile");
        assert_eq!(
            (
                m.world_tiles_by_level.get(10),
                m.survey_tiles_by_level.get(10)
            ),
            (1, 0)
        );
    }

    /// **The grid under a tile is the grid of the source that serves it.**
    ///
    /// The whole chain answered `None` before, for every tile of a surveyed
    /// globe: `Surveyed` did not forward the question, so the budget
    /// counted a survey's mesh at a default grid it does not use and the
    /// quadtree priced it at a spacing it does not lay.
    #[test]
    fn the_grid_under_a_tile_is_the_serving_sources() {
        let (stacked, _) = surveyed(-999.0);
        // Four steps a side in both fixtures, so what is proved here is
        // which source was asked, not which number came back: inside the
        // footprint the survey answers, outside it the world does, and past
        // what either serves nobody does.
        assert_eq!(stacked.vertices_per_side(tile_at(14, 1.44, 43.6)), Some(5));
        assert_eq!(stacked.vertices_per_side(tile_at(12, 5.0, 43.6)), Some(5));
        assert_eq!(
            stacked.vertices_per_side(tile_at(14, 5.0, 43.6)),
            None,
            "deeper than the world serves, and outside the survey"
        );
    }

    /// **A survey that fails fails the tile**: the client keeps the coarser
    /// tile it has and asks again; no world tile is served, nor stored, in
    /// the survey's place.
    #[test]
    fn a_failing_survey_fails_the_tile() {
        let (stacked, survey) = surveyed(-999.0);
        survey.down.store(true, Ordering::SeqCst);
        let failed = block(stacked.fetch_tile(tile_at(14, 1.44, 43.6))).expect_err("failed");
        assert!(!failed.is_absence(), "{failed}");
    }
}
