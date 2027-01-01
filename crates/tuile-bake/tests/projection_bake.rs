// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **A terrain projected tile by tile bakes the pack a whole one does.**
//!
//! A made-up globe — a relief measured by each terrain tile, one picture for
//! every imagery tile — behind a tile store in memory. A first bake fills the
//! store from the sources. Then the same frames are baked twice from the
//! store: once with every reached zone projected whole, as before; once with
//! the terrain's zones cut to the tiles its footprint keeps, at the factor
//! the bake's own screen-space error and picture height give, and the
//! imagery known by its archives' indexes alone. The two packs
//! are the same bytes, and the second read nothing from the bucket: every
//! tile it asked for was in its projections.

use tuile_terrain_fixtures as support;

use std::sync::Arc;

use glam::DVec3;
use support::{encoded, measured, tile_at, LAT, LON};
use tuile_bake::bake::{bake_frames, BakeFrames, PackContent, PackedMirror, Poses, SceneName};
use tuile_bake::tiles::{terrain_tile_factor, Tiles};
use tuile_bake::{exact_traversal, source_namespace, Finish, GlobeConfig, Session, SourcesHandle};
use tuile_core::fetch::Fetched;
use tuile_core::raster::{ImageryCoord, ImageryProvider, RasterError, TilingScheme};
use tuile_terrain::{LayerJson, TerrainSource, TerrainSourceError, TileCoord};
use tuile_tile_server::{Eye, Footprint, Grid, LayerDef, StoreConfig, TileStore};

/// The finest terrain the made-up source has.
const DEEPEST: u32 = 14;
/// The picture.
const VIEWPORT: (f64, f64) = (480.0, 640.0);
const SSE: f64 = 6.0;
const FRAMES: u32 = 3;

/// The relief, served as quantized mesh at every level down to [`DEEPEST`].
struct Relief;

#[async_trait::async_trait]
impl TerrainSource for Relief {
    async fn fetch_tile(&self, coord: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
        if coord.level > DEEPEST {
            return Err(TerrainSourceError::no_such_tile(format!("{coord:?}")));
        }
        Ok(Fetched::undated(encoded(&measured(coord, 4))))
    }
}

/// A 4 × 4 PNG of one colour, for every imagery tile.
struct OnePicture;

const PICTURE: [u8; 73] = [
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 4, 0, 0, 0, 4, 8, 2, 0,
    0, 0, 38, 147, 9, 41, 0, 0, 0, 16, 73, 68, 65, 84, 120, 156, 99, 168, 104, 202, 131, 35, 6,
    226, 56, 0, 73, 242, 22, 129, 231, 235, 56, 46, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

#[async_trait::async_trait]
impl ImageryProvider for OnePicture {
    fn tiling_scheme(&self) -> TilingScheme {
        TilingScheme::web_mercator()
    }

    async fn fetch_tile_bytes(
        &self,
        _coord: ImageryCoord,
    ) -> Result<Fetched<bytes::Bytes>, RasterError> {
        Ok(Fetched::undated(bytes::Bytes::from_static(&PICTURE)))
    }
}

struct MadeUp;

#[async_trait::async_trait]
impl tuile_bake::Sources for MadeUp {
    async fn terrain(&self, _asset: i64) -> Result<(LayerJson, Arc<dyn TerrainSource>), String> {
        let available: Vec<String> = (0..=DEEPEST)
            .map(|level| {
                format!(
                    r#"[{{"startX":0,"startY":0,"endX":{},"endY":{}}}]"#,
                    (2u64 << level) - 1,
                    (1u64 << level) - 1
                )
            })
            .collect();
        let layer = LayerJson::from_slice(
            format!(
                r#"{{"tilejson":"2.1.0","format":"quantized-mesh-1.0","scheme":"tms",
                    "projection":"EPSG:4326","tiles":["{{z}}/{{x}}/{{y}}.terrain"],
                    "bounds":[-180,-90,180,90],"available":[{}]}}"#,
                available.join(",")
            )
            .as_bytes(),
        )
        .map_err(|e| e.to_string())?;
        Ok((layer, Arc::new(Relief)))
    }

    async fn imagery(&self, _asset: i64) -> Result<Arc<dyn ImageryProvider>, String> {
        Ok(Arc::new(OnePicture))
    }
}

