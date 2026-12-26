// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **A bake by identity is the one recorded, bit for bit.**
//!
//! The memory bench's made-up globe — terrain tiles with their skirts'
//! edges and their normals, imagery described and never fetched — flown as
//! a farm's bake flies it: a survey that settles each frame and reads its
//! ground, then the bake's own frames into a pack by reference, on one
//! session that keeps little between frames, so that tiles are let go and
//! delivered again.
//!
//! What it says, one `IDENTITY` line: the scene's digest, each frame's
//! selection as the survey and the bake converged on it, each frame's
//! ground (heights read on a grid round the point under the eye, every
//! bit), and the pack's sha256. The line is compared with the one recorded
//! before the bake's memory was cut down: a change that keeps fewer bytes
//! must keep every one of these.
//!
//! `BAKE_IDENTITY_RECORD=1` prints the line without comparing it, to record
//! it again when what a bake makes is meant to change.

#[path = "bake_memory_support/mod.rs"]
mod flight;
#[path = "../../tuile-terrain/tests/support/mod.rs"]
mod support;

use std::sync::Arc;

use flight::{knob, pose, MadeUp, DRAWN};
use support::{LAT, LON};
use tuile_bake::bake::{bake_frames, BakeFrames, PackContent, PackedMirror, Poses, SceneName};
use tuile_bake::settle::settle_each;
use tuile_bake::{pose_view, Finish, GlobeConfig, GroundDrawer, Session, SourcesHandle};
use tuile_film::ground::Ground;

/// What the probe recorded on the bake as it was before its memory was cut
/// down (stack #218, on #217): the line every change must give back.
///
/// Recorded again once the geometry's `sin`/`cos`/`atan2`/`tan`/`log2` were
/// libm's rather than the platform's: Apple's libm and glibc differ in their
/// last bits, so the line first recorded on Linux had never held on a Mac.
/// The same line now comes out of both, bit for bit.
///
/// Recorded again after the budget's deliberate changes of 2026-11-24 —
/// the screen-space error priced by view depth (#323), a fine tile let go
/// only once its replacement is whole (#324), the compression of what
/// lasts (#312): the survey's and the bake's selections and so the pack
/// move; every frame's ground is the same, bit for bit.
/// And again with the skirts at the references' rule (`LEVELS_OF_REACH`
/// 0): the pack's skirt depths move, so its digest; its size, the
/// selections and every frame's ground are the same.
/// And again with each terrain tile's volume made of its parent's decoded
/// height range rather than the global -1000..9000 m: the
/// eye no longer sits inside the column over the ground under it, so that
/// ground is no longer refined to the bottom of the tree. 248 tiles a frame
/// become about 120, the deepest level 19 becomes 16, the pack 247 472
/// bytes becomes 81 384; the selections, the pack and every frame's ground
/// (read from coarser tiles) move. The same line came out of every run.
/// And again once smoothing set each new vertex on the ground its edge
/// means — the height its ends stand at, over the ellipsoid under the
/// chord's middle — rather than on the chord: on these fine tiles the two
/// differ by the chord's sag, millimetres, so every frame's ground moves in
/// its last bits; the selections, the pack and its size are the same.
/// And again once a terrain tile's origin is the lattice point nearest its
/// centre (`tuile_core::stitch::LATTICE`, for seams closed without skirts):
/// every tile's origin moves by two metres at most along each axis, so the
/// pack's bytes — the same count of them — and every frame's ground, read off meshes
/// narrowed to `f32` about another origin, move in their last bits; the
/// survey's and the bake's selections are the same.
/// And again once Web Mercator's outer rows are placed by their true
/// rectangle, only their coverage reaching the pole: the coarse rows over
/// this flight (level 1's first row spans the equator to the limit) had been
/// placed as if they reached the pole, a few degrees off at 52°N. The
/// pack's drapes move, so its digest; its size, the selections and every
/// frame's ground are the same.
/// And again once the finest tile with a vertex at a point decides it (the
/// stitch's rule): the ground read along a seam is the finer tile's. Of the
/// 768 heights the survey reads, 391 move, by 0.19 m at most and 17 by more
/// than a centimetre; the pack, the scene and every selection are the same.
/// And again once a terrain tile not decoded yet may stand eight of its
/// ancestor's errors out of that ancestor's range rather than two
/// (`ERRORS_ALLOWED`): the volumes of the tiles under a guess are taller, so
/// a few more pass the culling. The survey's and the bake's selections move,
/// four frames' ground with them, and the pack grows from 81 384 bytes to
/// 82 128; the scene is the same.
const RECORDED: &str = concat!(
    "{\"frames\":12,\"viewport\":[960,540],\"scene\":\"cb6dbb6b0f25b499\",\"pack_sha256\":\"093",
    "4ed2075bc33c0747b31cd643629455af0e90ad1e0ae8e0479796811e89d70\",\"pack_bytes\":82128,\"sur",
    "vey_selections\":[\"bb87ce1fe0660525\",\"dc515184cb040bb2\",\"63b4c6c3612ccd98\",\"dfd54d6",
    "da5550ef3\",\"6e0e8ed4142ee958\",\"af773baa05b6da9f\",\"8ddedd5ee8123123\",\"8ddedd5ee8123",
    "123\",\"060ea94b45a88b7a\",\"13401b1fae31fad6\",\"6011ec1a3563133c\",\"6011ec1a3563133c\"]",
    ",\"grounds\":[\"f31d372465b8ec13\",\"8e8bd02e2759e6fd\",\"827106de6f6d7403\",\"c6271c20c2a",
    "6e800\",\"76ccbf5f1f2890bd\",\"5d2ad1474830329d\",\"32a8115ac62dea25\",\"d12d80fba07a33ed",
    "\",\"b15e74a5af196b9a\",\"55243ea8a5b7552d\",\"9fba99e1feb3d26e\",\"ae3546cb698eaac9\"],\"",
    "bake_selections\":[\"0b23794a1d870705\",\"bc66d487f400b01a\",\"387a0093ab606720\",\"45230d",
    "bef581d3b3\",\"be1f896004012b7b\",\"af773baa05b6da9f\",\"8ddedd5ee8123123\",\"8ddedd5ee812",
    "3123\",\"060ea94b45a88b7a\",\"13401b1fae31fad6\",\"6011ec1a3563133c\",\"6011ec1a3563133c\"",
    "]}",
);

