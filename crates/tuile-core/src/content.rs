// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Tile content: the [`TileContent`] type and the raw → decoded transition.
//!
//! `TileContent::Raw` (the payload's own bytes) is the only form that ever
//! crosses a wire; `TileContent::Decoded` is what renderers consume and only
//! exists in the consumer's memory (`docs/01-architecture.md`).
//!
//! **This crate knows no content format.** It states what a format must
//! answer — [`ContentCodec`] — and keeps the vocabulary a decode produces
//! ([`DecodedTileContent`], [`DecodedMesh`], [`DecodedTexture`],
//! [`crate::points::DecodedPoints`]). A host registers the codecs it wants in
//! a [`Codecs`] registry and hands it to the session; the registry recognises
//! a payload by asking its codecs, and nothing here names glTF, b3dm or pnts.
//! This is the same inversion as [`crate::fetch::TileFetcher`] for I/O and
//! `PrepareRenderResources` for drawing.
//!
//! [`Codecs::decode`] is blocking and does no I/O: callers place it where it
//! belongs for their runtime (spawn_blocking, a worker, rayon, …).

use bytes::Bytes;
use glam::{DMat4, DVec3, Mat4};
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
pub enum ContentError {
    /// No registered codec recognises this payload.
    ///
    /// Said by name, and with how many codecs were registered, because a host
    /// that registers none decodes *everything* into this error. That is the
    /// one way this engine draws nothing while nothing is broken, so it is
    /// never passed off as an empty tile — and a session over 3D Tiles
    /// refuses to be built with an empty registry at all
    /// ([`crate::runtime::SessionError::NoCodecs`]).
    #[error("no registered codec reads this content ({head}); {registered} registered")]
    NoCodec { head: String, registered: usize },
    #[error("unsupported content format: {0}")]
    Unsupported(String),
    #[error("truncated or malformed {0} payload")]
    Malformed(&'static str),
    /// What a codec could not read, in its own words: the format names itself
    /// ([`ContentCodec::name`]) and the message is its reader's.
    #[error("{format}: {message}")]
    Codec {
        format: &'static str,
        message: String,
    },
    /// A container unwrapped into a payload nothing else would unwrap
    /// ([`Decoding::Unwrapped`]) more times than [`Codecs::MAX_UNWRAP`]
    /// allows: a stranger's file is not bound by a specification that forbids
    /// a cycle.
    #[error("a container unwrapped more than {0} times")]
    UnwrapTooDeep(usize),
    #[error("unsupported texture format {0:?}")]
    Texture(String),
    /// The payload requires a feature of its own format that its codec does
    /// not implement — a glTF `extensionsRequired` entry, for one: the tile
    /// cannot be drawn as its author meant, and is refused by that name (its
    /// parent stays drawn).
    #[error("{format} requires {name}, which is not supported")]
    Required { format: &'static str, name: String },
}

impl ContentError {
    /// What `format`'s reader said it could not read.
    pub fn codec(format: &'static str, message: impl std::fmt::Display) -> Self {
        Self::Codec {
            format,
            message: message.to_string(),
        }
    }

    /// `format` needs `name` and its codec does not implement it.
    pub fn required(format: &'static str, name: impl Into<String>) -> Self {
        Self::Required {
            format,
            name: name.into(),
        }
    }
}

/// Wire-level format of a raw content payload: the name of the codec that
/// reads it ([`ContentCodec::name`]).
///
/// **An open set, deliberately.** It was an enum of three variants — glb,
/// b3dm, pnts — which made the set of formats this engine can carry a
/// property of the core, and adding a format a change to a protocol type. A
/// name instead: the codecs a host registers decide what exists, a payload
/// still says what it is on a wire, and the core stays ignorant of the list.
///
/// The cost, stated plainly: there is no exhaustive `match` over formats any
/// more, so a reader of [`TileContent::Raw`] compares names, and a name this
/// host registered no codec for is a name it could not have decoded either.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ContentFormat(pub &'static str);

impl std::fmt::Display for ContentFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

/// The content of a tile, under its two forms. `Decoded` IS a `TileContent`:
/// the same `Content` protocol message carries either, only the form varies
/// with the binding (in-process = decoded, network = raw bytes).
#[derive(Debug, Clone)]
#[allow(
    clippy::large_enum_variant,
    reason = "a content is moved whole from its decoding to its consumer, once; boxing it \
              would add an allocation a tile for what it carries beside its meshes"
)]
pub enum TileContent {
    Raw { format: ContentFormat, bytes: Bytes },
    Decoded(DecodedTileContent),
}

/// Decode-time context: where the tile sits in the world and which local
/// origin to rebase onto.
#[derive(Debug, Clone, Copy)]
pub struct ContentHints {
    /// Composed root→tile transform (f64).
    pub world_transform: DMat4,
    /// Rebasing origin (typically the tile's bounding-volume center).
    /// Positions come out as f32 *relative to this origin*.
    pub origin_ecef: DVec3,
    /// The tile's geometric error, metres: what a point cloud's points are
    /// drawn at when their size is in metres
    /// ([`DecodedPoints::spacing`](crate::points::DecodedPoints::spacing)).
    /// 0 for a leaf, whose points' own spacing is used instead.
    pub geometric_error: f64,
    /// Which block formats the consumer's device holds, for the textures a
    /// tile stores already compressed (KTX 2.0): see
    /// [`StoredPlan`](crate::texels::StoredPlan). [`StoredPlan::OFF`](crate::texels::StoredPlan::OFF)
    /// (the default of a consumer that did not opt in) unpacks UASTC to
    /// RGBA8, bit-exact, and refuses stored BC7 and ASTC.
    pub stored: crate::texels::StoredPlan,
}

/// Decoded, render-ready content. Positions are f32 in a local frame
/// (already rebased — see `docs/01-architecture.md`, precision protocol).
#[derive(Debug, Clone)]
pub struct DecodedTileContent {
    pub meshes: Vec<DecodedMesh>,
    /// Point clouds, beside the meshes: a pnts tile's points, a glTF
    /// primitive drawn as POINTS. Empty for everything else. Placed as the
    /// meshes are, in the same local frame.
    pub points: Vec<crate::points::DecodedPoints>,
    /// Textures this tile **owns**: the images its own glTF payload carried.
    ///
    /// Distinct from [`DecodedTileContent::imagery`], and deliberately so. A
    /// b3dm building's façade belongs to that building and to nothing else;
    /// draped imagery belongs to the map and is shared by every tile it covers.
    /// Conflating the two is what made every terrain tile carry a private copy
    /// of the same pixels.
    pub textures: Vec<DecodedTexture>,
    /// Imagery draped over this tile, referenced rather than owned. Empty for
    /// content that carries its own texturing.
    pub imagery: Vec<crate::raster::ImageryLayer>,
    /// Meshes that were let go before this content was handed over, by
    /// what they were: their counts and their colour, after
    /// [`Self::meshes`]. Empty for content that keeps every mesh — all of
    /// it but a bake's that names its tiles and draws none of them, whose
    /// loader keeps of each mesh only what it needs and sheds the rest.
    ///
    /// The budget charges a shed mesh exactly what it charged it whole
    /// ([`Self::cost_held`]): what is selected, loaded and let go is a
    /// function of those charges, and a consumer that holds less must not
    /// select differently because of it.
    pub shed: Vec<ShedMesh>,
    /// What the loader kept apart from the meshes for a consumer in its own
    /// process that knows what to make of it — a terrain tile's skirts, for
    /// a bake that keeps them as the few numbers they hang from rather than
    /// as walls (`tuile_terrain::Skirts`). `None` for everything else, and
    /// never sent over a wire. Opaque here: the core neither reads nor
    /// charges it; a consumer that takes it charges the meshes it stands
    /// for itself ([`Self::shed`]).
    pub apart: Option<Apart>,
    /// Where this tile's ground is water, as its source states it
    /// ([`crate::ground::WaterMask`]) — a terrain tile's `watermask`
    /// extension. `None` for content whose source says nothing of water,
    /// which is everything but terrain. Carried, not interpreted: a renderer
    /// that draws water reads it, one that does not ignores it.
    pub water: Option<crate::ground::WaterMask>,
    /// The drape this tile would have carried, when its layers were
    /// deliberately **not** fetched because the consumer already holds the
    /// composed result.
    ///
    /// `None` is the ordinary case and means nothing was withheld — an empty
    /// [`DecodedTileContent::imagery`] then means what it always meant: this
    /// content carries no draped imagery.
    ///
    /// `Some(identity)` is a promise and a demand at once. The promise: the
    /// pixels exist, under this identity, wherever the consumer keeps them, and
    /// they are the same pixels the layers would have composed into — see
    /// [`crate::raster::drape_identity`]. The demand: a consumer that set this
    /// must resolve it. Treating `Some` as "no imagery" would drape nothing
    /// over real terrain and report success, which is bare ground nobody is
    /// told about.
    pub withheld_drape: Option<u64>,
    /// Who the content belongs to, as its glTF payload says (`asset.copyright`):
    /// the credit a consumer must show while it draws this tile. `None` for
    /// content that names nobody, and for every mesh built rather than read.
    pub copyright: Option<std::sync::Arc<str>>,
    /// The rebasing origin, f64 ECEF.
    pub local_origin_ecef: DVec3,
    /// Residual transform to apply at render time (identity: everything is
    /// baked into the positions; kept for future non-baking strategies).
    pub transform_local: Mat4,
}

