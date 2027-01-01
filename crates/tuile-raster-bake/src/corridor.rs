// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The corridor: `docs/23-flight-bench.md` §3.1 and §3.2.
//!
//! A corridor is one directory, `corridors/<name>/<digest>/`:
//!
//! - `corridor.toml`: the corridor's `name` and `bounds`, and a `[[layer]]`
//!   per archive: `role`, `source`, `licence`, `attribution`, `min_level`,
//!   `max_level`, optionally its own `bounds` (the corridor's when left out),
//!   `archive` (`<layer>.pmtiles`) and the archive's `sha256`;
//! - one PMTiles archive per layer: terrain as quantized-mesh, imagery as
//!   JPEG on the web-mercator grid.
//!
//! The corridor's digest is the first 16 hex digits of the SHA-256 of the
//! raw bytes of `corridor.toml`, which names every archive by its own digest;
//! the directory's two last components are checked against the file's name
//! and that digest when the corridor is opened. `<layer>`, in the keys and in
//! the server's request log, is the archive's file stem.
//!
//! **Coverage is declared, in bands.** A role has several layers: the
//! corridor at fine levels, a wider region at the middle levels, the globe at
//! the coarse ones. A layer *declares* the tiles of its levels that touch its
//! bounds (tile-aligned: a tile is in if any part of it is). A request is
//! answered by the first layer of the role, in file order, that declares the
//! tile and holds it. A tile is served whole, always: a tile that straddles a
//! layer's bounds is baked whole, and two sources that share a tile are
//! composited by the bake, never here.

use std::collections::BTreeMap;
use std::path::Path;

use bytes::Bytes;
use pmtiles::{
    AsyncBackend, AsyncPmTilesReader, BackendResponse, Compression, HashMapCache, PmTilesWriter,
    PmtError, PmtResult, TileCoord, TileId, TileType,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tuile_terrain::{AvailabilityRange, GeoRect, LayerJson};

/// The file a corridor is described in.
pub const CORRIDOR_FILE: &str = "corridor.toml";

/// The deepest level a layer may state: the archive stores a geographic
/// layer one level down, and an archive's zoom stops at 31.
pub const MAX_LEVEL: u32 = 30;

/// The northernmost latitude of the web-mercator grid, degrees.
const MERCATOR_MAX_LAT: f64 = 85.051_128_779_806_59;

/// The quantized-mesh extension the terrain layers carry.
const TERRAIN_EXTENSION: &str = "octvertexnormals";

/// Hex digits of a digest in a key.
pub const DIGEST_HEX: usize = 16;

/// What a layer is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Terrain,
    Imagery,
}

impl Role {
    /// The route the server answers a role's tiles on, and what the request
    /// log calls it.
    pub fn route(self) -> &'static str {
        match self {
            Self::Terrain => "terrain",
            Self::Imagery => "imagery",
        }
    }

    /// The PMTiles tile type a role's archive states.
    pub fn tile_type(self) -> TileType {
        match self {
            Self::Terrain => TileType::Unknown,
            Self::Imagery => TileType::Jpeg,
        }
    }

    /// The grid's name in an archive's metadata.
    fn grid(self) -> &'static str {
        match self {
            Self::Terrain => "geographic",
            Self::Imagery => "webmercator",
        }
    }
}

/// A box on the globe, degrees.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Bounds {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

impl Bounds {
    pub(crate) fn check(&self, what: &str) -> Result<(), String> {
        let ok = [self.west, self.south, self.east, self.north]
            .iter()
            .all(|v| v.is_finite())
            && self.west < self.east
            && self.south < self.north
            && self.west >= -180.0
            && self.east <= 180.0
            && self.south >= -90.0
            && self.north <= 90.0;
        if ok {
            Ok(())
        } else {
            Err(format!(
                "{what}: bounds {self:?} are not a box (west < east within ±180, south < north \
                 within ±90, degrees)"
            ))
        }
    }

    pub(crate) fn rect(&self) -> GeoRect {
        GeoRect::from_degrees(self.west, self.south, self.east, self.north)
    }
}

