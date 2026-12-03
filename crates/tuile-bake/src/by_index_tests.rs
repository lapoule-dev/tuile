// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A pack by reference over imagery projected by the store's register: not
//! one imagery archive read, and the same pack, byte for byte, as over
//! imagery projected from its archives — and as straight from the source.
//!
//! The tiles are loaded by the globe's own loader through the engine's own
//! store-backed cache, finished by identity and written by the pack writer:
//! everything a bake does to a tile once it is selected. What is not here is
//! the selection — a traversal over a synthetic terrain — which reads terrain
//! and no imagery pixel.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use object_store::ObjectStore;
use tuile_core::fetch::{FetchError, Fetched};
use tuile_core::raster::{CachedImagery, ImageryCoord, ImageryProvider, RasterError, TilingScheme};
use tuile_core::source::{Loaded, TileId};
use tuile_planetary::{globe_with_provenance, GlobeOptions};
use tuile_terrain::{GeographicTilingScheme, TerrainSource, TerrainSourceError, TileCoord};
use tuile_tile_server::{
    catalog, Compression, Eye, Footprint, Grid, Layer, StoreConfig, StoreContent, TileStore,
    TileType,
};

use crate::bake::packed_tile;
use crate::session::{finish_tile_as, Finish, Frame, TextureMemo};

const LAYER: &str = "imagery";
const BAKE_SIZE: u32 = 2048;
/// Terrain tiles a frame "selects": a three-by-three patch at this level.
const TERRAIN_LEVEL: u32 = 12;
const PATCH: (u64, u64) = (4189, 2967);

/// Flat ground, one quad per tile, centred where the tile is.
struct Flat;

#[async_trait::async_trait]
impl TerrainSource for Flat {
    async fn fetch_tile(&self, c: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
        let r = GeographicTilingScheme::default().tile_rect(c);
        let centre = tuile_core::geo::geodetic_to_ecef(tuile_core::geo::Geodetic {
            lon: (r.west + r.east) / 2.0,
            lat: (r.south + r.north) / 2.0,
            height: 500.0,
        })
        .to_array();
        let header = tuile_terrain::Header {
            center: centre,
            min_height: 400.0,
            max_height: 600.0,
            bounding_sphere_center: centre,
            bounding_sphere_radius: 1.0e5,
            horizon_occlusion: [0.0; 3],
        };
        Ok(Fetched::undated(tuile_terrain::decode::encode(
            &header,
            &[0.0, 1.0, 0.0, 1.0],
            &[0.0, 0.0, 1.0, 1.0],
            &[0.0, 0.25, 0.5, 1.0],
            &[0, 1, 2, 2, 1, 3],
            None,
            &[vec![0, 2], vec![0, 1], vec![1, 3], vec![2, 3]],
        )))
    }
}

/// The imagery's origin: a PNG per tile, and none where `absent` says.
/// Counts what it is asked.
struct Origin(AtomicU64);

fn absent(c: ImageryCoord) -> bool {
    // A few of the finest tiles the drapes ask for: their parents stand in.
    c.level >= 13 && (c.x + c.y).is_multiple_of(7)
}

fn png_of(c: ImageryCoord) -> Bytes {
    let mut img = image::RgbaImage::new(256, 256);
    for (i, p) in img.pixels_mut().enumerate() {
        let v = (c.x.wrapping_mul(31) ^ c.y.wrapping_mul(17)) as u32 ^ c.level ^ (i as u32 >> 6);
        *p = image::Rgba([v as u8, (v >> 3) as u8, 90, 255]);
    }
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("png");
    Bytes::from(out)
}

#[async_trait::async_trait]
impl ImageryProvider for Origin {
    fn tiling_scheme(&self) -> TilingScheme {
        TilingScheme::web_mercator()
    }

    async fn fetch_tile_bytes(&self, c: ImageryCoord) -> Result<Fetched<Bytes>, RasterError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        if absent(c) {
            return Err(RasterError::Fetch(FetchError::NotFound(
                url::Url::parse(&format!(
                    "https://origin.invalid/{}/{}/{}",
                    c.level, c.x, c.y
                ))
                .expect("url"),
            )));
        }
        Ok(Fetched::undated(png_of(c)))
    }
}

fn layers() -> Vec<Layer> {
    let layer = Layer {
        name: LAYER.into(),
        grid: Grid::WebMercator,
        tile_type: TileType::Png,
        tile_compression: Compression::None,
        zone_level: 10,
        expiry: None,
        content_type: "image/png".into(),
        index: true,
    };
    vec![catalog::absence_of(&layer), layer]
}