/// Something a loader kept apart from a content's meshes, for a consumer
/// that knows its type ([`DecodedTileContent::apart`]).
#[derive(Clone)]
pub struct Apart(pub std::sync::Arc<dyn std::any::Any + Send + Sync>);

impl Apart {
    pub fn new<T: std::any::Any + Send + Sync>(value: T) -> Self {
        Self(std::sync::Arc::new(value))
    }

    /// What was kept apart, if it is a `T`.
    pub fn get<T: std::any::Any>(&self) -> Option<&T> {
        self.0.downcast_ref()
    }
}

impl std::fmt::Debug for Apart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Apart(..)")
    }
}

/// A mesh let go before its content was handed over: what it was, without
/// any of it ([`DecodedTileContent::shed`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShedMesh {
    pub vertex_count: u32,
    pub index_count: u32,
    pub base_color_factor: [f32; 4],
    /// Whether it had texture coordinates.
    pub uvs: bool,
    /// The cosine of its steepest face against the globe's up, skirts left
    /// out ([`steepest_face`]): what the imagery level a tile is draped at
    /// reads of its ground, kept as the mesh gave it.
    pub steepest: Option<f64>,
}

impl ShedMesh {
    /// What `mesh`, about `origin`, was.
    pub fn of(mesh: &DecodedMesh, origin: DVec3) -> Self {
        Self {
            vertex_count: mesh.positions.len() as u32,
            index_count: mesh.indices.len() as u32,
            base_color_factor: mesh.material.base_color_factor,
            uvs: mesh.uvs.is_some(),
            steepest: steepest_face(mesh, origin),
        }
    }
}

/// The cosine of a terrain mesh's steepest face, about `origin`, against
/// the globe's up at the tile: 1 for flat ground, 0 for a vertical face.
/// Skirts are left out (they are vertical by construction). `None` for a
/// mesh with no triangle to measure.
///
/// Computed with `+ − × ÷ √` and comparisons only, as the imagery level it
/// feeds (`budget::imagery`): the same mesh gives the same value everywhere.
pub fn steepest_face(mesh: &DecodedMesh, origin: DVec3) -> Option<f64> {
    let up = origin.normalize_or_zero();
    if up == DVec3::ZERO {
        return None;
    }
    let ground = crate::stitch::without_skirts(mesh, origin);
    let at = |i: u32| glam::Vec3::from(ground.positions[i as usize]).as_dvec3();
    let mut steepest: Option<f64> = None;
    for face in ground.indices.as_chunks::<3>().0 {
        let normal = (at(face[1]) - at(face[0])).cross(at(face[2]) - at(face[0]));
        let length = normal.length();
        if length.is_nan() || length <= 0.0 {
            continue;
        }
        let cos = (normal.dot(up) / length).abs().min(1.0);
        steepest = Some(steepest.map_or(cos, |s| s.min(cos)));
    }
    steepest
}

impl DecodedTileContent {
    /// Approximate CPU-side size in bytes, for the resident-cache budget —
    /// **excluding draped imagery**.
    ///
    /// Imagery is shared: twenty terrain tiles routinely drape one Bing tile.
    /// Charging each of them the full texture would report twenty copies of
    /// memory that was allocated once, and the cache would then evict geometry
    /// to reclaim bytes that do not exist — spending the sharing on nothing.
    ///
    /// Imagery is budgeted where it is actually held, keyed by `ImageryCoord`,
    /// which is the only place the count can be right. What this number means
    /// is therefore "what dropping this tile would free", and that is what a
    /// resident cache needs it to mean.
    pub fn byte_size(&self) -> usize {
        let meshes: usize = self
            .meshes
            .iter()
            .map(|m| {
                m.positions.len() * 12
                    + m.normals.as_ref().map_or(0, |n| n.len() * 12)
                    + m.uvs.as_ref().map_or(0, |u| u.len() * 8)
                    + m.indices.len() * 4
            })
            .sum();
        let textures: usize = self.textures.iter().map(|t| t.texels.byte_len()).sum();
        let water = self.water.as_ref().map_or(0, |mask| mask.byte_len());
        let points: usize = self.points.iter().map(|p| p.byte_size()).sum();
        meshes + textures + water + points
    }

    /// Lets every mesh go, keeping what each was in [`Self::shed`], and
    /// hands them over: what the content holds from then on is charged as
    /// it was ([`Self::cost_held`]).
    pub fn shed_meshes(&mut self) -> Vec<DecodedMesh> {
        let meshes = std::mem::take(&mut self.meshes);
        let origin = self.local_origin_ecef;
        self.shed
            .splice(0..0, meshes.iter().map(|m| ShedMesh::of(m, origin)));
        meshes
    }

    /// What this tile's imagery would cost **if it were not shared** — the sum
    /// over its layers, counting a texture once per tile that references it.
    ///
    /// Only meaningful as a diagnostic: against the true cost of the same
    /// layers held once each, the ratio is the sharing factor, and that number
    /// is the whole argument for referencing rather than resampling. Never feed
    /// it to a budget; see [`DecodedTileContent::byte_size`].
    pub fn imagery_byte_size_unshared(&self) -> usize {
        self.imagery
            .iter()
            .map(|l| l.texture.texels.byte_len())
            .sum()
    }
}

/// The vertex a consumer uploads per position — what the cost estimator
/// charges per vertex: the position, three f32; the normal folded onto the
/// octahedron, two ([`crate::stitch::folded_normal`]); the uv, two. 28
/// bytes. A renderer's vertex is held to it (`tuile_wgpu::Vertex`), so the
/// estimate and the upload cannot drift apart.
pub const VERTEX_STRIDE: u64 = (3 + 2 + 2) * std::mem::size_of::<f32>() as u64;

impl DecodedTileContent {
    /// What this content costs a consumer that uploads it, by the budget's
    /// shared estimator: its meshes interleaved (with the CPU copy a consumer
    /// keeps for stitching), its per-tile uniform, and the textures it owns
    /// with their mip chains. Draped imagery is a resource of its own
    /// ([`DrapeContent`]) and is not counted here.
    pub fn cost(&self) -> crate::budget::cost::Cost {
        self.cost_held(true)
    }

    /// [`Self::cost`], with the CPU copy of the meshes or without:
    /// a consumer keeps one to stitch the ground's tiles to their
    /// neighbours, and none of a mesh it never stitches — a 3D Tiles tile's
    /// (`Class::is_ground`).
    pub fn cost_held(&self, cpu_copy: bool) -> crate::budget::cost::Cost {
        use crate::budget::cost::mesh_cost;
        // A shed mesh is charged as it was whole: see `Self::shed`.
        let vertices: u64 = self
            .meshes
            .iter()
            .map(|m| m.positions.len() as u64)
            .sum::<u64>()
            + self
                .shed
                .iter()
                .map(|m| u64::from(m.vertex_count))
                .sum::<u64>();
        let indices: u64 = self
            .meshes
            .iter()
            .map(|m| m.indices.len() as u64)
            .sum::<u64>()
            + self
                .shed
                .iter()
                .map(|m| u64::from(m.index_count))
                .sum::<u64>();
        let mut cost = mesh_cost(vertices, VERTEX_STRIDE, indices, cpu_copy);
        // Each point cloud: its vertex buffer and its own uniform, never a
        // CPU copy — a point is never stitched.
        for p in &self.points {
            let points =
                crate::budget::cost::points_cost(p.len() as u64, crate::points::POINT_STRIDE);
            cost = cost.plus(points);
        }
        for t in &self.textures {
            // A texture a mesh owns is never compressed in place: only the
            // shared imagery of a drape is (CB9).
            let mut owned = t.cost();
            owned.compressed = crate::budget::Bytes::ZERO;
            owned.compress_blocks = 0;
            cost = cost.plus(owned);
        }
        // A water grid is a texture a consumer that draws water uploads, one
        // byte a texel; a uniform mask is a number and costs nothing.
        if let Some(crate::ground::WaterMask::Grid { coverage, .. }) = &self.water {
            let bytes = crate::budget::types::Bytes(coverage.len() as u64);
            cost.gpu = cost.gpu.plus(bytes);
            cost.staging = cost.staging.plus(bytes);
        }
        // And the sea of the mask alone, derived from it on the GPU and
        // worn while no drape's sea is (`cost::sea_side` at the tile's own
        // level: nothing crosses for it, and its derivation's scratch goes
        // within the upload). A tile all land has none.
        if let Some(water) = self.water.as_ref().and_then(|m| m.water()) {
            use crate::budget::cost::{sea_cost, sea_side};
            cost.gpu = cost.gpu.plus(sea_cost(sea_side(water, 0)).gpu);
        }
        cost
    }
}

