// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A tileset served from memory: a root whose child is an external
//! tileset, whose root is a leaf. The camera is 400 m from it, close
//! enough that the leaf is what a frame draws.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use tuile_core::fetch::FetchError;
use tuile_core::TileTree;
use url::Url;

use super::*;

/// The WGS84 equatorial radius: the tileset stands at null island.
const A: f64 = 6_378_137.0;

/// Documents by URL, and how many times one was asked for.
struct Served {
    documents: HashMap<String, Bytes>,
    asked: AtomicUsize,
}

#[async_trait]
impl TileFetcher for Served {
    async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
        self.asked.fetch_add(1, Ordering::Relaxed);
        self.documents
            .get(url.as_str())
            .cloned()
            .ok_or_else(|| FetchError::NotFound(url.clone()))
    }
}

const BASE: &str = "https://tiles.example/set/";

/// A sphere about the tiles' own origin, which the root's transform sets
/// at null island.
fn sphere_at_null_island() -> serde_json::Value {
    serde_json::json!({ "sphere": [0.0, 0.0, 0.0, 100.0] })
}

/// The root's transform, column-major: null island's ECEF position.
fn at_null_island() -> serde_json::Value {
    serde_json::json!([
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, A, 0.0, 0.0, 1.0
    ])
}

fn served() -> Arc<Served> {
    let root = serde_json::json!({
        "asset": { "version": "1.1" },
        "geometricError": 1000.0,
        "root": {
            "transform": at_null_island(),
            "boundingVolume": sphere_at_null_island(),
            "geometricError": 1000.0,
            "refine": "REPLACE",
            "content": { "uri": "coarse.glb" },
            "children": [{
                "boundingVolume": sphere_at_null_island(),
                "geometricError": 500.0,
                "content": { "uri": "below.json" }
            }]
        }
    });
    let below = serde_json::json!({
        "asset": { "version": "1.1" },
        "geometricError": 500.0,
        "root": {
            "boundingVolume": sphere_at_null_island(),
            "geometricError": 0.0,
            "content": { "uri": "fine.glb" }
        }
    });
    let json = |v: serde_json::Value| Bytes::from(serde_json::to_vec(&v).expect("json"));
    let documents = HashMap::from([
        (format!("{BASE}root.json"), json(root)),
        (format!("{BASE}below.json"), json(below)),
        (
            format!("{BASE}coarse.glb"),
            Bytes::from(glb("Coarse survey")),
        ),
        (format!("{BASE}fine.glb"), Bytes::from(glb("Fine survey"))),
    ]);
    Arc::new(Served {
        documents,
        asked: AtomicUsize::new(0),
    })
}

/// One triangle, its payload crediting `copyright`.
fn glb(copyright: &str) -> Vec<u8> {
    let positions: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 0.0, 10.0]];
    let mut bin: Vec<u8> = positions
        .iter()
        .flatten()
        .flat_map(|c| c.to_le_bytes())
        .collect();
    let indices_at = bin.len();
    bin.extend([0u16, 1, 2].iter().flat_map(|i| i.to_le_bytes()));
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let json = serde_json::json!({
        "asset": { "version": "2.0", "copyright": copyright },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 }, "indices": 1 }]}],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": 0, "byteLength": indices_at, "target": 34962 },
            { "buffer": 0, "byteOffset": indices_at, "byteLength": 6, "target": 34963 }
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
              "min": [0.0, 0.0, 0.0], "max": [10.0, 0.0, 10.0] },
            { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" }
        ]
    });
    let mut json = serde_json::to_vec(&json).expect("glb json");
    while !json.len().is_multiple_of(4) {
        json.push(b' ');
    }
    let total = 12 + 8 + json.len() + 8 + bin.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&json);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(b"BIN\0");
    out.extend_from_slice(&bin);
    out
}

/// 400 m east of null island over the equator, looking at it.
fn view() -> BakedView {
    BakedView {
        position: [A + 400.0, 0.0, 0.0],
        direction: [-1.0, 0.0, 0.0],
        up: [0.0, 0.0, 1.0],
        viewport_px: [640.0, 480.0],
        fovy_rad: 0.8,
    }
}

async fn opened(served: &Arc<Served>) -> Covering {
    let url = Url::parse(&format!("{BASE}root.json")).expect("url");
    let source = TilesetSource {
        url: url.clone(),
        fetcher: Arc::clone(served) as Arc<dyn TileFetcher>,
        credits: vec![Credit {
            text: "Host".into(),
            logo: None,
            link: None,
        }],
    };
    Covering::over(source, &TilesetOrder::of(TilesetFrom::Url(url)))
        .await
        .expect("opened")
}