/// An object store that counts the reads of archives.
#[derive(Debug)]
struct Counting {
    inner: Arc<dyn ObjectStore>,
    archive_gets: AtomicU64,
}

impl std::fmt::Display for Counting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Counting({})", self.inner)
    }
}

type OsPath = object_store::path::Path;
type OsStream<T> = futures_util::stream::BoxStream<'static, object_store::Result<T>>;

impl Counting {
    fn note(&self, at: &OsPath) {
        if at.as_ref().ends_with(".pmtiles") {
            self.archive_gets.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[async_trait::async_trait]
impl ObjectStore for Counting {
    async fn put_opts(
        &self,
        location: &OsPath,
        payload: object_store::PutPayload,
        opts: object_store::PutOptions,
    ) -> object_store::Result<object_store::PutResult> {
        self.inner.put_opts(location, payload, opts).await
    }
    async fn put_multipart_opts(
        &self,
        location: &OsPath,
        opts: object_store::PutMultipartOptions,
    ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }
    async fn get_opts(
        &self,
        location: &OsPath,
        options: object_store::GetOptions,
    ) -> object_store::Result<object_store::GetResult> {
        self.note(location);
        self.inner.get_opts(location, options).await
    }
    async fn get_ranges(
        &self,
        location: &OsPath,
        ranges: &[std::ops::Range<u64>],
    ) -> object_store::Result<Vec<Bytes>> {
        self.note(location);
        self.inner.get_ranges(location, ranges).await
    }
    fn delete_stream(&self, locations: OsStream<OsPath>) -> OsStream<OsPath> {
        self.inner.delete_stream(locations)
    }
    fn list(&self, prefix: Option<&OsPath>) -> OsStream<object_store::ObjectMeta> {
        self.inner.list(prefix)
    }
    fn list_with_offset(
        &self,
        prefix: Option<&OsPath>,
        offset: &OsPath,
    ) -> OsStream<object_store::ObjectMeta> {
        self.inner.list_with_offset(prefix, offset)
    }
    async fn list_with_delimiter(
        &self,
        prefix: Option<&OsPath>,
    ) -> object_store::Result<object_store::ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }
    async fn copy_opts(
        &self,
        from: &OsPath,
        to: &OsPath,
        options: object_store::CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

/// The patch of terrain tiles every pass loads.
fn patch() -> Vec<TileId> {
    let mut out = Vec::new();
    for dx in 0..3 {
        for dy in 0..3 {
            out.push(TileId::from_terrain(
                TERRAIN_LEVEL,
                PATCH.0 + dx,
                PATCH.1 + dy,
            ));
        }
    }
    out
}

/// `mesh` wearing its own `drape`, as a session dresses a tile drawn exactly.
fn dressed(
    mesh: &tuile_core::DecodedTileContent,
    tile: TileId,
    drape: tuile_core::content::DrapeContent,
) -> tuile_core::DecodedTileContent {
    use tuile_core::budget::{DrapeChoice, DrawItem, ResourceId, Role, UvTransform};
    let resource = ResourceId::drape(tile, drape.layer, drape.level);
    let item = DrawItem {
        mesh: ResourceId::Mesh(tile),
        role: Role::Exact,
        drapes: [DrapeChoice {
            resource,
            layer: drape.layer,
            level: drape.level,
            need: drape.level,
            capped: 0,
            uv: UvTransform::IDENTITY,
            sea: false,
        }]
        .into_iter()
        .collect(),
        serves: [tile].into_iter().collect(),
    };
    let drapes = std::collections::HashMap::from([(resource, Arc::new(drape))]);
    tuile_core::drive::dress(mesh, &item, &drapes)
}

/// Loads the patch through `imagery`, finishes every tile by identity and
/// writes the pack of references. Returns its bytes.
async fn pack_of<I: ImageryProvider + 'static>(imagery: I, by_stamp: bool) -> Vec<u8> {
    let layer = tuile_terrain::LayerJson::from_slice(
        br#"{"format":"quantized-mesh-1.0","tiles":["{z}/{x}/{y}.terrain"],"maxzoom":16}"#,
    )
    .expect("layer.json");
    let (_tree, loader, _heights, provenance) = globe_with_provenance(
        Flat,
        imagery,
        layer,
        GlobeOptions {
            deterministic_floor: true,
            imagery_by_stamp: by_stamp,
            ..GlobeOptions::default()
        },
        tuile_core::offload::threaded(),
    );
    let memo = Arc::new(TextureMemo::default());
    let mut tiles = Vec::new();
    for id in patch() {
        let Loaded::Content(mesh) = loader.load(id).await.expect("load") else {
            unreachable!("terrain loads content");
        };
        // The tile's own drape, at the imagery level of its terrain's: what
        // the budget asks of a tile seen at its terrain's density.
        let layer = tuile_core::budget::LayerId(0);
        let drape = loader
            .load_drape(id, layer, TERRAIN_LEVEL)
            .await
            .expect("drape");
        let content = dressed(&mesh, id, drape);
        tiles.push(Arc::new(finish_tile_as(
            &memo,
            "t",
            id,
            content,
            BAKE_SIZE,
            Some(&provenance),
            Finish::Identity,
        )));
    }
    let frame = Frame::with_memo("t", tiles, memo);
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer =
        tuile_pack::PackWriter::new("scene".to_string(), [0.0; 3], dir.path().join("blob.part"))
            .expect("writer")
            .with_content(tuile_pack::Content::References, "terrain", LAYER);
    let mut open = writer.begin_frame(
        1,
        tuile_pack::BakedView {
            position: [1.0, 2.0, 3.0],
            direction: [0.0, 0.0, -1.0],
            up: [0.0, 1.0, 0.0],
            viewport_px: [540.0, 960.0],
            fovy_rad: std::f64::consts::FRAC_PI_4,
        },
    );
    for (index, tile) in frame.tiles.iter().enumerate() {
        open.push(
            packed_tile(&frame, index, tile, tuile_pack::Content::References)
                .expect("a tile for the pack"),
        );
    }
    open.end();
    let path = dir.path().join("p.tuilepack");
    writer.finish_to(&path).expect("pack");
    std::fs::read(&path).expect("read")
}

fn footprint() -> Footprint {
    let r = GeographicTilingScheme::default().tile_rect(TileCoord::new(
        TERRAIN_LEVEL,
        PATCH.0,
        PATCH.1,
    ));
    Footprint::from_eyes(
        [Eye {
            lon: r.west.to_degrees(),
            lat: r.south.to_degrees(),
            height: 5_000.0,
        }],
        12.0,
    )
}

#[test]
fn a_pack_over_indexed_imagery_reads_no_imagery_archive_and_is_the_same_pack() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let objects: Arc<dyn ObjectStore> = Arc::new(object_store::memory::InMemory::new());
        let cfg = StoreConfig {
            flush_bytes: usize::MAX,
            max_buffered_bytes: usize::MAX,
            ..StoreConfig::default()
        };

        // From the origin, through the store: the tiles are stored, the
        // absences remembered, every archive told to the register as it is
        // published.
        let origin = Arc::new(Origin(AtomicU64::new(0)));
        let register = Arc::new(tuile_tile_server::MemoryRegister::new());
        let warm = Arc::new(
            TileStore::new(objects.clone(), layers(), cfg.clone())
                .with_ledger(register.clone())
                .with_absences(register.clone()),
        );
        let from_origin = pack_of(
            CachedImagery::new(
                tuile_planetary::Held(origin.clone() as Arc<dyn ImageryProvider>),
                Arc::new(StoreContent::new(warm.clone())),
                LAYER,
            ),
            false,
        )
        .await;
        warm.flush_all().await.expect("flush");
        let asked = origin.0.load(Ordering::SeqCst);
        assert!(asked > 10, "the drapes asked the origin {asked} tiles");

        // Projected by the register, named by stamp.
        let counting = Arc::new(Counting {
            inner: objects.clone(),
            archive_gets: AtomicU64::new(0),
        });
        let by_index = Arc::new(
            TileStore::new(counting.clone(), layers(), cfg.clone())
                .with_index_reader(register.clone())
                .with_absences(register.clone()),
        );
        let dir = tempfile::tempdir().expect("dir");
        let report = by_index
            .project(&footprint().with_layer_by_index(LAYER), dir.path())
            .await
            .expect("project");
        assert!(
            report.zones_indexed >= 3,
            "cells, top and absences: {report:?}"
        );
        assert_eq!(report.zones_projected, 0, "{report:?}");
        let named = pack_of(
            CachedImagery::new(
                tuile_planetary::Held(origin.clone() as Arc<dyn ImageryProvider>),
                Arc::new(StoreContent::new(by_index.clone())),
                LAYER,
            ),
            true,
        )
        .await;
        assert_eq!(
            counting.archive_gets.load(Ordering::SeqCst),
            0,
            "not one imagery archive read"
        );
        assert_eq!(
            origin.0.load(Ordering::SeqCst),
            asked,
            "nor the origin asked"
        );

        // Projected from the archives and read by bytes: the bake as it was.
        let whole =
            Arc::new(TileStore::new(objects.clone(), layers(), cfg).with_absences(register));
        let dir = tempfile::tempdir().expect("dir");
        let report = whole
            .project(&footprint(), dir.path())
            .await
            .expect("project");
        assert!(report.zones_projected >= 3, "{report:?}");
        let from_archives = pack_of(
            CachedImagery::new(
                tuile_planetary::Held(origin.clone() as Arc<dyn ImageryProvider>),
                Arc::new(StoreContent::new(whole.clone())),
                LAYER,
            ),
            false,
        )
        .await;
        assert_eq!(origin.0.load(Ordering::SeqCst), asked);

        let pack = tuile_pack::Pack::open(&named).expect("open");
        let imagery = pack.imagery_tiles();
        assert!(
            imagery.len() > 10,
            "the pack names imagery: {}",
            imagery.len()
        );
        assert!(
            imagery.keys().all(|&(l, x, y)| !absent(ImageryCoord {
                level: u32::from(l),
                x: u64::from(x),
                y: u64::from(y)
            })),
            "an absent tile is never named: its parent stands in"
        );
        assert!(
            imagery.keys().any(|&(l, _, _)| l == 12) && imagery.keys().any(|&(l, _, _)| l == 13),
            "parents stood in, and fine tiles were named: {:?}",
            imagery
                .keys()
                .map(|k| k.0)
                .collect::<std::collections::BTreeSet<_>>()
        );
        assert_eq!(named, from_archives, "the same pack as from the archives");
        assert_eq!(named, from_origin, "the same pack as from the origin");
    });
}