/// One layer of `corridor.toml`, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    /// The archive's file stem: `<layer>` in the keys and the request log.
    pub name: String,
    pub role: Role,
    pub source: String,
    pub licence: String,
    pub attribution: String,
    pub min_level: u32,
    pub max_level: u32,
    /// What the layer declares: its own, or the corridor's.
    pub bounds: Bounds,
    /// Where its tiles come from.
    pub tiles: Tiles,
}

/// Where a layer's tiles come from: an archive the corridor holds, or a tile
/// service read at run time and never copied (`docs/23-flight-bench.md` §3.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tiles {
    /// An archive beside `corridor.toml`, by file name and SHA-256.
    Archive { file: String, sha256: String },
    /// A tile service, by the address of one tile (`{z}`, `{x}`, `{y}`), and
    /// the name of the environment variable holding the credential it takes,
    /// with the header it is sent in. The address and those names are
    /// configuration; the credential itself is never here.
    Service {
        address: String,
        token_var: Option<String>,
        token_header: Option<String>,
    },
}

impl Tiles {
    /// The archive's file name, when the layer has one.
    pub fn archive(&self) -> Option<&str> {
        match self {
            Self::Archive { file, .. } => Some(file),
            Self::Service { .. } => None,
        }
    }

    /// The archive's SHA-256, when the layer has one.
    pub fn sha256(&self) -> Option<&str> {
        match self {
            Self::Archive { sha256, .. } => Some(sha256),
            Self::Service { .. } => None,
        }
    }
}

impl Layer {
    /// The tiles of `level` this layer declares, tile-aligned.
    pub fn range(&self, level: u32) -> Option<AvailabilityRange> {
        if level < self.min_level || level > self.max_level {
            return None;
        }
        match self.role {
            Role::Terrain => AvailabilityRange::covering(self.bounds.rect(), level),
            Role::Imagery => mercator_range(&self.bounds, level),
        }
    }

    /// Whether the layer declares tile `(level, x, y)` of its role's grid,
    /// as a client addresses it (terrain TMS, imagery XYZ).
    pub fn declares(&self, level: u32, x: u64, y: u64) -> bool {
        self.range(level).is_some_and(|r| r.contains(x, y))
    }
}

/// The columns and rows of the web-mercator grid at `level` that touch
/// `bounds`.
pub(crate) fn mercator_range(bounds: &Bounds, level: u32) -> Option<AvailabilityRange> {
    let n = (1u64 << level) as f64;
    let column = |lon: f64| (lon + 180.0) / 360.0 * n;
    let row = |lat: f64| {
        let phi = lat.clamp(-MERCATOR_MAX_LAT, MERCATOR_MAX_LAT).to_radians();
        (1.0 - (phi.tan() + 1.0 / phi.cos()).ln() / std::f64::consts::PI) / 2.0 * n
    };
    let last = n as u64 - 1;
    let first = |f: f64| (f.floor().max(0.0) as u64).min(last);
    let end = |f: f64, start: u64| ((f.ceil() - 1.0).max(0.0) as u64).min(last).max(start);
    let (start_x, start_y) = (first(column(bounds.west)), first(row(bounds.north)));
    Some(AvailabilityRange {
        start_x,
        start_y,
        end_x: end(column(bounds.east), start_x),
        end_y: end(row(bounds.south), start_y),
    })
}