/// Places a side the ground's height is read at, each frame.
const GRID: u32 = 8;

/// Every bit of the heights of `ground` on a grid round the point under
/// frame `i`'s eye.
fn ground_digest(i: u32, ground: &Ground) -> u64 {
    let lat = LAT + f64::from(i) * 0.00036;
    let f = |n: u32| (f64::from(n) / f64::from(GRID - 1) - 0.5) * 0.004;
    let mut bits = Vec::new();
    for a in 0..GRID {
        for b in 0..GRID {
            let (lon, lat) = ((LON + f(a)).to_radians(), (lat + f(b) + 0.002).to_radians());
            bits.push(ground.height_at(lon, lat).map_or(u64::MAX, f64::to_bits));
        }
    }
    in_order(&bits)
}

/// FNV-1a over `values` in their order (`determinism::digest` sorts).
fn in_order(values: &[u64]) -> u64 {
    values
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .fold(0xcbf2_9ce4_8422_2325, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
}

fn hex(digests: &[u64]) -> String {
    digests
        .iter()
        .map(|d| format!("\"{d:016x}\""))
        .collect::<Vec<_>>()
        .join(",")
}

#[test]
fn a_bake_by_identity_is_the_one_recorded() {
    let frames: u32 = knob("BAKE_IDENTITY_FRAMES", 12);
    let viewport = (
        knob("BAKE_IDENTITY_WIDTH", 960.0),
        knob("BAKE_IDENTITY_HEIGHT", 540.0),
    );
    let packed = PackedMirror::new();
    let mut config = GlobeConfig::new("");
    config.sources = Some(SourcesHandle(Arc::new(MadeUp { steps: 32 })));
    config.session.traversal.maximum_screen_space_error = 3.0;
    config.session.finish = Finish::Identity;
    config.held_drape = Some(packed.held_drape());
    // Little kept between frames: tiles are let go and delivered again.
    config.session.release_beyond = Some(knob("BAKE_IDENTITY_KEEP_MIB", 48u64) << 20);
    let mut session = Session::globe(config).expect("a globe");
    session.keep_ground();
    let mut drawer = GroundDrawer::new();

    // The survey: each frame settled, its ground read.
    let numbers: Vec<u32> = (0..frames).collect();
    let surveyed = settle_each(
        &mut session,
        &mut drawer,
        DRAWN,
        &numbers,
        |i, _: &Session| vec![pose_view(&pose(i), viewport)],
        |i, ground: &Arc<Ground>| ground_digest(i, ground),
        |_| false,
    )
    .expect("settled");
    let survey_selections: Vec<u64> = surveyed.iter().map(|s| s.selection).collect();
    let grounds: Vec<u64> = surveyed.iter().map(|s| s.value).collect();

    // The bake, into a pack by reference.
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("probe.tuilepack");
    let poses: Vec<tuile_tape::Frame> = (0..frames).map(pose).collect();
    let content = PackContent {
        content: tuile_pack::Content::References,
        terrain_layer: "terrain".into(),
        imagery_layer: "imagery".into(),
        night_layer: String::new(),
        substitute_layers: Vec::new(),
    };
    let outcome = bake_frames(
        &mut session,
        &BakeFrames {
            first: 1,
            last: frames,
            viewport,
            out: &out,
            scene: SceneName::OfPoses {
                settings: "identity probe".into(),
            },
            culling: "full",
            content: &content,
            packed: &packed,
        },
        &mut Poses(&poses),
    )
    .expect("baked");
    let pack = std::fs::read(&out).expect("the pack");
    // Every tile record, one line each, when asked: to tell two packs apart.
    if let Ok(dump) = std::env::var("BAKE_IDENTITY_DUMP") {
        let opened = tuile_pack::Pack::open(&pack).expect("a pack");
        let mut lines = Vec::new();
        for n in 1..=frames {
            for t in opened.frame(n).expect("a frame") {
                lines.push(format!(
                    "{n} {} {:x} {} {} {:?} {:?} {:?}",
                    t.id(),
                    t.drape(),
                    t.vertex_count(),
                    t.index_count(),
                    t.origin_ecef().map(|v| v.iter().collect::<Vec<_>>()),
                    t.base_color_factor().map(|v| v.iter().collect::<Vec<_>>()),
                    tuile_pack::refs_of(&t),
                ));
            }
        }
        std::fs::write(dump, lines.join("\n")).expect("dumped");
    }
    let sha256 = {
        use sha2::Digest;
        sha2::Sha256::digest(&pack)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };

    let line = format!(
        "{{\"frames\":{frames},\"viewport\":[{},{}],\"scene\":\"{}\",\"pack_sha256\":\"{sha256}\",\"pack_bytes\":{},\
\"survey_selections\":[{}],\"grounds\":[{}],\"bake_selections\":[{}]}}",
        viewport.0,
        viewport.1,
        outcome.scene,
        pack.len(),
        hex(&survey_selections),
        hex(&grounds),
        hex(&outcome.selections),
    );
    eprintln!("IDENTITY {line}");
    assert!(
        grounds
            .iter()
            .all(|g| *g != in_order(&[u64::MAX; (GRID * GRID) as usize])),
        "every frame's ground answered"
    );
    let default_flight = frames == 12 && viewport == (960.0, 540.0);
    if std::env::var_os("BAKE_IDENTITY_RECORD").is_none() && default_flight {
        assert_eq!(line, RECORDED, "the bake is not the one recorded");
    }
}
