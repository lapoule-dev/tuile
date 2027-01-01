// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A corridor filled from tile services, at bake time
//! (`docs/23-flight-bench.md` §3.1).
//!
//! A description names the corridor and its layers: for each, the levels, the
//! bounds, and where the tiles come from — a terrain of the asset service
//! (`ion_asset`) or an address template of an imagery service (`template`,
//! with `{z}`, `{x}` and `{y}`). Every tile a layer declares is fetched and
//! stored as it was served (the transport undoes the content encoding, and
//! nothing is recompressed). A tile that cannot be had fails the bake: a
//! corridor holds all it declares.
//!
//! The asset service's token is used here and nowhere else: it is not
//! written into the corridor, and an error never carries it.
//!
//! Tiles are fetched `jobs` at a time and written in the archive's order as
//! they arrive; what is held is the tiles in flight and the directory.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tuile_cesium_ion::{IonClient, IonHttp};
use tuile_raster_bake::corridor::{
    archive_coord, digest_of, hex, write_archive_streaming, Bounds, Layer, Role, Spec, Tiles,
    CORRIDOR_FILE,
};
use tuile_terrain::{LayerJson, TileCoord};
use url::Url;

/// Tiles asked for at once when none is asked for.
pub const DEFAULT_JOBS: usize = 16;

/// Times a tile is asked for before the bake gives up.
const ATTEMPTS: u32 = 5;

/// The one extension a corridor's terrain is asked with: the deeper
/// availability (`metadata`) would send a viewer after tiles the corridor
/// does not hold.
const EXTENSION: &str = "octvertexnormals";

/// A description, as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Description {
    name: String,
    bounds: Bounds,
    layer: Vec<LayerDescription>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LayerDescription {
    name: String,
    role: Role,
    /// A terrain layer's source: the asset service's asset.
    ion_asset: Option<u64>,
    /// An imagery layer's source.
    template: Option<String>,
    source: String,
    licence: String,
    attribution: String,
    min_level: u32,
    max_level: u32,
    bounds: Option<Bounds>,
}

/// What one layer made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirroredLayer {
    pub name: String,
    pub tiles: u64,
    pub archive_bytes: u64,
    pub sha256: String,
}

/// What a mirror made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mirrored {
    pub digest: String,
    /// `<out>/corridors/<name>/<digest>`
    pub dir: PathBuf,
    pub layers: Vec<MirroredLayer>,
}

/// A terrain layer's service: the asset, where its tiles are, what it says
/// it serves, and the access token of the moment. Boxed in [`Source`] — it is
/// several hundred bytes, and the source is carried by value through the
/// mirroring loop.
struct TerrainService<H: IonHttp> {
    client: Arc<IonClient<H>>,
    asset: u64,
    base: Url,
    layer: LayerJson,
    token: tokio::sync::RwLock<String>,
}

/// Where a layer's tiles are asked for.
enum Source<H: IonHttp> {
    Terrain(Box<TerrainService<H>>),
    Imagery { http: Arc<H>, template: String },
}

impl<H: IonHttp> Source<H> {
    async fn terrain(client: Arc<IonClient<H>>, asset: u64) -> Result<Self, String> {
        let endpoint = client
            .terrain_endpoint(asset)
            .await
            .map_err(|e| e.to_string())?;
        let url = endpoint.url.join("layer.json").map_err(|e| e.to_string())?;
        let response = client
            .http()
            .get(&url, Some(&endpoint.access_token))
            .await
            .map_err(|e| e.to_string())?;
        if response.status != 200 {
            return Err(format!(
                "asset {asset}: layer.json answered {}",
                response.status
            ));
        }
        let mut layer = LayerJson::from_slice(&response.body).map_err(|e| e.to_string())?;
        if !layer.has_extension(EXTENSION) {
            return Err(format!("asset {asset} serves no {EXTENSION}"));
        }
        layer.extensions = vec![EXTENSION.to_owned()];
        Ok(Self::Terrain(Box::new(TerrainService {
            client,
            asset,
            base: endpoint.url,
            layer,
            token: tokio::sync::RwLock::new(endpoint.access_token),
        })))
    }