/// A camera flying north over the relief, a kilometre up, looking ahead
/// and down.
fn poses() -> Vec<tuile_tape::Frame> {
    poses_from(0)
}

/// The same flight, `skip` frames on: the next chunk of the film.
fn poses_from(skip: u32) -> Vec<tuile_tape::Frame> {
    (skip..skip + FRAMES)
        .map(|i| {
            let lat = LAT + f64::from(i) * 0.002;
            let (p, l) = (lat.to_radians(), LON.to_radians());
            let up = DVec3::new(p.cos() * l.cos(), p.cos() * l.sin(), p.sin());
            let north = DVec3::new(-p.sin() * l.cos(), -p.sin() * l.sin(), p.cos());
            let eye = tuile_core::geo::geodetic_to_ecef(tuile_core::geo::Geodetic {
                lon: l,
                lat: p,
                height: 1_300.0,
            });
            let direction = (north - up * 0.6).normalize();
            let camera_up = direction.cross(north.cross(up)).normalize() * -1.0;
            tuile_tape::Frame {
                position: eye.to_array(),
                direction: direction.to_array(),
                up: camera_up.to_array(),
                fovy: std::f64::consts::FRAC_PI_4,
            }
        })
        .collect()
}

/// The terrain's layer and the imagery's, as the bake names them.
fn layers() -> (String, String) {
    let config = GlobeConfig::new("");
    (
        source_namespace(config.terrain_asset_id),
        source_namespace(config.imagery_asset_id.expect("an imagery")),
    )
}

/// A bucket in memory, its catalog naming the two layers.
fn bucket() -> Arc<dyn object_store::ObjectStore> {
    let objects: Arc<dyn object_store::ObjectStore> =
        Arc::new(object_store::memory::InMemory::new());
    let (terrain, imagery) = layers();
    let catalog = tuile_tile_server::Catalog {
        layers: vec![
            LayerDef {
                name: terrain,
                grid: Grid::Geographic,
                tile_type: "other".into(),
                tile_compression: "none".into(),
                zone_level: 9,
                expiry_days: None,
                content_type: "application/vnd.quantized-mesh".into(),
                index: false,
                licence: None,
                attribution: None,
                derived_from: None,
            },
            LayerDef {
                name: imagery,
                grid: Grid::WebMercator,
                tile_type: "png".into(),
                tile_compression: "none".into(),
                zone_level: 10,
                expiry_days: None,
                content_type: "image/png".into(),
                // Indexed: the targeted bake knows its imagery by the
                // archives' indexes, as a bake by reference does.
                index: true,
                licence: None,
                attribution: None,
                derived_from: None,
            },
        ],
    };
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(tuile_tile_server::catalog::write(
            objects.as_ref(),
            &catalog,
        ))
        .expect("catalog");
    objects
}

/// Terrain the bake will not read, put in the store beside what it will:
/// every tile of levels 12 to 14 over a block of 13 × 13 level-12 tiles
/// around the scene — the source's own bytes, as a wider flight would have
/// left them.
fn neighbourhood(objects: Arc<dyn object_store::ObjectStore>) {
    let (terrain, _) = layers();
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let store = TileStore::open(objects, StoreConfig::default())
            .await
            .expect("store");
        let centre = tile_at(12, LON, LAT);
        for dx in 0..13u64 {
            for dy in 0..13u64 {
                let (x, y) = (centre.x + dx - 6, centre.y + dy - 6);
                for depth in 0..=2u32 {
                    for i in 0..(1u64 << depth) {
                        for j in 0..(1u64 << depth) {
                            let coord =
                                TileCoord::new(12 + depth, (x << depth) + i, (y << depth) + j);
                            store
                                .put(
                                    &terrain,
                                    coord.level as u8,
                                    coord.x as u32,
                                    coord.y as u32,
                                    bytes::Bytes::from(encoded(&measured(coord, 4))),
                                )
                                .await
                                .expect("put");
                        }
                    }
                }
            }
        }
        store.flush_all().await.expect("flush");
    });
}

