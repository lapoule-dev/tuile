// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **A bake in three stages is the bake one frame after another, bit for
//! bit — the frames ahead announced or not.**
//!
//! A made-up globe — a relief measured by each terrain tile, one picture
//! for every imagery tile — whose every tile arrives after a wait of its
//! own, different on every run, so that no two sessions see their loads
//! land in the same order. Over it, a camera flies north a kilometre up.
//!
//! Each stage is compared, on two sessions opened alike, with doing its
//! work frame after frame and announcing nothing ahead, written out here
//! as the reference:
//!
//! - settling ([`tuile_bake::settle::settle_each`]), the frames ahead's
//!   tiles loading beside the current one: the same selection every frame,
//!   the same heights read off every ground, bit for bit;
//! - baking ([`tuile_bake::bake::bake_frames`]), the poses ahead announced:
//!   the same pack, byte for byte, and the same selections;
//! - both through a tile store, with scouts fetching the frames past the
//!   announced ones into it ([`tuile_bake::scout::Scout`]): the same
//!   selections, the same heights, the same pack.
//!
//! The views a frame is settled on are a function of the frame alone: what
//! the session holds — its residency, the heights its loads record — is
//! what announcing frames ahead changes, and a view aimed on it would move.

#[path = "../../tuile-terrain/tests/support/mod.rs"]
mod support;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use glam::DVec3;
use support::{encoded, measured, LAT, LON};
use tuile_bake::bake::{
    bake_frames, digest_of_scene, packed_tile, BakeFrames, PackContent, PackedMirror, PoseSource,
    Poses, SceneName,
};
use tuile_bake::settle::{settle_each, Drawn};
use tuile_bake::{Finish, GlobeConfig, GroundDrawer, Session, SourcesHandle, TileCache};
use tuile_core::fetch::Fetched;
use tuile_core::geo::{ecef_to_geodetic, enu_frame, geodetic_to_ecef, Geodetic};
use tuile_core::raster::{ImageryCoord, ImageryProvider, RasterError, TilingScheme};
use tuile_core::storage::ContentStore;
use tuile_core::traversal::ViewStateParams;
use tuile_film::ground::{Ground, Prepare};
use tuile_film::smoothing::{Smooth, DEFAULT_BOUND_M};
use tuile_terrain::{LayerJson, TerrainSource, TerrainSourceError, TileCoord};

/// The finest terrain the made-up source has.
const DEEPEST: u32 = 15;
const VIEWPORT: (f64, f64) = (480.0, 360.0);
const SSE: f64 = 6.0;
const FRAMES: u32 = 10;
/// Places a side the height is read at, each frame.
const GRID: u32 = 12;

/// Differs on every source made, so that two sessions wait differently.
static RUNS: AtomicU64 = AtomicU64::new(1);

/// A number from `x`, well mixed (splitmix64).
fn mixed(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// How long the made-up sources make a tile wait, at most, each tile its
/// own wait.
#[derive(Clone, Copy)]
struct Latency {
    terrain_us: u64,
    imagery_us: u64,
}

impl Latency {
    /// The relief's tiles after up to 12 ms, the pictures at once.
    const QUICK: Self = Self {
        terrain_us: 12_000,
        imagery_us: 0,
    };
}

/// What the made-up sources served: when, and how many bytes, a tile each.
#[derive(Default)]
struct Served(Mutex<Vec<(Instant, usize)>>);

impl Served {
    fn note(&self, bytes: usize) {
        if let Ok(mut served) = self.0.lock() {
            served.push((Instant::now(), bytes));
        }
    }

    fn all(&self) -> Vec<(Instant, usize)> {
        self.0.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

/// A wait of up to `slowest_us`, the one `key` has on `run`.
async fn wait(run: u64, key: u64, slowest_us: u64) {
    if slowest_us > 0 {
        let wait = mixed(run ^ key);
        tokio::time::sleep(Duration::from_micros(wait % slowest_us)).await;
    }
}

/// The relief, every tile after a wait of its own.
struct Relief {
    run: u64,
    slowest_us: u64,
    served: Arc<Served>,
}

#[async_trait::async_trait]
impl TerrainSource for Relief {
    async fn fetch_tile(&self, coord: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
        let key = (u64::from(coord.level) << 58) ^ (coord.x << 29) ^ coord.y;
        wait(self.run, key, self.slowest_us).await;
        if coord.level > DEEPEST {
            return Err(TerrainSourceError::no_such_tile(format!("{coord:?}")));
        }
        let bytes = encoded(&measured(coord, 16));
        self.served.note(bytes.len());
        Ok(Fetched::undated(bytes))
    }
}

/// A 4 × 4 PNG of one colour, for every imagery tile, after a wait of its
/// own.
struct OnePicture {
    run: u64,
    slowest_us: u64,
    served: Arc<Served>,
}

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
        coord: ImageryCoord,
    ) -> Result<Fetched<bytes::Bytes>, RasterError> {
        let key = (u64::from(coord.level) << 58) ^ (coord.x << 29) ^ coord.y;
        wait(self.run, !key, self.slowest_us).await;
        self.served.note(PICTURE.len());
        Ok(Fetched::undated(bytes::Bytes::from_static(&PICTURE)))
    }
}

/// The made-up globe's sources: every session opened on them waits its own
/// waits, and what they serve is noted in one place.
#[derive(Clone)]
struct MadeUp {
    latency: Latency,
    served: Arc<Served>,
}

impl MadeUp {
    fn new(latency: Latency) -> Self {
        Self {
            latency,
            served: Arc::default(),
        }
    }
}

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
        let run = mixed(RUNS.fetch_add(1, Ordering::SeqCst));
        Ok((
            layer,
            Arc::new(Relief {
                run,
                slowest_us: self.latency.terrain_us,
                served: Arc::clone(&self.served),
            }),
        ))
    }

    async fn imagery(&self, _asset: i64) -> Result<Arc<dyn ImageryProvider>, String> {
        Ok(Arc::new(OnePicture {
            run: mixed(RUNS.fetch_add(1, Ordering::SeqCst)),
            slowest_us: self.latency.imagery_us,
            served: Arc::clone(&self.served),
        }))
    }
}

