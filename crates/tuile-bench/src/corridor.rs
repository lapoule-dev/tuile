// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The corridor staged in memory and looked up: `docs/23-flight-bench.md`
//! §3.1 and §3.2. The corridor's format, its checks and its writer are
//! `tuile_raster_bake::corridor`.
//!
//! **Opening stages the corridor in memory** ([`Corridor::open`]): every
//! archive is read once into one buffer and hashed there, once, so a run
//! reads no disk and the checksum costs one pass over bytes already read
//! (about a second and a half per gigabyte of SHA-256 on a core without
//! hardware support, much less with it). Resident cost is the archives' total
//! size, which [`Corridor::staged_bytes`] reports and
//! [`StageOptions::max_staged_bytes`] bounds before anything is read.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use pmtiles::Compression;
use sha2::{Digest, Sha256};
use tuile_raster_bake::corridor::{
    archive_coord, digest_of, hex, open_reader, Layer, Reader, Role, Spec, Tiles, CORRIDOR_FILE,
};

use crate::scenario::Scenario;

/// How a corridor is opened.
#[derive(Debug, Clone, Copy, Default)]
pub struct StageOptions {
    /// Refuse a corridor whose archives total more than this, before reading
    /// any. `None`: no limit (the runner states one for its task).
    pub max_staged_bytes: Option<u64>,
}

/// One layer, ready to answer: an archive staged in memory, or a service the
/// run reads and keeps nothing of (§3.1).
pub struct Staged {
    pub layer: Layer,
    /// The archive's size, bytes; zero for a layer read from a service, which
    /// holds nothing before the first tile is asked for.
    pub bytes: u64,
    source: Source,
}

enum Source {
    Archive(Reader),
    Service(Service),
}

/// A layer read from a tile service. The credential, when the layer names
/// one, is read once from the environment and lives only here: it is in no
/// record, no log and no manifest.
/// A tile as a service answered it: its bytes, and what the service says it
/// is; `None` where the service does not have it.
type Answered = Option<(Bytes, String)>;

/// One tile's answer, filled once however many askers wait for it.
type Cell = Arc<tokio::sync::OnceCell<Answered>>;

struct Service {
    address: String,
    header: Option<(String, String)>,
    http: reqwest::Client,
    /// What has been answered already. A tile is asked of the service once in
    /// a run, however many drapes and frames want it.
    answered: std::sync::Mutex<HashMap<(u32, u64, u64), Cell>>,
}

impl Service {
    fn open(layer: &Layer) -> Result<Self, String> {
        let Tiles::Service {
            address,
            token_var,
            token_header,
        } = &layer.tiles
        else {
            return Err(format!("layer {}: not read from a service", layer.name));
        };
        let header = match (token_var, token_header) {
            (Some(var), Some(name)) => {
                let value = std::env::var(var).map_err(|_| {
                    format!(
                        "layer {}: {var} is not set — the service's credential is given by the \
                         environment, under the name the corridor states",
                        layer.name
                    )
                })?;
                Some((name.clone(), value))
            }
            (None, None) => None,
            _ => {
                return Err(format!(
                    "layer {}: a credential states both its variable and its header",
                    layer.name
                ))
            }
        };
        Ok(Self {
            address: address.clone(),
            header,
            http: reqwest::Client::builder()
                // A read that never comes back would hang a run; it is a tile
                // not answered instead, and the record says so.
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .map_err(|e| format!("layer {}: {e}", layer.name))?,
            answered: std::sync::Mutex::new(HashMap::new()),
        })
    }

    /// The tile, and what the service says it is; `None` when the service
    /// does not have it. Asked of the service once in a run.
    async fn tile(&self, level: u32, x: u64, y: u64) -> Answered {
        // The cell is taken under a lock held for no longer than the lookup:
        // the reads themselves run together, as the viewer asked them, and a
        // tile asked for twice is fetched once because both askers wait on
        // the same cell.
        let cell = {
            let mut answered = self.answered.lock().expect("the memo's lock");
            Arc::clone(answered.entry((level, x, y)).or_default())
        };
        cell.get_or_init(|| self.fetch(level, x, y)).await.clone()
    }

