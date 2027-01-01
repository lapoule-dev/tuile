// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A small synthetic corridor, built by the tests themselves: a relief served
//! through `HeightfieldSource`, a generated imagery pyramid, both written as
//! PMTiles archives under `corridors/<name>/<digest>/`. Nothing is downloaded
//! and nothing is a real source.

#![allow(dead_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tuile_raster_bake::corridor::{digest_of, write_archive, Bounds, Layer, Role, Tiles};
use tuile_terrain::{GeoRect, HeightfieldSource, Heights, TileCoord};

/// The corridor's bounds: two degrees by two, which the relief covers.
pub const BOUNDS: Bounds = Bounds {
    west: 0.0,
    south: 43.0,
    east: 2.0,
    north: 45.0,
};

/// The globe, as far as the web-mercator grid goes.
pub const GLOBE: Bounds = Bounds {
    west: -180.0,
    south: -85.0,
    east: 180.0,
    north: 85.0,
};

/// `500 + 1000 (lon° − 1)` metres over [`BOUNDS`].
pub struct Slope;

impl Heights for Slope {
    fn height(&self, lon_deg: f64, _lat_deg: f64) -> f64 {
        500.0 + 1000.0 * (lon_deg - 1.0)
    }
    fn footprint(&self) -> GeoRect {
        GeoRect::from_degrees(BOUNDS.west, BOUNDS.south, BOUNDS.east, BOUNDS.north)
    }
}

/// The deepest terrain level the relief is cut to.
pub const TERRAIN_MAX: u32 = 7;

/// A layer to build.
#[derive(Clone)]
pub struct Plan {
    pub stem: &'static str,
    pub role: Role,
    pub min: u32,
    pub max: u32,
    /// The layer's own bounds; the corridor's when `None`.
    pub bounds: Option<Bounds>,
    /// Tiles it declares and the archive does not hold.
    pub omit: Vec<(u32, u64, u64)>,
}

impl Plan {
    pub fn terrain(stem: &'static str, min: u32, max: u32) -> Self {
        Self {
            stem,
            role: Role::Terrain,
            min,
            max,
            bounds: None,
            omit: Vec::new(),
        }
    }

    pub fn imagery(stem: &'static str, min: u32, max: u32, bounds: Option<Bounds>) -> Self {
        Self {
            stem,
            role: Role::Imagery,
            min,
            max,
            bounds,
            omit: Vec::new(),
        }
    }
}

/// The standard plan: terrain in two bands, imagery in two (fine over the
/// corridor, coarse over the globe).
pub fn standard() -> Vec<Plan> {
    vec![
        Plan::terrain("terrain-fine", 4, TERRAIN_MAX),
        Plan::terrain("terrain-coarse", 0, 3),
        Plan::imagery("imagery-fine", 6, 8, None),
        Plan::imagery("imagery-globe", 0, 5, Some(GLOBE)),
    ]
}

/// A corridor built on disk.
pub struct Built {
    /// `<root>/corridors/<name>/<digest>`
    pub dir: PathBuf,
    pub name: String,
    pub digest: String,
    pub text: String,
    /// What each archive holds, by `(stem, level, x, y)`.
    pub tiles: HashMap<(String, u32, u64, u64), Vec<u8>>,
}