/// A tile store in memory.
#[derive(Default)]
struct Memory(Mutex<HashMap<String, Bytes>>);

#[async_trait::async_trait]
impl ContentStore for Memory {
    async fn get(&self, key: &str) -> Option<Bytes> {
        self.0.lock().ok()?.get(key).cloned()
    }

    async fn put(&self, key: &str, value: Bytes, _: Option<Duration>) {
        if let Ok(mut held) = self.0.lock() {
            held.insert(key.to_string(), value);
        }
    }
}

fn config(finish: Finish) -> GlobeConfig {
    config_over(finish, MadeUp::new(Latency::QUICK), None)
}

/// A globe on `made_up`, through `store` when there is one.
fn config_over(finish: Finish, made_up: MadeUp, store: Option<Arc<Memory>>) -> GlobeConfig {
    let mut config = GlobeConfig::new("");
    config.sources = Some(SourcesHandle(Arc::new(made_up)));
    config.session.traversal.maximum_screen_space_error = SSE;
    config.session.finish = finish;
    config.session.bake_max_size = 128;
    config.tile_cache = store.map(|store| TileCache(store as Arc<dyn ContentStore>));
    config
}

/// The place under frame `i`'s eye, degrees.
fn under(i: u32) -> (f64, f64) {
    (LON + f64::from(i) * 0.0003, LAT + f64::from(i) * 0.0009)
}

