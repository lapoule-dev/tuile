// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A fine survey over a coarse world, through the loader every mode draws
//! with: the ground is there on both sides of the survey's border at every
//! level, and closed along it.
//!
//! Not covered: a picture. What is judged is the geometry a renderer is
//! handed, stitched as a renderer stitches it.

#[path = "../../tuile-terrain/tests/support/mod.rs"]
mod support;

use std::sync::Arc;

use support::{along, meeting, relief, stitched, tile_at, LAT, LON};
use tuile_core::fetch::Fetched;
use tuile_core::geo::ecef_to_geodetic;
use tuile_core::raster::{ImageryCoord, ImageryProvider, RasterError, TilingScheme};
use tuile_core::seam::{seam, Side};
use tuile_core::source::{Loaded, TileId, TileLoader};
use tuile_core::DecodedTileContent;
use tuile_planetary::{globe, GlobeOptions};
use tuile_terrain::{
    AvailabilityRange, GeoRect, GeographicTilingScheme, HeightfieldSource, Heights, LayerJson,
    OverlaidTerrain, TerrainSource, TileCoord,
};

/// The world's deepest level, the survey's shallowest and deepest.
const WORLD: u32 = 13;
const FIRST: u32 = 14;
const SURVEY: u32 = 16;
/// How far over the world the survey says the same ground is, metres.
const APART: f64 = 9.0;

/// No picture anywhere: the ground alone is judged.
struct NoPicture;

#[async_trait::async_trait]
impl ImageryProvider for NoPicture {
    fn tiling_scheme(&self) -> TilingScheme {
        TilingScheme::web_mercator()
    }
    async fn fetch_tile_bytes(
        &self,
        coord: ImageryCoord,
    ) -> Result<Fetched<bytes::Bytes>, RasterError> {
        Err(RasterError::Provider(format!("{coord:?}")))
    }
}

/// The made-up relief, raised, over a rectangle.
struct Ground {
    over: GeoRect,
    raised: f64,
}

impl Heights for Ground {
    fn height(&self, lon: f64, lat: f64) -> f64 {
        relief(lon.to_radians(), lat.to_radians()) + self.raised
    }
    fn footprint(&self) -> GeoRect {
        self.over
    }
}

/// The survey's one tile at its shallowest level, and the world's beside it.
fn border() -> (TileCoord, TileCoord) {
    let survey = tile_at(FIRST, LON, LAT);
    (TileCoord::new(FIRST, survey.x - 1, survey.y), survey)
}

/// `holed`: a tile the survey does not have.
fn loader(holed: Option<TileCoord>) -> Arc<dyn TileLoader> {
    let scheme = GeographicTilingScheme::default();
    let around = GeoRect::from_degrees(-4.0, 51.0, -1.0, 54.0);
    let world = Ground {
        over: around,
        raised: 0.0,
    };
    let within = scheme.tile_rect(border().1);
    let survey = Ground {
        over: within,
        raised: APART,
    };
    let mut document = LayerJson::for_footprint(within, SURVEY, &["octvertexnormals"]);
    for (level, ranges) in document.available.iter_mut().enumerate() {
        ranges.clear();
        if level as u32 >= FIRST {
            ranges.extend(AvailabilityRange::within(within, level as u32));
        }
    }
    if let Some(hole) = holed {
        // The hole's row, and the others: the test's hole is in a corner.
        let ranges = &mut document.available[hole.level as usize];
        let all = ranges[0];
        assert_eq!((hole.x, hole.y), (all.start_x, all.start_y));
        *ranges = vec![
            AvailabilityRange {
                start_x: all.start_x + 1,
                end_y: all.start_y,
                ..all
            },
            AvailabilityRange {
                start_y: all.start_y + 1,
                ..all
            },
        ];
    }
    let source = |ground, level, vertices| -> Arc<dyn TerrainSource> {
        Arc::new(HeightfieldSource {
            vertices_per_side: vertices,
            ..HeightfieldSource::new(ground, level)
        })
    };
    let (layer, terrain) = OverlaidTerrain::new(
        (
            LayerJson::for_footprint(around, WORLD, &["octvertexnormals"]),
            source(world, WORLD, 33),
        ),
        (document, source(survey, SURVEY, 39)),
    )
    .expect("lays");
    let options = GlobeOptions {
        no_imagery: true,
        ..GlobeOptions::default()
    };
    globe(terrain, NoPicture, layer, options).1
}