/// Bakes the frames through `tiles` into a pack of references at `out`.
fn bake(tiles: &Tiles, out: &std::path::Path) {
    bake_poses(tiles, &poses(), out)
}

/// Bakes `poses` through `tiles` into a pack of references at `out`.
fn bake_poses(tiles: &Tiles, poses: &[tuile_tape::Frame], out: &std::path::Path) {
    let mut config = GlobeConfig::new("");
    config.sources = Some(SourcesHandle(Arc::new(MadeUp)));
    config.session.traversal.maximum_screen_space_error = SSE;
    config.session.finish = Finish::Identity;
    config.tile_cache = Some(tiles.cache());
    let packed = PackedMirror::new();
    config.held_drape = Some(packed.held_drape());
    let (terrain_layer, imagery_layer) = layers();
    let content = PackContent {
        content: tuile_pack::Content::References,
        terrain_layer,
        imagery_layer,
        night_layer: String::new(),
        substitute_layers: Vec::new(),
        ..PackContent::embedded()
    };
    let mut session = Session::globe(config).expect("a globe");
    bake_frames(
        &mut session,
        &BakeFrames {
            first: 1,
            last: FRAMES,
            viewport: VIEWPORT,
            out,
            scene: SceneName::Given("made-up".into()),
            culling: "full",
            content: &content,
            packed: &packed,
        },
        &mut Poses(poses),
    )
    .expect("a bake");
}

fn eyes() -> Vec<Eye> {
    eyes_of(&poses())
}

fn eyes_of(poses: &[tuile_tape::Frame]) -> Vec<Eye> {
    poses
        .iter()
        .map(|p| {
            let g = tuile_core::geo::ecef_to_geodetic(DVec3::from_array(p.position));
            Eye {
                lon: g.lon.to_degrees(),
                lat: g.lat.to_degrees(),
                height: g.height,
            }
        })
        .collect()
}