/// One tile's imagery of one layer at one level: a drape, a resource of its
/// own beside the tile's mesh (D-A2), so imagery sharpens and coarsens
/// without the mesh being sent again (I10).
///
/// The imagery tiles it is made of are placed in the tile's own uv square,
/// in stacking order: a coarse floor that covers the whole tile first, then
/// the mosaic of the level asked for, each masked to its own coverage. A
/// consumer drapes them over the tile's mesh, or over a descendant's through
/// a [`UvTransform`](crate::budget::UvTransform) when the descendant's own
/// drape is not drawable yet.
#[derive(Debug, Clone)]
pub struct DrapeContent {
    /// The layer it is of.
    pub layer: crate::budget::LayerId,
    /// The budget's imagery level it was composed at.
    pub level: u32,
    /// The imagery tiles, placed in the tile's uv square, in stacking order.
    pub tiles: Vec<crate::raster::ImageryLayer>,
    /// How many of [`Self::tiles`], from the first, are the coarse floor
    /// under the mosaic: shared by every drape over a region, and not
    /// charged to this one.
    pub floor_tiles: usize,
    /// What makes it different from another: see
    /// [`crate::raster::drape_identity`].
    pub identity: u64,
    /// The tiles were deliberately **not** fetched, because the consumer said
    /// it already holds the composed drape under [`Self::identity`] (a bake
    /// whose packs hold it). A promise and a demand at once: the pixels exist
    /// wherever the consumer keeps them, and a consumer that set this must
    /// resolve them — an empty drape read as "no imagery" would be bare
    /// ground nobody is told about. Never set for a consumer that did not ask.
    pub withheld: bool,
}

impl DrapeContent {
    /// What it costs a consumer: each imagery tile of the mosaic with its
    /// mip chain, in the share of it the drape covers — the shared floor
    /// excepted.
    ///
    /// An imagery tile is uploaded once however many drapes name it, and the
    /// drapes over neighbouring ground at one level name the same tiles where
    /// they meet: charging each drape the whole of every tile it touches
    /// counted a tile straddling an edge twice and a coarse one over a corner
    /// four times. Charged by covered area, drapes over a partition of the
    /// ground at one level charge each tile once between them. Two drapes
    /// over the same ground at the same level (a parent's and its child's)
    /// still charge the overlap twice: an over-estimate, never an under-one.
    /// Its staging bytes — what an upload moves — are every tile's whole.
    pub fn cost(&self) -> crate::budget::cost::Cost {
        // In the format each texture is held in, recorded on it.
        self.cost_with(|_, t| t.texture.cost())
    }

    /// [`Self::cost`], with each imagery tile's whole cost said by `whole` —
    /// given its index in [`Self::tiles`] and the tile — rather than read off
    /// its texture: what a consumer acknowledges once it
    /// knows the format each tile really went resident in — a texture headed
    /// for a block format that had to stay RGBA8 costs RGBA8.
    pub fn cost_with(
        &self,
        mut whole: impl FnMut(usize, &crate::raster::ImageryLayer) -> crate::budget::cost::Cost,
    ) -> crate::budget::cost::Cost {
        use crate::budget::cost::Cost;
        use crate::budget::Bytes;
        let mut cost = self
            .tiles
            .iter()
            .enumerate()
            .skip(self.floor_tiles)
            .map(|(i, t)| {
                let whole = whole(i, t);
                // The tile spans 1 / scale of the drape's uv square on each
                // axis; the part of it inside the square is its coverage.
                let c = t.coverage;
                let covered = (c[2].min(1.0) - c[0].max(0.0)).max(0.0) as f64
                    * (c[3].min(1.0) - c[1].max(0.0)).max(0.0) as f64;
                let share =
                    (covered * f64::from(t.scale[0]) * f64::from(t.scale[1])).clamp(0.0, 1.0);
                // In parts per million: the same integers on every platform.
                let ppm = (share * 1_000_000.0).round() as u64;
                // Held: the share. Moved: the whole tile, for an upload is a
                // texture's, whoever else names it — what an executor's
                // frame deadline and the delivery credit measure. What
                // crosses and what is held while it encodes are bytes on
                // the GPU like `gpu`, shared alike; the blocks an encode
                // writes are work, the whole tile's, like the bytes moved.
                let share = |b: Bytes| b.scaled(ppm, 1_000_000);
                // Compressed in place (CB9): the drape holds each tile
                // compressed where it can be, as it is where it cannot.
                let compressed = whole.compresses_to().unwrap_or(whole.gpu);
                Cost {
                    gpu: share(whole.gpu),
                    staging: whole.staging,
                    transfer: share(whole.transfer),
                    transient: share(whole.transient),
                    encode_blocks: whole.encode_blocks,
                    compressed: share(compressed),
                    compress_blocks: whole.compress_blocks,
                }
            })
            .fold(Cost::default(), Cost::plus);
        if cost.compress_blocks == 0 {
            // Nothing in it can be compressed: an identity, as it was.
            cost.compressed = Bytes::ZERO;
        }
        cost
    }
}

#[derive(Debug, Clone)]
pub struct DecodedMesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Option<Vec<[f32; 3]>>,
    pub uvs: Option<Vec<[f32; 2]>>,
    pub indices: Vec<u32>,
    pub material: MaterialDesc,
    /// What the asset declared this mesh's node to occupy, in the same frame
    /// as `positions`.
    ///
    /// `Some` only where a glTF 2.1 asset gave its node a `boundingVolume`
    /// *and* asked for 2.1 by its `minVersion`. A producer's claim, not a
    /// measurement: it is what lets a consumer place or cull this mesh
    /// without reading a single vertex.
    pub bound: Option<MeshBound>,
}

/// An axis-aligned box in the frame a [`DecodedMesh`]'s positions are in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshBound {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl MeshBound {
    /// The box over `points`, or `None` for none.
    pub fn over(points: impl IntoIterator<Item = [f32; 3]>) -> Option<Self> {
        points
            .into_iter()
            .fold(None, |held: Option<Self>, p| match held {
                None => Some(Self { min: p, max: p }),
                Some(mut b) => {
                    for ((low, high), c) in b.min.iter_mut().zip(b.max.iter_mut()).zip(p) {
                        *low = low.min(c);
                        *high = high.max(c);
                    }
                    Some(b)
                }
            })
    }

    /// The smallest box holding both.
    pub fn union(self, other: Self) -> Self {
        let mut out = self;
        let theirs = other.min.into_iter().zip(other.max);
        for ((low, high), (their_low, their_high)) in
            out.min.iter_mut().zip(out.max.iter_mut()).zip(theirs)
        {
            *low = low.min(their_low);
            *high = high.max(their_high);
        }
        out
    }

    /// The eight corners, which is what a consumer transforms.
    pub fn corners(&self) -> [[f32; 3]; 8] {
        let (lo, hi) = (self.min, self.max);
        [
            [lo[0], lo[1], lo[2]],
            [hi[0], lo[1], lo[2]],
            [lo[0], hi[1], lo[2]],
            [hi[0], hi[1], lo[2]],
            [lo[0], lo[1], hi[2]],
            [hi[0], lo[1], hi[2]],
            [lo[0], hi[1], hi[2]],
            [hi[0], hi[1], hi[2]],
        ]
    }
}

