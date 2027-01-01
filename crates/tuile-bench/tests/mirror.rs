// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A corridor filled from tile services, against a service the test stands
//! in for: nothing is downloaded.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use tuile_bench::corridor::{Corridor, Lookup, StageOptions};
use tuile_bench::mirror::mirror;
use tuile_cesium_ion::{HttpResponse, IonError, IonHttp};
use tuile_raster_bake::corridor::Role;
use tuile_terrain::{HeightfieldSource, TileCoord};
use url::Url;

use crate::common::{jpeg, Slope};

const TOKEN: &str = "a-secret-token";

/// The asset service and an imagery service.
#[derive(Default)]
struct Services {
    asked: Mutex<Vec<String>>,
    /// An imagery column the service does not have.
    absent_column: Option<u64>,
}

#[async_trait]
impl IonHttp for Services {
    async fn get(&self, url: &Url, _bearer: Option<&str>) -> Result<HttpResponse, IonError> {
        self.asked.lock().expect("asked").push(url.to_string());
        let parts: Vec<&str> = url.path().trim_start_matches('/').split('/').collect();
        let ok = |body: Vec<u8>| (200, body);
        let (status, body) = match parts.as_slice() {
            ["v1", "assets", _, "endpoint"] => ok(br#"{"type":"TERRAIN",
                "url":"https://terrain.test/t/","accessToken":"asset-token","attributions":[]}"#
                .to_vec()),
            ["t", "layer.json"] => ok(br#"{"format":"quantized-mesh-1.0","scheme":"tms",
                "tiles":["{z}/{x}/{y}.terrain"],
                "extensions":["watermask","metadata","octvertexnormals"],"maxzoom":14}"#
                .to_vec()),
            ["t", z, x, y] => {
                let coord = TileCoord::new(
                    z.parse().expect("z"),
                    x.parse().expect("x"),
                    y.trim_end_matches(".terrain").parse().expect("y"),
                );
                match HeightfieldSource::new(Slope, 7).tile(coord) {
                    Ok(tile) => ok(tile),
                    Err(_) => (404, Vec::new()),
                }
            }
            ["i", z, x, y] => {
                let x: u64 = x.parse().expect("x");
                if Some(x) == self.absent_column {
                    (404, Vec::new())
                } else {
                    let z: u32 = z.parse().expect("z");
                    ok(jpeg("served", z, x, y.parse().expect("y")))
                }
            }
            _ => (404, Vec::new()),
        };
        Ok(HttpResponse {
            status,
            body: Bytes::from(body),
            max_age: None,
        })
    }
}

const DESCRIPTION: &str = r#"
name = "mirrored"
[bounds]
west = 0.5
south = 43.5
east = 1.5
north = 44.5

[[layer]]
name = "terrain"
role = "terrain"
ion_asset = 1
source = "a terrain"
licence = "terms"
attribution = "its authors"
min_level = 5
max_level = 7

[[layer]]
name = "imagery"
role = "imagery"
template = "https://imagery.test/i/{z}/{x}/{y}"
source = "an imagery"
licence = "open"
attribution = "its \"authors\""
min_level = 0
max_level = 6
"#;

#[tokio::test]
async fn a_mirrored_corridor_opens_and_holds_what_was_served() {
    let root = tempfile::tempdir().expect("dir");
    let services = Arc::new(Services::default());
    let made = mirror(
        DESCRIPTION,
        root.path(),
        Arc::clone(&services),
        Some(TOKEN.to_owned()),
        4,
    )
    .await
    .expect("mirrored");
    let corridor = Corridor::open(&made.dir, StageOptions::default())
        .await
        .expect("the corridor opens");
    assert_eq!(corridor.digest, made.digest);
    for layer in corridor.layers() {
        let role = layer.layer.role;
        for level in layer.layer.min_level..=layer.layer.max_level {
            let r = layer.layer.range(level).expect("a range");
            for x in r.start_x..=r.end_x {
                for y in r.start_y..=r.end_y {
                    let served = match role {
                        Role::Terrain => HeightfieldSource::new(Slope, 7)
                            .tile(TileCoord::new(level, x, y))
                            .expect("a tile"),
                        Role::Imagery => jpeg("served", level, x, y),
                    };
                    match corridor.lookup(role, level, x, y).await {
                        Lookup::Held { bytes, .. } => assert_eq!(bytes, served),
                        other => panic!("{role:?} {level}/{x}/{y}: {other:?}"),
                    }
                }
            }
        }
    }
    // The normals are all that is asked of the terrain, and the token is in
    // nothing that was written.
    let asked = services.asked.lock().expect("asked").clone();
    assert!(asked
        .iter()
        .filter(|u| u.contains(".terrain"))
        .all(|u| u.ends_with("?extensions=octvertexnormals")));
    for entry in std::fs::read_dir(&made.dir).expect("dir") {
        let bytes = std::fs::read(entry.expect("entry").path()).expect("file");
        for secret in [TOKEN, "asset-token"] {
            assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()));
        }
    }
}

/// A corridor holds all it declares: a tile the service does not have fails
/// the bake, and no corridor is left behind.
#[tokio::test]
async fn an_absent_tile_fails_the_mirror() {
    let root = tempfile::tempdir().expect("dir");
    let services = Arc::new(Services {
        // Level 6, the column of the bounds' west edge.
        absent_column: Some(32),
        ..Services::default()
    });
    let e = mirror(
        DESCRIPTION,
        root.path(),
        services,
        Some(TOKEN.to_owned()),
        4,
    )
    .await
    .expect_err("refused");
    assert!(e.contains("imagery") || e.contains("tile "), "{e}");
    assert!(!root.path().join("corridors/mirrored").exists());
}