    async fn fetch(&self, level: u32, x: u64, y: u64) -> Answered {
        let address = self
            .address
            .replace("{z}", &level.to_string())
            .replace("{x}", &x.to_string())
            .replace("{y}", &y.to_string());
        let mut request = self.http.get(&address);
        if let Some((name, value)) = &self.header {
            request = request.header(name, value);
        }
        match request.send().await {
            Ok(response) if response.status().is_success() => {
                let stated = response
                    .headers()
                    .get(reqwest::header::ETAG)
                    .and_then(|v| v.to_str().ok())
                    // An entity tag, strong or weak: `W/"…"` and `"…"` name
                    // the same bytes, so the record holds neither form's
                    // punctuation.
                    .map(|v| {
                        v.trim()
                            .trim_start_matches("W/")
                            .trim_matches('"')
                            .to_owned()
                    })
                    .filter(|v| !v.is_empty());
                match response.bytes().await {
                    // What the service says this tile is: the version it
                    // states, and failing that the digest of the bytes
                    // themselves. It is what two runs are compared by.
                    Ok(body) => {
                        let identity = stated.unwrap_or_else(|| digest_of(&body));
                        Some((body, identity))
                    }
                    Err(_) => None,
                }
            }
            _ => None,
        }
    }
}

/// What looking a tile up found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    /// A layer declares the tile and answered it, with what its source says
    /// the tile is: an archive's layer says nothing (the archive's own digest
    /// is checked when it is staged), a service's says its version or the
    /// digest of the bytes (§3.1).
    Held {
        layer: usize,
        bytes: Bytes,
        identity: Option<String>,
    },
    /// At least one layer declares the tile and none holds it: the corridor
    /// is defective.
    Incomplete,
    /// No layer declares it.
    Outside,
}

/// A corridor, opened, verified and staged in memory.
pub struct Corridor {
    pub spec: Spec,
    /// The first 16 hex digits of the SHA-256 of `corridor.toml`'s bytes.
    pub digest: String,
    pub dir: PathBuf,
    layers: Vec<Staged>,
    staged_bytes: u64,
}

impl Corridor {
    /// Opens `dir` (`…/corridors/<name>/<digest>`): reads and checks
    /// `corridor.toml`, checks the directory against its name and digest,
    /// reads every archive into memory and verifies its `sha256` there.
    ///
    /// Reads and hashes each archive once, on a blocking thread of its own,
    /// the archives in parallel; the hash is one pass over bytes already in
    /// memory, so verifying costs no second read of the disk.
    pub async fn open(dir: &Path, options: StageOptions) -> Result<Self, String> {
        let dir = dir
            .canonicalize()
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        let file = dir.join(CORRIDOR_FILE);
        let raw = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let text = std::str::from_utf8(&raw).map_err(|e| format!("{CORRIDOR_FILE}: {e}"))?;
        let spec = Spec::parse(text)?;
        let digest = digest_of(&raw);
        let component = |p: Option<&Path>| {
            p.and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .map(str::to_owned)
        };
        if component(Some(&dir)).as_deref() != Some(digest.as_str()) {
            return Err(format!(
                "{} is not where its corridor.toml belongs: the digest of the file is {digest}",
                dir.display()
            ));
        }
        if component(dir.parent()).as_deref() != Some(spec.name.as_str()) {
            return Err(format!(
                "{} is not where corridor {} belongs: the parent directory is named for it",
                dir.display(),
                spec.name
            ));
        }
        let mut total = 0u64;
        for layer in &spec.layers {
            let Some(archive) = layer.tiles.archive() else {
                // A layer read from a service stages nothing: the bench keeps
                // no tiles (§3.1).
                continue;
            };
            let path = dir.join(archive);
            total += std::fs::metadata(&path)
                .map_err(|e| format!("layer {}: {}: {e}", layer.name, path.display()))?
                .len();
        }
        if let Some(limit) = options.max_staged_bytes {
            if total > limit {
                return Err(format!(
                    "the corridor's archives total {total} bytes, over the {limit} allowed to \
                     stage in memory"
                ));
            }
        }
        let staging = spec
            .layers
            .iter()
            .filter(|l| l.tiles.archive().is_some())
            .cloned()
            .map(|layer| {
                let path = dir.join(layer.tiles.archive().unwrap_or_default());
                async move {
                    let staged = tokio::task::spawn_blocking(move || stage(layer, &path))
                        .await
                        .map_err(|e| e.to_string())??;
                    Ok::<_, String>(staged)
                }
            });
        let bytes = futures_util::future::try_join_all(staging).await?;
        let mut staged: HashMap<String, Staged> = HashMap::new();
        for (layer, data) in bytes {
            let size = data.len() as u64;
            let reader = open_reader(data).await.map_err(|e| {
                format!(
                    "layer {}: {}: {e}",
                    layer.name,
                    layer.tiles.archive().unwrap_or_default()
                )
            })?;
            let header = reader.get_header();
            if header.tile_compression != Compression::None {
                return Err(format!(
                    "layer {}: the archive's tiles are compressed ({:?}); a corridor's are stored \
                     as served",
                    layer.name, header.tile_compression
                ));
            }
            if header.tile_type != layer.role.tile_type() {
                return Err(format!(
                    "layer {}: the archive holds {:?}, a {} layer's are {:?}",
                    layer.name,
                    header.tile_type,
                    layer.role.route(),
                    layer.role.tile_type()
                ));
            }
            staged.insert(
                layer.name.clone(),
                Staged {
                    layer,
                    bytes: size,
                    source: Source::Archive(reader),
                },
            );
        }
        // The file's order is the order of precedence (§3.1), services and
        // archives alike.
        let mut layers = Vec::with_capacity(spec.layers.len());
        for layer in &spec.layers {
            let one = match staged.remove(&layer.name) {
                Some(one) => one,
                None => Staged {
                    layer: layer.clone(),
                    bytes: 0,
                    source: Source::Service(Service::open(layer)?),
                },
            };
            layers.push(one);
        }
        Ok(Self {
            spec,
            digest,
            dir,
            layers,
            staged_bytes: total,
        })
    }