#[derive(Debug, Clone)]
pub struct DecodedTexture {
    pub width: u32,
    pub height: u32,
    /// The texels, and the format they are held in once resident.
    pub texels: crate::texels::Texels,
}

impl DecodedTexture {
    /// What holding this texture actually costs a consumer, mip chain included.
    ///
    /// A full chain adds exactly a third: each level is a quarter of the one
    /// above, and `1/4 + 1/16 + …` sums to `1/3`. Deterministic, so there is no
    /// excuse for a budget that counts only the base.
    ///
    /// Counting only the base is what let a session hold 3386 MiB of imagery
    /// under a 3072 MiB budget without a single eviction: the cache measured
    /// 2540 MiB, the GPU held the other third, and the two never disagreed
    /// loudly enough to notice.
    ///
    /// Blocks carry their chain already, so what they hold is what they carry.
    /// RGBA8 headed for a block format is held at that format's chain.
    pub fn resident_bytes(&self) -> usize {
        use crate::texels::{ImageryFormat, Texels};
        match &self.texels {
            Texels::Rgba8 {
                pixels,
                resident: ImageryFormat::Rgba8,
            } => pixels.len() * 4 / 3,
            // Once the GPU has compressed it in place (CB9).
            Texels::Rgba8 { .. } => {
                let c = self.cost();
                c.compresses_to().unwrap_or(c.gpu).0 as usize
            }
            Texels::Blocks { .. } => self.texels.byte_len(),
        }
    }

    /// RGBA8 pixels held as RGBA8: what every producer makes today.
    pub fn from_rgba8(width: u32, height: u32, pixels: Vec<u8>) -> Self {
        DecodedTexture {
            width,
            height,
            texels: crate::texels::Texels::rgba8(pixels),
        }
    }

    /// The same texture, held as `plan` says: RGBA8 the consumer's GPU
    /// encodes at upload is marked with the format it will be held in, so its
    /// cost follows. Blocks, and any plan that does not encode on the GPU,
    /// are left as they are.
    pub fn planned(mut self, plan: crate::texels::ImageryPlan) -> Self {
        if let crate::texels::Texels::Rgba8 { resident, .. } = &mut self.texels {
            *resident = plan.rgba8_resident();
        }
        self
    }

    /// The RGBA8 pixels, if that is what this texture carries.
    pub fn rgba8(&self) -> Option<&[u8]> {
        self.texels.as_rgba8()
    }

    /// The RGBA8 pixels, mutably, if that is what this texture carries.
    pub fn rgba8_mut(&mut self) -> Option<&mut Vec<u8>> {
        match &mut self.texels {
            crate::texels::Texels::Rgba8 { pixels, .. } => Some(pixels),
            crate::texels::Texels::Blocks { .. } => None,
        }
    }

    /// The RGBA8 pixels, taken, if that is what this texture carries.
    pub fn into_rgba8(self) -> Option<Vec<u8>> {
        match self.texels {
            crate::texels::Texels::Rgba8 { pixels, .. } => Some(pixels),
            crate::texels::Texels::Blocks { .. } => None,
        }
    }

    /// The format it is held in once resident.
    pub fn resident_format(&self) -> crate::texels::ImageryFormat {
        self.texels.resident()
    }

    /// The format it is uploaded in, and held in until anything compresses
    /// it (CB9).
    pub fn uploaded_format(&self) -> crate::texels::ImageryFormat {
        self.texels.uploaded()
    }

    /// What it costs a consumer whole, mip chain included, in the format it
    /// is uploaded in: see [`Texels::cost`](crate::texels::Texels::cost).
    pub fn cost(&self) -> crate::budget::cost::Cost {
        self.texels.cost(self.width, self.height)
    }

    /// What it costs uploaded in `format` instead of the format it crosses
    /// in: the chain in that format, and the same bytes moved. A consumer
    /// that could not upload it as it came — blocks its device cannot
    /// sample, shown by a stand-in — charges this.
    pub fn cost_as(&self, format: crate::texels::ImageryFormat) -> crate::budget::cost::Cost {
        let planned = self.cost();
        let gpu =
            crate::budget::cost::drape_cost(self.width, self.height, format.cost_format()).gpu;
        if format == self.uploaded_format() {
            return planned;
        }
        // Held otherwise: nothing to compress, the same bytes moved.
        crate::budget::cost::Cost {
            transfer: planned.transfer.max(gpu),
            ..crate::budget::cost::Cost::new(gpu, planned.staging)
        }
    }

    /// A stand-in for a texture a consumer cannot read: one texel of the
    /// slate the ground shows where no imagery reaches.
    ///
    /// For the paths that only take RGBA8 and are handed blocks — never by
    /// design, and if ever, ground shown flat beats ground not shown.
    pub fn stand_in() -> Self {
        DecodedTexture::from_rgba8(1, 1, STAND_IN_RGBA.to_vec())
    }
}

/// The colour of [`DecodedTexture::stand_in`]: a muted slate, close to deep
/// water and to ground in shadow, never black.
pub const STAND_IN_RGBA: [u8; 4] = [41, 51, 61, 255];

#[derive(Debug, Clone, Copy)]
pub struct MaterialDesc {
    pub base_color_factor: [f32; 4],
    /// Index into [`DecodedTileContent::textures`].
    pub base_color_texture: Option<usize>,
    /// The material declares `KHR_materials_unlit`: its colour already
    /// carries its light (photogrammetry), and it is not to be shaded by its
    /// own facets.
    pub unlit: bool,
}

impl Default for MaterialDesc {
    fn default() -> Self {
        Self {
            base_color_factor: [1.0; 4],
            base_color_texture: None,
            unlit: false,
        }
    }
}

/// The bytes of the external files a glTF 2.1 asset refers to, keyed by the
/// absolute URL each reference resolves to.
///
/// Keyed by the resolved URL and not by the reference as written, because a
/// reference is relative to the asset that wrote it: two assets in two
/// directories may both say `shared.bin` and mean two different files.
///
/// The decode does no I/O. Fetching is the traversal's, which owns the
/// fetcher and the budget; this is how it hands over what it fetched.
pub type ExternalFiles = std::collections::BTreeMap<String, Vec<u8>>;

/// How deep a chain of external references is followed, by the fetch that
/// gathers them and by the decode that walks them.
///
/// A specification may forbid a cycle; a stranger's file is not bound by it.
/// The reference set is also a graph rather than a tree, so a diamond is
/// legal and must still terminate: a depth bound does both, and costs nothing
/// to check.
pub const MAX_EXTERNAL_DEPTH: usize = 8;

/// What a decode has in hand for the external files an asset refers to, and
/// the URL its own references are relative to.
#[derive(Clone, Copy)]
pub struct Externals<'a> {
    /// The asset's own URL. `None` where there is no base -- a payload decoded
    /// from bytes alone -- and then a reference is its own key.
    pub base: Option<&'a url::Url>,
    pub files: &'a ExternalFiles,
}

impl Externals<'_> {
    /// Nothing fetched and nowhere to resolve from: every glTF 2.0 tile, and
    /// every caller that decodes bytes without a URL.
    pub fn none() -> Externals<'static> {
        static EMPTY: std::sync::OnceLock<ExternalFiles> = std::sync::OnceLock::new();
        Externals {
            base: None,
            files: EMPTY.get_or_init(ExternalFiles::new),
        }
    }

    /// The key a reference written by this asset is held under.
    pub fn key(&self, uri: &str) -> String {
        match self.base {
            Some(base) => base
                .join(uri)
                .map_or_else(|_| uri.to_owned(), |url| url.to_string()),
            None => uri.to_owned(),
        }
    }
}

/// What a decode refused without failing the tile: the textures it drew as
/// the stand-in, each by name.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DecodeReport {
    pub refused_textures: Vec<crate::images::TextureRefusal>,
}

/// What a codec is given to decode a payload: where the tile sits in the
/// world, and the files the traversal fetched for it.
#[derive(Clone, Copy)]
pub struct DecodeContext<'a> {
    pub hints: ContentHints,
    /// The external files this payload's references resolve to, and the URL
    /// they are relative to. [`Externals::none`] for a payload decoded from
    /// bytes alone, and for every format that refers to no file.
    pub externals: Externals<'a>,
}