    /// One request for a tile at its client address.
    async fn ask(&self, level: u32, x: u64, y: u64) -> Result<(u16, Bytes), String> {
        match self {
            Self::Terrain(terrain) => {
                let TerrainService {
                    client,
                    asset,
                    base,
                    layer,
                    token,
                } = terrain.as_ref();
                let url = layer
                    .tile_request_url(base, TileCoord::new(level, x, y))
                    .map_err(|e| e.to_string())?;
                let bearer = token.read().await.clone();
                let response = client
                    .http()
                    .get(&url, Some(&bearer))
                    .await
                    .map_err(|e| e.to_string())?;
                // The asset's token lapses during a long bake.
                if matches!(response.status, 401 | 403) {
                    let mut held = token.write().await;
                    if *held == bearer {
                        *held = client
                            .terrain_endpoint(*asset)
                            .await
                            .map_err(|e| e.to_string())?
                            .access_token;
                    }
                }
                Ok((response.status, response.body))
            }
            Self::Imagery { http, template } => {
                let address = template
                    .replace("{z}", &level.to_string())
                    .replace("{x}", &x.to_string())
                    .replace("{y}", &y.to_string());
                let url = Url::parse(&address).map_err(|e| e.to_string())?;
                let response = http.get(&url, None).await.map_err(|e| e.to_string())?;
                Ok((response.status, response.body))
            }
        }
    }

    /// A tile, checked to be what its role stores. Asked again after any
    /// failure, an absence included: a public service under load answers 404
    /// for a tile it serves a moment later.
    async fn tile(&self, level: u32, x: u64, y: u64) -> Result<Vec<u8>, String> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let failure = match self.ask(level, x, y).await {
                Ok((200, body)) => match self.check(&body) {
                    Ok(()) => return Ok(body.to_vec()),
                    Err(e) => e,
                },
                Ok((status, _)) => format!("answered {status}"),
                Err(e) => e,
            };
            if attempt >= ATTEMPTS {
                return Err(format!("tile {level}/{x}/{y}: {failure}, {ATTEMPTS} times"));
            }
            tokio::time::sleep(Duration::from_millis(200 << attempt)).await;
        }
    }

    fn check(&self, body: &[u8]) -> Result<(), String> {
        match self {
            Self::Terrain(_) => tuile_terrain::decode(body)
                .map(drop)
                .map_err(|e| format!("not a quantized mesh: {e}")),
            Self::Imagery { .. } => body
                .starts_with(&[0xff, 0xd8])
                .then_some(())
                .ok_or_else(|| "not a JPEG".to_owned()),
        }
    }
}

/// The layer a description states, its archive's checksum still to come.
fn layer_of(description: &LayerDescription, corridor: Bounds) -> Layer {
    Layer {
        name: description.name.clone(),
        role: description.role,
        source: description.source.clone(),
        licence: description.licence.clone(),
        attribution: description.attribution.clone(),
        min_level: description.min_level,
        max_level: description.max_level,
        bounds: description.bounds.unwrap_or(corridor),
        tiles: Tiles::Archive {
            file: format!("{}.pmtiles", description.name),
            sha256: "0".repeat(64),
        },
    }
}

/// A layer this module built: it mirrors into an archive, so it always has one.
fn archive_of(layer: &Layer) -> &str {
    layer
        .tiles
        .archive()
        .expect("a layer this module builds is an archive")
}

/// Every tile the layer declares, in the order the archive takes them.
fn tiles_of(layer: &Layer) -> Vec<(pmtiles::TileCoord, (u32, u64, u64))> {
    let mut tiles: Vec<_> = (layer.min_level..=layer.max_level)
        .flat_map(|level| {
            layer.range(level).into_iter().flat_map(move |r| {
                (r.start_x..=r.end_x)
                    .flat_map(move |x| (r.start_y..=r.end_y).map(move |y| (level, x, y)))
            })
        })
        .filter_map(|(level, x, y)| {
            archive_coord(layer.role, level, x, y).map(|c| (c, (level, x, y)))
        })
        .collect();
    tiles.sort_by_key(|(c, _)| pmtiles::TileId::from(*c).value());
    tiles
}

/// Fetches a layer's tiles and writes its archive at `path`.
async fn mirror_layer<H: IonHttp>(
    source: Source<H>,
    layer: &Layer,
    path: PathBuf,
    jobs: usize,
) -> Result<u64, String> {
    let tiles = tiles_of(layer);
    let count = tiles.len() as u64;
    let ids: Vec<(u64, pmtiles::TileCoord)> = tiles
        .iter()
        .map(|(c, _)| (pmtiles::TileId::from(*c).value(), *c))
        .collect();
    let (send, mut receive) = tokio::sync::mpsc::channel::<Result<Vec<u8>, String>>(jobs);
    let (role, name) = (layer.role, layer.name.clone());
    let writer = tokio::task::spawn_blocking(move || {
        write_archive_streaming(&path, role, &name, &ids, |_| {
            receive
                .blocking_recv()
                .ok_or_else(|| "the fetch stopped".to_owned())?
        })
    });
    let mut fetched = futures_util::stream::iter(tiles)
        .map(|(_, (level, x, y))| source.tile(level, x, y))
        .buffered(jobs);
    let mut done = 0u64;
    while let Some(tile) = fetched.next().await {
        let failed = tile.is_err();
        if send.send(tile).await.is_err() || failed {
            break;
        }
        done += 1;
        if done.is_multiple_of(1000) {
            tracing::info!("layer {}: {done}/{count} tiles", layer.name);
            eprintln!("layer {}: {done}/{count} tiles", layer.name);
        }
    }
    drop(send);
    writer
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("layer {}: {e}", layer.name))?;
    Ok(count)
}