/// The digest an index records is the one a pack's reference carries.
#[test]
fn the_index_digest_is_the_provenance_digest() {
    for bytes in [
        &b""[..],
        b"a",
        b"foobar",
        &png_of(ImageryCoord {
            level: 3,
            x: 1,
            y: 2,
        }),
    ] {
        assert_eq!(
            tuile_tile_server::index::digest(bytes),
            tuile_planetary::digest(bytes)
        );
    }
}

/// The substitute: the origin's pictures, tinted — another acquisition of
/// the same ground, with other bytes.
struct Tinted;

fn tinted(c: ImageryCoord) -> Bytes {
    let mut img = image::RgbaImage::new(256, 256);
    for p in img.pixels_mut() {
        *p = image::Rgba([(c.x % 251) as u8, (c.y % 251) as u8, 200, 255]);
    }
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("png");
    Bytes::from(out)
}

#[async_trait::async_trait]
impl ImageryProvider for Tinted {
    fn tiling_scheme(&self) -> TilingScheme {
        TilingScheme::web_mercator()
    }

    async fn fetch_tile_bytes(&self, c: ImageryCoord) -> Result<Fetched<Bytes>, RasterError> {
        Ok(Fetched::undated(tinted(c)))
    }
}

/// **A bake by reference names a substitute's tiles in the substitute's
/// store** (`docs/explorations/imagery-layer-substitution.md` §5): a far
/// tile's drape of the substitute layer is referred to by the substitute
/// bit on each of its mosaic's tiles, with the digest of the substitute's
/// bytes, over a floor that stays the source's. The same tile's source
/// drape names no substitute tile at all.
#[test]
fn a_bake_names_a_substitutes_tiles_in_its_store() {
    use tuile_core::budget::LayerId;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let layer = tuile_terrain::LayerJson::from_slice(
            br#"{"format":"quantized-mesh-1.0","tiles":["{z}/{x}/{y}.terrain"],"maxzoom":16}"#,
        )
        .expect("layer.json");
        let (_tree, loader, _heights, provenance) = globe_with_provenance(
            Flat,
            Origin(AtomicU64::new(0)),
            layer,
            GlobeOptions {
                deterministic_floor: true,
                substitute: Some(tuile_planetary::SubstituteImagery(Arc::new(Tinted))),
                ..GlobeOptions::default()
            },
            tuile_core::offload::threaded(),
        );
        let id = patch()[4];
        let Loaded::Content(mesh) = loader.load(id).await.expect("load") else {
            unreachable!("terrain loads content");
        };
        let refs_of = |layer: LayerId, drape| {
            let content = dressed(&mesh, id, drape);
            finish_tile_as(
                &Arc::new(TextureMemo::default()),
                "t",
                id,
                content,
                BAKE_SIZE,
                Some(&provenance),
                Finish::Identity,
            )
            .refs
            .unwrap_or_else(|| panic!("{layer:?}: the tile named"))
        };
        let level = TERRAIN_LEVEL - 4;
        let source = loader
            .load_drape(id, LayerId(0), level)
            .await
            .expect("source drape");
        let refs = refs_of(LayerId(0), source);
        assert!(refs.imagery.iter().all(|p| !p.tile.is_substitute()));
        let sub = loader
            .load_drape(id, LayerId(0).substitute(), level)
            .await
            .expect("substitute drape");
        let refs = refs_of(LayerId(0).substitute(), sub);
        let (floor, mosaic) = refs.imagery.split_first().expect("a floor");
        assert!(!floor.tile.is_substitute(), "the floor is the source's");
        assert!(!mosaic.is_empty());
        for p in mosaic {
            assert!(p.tile.is_substitute(), "{:?}", p.tile);
            let c = ImageryCoord {
                level: u32::from(p.tile.store_level()),
                x: u64::from(p.tile.x),
                y: u64::from(p.tile.y),
            };
            assert_eq!(p.tile.digest, tuile_planetary::digest(&tinted(c)));
            assert_ne!(p.tile.digest, tuile_planetary::digest(&png_of(c)));
        }
    });
}