#[test]
fn a_terrain_projected_tile_by_tile_bakes_the_pack_a_whole_one_does() {
    // One fetch at a time. With the bake's usual sixty-four in flight, two
    // bakes of the same frames from the same projections do not always
    // select the same far, coarse tiles — the order tiles arrive in decides
    // (measured: three runs of four, a level-2 tile against four level-3
    // ones). That variation is the bake's own and the same whatever the
    // projection; one fetch at a time takes it away, so that a difference
    // left is the projection's. Every test of this binary sets it the same.
    std::env::set_var("TUILE_FETCHES", "1");
    let objects = bucket();
    let dir = tempfile::tempdir().expect("dir");

    // The store filled from the sources, by a first bake, and around it.
    neighbourhood(objects.clone());
    let warm = Tiles::over(objects.clone()).expect("store");
    bake(&warm, &dir.path().join("warm.tuilepack"));
    warm.flush().expect("flush");

    // Every reached zone whole: what a projection did until now.
    let whole = Tiles::over(objects.clone()).expect("store");
    let report = whole
        .project_footprint(
            &Footprint::from_eyes(eyes(), 12.0),
            &dir.path().join("whole"),
        )
        .expect("project");
    let (terrain, _) = layers();
    assert!(!report.layers[&terrain].targeted, "{report:?}");
    let a = dir.path().join("whole.tuilepack");
    bake(&whole, &a);

    // The imagery's register, rebuilt from the bucket: what a host keeps.
    let register = Arc::new(tuile_tile_server::MemoryRegister::new());
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            let store = TileStore::open(objects.clone(), StoreConfig::default()).await?;
            for layer in store.layers().filter(|l| l.index) {
                for zone in store.zones_of(layer).await? {
                    let read = store.zone_tiles(&layer.name, zone, 4).await?;
                    register.rebuild_zone(layer, zone, &read.manifest, &read.archives);
                }
            }
            Ok::<_, tuile_tile_server::StoreError>(())
        })
        .expect("register");

    // The terrain cut to what this bake can read.
    // Set up as a host does: on the store itself, before it is shared.
    let targeted = Tiles::over(objects)
        .expect("store")
        .with_store(|store| store.set_index_reader(register))
        .expect("reader");
    let traversal = {
        let mut config = GlobeConfig::new("");
        config.session.traversal.maximum_screen_space_error = SSE;
        exact_traversal(config.session.traversal)
    };
    let factor = terrain_tile_factor(&traversal, VIEWPORT.1, std::f64::consts::FRAC_PI_4);
    let (_, imagery) = layers();
    let footprint = Footprint::from_eyes(eyes(), factor)
        .with_targeted_layer(&terrain)
        .with_layer_by_index(&imagery);
    let report = targeted
        .project_footprint(&footprint, &dir.path().join("targeted"))
        .expect("project");
    let cut = &report.layers[&terrain];
    assert!(cut.targeted, "{report:?}");
    let indexed = &report.layers[&imagery];
    assert!(
        indexed.zones_registered > 0 && indexed.bytes == 0,
        "the imagery known by the register: {indexed:?}"
    );
    assert!(
        cut.tiles_kept < cut.tiles_listed,
        "the terrain was cut: {cut:?}"
    );
    let b = dir.path().join("targeted.tuilepack");
    bake(&targeted, &b);

    let (wa, wb) = (whole.stats(), targeted.stats());
    assert!(wa.projection > 0, "{wa:?}");
    assert_eq!(
        (wb.projection_misses, wb.remote, wb.absent),
        (0, 0, 0),
        "every tile the bake read was projected: {wb:?}"
    );
    assert!(wb.projection > 0, "{wb:?}");
    assert!(
        std::fs::read(&a).expect("pack") == std::fs::read(&b).expect("pack"),
        "the two packs differ"
    );
}

/// A bucket that counts what it is asked, by key: reads of whole objects
/// and of ranges, heads left out.
#[derive(Debug)]
struct Counted {
    inner: Arc<dyn object_store::ObjectStore>,
    gets: std::sync::Mutex<std::collections::HashMap<String, u64>>,
    bytes: std::sync::atomic::AtomicU64,
}

impl Counted {
    fn over(inner: Arc<dyn object_store::ObjectStore>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            gets: Default::default(),
            bytes: Default::default(),
        })
    }

    fn gets(&self, key: &str) -> u64 {
        self.gets
            .lock()
            .expect("gets")
            .get(key)
            .copied()
            .unwrap_or(0)
    }

    /// Reads of the store's archives, every key together.
    fn archive_gets(&self) -> u64 {
        self.gets
            .lock()
            .expect("gets")
            .iter()
            .filter(|(k, _)| tuile_tile_server::tiered::is_archive_key(k))
            .map(|(_, n)| n)
            .sum()
    }
}

impl std::fmt::Display for Counted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Counted({})", self.inner)
    }
}

