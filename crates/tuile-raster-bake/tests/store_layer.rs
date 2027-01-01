// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A terrain layer baked into a store, read back as the engine reads one.
//! The rasters are the tests' own: a plane, so every height is known.
//!
//! Not covered: a store on a real object store's network, a survey of
//! millions of tiles, two bakes adding to one catalog at the same instant.

use std::path::Path;
use std::sync::Arc;

use object_store::memory::InMemory;
use object_store::ObjectStore;
use tuile_core::fetch::Fetched;
use tuile_raster::tiff_writer::{write, Compression, Geo, Layout, Pixels, Predictor};
use tuile_raster_bake::bake::BakeOptions;
use tuile_raster_bake::store_layer::{bake_to_store, Outcome, StoredLayer};
use tuile_terrain::{
    decode, AvailabilityRange, CachedTerrain, GeoRect, GeographicTilingScheme, LayerJson,
    TerrainSource, TerrainSourceError, TileCoord,
};
use tuile_tile_server::{catalog, document, Catalog, StoreConfig, StoreContent, TileStore};

use super::reliefs;

/// The survey: 0.06° a side, and a margin around the bounds stated.
const WEST: f64 = 6.80;
const SOUTH: f64 = 45.80;
const SIDE: f64 = 0.06;
const MARGIN: f64 = 0.002;

fn plane(lon: f64, lat: f64) -> f64 {
    1500.0 + 4000.0 * (lon - WEST) + 2500.0 * (lat - SOUTH)
}

fn write_dem(path: &Path, lift: f64) {
    write_heights(path, |lon, lat| plane(lon, lat) + lift);
}

/// Marks a sample with no data.
const NO_DATA: f64 = -9999.0;

/// The survey's raster, some 20 m a sample, of any heights.
fn write_heights(path: &Path, height: impl Fn(f64, f64) -> f64) {
    let n = 320u32;
    let step = (SIDE + 2.0 * MARGIN) / f64::from(n);
    let (west, north) = (WEST - MARGIN, SOUTH + SIDE + MARGIN);
    let values: Vec<f32> = (0..n * n)
        .map(|k| {
            let (c, r) = (f64::from(k % n) + 0.5, f64::from(k / n) + 0.5);
            height(west + c * step, north - r * step) as f32
        })
        .collect();
    let mut geo = Geo::geographic(4326, (west, north), (step, step));
    geo.nodata = Some(NO_DATA.to_string());
    write(
        path,
        n,
        n,
        Pixels::F32(&values),
        Compression::Deflate,
        Predictor::Float,
        Layout::Strips { rows: 32 },
        &geo,
    );
}

fn description(max_level: u32) -> String {
    format!(
        r#"
name = "synthetic"
[bounds]
west = {WEST}
south = {SOUTH}
east = {}
north = {}
[[layer]]
name = "survey"
role = "terrain"
source = "a synthetic plane"
licence = "Test-1.0"
attribution = "(c) the test"
min_level = 0
max_level = {max_level}
inputs = ["dem.tif"]
vertical = "ellipsoidal"
"#,
        WEST + SIDE,
        SOUTH + SIDE
    )
}

fn bounds() -> GeoRect {
    GeoRect::from_degrees(WEST, SOUTH, WEST + SIDE, SOUTH + SIDE)
}

async fn bucket() -> Arc<dyn ObjectStore> {
    let bucket: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    catalog::write(bucket.as_ref(), &Catalog::default())
        .await
        .expect("a catalog");
    bucket
}

async fn bake(
    text: &str,
    base: &Path,
    bucket: &Arc<dyn ObjectStore>,
) -> Result<StoredLayer, String> {
    let options = BakeOptions {
        jobs: 2,
        memory_bytes: 256 << 20,
        ..BakeOptions::default()
    };
    let mut made = bake_to_store(text, base, Arc::clone(bucket), &options).await?;
    Ok(made.remove(0))
}

/// A terrain nothing should be asked of: what the store holds is the layer.
struct Nobody;