/// Night lights on the geographic grid, as a store keeps them: tiles of 320
/// texels, levels 3 to 7, each one shade of grey its coord names; absent at
/// and below level `absent_from`, as dark ground is.
struct NightGrey {
    absent_from: u32,
}

/// Night lights served at every level.
const LIT: NightGrey = NightGrey {
    absent_from: u32::MAX,
};

fn night_png(c: ImageryCoord) -> Bytes {
    let shade = 20 + ((u64::from(c.level) * 31 + c.x * 7 + c.y * 3) % 200) as u8;
    let img = image::GrayImage::from_pixel(8, 8, image::Luma([shade]));
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("png");
    Bytes::from(out)
}

#[async_trait::async_trait]
impl ImageryProvider for NightGrey {
    fn tiling_scheme(&self) -> TilingScheme {
        TilingScheme {
            tile_size: 320,
            minimum_level: 3,
            maximum_level: 7,
            ..TilingScheme::geographic()
        }
    }

    async fn fetch_tile_bytes(&self, c: ImageryCoord) -> Result<Fetched<Bytes>, RasterError> {
        if c.level >= self.absent_from {
            return Err(RasterError::Fetch(FetchError::NotFound(
                url::Url::parse(&format!(
                    "https://night.invalid/{}/{}/{}",
                    c.level, c.x, c.y
                ))
                .expect("url"),
            )));
        }
        Ok(Fetched::undated(night_png(c)))
    }
}