/// A frame draws what the traversal settles on once every tile it wants
/// is there — through the external tileset, down to the leaf — never the
/// first pass's coarse answer, and never a tile it has not fetched.
#[tokio::test]
async fn a_frame_draws_its_tiles_once_they_are_all_fetched() {
    let served = served();
    let mut covering = opened(&served).await;
    let selected = covering.settle(&view(), (640, 480)).await.expect("settled");
    let roots = covering.tree.roots();
    assert!(!selected.is_empty(), "nothing selected");
    assert!(
        selected.iter().all(|id| !roots.contains(id)),
        "the coarse root drawn: {selected:?}"
    );
    assert!(
        selected
            .iter()
            .all(|id| matches!(covering.held.get(id), Some(Kept::Content(_)))),
        "a tile drawn and not fetched"
    );
    // The credits: the source's, and the fine tile's own, not the coarse
    // one's it no longer draws.
    let seen = covering.seen(&selected, DVec3::new(A + 400.0, 0.0, 0.0));
    assert!(seen.credits.contains("Fine survey"), "{}", seen.credits);
    assert!(seen.credits.contains("Host"), "{}", seen.credits);
    assert!(!seen.credits.contains("Coarse survey"), "{}", seen.credits);
    // The leaf's triangle stands at null island: 400 m away, give or take
    // its 10 m.
    let clearance = seen.clearance.expect("a clearance");
    assert!((390.0..=401.0).contains(&clearance), "{clearance}");
}

/// The same frame again fetches nothing more; a frame that draws none of
/// it lets every tile's content go.
#[tokio::test]
async fn nothing_is_fetched_twice_nor_kept_once_it_is_not_drawn() {
    let served = served();
    let mut covering = opened(&served).await;
    let first = covering.settle(&view(), (640, 480)).await.expect("settled");
    let asked = served.asked.load(Ordering::Relaxed);
    let again = covering.settle(&view(), (640, 480)).await.expect("settled");
    assert_eq!(first, again);
    assert_eq!(served.asked.load(Ordering::Relaxed), asked, "fetched again");
    assert!(covering.held() > 0);
    covering.forget(&[]);
    assert_eq!(covering.held(), 0, "content kept that nothing draws");
}

/// A tile that cannot be fetched fails the frame after the order's
/// tries; it is not drawn around.
#[tokio::test]
async fn a_tile_that_cannot_be_fetched_fails_the_frame() {
    let mut broken = Arc::try_unwrap(served()).ok().expect("one owner");
    broken.documents.remove(&format!("{BASE}fine.glb"));
    let broken = Arc::new(broken);
    let mut covering = opened(&broken).await;
    let failed = covering.settle(&view(), (640, 480)).await;
    let message = failed.expect_err("drawn without its tile").to_string();
    assert!(message.contains("3 tries"), "{message}");
}

/// The order's words: an asset, a URL; nothing else.
#[test]
fn a_tileset_is_named_by_asset_or_url() {
    assert_eq!(TilesetFrom::parse("ion:96188"), Ok(TilesetFrom::Ion(96188)));
    assert!(matches!(
        TilesetFrom::parse("https://tiles.example/root.json"),
        Ok(TilesetFrom::Url(_))
    ));
    assert!(TilesetFrom::parse("ion:").is_err());
    assert!(TilesetFrom::parse("root.json").is_err());
    let keyed = TilesetFrom::parse("https://tiles.example/root.json?key=SECRET").expect("url");
    assert!(!format!("{keyed:?}").contains("SECRET"));
}

/// A slab cut on a grid: a floor of three by three quads, one metre each,
/// with a wall going down half a metre along its east edge. The wall lies
/// on the cut; a floor triangle with a side along the slab's edge borders
/// it; one touching the edge at a corner only, or not at all, does not. Up is `z`: the cut is along `x` and `y` only, so the
/// floor itself, the highest of the vertices, is not a cut.
#[test]
fn a_tile_s_cut_is_where_its_vertices_reach_furthest_across() {
    let mut positions = Vec::new();
    for y in 0..4 {
        for x in 0..4 {
            positions.push([x as f32, y as f32, 0.0]);
        }
    }
    let at = |x: u32, y: u32| y * 4 + x;
    let mut indices = Vec::new();
    for y in 0..3 {
        for x in 0..3 {
            let (a, b, c, d) = (at(x, y), at(x + 1, y), at(x + 1, y + 1), at(x, y + 1));
            indices.extend([a, b, c, a, c, d]);
        }
    }
    // The wall: under the east edge's first metre.
    let low = positions.len() as u32;
    positions.push([3.0, 0.0, -0.5]);
    positions.push([3.0, 1.0, -0.5]);
    indices.extend([at(3, 0), low, low + 1, at(3, 0), low + 1, at(3, 1)]);
    let cut = Cut {
        horizontal: [DVec3::X, DVec3::Y],
        tolerance: 0.01,
    };
    let kinds = on_cut(&positions, &indices, cut);
    assert_eq!(kinds.len(), 20);
    // Two triangles a quad, quads row by row from the south-west.
    let (edge, inside, wall) = (OnCut::Edge, OnCut::Inside, OnCut::Wall);
    #[rustfmt::skip]
    let expected = [
        edge, edge,   edge, inside,   edge, inside,
        inside, edge, inside, inside, edge, inside,
        inside, edge, inside, edge,   edge, edge,
        wall, wall,
    ];
    assert_eq!(kinds, expected);
}
