// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A 3D Tiles tileset over the film's globe, fetched while rendering.
//!
//! The packs are the ground's alone: a tileset is an input of the render,
//! not of the bake. The render opens it ([`Covering::open`]) and, for each
//! frame, settles its selection for the frame's camera with the engine's
//! own traversal — held until every tile it selects is loaded, as a bake
//! settles the ground — then enters what is new on the GPU as a surface
//! that covers the ground ([`tuile_film_gpu::Surface::Covering`]), draws
//! it, and lets go of what the frame no longer draws.
//!
//! **Nothing of it is kept.** A provider's terms may forbid storing or
//! pre-fetching its tiles: they are fetched over a transport with no
//! cache, held in this process's memory for as long as the frames that draw
//! them, and written nowhere — not in a pack, not in the tile store, not on
//! a disk.
//!
//! A frame selects the same tiles whichever part of the film it falls in:
//! the traversal is given no history (no hysteresis, nothing drawn before),
//! and a tile that cannot be fetched after [`TilesetOrder::tries`] tries
//! fails the part — the production tries the part again; a frame is never
//! drawn without its tiles.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use glam::{DVec2, DVec3};
use tuile_core::content::DecodedTileContent;
use tuile_core::fetch::TileFetcher;
use tuile_core::source::TileTree;
use tuile_core::source::{Loaded, TileId, TileLoader};
use tuile_core::tileset::Tileset;
use tuile_core::traversal::{
    traverse, Config, PriorityGroup, ResidentSet, TraversalOutput, ViewState,
};
use tuile_core::{TilesetLoader, TilesetTree};
use tuile_film::{NearMesh, TileKey};
use tuile_film_gpu::{FilmGpu, Surface, TileMesh};
use tuile_pack::BakedView;
use tuile_planetary::{Credit, Held, TilesetSource};
// What resolves an asset of the ground's service: a machine's alone.
#[cfg(not(target_arch = "wasm32"))]
use tuile_planetary::Sources;

use crate::Error;

/// The error 3D Tiles content is authored for: the specification's
/// customary 16 pixels, against which a tileset's geometric errors are
/// chosen. What a tileset is traversed at unless the order says otherwise.
pub const TILESET_ERROR_PX: f64 = 16.0;

/// How many times a tile is asked for before the part fails, unless the
/// order says otherwise.
pub const TILESET_TRIES: u32 = 3;

/// The high bits a covering tile's key carries: its own range of ids,
/// never a ground tile's (whose source tag is in bits 60–63, and 0).
const COVERING_KEYS: u64 = 0xF << 60;

/// How many tiles are asked for at once, unless the order says otherwise.
pub const TILESET_FETCHES_AT_ONCE: usize = 32;

/// The environment variable the ground's service's token is read from.
#[cfg(not(target_arch = "wasm32"))]
const TOKEN_VARIABLE: &str = "TUILE_ION_TOKEN";

/// Where a tileset comes from.
#[derive(Clone, PartialEq, Eq)]
pub enum TilesetFrom {
    /// An asset of the ground's service, by number: its endpoint names the
    /// root, the credits and how its tiles are fetched.
    Ion(u64),
    /// The root document's URL. Its query, if any, is carried to every
    /// request beneath.
    Url(url::Url),
}

impl TilesetFrom {
    /// From a command line's words: `ion:<asset>`, or an `http(s)` or
    /// `file` URL.
    pub fn parse(text: &str) -> Result<Self, String> {
        if let Some(asset) = text.strip_prefix("ion:") {
            return asset
                .parse()
                .map(Self::Ion)
                .map_err(|_| format!("{asset} is not an asset number"));
        }
        let url =
            url::Url::parse(text).map_err(|e| format!("a tileset is ion:<asset> or a URL: {e}"))?;
        match url.scheme() {
            "http" | "https" | "file" => Ok(Self::Url(url)),
            other => Err(format!(
                "a tileset's URL is http, https or file, not {other}"
            )),
        }
    }
}

