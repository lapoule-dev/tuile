// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **A film baked with a sun keeps its photographs and its relief.**
//!
//! The memory bench's made-up globe, flown into a pack by reference, once
//! without a sun and once with a low one, whose frames also select the
//! relief that casts a shadow into them. That relief is drawn in the sun's
//! map alone and asks for the coarsest imagery only; the ground the camera
//! sees asks for what it asked without a sun. One view that was both the
//! camera and the caster dressed the whole film in the coarsest imagery.
//!
//! What it says: the ground of a frame without a sun is in the same frame
//! with one, as fine or finer, wearing photographs as fine; and what the
//! sun adds wears none past the coarsest levels. What it does not cover: that
//! the tiles added are the ones that cast (`tuile_core::traversal`'s own
//! tests), and the picture the film draws of them.

use super::flight;

use std::collections::BTreeMap;
use std::sync::Arc;

use flight::{pose, MadeUp};
use glam::DVec3;
use tuile_bake::bake::{bake_frames, BakeFrames, PackContent, PackedMirror, PoseSource, SceneName};
use tuile_bake::{Finish, GlobeConfig, Session, SourcesHandle};

const FRAMES: u32 = 4;
const VIEWPORT: (f64, f64) = (960.0, 540.0);
/// The sun's height over the horizon: low, so that relief casts from afar.
const SUN_DEG: f64 = 12.0;
/// The finest imagery ground that only casts may ask for.
const COARSEST: u8 = 4;
/// Levels a picture may differ by: a level once asked for is held while
/// the need stays within half a level of it, and a tile's slope, which the
/// need reads, is known only once its mesh is there.
const HELD_WITHIN: u8 = 1;
/// One tile in this many, at most, may leave the frame with a sun: more
/// ground loaded, more heights known, and a tile at the picture's edge whose
/// volume shrinks out of it.
const GONE_IN: usize = 50;

struct Flown {
    sun: bool,
}

impl PoseSource for Flown {
    fn pose(&mut self, number: u32, _: &mut Session) -> Result<tuile_tape::Frame, String> {
        Ok(pose(number))
    }

    /// Behind the camera, to its left.
    fn sun(&mut self, number: u32) -> Option<DVec3> {
        let frame = pose(number);
        let up = DVec3::from_array(frame.position).normalize();
        let ahead = DVec3::from_array(frame.direction);
        let level = (ahead - up * ahead.dot(up)).normalize();
        let aside = level.cross(up);
        let (rise, along) = SUN_DEG.to_radians().sin_cos();
        self.sun
            .then(|| ((-level - aside).normalize() * along + up * rise).normalize())
    }
}

/// A tile of a frame, by its address in the store: the photographs it wears,
/// by address too.
type Dressed = BTreeMap<(u8, u32, u32), Vec<(u8, u32, u32)>>;

fn baked(sun: bool) -> Vec<Dressed> {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("film.tuilepack");
    let packed = PackedMirror::new();
    let mut config = GlobeConfig::new("");
    config.sources = Some(SourcesHandle(Arc::new(MadeUp { steps: 32 })));
    config.session.traversal.maximum_screen_space_error = 3.0;
    config.session.finish = Finish::Identity;
    config.held_drape = Some(packed.held_drape());
    let mut session = Session::globe(config).expect("a globe");
    let content = PackContent {
        content: tuile_pack::Content::References,
        terrain_layer: "terrain".into(),
        imagery_layer: "imagery".into(),
        night_layer: String::new(),
        substitute_layers: Vec::new(),
        ..PackContent::embedded()
    };
    let order = BakeFrames {
        first: 1,
        last: FRAMES,
        viewport: VIEWPORT,
        out: &out,
        scene: SceneName::Given("sunlit film".into()),
        culling: "full",
        content: &content,
        packed: &packed,
    };
    bake_frames(&mut session, &order, &mut Flown { sun }).expect("baked");
    let bytes = std::fs::read(&out).expect("the pack");
    let pack = tuile_pack::Pack::open(&bytes).expect("a pack");
    (1..=FRAMES).map(|n| dressed(&pack, n)).collect()
}

fn dressed(pack: &tuile_pack::Pack<'_>, number: u32) -> Dressed {
    let address = |t: &tuile_pack::StoreTile| (t.level, t.x, t.y);
    pack.frame(number)
        .expect("a frame")
        .iter()
        .map(|tile| {
            let refs = tuile_pack::refs_of(tile).expect("by reference");
            let mut worn: Vec<_> = refs.imagery.iter().map(|p| address(&p.tile)).collect();
            worn.sort_unstable();
            (address(&refs.terrain), worn)
        })
        .collect()
}

/// Whether `tile` is ground of `of`, at a deeper level.
fn lies_in(tile: &(u8, u32, u32), of: &(u8, u32, u32)) -> bool {
    tile.0 > of.0 && {
        let down = tile.0 - of.0;
        (tile.1 >> down, tile.2 >> down) == (of.1, of.2)
    }
}

fn finest(worn: &[(u8, u32, u32)]) -> u8 {
    worn.iter().map(|p| p.0).max().unwrap_or(0)
}

#[test]
fn a_sun_changes_neither_the_photographs_nor_the_relief_the_camera_sees() {
    let (plain, sunlit) = (baked(false), baked(true));
    let mut added = 0;
    for (n, (plain, sunlit)) in plain.iter().zip(&sunlit).enumerate() {
        let nearest = plain.values().map(|w| finest(w)).max().expect("a tile");
        assert!(nearest >= 14, "frame {n}: photographs at level {nearest}");
        let (mut replaced, mut gone) = (0, Vec::new());
        for (tile, worn) in plain {
            match sunlit.get(tile) {
                Some(with_a_sun) => {
                    assert!(
                        finest(with_a_sun).abs_diff(finest(worn)) <= HELD_WITHIN,
                        "frame {n}: {tile:?} wears {with_a_sun:?} with a sun, {worn:?} without"
                    );
                }
                // A coarse tile the camera sees a corner of, cut finer where
                // the rest of it casts.
                None if sunlit.keys().any(|t| lies_in(t, tile)) => replaced += 1,
                None => gone.push(*tile),
            }
        }
        assert!(
            gone.len() * GONE_IN <= plain.len(),
            "frame {n}: drawn no more once there is a sun: {gone:?}"
        );
        // Under a tile cut finer, some of what is new is on screen.
        let new = |t: &(u8, u32, u32)| !plain.keys().any(|of| t == of || lies_in(t, of));
        for (tile, worn) in sunlit.iter().filter(|(t, _)| new(t)) {
            added += 1;
            assert!(
                finest(worn) <= COARSEST,
                "frame {n}: {tile:?}, which only casts, wears {worn:?}"
            );
        }
        eprintln!(
            "frame {n}: {} tiles without a sun, {} with one, {replaced} cut finer, {} gone",
            plain.len(),
            sunlit.len(),
            gone.len()
        );
    }
    assert!(added > 0, "a low sun brings in relief that casts");
}