/// A globe over the flat terrain and the origin's imagery, with `night` as
/// its night layer, asking `held` what a pack holds.
fn night_globe(
    night: NightGrey,
    held: Option<tuile_planetary::HeldDrape>,
) -> (
    Arc<dyn tuile_core::source::TileLoader>,
    Arc<tuile_planetary::Provenance>,
) {
    let layer = tuile_terrain::LayerJson::from_slice(
        br#"{"format":"quantized-mesh-1.0","tiles":["{z}/{x}/{y}.terrain"],"maxzoom":16}"#,
    )
    .expect("layer.json");
    let (_tree, loader, _heights, provenance) = globe_with_provenance(
        Flat,
        Origin(AtomicU64::new(0)),
        layer,
        GlobeOptions {
            deterministic_floor: true,
            night: Some(tuile_planetary::NightImagery(Arc::new(night))),
            held_drape: held,
            composed_at: BAKE_SIZE,
            ..GlobeOptions::default()
        },
        tuile_core::offload::threaded(),
    );
    (loader, provenance)
}

/// The draw item of `tile`, wearing `drapes`, each with the uv it is worn
/// through.
fn item_wearing(
    tile: TileId,
    drapes: &[(
        TileId,
        &tuile_core::content::DrapeContent,
        tuile_core::budget::UvTransform,
    )],
) -> tuile_core::budget::DrawItem {
    use tuile_core::budget::{DrapeChoice, DrawItem, ResourceId, Role};
    DrawItem {
        mesh: ResourceId::Mesh(tile),
        role: Role::Exact,
        drapes: drapes
            .iter()
            .map(|(owner, drape, uv)| DrapeChoice {
                resource: ResourceId::drape(*owner, drape.layer, drape.level),
                layer: drape.layer,
                level: drape.level,
                need: drape.level,
                capped: 0,
                uv: *uv,
                sea: false,
            })
            .collect(),
        serves: [tile].into_iter().collect(),
    }
}