/// Said without the values of a URL's query: a service may put its key
/// there, and this is printed into logs and named into a film's key.
impl std::fmt::Debug for TilesetFrom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ion(asset) => write!(f, "Ion({asset})"),
            Self::Url(url) => write!(f, "Url({})", tuile_core::fetch::redact(url.as_str())),
        }
    }
}

/// A tileset a film draws over its globe, as the order states it.
#[derive(Debug, Clone, PartialEq)]
pub struct TilesetOrder {
    pub from: TilesetFrom,
    /// The screen-space error it is traversed at, in pixels.
    pub sse: f64,
    /// Times a tile is asked for before the part fails.
    pub tries: u32,
    /// Tiles asked for at once.
    pub at_once: usize,
    /// What the order states of the filter on its colour, when its
    /// material carries its light (`tuile_atmosphere::baked`): each number
    /// the law's unless stated here.
    pub filter: tuile_atmosphere::baked::BakedFilter,
}

impl TilesetOrder {
    /// `from`, at the 3D Tiles convention's error.
    pub fn of(from: TilesetFrom) -> Self {
        Self {
            from,
            sse: TILESET_ERROR_PX,
            tries: TILESET_TRIES,
            at_once: TILESET_FETCHES_AT_ONCE,
            filter: tuile_atmosphere::baked::BakedFilter::default(),
        }
    }

    /// Its source: the root, the fetcher, the credits. An asset of the
    /// ground's service is resolved with the environment's token.
    #[cfg(not(target_arch = "wasm32"))]
    async fn source(&self) -> Result<TilesetSource, Error> {
        match &self.from {
            TilesetFrom::Url(url) => Ok(TilesetSource {
                url: url.clone(),
                fetcher: Arc::new(tuile_core::fetch::HttpFetcher::default()),
                credits: Vec::new(),
            }),
            TilesetFrom::Ion(asset) => {
                let token = std::env::var(TOKEN_VARIABLE)
                    .map_err(|_| format!("a tileset of the service needs {TOKEN_VARIABLE}"))?;
                // A transport with no cache: nothing it fetches is kept.
                let http = Arc::new(tuile_cesium_ion::ReqwestHttp::default());
                let sources = tuile_cesium_ion::IonSources::new(
                    http,
                    Arc::new(tuile_core::fetch::FsFetcher),
                    token,
                );
                let asset = i64::try_from(*asset).map_err(|e| e.to_string())?;
                Ok(sources.tileset(asset).await?)
            }
        }
    }

    /// In a page, no tileset over the globe yet: its fetcher is a
    /// machine's.
    #[cfg(target_arch = "wasm32")]
    async fn source(&self) -> Result<TilesetSource, Error> {
        Err(format!(
            "a tileset over the globe ({:?}) is not drawn in a page yet",
            self.from
        )
        .into())
    }
}

/// A tile the session has fetched: what it drew, or that it opened onto
/// more tree.
enum Kept {
    Content(Arc<DecodedTileContent>),
    Expanded,
}

/// What one frame draws of the tileset.
#[derive(Debug, Default)]
pub struct CoveringFrame {
    /// The keys of its meshes, as the GPU holds them.
    pub keys: Vec<TileKey>,
    /// The credits its tiles and the source ask for, in one line.
    pub credits: String,
    /// The distance from the eye to the nearest of its triangles.
    pub clearance: Option<f64>,
}

/// A tileset open for a film's render.
pub struct Covering {
    tree: TilesetTree,
    loader: TilesetLoader<Held<dyn TileFetcher>>,
    credits: Vec<Credit>,
    config: Config,
    tries: u32,
    at_once: usize,
    held: HashMap<TileId, Kept>,
    /// The tiles on the GPU, and their meshes' keys.
    entered: HashMap<TileId, Vec<TileKey>>,
    /// What was decoded of the tiles fetched, in bytes, for the render's
    /// account.
    pub decoded: u64,
    /// The last frame's selection, each tile with the screen-space error it
    /// was selected at.
    last: Vec<(TileId, f64)>,
    /// The probe of cuts: see [`Self::probe_cuts`].
    probe_cuts: Option<f64>,
}