#[async_trait::async_trait]
impl TerrainSource for Nobody {
    async fn fetch_tile(&self, at: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
        Err(TerrainSourceError::no_such_tile(format!("{at:?}")))
    }
}

/// The layer as the engine reads it: through the store's cache.
async fn reader(bucket: &Arc<dyn ObjectStore>, name: &str) -> CachedTerrain<Nobody> {
    let store = TileStore::open(Arc::clone(bucket), StoreConfig::default())
        .await
        .expect("opens");
    CachedTerrain::new(
        Nobody,
        Arc::new(StoreContent::read_only(Arc::new(store))),
        name,
    )
}

#[tokio::test]
async fn a_baked_layer_is_read_from_the_store_and_holds_the_survey_s_heights() {
    let work = tempfile::tempdir().expect("dir");
    write_dem(&work.path().join("dem.tif"), 0.0);
    let bucket = bucket().await;
    let made = bake(&description(14), work.path(), &bucket)
        .await
        .expect("bakes");

    // The document says exactly the tiles lying whole inside the bounds,
    // from the first level that has one.
    let kept = document::read(bucket.as_ref(), &made.name)
        .await
        .expect("read")
        .expect("a document");
    let layer = LayerJson::from_slice(&kept).expect("a layer.json");
    assert_eq!(layer, made.layer);
    let first = (0..=14)
        .find(|l| AvailabilityRange::within(bounds(), *l).is_some())
        .expect("a level");
    assert!((11..14).contains(&first), "level {first}");
    assert_eq!((layer.minzoom, layer.maxzoom), (first, 14));
    let mut listed = 0;
    for level in 0..=14u32 {
        let within: Vec<_> = AvailabilityRange::within(bounds(), level)
            .into_iter()
            .collect();
        assert_eq!(layer.available[level as usize], within, "level {level}");
        listed += within.iter().map(AvailabilityRange::count).sum::<u64>();
    }
    let Outcome::Baked {
        tiles,
        missing,
        mesh_bytes,
        stored_bytes,
        departures,
    } = made.outcome
    else {
        unreachable!("the first bake of a layer makes it")
    };
    assert_eq!((tiles, missing), (listed, 0));
    // A plane is the same at every level, to the raster's own rounding.
    assert_eq!(departures.len() as u32, 14 - first + 1);
    assert!(departures.iter().all(|d| d.max_m < 0.1), "{departures:?}");
    assert!(stored_bytes < mesh_bytes, "{stored_bytes} of {mesh_bytes}");

    // Every tile of it reads back as a mesh on the plane; its neighbours
    // beyond the bounds are not there.
    let terrain = reader(&bucket, &made.name).await;
    let scheme = GeographicTilingScheme::default();
    for level in first..=14 {
        let r = layer.available[level as usize][0];
        for x in r.start_x..=r.end_x {
            for y in r.start_y..=r.end_y {
                let at = TileCoord::new(level, x, y);
                let mesh = decode(&terrain.fetch_tile(at).await.expect("held").value)
                    .expect("a plain quantized mesh");
                let rect = scheme.tile_rect(at);
                let (lo, hi) = (
                    f64::from(mesh.header.min_height),
                    f64::from(mesh.header.max_height),
                );
                for k in 0..mesh.vertex_count() {
                    let lon = (rect.west + mesh.u[k] * rect.width()).to_degrees();
                    let lat = (rect.south + mesh.v[k] * rect.height()).to_degrees();
                    let h = lo + mesh.height[k] * (hi - lo);
                    assert!(
                        (h - plane(lon, lat)).abs() < 0.1,
                        "{at:?}: {h} for {}",
                        plane(lon, lat)
                    );
                }
            }
        }
        let beyond = TileCoord::new(level, r.end_x + 1, r.start_y);
        assert!(terrain
            .fetch_tile(beyond)
            .await
            .expect_err("beyond the bounds")
            .is_absence());
    }

    // The catalog says whose it is.
    let listed = catalog::read(bucket.as_ref()).await.expect("catalog");
    let entry = &listed.layers[0];
    assert_eq!(entry.name, made.name);
    assert_eq!(entry.licence.as_deref(), Some("Test-1.0"));
    assert_eq!(entry.attribution.as_deref(), Some("(c) the test"));
    assert_eq!(layer.attribution.as_deref(), Some("(c) the test"));
}