#[allow(
    clippy::panic,
    reason = "test helper: a tile that expands fails the test"
)]
fn loaded(
    loader: &Arc<dyn TileLoader>,
    tiles: &[TileCoord],
) -> Vec<(TileCoord, DecodedTileContent)> {
    let one = |t: &TileCoord| {
        let id = TileId::from_terrain(t.level, t.x, t.y);
        match futures_executor::block_on(loader.load(id)).expect("loads") {
            Loaded::Content(content) => (*t, content),
            Loaded::Expanded => panic!("terrain loads as content"),
        }
    };
    tiles.iter().map(one).collect()
}

/// The tallest step a ray passes through between the two sides, metres.
fn open(west: &[(TileCoord, DecodedTileContent)], east: &[(TileCoord, DecodedTileContent)]) -> f64 {
    let mut open = 0.0f64;
    for w in west {
        for e in east {
            if let Some((a, b)) = meeting((w.0, &w.1), (e.0, &e.1)) {
                open = open.max(seam(a, b, 48).open);
            }
        }
    }
    open
}

/// What the stitch leaves, metres: it takes two vertices nearer than a
/// hundred-thousandth of a side for one, 2.4 cm along a level-14 tile, and on
/// a 45-degree slope that is as much in height. Measured here: 4.6 mm. A
/// level-14 tile is drawn from kilometres away, where that is a hundredth of
/// a pixel.
const STITCHED: f64 = 0.024;

/// Whatever level each side is drawn at, down past the deepest tile either
/// terrain has.
#[test]
fn the_border_is_closed_at_every_pair_of_levels() {
    let loader = loader(None);
    let (world, survey) = border();
    for (outside, inside) in [(14, 14), (14, 17), (17, 14), (16, 16), (18, 18), (15, 18)] {
        let west = loaded(&loader, &along(world, outside, Side::East));
        let east = loaded(&loader, &along(survey, inside, Side::West));
        let before = open(&west, &east);
        assert!(
            before > 0.8 * APART,
            "{outside}/{inside}: only {before} m to close"
        );
        let all: Vec<_> = west.iter().chain(&east).cloned().collect();
        let drawn = stitched(&all);
        let (west, east) = drawn.split_at(west.len());
        let left = open(west, east);
        println!(
            "level {outside} of the world, {inside} of the survey: {before:.2} m, then {left:.4}"
        );
        assert!(left < STITCHED, "{outside}/{inside}: {left} m left open");
    }
}

/// How far a loaded tile's ground is over the made-up relief, metres, on
/// average: the world's is nothing, the survey's [`APART`].
fn raised(content: &DecodedTileContent) -> f64 {
    let over = |p: &[f32; 3]| {
        let at = content.local_origin_ecef + glam::Vec3::from_array(*p).as_dvec3();
        let place = ecef_to_geodetic(at);
        place.height - relief(place.lon, place.lat)
    };
    let positions = &content.meshes[0].positions;
    assert!(!content.meshes[0].indices.is_empty(), "no ground");
    positions.iter().map(over).sum::<f64>() / positions.len() as f64
}

/// Every tile around the border has ground, at every level down past both
/// terrains' data, and it is its own terrain's: the survey's inside, the
/// world's outside.
#[test]
fn every_tile_has_the_ground_of_its_own_terrain() {
    let loader = loader(None);
    let (world, survey) = border();
    for level in FIRST..=SURVEY + 2 {
        let outside = loaded(&loader, &along(world, level, Side::East));
        let inside = loaded(&loader, &along(survey, level, Side::West));
        for (at, content) in &outside {
            assert!(raised(content).abs() < 2.0, "{at:?}: {}", raised(content));
        }
        for (at, content) in &inside {
            let over = raised(content) - APART;
            assert!(over.abs() < 2.0, "{at:?}: {over} off the survey");
        }
    }
}

/// In a hole of the survey the ground is cut from the survey's coarser
/// tile, for the world has nothing that deep: never absent.
#[test]
fn a_hole_of_the_survey_has_ground() {
    let (_, survey) = border();
    let hole = survey.children()[0];
    let loader = loader(Some(hole));
    for (at, content) in loaded(&loader, &[hole, hole.children()[0], survey.children()[1]]) {
        let over = raised(&content) - APART;
        assert!(over.abs() < 2.0, "{at:?}: {over} off the survey");
    }
}