impl Covering {
    /// The tileset `order` names, its root fetched.
    pub async fn open(order: &TilesetOrder) -> Result<Self, Error> {
        let source = order.source().await?;
        Self::over(source, order).await
    }

    /// The tileset `source` serves, traversed as `order` says.
    pub async fn over(source: TilesetSource, order: &TilesetOrder) -> Result<Self, Error> {
        let root = source
            .fetcher
            .fetch(&source.url)
            .await
            .map_err(|e| format!("the tileset's root: {e}"))?;
        let tileset = Tileset::from_json_bytes(&root, &source.url)
            .map_err(|e| format!("the tileset's root: {e}"))?;
        let arena = Arc::new(RwLock::new(tileset));
        Ok(Self {
            tree: TilesetTree::new(Arc::clone(&arena)),
            loader: TilesetLoader::new(arena, Arc::new(Held(source.fetcher))),
            credits: source.credits,
            config: settled_config(order.sse),
            tries: order.tries.max(1),
            at_once: order.at_once.max(1),
            held: HashMap::new(),
            entered: HashMap::new(),
            decoded: 0,
            last: Vec::new(),
            probe_cuts: None,
        })
    }

    /// The tiles `view`, `size` pixels, draws: selected once every tile
    /// the selection wants is fetched.
    pub async fn settle(
        &mut self,
        view: &BakedView,
        size: (u32, u32),
    ) -> Result<Vec<TileId>, Error> {
        let views = [view_state(view, size)];
        let mut out = TraversalOutput::default();
        loop {
            self.select(&views, &mut out);
            let wanted = wanted(&out);
            if wanted.is_empty() {
                self.last.clone_from(&out.selected);
                return Ok(out.selected.iter().map(|(id, _)| *id).collect());
            }
            self.fetch_all(&wanted).await?;
        }
    }

    /// A probe: the triangles on a tile's cut painted flat — those lying on
    /// it in magenta, those bordering it in cyan — and the rest drawn as
    /// ever. The cut is where the tile's vertices reach furthest along its
    /// volume's horizontal axes; a vertex is on it within `factor` times the
    /// tile's geometric error. Set before any tile is entered.
    pub fn probe_cuts(&mut self, factor: Option<f64>) {
        self.probe_cuts = factor;
    }

    /// The last frame's selection, one line a tile: its id, its level, its
    /// geometric error, the screen-space error it was selected at, its
    /// triangles, the ECEF box its vertices span, and its bounding volume —
    /// what the probe of tiles prints.
    pub fn listing(&self) -> Vec<String> {
        self.last
            .iter()
            .map(|&(id, sse)| {
                let tile = self.tree.properties(id);
                let extent = match self.held.get(&id) {
                    Some(Kept::Content(content)) => extent_ecef(content)
                        .map_or("none".to_string(), |(lo, hi)| {
                            format!("{:.3?} {:.3?}", lo.to_array(), hi.to_array())
                        }),
                    _ => "not held".to_string(),
                };
                format!(
                    "tile {} level {} error {:.4} m sse {:.3} px triangles {} extent {extent} volume {:?}",
                    id.0,
                    self.tree.level(id),
                    tile.geometric_error,
                    sse,
                    match self.held.get(&id) {
                        Some(Kept::Content(c)) =>
                            c.meshes.iter().map(|m| m.indices.len() / 3).sum::<usize>(),
                        _ => 0,
                    },
                    tile.bounding_volume
                )
            })
            .collect()
    }

