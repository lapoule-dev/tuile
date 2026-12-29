// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A film started in a page from a scene document: a scene a film cannot
//! show comes back through the film's end, naming its node, before anything
//! is downloaded, and its host hears nothing it did not do.
//!
//! What it does not say: anything of a film baked and rendered from real
//! sources (that is `part.rs` for the render, `tuile-bake`'s
//! `hosted_identity` for the bake).

#![cfg(target_arch = "wasm32")]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use tuile_core::storage::ContentStore;
use tuile_film::Hosted;
use tuile_film_web::film::{start, Ground, Job, Progress};
use tuile_film_web::kept::{KeptTiles, OpfsKept};
use tuile_film_web::part::Encoding;
use tuile_film_web::webcodecs::Video;
use tuile_repository::TileRepository;
use tuile_terrain::{LayerJson, TerrainSource};
use wasm_bindgen_test::{wasm_bindgen_test, wasm_bindgen_test_configure};

wasm_bindgen_test_configure!(run_in_browser);

/// Sources that have nothing: asked, they fail.
struct Nothing;

#[async_trait(?Send)]
impl tuile_planetary::Sources for Nothing {
    async fn terrain(&self, asset: i64) -> Result<(LayerJson, Arc<dyn TerrainSource>), String> {
        Err(format!("asset {asset}: asked"))
    }
    async fn imagery(
        &self,
        asset: i64,
    ) -> Result<Arc<dyn tuile_core::raster::ImageryProvider>, String> {
        Err(format!("asset {asset}: asked"))
    }
}

#[wasm_bindgen_test]
async fn a_scene_a_film_cannot_show_is_refused_at_its_node() {
    let document = tuile_scene::from_json("{}").expect("a scene");
    let job = Job {
        document,
        fps: 30.0,
        size: [64, 48],
        supersample: 1,
        encoding: Encoding {
            video: Video::Av1,
            bits_per_second: 500_000.0,
            key_every: 60,
        },
        name: format!("refused-{}", js_sys::Date::now()),
        atmosphere: true,
        shadow: Some(0.7),
        night_ev: Some(4.0),
    };
    let ground = Ground {
        sources: Arc::new(Nothing),
        terrain: 1,
        imagery: Some(2),
        store: None,
    };
    let heard = Rc::new(RefCell::new(Vec::new()));
    let running = {
        let heard = heard.clone();
        start(job, Hosted::default(), ground, move |p: Progress| {
            heard.borrow_mut().push(p)
        })
    };
    let refused = running.done().await.expect_err("refused");
    assert!(refused.contains("/camera"), "{refused}");
    assert!(heard.borrow().is_empty(), "{:?}", heard.borrow());
}

/// What a bake kept as it downloaded is read back as a store's layers: the
/// same bytes, a relief's and an imagery's each under its own name, the
/// source's "nothing here" as no tile.
#[wasm_bindgen_test]
async fn the_tiles_a_bake_kept_are_read_back_as_a_store_s() {
    let kept = Arc::new(
        OpfsKept::open(&format!(
            "tuile-film-web/kept-tiles-{}",
            js_sys::Date::now()
        ))
        .await
        .expect("kept"),
    );
    // As the bake's caches write them.
    kept.put(
        "mesh/asset-1/9/3/4",
        bytes::Bytes::from_static(b"quantized"),
        None,
    )
    .await;
    let png = [0x89, b'P', b'N', b'G', 1, 2, 3];
    kept.put(
        "img/asset-2/9/3/4",
        bytes::Bytes::copy_from_slice(&png),
        None,
    )
    .await;
    kept.put("img/asset-2/9/3/5", tuile_core::storage::ABSENT, None)
        .await;
    let tiles = KeptTiles::new(kept)
        .terrain("asset-1")
        .imagery("asset-2", false);

    let names: Vec<String> = tiles.layers().into_iter().map(|l| l.name).collect();
    assert_eq!(names, ["asset-1", "asset-2"]);
    let relief = tiles
        .tile("asset-1", 9, 3, 4)
        .await
        .expect("read")
        .expect("kept");
    assert_eq!(relief.bytes, b"quantized");
    let image = tiles
        .tile("asset-2", 9, 3, 4)
        .await
        .expect("read")
        .expect("kept");
    assert_eq!(
        (image.bytes.as_slice(), image.content_type.as_str()),
        (&png[..], "image/png")
    );
    assert!(
        tiles
            .tile("asset-2", 9, 3, 5)
            .await
            .expect("read")
            .is_none(),
        "absent"
    );
    assert!(
        tiles
            .tile("asset-2", 9, 9, 9)
            .await
            .expect("read")
            .is_none(),
        "never kept"
    );
    assert!(
        tiles.tile("asset-3", 9, 3, 4).await.is_err(),
        "no such layer"
    );
}