    /// The archives' total size: what staging holds in memory, bytes.
    pub fn staged_bytes(&self) -> u64 {
        self.staged_bytes
    }

    /// The staged layers, in file order.
    pub fn layers(&self) -> &[Staged] {
        &self.layers
    }

    /// Checks the corridor opened against the scenario that will fly it: the
    /// scenario names this corridor and the digest it was composed over.
    pub fn check_scenario(&self, scenario: &Scenario) -> Result<(), String> {
        let name = scenario
            .corridor
            .as_deref()
            .ok_or("the scenario names no corridor (scenario.corridor)")?;
        let digest = scenario
            .corridor_digest
            .as_deref()
            .ok_or("the scenario names no corridor digest (scenario.corridor_digest)")?;
        if name != self.spec.name {
            return Err(format!(
                "the scenario flies corridor {name}, this is {}",
                self.spec.name
            ));
        }
        if digest != self.digest {
            return Err(format!(
                "the scenario was composed over corridor digest {digest}, this corridor's is {}",
                self.digest
            ));
        }
        Ok(())
    }

    /// Looks tile `(level, x, y)` up as a client addresses it (terrain TMS,
    /// imagery XYZ): the first layer of the role, in file order, that
    /// declares it and holds it answers.
    pub async fn lookup(&self, role: Role, level: u32, x: u64, y: u64) -> Lookup {
        let mut declared = false;
        for (index, staged) in self.layers.iter().enumerate() {
            if staged.layer.role != role || !staged.layer.declares(level, x, y) {
                continue;
            }
            declared = true;
            let Some(coord) = archive_coord(role, level, x, y) else {
                continue;
            };
            match &staged.source {
                Source::Archive(reader) => {
                    if let Ok(Some(bytes)) = reader.get_tile(coord).await {
                        return Lookup::Held {
                            layer: index,
                            bytes,
                            identity: None,
                        };
                    }
                }
                Source::Service(service) => {
                    if let Some((bytes, identity)) = service.tile(level, x, y).await {
                        return Lookup::Held {
                            layer: index,
                            bytes,
                            identity: Some(identity),
                        };
                    }
                }
            }
        }
        if declared {
            Lookup::Incomplete
        } else {
            Lookup::Outside
        }
    }
}

/// Reads an archive into memory and checks its checksum there.
fn stage(layer: Layer, path: &Path) -> Result<(Layer, Bytes), String> {
    let data = std::fs::read(path)
        .map_err(|e| format!("layer {}: {}: {e}", layer.name, path.display()))?;
    let got = hex(&Sha256::digest(&data));
    let stated = layer.tiles.sha256().unwrap_or_default();
    if got != stated {
        return Err(format!(
            "layer {}: archive {} has sha256 {got}, corridor.toml says {stated}",
            layer.name,
            layer.tiles.archive().unwrap_or_default(),
        ));
    }
    Ok((layer, Bytes::from(data)))
}