/// The camera of frame `i`: flying north-north-east a kilometre up,
/// looking ahead and down.
fn pose(i: u32) -> tuile_tape::Frame {
    let (lon, lat) = under(i);
    let (p, l) = (lat.to_radians(), lon.to_radians());
    let up = DVec3::new(p.cos() * l.cos(), p.cos() * l.sin(), p.sin());
    let north = DVec3::new(-p.sin() * l.cos(), -p.sin() * l.sin(), p.cos());
    let eye = geodetic_to_ecef(Geodetic {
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
}

fn view(f: &tuile_tape::Frame) -> ViewStateParams {
    tuile_bake::pose_view(f, VIEWPORT)
}

/// The views frame `i` is settled on, as a bake settles a camera: its
/// pose, and straight down from its eye.
fn views(i: u32, _: &Session) -> Vec<ViewStateParams> {
    let eye = pose(i);
    let at = ecef_to_geodetic(DVec3::from_array(eye.position));
    let enu = enu_frame(at);
    let nadir = tuile_tape::Frame {
        position: eye.position,
        direction: (-enu.z_axis).to_array(),
        up: enu.y_axis.to_array(),
        fovy: std::f64::consts::FRAC_PI_4,
    };
    vec![view(&eye), view(&nadir)]
}

/// The ground as the render service draws it.
const DRAWN: Drawn = Drawn {
    how: Prepare {
        skirts: true,
        smooth: Smooth::Geometry {
            bound: DEFAULT_BOUND_M,
        },
    },
};

/// The heights of `ground` on a grid of places round the point under
/// frame `i`'s eye, bit for bit.
fn heights(i: u32, ground: &Ground) -> Vec<Option<u64>> {
    let (lon, lat) = under(i);
    let f = |n: u32| (f64::from(n) / f64::from(GRID - 1) - 0.5) * 0.004;
    let mut out = Vec::new();
    for a in 0..GRID {
        for b in 0..GRID {
            let (lon, lat) = ((lon + f(a)).to_radians(), (lat + f(b) + 0.002).to_radians());
            out.push(ground.height_at(lon, lat).map(f64::to_bits));
        }
    }
    out
}

/// Settling, frame after frame, on one thread: the reference.
fn settled_in_turn(session: &mut Session, frames: u32) -> Vec<(u64, Vec<Option<u64>>)> {
    session.keep_ground();
    (0..frames)
        .map(|i| {
            let v = views(i, session);
            session.frame(v).expect("a frame");
            let selection = session.selection_digest().expect("live");
            let ground = session.ground(DRAWN.how).expect("kept");
            (selection, heights(i, &ground))
        })
        .collect()
}

/// Settling in stages, as a bake does.
fn settled_in_stages(session: &mut Session, frames: u32) -> Vec<(u64, Vec<Option<u64>>)> {
    session.keep_ground();
    let numbers: Vec<u32> = (0..frames).collect();
    settle_each(
        session,
        &mut GroundDrawer::new(),
        DRAWN,
        &numbers,
        views,
        |i, ground: &Arc<Ground>| heights(i, ground),
        |_| false,
    )
    .expect("settled")
    .into_iter()
    .map(|s| (s.selection, s.value))
    .collect()
}

fn read(settled: &[(u64, Vec<Option<u64>>)]) -> usize {
    settled
        .iter()
        .map(|(_, h)| h.iter().filter(|h| h.is_some()).count())
        .sum()
}

#[test]
fn settling_in_stages_is_settling_frame_after_frame() {
    let in_turn = settled_in_turn(
        &mut Session::globe(config(Finish::Identity)).expect("a globe"),
        FRAMES,
    );
    let in_stages = settled_in_stages(
        &mut Session::globe(config(Finish::Identity)).expect("a globe"),
        FRAMES,
    );
    assert!(
        read(&in_turn) > (FRAMES * GRID * GRID / 2) as usize,
        "the ground answered"
    );
    assert_eq!(in_stages.len(), in_turn.len());
    for (i, (stages, turn)) in in_stages.iter().zip(&in_turn).enumerate() {
        assert_eq!(stages.0, turn.0, "frame {i}: another selection");
        assert!(stages.1 == turn.1, "frame {i}: other heights");
    }
}

/// Baking frame after frame, as `bake_frames` did before it had stages:
/// the reference. The pack's bytes and each frame's selection.
fn baked_in_turn(
    session: &mut Session,
    packed: &PackedMirror,
    out: &std::path::Path,
    frames: u32,
) -> (Vec<u8>, Vec<u64>) {
    use tuile_pack::{BakedView, PackWriter};
    let poses: Vec<tuile_tape::Frame> = (0..frames).map(pose).collect();
    let mut writer = PackWriter::new(
        String::new(),
        poses[0].position,
        out.with_extension("blob.part"),
    )
    .expect("a writer")
    .culling("full")
    .with_content(tuile_pack::Content::Embedded, "", "")
    .with_night_layer("");
    let mut selections = Vec::new();
    for (n, pose) in poses.iter().enumerate() {
        let frame = session.frame_for_pose(pose, VIEWPORT).expect("a frame");
        selections.push(session.selection_digest().expect("live"));
        let mut open = writer.begin_frame(
            n as u32 + 1,
            BakedView {
                position: pose.position,
                direction: pose.direction,
                up: pose.up,
                viewport_px: [VIEWPORT.0, VIEWPORT.1],
                fovy_rad: pose.fovy,
            },
        );
        for (index, tile) in frame.tiles.iter().enumerate() {
            if open.push_known(tile.tile.0, tile.drape()) {
                continue;
            }
            open.push(
                packed_tile(&frame, index, tile, tuile_pack::Content::Embedded)
                    .expect("a tile for the pack"),
            );
            packed.hold(tile.tile.0, tile.drape());
        }
        open.end();
    }
    writer.set_scene_digest(digest_of_scene(&poses, VIEWPORT, "settings"));
    writer.finish_to(out).expect("written");
    (std::fs::read(out).expect("read"), selections)
}

fn baked_in_stages(
    session: &mut Session,
    packed: &PackedMirror,
    out: &std::path::Path,
    frames: u32,
    source: &mut dyn PoseSource,
) -> (Vec<u8>, Vec<u64>) {
    let outcome = bake_frames(
        session,
        &BakeFrames {
            first: 1,
            last: frames,
            viewport: VIEWPORT,
            out,
            scene: SceneName::OfPoses {
                settings: "settings".into(),
            },
            culling: "full",
            content: &PackContent::embedded(),
            packed,
        },
        source,
    )
    .expect("baked");
    (std::fs::read(out).expect("read"), outcome.selections)
}

/// A session over the made-up globe, its loader told what its bake's pack
/// holds — as a farm's bake is.
fn baking() -> (Session, PackedMirror) {
    baking_over(MadeUp::new(Latency::QUICK), None)
}

/// [`baking`], on `made_up` and through `store` when there is one.
fn baking_over(made_up: MadeUp, store: Option<Arc<Memory>>) -> (Session, PackedMirror) {
    let packed = PackedMirror::new();
    let mut config = config_over(Finish::Pictures, made_up, store);
    config.held_drape = Some(packed.held_drape());
    (Session::globe(config).expect("a globe"), packed)
}

#[test]
fn a_bake_in_stages_writes_the_pack_a_bake_frame_after_frame_writes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (turn, turn_selections) = {
        let (mut session, packed) = baking();
        baked_in_turn(
            &mut session,
            &packed,
            &dir.path().join("in-turn.tuilepack"),
            FRAMES,
        )
    };
    let (stages, stage_selections) = {
        let (mut session, packed) = baking();
        let poses: Vec<tuile_tape::Frame> = (0..FRAMES).map(pose).collect();
        baked_in_stages(
            &mut session,
            &packed,
            &dir.path().join("in-stages.tuilepack"),
            FRAMES,
            &mut Poses(&poses),
        )
    };
    assert_eq!(stage_selections, turn_selections, "another selection");
    assert!(
        turn.len() > 10_000,
        "a pack was written: {} bytes",
        turn.len()
    );
    assert!(stages == turn, "the packs differ");
}

/// Frames enough for scouts to work past the ones announced: the bake
/// announces 8 ahead, and the scouts take the frames after those.
const SCOUTED: u32 = 24;

/// The frames scouts converged so far, in this process.
fn scouted() -> u64 {
    tuile_core::metrics::metrics().scout_frames.get()
}

/// A session over the made-up globe through a tile store of its own.
fn through_a_store(finish: Finish) -> Session {
    let config = config_over(
        finish,
        MadeUp::new(Latency::QUICK),
        Some(Arc::new(Memory::default())),
    );
    Session::globe(config).expect("a globe")
}

#[test]
fn settling_with_scouts_is_settling_frame_after_frame() {
    let in_turn = settled_in_turn(&mut through_a_store(Finish::Identity), SCOUTED);
    let before = scouted();
    let in_stages = settled_in_stages(&mut through_a_store(Finish::Identity), SCOUTED);
    assert!(scouted() > before, "the scouts converged frames");
    assert!(
        read(&in_turn) > (SCOUTED * GRID * GRID / 2) as usize,
        "the ground answered"
    );
    assert_eq!(in_stages.len(), in_turn.len());
    for (i, (stages, turn)) in in_stages.iter().zip(&in_turn).enumerate() {
        assert_eq!(stages.0, turn.0, "frame {i}: another selection");
        assert!(stages.1 == turn.1, "frame {i}: other heights");
    }
}

#[test]
fn a_bake_with_scouts_writes_the_pack_a_bake_frame_after_frame_writes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = || Some(Arc::new(Memory::default()));
    let (turn, turn_selections) = {
        let (mut session, packed) = baking_over(MadeUp::new(Latency::QUICK), store());
        baked_in_turn(
            &mut session,
            &packed,
            &dir.path().join("in-turn.tuilepack"),
            SCOUTED,
        )
    };
    let before = scouted();
    let (stages, stage_selections) = {
        let (mut session, packed) = baking_over(MadeUp::new(Latency::QUICK), store());
        let poses: Vec<tuile_tape::Frame> = (0..SCOUTED).map(pose).collect();
        baked_in_stages(
            &mut session,
            &packed,
            &dir.path().join("in-stages.tuilepack"),
            SCOUTED,
            &mut Poses(&poses),
        )
    };
    assert!(scouted() > before, "the scouts converged frames");
    assert_eq!(stage_selections, turn_selections, "another selection");
    assert!(stages == turn, "the packs differ");
}

