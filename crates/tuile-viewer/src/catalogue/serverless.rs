// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A catalogue and the sources' own files are enough: no server of ours, no
//! network. Every kind of entry yields tiles in the session.

use std::path::Path;
use std::sync::Arc;

use tuile_catalogue::Catalogue;
use tuile_core::fetch::{Credential, FsFetcher, TileFetcher};
use tuile_core::raster::ImageryCoord;
use tuile_planetary::Sources;
use tuile_terrain::TileCoord;

use super::{asset_of, CatalogueSources, Fetchers};

/// Local files, and no credential provided.
struct Files;

impl Fetchers for Files {
    fn plain(&self) -> Arc<dyn TileFetcher> {
        Arc::new(FsFetcher)
    }

    fn with(&self, _credential: Credential) -> Arc<dyn TileFetcher> {
        Arc::new(FsFetcher)
    }

    fn credential(&self, _name: &str) -> Option<String> {
        None
    }

    fn connector(&self, _name: &str, _token: String) -> Option<Arc<dyn Sources>> {
        None
    }
}

/// A 256-pixel PNG of one colour.
fn png(rgba: [u8; 4]) -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(256, 256, image::Rgba(rgba));
    let mut out = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("png");
    out.into_inner()
}

fn write(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("dir");
    std::fs::write(path, bytes).expect("write");
}

/// Every tile of levels `0..=deepest` under `dir`, as `{z}/{x}/{y}.png`.
fn pyramid(dir: &Path, deepest: u32, rgba: [u8; 4]) {
    let tile = png(rgba);
    for z in 0..=deepest {
        for x in 0..1u32 << z {
            for y in 0..1u32 << z {
                write(&dir.join(format!("{z}/{x}/{y}.png")), &tile);
            }
        }
    }
}

const LAYER: &str = r#"{
  "format": "quantized-mesh-1.0", "version": "1.0.0", "scheme": "tms",
  "tiles": ["{z}/{x}/{y}.terrain?v={version}"],
  "maxzoom": 0,
  "available": [[{ "startX": 0, "startY": 0, "endX": 1, "endY": 0 }]]
}"#;

/// The sources' files under `dir`, and the catalogue naming them.
fn fixture(dir: &Path) -> Catalogue {
    let at = |path: &str| format!("file://{}/{path}", dir.display());
    pyramid(&dir.join("aerial"), 1, [10, 120, 10, 255]);
    pyramid(&dir.join("described"), 0, [20, 20, 160, 255]);
    write(&dir.join("map/wms"), &png([200, 200, 200, 255]));
    pyramid(&dir.join("labels"), 1, [0, 0, 0, 0]);
    // Terrarium, 0 m: red 128.
    pyramid(&dir.join("dem"), 2, [128, 0, 0, 255]);
    write(&dir.join("mesh/layer.json"), LAYER.as_bytes());
    write(&dir.join("mesh/0/0/0.terrain"), b"a tile as served");
    write(
        &dir.join("described/tilejson.json"),
        format!(
            r#"{{"tilejson": "3.0.0", "tiles": ["{}"], "minzoom": 0, "maxzoom": 0}}"#,
            at("described/{z}/{x}/{y}.png")
        )
        .as_bytes(),
    );
    let text = format!(
        r#"schema_version = 1

[[source]]
id = "example.aerial"
name = "Aerial"
kind = "imagery"
reader = "tile-template"
template = "{aerial}"
crs = 3857
licence = "CC0-1.0"
attribution = "Aerial"

[[source]]
id = "example.described"
name = "Described"
kind = "imagery"
reader = "tilejson"
url = "{described}"
licence = "CC0-1.0"
attribution = "Described"

[[source]]
id = "example.map"
name = "Map"
kind = "imagery"
reader = "wms"
url = "{wms}"
service_version = "1.3.0"
layers = "map"
format = "image/png"
crs = 4326
licence = "CC0-1.0"
attribution = "Map"

[[source]]
id = "example.labels"
name = "Labels"
kind = "overlay"
reader = "tile-template"
template = "{labels}"
crs = 3857
licence = "CC0-1.0"
attribution = "Labels"

[[source]]
id = "example.dem"
name = "Elevation tiles"
kind = "terrain"
reader = "tile-template"
template = "{dem}"
crs = 3857
elevation_encoding = "terrarium"
vertical_datum = "ellipsoid"
licence = "CC0-1.0"
attribution = "Elevation"

[[source]]
id = "example.mesh"
name = "Mesh"
kind = "terrain"
reader = "quantized-mesh"
url = "{mesh}"
vertical_datum = "ellipsoid"
licence = "CC0-1.0"
attribution = "Mesh"
"#,
        aerial = at("aerial/{z}/{x}/{y}.png"),
        described = at("described/tilejson.json"),
        wms = at("map/wms"),
        labels = at("labels/{z}/{x}/{y}.png"),
        dem = at("dem/{z}/{x}/{y}.png"),
        mesh = at("mesh/layer.json"),
    );
    let loaded = Catalogue::read(text.as_bytes()).expect("a document");
    assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
    loaded.catalogue
}