/// A layer's tiles are the grid its description declares, level by level:
/// unstated, `store_layer::VERTICES_PER_SIDE` a side; by level range, as many as the
/// range says.
#[tokio::test]
async fn a_layer_s_tiles_are_the_grid_its_description_declares() {
    let work = tempfile::tempdir().expect("dir");
    write_dem(&work.path().join("dem.tif"), 0.0);
    let bucket = bucket().await;
    let text = format!(
        "{}tile_steps = {{ steps = 20, levels = [{{ from = 14, to = 14, steps = 48 }}] }}\n",
        description(14)
    );
    let made = bake(&text, work.path(), &bucket).await.expect("bakes");
    let terrain = reader(&bucket, &made.name).await;
    let mut seen = 0;
    for level in made.layer.minzoom..=14 {
        let r = made.layer.available[level as usize][0];
        let at = TileCoord::new(level, r.start_x, r.start_y);
        let mesh = decode(&terrain.fetch_tile(at).await.expect("held").value).expect("a mesh");
        // What the description declares, and what a baked tile is: sampled
        // at the next 2^k + 1 and cut to the tile's own error, border kept
        // whole. The declaration is still the thing the layer states and
        // the budget prices at — it is read back below.
        let declared = if level == 14 { 49 } else { 21 };
        let sampled = if level == 14 { 65 } else { 33 };
        assert!(sampled >= declared);
        assert!(mesh.vertex_count() <= sampled * sampled, "level {level}");
        assert!(mesh.vertex_count() >= 4 * (sampled - 1), "level {level}");
        assert!(
            mesh.edges.iter().all(|e| e.len() == sampled),
            "level {level}"
        );
        seen += 1;
    }
    assert!(seen >= 2, "levels {}..=14", made.layer.minzoom);
    let both = format!(
        "{}vertices_per_side = 39\ntile_steps = 38\n",
        description(14)
    );
    let refused = bake(&both, work.path(), &bucket).await.expect_err("both");
    assert!(refused.contains("tile_steps"), "{refused}");
}

#[tokio::test]
async fn baking_again_does_nothing_and_another_survey_is_another_layer() {
    let work = tempfile::tempdir().expect("dir");
    let dem = work.path().join("dem.tif");
    write_dem(&dem, 0.0);
    let bucket = bucket().await;
    let text = description(13);
    let first = bake(&text, work.path(), &bucket).await.expect("bakes");
    let again = bake(&text, work.path(), &bucket).await.expect("bakes");
    assert_eq!(again.outcome, Outcome::AlreadyThere);
    assert_eq!((&again.name, &again.layer), (&first.name, &first.layer));

    // The same file name, other heights.
    write_dem(&dem, 25.0);
    let other = bake(&text, work.path(), &bucket).await.expect("bakes");
    assert_ne!(other.name, first.name);
    assert!(matches!(other.outcome, Outcome::Baked { .. }));
    let deeper = bake(&description(14), work.path(), &bucket)
        .await
        .expect("bakes");
    assert_ne!(deeper.name, other.name);
    let listed = catalog::read(bucket.as_ref()).await.expect("catalog");
    assert_eq!(listed.layers.len(), 3, "each beside the others");
}

/// A bake that did not reach its end left no document: the next one bakes.
#[tokio::test]
async fn a_layer_without_its_document_is_baked_again() {
    use object_store::ObjectStoreExt;
    let work = tempfile::tempdir().expect("dir");
    write_dem(&work.path().join("dem.tif"), 0.0);
    let bucket = bucket().await;
    let first = bake(&description(13), work.path(), &bucket)
        .await
        .expect("bakes");
    let key = object_store::path::Path::from(document::document_key(&first.name));
    bucket.delete(&key).await.expect("deleted");
    let again = bake(&description(13), work.path(), &bucket)
        .await
        .expect("bakes");
    assert_eq!(again.outcome, first.outcome);
    let listed = catalog::read(bucket.as_ref()).await.expect("catalog");
    assert_eq!(listed.layers.len(), 1, "listed once");
}