/// `corridor.toml`, read and checked.
#[derive(Debug, Clone, PartialEq)]
pub struct Spec {
    pub name: String,
    pub bounds: Bounds,
    pub layers: Vec<Layer>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    name: String,
    bounds: Bounds,
    layer: Vec<LayerFile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LayerFile {
    role: Role,
    source: String,
    licence: String,
    attribution: String,
    min_level: u32,
    max_level: u32,
    bounds: Option<Bounds>,
    /// An archive the corridor holds: `<layer>.pmtiles`, with its `sha256`.
    archive: Option<String>,
    sha256: Option<String>,
    /// A tile service: the layer's `name`, the `address` of one tile, and the
    /// names (never the value) of the credential it takes.
    name: Option<String>,
    address: Option<String>,
    token_var: Option<String>,
    token_header: Option<String>,
}

/// Lower-case ASCII, digits and `-`: the rule of every key of §3.2.
pub(crate) fn is_key(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

/// The first 16 hex digits of the SHA-256 of `bytes`: a digest in a key.
pub fn digest_of(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
        .chars()
        .take(DIGEST_HEX)
        .collect()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Spec {
    /// Reads and checks the text of a `corridor.toml`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let file: File = toml::from_str(text).map_err(|e| format!("{CORRIDOR_FILE}: {e}"))?;
        if !is_key(&file.name) {
            return Err(format!(
                "corridor name is lower-case ASCII, digits and `-`, not {:?}",
                file.name
            ));
        }
        file.bounds.check("corridor")?;
        let mut layers: Vec<Layer> = Vec::new();
        for l in file.layer {
            let (stem, tiles) = match (&l.archive, &l.address) {
                (Some(archive), None) => {
                    let stem = archive
                        .strip_suffix(".pmtiles")
                        .filter(|s| is_key(s))
                        .ok_or_else(|| {
                            format!(
                                "archive {archive:?} is `<layer>.pmtiles`, the layer lower-case \
                                 ASCII, digits and `-`"
                            )
                        })?
                        .to_owned();
                    let sha256 = l
                        .sha256
                        .clone()
                        .ok_or_else(|| format!("layer {stem}: an archive states its sha256"))?;
                    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err(format!("layer {stem}: sha256 is 64 hex digits"));
                    }
                    (
                        stem,
                        Tiles::Archive {
                            file: archive.clone(),
                            sha256: sha256.to_ascii_lowercase(),
                        },
                    )
                }
                (None, Some(address)) => {
                    let stem = l.name.clone().filter(|n| is_key(n)).ok_or(
                        "a layer read from a service states its `name`, lower-case ASCII, \
                                digits and `-`",
                    )?;
                    for part in ["{z}", "{x}", "{y}"] {
                        if !address.contains(part) {
                            return Err(format!("layer {stem}: the address states {part}"));
                        }
                    }
                    if l.sha256.is_some() {
                        return Err(format!(
                            "layer {stem}: a layer read from a service has no sha256 — nothing of \
                             it is kept"
                        ));
                    }
                    (
                        stem,
                        Tiles::Service {
                            address: address.clone(),
                            token_var: l.token_var.clone(),
                            token_header: l.token_header.clone(),
                        },
                    )
                }
                _ => {
                    return Err(
                        "a layer holds an `archive` or reads an `address`, one of the two"
                            .to_owned(),
                    )
                }
            };
            if layers.iter().any(|o| o.name == stem) {
                return Err(format!("layer {stem} is stated twice"));
            }
            if l.min_level > l.max_level || l.max_level > MAX_LEVEL {
                return Err(format!(
                    "layer {stem}: levels {}..={} are not within 0..={MAX_LEVEL} in order",
                    l.min_level, l.max_level
                ));
            }
            for (what, text) in [
                ("source", &l.source),
                ("licence", &l.licence),
                ("attribution", &l.attribution),
            ] {
                if text.trim().is_empty() {
                    return Err(format!("layer {stem}: {what} is stated"));
                }
            }
            let bounds = l.bounds.unwrap_or(file.bounds);
            bounds.check(&format!("layer {stem}"))?;
            layers.push(Layer {
                name: stem,
                role: l.role,
                source: l.source,
                licence: l.licence,
                attribution: l.attribution,
                min_level: l.min_level,
                max_level: l.max_level,
                bounds,
                tiles,
            });
        }
        for role in [Role::Terrain, Role::Imagery] {
            if !layers.iter().any(|l| l.role == role) {
                return Err(format!("a corridor has a {} layer", role.route()));
            }
        }
        Ok(Self {
            name: file.name,
            bounds: file.bounds,
            layers,
        })
    }

    /// The layers of a role, in file order: the order of precedence.
    pub fn of(&self, role: Role) -> impl Iterator<Item = &Layer> {
        self.layers.iter().filter(move |l| l.role == role)
    }

    /// Terrain's `layer.json`: the union of what its layers declare, per
    /// level, so a viewer asks for no terrain outside it.
    pub fn terrain_layer_json(&self) -> LayerJson {
        let min = self
            .of(Role::Terrain)
            .map(|l| l.min_level)
            .min()
            .unwrap_or(0);
        let max = self
            .of(Role::Terrain)
            .map(|l| l.max_level)
            .max()
            .unwrap_or(0);
        let available = (0..=max)
            .map(|level| {
                let mut ranges: Vec<AvailabilityRange> = Vec::new();
                for layer in self.of(Role::Terrain) {
                    if let Some(r) = layer.range(level) {
                        if !ranges.contains(&r) {
                            ranges.push(r);
                        }
                    }
                }
                ranges
            })
            .collect();
        let mut attribution: Vec<&str> = Vec::new();
        for l in self.of(Role::Terrain) {
            if !attribution.contains(&l.attribution.as_str()) {
                attribution.push(&l.attribution);
            }
        }
        LayerJson {
            format: "quantized-mesh-1.0".into(),
            scheme: Some("tms".into()),
            projection: Some("EPSG:4326".into()),
            tiles: vec!["{z}/{x}/{y}.terrain".into()],
            version: Some("1.0.0".into()),
            minzoom: min,
            maxzoom: max,
            metadata_availability: None,
            extensions: vec![TERRAIN_EXTENSION.into()],
            available,
            attribution: Some(attribution.join("; ")),
        }
    }

    /// The deepest level the imagery layers state: what the viewer's
    /// `--imagery-max-level` is told.
    pub fn imagery_max_level(&self) -> u32 {
        self.of(Role::Imagery)
            .map(|l| l.max_level)
            .max()
            .unwrap_or(0)
    }
}

/// Where a client's tile address lies in an archive: a geographic layer is
/// stored one level down (two tiles at level 0 do not fit one archive tile),
/// the project's convention for such layers; a web-mercator one as it is.
///
/// This is a copy of `tuile_tile_server::Grid::to_archive`, kept here so that
/// the bench's binary links none of the tile server's stack.
/// `tests/pin_tile_server.rs` is what holds it to the original.
pub fn archive_coord(role: Role, level: u32, x: u64, y: u64) -> Option<TileCoord> {
    // The grid's own bounds, as the tile server checks them: a geographic
    // level has twice as many columns as rows, and stops one level short.
    let (z, columns) = match role {
        Role::Terrain => (level.checked_add(1)?, 2u64.checked_shl(level)?),
        Role::Imagery => (level, 1u64.checked_shl(level)?),
    };
    let rows = 1u64.checked_shl(level)?;
    if x >= columns || y >= rows {
        return None;
    }
    TileCoord::new(
        u8::try_from(z).ok()?,
        u32::try_from(x).ok()?,
        u32::try_from(y).ok()?,
    )
    .ok()
}

/// Writes an archive of `role` at `path` from `tiles`, each at its client
/// address `(level, x, y)`. Tiles go in by tile id, so what is written does
/// not depend on the order they are given in: the same tiles give the same
/// bytes. A tile that does not fit the grid is an error, never skipped.
///
/// The writer is the tile server's `archive::write_raw` in the bench's own
/// words (same tile type, no compression, same header fix);
/// `tests/pin_tile_server.rs` is what holds the two to each other: what one
/// writes the other reads, tile for tile.
pub fn write_archive(
    path: &Path,
    role: Role,
    layer: &str,
    tiles: impl IntoIterator<Item = ((u32, u64, u64), Vec<u8>)>,
) -> Result<(), String> {
    let mut by_id: BTreeMap<u64, (TileCoord, Vec<u8>)> = BTreeMap::new();
    for ((level, x, y), bytes) in tiles {
        let coord = archive_coord(role, level, x, y)
            .ok_or_else(|| format!("{layer}: tile {level}/{x}/{y} is not on the grid"))?;
        by_id.insert(TileId::from(coord).value(), (coord, bytes));
    }
    let ids: Vec<(u64, TileCoord)> = by_id.iter().map(|(id, (c, _))| (*id, *c)).collect();
    let mut bytes: Vec<Option<Vec<u8>>> = by_id.into_values().map(|(_, b)| Some(b)).collect();
    write_archive_streaming(path, role, layer, &ids, |i| {
        bytes[i]
            .take()
            .ok_or_else(|| format!("{layer}: tile {i} read twice"))
    })
}

/// [`write_archive`] for tiles not held in memory: `ids` are the tiles'
/// ids with their archive coordinates, strictly ascending, and `bytes(i)`
/// gives the bytes of `ids[i]`, called once each, in order. What is held is
/// the one tile being written and the archive's directory.
pub fn write_archive_streaming(
    path: &Path,
    role: Role,
    layer: &str,
    ids: &[(u64, TileCoord)],
    mut bytes: impl FnMut(usize) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    if ids.windows(2).any(|w| w[0].0 >= w[1].0) {
        return Err(format!("{layer}: tile ids are not strictly ascending"));
    }
    let zooms = ids.iter().fold(None, |acc, (_, c)| {
        let z = c.z();
        Some(acc.map_or((z, z), |(lo, hi): (u8, u8)| (lo.min(z), hi.max(z))))
    });
    let metadata = serde_json::json!({
        "name": layer,
        "tuile:grid": role.grid(),
        "tuile:layer": layer,
    })
    .to_string();
    let mut builder = PmTilesWriter::new(role.tile_type())
        .tile_compression(Compression::None)
        .metadata(&metadata);
    if let Some((lo, hi)) = zooms {
        builder = builder.min_zoom(lo).max_zoom(hi).center_zoom(lo);
    }
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut writer = builder
        .create(std::io::BufWriter::new(file))
        .map_err(|e| format!("{layer}: {e}"))?;
    for (i, (_, coord)) in ids.iter().enumerate() {
        let data = bytes(i)?;
        writer
            .add_raw_tile(*coord, &data)
            .map_err(|e| format!("{layer}: {e}"))?;
    }
    writer.finalize().map_err(|e| format!("{layer}: {e}"))?;
    fix_empty_leaf_offset(path)
}

/// An archive without leaf directories states a leaf offset of 0 (the writer
/// of the `pmtiles` crate does); the reference verifier refuses that, and the
/// project's tile server points it at the tile data. The same here, so a
/// corridor's archive opens in the standard tools. Nothing else moves.
fn fix_empty_leaf_offset(path: &Path) -> Result<(), String> {
    use std::io::{Read, Seek, SeekFrom, Write};
    const HEADER_LEN: usize = 127;
    const LEAF_OFFSET: usize = 40;
    const LEAF_LENGTH: usize = 48;
    const DATA_OFFSET: usize = 56;
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(err)?;
    let mut header = [0u8; HEADER_LEN];
    f.read_exact(&mut header).map_err(err)?;
    let field = |at: usize| u64::from_le_bytes(header[at..at + 8].try_into().expect("8 bytes"));
    if field(LEAF_LENGTH) == 0 && field(LEAF_OFFSET) == 0 {
        f.seek(SeekFrom::Start(LEAF_OFFSET as u64)).map_err(err)?;
        f.write_all(&field(DATA_OFFSET).to_le_bytes())
            .map_err(err)?;
        f.flush().map_err(err)?;
    }
    Ok(())
}

/// An archive held in memory: reads are slices of one buffer.
pub struct MemBackend(Bytes);

impl AsyncBackend for MemBackend {
    async fn read(&self, offset: usize, length: usize) -> PmtResult<BackendResponse> {
        if offset > self.0.len() {
            return Err(PmtError::Reading(std::io::ErrorKind::UnexpectedEof.into()));
        }
        let end = offset.saturating_add(length).min(self.0.len());
        Ok(BackendResponse {
            bytes: self.0.slice(offset..end),
            data_version_string: None,
        })
    }
}

/// An archive read from memory.
pub type Reader = AsyncPmTilesReader<MemBackend, HashMapCache>;

/// Opens an archive held in `bytes`. Tiles are read with
/// [`archive_coord`]'s coordinates.
pub async fn open_reader(bytes: Bytes) -> PmtResult<Reader> {
    Reader::try_from_cached_source(MemBackend(bytes), HashMapCache::default()).await
}