/// The session of a viewer given only the catalogue: no host, no server.
fn session(catalogue: Catalogue) -> CatalogueSources {
    CatalogueSources {
        simplify: tuile_terrain::Simplification::default(),
        inner: Err("no host".to_owned()),
        catalogue,
        base: None,
        fetchers: Arc::new(Files),
    }
}

/// Each imagery kind — a tile template, a TileJSON, a map service's
/// GetMap, and an overlay naming no fallback, drawn over the catalogue's
/// own base — yields a decoded tile; each terrain kind — elevation tiles
/// and a quantized mesh — yields a terrain tile.
#[test]
fn every_kind_of_entry_yields_tiles_with_no_server() {
    let dir = tempfile::tempdir().expect("a directory");
    let sources = session(fixture(dir.path()));
    let root = ImageryCoord {
        level: 0,
        x: 0,
        y: 0,
    };
    for id in [
        "example.aerial",
        "example.described",
        "example.map",
        "example.labels",
    ] {
        let tile = futures_executor::block_on(async {
            let imagery = sources.imagery(asset_of(id)).await?;
            imagery.fetch_tile(root).await.map_err(|e| e.to_string())
        });
        let tile = tile.unwrap_or_else(|e| panic!("{id}: {e}"));
        assert_eq!((tile.value.width, tile.value.height), (256, 256), "{id}");
    }
    let west = TileCoord {
        level: 0,
        x: 0,
        y: 0,
    };
    for id in ["example.dem", "example.mesh"] {
        let tile = futures_executor::block_on(async {
            let (_, terrain) = sources.terrain(asset_of(id)).await?;
            terrain.fetch_tile(west).await.map_err(|e| e.to_string())
        });
        let tile = tile.unwrap_or_else(|e| panic!("{id}: {e}"));
        assert!(!tile.value.is_empty(), "{id}");
    }
}

/// With nothing to draw under it — no host layer and no imagery entry
/// that covers the world — an overlay is refused by name, never drawn
/// over a hole.
#[test]
fn an_overlay_with_nothing_under_it_is_refused() {
    let dir = tempfile::tempdir().expect("a directory");
    let _written = fixture(dir.path());
    let text = format!(
        "schema_version = 1\n[[source]]\nid = \"example.labels\"\nname = \"Labels\"\n\
         kind = \"overlay\"\nreader = \"tile-template\"\ntemplate = \"file://{}/labels/{{z}}/{{x}}/{{y}}.png\"\n\
         crs = 3857\nlicence = \"CC0-1.0\"\nattribution = \"Labels\"\n",
        dir.path().display()
    );
    let alone = Catalogue::read(text.as_bytes())
        .expect("a document")
        .catalogue;
    let refused = futures_executor::block_on(session(alone).imagery(asset_of("example.labels")))
        .err()
        .expect("refused");
    assert!(refused.contains("nothing to draw under it"), "{refused}");
}