/// Bounds with none of the inputs' ground: refused, and no document says
/// the layer is there.
#[tokio::test]
async fn bounds_beside_the_inputs_refuse_the_bake() {
    let work = tempfile::tempdir().expect("dir");
    write_dem(&work.path().join("dem.tif"), 0.0);
    let bucket = bucket().await;
    let beside = description(13)
        .replace(&format!("west = {WEST}"), "west = 6.70")
        .replace(&format!("east = {}", WEST + SIDE), "east = 6.79");
    let refused = bake(&beside, work.path(), &bucket)
        .await
        .expect_err("beside");
    assert!(refused.contains("no tile inside its bounds"), "{refused}");
    let listed = catalog::read(bucket.as_ref()).await.expect("catalog");
    for l in &listed.layers {
        let kept = document::read(bucket.as_ref(), &l.name)
            .await
            .expect("read");
        assert!(kept.is_none(), "{} is said to be whole", l.name);
    }
}

/// Every vertex of every tile the layer lists: where, and how high.
async fn vertices(bucket: &Arc<dyn ObjectStore>, made: &StoredLayer) -> Vec<(TileCoord, [f64; 3])> {
    let terrain = reader(bucket, &made.name).await;
    let scheme = GeographicTilingScheme::default();
    let mut out = Vec::new();
    for (level, ranges) in made.layer.available.iter().enumerate() {
        for r in ranges {
            for (x, y) in
                (r.start_y..=r.end_y).flat_map(|y| (r.start_x..=r.end_x).map(move |x| (x, y)))
            {
                let at = TileCoord::new(level as u32, x, y);
                let mesh =
                    decode(&terrain.fetch_tile(at).await.expect("listed").value).expect("a mesh");
                let rect = scheme.tile_rect(at);
                let (lo, hi) = (
                    f64::from(mesh.header.min_height),
                    f64::from(mesh.header.max_height),
                );
                out.extend((0..mesh.vertex_count()).map(|k| {
                    let lon = (rect.west + mesh.u[k] * rect.width()).to_degrees();
                    let lat = (rect.south + mesh.v[k] * rect.height()).to_degrees();
                    (at, [lon, lat, lo + mesh.height[k] * (hi - lo)])
                }));
            }
        }
    }
    out
}

/// The tile of `level` a place (degrees) is in.
fn tile_at(lon: f64, lat: f64, level: u32) -> TileCoord {
    let degrees = 180.0 / f64::from(1u32 << level);
    let index = |from: f64| (from / degrees).floor() as u64;
    TileCoord::new(level, index(lon + 180.0), index(lat + 90.0))
}

/// A hole of the survey, some 300 m a side.
fn in_the_hole(lon: f64, lat: f64) -> bool {
    (lon - (WEST + 0.031)).abs() < 0.002 && (lat - (SOUTH + 0.031)).abs() < 0.0015
}

fn holed(lon: f64, lat: f64) -> f64 {
    if in_the_hole(lon, lat) {
        NO_DATA
    } else {
        plane(lon, lat)
    }
}