impl<'a> DecodeContext<'a> {
    /// A decode of bytes alone: no external file, and nowhere to resolve one
    /// from.
    pub fn new(hints: ContentHints) -> DecodeContext<'static> {
        DecodeContext {
            hints,
            externals: Externals::none(),
        }
    }

    /// The same context, with `externals` in hand.
    pub fn with_externals(mut self, externals: Externals<'a>) -> Self {
        self.externals = externals;
        self
    }

    /// The context a container's payload is decoded in: the container's own
    /// translation composed into the world transform, under which the inner
    /// payload's own frame then composes.
    fn within(mut self, translation: DVec3) -> Self {
        self.hints.world_transform *= DMat4::from_translation(translation);
        self
    }
}

/// One content format this engine can read: named, recognised from its own
/// bytes, and decoded into the core's vocabulary.
///
/// A codec belongs to its format, not to this crate. Implementations live in
/// the crate named for the format they read and are registered by the host
/// ([`Codecs`]), exactly as a [`TileFetcher`](crate::fetch::TileFetcher) is.
pub trait ContentCodec: Send + Sync + std::fmt::Debug {
    /// The format's name: what an error says and what a
    /// [`TileContent::Raw`] carries. Short and lowercase, as the format is
    /// written in its own specification (`glb`, `b3dm`, `pnts`).
    fn name(&self) -> &'static str;

    /// Whether this codec reads a payload beginning with `head`.
    ///
    /// Asked with the payload's first bytes and nothing more, at every tile:
    /// it compares a magic, it does not parse. A codec that needs the whole
    /// payload to know answers `false` and is not a codec for it.
    fn recognises(&self, head: &[u8]) -> bool;

    /// Decode, or unwrap into the payload another codec reads.
    ///
    /// The two outcomes are not a convenience: a container like b3dm carries
    /// a glb and knows nothing about glTF, and a codec that could only return
    /// a finished mesh would have to link the codec of whatever it wraps.
    fn decode(&self, bytes: &[u8], cx: &DecodeContext<'_>) -> Result<Decoding, ContentError>;

    /// The external files this payload refers to, as it wrote them —
    /// relative to the payload's own URL, which the caller resolves.
    ///
    /// Asked before the decode, because fetching belongs to the traversal
    /// (which owns the fetcher and the budget) and a decode does no I/O. The
    /// default is none: a format whose payloads are self-contained refers to
    /// nothing.
    fn external_refs(&self, _bytes: &[u8]) -> Result<Vec<String>, ContentError> {
        Ok(Vec::new())
    }

    /// The payload this container wraps, for a question the registry must ask
    /// of the *inner* payload before anything is decoded — which today is
    /// [`Self::external_refs`].
    ///
    /// A container answers this and [`Decoding::Unwrapped`] from the same
    /// reading; they must agree. Without it a container answers "no external
    /// files" on behalf of a payload it cannot read, and a glTF 2.1 asset
    /// inside a legacy container would lose the files it refers to with
    /// nobody told — the kind of silent hole this engine does not allow.
    ///
    /// `None` — the default — for a format that wraps nothing.
    fn unwrap(&self, _bytes: &[u8]) -> Result<Option<Bytes>, ContentError> {
        Ok(None)
    }
}

/// What a codec made of a payload.
#[derive(Debug)]
pub enum Decoding {
    /// Render-ready content, and what the decode refused without failing the
    /// tile.
    Done(Box<DecodedTileContent>, DecodeReport),
    /// A container: the payload it holds, which another registered codec
    /// reads, and the translation the container declared for it (a b3dm's
    /// `RTC_CENTER`, `DVec3::ZERO` for a container that declares none).
    ///
    /// The bytes are owned, so unwrapping copies the inner payload once. The
    /// alternative was a borrowing form, which would have made every caller
    /// of a decode hold the payload in a refcounted buffer; a memcpy of a
    /// legacy container's glb is noise beside the decode that follows it.
    Unwrapped { bytes: Bytes, translation: DVec3 },
}

impl Decoding {
    /// Decoded content with nothing refused.
    pub fn done(content: DecodedTileContent) -> Self {
        Self::Done(Box::new(content), DecodeReport::default())
    }

    /// Decoded content, and what it refused.
    pub fn reported(content: DecodedTileContent, report: DecodeReport) -> Self {
        Self::Done(Box::new(content), report)
    }
}

/// The content formats a host taught this engine to read.
///
/// **Empty by default, and empty means nothing decodes.** The core ships no
/// codec: a host registers the formats it wants, and the set it registers is
/// the set its session can draw. An empty registry is not a quiet
/// half-working engine — every payload comes back
/// [`ContentError::NoCodec`] with the count in the message, and a 3D Tiles
/// session refuses to be built over one
/// ([`crate::runtime::SessionError::NoCodecs`]).
#[derive(Clone, Default)]
pub struct Codecs {
    codecs: Vec<Arc<dyn ContentCodec>>,
}

impl std::fmt::Debug for Codecs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.names()).finish()
    }
}

impl Codecs {
    /// How many times a container may unwrap into another payload before the
    /// chain is refused: a stranger's file is not bound by the specification
    /// that forbids a cycle, and a bound costs nothing to check.
    pub const MAX_UNWRAP: usize = 4;

    /// No codec: nothing decodes. See the type's own note.
    pub fn new() -> Self {
        Self::default()
    }

    /// `codec` added, after the ones already registered. Recognition asks
    /// them in that order, so the first to recognise a payload reads it.
    #[must_use]
    pub fn with(mut self, codec: Arc<dyn ContentCodec>) -> Self {
        self.codecs.push(codec);
        self
    }

    /// Whether no codec is registered.
    pub fn is_empty(&self) -> bool {
        self.codecs.is_empty()
    }

    /// How many are registered.
    pub fn len(&self) -> usize {
        self.codecs.len()
    }

    /// The registered formats, in the order they are asked.
    pub fn names(&self) -> Vec<&'static str> {
        self.codecs.iter().map(|c| c.name()).collect()
    }

    /// The codec that reads `bytes`, or `None`.
    pub fn reader(&self, bytes: &[u8]) -> Option<&dyn ContentCodec> {
        let head = &bytes[..bytes.len().min(16)];
        self.codecs
            .iter()
            .find(|c| c.recognises(head))
            .map(|c| &**c)
    }

    /// What format `bytes` are, as the codec that reads them names itself.
    ///
    /// This is what identified a payload from hard-coded magic bytes before:
    /// recognition is the registry's now, and what it can name is what it can
    /// decode — which is the only honest answer.
    pub fn format(&self, bytes: &[u8]) -> Result<ContentFormat, ContentError> {
        self.reader(bytes)
            .map(|c| ContentFormat(c.name()))
            .ok_or_else(|| self.no_codec(bytes))
    }

    /// The external files `bytes` refers to, asked of the codec that reads
    /// them — through any container they sit in
    /// ([`ContentCodec::unwrap`]).
    pub fn external_refs(&self, bytes: &[u8]) -> Result<Vec<String>, ContentError> {
        let mut held: Option<Bytes> = None;
        for _ in 0..=Self::MAX_UNWRAP {
            let payload: &[u8] = held.as_deref().unwrap_or(bytes);
            // Not a reason to fail a fetch: the decode reports the refusal,
            // with its own error and its own message.
            let Some(codec) = self.reader(payload) else {
                return Ok(Vec::new());
            };
            match codec.unwrap(payload)? {
                Some(inner) => held = Some(inner),
                None => return codec.external_refs(payload),
            }
        }
        Err(ContentError::UnwrapTooDeep(Self::MAX_UNWRAP))
    }

    /// Decodes `bytes`, following a container to the payload it wraps.
    pub fn decode(
        &self,
        bytes: &[u8],
        cx: &DecodeContext<'_>,
    ) -> Result<(DecodedTileContent, DecodeReport), ContentError> {
        let mut cx = *cx;
        // Owned only once something unwraps: the common case reads the
        // caller's bytes and copies nothing.
        let mut held: Option<Bytes> = None;
        for _ in 0..=Self::MAX_UNWRAP {
            let payload: &[u8] = held.as_deref().unwrap_or(bytes);
            let codec = self.reader(payload).ok_or_else(|| self.no_codec(payload))?;
            match codec.decode(payload, &cx)? {
                Decoding::Done(content, report) => return Ok((*content, report)),
                Decoding::Unwrapped { bytes, translation } => {
                    cx = cx.within(translation);
                    held = Some(bytes);
                }
            }
        }
        Err(ContentError::UnwrapTooDeep(Self::MAX_UNWRAP))
    }

    /// [`Self::decode`], keeping the content alone.
    pub fn decode_content(
        &self,
        bytes: &[u8],
        cx: &DecodeContext<'_>,
    ) -> Result<DecodedTileContent, ContentError> {
        self.decode(bytes, cx).map(|(content, _)| content)
    }

    /// Nothing reads these bytes: what they begin with, and how many codecs
    /// were asked.
    fn no_codec(&self, bytes: &[u8]) -> ContentError {
        ContentError::NoCodec {
            head: head_of(bytes),
            registered: self.codecs.len(),
        }
    }
}