    /// One pass of the traversal, over what is held, with no history.
    fn select(&self, views: &[ViewState], out: &mut TraversalOutput) {
        let mut resident = ResidentSet::default();
        for id in self.held.keys() {
            resident.insert(*id);
        }
        out.clear();
        let none = HashSet::new();
        traverse(
            &self.tree,
            &resident,
            views,
            &self.config,
            0,
            &none,
            &none,
            out,
        );
    }

    /// `tiles`, fetched and decoded, so many at once.
    async fn fetch_all(&mut self, tiles: &[TileId]) -> Result<(), Error> {
        use futures_util::StreamExt;
        let this = &*self;
        let loaded: Vec<(TileId, Result<Kept, Error>)> = futures_util::stream::iter(tiles)
            .map(|id| async move { (*id, this.fetch(*id).await) })
            .buffer_unordered(this.at_once)
            .collect()
            .await;
        for (id, kept) in loaded {
            let kept = kept?;
            if let Kept::Content(content) = &kept {
                self.decoded += content_bytes(content);
            }
            self.held.insert(id, kept);
        }
        Ok(())
    }

    /// One tile, tried up to the order's number of times.
    async fn fetch(&self, id: TileId) -> Result<Kept, Error> {
        let mut last = String::new();
        for _ in 0..self.tries {
            match self.loader.load(id).await {
                Ok(Loaded::Content(content)) => return Ok(Kept::Content(Arc::new(content))),
                Ok(Loaded::Expanded) => return Ok(Kept::Expanded),
                Err(e) => last = e.to_string(),
            }
        }
        Err(format!(
            "tileset tile {} not fetched in {} tries: {last}",
            id.0, self.tries
        )
        .into())
    }

    /// Enters what `selected` draws and the GPU does not hold yet, and
    /// says what the frame draws. Nothing is let go here: see
    /// [`Self::let_go`], after the frame is drawn.
    pub fn enter(
        &mut self,
        gpu: &mut FilmGpu,
        selected: &[TileId],
        eye: DVec3,
    ) -> Result<CoveringFrame, Error> {
        let mut frame = self.seen(selected, eye);
        let new: Vec<(TileId, Arc<DecodedTileContent>)> = selected
            .iter()
            .filter(|id| !self.entered.contains_key(id))
            .filter_map(|id| match self.held.get(id) {
                Some(Kept::Content(content)) => Some((*id, Arc::clone(content))),
                _ => None,
            })
            .collect();
        for (id, content) in new {
            let cuts = self.probe_cuts.and_then(|factor| self.cut_of(id, factor));
            let keys = enter_content(gpu, id, &content, cuts)?;
            self.entered.insert(id, keys);
        }
        frame.keys = selected
            .iter()
            .filter_map(|id| self.entered.get(id))
            .flatten()
            .copied()
            .collect();
        Ok(frame)
    }

    /// The cut of tile `id` for the probe: its volume's horizontal axes and
    /// the tolerance, `factor` times its geometric error. None for a tile
    /// bounded by a sphere, which has no axes.
    fn cut_of(&self, id: TileId, factor: f64) -> Option<Cut> {
        let tile = self.tree.properties(id);
        let tuile_core::math::BoundingVolume::Obb(obb) = tile.bounding_volume else {
            return None;
        };
        let up = obb.center.normalize();
        let axes = [
            obb.half_axes.x_axis,
            obb.half_axes.y_axis,
            obb.half_axes.z_axis,
        ]
        .map(DVec3::normalize);
        let vertical = (0..3)
            .max_by(|&a, &b| axes[a].dot(up).abs().total_cmp(&axes[b].dot(up).abs()))
            .unwrap_or(2);
        let mut horizontal = axes.iter().enumerate().filter(|(k, _)| *k != vertical);
        let (Some((_, a)), Some((_, b))) = (horizontal.next(), horizontal.next()) else {
            return None;
        };
        Some(Cut {
            horizontal: [*a, *b],
            tolerance: factor * tile.geometric_error,
        })
    }