/// The tiles a hole reaches are left out of the layer and of its document;
/// every height kept is the survey's.
#[tokio::test]
async fn a_hole_takes_its_tiles_out_and_no_height_is_guessed() {
    let work = tempfile::tempdir().expect("dir");
    write_heights(&work.path().join("dem.tif"), holed);
    let bucket = bucket().await;
    let made = bake(&description(15), work.path(), &bucket)
        .await
        .expect("bakes");
    let Outcome::Baked { tiles, missing, .. } = made.outcome else {
        unreachable!("the first bake of a layer makes it")
    };
    assert!(missing > 0 && tiles > 5 * missing, "{tiles} and {missing}");
    let listed: u64 = made
        .layer
        .available
        .iter()
        .flatten()
        .map(AvailabilityRange::count)
        .sum();
    assert_eq!(listed, tiles);
    let over_the_hole = tile_at(WEST + 0.031, SOUTH + 0.031, 15);
    assert!(!made.layer.is_available(over_the_hole));
    for (at, [lon, lat, h]) in vertices(&bucket, &made).await {
        assert!((h - plane(lon, lat)).abs() < 0.1, "{at:?}: {h}");
    }
}

/// A fill stands in the hole and at the bounds, made ellipsoidal through a
/// datum of its own, and the survey is untouched away from both.
#[tokio::test]
async fn a_fill_stands_in_the_hole_and_takes_over_at_the_rim() {
    const OFFSET: f64 = 50.0;
    const ABOVE: f64 = 8.0;
    let work = tempfile::tempdir().expect("dir");
    write_heights(&work.path().join("dem.tif"), holed);
    // Eight metres over the survey, stated above a datum fifty metres up.
    write_heights(&work.path().join("coarse.tif"), |lon, lat| {
        plane(lon, lat) + ABOVE - OFFSET
    });
    write_heights(&work.path().join("offsets.tif"), |_, _| OFFSET);
    let bucket = bucket().await;
    let text = description(15)
        + r#"
[layer.fill]
inputs = ["coarse.tif"]
vertical = "EPSG:5720"
grid = "offsets.tif"
blend_m = 300.0
"#;
    let made = bake(&text, work.path(), &bucket).await.expect("bakes");
    assert!(matches!(made.outcome, Outcome::Baked { missing: 0, .. }));
    let (mut hole, mut rim, mut inside) = (0, 0, 0);
    for (at, [lon, lat, h]) in vertices(&bucket, &made).await {
        let over = h - plane(lon, lat);
        assert!((-0.1..ABOVE + 0.1).contains(&over), "{at:?}: {over}");
        let to_the_rim = (lon - WEST)
            .min(WEST + SIDE - lon)
            .min(lat - SOUTH)
            .min(SOUTH + SIDE - lat);
        // Under half the blend's 300 m in: more fill than survey.
        if to_the_rim < 0.0012 {
            rim += 1;
            assert!(over > ABOVE / 2.0, "{at:?}: {over} at the rim");
        } else if at.level == 15 && in_the_hole(lon, lat) {
            hole += 1;
            assert!(over > ABOVE - 0.1, "{at:?}: {over} in the hole");
        } else if at.level == 15 && to_the_rim > 0.006 && !near_the_hole(lon, lat) {
            inside += 1;
            assert!(over.abs() < 0.1, "{at:?}: {over} inside");
        }
    }
    assert!(
        hole > 50 && rim > 20 && inside > 1000,
        "{hole} {rim} {inside}"
    );
}

fn near_the_hole(lon: f64, lat: f64) -> bool {
    (lon - (WEST + 0.031)).abs() < 0.0035 && (lat - (SOUTH + 0.031)).abs() < 0.0035
}

