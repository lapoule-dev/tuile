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
use tuile_film::Hosted;
use tuile_film_web::film::{start, Ground, Job, Progress};
use tuile_film_web::part::Encoding;
use tuile_film_web::ranged::Ranged;
use tuile_film_web::webcodecs::Video;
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
    };
    let ground = Ground {
        sources: Arc::new(Nothing),
        terrain: 1,
        imagery: Some(2),
        tiles: Arc::new(Ranged::new("http://127.0.0.1:9/store")),
        terrain_layer: "asset-1".into(),
        imagery_layer: "asset-2".into(),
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
