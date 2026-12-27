// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! One terrain laid over another: a fine survey of a valley over the
//! terrain of the world.
//!
//! **The rule.** A tile the upper terrain's document lists is the upper
//! terrain's; every other is the lower one's. Nothing else decides, so a tile
//! has one surface: there is never a second one under it, coplanar or not.
//!
//! **What a tile neither has is made of** is the loader's answer, the same
//! as for one terrain: cut from the nearest tile above it that has data
//! ([`crate::upsample()`]). Beside the survey, below the lower terrain's
//! deepest level, that is the lower terrain's own ground; in a hole of the
//! survey, the survey's coarser tile or the lower terrain. Every tile of the
//! quadtree has ground, whoever has data for it.
//!
//! **Where the two meet**, two tiles state one line at two heights, as two
//! levels of one terrain do, and `tuile_core::stitch` puts them on one line.
//! It closes any step; how tall a step it has to close is the upper
//! terrain's own doing (its bake's `fill` blends it into a coarser model).
//!
//! **Both keep their own cache.** Each side is handed in with its store
//! around it ([`crate::CachedTerrain`], under its own namespace). A cache
//! around the pair would keep, under one name, tiles whose origin changes
//! with the layer chosen.

use std::sync::Arc;

use async_trait::async_trait;
use tuile_core::budget::ByLevel;
use tuile_core::fetch::Fetched;

use crate::layer::{AvailabilityRange, LayerJson};
use crate::source::{TerrainSource, TerrainSourceError};
use crate::tiling::TileCoord;

/// A terrain as a scene composes one: its document, and where its tiles
/// come from.
pub type Terrain = (LayerJson, Arc<dyn TerrainSource>);

/// Why one terrain cannot be laid over another.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OverlayError {
    /// Its document does not list its tiles, so whose a tile is could not
    /// be told before asking for it.
    #[error("the upper terrain's document does not list its tiles")]
    Unlisted,
    #[error("the {which} terrain is {what}: only quantized meshes in the geographic TMS grid")]
    AnotherGrid { which: &'static str, what: String },
}

/// The tiles of two terrains, one over the other. See the module.
pub struct OverlaidTerrain {
    upper: Terrain,
    lower: Arc<dyn TerrainSource>,
}

impl OverlaidTerrain {
    /// `upper` over `lower`, and the document of the two together, to be
    /// given to the globe with it.
    pub fn new(lower: Terrain, upper: Terrain) -> Result<(LayerJson, Self), OverlayError> {
        in_the_grid("lower", &lower.0)?;
        in_the_grid("upper", &upper.0)?;
        if upper.0.metadata_availability.is_some() || upper.0.available.iter().all(Vec::is_empty) {
            return Err(OverlayError::Unlisted);
        }
        let layer = together(&lower.0, &upper.0);
        let lower = lower.1;
        Ok((layer, Self { upper, lower }))
    }