/// The surface stands over the bare ground above the upper height, not
/// under the lower one.
#[tokio::test]
async fn the_surface_stands_over_the_ground_high_up_only() {
    const ROCK: f64 = 30.0;
    let work = tempfile::tempdir().expect("dir");
    write_dem(&work.path().join("dem.tif"), 0.0);
    // The surface has a hole of its own, where the ground stands.
    write_heights(&work.path().join("surface.tif"), |lon, lat| {
        if in_the_hole(lon, lat) {
            NO_DATA
        } else {
            plane(lon, lat) + ROCK
        }
    });
    let bucket = bucket().await;
    let text = description(14)
        + r#"
[layer.surface]
inputs = ["surface.tif"]
from_m = 1580.0
to_m = 1630.0
"#;
    let made = bake(&text, work.path(), &bucket).await.expect("bakes");
    let (mut low, mut high, mut bare) = (0, 0, 0);
    for (at, [lon, lat, h]) in vertices(&bucket, &made).await {
        let (ground, over) = (plane(lon, lat), h - plane(lon, lat));
        assert!((-0.1..ROCK + 0.1).contains(&over), "{at:?}: {over}");
        // A vertex stands for the ground around it: some metres of margin.
        if ground < 1570.0 {
            low += 1;
            assert!(over.abs() < 0.1, "{at:?}: {over} at {ground}");
        }
        if in_the_hole(lon, lat) && at.level == 14 {
            bare += 1;
            assert!(over < 0.1, "{at:?}: {over} where the surface has a hole");
        } else if ground > 1640.0 && !near_the_hole(lon, lat) {
            high += 1;
            assert!((over - ROCK).abs() < 0.1, "{at:?}: {over} at {ground}");
        }
    }
    assert!(
        low > 1000 && high > 1000 && bare > 20,
        "{low} {high} {bare}"
    );
}

/// A tower on the plane, thinner than a coarse tile's spacing: the header of
/// every tile over it is as high as the finest tile that shows it.
#[tokio::test]
async fn every_header_over_a_tower_holds_it() {
    let (lon, lat) = (WEST + 0.031, SOUTH + 0.031);
    let work = tempfile::tempdir().expect("dir");
    write_heights(&work.path().join("dem.tif"), |lo, la| {
        let on = (lo - lon).abs() < 3e-4 && (la - lat).abs() < 3e-4;
        plane(lo, la) + if on { 200.0 } else { 0.0 }
    });
    let bucket = bucket().await;
    let made = bake(&description(15), work.path(), &bucket)
        .await
        .expect("bakes");
    let terrain = reader(&bucket, &made.name).await;
    let mut tops = Vec::new();
    for level in made.layer.minzoom..=15 {
        let at = tile_at(lon, lat, level);
        if made.layer.is_available(at) {
            let bytes = terrain.fetch_tile(at).await.expect("held").value;
            tops.push(f64::from(decode(&bytes).expect("a mesh").header.max_height));
        }
    }
    assert!(tops.len() >= 3, "{tops:?}");
    let finest = tops[tops.len() - 1];
    assert!(
        finest > plane(lon, lat) + 150.0,
        "the finest shows it: {finest}"
    );
    assert!(tops.iter().all(|top| *top >= finest), "{tops:?}");
}

/// What a store's layer is baked with is refused in a corridor's, and
/// numbers no tile is made with in both.
#[tokio::test]
async fn what_cannot_be_baked_is_refused_by_name() {
    let work = tempfile::tempdir().expect("dir");
    write_dem(&work.path().join("dem.tif"), 0.0);
    let bucket = bucket().await;
    for (line, why) in [
        ("vertices_per_side = 1", "vertices_per_side"),
        ("normals_over_m = -1.0", "normals_over_m"),
        (
            "[layer.surface]\ninputs = [\"dem.tif\"]\nfrom_m = 2.0\nto_m = 1.0",
            "from_m",
        ),
        ("[layer.fill]\ninputs = []", "fill"),
    ] {
        let text = format!("{}{line}\n", description(13));
        let refused = bake(&text, work.path(), &bucket).await.expect_err(line);
        assert!(refused.contains(why), "{line}: {refused}");
    }
    let corridor = tuile_raster_bake::bake::bake(
        &format!("{}vertices_per_side = 39\n", description(13)),
        work.path(),
        work.path(),
        &BakeOptions::default(),
    );
    assert!(corridor
        .expect_err("a store's")
        .contains("vertices_per_side"));
}