/// How a payload's first four bytes are named in an error: as text when they
/// are printable — which every 3D Tiles container's magic is — and as hex
/// otherwise.
fn head_of(bytes: &[u8]) -> String {
    match bytes.get(0..4) {
        None => format!("{} bytes", bytes.len()),
        Some(head) if head.iter().all(|b| b.is_ascii_graphic()) => {
            String::from_utf8_lossy(head).into_owned()
        }
        Some(head) => head.iter().map(|b| format!("{b:02x}")).collect(),
    }
}

impl DecodedTileContent {
    /// A content of one point cloud and nothing else, about `origin`.
    pub fn of_points(points: crate::points::DecodedPoints, origin: DVec3) -> Self {
        DecodedTileContent {
            meshes: Vec::new(),
            points: vec![points],
            textures: Vec::new(),
            imagery: Vec::new(),
            shed: Vec::new(),
            apart: None,
            water: None,
            withheld_drape: None,
            copyright: None,
            local_origin_ecef: origin,
            transform_local: Mat4::IDENTITY,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::budget::cost::{drape_cost, TextureFormat};
    use crate::raster::{GeoRect, ImageryCoord, ImageryLayer};

    /// An imagery tile of 256² placed over a terrain tile, its own rectangle
    /// `imagery` and the terrain tile's `tile`.
    fn placed(tile: &GeoRect, imagery: &GeoRect, x: u64) -> ImageryLayer {
        ImageryLayer::placed(
            ImageryCoord { level: 9, x, y: 0 },
            std::sync::Arc::new(DecodedTexture::from_rgba8(256, 256, Vec::new())),
            tile,
            imagery,
        )
    }

    fn drape(tiles: Vec<ImageryLayer>) -> DrapeContent {
        DrapeContent {
            layer: crate::budget::LayerId(0),
            level: 9,
            tiles,
            floor_tiles: 0,
            identity: 0,
            withheld: false,
        }
    }

    /// **A drape is charged the share of each imagery tile it covers, so two
    /// neighbours sharing a tile charge it once between them.** The imagery
    /// tiles a drape names are shared with every drape over the same ground
    /// at the same level; charging each drape the whole of every tile it
    /// touches counted a tile straddling an edge twice, and a coarse drape
    /// over a corner four times — a ledger two to four times what the GPU
    /// held, and a budget that evicted at a third of its room.
    #[test]
    fn neighbouring_drapes_charge_a_shared_imagery_tile_once() {
        let whole = drape_cost(256, 256, TextureFormat::Rgba8).gpu.0;
        // One imagery tile [0, 2] × [0, 1], straddling two terrain tiles
        // [0, 1] and [1, 2].
        let imagery = GeoRect {
            west: 0.0,
            south: 0.0,
            east: 2.0,
            north: 1.0,
        };
        let west = GeoRect {
            west: 0.0,
            south: 0.0,
            east: 1.0,
            north: 1.0,
        };
        let east = GeoRect {
            west: 1.0,
            south: 0.0,
            east: 2.0,
            north: 1.0,
        };
        let a = drape(vec![placed(&west, &imagery, 0)]).cost().gpu.0;
        let b = drape(vec![placed(&east, &imagery, 0)]).cost().gpu.0;
        assert!(
            a.abs_diff(whole / 2) <= whole / 100,
            "{a} for half of {whole}"
        );
        assert!(
            (a + b).abs_diff(whole) <= whole / 100,
            "{} for one tile of {whole}",
            a + b
        );
        // A tile wholly inside is charged whole.
        let inside = drape(vec![placed(&imagery, &imagery, 0)]).cost().gpu.0;
        assert!(inside.abs_diff(whole) <= whole / 100);
    }

    use super::*;
    use glam::dvec3;

    /// The fixture format this crate's own tests drive a session with.
    ///
    /// **The core's tests read no real format, and that is the point.** They
    /// used to build a glb and decode it, which made every test of traversal,
    /// selection and the budget depend on a glTF reader to produce bytes it
    /// never asserted anything about. A session is driven with this instead:
    /// a magic, a payload, and one triangle out the other side.
    pub(crate) const FIXTURE_MAGIC: &[u8; 4] = b"tfix";

    /// A payload the [`FixtureCodec`] reads: one triangle with asymmetric
    /// vertices (1,0,0), (0,2,0), (0,0,3), so an axis mistake is visible.
    pub(crate) fn test_payload() -> Vec<u8> {
        FIXTURE_MAGIC.to_vec()
    }

    /// Reads [`test_payload`] and nothing else.
    #[derive(Debug, Default, Clone, Copy)]
    pub(crate) struct FixtureCodec;

    impl ContentCodec for FixtureCodec {
        fn name(&self) -> &'static str {
            "tfix"
        }

        fn recognises(&self, head: &[u8]) -> bool {
            head.starts_with(FIXTURE_MAGIC)
        }

        fn decode(&self, _bytes: &[u8], cx: &DecodeContext<'_>) -> Result<Decoding, ContentError> {
            let at = |p: DVec3| {
                let local = cx.hints.world_transform.transform_point3(p) - cx.hints.origin_ecef;
                [local.x as f32, local.y as f32, local.z as f32]
            };
            Ok(Decoding::done(DecodedTileContent {
                meshes: vec![DecodedMesh {
                    positions: vec![
                        at(dvec3(1.0, 0.0, 0.0)),
                        at(dvec3(0.0, 2.0, 0.0)),
                        at(dvec3(0.0, 0.0, 3.0)),
                    ],
                    normals: None,
                    uvs: None,
                    indices: vec![0, 1, 2],
                    material: MaterialDesc::default(),
                    bound: None,
                }],
                points: Vec::new(),
                textures: Vec::new(),
                imagery: Vec::new(),
                shed: Vec::new(),
                apart: None,
                water: None,
                withheld_drape: None,
                copyright: None,
                local_origin_ecef: cx.hints.origin_ecef,
                transform_local: Mat4::IDENTITY,
            }))
        }
    }

    /// A registry holding the fixture codec alone: what this crate's session
    /// tests are built with.
    pub(crate) fn test_codecs() -> Codecs {
        Codecs::new().with(Arc::new(FixtureCodec))
    }

    pub(crate) fn test_hints(origin: DVec3) -> ContentHints {
        ContentHints {
            world_transform: DMat4::IDENTITY,
            origin_ecef: origin,
            geometric_error: 0.0,
            stored: crate::texels::StoredPlan::OFF,
        }
    }

    /// **An empty registry refuses every payload by name, and says how many
    /// codecs were asked.**
    ///
    /// This is the hole the whole inversion opens, so it is the one nailed
    /// shut first. The core ships no codec; a host that registers none
    /// decodes nothing. What must never happen is that decoding nothing
    /// *looks* like decoding an empty tile — a content with no mesh is a
    /// drawn tile to every counter there is, and that is how a globe comes
    /// out blank with every instrument green.
    #[test]
    fn an_empty_registry_refuses_by_name_and_says_it_is_empty() {
        let empty = Codecs::new();
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        let cx = DecodeContext::new(test_hints(DVec3::ZERO));
        let refused = empty
            .decode(&test_payload(), &cx)
            .expect_err("nothing reads anything");
        let said = refused.to_string();
        assert!(said.contains("tfix"), "the payload is named: {said}");
        assert!(said.contains("0 registered"), "the count is said: {said}");
        assert!(matches!(refused, ContentError::NoCodec { .. }));
    }

    /// **A registry names, and decodes, exactly what was registered.** The
    /// recognition that was a hard-coded `match` on four magics inside this
    /// crate is the codecs' own answer now.
    #[test]
    fn a_registry_reads_what_was_registered_and_refuses_the_rest() {
        let codecs = test_codecs();
        assert_eq!(codecs.names(), vec!["tfix"]);
        assert_eq!(codecs.format(&test_payload()).expect("named").0, "tfix");
        let cx = DecodeContext::new(test_hints(DVec3::ZERO));
        let (content, report) = codecs.decode(&test_payload(), &cx).expect("decodes");
        assert_eq!(content.meshes.len(), 1);
        assert_eq!(report, DecodeReport::default());
        // A format nobody registered, named as it presented itself.
        let refused = codecs.format(b"b3dmxxxx").expect_err("not registered");
        assert!(refused.to_string().contains("b3dm"), "{refused}");
    }

    /// **A container unwraps into the payload another codec reads, and the
    /// translation it declared is composed under that payload's own frame.**
    ///
    /// This is the outcome a codec trait has to be able to express: a
    /// container knows it wraps something and knows nothing about what. The
    /// test wraps the fixture format in a container that knows neither the
    /// fixture's magic nor its geometry.
    #[test]
    fn a_container_unwraps_and_its_translation_is_composed() {
        #[derive(Debug)]
        struct Wrapper;
        impl ContentCodec for Wrapper {
            fn name(&self) -> &'static str {
                "twrap"
            }
            fn recognises(&self, head: &[u8]) -> bool {
                head.starts_with(b"twrp")
            }
            fn decode(
                &self,
                bytes: &[u8],
                _cx: &DecodeContext<'_>,
            ) -> Result<Decoding, ContentError> {
                Ok(Decoding::Unwrapped {
                    bytes: Bytes::copy_from_slice(&bytes[4..]),
                    translation: dvec3(10.0, 20.0, 30.0),
                })
            }
        }
        let mut wrapped = b"twrp".to_vec();
        wrapped.extend_from_slice(&test_payload());

        let codecs = test_codecs().with(Arc::new(Wrapper));
        let cx = DecodeContext::new(test_hints(DVec3::ZERO));
        let (content, _) = codecs.decode(&wrapped, &cx).expect("unwraps then decodes");
        // The triangle's first vertex is (1, 0, 0) in the payload's own
        // frame: the container's translation put it at (11, 20, 30).
        assert_eq!(content.meshes[0].positions[0], [11.0, 20.0, 30.0]);
    }

