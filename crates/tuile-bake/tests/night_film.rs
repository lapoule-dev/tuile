// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **A night film's bake drapes the night lights as one more layer, each
//! record once.**
//!
//! The memory bench's made-up globe, flown as a farm's bake flies it into a
//! pack by reference, once without a night layer and once with one — night
//! lights the store describes everywhere, on their own geographic grid.
//! The flight goes out and comes back over the same ground, and nothing is
//! kept between frames: the tiles of the way out are let go, delivered
//! again on the way back, and the loader asks the pack, before composing
//! anything, what it holds already.
//!
//! What it says: the night film selects what the dark one does, and its
//! ground is the dark film's, record for record — the night never touches
//! it; every tile of every frame wears a night drape; and the loader
//! withholds night drapes as well as ground ones, which it can only do if
//! the bake told it of each night record as it chose it.
//!
//! The drapes withheld are read off the process's counter: this file holds
//! one test, so nothing else counts in it. What it does not cover: which
//! drapes were withheld — only that the night film withholds more than the
//! dark one, which selects the same tiles and so the same ground.

#[path = "bake_memory_support/mod.rs"]
mod flight;
#[path = "../../tuile-terrain/tests/support/mod.rs"]
mod support;

use std::sync::Arc;

use flight::{pose, MadeUp};
use tuile_bake::bake::{bake_frames, BakeFrames, PackContent, PackedMirror, Poses, SceneName};
use tuile_bake::{Finish, GlobeConfig, NightSource, Session, SourcesHandle};
use tuile_core::fetch::Fetched;
use tuile_core::raster::{ImageryCoord, ImageryProvider, RasterError, TilingScheme};

const FRAMES: u32 = 12;
/// Frames of the bench's flight between two of this one's: far enough that
/// the ground under the start leaves the view before the way back.
const STRIDE: u32 = 6;
const VIEWPORT: (f64, f64) = (960.0, 540.0);
/// The night layer's asset: its namespace in the tile cache.
const NIGHT_ASSET: i64 = 7;

/// Night lights the store describes without their bytes, on the grid a
/// store keeps them on: tiles of 320 texels, levels 3 to 7.
struct NightDescribed;

#[async_trait::async_trait]
impl ImageryProvider for NightDescribed {
    fn tiling_scheme(&self) -> TilingScheme {
        TilingScheme {
            tile_size: 320,
            minimum_level: 3,
            maximum_level: 7,
            ..TilingScheme::geographic()
        }
    }

    async fn fetch_tile_bytes(
        &self,
        coord: ImageryCoord,
    ) -> Result<Fetched<bytes::Bytes>, RasterError> {
        Err(RasterError::Image(format!(
            "{coord:?}: described, never fetched"
        )))
    }

    async fn fetch_tile_stamp(&self, coord: ImageryCoord) -> tuile_core::storage::Stamp {
        tuile_core::storage::Stamp::Present(tuile_core::storage::ValueStamp {
            digest: !(u64::from(coord.level) << 48 ^ coord.x << 24 ^ coord.y),
            width: 320,
            height: 320,
        })
    }
}

/// What one bake gave: its pack, its selections, and how many drapes the
/// loader withheld while it ran.
struct Baked {
    pack: Vec<u8>,
    selections: Vec<u64>,
    withheld: u64,
}

/// The flight baked into a pack by reference, with `night` lights or none.
fn baked(night: Option<NightSource>, out: &std::path::Path) -> Baked {
    let packed = PackedMirror::new();
    let mut config = GlobeConfig::new("");
    config.sources = Some(SourcesHandle(Arc::new(MadeUp { steps: 32 })));
    config.session.traversal.maximum_screen_space_error = 3.0;
    config.session.finish = Finish::Identity;
    config.held_drape = Some(packed.held_drape());
    // Nothing kept: a tile that leaves the view is delivered again.
    config.session.release_beyond = Some(0);
    let night_layer = match night {
        Some(_) => "night".to_string(),
        None => String::new(),
    };
    config.night = night;
    let mut session = Session::globe(config).expect("a globe");
    let content = PackContent {
        content: tuile_pack::Content::References,
        terrain_layer: "terrain".into(),
        imagery_layer: "imagery".into(),
        night_layer,
    };
    let poses: Vec<tuile_tape::Frame> = (0..FRAMES).map(|i| pose(out_and_back(i))).collect();
    let withheld = || tuile_core::metrics::metrics().drapes_withheld.get();
    let before = withheld();
    let outcome = bake_frames(
        &mut session,
        &BakeFrames {
            first: 1,
            last: FRAMES,
            viewport: VIEWPORT,
            out,
            scene: SceneName::Given("night film".into()),
            culling: "full",
            content: &content,
            packed: &packed,
        },
        &mut Poses(&poses),
    )
    .expect("baked");
    Baked {
        pack: std::fs::read(out).expect("the pack"),
        selections: outcome.selections,
        withheld: withheld() - before,
    }
}

/// The bench flight's frame at this one's frame `i`: out for half the film,
/// then back the way it came.
fn out_and_back(i: u32) -> u32 {
    STRIDE * i.min(FRAMES - 1 - i)
}

/// Each frame's tiles, by their ground record: id, drape and references.
fn grounds(pack: &tuile_pack::Pack<'_>) -> Vec<Vec<String>> {
    (1..=FRAMES)
        .map(|n| {
            pack.frame(n)
                .expect("a frame")
                .iter()
                .map(|t| format!("{} {:x} {:?}", t.id(), t.drape(), tuile_pack::refs_of(t)))
                .collect()
        })
        .collect()
}

#[test]
fn a_night_film_drapes_its_lights_as_a_layer_each_record_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let dark = baked(None, &dir.path().join("dark.tuilepack"));
    let lit = baked(
        Some(NightSource {
            asset: NIGHT_ASSET,
            provider: Arc::new(NightDescribed),
        }),
        &dir.path().join("lit.tuilepack"),
    );
    eprintln!(
        "drapes withheld: {} dark, {} lit",
        dark.withheld, lit.withheld
    );
    assert_eq!(lit.selections, dark.selections, "the same tiles selected");
    let (dark_pack, lit_pack) = (
        tuile_pack::Pack::open(&dark.pack).expect("the dark pack"),
        tuile_pack::Pack::open(&lit.pack).expect("the lit pack"),
    );
    assert_eq!(
        grounds(&lit_pack),
        grounds(&dark_pack),
        "the same ground, record for record"
    );
    assert_eq!(lit_pack.night_layer(), Some("night"));
    for n in 1..=FRAMES {
        let night = lit_pack.night_of(n).expect("the frame's night");
        assert!(!night.is_empty(), "frame {n} selected tiles");
        assert!(
            night
                .iter()
                .all(|t| t.as_ref().is_some_and(|p| !p.is_empty())),
            "frame {n}: every tile wears night lights"
        );
        assert!(
            dark_pack
                .night_of(n)
                .expect("none")
                .iter()
                .all(Option::is_none),
            "frame {n}: the dark film wears none"
        );
    }
    assert!(
        dark.withheld > 0,
        "tiles were delivered again on the way back"
    );
    assert!(
        lit.withheld > dark.withheld,
        "night drapes withheld too: {} lit, {} dark",
        lit.withheld,
        dark.withheld
    );
}
