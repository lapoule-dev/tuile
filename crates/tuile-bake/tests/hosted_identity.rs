// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **The same film is the same pack, on a machine and in a browser's wasm.**
//!
//! One made-up globe — a relief measured by each terrain tile, imagery
//! described and never fetched — flown by one camera, and baked by
//! reference with [`tuile_bake::hosted::bake_over`]. The pack's sha256 is
//! compared with the one recorded: natively in the `test` job, and in
//! WebAssembly under node in the `wasm` job, where it is this very file that
//! runs. Natively it is compared too with the pack the machine's own shell
//! bakes of the same film ([`tuile_bake::Session`] and `bake_frames`: tokio,
//! threads and files), byte for byte.
//!
//! What it does not say: anything of a browser's memory or of its workers —
//! every job runs where it is handed over.

use tuile_terrain_fixtures as support;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use glam::DVec3;
use support::{encoded, measured, LAT, LON};
use tuile_bake::hosted::{bake_over, Film, Host, Over, Packed};
use tuile_bake::{Cancel, PackContent, SceneName, Tuning};
use tuile_core::budget::Micros;
use tuile_core::fetch::Fetched;
use tuile_core::geo::{geodetic_to_ecef, Geodetic};
use tuile_core::raster::{ImageryCoord, ImageryProvider, RasterError, TilingScheme};
use tuile_core::storage::{Stamp, ValueStamp};
use tuile_core::traversal::Config;
use tuile_planetary::Sources;
use tuile_terrain::{LayerJson, TerrainSource, TerrainSourceError, TileCoord};

#[cfg(target_arch = "wasm32")]
use wasm_bindgen_test::wasm_bindgen_test as test;

/// The pack's sha256 and size, as every target makes it.
const RECORDED: (&str, usize) = (
    "eac8cfc9927888f33da6fb56d06a36c00a9c0682f562b8e15fa23e243b5edaa3",
    69_176,
);

const FRAMES: u32 = 8;
const VIEWPORT: (f64, f64) = (960.0, 540.0);
const SSE: f64 = 4.0;
const BAKE_MAX: u32 = 2048;
/// The finest terrain the made-up source has.
///
/// Deep enough that division, which stops [`tuile_terrain::tree::REACH_PAST_DATA`]
/// levels past a source's data, still reaches the levels this film's camera
/// asks for seven hundred metres up: a frame is a many-tile frame, which is
/// what [`a_film_is_the_pack_recorded_on_every_target`] reads it for.
const DEEPEST: u32 = 18;

struct Relief;

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl TerrainSource for Relief {
    async fn fetch_tile(&self, coord: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
        if coord.level > DEEPEST {
            return Err(TerrainSourceError::no_such_tile(format!("{coord:?}")));
        }
        Ok(Fetched::undated(encoded(&measured(coord, 16))))
    }
}

/// Imagery a store describes without its bytes.
struct Described;

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl ImageryProvider for Described {
    fn tiling_scheme(&self) -> TilingScheme {
        TilingScheme::web_mercator()
    }

    async fn fetch_tile_bytes(
        &self,
        coord: ImageryCoord,
    ) -> Result<Fetched<bytes::Bytes>, RasterError> {
        Err(RasterError::Image(format!(
            "{coord:?}: described, never fetched"
        )))
    }

    async fn fetch_tile_stamp(&self, coord: ImageryCoord) -> Stamp {
        Stamp::Present(ValueStamp {
            digest: (u64::from(coord.level) << 48) ^ (coord.x << 24) ^ coord.y,
            width: 256,
            height: 256,
        })
    }
}

struct MadeUp;

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl Sources for MadeUp {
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
        Ok(Arc::new(Described))
    }
}

/// The camera of frame `i`: seven hundred metres up, flying north, looking
/// ahead and down. With libm, the same bits on every target.
fn pose(i: u32) -> tuile_tape::Frame {
    let (p, l) = ((LAT + f64::from(i) * 0.0005).to_radians(), LON.to_radians());
    let (sp, cp, sl, cl) = (libm::sin(p), libm::cos(p), libm::sin(l), libm::cos(l));
    let up = DVec3::new(cp * cl, cp * sl, sp);
    let north = DVec3::new(-sp * cl, -sp * sl, cp);
    let eye = geodetic_to_ecef(Geodetic {
        lon: l,
        lat: p,
        height: 700.0,
    });
    let direction = (north - up * 0.45).normalize();
    tuile_tape::Frame {
        position: eye.to_array(),
        direction: direction.to_array(),
        up: (-direction.cross(north.cross(up)).normalize()).to_array(),
        fovy: std::f64::consts::FRAC_PI_4,
    }
}

fn poses() -> Vec<tuile_tape::Frame> {
    (0..FRAMES).map(pose).collect()
}

fn content() -> PackContent {
    PackContent {
        content: tuile_pack::Content::References,
        terrain_layer: "asset-1".into(),
        imagery_layer: "asset-2".into(),
        ..PackContent::embedded()
    }
}