    /// **A container that unwraps for ever is refused, not followed for
    /// ever.** A specification may forbid a cycle; a stranger's file is not
    /// bound by it.
    #[test]
    fn an_endless_container_is_refused() {
        #[derive(Debug)]
        struct Forever;
        impl ContentCodec for Forever {
            fn name(&self) -> &'static str {
                "tloop"
            }
            fn recognises(&self, head: &[u8]) -> bool {
                head.starts_with(b"tlop")
            }
            fn decode(
                &self,
                bytes: &[u8],
                _cx: &DecodeContext<'_>,
            ) -> Result<Decoding, ContentError> {
                Ok(Decoding::Unwrapped {
                    bytes: Bytes::copy_from_slice(bytes),
                    translation: DVec3::ZERO,
                })
            }
            fn unwrap(&self, bytes: &[u8]) -> Result<Option<Bytes>, ContentError> {
                Ok(Some(Bytes::copy_from_slice(bytes)))
            }
        }
        let codecs = Codecs::new().with(Arc::new(Forever));
        let cx = DecodeContext::new(test_hints(DVec3::ZERO));
        assert!(matches!(
            codecs.decode(b"tlop", &cx),
            Err(ContentError::UnwrapTooDeep(_))
        ));
        // And the question asked before any decode is bounded the same way.
        assert!(matches!(
            codecs.external_refs(b"tlop"),
            Err(ContentError::UnwrapTooDeep(_))
        ));
    }

    /// **The files a payload refers to are asked of its codec through any
    /// container it sits in.**
    ///
    /// A container answering "no external files" on behalf of a payload it
    /// cannot read is a set of files nobody fetches and nobody is told
    /// about: pieces of a scene missing with every instrument green.
    #[test]
    fn external_refs_are_asked_through_a_container() {
        #[derive(Debug)]
        struct Refers;
        impl ContentCodec for Refers {
            fn name(&self) -> &'static str {
                "trefs"
            }
            fn recognises(&self, head: &[u8]) -> bool {
                head.starts_with(b"tref")
            }
            fn decode(
                &self,
                _bytes: &[u8],
                _cx: &DecodeContext<'_>,
            ) -> Result<Decoding, ContentError> {
                Ok(Decoding::done(DecodedTileContent::of_points(
                    crate::points::DecodedPoints::default(),
                    DVec3::ZERO,
                )))
            }
            fn external_refs(&self, _bytes: &[u8]) -> Result<Vec<String>, ContentError> {
                Ok(vec!["next.bin".to_owned()])
            }
        }
        #[derive(Debug)]
        struct Wrapper;
        impl ContentCodec for Wrapper {
            fn name(&self) -> &'static str {
                "twrap"
            }
            fn recognises(&self, head: &[u8]) -> bool {
                head.starts_with(b"twrp")
            }
            fn decode(
                &self,
                bytes: &[u8],
                _cx: &DecodeContext<'_>,
            ) -> Result<Decoding, ContentError> {
                Ok(Decoding::Unwrapped {
                    bytes: Bytes::copy_from_slice(&bytes[4..]),
                    translation: DVec3::ZERO,
                })
            }
            fn unwrap(&self, bytes: &[u8]) -> Result<Option<Bytes>, ContentError> {
                Ok(Some(Bytes::copy_from_slice(&bytes[4..])))
            }
        }
        let codecs = Codecs::new().with(Arc::new(Wrapper)).with(Arc::new(Refers));
        assert_eq!(
            codecs.external_refs(b"twrptref").expect("asked through"),
            vec!["next.bin".to_owned()],
            "the container asked the payload's codec, not itself"
        );
    }

    /// A 256² texture with its whole chain encoded: 87,408 bytes of blocks.
    fn blocks_256(format: crate::texels::BlockFormat) -> DecodedTexture {
        use crate::texels::{BlockFormat, Texels};
        DecodedTexture {
            width: 256,
            height: 256,
            texels: Texels::Blocks {
                format,
                levels: (0..9)
                    .map(|l| vec![0; BlockFormat::level_bytes(256 >> l, 256 >> l)])
                    .collect(),
            },
        }
    }

    fn whole(texture: DecodedTexture) -> ImageryLayer {
        let rect = GeoRect {
            west: 0.0,
            south: 0.0,
            east: 1.0,
            north: 1.0,
        };
        ImageryLayer::placed(
            ImageryCoord {
                level: 9,
                x: 0,
                y: 0,
            },
            std::sync::Arc::new(texture),
            &rect,
            &rect,
        )
    }

    fn owning(textures: Vec<DecodedTexture>) -> DecodedTileContent {
        DecodedTileContent {
            points: Vec::new(),
            meshes: Vec::new(),
            textures,
            imagery: Vec::new(),
            shed: Vec::new(),
            apart: None,
            water: None,
            withheld_drape: None,
            copyright: None,
            local_origin_ecef: DVec3::ZERO,
            transform_local: Mat4::IDENTITY,
        }
    }

    /// **A drape held as blocks is charged a quarter**: 87,408 bytes for a
    /// 256² tile with its chain against RGBA8's 349,524, whether the worker
    /// encoded the blocks or the GPU encodes them at upload. What it moves
    /// follows what crosses: blocks from the worker, RGBA8 to the GPU.
    #[test]
    fn a_drape_held_as_blocks_is_charged_a_quarter() {
        use crate::budget::Bytes;
        use crate::texels::{BlockFormat, ImageryFormat, Texels};
        let rgba = drape(vec![whole(DecodedTexture::from_rgba8(
            256,
            256,
            Vec::new(),
        ))])
        .cost();
        assert_eq!(rgba, drape_cost(256, 256, TextureFormat::Rgba8));
        assert_eq!(rgba.gpu, Bytes(349_524));
        for format in [BlockFormat::Bc7, BlockFormat::Astc4x4] {
            let worker = drape(vec![whole(blocks_256(format))]).cost();
            assert_eq!(
                worker,
                drape_cost(256, 256, TextureFormat::Block16),
                "{format:?}"
            );
            assert_eq!(worker.gpu, Bytes(87_408), "{format:?}");
            let on_gpu = DecodedTexture {
                width: 256,
                height: 256,
                texels: Texels::Rgba8 {
                    pixels: Vec::new(),
                    resident: ImageryFormat::from(format),
                },
            };
            // CB9: uploaded and held as RGBA8, a quarter once compressed in
            // place.
            let gpu = drape(vec![whole(on_gpu)]).cost();
            assert_eq!(gpu.gpu, Bytes(349_524), "{format:?}");
            assert_eq!(gpu.compresses_to(), Some(Bytes(87_408)), "{format:?}");
            assert_eq!(gpu.compress_blocks, 5_463, "{format:?}");
            assert_eq!(gpu.staging, rgba.staging, "{format:?}");
        }
    }

    /// **A drape compresses what it can (CB9):** a tile the encoder does
    /// not take is held compressed as it is, RGBA8, and a drape none of
    /// whose tiles can be compressed is an identity cost.
    #[test]
    fn a_drape_compresses_the_tiles_it_can() {
        use crate::budget::Bytes;
        use crate::texels::{ImageryFormat, Texels};
        let tile = |side: u32| DecodedTexture {
            width: side,
            height: side,
            texels: Texels::Rgba8 {
                pixels: Vec::new(),
                resident: ImageryFormat::Bc7,
            },
        };
        let mut odd = whole(tile(250));
        odd.coverage = [0.0, 0.0, 0.5, 1.0];
        let mut even = whole(tile(256));
        even.coverage = [0.5, 0.0, 1.0, 1.0];
        let both = drape(vec![odd.clone(), even]).cost();
        let half = |b: u64| Bytes(b / 2);
        let odd_rgba8 = drape_cost(250, 250, TextureFormat::Rgba8).gpu;
        assert_eq!(both.compress_blocks, 5_463);
        assert_eq!(
            both.compressed,
            half(odd_rgba8.0).plus(half(87_408)),
            "the odd tile's half held as RGBA8, the even one's as blocks"
        );
        let none = drape(vec![odd]).cost();
        assert_eq!(none.compresses_to(), None);
        assert!(none.is_identity());
    }

    /// **A drape is acknowledged in the format each tile really went
    /// resident in.** Uploaded as it came, it is charged what
    /// [`DrapeContent::cost`] says; blocks shown by an RGBA8 stand-in are
    /// charged RGBA8, and the bytes moved do not change.
    #[test]
    fn a_drape_is_acknowledged_in_the_format_it_went_resident_in() {
        use crate::budget::Bytes;
        use crate::texels::{BlockFormat, ImageryFormat};
        let d = drape(vec![whole(blocks_256(BlockFormat::Bc7))]);
        assert_eq!(d.cost_with(|_, t| t.texture.cost()), d.cost());
        assert_eq!(d.cost().gpu, Bytes(87_408));
        let fell_back = d.cost_with(|_, t| t.texture.cost_as(ImageryFormat::Rgba8));
        assert_eq!(fell_back.gpu, Bytes(349_524));
        assert_eq!(fell_back.staging, d.cost().staging, "the same bytes moved");
        // RGBA8 charged as RGBA8 is exactly what it always was.
        let rgba = DecodedTexture::from_rgba8(256, 256, Vec::new());
        assert_eq!(rgba.cost_as(ImageryFormat::Rgba8), rgba.cost());
    }

    /// **A plan that encodes on the GPU marks RGBA8 with its target**, and
    /// the charge follows; RGBA8, the CPU path and blocks are left alone.
    #[test]
    fn a_texture_is_held_as_its_plan_says() {
        use crate::texels::{
            BlockFormat, GpuTextureCaps, ImageryCompression, ImageryFormat, ImageryPlan,
        };
        let apple = GpuTextureCaps {
            bc: true,
            astc: true,
            compute: true,
        };
        let rgba = || DecodedTexture::from_rgba8(256, 256, vec![7; 256 * 256 * 4]);
        assert_eq!(
            rgba().planned(ImageryPlan::RGBA8).resident_format(),
            ImageryFormat::Rgba8
        );
        assert_eq!(
            rgba().planned(ImageryCompression::Off.plan(apple)).cost(),
            rgba().cost(),
            "off is RGBA8, byte for byte"
        );
        let bc7 = rgba().planned(ImageryCompression::Auto.plan(apple));
        assert_eq!(bc7.resident_format(), ImageryFormat::Bc7);
        assert_eq!(bc7.cost().gpu.0, 349_524, "uploaded as RGBA8 (CB9)");
        assert_eq!(bc7.cost().compresses_to().map(|b| b.0), Some(87_408));
        assert_eq!(
            bc7.rgba8().map(<[u8]>::len),
            Some(256 * 256 * 4),
            "pixels kept"
        );
        let astc = rgba().planned(ImageryCompression::Format(BlockFormat::Astc4x4).plan(apple));
        assert_eq!(astc.resident_format(), ImageryFormat::Astc4x4);
        // No compute: the CPU encoder's plan hands over blocks, not RGBA8.
        let webgl2 = GpuTextureCaps {
            compute: false,
            ..apple
        };
        assert_eq!(
            rgba()
                .planned(ImageryCompression::Auto.plan(webgl2))
                .resident_format(),
            ImageryFormat::Rgba8
        );
        assert_eq!(
            blocks_256(BlockFormat::Astc4x4)
                .planned(ImageryCompression::Auto.plan(apple))
                .resident_format(),
            ImageryFormat::Astc4x4
        );
    }

    /// The textures a tile owns are charged in the format they are held in.
    #[test]
    fn owned_blocks_are_charged_a_quarter() {
        use crate::texels::BlockFormat;
        let none = owning(Vec::new()).cost().gpu.0;
        let rgba = owning(vec![DecodedTexture::from_rgba8(256, 256, Vec::new())])
            .cost()
            .gpu
            .0;
        let blocks = owning(vec![blocks_256(BlockFormat::Bc7)]).cost().gpu.0;
        assert_eq!(rgba - none, 349_524);
        assert_eq!(blocks - none, 87_408);
    }

    /// Byte sizes count what each form holds: RGBA8 pixels and a third more
    /// for the chain a consumer builds; blocks, their levels as carried.
    #[test]
    fn byte_sizes_per_format() {
        use crate::texels::{BlockFormat, ImageryFormat, Texels};
        let rgba = DecodedTexture::from_rgba8(256, 256, vec![0; 256 * 256 * 4]);
        assert_eq!(rgba.resident_bytes(), 349_525);
        assert_eq!(rgba.resident_format(), ImageryFormat::Rgba8);
        let blocks = blocks_256(BlockFormat::Astc4x4);
        assert_eq!(blocks.resident_bytes(), 87_408);
        assert_eq!(blocks.resident_format(), ImageryFormat::Astc4x4);
        let on_gpu = DecodedTexture {
            width: 256,
            height: 256,
            texels: Texels::Rgba8 {
                pixels: vec![0; 256 * 256 * 4],
                resident: ImageryFormat::Bc7,
            },
        };
        assert_eq!(on_gpu.resident_bytes(), 87_408);

        let mut tile = owning(vec![rgba.clone()]);
        assert_eq!(tile.byte_size(), 256 * 256 * 4);
        tile.textures = vec![blocks_256(BlockFormat::Bc7)];
        assert_eq!(tile.byte_size(), 87_408);
        tile.imagery = vec![whole(rgba), whole(blocks_256(BlockFormat::Bc7))];
        assert_eq!(tile.imagery_byte_size_unshared(), 256 * 256 * 4 + 87_408);
    }

    /// A mesh let go is charged what it was charged whole, on the ground
    /// (with the copy a stitch reads) and off it: what a consumer that sheds
    /// its meshes selects, loads and lets go is what one that keeps them does.
    #[test]
    fn a_shed_mesh_is_charged_what_it_was_whole() {
        let mesh = DecodedMesh {
            bound: None,
            positions: vec![[0.0; 3]; 1089],
            normals: None,
            uvs: Some(vec![[0.0; 2]; 1089]),
            indices: vec![0; 6144],
            material: MaterialDesc {
                base_color_factor: [0.1, 0.2, 0.3, 1.0],
                ..MaterialDesc::default()
            },
        };
        let mut content = owning(Vec::new());
        content.meshes = vec![mesh.clone()];
        let whole = content.clone();
        let let_go = content.shed_meshes();
        assert!(content.meshes.is_empty());
        assert_eq!(let_go.len(), 1);
        assert_eq!(
            content.shed,
            vec![ShedMesh {
                vertex_count: 1089,
                index_count: 6144,
                base_color_factor: [0.1, 0.2, 0.3, 1.0],
                uvs: true,
                steepest: None,
            }]
        );
        for ground in [true, false] {
            assert_eq!(
                content.cost_held(ground),
                whole.cost_held(ground),
                "{ground}"
            );
        }
        assert_eq!(content.cost(), whole.cost());
    }
}