    fn of(&self, coord: TileCoord) -> &dyn TerrainSource {
        if self.upper.0.is_available(coord) {
            self.upper.1.as_ref()
        } else {
            self.lower.as_ref()
        }
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl TerrainSource for OverlaidTerrain {
    /// The upper terrain's tile where its document lists it. Listed and not
    /// there, it is the lower one's; not *answered*, it is a failure: the
    /// lower tile in its place would be kept for the upper one's.
    async fn fetch_tile(&self, coord: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
        if !self.upper.0.is_available(coord) {
            return self.lower.fetch_tile(coord).await;
        }
        match self.upper.1.fetch_tile(coord).await {
            Err(e) if e.is_absence() => self.lower.fetch_tile(coord).await,
            answered => answered,
        }
    }

    fn holds(&self, coord: TileCoord) -> bool {
        self.of(coord).holds(coord)
    }

    fn stored(&self, out: &mut ByLevel) -> bool {
        // Both are asked, whatever the first says.
        let upper = self.upper.1.stored(out);
        self.lower.stored(out) || upper
    }
}

fn in_the_grid(which: &'static str, layer: &LayerJson) -> Result<(), OverlayError> {
    let refused = |what: &str| {
        Err(OverlayError::AnotherGrid {
            which,
            what: what.to_owned(),
        })
    };
    if !layer.is_quantized_mesh() {
        return refused(&layer.format);
    }
    match (layer.scheme.as_deref(), layer.projection.as_deref()) {
        (Some(scheme), _) if scheme != "tms" => refused(scheme),
        (_, Some(projection)) if projection != "EPSG:4326" => refused(projection),
        _ => Ok(()),
    }
}

/// The document of `upper` over `lower`: the lower one's, with the upper
/// one's tiles listed apart ([`LayerJson::overlaid`]) and both credited.
fn together(lower: &LayerJson, upper: &LayerJson) -> LayerJson {
    let attribution: Vec<&str> = [&lower.attribution, &upper.attribution]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect();
    let mut overlaid = lower.overlaid.clone();
    add(&mut overlaid, &upper.available);
    add(&mut overlaid, &upper.overlaid);
    LayerJson {
        maxzoom: lower.maxzoom.max(upper.maxzoom),
        attribution: (!attribution.is_empty()).then(|| attribution.join("; ")),
        overlaid,
        ..lower.clone()
    }
}

fn add(to: &mut Vec<Vec<AvailabilityRange>>, more: &[Vec<AvailabilityRange>]) {
    if to.len() < more.len() {
        to.resize_with(more.len(), Vec::new);
    }
    for (at_level, ranges) in to.iter_mut().zip(more) {
        at_level.extend_from_slice(ranges);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::availability::Availability;
    use crate::source::Absence;
    use futures_executor::block_on;

    /// Answers with its own name, or with a refusal.
    struct Says(Result<&'static str, Absence>);

    #[async_trait]
    impl TerrainSource for Says {
        async fn fetch_tile(&self, _: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
            match self.0 {
                Ok(name) => Ok(Fetched::undated(name.as_bytes().to_vec())),
                Err(why) => Err(TerrainSourceError("refused".into(), why)),
            }
        }
        fn holds(&self, _: TileCoord) -> bool {
            self.0.is_ok()
        }
    }

    /// A world whose tiles say what is under them, ten levels at a time, as
    /// the public ones do: its document lists the root level only.
    fn world() -> LayerJson {
        LayerJson::from_slice(
            br#"{"format":"quantized-mesh-1.0","scheme":"tms","projection":"EPSG:4326",
                 "tiles":["{z}/{x}/{y}.terrain"],"maxzoom":14,"metadataAvailability":10,
                 "extensions":["octvertexnormals","metadata"],"attribution":"the world",
                 "available":[[{"startX":0,"startY":0,"endX":1,"endY":0}]]}"#,
        )
        .expect("a layer")
    }

    /// Two tiles at 12 and all eight beneath them at 13.
    fn survey() -> LayerJson {
        let mut available = vec![Vec::new(); 14];
        available[12] = vec![range(4000, 3000, 4001, 3000)];
        available[13] = vec![range(8000, 6000, 8003, 6001)];
        LayerJson {
            available,
            maxzoom: 16,
            attribution: Some("the survey".into()),
            ..LayerJson::for_footprint(crate::GeoRect::from_degrees(0.0, 0.0, 1.0, 1.0), 0, &[])
        }
    }

    fn range(start_x: u64, start_y: u64, end_x: u64, end_y: u64) -> AvailabilityRange {
        AvailabilityRange {
            start_x,
            start_y,
            end_x,
            end_y,
        }
    }

    fn over(upper: Result<&'static str, Absence>) -> (LayerJson, OverlaidTerrain) {
        OverlaidTerrain::new(
            (world(), Arc::new(Says(Ok("lower")))),
            (survey(), Arc::new(Says(upper))),
        )
        .expect("two terrains of one grid")
    }

    const HELD: TileCoord = TileCoord {
        level: 12,
        x: 4001,
        y: 3000,
    };
    const BESIDE: TileCoord = TileCoord {
        level: 12,
        x: 4002,
        y: 3000,
    };

    fn served(terrain: &OverlaidTerrain, at: TileCoord) -> String {
        let bytes = block_on(terrain.fetch_tile(at)).expect("served").value;
        String::from_utf8(bytes).expect("a name")
    }

    #[test]
    fn a_listed_tile_is_the_upper_terrain_s_and_every_other_the_lower_s() {
        let (_, terrain) = over(Ok("upper"));
        assert_eq!(served(&terrain, HELD), "upper");
        assert_eq!(served(&terrain, BESIDE), "lower");
        assert_eq!(served(&terrain, TileCoord::new(0, 0, 0)), "lower");
        assert_eq!(served(&terrain, TileCoord::new(13, 8003, 6001)), "upper");
        assert_eq!(served(&terrain, TileCoord::new(14, 16000, 12000)), "lower");
    }

    /// A tile listed and not there is the lower terrain's; one the upper
    /// terrain could not answer for is a failure, to be asked again.
    #[test]
    fn an_absence_falls_to_the_lower_terrain_and_a_failure_stays_one() {
        let (_, absent) = over(Err(Absence::NoSuchTile));
        assert_eq!(served(&absent, HELD), "lower");
        let (_, failing) = over(Err(Absence::Failed));
        let refused = block_on(failing.fetch_tile(HELD)).expect_err("a failure");
        assert!(!refused.is_absence());
        assert_eq!(served(&failing, BESIDE), "lower");
    }

    #[test]
    fn a_tile_is_held_when_its_own_terrain_holds_it() {
        let (_, terrain) = over(Err(Absence::Failed));
        assert!(!terrain.holds(HELD));
        assert!(terrain.holds(BESIDE));
    }

    /// The upper terrain's tiles are known from the start, below the
    /// lower's deepest too; the lower's are still told by its own.
    #[test]
    fn the_upper_tiles_are_known_and_the_lower_s_still_revealed() {
        let (layer, _) = over(Ok("upper"));
        assert_eq!(layer.maxzoom, 16);
        assert_eq!(layer.attribution.as_deref(), Some("the world; the survey"));
        let known = Availability::from_layer(&layer, 2, 1);
        assert!(known.is_available(HELD) && known.revealed_by(HELD).is_none());
        // Not known yet, which is not absent: its ancestor says.
        assert!(!known.is_available(BESIDE));
        assert_eq!(
            known.revealed_by(BESIDE),
            Some(TileCoord::new(10, 1000, 750))
        );
        known.add_descendant_ranges(10, &[vec![], vec![range(4000, 3000, 4003, 3003)]]);
        assert!(known.is_available(BESIDE));
        // The document written is the document read.
        assert_eq!(
            LayerJson::from_slice(&layer.to_json()).expect("read"),
            layer
        );
    }

    #[test]
    fn what_cannot_be_laid_over_is_refused() {
        let lay = |lower: LayerJson, upper: LayerJson| {
            let source = || Arc::new(Says(Ok("a")));
            OverlaidTerrain::new((lower, source()), (upper, source())).err()
        };
        assert_eq!(lay(survey(), world()), Some(OverlayError::Unlisted));
        let empty = LayerJson {
            available: vec![vec![]],
            ..survey()
        };
        assert_eq!(lay(world(), empty), Some(OverlayError::Unlisted));
        let mercator = LayerJson {
            projection: Some("EPSG:3857".into()),
            ..survey()
        };
        assert!(matches!(
            lay(world(), mercator),
            Some(OverlayError::AnotherGrid { which: "upper", .. })
        ));
        assert_eq!(lay(world(), survey()), None);
    }

    /// Three terrains, laid one after the other: the last over the others.
    #[test]
    fn a_pair_is_a_terrain_to_lay_another_over() {
        let (layer, pair) = over(Ok("middle"));
        let mut small = survey();
        small.available[12] = vec![range(4001, 3000, 4001, 3000)];
        small.available[13].clear();
        let (all, terrain) =
            OverlaidTerrain::new((layer, Arc::new(pair)), (small, Arc::new(Says(Ok("top")))))
                .expect("lays");
        assert_eq!(served(&terrain, HELD), "top");
        assert_eq!(served(&terrain, TileCoord::new(12, 4000, 3000)), "middle");
        assert_eq!(served(&terrain, BESIDE), "lower");
        assert!(all.is_available(TileCoord::new(13, 8000, 6000)));
    }

    /// Two surveys paired, then laid over the world: the tiles of both are
    /// known, and each is its own survey's.
    #[test]
    fn a_pair_of_surveys_is_laid_over_as_one() {
        let mut beside = survey();
        beside.available[12] = vec![range(4002, 3000, 4002, 3000)];
        beside.available[13].clear();
        let surveys = OverlaidTerrain::new(
            (survey(), Arc::new(Says(Ok("one")))),
            (beside, Arc::new(Says(Ok("two")))),
        )
        .expect("lays");
        let (all, terrain) = OverlaidTerrain::new(
            (world(), Arc::new(Says(Ok("lower")))),
            (surveys.0, Arc::new(surveys.1)),
        )
        .expect("lays");
        assert!(all.is_available(HELD) && all.is_available(BESIDE));
        assert_eq!(served(&terrain, HELD), "one");
        assert_eq!(served(&terrain, BESIDE), "two");
    }
}