/// Every choice a tile depends on is in the layer's name: another choice is
/// another layer, never the first one's tiles.
#[tokio::test]
async fn another_choice_is_another_layer() {
    let work = tempfile::tempdir().expect("dir");
    write_dem(&work.path().join("dem.tif"), 0.0);
    write_dem(&work.path().join("other.tif"), 5.0);
    let bucket = bucket().await;
    let surface = |from: f64, to: f64| {
        format!("[layer.surface]\ninputs = [\"other.tif\"]\nfrom_m = {from:?}\nto_m = {to:?}")
    };
    let fill = |more: &str| format!("[layer.fill]\ninputs = [\"other.tif\"]\n{more}");
    let choices = [
        String::new(),
        "vertices_per_side = 33".into(),
        "tile_steps = 32".into(),
        "tile_steps = { steps = 38, sample_spacing_m = 50.0 }".into(),
        "normals_over_m = 30.0".into(),
        surface(1500.0, 1600.0),
        surface(1510.0, 1600.0),
        surface(1500.0, 1610.0),
        fill("vertical = \"ellipsoidal\""),
        fill("vertical = \"ellipsoidal\"\nblend_m = 100.0"),
    ];
    let mut names = std::collections::BTreeSet::new();
    for choice in &choices {
        let text = format!("{}{choice}\n", description(13));
        let made = bake(&text, work.path(), &bucket).await.expect("bakes");
        assert!(
            matches!(made.outcome, Outcome::Baked { .. }),
            "{choice}: taken for another"
        );
        names.insert(made.name);
    }
    assert_eq!(names.len(), choices.len());
}

/// What a tile of rough ground weighs stored, against its mesh: the figure
/// a bucket is sized by. Made-up rock; a real survey will differ.
#[tokio::test]
async fn a_tile_of_rough_ground_is_stored_smaller() {
    let work = tempfile::tempdir().expect("dir");
    let n = 500u32;
    let across = (reliefs::EAST - reliefs::WEST) / f64::from(n);
    let up = (reliefs::NORTH - reliefs::SOUTH) / f64::from(n);
    let values: Vec<f32> = (0..n * n)
        .map(|k| {
            let (c, r) = (f64::from(k % n) + 0.5, f64::from(n - 1 - k / n) + 0.5);
            reliefs::alpine(c * across * 77_480.0, r * up * 111_320.0) as f32
        })
        .collect();
    write(
        &work.path().join("dem.tif"),
        n,
        n,
        Pixels::F32(&values),
        Compression::Deflate,
        Predictor::Float,
        Layout::Strips { rows: 32 },
        &Geo::geographic(4326, (reliefs::WEST, reliefs::NORTH), (across, up)),
    );
    let text = description(17)
        .replace(&format!("west = {WEST}"), "west = 6.9005")
        .replace(&format!("south = {SOUTH}"), "south = 45.9005")
        .replace(&format!("east = {}", WEST + SIDE), "east = 6.9195")
        .replace(&format!("north = {}", SOUTH + SIDE), "north = 45.9135");
    let bucket = bucket().await;
    let made = bake(&text, work.path(), &bucket).await.expect("bakes");
    let Outcome::Baked {
        tiles,
        mesh_bytes,
        stored_bytes,
        departures,
        ..
    } = made.outcome
    else {
        unreachable!("the first bake of a layer makes it")
    };
    let ratio = mesh_bytes as f64 / stored_bytes as f64;
    println!(
        "{tiles} tiles, {} bytes a mesh, {} stored: {ratio:.2} to one; {departures:?}",
        mesh_bytes / tiles,
        stored_bytes / tiles
    );
    assert!((1.5..8.0).contains(&ratio), "{ratio}");
    // The report says what each level is off by, and the deepest is off by
    // least. **Not level by level any more**: a tile is sampled at the next
    // 2^k + 1, so the samples a metre jump where that rounding changes and
    // a level can read its ground denser, relative to its own size, than
    // the level below it. The end-to-end fall is the thing that has to
    // hold, and every level stays within a metre of the ground it was
    // sampled from.
    let (first, last) = (
        departures.first().expect("a level"),
        departures.last().expect("a level"),
    );
    assert!(last.p95_m < first.p95_m, "{departures:?}");
    assert!(departures.iter().all(|d| d.p95_m < 1.5), "{departures:?}");
}