/// The frames of the measured bake: twice the frames ahead a bake can
/// fetch for, and more.
const MEASURED_FRAMES: u32 = 48;

/// Sources that answer as a remote one does: every tile, relief and
/// picture, after a wait of up to 80 ms.
const REMOTE: Latency = Latency {
    terrain_us: 80_000,
    imagery_us: 80_000,
};

/// A tape's poses, noting when the bake asks for each: when its frame
/// begins.
struct Noted<'a> {
    tape: Poses<'a>,
    asked: Vec<Instant>,
}

impl PoseSource for Noted<'_> {
    fn pose(&mut self, number: u32, session: &mut Session) -> Result<tuile_tape::Frame, String> {
        self.asked.push(Instant::now());
        self.tape.pose(number, session)
    }

    fn ahead(&mut self, numbers: std::ops::Range<u32>) -> Vec<tuile_tape::Frame> {
        self.tape.ahead(numbers)
    }
}

/// A cold bake through a tile store, over sources that answer as a remote
/// one does, measured with the bake's own instruments: how long its frames
/// waited to converge ([`tuile_core::metrics::Metrics::bake_frame_seconds`]),
/// what the store answered and what it asked of the sources, and what the
/// sources served while each frame was the bake's. Printed, to compare two
/// versions of the bake on the same globe; checked only for the pack, which
/// is the one a bake frame after frame writes over quick sources and no
/// store.
#[test]
fn a_cold_bake_through_a_store_measured() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (reference, reference_selections) = {
        let (mut session, packed) = baking();
        baked_in_turn(
            &mut session,
            &packed,
            &dir.path().join("reference.tuilepack"),
            MEASURED_FRAMES,
        )
    };

    let made_up = MadeUp::new(REMOTE);
    let (mut session, packed) = baking_over(made_up.clone(), Some(Arc::new(Memory::default())));
    let m = tuile_core::metrics::metrics();
    let store_before = [
        m.store_hits.get(),
        m.store_misses.get(),
        m.store_bytes_fetched.get(),
        m.store_bytes_served.get(),
    ];
    let waits_before = m.bake_frame_seconds.count();
    let scouts_before = [m.scout_frames.get(), m.scout_frames_given_up.get()];
    let poses: Vec<tuile_tape::Frame> = (0..MEASURED_FRAMES).map(pose).collect();
    let mut noted = Noted {
        tape: Poses(&poses),
        asked: Vec::new(),
    };
    let began = Instant::now();
    let (baked, selections) = baked_in_stages(
        &mut session,
        &packed,
        &dir.path().join("measured.tuilepack"),
        MEASURED_FRAMES,
        &mut noted,
    );
    let ended = Instant::now();
    let store = [
        m.store_hits.get() - store_before[0],
        m.store_misses.get() - store_before[1],
        m.store_bytes_fetched.get() - store_before[2],
        m.store_bytes_served.get() - store_before[3],
    ];
    let served = made_up.served.all();
    let ms = |at: Instant| at.saturating_duration_since(began).as_secs_f64() * 1e3;

    println!("MEASURED frame began_ms served_tiles served_kib");
    let mut bounds = noted.asked.clone();
    bounds.push(ended);
    for (frame, span) in bounds.windows(2).enumerate() {
        let during: Vec<usize> = served
            .iter()
            .filter(|(at, _)| *at >= span[0] && *at < span[1])
            .map(|(_, bytes)| *bytes)
            .collect();
        println!(
            "MEASURED {:>5} {:>8.0} {:>12} {:>10.1}",
            frame + 1,
            ms(span[0]),
            during.len(),
            during.iter().sum::<usize>() as f64 / 1024.0
        );
    }
    let waits = m.bake_frame_seconds.count() - waits_before;
    let waited_ms = m.bake_frame_seconds.mean_millis() * waits as f64;
    println!(
        "MEASURED wall {:.0} ms; frames converged {waits}, waiting {waited_ms:.0} ms in all, \
         {:.0} ms the longest; sources served {} tiles, {:.1} KiB; store hits {}, misses {}, \
         {:.1} KiB fetched, {:.1} KiB served",
        ms(ended),
        m.bake_frame_seconds.peak_millis(),
        served.len(),
        served.iter().map(|(_, b)| *b).sum::<usize>() as f64 / 1024.0,
        store[0],
        store[1],
        store[2] as f64 / 1024.0,
        store[3] as f64 / 1024.0,
    );
    println!(
        "MEASURED scouts converged {} frames, gave up {}",
        m.scout_frames.get() - scouts_before[0],
        m.scout_frames_given_up.get() - scouts_before[1],
    );

    assert_eq!(selections, reference_selections, "another selection");
    assert!(baked == reference, "the packs differ");
}