    /// What `selected` asks of the picture, seen from `eye`: its credits
    /// and its clearance (no keys: they are the GPU's).
    fn seen(&self, selected: &[TileId], eye: DVec3) -> CoveringFrame {
        let contents: Vec<&DecodedTileContent> = self
            .contents(selected)
            .map(|(_, content)| content)
            .collect();
        let copyrights: Vec<Arc<str>> = contents
            .iter()
            .filter_map(|c| c.copyright.clone())
            .collect();
        CoveringFrame {
            keys: Vec::new(),
            credits: tuile_planetary::credit_line(&self.credits, &copyrights),
            clearance: tuile_film::clearance(eye, contents.into_iter().flat_map(near_meshes)),
        }
    }

    /// The contents `selected` draws, of those held.
    fn contents<'a>(
        &'a self,
        selected: &'a [TileId],
    ) -> impl Iterator<Item = (TileId, &'a DecodedTileContent)> + 'a {
        selected.iter().filter_map(|id| match self.held.get(id) {
            Some(Kept::Content(content)) => Some((*id, content.as_ref())),
            _ => None,
        })
    }

    /// Lets go of what the frame just drawn did not draw: on the GPU, and
    /// in memory — content and all, so that nothing is kept that is not
    /// being drawn. The tree's grafts stay: they are its shape, not tiles.
    pub fn let_go(&mut self, gpu: &mut FilmGpu, selected: &[TileId]) {
        for key in self.forget(selected) {
            gpu.leave(&key);
        }
    }

    /// What [`Self::let_go`] lets go of in memory; the keys to take off
    /// the GPU.
    fn forget(&mut self, selected: &[TileId]) -> Vec<TileKey> {
        let drawn: HashSet<TileId> = selected.iter().copied().collect();
        let mut gone = Vec::new();
        self.entered.retain(|id, keys| {
            let keep = drawn.contains(id);
            if !keep {
                gone.append(keys);
            }
            keep
        });
        self.held
            .retain(|id, held| matches!(held, Kept::Expanded) || drawn.contains(id));
        gone
    }

    /// How many tiles' contents are held in memory now.
    pub fn held(&self) -> usize {
        self.held
            .values()
            .filter(|h| matches!(h, Kept::Content(_)))
            .count()
    }
}

/// The traversal of a film's tileset: the batch contract — hold until
/// ready, no history, nothing given up for being slow — at `sse`.
fn settled_config(sse: f64) -> Config {
    Config {
        maximum_screen_space_error: sse,
        forbid_holes: true,
        refine_hysteresis: 0.0,
        loading_descendant_limit: u32::MAX,
        preload_ancestors: false,
        preload_siblings: false,
        ..Config::default()
    }
}

/// What a pass still wants fetched: everything but speculation.
fn wanted(out: &TraversalOutput) -> Vec<TileId> {
    let mut tiles: Vec<TileId> = out
        .requests
        .iter()
        .filter(|r| r.group != PriorityGroup::Preload)
        .map(|r| r.tile)
        .collect();
    tiles.sort_by_key(|t| t.0);
    tiles.dedup();
    tiles
}

/// The traversal's view of the frame's camera, at the picture's size.
fn view_state(view: &BakedView, (width, height): (u32, u32)) -> ViewState {
    ViewState::perspective(
        DVec3::from_array(view.position),
        DVec3::from_array(view.direction),
        DVec3::from_array(view.up),
        DVec2::new(f64::from(width), f64::from(height)),
        view.fovy_rad,
    )
}

/// The key of mesh `mesh` of tileset tile `id`.
fn key_of(id: TileId, mesh: usize) -> TileKey {
    TileKey {
        id: COVERING_KEYS | id.0,
        drape: mesh as u64,
    }
}

/// A tile's cut, for the probe of cuts: its volume's two horizontal axes
/// (unit, ECEF) and how near a vertex lies to it, metres.
#[derive(Debug, Clone, Copy)]
struct Cut {
    horizontal: [DVec3; 2],
    tolerance: f64,
}