/// A tile of a synthetic imagery pyramid: a flat 32 × 32 JPEG whose colour is
/// a hash of the layer and the address, so that no two differ.
pub fn jpeg(stem: &str, z: u32, x: u64, y: u64) -> Vec<u8> {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in stem
        .bytes()
        .chain(z.to_le_bytes())
        .chain(x.to_le_bytes())
        .chain(y.to_le_bytes())
    {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    let rgb = [(h >> 16) as u8, (h >> 24) as u8, (h >> 32) as u8];
    let pixels: Vec<u8> = (0..32 * 32).flat_map(|_| rgb).collect();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
        .encode(&pixels, 32, 32, image::ExtendedColorType::Rgb8)
        .expect("a JPEG");
    out
}

fn bounds_toml(b: &Bounds) -> String {
    format!(
        "{{ west = {:?}, south = {:?}, east = {:?}, north = {:?} }}",
        b.west, b.south, b.east, b.north
    )
}

/// Builds the corridor `name` under `root` from `plans`.
pub fn build(root: &Path, name: &str, plans: &[Plan]) -> Built {
    let staging = root.join("staging");
    std::fs::create_dir_all(&staging).expect("staging");
    let source = HeightfieldSource::new(Slope, TERRAIN_MAX);
    let terrain_tiles: Vec<TileCoord> = source.tiles().collect();
    let mut tiles = HashMap::new();
    let mut text = format!(
        "name = {name:?}\n\n[bounds]\nwest = {:?}\nsouth = {:?}\neast = {:?}\nnorth = {:?}\n",
        BOUNDS.west, BOUNDS.south, BOUNDS.east, BOUNDS.north
    );
    for plan in plans {
        let bounds = plan.bounds.unwrap_or(BOUNDS);
        let layer = Layer {
            name: plan.stem.to_owned(),
            role: plan.role,
            source: String::new(),
            licence: String::new(),
            attribution: String::new(),
            min_level: plan.min,
            max_level: plan.max,
            bounds,
            tiles: Tiles::Archive {
                file: format!("{}.pmtiles", plan.stem),
                sha256: String::new(),
            },
        };
        let mut held: Vec<((u32, u64, u64), Vec<u8>)> = Vec::new();
        match plan.role {
            Role::Terrain => {
                for c in &terrain_tiles {
                    if layer.declares(c.level, c.x, c.y) {
                        held.push((
                            (c.level, c.x, c.y),
                            source.tile(*c).expect("a tile of the relief"),
                        ));
                    }
                }
            }
            Role::Imagery => {
                for z in plan.min..=plan.max {
                    for x in 0..(1u64 << z) {
                        for y in 0..(1u64 << z) {
                            if layer.declares(z, x, y) {
                                held.push(((z, x, y), jpeg(plan.stem, z, x, y)));
                            }
                        }
                    }
                }
            }
        }
        held.retain(|(k, _)| !plan.omit.contains(k));
        for ((z, x, y), bytes) in &held {
            tiles.insert((plan.stem.to_owned(), *z, *x, *y), bytes.clone());
        }
        let path = staging.join(layer.tiles.archive().unwrap_or_default());
        write_archive(&path, plan.role, plan.stem, held).expect("an archive");
        let sha = hex(&Sha256::digest(std::fs::read(&path).expect("archive")));
        text.push_str(&format!(
            "\n[[layer]]\nrole = {:?}\nsource = \"synthetic\"\nlicence = \"none\"\n\
             attribution = \"synthetic data\"\nmin_level = {}\nmax_level = {}\n",
            plan.role.route(),
            plan.min,
            plan.max
        ));
        if let Some(b) = &plan.bounds {
            text.push_str(&format!("bounds = {}\n", bounds_toml(b)));
        }
        text.push_str(&format!(
            "archive = {:?}\nsha256 = {sha:?}\n",
            layer.tiles.archive().unwrap_or_default()
        ));
    }
    let digest = digest_of(text.as_bytes());
    let dir = root.join("corridors").join(name).join(&digest);
    std::fs::create_dir_all(&dir).expect("corridor dir");
    for plan in plans {
        let file = format!("{}.pmtiles", plan.stem);
        std::fs::rename(staging.join(&file), dir.join(&file)).expect("move archive");
    }
    std::fs::write(dir.join("corridor.toml"), &text).expect("corridor.toml");
    Built {
        dir,
        name: name.to_owned(),
        digest,
        text,
        tiles,
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A response read off a socket.
pub struct Response {
    pub status: u16,
    pub head: String,
    pub body: Vec<u8>,
}

use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn send(addr: std::net::SocketAddr, request: &str) -> tokio::net::TcpStream {
    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
    stream.write_all(request.as_bytes()).await.expect("send");
    stream
}

fn split(raw: &[u8]) -> Option<(String, usize)> {
    let at = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    Some((String::from_utf8_lossy(&raw[..at]).into_owned(), at + 4))
}

/// `GET path`, read to the end of the connection.
pub async fn get(addr: std::net::SocketAddr, path: &str) -> Response {
    request(addr, "GET", path).await
}

pub async fn request(addr: std::net::SocketAddr, method: &str, path: &str) -> Response {
    let mut stream = send(
        addr,
        &format!("{method} {path} HTTP/1.1\r\nHost: bench\r\nConnection: close\r\n\r\n"),
    )
    .await;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read");
    let (head, at) = split(&raw).expect("a response head");
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .expect("a status");
    Response {
        status,
        head,
        body: raw[at..].to_vec(),
    }
}

/// `GET path`, read until `body_bytes` of the body have arrived, then close
/// the connection without reading the rest.
pub async fn get_then_close(addr: std::net::SocketAddr, path: &str, body_bytes: usize) {
    let mut stream = send(
        addr,
        &format!("GET {path} HTTP/1.1\r\nHost: bench\r\nConnection: close\r\n\r\n"),
    )
    .await;
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        if let Some((_, at)) = split(&raw) {
            if raw.len() >= at + body_bytes {
                break;
            }
        }
        let n = stream.read(&mut buf).await.expect("read");
        assert!(n > 0, "the connection ended before {body_bytes} body bytes");
        raw.extend_from_slice(&buf[..n]);
    }
    drop(stream);
}

/// Sends `GET path` and closes the connection after `wait`, reading nothing.
pub async fn get_and_leave(addr: std::net::SocketAddr, path: &str, wait: std::time::Duration) {
    let stream = send(
        addr,
        &format!("GET {path} HTTP/1.1\r\nHost: bench\r\nConnection: close\r\n\r\n"),
    )
    .await;
    tokio::time::sleep(wait).await;
    drop(stream);
}

/// Waits for `n` records, polling the collector (a generous bound, never a
/// measure).
pub async fn records(
    collector: &tuile_bench::server::Collector,
    n: usize,
) -> Vec<tuile_bench::server::ServerRequest> {
    for _ in 0..500 {
        let r = collector.records();
        if r.len() >= n {
            return r;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let r = collector.records();
    assert!(r.len() >= n, "{n} records never arrived, {} did", r.len());
    r
}