/// `tile`'s `mesh` wearing `drapes`, finished by identity.
fn finished_wearing(
    mesh: &tuile_core::DecodedTileContent,
    tile: TileId,
    drapes: &[(
        TileId,
        tuile_core::content::DrapeContent,
        tuile_core::budget::UvTransform,
    )],
    provenance: &tuile_planetary::Provenance,
) -> crate::session::TileGeometry {
    let worn: Vec<_> = drapes.iter().map(|(o, d, uv)| (*o, d, *uv)).collect();
    let item = item_wearing(tile, &worn);
    let held: std::collections::HashMap<_, _> = drapes
        .iter()
        .map(|(owner, drape, _)| {
            (
                tuile_core::budget::ResourceId::drape(*owner, drape.layer, drape.level),
                Arc::new(drape.clone()),
            )
        })
        .collect();
    let dressed = crate::session::dress_for(mesh, &item, &held, Finish::Identity);
    crate::session::finish_dressed_as(
        &Arc::new(TextureMemo::default()),
        "t",
        tile,
        dressed,
        BAKE_SIZE,
        Some(provenance),
        Finish::Identity,
    )
}

/// **A bake by reference names a tile's night drape in the night layer's
/// store, on its own and never in the ground's record**: the tile's own
/// night drape at its level, each tile with the digest of the night
/// source's bytes; and where the tile wears its parent's night drape, the
/// parent's tiles, placed through the part of the parent the tile is —
/// the ancestor fallback, decided at the bake and written as such. The
/// ground's references and its record's key are the ones the tile has
/// without a night drape.
#[test]
fn a_bake_names_a_tiles_night_drape_apart_from_its_ground_an_ancestors_through_its_uv() {
    use crate::session::TileNight;
    use tuile_core::budget::{GeoRect, LayerId, UvTransform};
    use tuile_planetary::NIGHT_LAYER;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let (loader, provenance) = night_globe(LIT, None);
        let id = patch()[4];
        let (level, x, y) = id.terrain_coord();
        let parent = TileId::from_terrain(level - 1, x / 2, y / 2);
        let Loaded::Content(mesh) = loader.load(id).await.expect("load") else {
            unreachable!("terrain loads content");
        };
        let rect = |level, x, y| {
            let r = GeographicTilingScheme::default().tile_rect(TileCoord::new(level, x, y));
            GeoRect {
                west: r.west,
                south: r.south,
                east: r.east,
                north: r.north,
            }
        };
        let through = UvTransform::between(rect(level, x, y), rect(level - 1, x / 2, y / 2))
            .expect("the tile is in its parent");
        let imagery_level = TERRAIN_LEVEL - 4;
        let ground = loader
            .load_drape(id, LayerId(0), imagery_level)
            .await
            .expect("ground drape");
        let own_ground = (id, ground, UvTransform::IDENTITY);
        let dark = finished_wearing(&mesh, id, std::slice::from_ref(&own_ground), &provenance);
        assert_eq!(dark.night, None);

        // Its own night drape, at the level the budget gives it.
        let own = loader
            .load_drape(id, NIGHT_LAYER, imagery_level)
            .await
            .expect("night drape");
        let lit = finished_wearing(
            &mesh,
            id,
            &[own_ground.clone(), (id, own.clone(), UvTransform::IDENTITY)],
            &provenance,
        );
        assert_eq!(lit.refs, dark.refs, "the ground's own references");
        assert_eq!(lit.drape(), dark.drape(), "the ground's own record");
        let Some(TileNight::Placed { drape, placements }) = lit.night.clone() else {
            panic!("a night drape named: {:?}", lit.night);
        };
        assert_eq!(drape, own.identity, "recorded under the drape's identity");
        assert_eq!(placements.len(), own.tiles.len());
        for (placed, tile) in placements.iter().zip(&own.tiles) {
            let c = ImageryCoord {
                level: u32::from(placed.tile.level),
                x: u64::from(placed.tile.x),
                y: u64::from(placed.tile.y),
            };
            assert_eq!(c, tile.coord);
            assert!(!placed.tile.is_substitute());
            assert_eq!(placed.tile.digest, tuile_planetary::digest(&night_png(c)));
            assert_eq!(
                (placed.coverage, placed.translation, placed.scale),
                (tile.coverage, tile.translation, tile.scale)
            );
        }

        // Its parent's night drape, through the quarter of it the tile is.
        let up = loader
            .load_drape(parent, NIGHT_LAYER, imagery_level - 1)
            .await
            .expect("the parent's night drape");
        let worn = finished_wearing(
            &mesh,
            id,
            &[own_ground, (parent, up.clone(), through)],
            &provenance,
        );
        let Some(TileNight::Placed { drape, placements }) = worn.night.clone() else {
            panic!("a night drape named: {:?}", worn.night);
        };
        assert_ne!(
            drape, up.identity,
            "another tile's placements, another record"
        );
        let expected: Vec<_> = up.tiles.iter().filter_map(|t| t.through(through)).collect();
        assert!(!expected.is_empty(), "the parent's drape covers the tile");
        assert_eq!(placements.len(), expected.len());
        for (placed, tile) in placements.iter().zip(&expected) {
            assert_eq!(u32::from(placed.tile.level), tile.coord.level);
            assert_eq!(
                (placed.coverage, placed.translation, placed.scale),
                (tile.coverage, tile.translation, tile.scale),
                "placed through the tile's part of its parent"
            );
        }
        assert_eq!(worn.refs, dark.refs);
    });
}