/// What a triangle is to its tile's cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnCut {
    /// Fewer than two of its vertices on any one plane of the cut.
    Inside,
    /// Two of its vertices on one plane: it borders the cut.
    Edge,
    /// All three on one plane: it lies on the cut.
    Wall,
}

impl OnCut {
    /// The flat colour the probe paints it in; none for the inside.
    fn paint(self) -> Option<[f32; 4]> {
        match self {
            OnCut::Inside => None,
            OnCut::Edge => Some([0.0, 1.0, 1.0, 1.0]),
            OnCut::Wall => Some([1.0, 0.0, 1.0, 1.0]),
        }
    }
}

/// Each triangle of `indices` over `positions` against `cut`: the four
/// planes, two along each horizontal axis, where the vertices reach least
/// and most.
fn on_cut(positions: &[[f32; 3]], indices: &[u32], cut: Cut) -> Vec<OnCut> {
    let along: Vec<[f64; 2]> = positions
        .iter()
        .map(|p| {
            let p = DVec3::from_array(p.map(f64::from));
            cut.horizontal.map(|axis| p.dot(axis))
        })
        .collect();
    let mut low = [f64::INFINITY; 2];
    let mut high = [f64::NEG_INFINITY; 2];
    for a in &along {
        for k in 0..2 {
            low[k] = low[k].min(a[k]);
            high[k] = high[k].max(a[k]);
        }
    }
    // Which of the four planes each vertex lies on, a bit a plane.
    let planes: Vec<u8> = along
        .iter()
        .map(|a| {
            (0..2).fold(0u8, |bits, k| {
                bits | (u8::from((a[k] - low[k]).abs() <= cut.tolerance) << (2 * k))
                    | (u8::from((high[k] - a[k]).abs() <= cut.tolerance) << (2 * k + 1))
            })
        })
        .collect();
    indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| {
            let most = (0..4)
                .map(|plane| {
                    t.iter()
                        .filter(|&&i| planes[i as usize] & (1 << plane) != 0)
                        .count()
                })
                .max()
                .unwrap_or(0);
            match most {
                3 => OnCut::Wall,
                2 => OnCut::Edge,
                _ => OnCut::Inside,
            }
        })
        .collect()
}

/// A mesh's triangles to enter, and the flat colour they are painted in
/// under the probe of cuts (none: the mesh's own material).
type Part<'a> = (Cow<'a, [u32]>, Option<[f32; 4]>);

/// Every mesh of `content` entered as a covering surface; their keys.
/// Under the probe of cuts, each mesh is entered as three: its inside as
/// ever, and what borders and lies on `cuts` painted flat.
fn enter_content(
    gpu: &mut FilmGpu,
    id: TileId,
    content: &DecodedTileContent,
    cuts: Option<Cut>,
) -> Result<Vec<TileKey>, Error> {
    let mut keys = Vec::with_capacity(content.meshes.len());
    for (n, mesh) in content.meshes.iter().enumerate() {
        let parts: Vec<Part<'_>> = match cuts {
            None => vec![(Cow::Borrowed(&mesh.indices[..]), None)],
            Some(cut) => {
                let kinds = on_cut(&mesh.positions, &mesh.indices, cut);
                [OnCut::Inside, OnCut::Edge, OnCut::Wall]
                    .into_iter()
                    .map(|kind| {
                        let indices: Vec<u32> = mesh
                            .indices
                            .as_chunks::<3>()
                            .0
                            .iter()
                            .zip(&kinds)
                            .filter(|(_, k)| **k == kind)
                            .flat_map(|(t, _)| t.iter().copied())
                            .collect();
                        (Cow::Owned(indices), kind.paint())
                    })
                    .collect()
            }
        };
        for (part, (indices, paint)) in parts.into_iter().enumerate() {
            if indices.is_empty() {
                continue;
            }
            // Under the probe, a mesh's three parts each a key of its own.
            let key = match cuts {
                None => key_of(id, n),
                Some(_) => key_of(id, n * 3 + part),
            };
            let albedo = match paint {
                None => albedo_of(gpu, content, mesh.material.base_color_texture)?,
                Some(_) => None,
            };
            let positions: &[f32] = mesh.positions.as_flattened();
            let normals: &[f32] = mesh
                .normals
                .as_deref()
                .map_or(&[], <[[f32; 3]]>::as_flattened);
            let uvs: &[f32] = mesh.uvs.as_deref().map_or(&[], <[[f32; 2]]>::as_flattened);
            gpu.enter_surface(
                key,
                &TileMesh {
                    origin_ecef: content.local_origin_ecef.to_array(),
                    positions: bytes(positions),
                    normals: bytes(normals),
                    uvs: bytes(uvs),
                    indices: bytes(&indices),
                    index_count: indices.len() as u32,
                    base_color_factor: paint.unwrap_or(mesh.material.base_color_factor),
                },
                albedo,
                Surface::Covering {
                    unlit: mesh.material.unlit,
                },
            )?;
            keys.push(key);
        }
    }
    Ok(keys)
}