#[async_trait::async_trait]
impl object_store::ObjectStore for Counted {
    async fn put_opts(
        &self,
        l: &object_store::path::Path,
        p: object_store::PutPayload,
        o: object_store::PutOptions,
    ) -> object_store::Result<object_store::PutResult> {
        self.inner.put_opts(l, p, o).await
    }
    async fn put_multipart_opts(
        &self,
        l: &object_store::path::Path,
        o: object_store::PutMultipartOptions,
    ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
        self.inner.put_multipart_opts(l, o).await
    }
    async fn get_opts(
        &self,
        l: &object_store::path::Path,
        o: object_store::GetOptions,
    ) -> object_store::Result<object_store::GetResult> {
        if !o.head {
            *self
                .gets
                .lock()
                .expect("gets")
                .entry(l.to_string())
                .or_default() += 1;
        }
        let got = self.inner.get_opts(l, o).await?;
        self.bytes.fetch_add(
            got.range.end - got.range.start,
            std::sync::atomic::Ordering::Relaxed,
        );
        Ok(got)
    }
    fn delete_stream(
        &self,
        l: futures_util::stream::BoxStream<'static, object_store::Result<object_store::path::Path>>,
    ) -> futures_util::stream::BoxStream<'static, object_store::Result<object_store::path::Path>>
    {
        self.inner.delete_stream(l)
    }
    fn list(
        &self,
        p: Option<&object_store::path::Path>,
    ) -> futures_util::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>>
    {
        self.inner.list(p)
    }
    async fn list_with_delimiter(
        &self,
        p: Option<&object_store::path::Path>,
    ) -> object_store::Result<object_store::ListResult> {
        self.inner.list_with_delimiter(p).await
    }
    async fn copy_opts(
        &self,
        f: &object_store::path::Path,
        t: &object_store::path::Path,
        o: object_store::CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(f, t, o).await
    }
}

/// The store filled by a first bake from the sources, and around it; then
/// counted.
fn warm_bucket() -> Arc<Counted> {
    let objects = bucket();
    neighbourhood(objects.clone());
    let warm = Tiles::over(objects.clone()).expect("store");
    let dir = tempfile::tempdir().expect("dir");
    bake(&warm, &dir.path().join("warm.tuilepack"));
    warm.flush().expect("flush");
    Counted::over(objects)
}

/// The terrain cut to what the bake reads, the imagery's zones whole.
fn footprint() -> Footprint {
    footprint_of(&poses())
}

fn footprint_of(poses: &[tuile_tape::Frame]) -> Footprint {
    let traversal = {
        let mut config = GlobeConfig::new("");
        config.session.traversal.maximum_screen_space_error = SSE;
        exact_traversal(config.session.traversal)
    };
    let factor = terrain_tile_factor(&traversal, VIEWPORT.1, std::f64::consts::FRAC_PI_4);
    let (terrain, _) = layers();
    Footprint::from_eyes(eyes_of(poses), factor).with_targeted_layer(&terrain)
}

/// **Two bakes of one process share one store, and nothing is downloaded
/// twice.** The catalog is read once; the second bake's projection reuses
/// every zone the first made and reads no archive; a store opened later over
/// the same projections (another process) reuses them too. The packs are
/// the bytes a store opened for each bake gives.
#[test]
fn two_bakes_of_one_process_download_nothing_twice() {
    std::env::set_var("TUILE_FETCHES", "1");
    let counted = warm_bucket();
    let dir = tempfile::tempdir().expect("dir");
    let projections = dir.path().join("projections");

    // As before: a store of its own for one bake, the reference.
    let alone = Tiles::over(counted.clone()).expect("store");
    alone
        .project_footprint(&footprint(), &dir.path().join("alone"))
        .expect("project");
    let reference = dir.path().join("alone.tuilepack");
    bake(&alone, &reference);
    drop(alone);

    let objects: Arc<dyn object_store::ObjectStore> = counted.clone();
    let shared =
        tuile_bake::tiles::SharedTiles::new(move || Tiles::over(objects.clone()).map(Some));
    let catalog = counted.gets("catalog.json");

    let first = shared.get().expect("store").expect("a store");
    let report = first
        .project_footprint(&footprint(), &projections)
        .expect("project");
    assert!(
        report.zones_projected > 0 && report.zones_reused == 0,
        "{report:?}"
    );
    let a = dir.path().join("a.tuilepack");
    bake(&first, &a);
    let archives = counted.archive_gets();
    assert!(archives > 0);

    let second = shared.get().expect("store").expect("a store");
    assert!(Arc::ptr_eq(&first, &second), "one store for the process");
    let again = second
        .project_footprint(&footprint(), &projections)
        .expect("project");
    assert_eq!(again.zones_reused, report.zones_projected, "{again:?}");
    assert_eq!((again.bytes, again.requests), (0, 0), "{again:?}");
    let b = dir.path().join("b.tuilepack");
    bake(&second, &b);
    assert_eq!(counted.archive_gets(), archives, "no archive read twice");
    assert_eq!(
        counted.gets("catalog.json") - catalog,
        1,
        "the catalog read once"
    );
    assert_eq!(shared.opened(), 1);

    // Another process over the same projections: made already.
    let later = Tiles::over(counted.clone()).expect("store");
    let reused = later
        .project_footprint(&footprint(), &projections)
        .expect("project");
    assert_eq!(reused.zones_reused, report.zones_projected, "{reused:?}");
    let c = dir.path().join("c.tuilepack");
    bake(&later, &c);

    let pack = std::fs::read(&reference).expect("pack");
    for p in [&a, &b, &c] {
        assert!(
            std::fs::read(p).expect("pack") == pack,
            "{} differs",
            p.display()
        );
    }

    // The catalog rewritten: the store is opened again.
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            let catalog = tuile_tile_server::catalog::read(counted.as_ref()).await?;
            tuile_tile_server::catalog::write(counted.as_ref(), &catalog).await
        })
        .expect("catalog");
    let third = shared.get().expect("store").expect("a store");
    assert!(!Arc::ptr_eq(&first, &third), "opened again");
    assert_eq!(shared.opened(), 2);
}