fn quoted(text: &str) -> String {
    toml::Value::String(text.to_owned()).to_string()
}

fn bounds_toml(b: &Bounds) -> String {
    format!(
        "{{ west = {:?}, south = {:?}, east = {:?}, north = {:?} }}",
        b.west, b.south, b.east, b.north
    )
}

/// Fills the corridor `text` describes and writes it under
/// `<out>/corridors/<name>/<digest>/`. `token` is the asset service's, needed
/// when a layer names an asset.
pub async fn mirror<H: IonHttp>(
    text: &str,
    out: &Path,
    http: Arc<H>,
    token: Option<String>,
    jobs: usize,
) -> Result<Mirrored, String> {
    let description: Description = toml::from_str(text).map_err(|e| format!("description: {e}"))?;
    let jobs = jobs.max(1);
    let client = token.map(|t| Arc::new(IonClient::new(Arc::clone(&http), t)));
    let staging = out.join(format!("corridors/.mirror-{}", description.name));
    std::fs::create_dir_all(&staging).map_err(|e| format!("{}: {e}", staging.display()))?;

    let mut corridor = format!(
        "name = {}\n\n[bounds]\nwest = {:?}\nsouth = {:?}\neast = {:?}\nnorth = {:?}\n",
        quoted(&description.name),
        description.bounds.west,
        description.bounds.south,
        description.bounds.east,
        description.bounds.north,
    );
    let mut layers = Vec::new();
    for stated in &description.layer {
        let layer = layer_of(stated, description.bounds);
        let source = match (stated.role, stated.ion_asset, &stated.template) {
            (Role::Terrain, Some(asset), None) => {
                let client = client
                    .clone()
                    .ok_or_else(|| format!("layer {}: an asset needs a token", stated.name))?;
                Source::terrain(client, asset).await?
            }
            (Role::Imagery, None, Some(template)) => Source::Imagery {
                http: Arc::clone(&http),
                template: template.clone(),
            },
            _ => {
                return Err(format!(
                    "layer {}: a terrain layer names `ion_asset`, an imagery layer `template`",
                    stated.name
                ))
            }
        };
        let path = staging.join(archive_of(&layer));
        let tiles = mirror_layer(source, &layer, path.clone(), jobs).await?;
        let (sha256, archive_bytes) = checksum(&path)?;
        corridor.push_str(&format!(
            "\n[[layer]]\nrole = {}\nsource = {}\nlicence = {}\nattribution = {}\n\
             min_level = {}\nmax_level = {}\n",
            quoted(stated.role.route()),
            quoted(&stated.source),
            quoted(&stated.licence),
            quoted(&stated.attribution),
            stated.min_level,
            stated.max_level,
        ));
        if let Some(b) = &stated.bounds {
            corridor.push_str(&format!("bounds = {}\n", bounds_toml(b)));
        }
        corridor.push_str(&format!(
            "archive = {}\nsha256 = {}\n",
            quoted(archive_of(&layer)),
            quoted(&sha256)
        ));
        layers.push(MirroredLayer {
            name: layer.name,
            tiles,
            archive_bytes,
            sha256,
        });
    }
    // The checks a run will make, before anything is put in place.
    Spec::parse(&corridor)?;
    let digest = digest_of(corridor.as_bytes());
    let dir = out.join("corridors").join(&description.name).join(&digest);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for layer in &layers {
        let file = format!("{}.pmtiles", layer.name);
        std::fs::rename(staging.join(&file), dir.join(&file))
            .map_err(|e| format!("{file}: {e}"))?;
    }
    std::fs::write(dir.join(CORRIDOR_FILE), corridor)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    std::fs::remove_dir(&staging).map_err(|e| format!("{}: {e}", staging.display()))?;
    Ok(Mirrored {
        digest,
        dir,
        layers,
    })
}

fn checksum(path: &Path) -> Result<(String, u64), String> {
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    let mut size = 0u64;
    loop {
        let read = std::io::Read::read(&mut file, &mut buffer)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if read == 0 {
            return Ok((hex(&hasher.finalize()), size));
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
}