fn film(cancel: Cancel) -> Film {
    Film {
        poses: poses(),
        suns: Vec::new(),
        frames: (1, FRAMES),
        viewport: VIEWPORT,
        scene: SceneName::OfPoses {
            settings: "hosted identity".into(),
        },
        culling: "full".into(),
        content: content(),
        traversal: Config {
            maximum_screen_space_error: SSE,
            ..Config::default()
        },
        tuning: Tuning::default(),
        max_level: None,
        bake_max_size: BAKE_MAX,
        terrain_errors_allowed: tuile_terrain::tree::ERRORS_ALLOWED,
        release_beyond: Some(48 << 20),
        cancel,
    }
}

fn over() -> Over {
    Over {
        sources: Arc::new(MadeUp),
        terrain: 1,
        imagery: Some(2),
        night: None,
        cache: None,
    }
}

/// A host with nobody to work for it, whose time is counted: a microsecond
/// each time it is read. A frame has all the time it wants.
fn host() -> Host {
    let ticks = AtomicU64::new(0);
    Host {
        work: tuile_core::offload::inline(),
        clock: Arc::new(move || Micros(ticks.fetch_add(1, Ordering::Relaxed))),
        after: Arc::new(|_| Box::pin(std::future::pending())),
        breather: None,
    }
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The film baked with nothing to wait for: everything is done where it is
/// asked for, so the future is ready the first time it is polled through.
fn baked() -> Packed {
    let bake = bake_over(film(Cancel::new()), over(), host());
    polled(bake).expect("baked")
}

/// Polls `future` until it is ready: nothing here waits on anything but
/// itself, so a poll is always worth doing again.
fn polled<T>(future: impl std::future::Future<Output = T>) -> T {
    let mut future = std::pin::pin!(future);
    let mut cx = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
    for _ in 0..1_000_000 {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return value;
        }
    }
    unreachable!("a bake that waits on nothing did not end")
}

#[test]
fn a_film_is_the_pack_recorded_on_every_target() {
    let packed = baked();
    let pack = tuile_pack::Pack::open(&packed.bytes).expect("a pack");
    assert_eq!(pack.scene_digest(), packed.scene);
    let frame = pack.frame(FRAMES).expect("the last frame");
    let tiles = frame.len();
    assert!(tiles > 20, "a frame of {tiles} tiles is no globe");
    // And beside the count, the depth it is a count of: division carries on
    // [`tuile_terrain::tree::REACH_PAST_DATA`] levels past the source's data and
    // stops there, so this is the finest tile a frame can hold. A count that
    // falls because the tree stopped dividing earlier says so here first.
    let deepest = frame
        .iter()
        .filter_map(|tile| tile.terrain().map(|of| u32::from(of.level())))
        .max();
    assert_eq!(
        deepest,
        Some(DEEPEST + tuile_terrain::tree::REACH_PAST_DATA),
        "the frame does not reach the deepest level the tree allows"
    );
    assert_eq!(
        (sha256(&packed.bytes).as_str(), packed.bytes.len()),
        RECORDED,
        "another pack than the one recorded"
    );
}

/// Cancelled, it fails rather than give back a pack short of frames.
#[test]
fn a_bake_cancelled_gives_no_pack() {
    let cancel = Cancel::new();
    cancel.cancel();
    let bake = bake_over(film(cancel), over(), host());
    let failed = polled(bake).expect_err("cancelled");
    assert!(failed.starts_with("frame 1:"), "{failed}");
}

/// The machine's shell, over the same film: tokio, its pools, its files.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_machine_s_shell_bakes_the_same_bytes() {
    use tuile_bake::bake::{bake_frames, BakeFrames, PackedMirror, Poses};
    use tuile_bake::{Finish, GlobeConfig, Session, SourcesHandle};

    let packed = PackedMirror::new();
    let mut config = GlobeConfig::new("");
    config.sources = Some(SourcesHandle(Arc::new(MadeUp)));
    config.held_drape = Some(packed.held_drape());
    config.session.traversal.maximum_screen_space_error = SSE;
    config.session.finish = Finish::Identity;
    config.session.bake_max_size = BAKE_MAX;
    config.session.release_beyond = Some(48 << 20);
    let mut session = Session::globe(config).expect("a globe");
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("p.tuilepack");
    let outcome = bake_frames(
        &mut session,
        &BakeFrames {
            first: 1,
            last: FRAMES,
            viewport: VIEWPORT,
            out: &out,
            scene: SceneName::OfPoses {
                settings: "hosted identity".into(),
            },
            culling: "full",
            content: &content(),
            packed: &packed,
        },
        &mut Poses(&poses()),
    )
    .expect("baked");
    let hosted = baked();
    assert_eq!(outcome.selections, hosted.selections, "another selection");
    assert!(
        std::fs::read(&out).expect("read") == hosted.bytes,
        "the packs differ"
    );
}