/// **Two bakes that want the same zones at the same time download them
/// once.** What two concurrent projections read of the bucket is what one
/// alone reads.
#[test]
fn concurrent_bakes_wanting_one_zone_download_it_once() {
    std::env::set_var("TUILE_FETCHES", "1");
    let counted = warm_bucket();
    let dir = tempfile::tempdir().expect("dir");

    let alone = Tiles::over(counted.clone()).expect("store");
    let before = counted.archive_gets();
    alone
        .project_footprint(&footprint(), &dir.path().join("alone"))
        .expect("project");
    let one = counted.archive_gets() - before;
    assert!(one > 0);
    drop(alone);

    let shared = Arc::new(Tiles::over(counted.clone()).expect("store"));
    let before = counted.archive_gets();
    let projections = dir.path().join("together");
    let reports: Vec<_> = (0..2)
        .map(|_| {
            let (tiles, at) = (shared.clone(), projections.clone());
            std::thread::spawn(move || tiles.project_footprint(&footprint(), &at).expect("project"))
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|t| t.join().expect("a bake"))
        .collect();
    assert_eq!(counted.archive_gets() - before, one, "{reports:?}");
    assert_eq!(
        reports.iter().map(|r| r.zones_reused).sum::<usize>(),
        reports[0].zones_projected,
        "{reports:?}"
    );
}

/// **An archive read through a global tier is downloaded once for every
/// store behind it.** A second store — another machine of the region —
/// reads its archives from the tier, never from the bucket.
#[test]
fn a_global_tier_spares_the_bucket_a_second_download() {
    std::env::set_var("TUILE_FETCHES", "1");
    let counted = warm_bucket();
    let global: Arc<dyn object_store::ObjectStore> =
        Arc::new(object_store::memory::InMemory::new());
    let dir = tempfile::tempdir().expect("dir");
    let tiers = || tuile_bake::tiles::Tiers {
        disk: None,
        global: Some(tuile_tile_server::Tier::new("global", global.clone())),
        // Each store a machine of its own: a cache of its own.
        cache: Default::default(),
    };
    let whole = Footprint::from_eyes(eyes(), 12.0);

    let here = Tiles::open("bucket", counted.clone(), Vec::new(), tiers()).expect("store");
    let before = counted.archive_gets();
    here.project_footprint(&whole, &dir.path().join("here"))
        .expect("project");
    let a = dir.path().join("here.tuilepack");
    bake(&here, &a);
    assert!(counted.archive_gets() > before);
    let written = here.tiers().expect("tiers").written;
    assert!(written > 0);

    let there = Tiles::open("bucket", counted.clone(), Vec::new(), tiers()).expect("store");
    let before = counted.archive_gets();
    there
        .project_footprint(&whole, &dir.path().join("there"))
        .expect("project");
    let b = dir.path().join("there.tuilepack");
    bake(&there, &b);
    assert_eq!(
        counted.archive_gets(),
        before,
        "every archive from the tier"
    );
    let t = there.tiers().expect("tiers");
    assert_eq!((t.origin_requests, t.written), (0, 0), "{t:?}");
    assert!(std::fs::read(&a).expect("pack") == std::fs::read(&b).expect("pack"));
}

/// **A zone projected whole is made once for every machine behind the
/// tier.** The first machine makes the `top` zones and the imagery's zones
/// and keeps each there as one object; a second machine reads each of them
/// in one request — not one of their archives, from the tier or from the
/// bucket — and cuts the terrain's cells from their archives as before. Its
/// pack is the pack a store without any tier bakes, byte for byte.
#[test]
fn a_second_machine_reads_each_whole_zone_as_one_object() {
    std::env::set_var("TUILE_FETCHES", "1");
    let counted = warm_bucket();
    let global = Counted::over(Arc::new(object_store::memory::InMemory::new()));
    let dir = tempfile::tempdir().expect("dir");
    let tiers = || tuile_bake::tiles::Tiers {
        disk: None,
        global: Some(tuile_tile_server::Tier::new(
            "global",
            global.clone() as Arc<dyn object_store::ObjectStore>,
        )),
        // Each store a machine of its own: a cache of its own.
        cache: Default::default(),
    };

    // As before: no tier, the reference pack.
    let alone = Tiles::over(counted.clone()).expect("store");
    alone
        .project_footprint(&footprint(), &dir.path().join("alone"))
        .expect("project");
    let reference = dir.path().join("alone.tuilepack");
    bake(&alone, &reference);
    drop(alone);

    let here = Tiles::open("bucket", counted.clone(), Vec::new(), tiers()).expect("store");
    let made = here
        .project_footprint(&footprint(), &dir.path().join("here"))
        .expect("project");
    // Every zone but the terrain's cells: the tops, the imagery's zones.
    let cells: usize = made
        .layers
        .values()
        .filter(|l| l.targeted)
        .map(|l| l.zones_projected - usize::from(l.top_tiles > 0))
        .sum();
    let whole = made.zones_projected - cells;
    assert!(whole >= 2, "a top and an imagery zone at least: {made:?}");
    assert_eq!(made.zones_shared_written, whole, "{made:?}");
    let a = dir.path().join("here.tuilepack");
    bake(&here, &a);

    let there = Tiles::open("bucket", counted.clone(), Vec::new(), tiers()).expect("store");
    let (origin_before, global_before) = (counted.archive_gets(), global.archive_gets());
    let read = there
        .project_footprint(&footprint(), &dir.path().join("there"))
        .expect("project");
    assert_eq!(
        (read.zones_shared, read.zones_shared_written),
        (whole, 0),
        "{read:?}"
    );
    assert_eq!(
        counted.archive_gets(),
        origin_before,
        "nothing from the bucket"
    );
    let cut: u64 = read
        .layers
        .values()
        .filter(|l| l.targeted)
        .map(|l| l.requests)
        .sum();
    assert!(
        global.archive_gets() - global_before <= cut,
        "archives read only for the terrain's cells: {read:?}"
    );
    let b = dir.path().join("there.tuilepack");
    bake(&there, &b);

    let pack = std::fs::read(&reference).expect("pack");
    for p in [&a, &b] {
        assert!(
            std::fs::read(p).expect("pack") == pack,
            "{} differs from the pack baked without a tier",
            p.display()
        );
    }
}

/// **Bench, before and after: two consecutive chunks of one film in one
/// process.** Before, each chunk opens a store of its own and projects its
/// zones anew (as each bake did); after, both read through one
/// [`tuile_bake::tiles::SharedTiles`] and one projection directory. Counted
/// at the bucket: requests and bytes, the catalog's reads, archives read
/// more than once; timed: the projection and the bake. One JSON line per
/// chunk to `TUILE_BENCH_OUT`. Run on demand:
/// `TUILE_BENCH_OUT=… cargo test -p tuile-bake --test integration -- --ignored projection_bake::bench`.
#[test]
#[ignore]
fn bench_two_chunks_of_one_film() {
    use std::io::Write as _;
    use std::sync::atomic::Ordering;
    std::env::set_var("TUILE_FETCHES", "1");
    let out = std::env::var("TUILE_BENCH_OUT").expect("TUILE_BENCH_OUT");
    let mut lines = std::fs::File::create(&out).expect("bench out");
    for mode in ["before", "after"] {
        let counted = warm_bucket();
        let dir = tempfile::tempdir().expect("dir");
        let objects: Arc<dyn object_store::ObjectStore> = counted.clone();
        let shared =
            tuile_bake::tiles::SharedTiles::new(move || Tiles::over(objects.clone()).map(Some));
        let gets_before: std::collections::HashMap<String, u64> =
            counted.gets.lock().expect("gets").clone();
        let mut digests = Vec::new();
        let mut archive_requests_so_far = 0u64;
        for (chunk, skip) in [(0u32, 0u32), (1, 2)] {
            let poses = poses_from(skip);
            let requests: u64 = counted.gets.lock().expect("gets").values().sum();
            let bytes = counted.bytes.load(Ordering::Relaxed);
            let catalog = counted.gets("catalog.json");
            let began = std::time::Instant::now();
            let tiles = match mode {
                "before" => Arc::new(Tiles::over(counted.clone()).expect("store")),
                _ => shared.get().expect("store").expect("a store"),
            };
            let open_s = began.elapsed().as_secs_f64();
            let began = std::time::Instant::now();
            let report = tiles
                .project_footprint(
                    &footprint_of(&poses),
                    // Before, every projection was downloaded again: as a
                    // directory of its own.
                    &dir.path().join(match mode {
                        "before" => format!("projections-{chunk}"),
                        _ => "projections".to_string(),
                    }),
                )
                .expect("project");
            let project_s = began.elapsed().as_secs_f64();
            let pack = dir.path().join(format!("c{chunk}.tuilepack"));
            let began = std::time::Instant::now();
            bake_poses(&tiles, &poses, &pack);
            let bake_s = began.elapsed().as_secs_f64();
            let gets = counted.gets.lock().expect("gets").clone();
            let archive_requests: u64 = gets
                .iter()
                .filter(|(k, _)| tuile_tile_server::tiered::is_archive_key(k))
                .map(|(k, n)| n - gets_before.get(k).copied().unwrap_or(0))
                .sum::<u64>()
                - archive_requests_so_far;
            archive_requests_so_far += archive_requests;
            let bytes_now = std::fs::read(&pack).expect("pack");
            digests.push(bytes_now);
            writeln!(
                lines,
                "{{\"mode\":\"{mode}\",\"chunk\":{chunk},\"bucket_requests\":{},\"bucket_bytes\":{},\"catalog_reads\":{},\"archive_requests\":{archive_requests},\"zones_projected\":{},\"zones_reused\":{},\"projection_bytes\":{},\"projection_requests\":{},\"open_s\":{open_s},\"project_s\":{project_s},\"bake_s\":{bake_s},\"pack_bytes\":{}}}",
                gets.values().sum::<u64>() - requests,
                counted.bytes.load(Ordering::Relaxed) - bytes,
                counted.gets("catalog.json") - catalog,
                report.zones_projected,
                report.zones_reused,
                report.bytes,
                report.requests,
                digests.last().map_or(0, Vec::len),
            )
            .expect("write");
        }
        // Kept for comparison, chunk by chunk, whichever the store.
        let _ = std::fs::create_dir_all(std::path::Path::new(&out).with_extension("packs"));
        for (i, pack) in digests.iter().enumerate() {
            std::fs::write(
                std::path::Path::new(&out)
                    .with_extension("packs")
                    .join(format!("{mode}-c{i}.tuilepack")),
                pack,
            )
            .expect("pack");
        }
    }
}