/// **A night film composes each tile's drapes once**: over two frames of
/// the same selection, the second frame's ground and night drapes are both
/// withheld — the pack holds each under the very identity the loader asks
/// about — even where the night's tiles stood on ancestors, which is most
/// of the night. The tile is then recorded from what the pack holds: the
/// same ground record, the same night drape.
#[test]
fn a_night_film_composes_each_tiles_drapes_once() {
    use crate::session::TileNight;
    use tuile_core::budget::{LayerId, UvTransform};
    use tuile_planetary::NIGHT_LAYER;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let packed = crate::bake::PackedMirror::new();
        // Dark below level 6: the tile's night stands on level 5.
        let (loader, provenance) =
            night_globe(NightGrey { absent_from: 6 }, Some(packed.held_drape()));
        let id = patch()[4];
        let Loaded::Content(mesh) = loader.load(id).await.expect("load") else {
            unreachable!("terrain loads content");
        };
        let level = TERRAIN_LEVEL - 4;
        let mut composed = 0;
        let mut frames = Vec::new();
        for _ in 0..2 {
            let ground = loader
                .load_drape(id, LayerId(0), level)
                .await
                .expect("ground");
            let night = loader
                .load_drape(id, NIGHT_LAYER, level)
                .await
                .expect("night");
            composed += usize::from(!ground.withheld) + usize::from(!night.withheld);
            let tile = finished_wearing(
                &mesh,
                id,
                &[
                    (id, ground, UvTransform::IDENTITY),
                    (id, night, UvTransform::IDENTITY),
                ],
                &provenance,
            );
            // What `bake_frames` tells the loader of each record it chooses.
            packed.hold(id.0, tile.drape());
            packed.hold(id.0, tile.night_drape().expect("a night drape"));
            frames.push(tile);
        }
        assert_eq!(composed, 2, "each drape composed once over two frames");
        let (first, second) = (&frames[0], &frames[1]);
        assert!(
            matches!(&first.night, Some(TileNight::Placed { placements, .. })
                if placements.iter().any(|p| p.tile.level == 5)),
            "the night stood on its ancestors: {:?}",
            first.night
        );
        assert_eq!(second.drape(), first.drape(), "the same ground record");
        assert_eq!(
            second.night,
            Some(TileNight::Held(first.night_drape().expect("night"))),
            "the same night drape, held"
        );
    });
}

/// `frames` written into a pack by reference with a night layer, each
/// tile's night drape as the writer takes it new to the pack: the pack's
/// night drapes, frame by frame.
fn night_pack_of(
    frames: Vec<crate::session::TileGeometry>,
) -> Vec<Vec<Option<Vec<tuile_pack::ImageryPlacement>>>> {
    let count = frames.len() as u32;
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer =
        tuile_pack::PackWriter::new("scene".to_string(), [0.0; 3], dir.path().join("blob.part"))
            .expect("writer")
            .with_content(tuile_pack::Content::References, "terrain", LAYER)
            .with_night_layer("night");
    for (n, tile) in frames.into_iter().enumerate() {
        let tile = Arc::new(tile);
        let frame = Frame::with_memo("t", vec![Arc::clone(&tile)], Arc::default());
        let mut open = writer.begin_frame(
            n as u32 + 1,
            tuile_pack::BakedView {
                position: [n as f64, 2.0, 3.0],
                direction: [0.0, 0.0, -1.0],
                up: [0.0, 1.0, 0.0],
                viewport_px: [540.0, 960.0],
                fovy_rad: std::f64::consts::FRAC_PI_4,
            },
        );
        let night = crate::bake::night_entry(&tile, true).expect("a night drape to write");
        let baked = packed_tile(&frame, 0, &tile, tuile_pack::Content::References)
            .expect("a tile for the pack");
        assert!(open.push_wearing(baked, night), "frame {}: refused", n + 1);
        open.end();
    }
    let path = dir.path().join("p.tuilepack");
    writer.finish_to(&path).expect("pack");
    let bytes = std::fs::read(&path).expect("read");
    let pack = tuile_pack::Pack::open(&bytes).expect("open");
    (1..=count)
        .map(|n| pack.night_of(n).expect("night"))
        .collect()
}