/// Little-endian bytes of what the GPU reads as they lie.
fn bytes<T: bytemuck::Pod>(values: &[T]) -> &[u8] {
    bytemuck::cast_slice(values)
}

/// A mesh's texture, uploaded with its mips to come.
fn albedo_of(
    gpu: &FilmGpu,
    content: &DecodedTileContent,
    texture: Option<usize>,
) -> Result<Option<wgpu::Texture>, Error> {
    let Some(texture) = texture.and_then(|i| content.textures.get(i)) else {
        return Ok(None);
    };
    let rgba = texture
        .rgba8()
        .ok_or("a tileset's texture is read as RGBA8 only")?;
    let made = gpu.create_albedo(texture.width, texture.height);
    gpu.write_rgba(&made, rgba);
    Ok(Some(made))
}

/// `content`'s meshes as the near plane reads them.
fn near_meshes(content: &DecodedTileContent) -> impl Iterator<Item = NearMesh<'_>> {
    content.meshes.iter().map(|mesh| {
        let (centre, radius) = sphere(&mesh.positions);
        NearMesh {
            origin_ecef: content.local_origin_ecef,
            positions: &mesh.positions,
            indices: &mesh.indices,
            centre: content.local_origin_ecef + centre,
            radius,
        }
    })
}

/// The box, ECEF axes, its vertices span: the corners least and most.
fn extent_ecef(content: &DecodedTileContent) -> Option<(DVec3, DVec3)> {
    let mut points = content
        .meshes
        .iter()
        .flat_map(|m| m.positions.iter())
        .map(|p| content.local_origin_ecef + DVec3::from_array(p.map(f64::from)));
    let first = points.next()?;
    Some(points.fold((first, first), |(lo, hi), p| (lo.min(p), hi.max(p))))
}

/// What `content` holds decoded: its meshes and textures.
fn content_bytes(content: &DecodedTileContent) -> u64 {
    let meshes: usize = content
        .meshes
        .iter()
        .map(|m| m.positions.len() * 12 + m.indices.len() * 4)
        .sum();
    let textures: usize = content
        .textures
        .iter()
        .map(|t| t.rgba8().map_or(0, <[u8]>::len))
        .sum();
    (meshes + textures) as u64
}

/// A sphere about the box `positions` fill.
fn sphere(positions: &[[f32; 3]]) -> (DVec3, f64) {
    let (mut low, mut high) = (DVec3::INFINITY, DVec3::NEG_INFINITY);
    for p in positions {
        let p = DVec3::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2]));
        (low, high) = (low.min(p), high.max(p));
    }
    if !low.is_finite() {
        return (DVec3::ZERO, 0.0);
    }
    ((low + high) / 2.0, (high - low).length() / 2.0)
}

#[cfg(test)]
mod tests;