/// **An ancestor's night drape the pack holds is worn through the tile's
/// uv, never lost**: once the parent's own night drape is recorded, the
/// loader withholds it for the parent — and so for a tile that wears it
/// as its fallback, through its quarter of it. That tile's night drape is
/// then made from the parent's record: recorded under the very identity
/// the parent's drape worn through the uv has when it is composed, and
/// read back from the pack as the same placements, tile for tile.
#[test]
fn a_withheld_ancestors_night_drape_is_worn_through_the_tiles_uv_from_its_record() {
    use crate::session::TileNight;
    use tuile_core::budget::{GeoRect, LayerId, UvTransform};
    use tuile_planetary::NIGHT_LAYER;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let packed = crate::bake::PackedMirror::new();
        let (loader, provenance) = night_globe(LIT, Some(packed.held_drape()));
        let id = patch()[4];
        let (level, x, y) = id.terrain_coord();
        let parent = TileId::from_terrain(level - 1, x / 2, y / 2);
        let mesh_of = |tile: TileId| {
            let loader = Arc::clone(&loader);
            async move {
                let Loaded::Content(mesh) = loader.load(tile).await.expect("load") else {
                    unreachable!("terrain loads content");
                };
                mesh
            }
        };
        let (mesh, parent_mesh) = (mesh_of(id).await, mesh_of(parent).await);
        let rect = |level, x, y| {
            let r = GeographicTilingScheme::default().tile_rect(TileCoord::new(level, x, y));
            GeoRect {
                west: r.west,
                south: r.south,
                east: r.east,
                north: r.north,
            }
        };
        let through = UvTransform::between(rect(level, x, y), rect(level - 1, x / 2, y / 2))
            .expect("the tile is in its parent");
        let imagery_level = TERRAIN_LEVEL - 4;
        let ground_of = |tile: TileId, level: u32| {
            let loader = Arc::clone(&loader);
            async move {
                let drape = loader
                    .load_drape(tile, LayerId(0), level)
                    .await
                    .expect("ground drape");
                (tile, drape, UvTransform::IDENTITY)
            }
        };
        let night_of = || loader.load_drape(parent, NIGHT_LAYER, imagery_level - 1);

        // The parent, wearing its own night drape: recorded, and held.
        let up = night_of().await.expect("the parent's night drape");
        assert!(!up.withheld, "nothing held yet");
        let parent_tile = finished_wearing(
            &parent_mesh,
            parent,
            &[
                ground_of(parent, imagery_level - 1).await,
                (parent, up.clone(), UvTransform::IDENTITY),
            ],
            &provenance,
        );
        assert_eq!(parent_tile.night_drape(), Some(up.identity));
        // The tile wearing it, as it would be had the loader composed it.
        let own_ground = ground_of(id, imagery_level).await;
        let composed = finished_wearing(
            &mesh,
            id,
            &[own_ground.clone(), (parent, up.clone(), through)],
            &provenance,
        );
        packed.hold(parent.0, up.identity);

        // Asked again, it is withheld: the tile wears it from the record.
        let again = night_of().await.expect("the parent's night drape again");
        assert!(again.withheld, "the pack holds the parent's");
        let worn = finished_wearing(
            &mesh,
            id,
            &[own_ground, (parent, again, through)],
            &provenance,
        );
        assert_eq!(
            worn.night,
            Some(TileNight::HeldThrough {
                drape: composed.night_drape().expect("a night drape"),
                ancestor: tuile_pack::HeldNight {
                    tile: parent.0,
                    drape: up.identity,
                },
                uv: through,
            }),
            "made from the parent's record, under the composed one's identity"
        );
        let Some(TileNight::Placed { placements, .. }) = composed.night.clone() else {
            panic!("a night drape named: {:?}", composed.night);
        };
        assert!(!placements.is_empty(), "the parent's drape covers the tile");
        assert_eq!(
            night_pack_of(vec![parent_tile, worn])[1],
            vec![Some(placements)],
            "the placements it has composed"
        );
    });
}
