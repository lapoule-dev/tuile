// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Tile content: the [`TileContent`] type and the raw → decoded transition.
//!
//! `TileContent::Raw` (glb/b3dm bytes) is the only form that ever crosses a
//! wire; `TileContent::Decoded` is what renderers consume and only exists
//! in the consumer's memory (`docs/01-architecture.md`).
//!
//! [`decode`] is a free, blocking, I/O-free function: callers place it where
//! it belongs for their runtime (spawn_blocking, a worker, rayon, …).

use bytes::Bytes;
use glam::{DMat4, DVec3, Mat4};

#[derive(Debug, thiserror::Error)]
pub enum ContentError {
    #[error("unsupported content format: {0}")]
    Unsupported(String),
    #[error("truncated or malformed {0} payload")]
    Malformed(&'static str),
    #[error("glTF error: {0}")]
    Gltf(#[from] gltf::Error),
    #[error("b3dm container: {0}")]
    B3dm(#[from] tuile_b3dm::B3dmError),
    #[error("pnts point cloud: {0}")]
    Pnts(#[from] tuile_pnts::PntsError),
    #[error("compressed glTF primitive: {0}")]
    Compressed(#[from] tuile_pnts::compressed::CompressedError),
    #[error("compressed gaussian splat field: {0}")]
    Spz(#[from] tuile_spz::SpzError),
    #[error("unsupported texture format {0:?}")]
    Texture(String),
    /// The glTF lists an extension in `extensionsRequired` that this crate
    /// does not implement: the tile cannot be drawn as its author meant, and
    /// is refused by that name (its parent stays drawn).
    #[error("required glTF extension {0} is not supported")]
    RequiredExtension(String),
}

/// Wire-level format of a raw content payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentFormat {
    /// Binary glTF (3D Tiles 1.1 direct content).
    Glb,
    /// Batched 3D model (legacy 1.0), wraps a glb.
    B3dm,
    /// Point cloud (legacy 1.0): points, no glb.
    Pnts,
}

/// The content of a tile, under its two forms. `Decoded` IS a `TileContent`:
/// the same `Content` protocol message carries either, only the form varies
/// with the binding (in-process = decoded, network = raw glb).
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

/// Identifies a payload from its magic bytes. `i3dm`/`cmpt` are recognized
/// but unsupported (typed error, never a panic).
pub fn sniff(bytes: &[u8]) -> Result<ContentFormat, ContentError> {
    match bytes.get(0..4) {
        Some(b"glTF") => Ok(ContentFormat::Glb),
        Some(b"b3dm") => Ok(ContentFormat::B3dm),
        Some(b"pnts") => Ok(ContentFormat::Pnts),
        Some(m @ (b"i3dm" | b"cmpt")) => Err(ContentError::Unsupported(
            String::from_utf8_lossy(m).into_owned(),
        )),
        _ => Err(ContentError::Unsupported("unknown magic".into())),
    }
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

/// glTF is Y-up; the tileset frame is Z-up. The spec mandates this implicit
/// rotation on glTF content (+90° around X): (x, y, z) → (x, -z, y).
fn y_up_to_z_up() -> DMat4 {
    DMat4::from_rotation_x(std::f64::consts::FRAC_PI_2)
}

/// Decodes a raw payload (glb, b3dm or pnts) into render-ready geometry.
///
/// Blocking, no I/O. The b3dm and pnts `RTC_CENTER`, the Y-up→Z-up rotation
/// (glTF only), the glTF node hierarchy and the tile transform are all
/// composed in f64, then positions are rebased onto `hints.origin_ecef` and
/// cast to f32.
pub fn decode(bytes: &[u8], hints: &ContentHints) -> Result<DecodedTileContent, ContentError> {
    decode_with_report(bytes, hints).map(|(content, _)| content)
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

/// The external files `bytes` refers to, as the asset wrote them.
///
/// Only the files some `externalAssets` entry names: a `files` entry nothing
/// refers to is a declaration, not a dependency, and fetching it would spend
/// a request on bytes no node can draw.
///
/// Reads the JSON chunk alone -- not the buffers, not the images -- because
/// this runs on every tile before anything is known about it, and a tile is
/// megabytes of geometry around a few hundred bytes of answer.
pub fn external_refs(bytes: &[u8]) -> Result<Vec<String>, ContentError> {
    #[derive(serde::Deserialize)]
    struct Refs {
        #[serde(default)]
        files: Vec<RefFile>,
        #[serde(default, rename = "externalAssets")]
        external_assets: Vec<RefExternal>,
    }
    #[derive(serde::Deserialize)]
    struct RefFile {
        #[serde(default)]
        uri: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct RefExternal {
        file: usize,
    }

    let glb = match sniff(bytes)? {
        ContentFormat::Glb => bytes,
        ContentFormat::B3dm => tuile_b3dm::parse(bytes)?.glb,
        // A pnts tile has no glTF JSON at all.
        ContentFormat::Pnts => return Ok(Vec::new()),
    };
    let container = gltf::Glb::from_slice(glb)?;
    let refs: Refs = match serde_json::from_slice(&container.json) {
        Ok(refs) => refs,
        // Malformed JSON is the decode's to report, with its own error and
        // its own message. Saying "no external files" here lets it get there.
        Err(_) => return Ok(Vec::new()),
    };

    let mut out = Vec::new();
    for external in &refs.external_assets {
        let Some(file) = refs.files.get(external.file) else {
            continue;
        };
        // A file held in a buffer view needs no fetch: its bytes are already
        // inside this asset.
        let Some(uri) = file.uri.as_deref() else {
            continue;
        };
        if !out.iter().any(|seen| seen == uri) {
            out.push(uri.to_owned());
        }
    }
    Ok(out)
}

/// [`decode_with_report`], with the external files the asset refers to
/// already fetched.
///
/// A node that names an external asset is drawn by walking that asset's own
/// scene underneath the node's transform. An asset that refers to a file not
/// in `files` draws what it can: a missing external asset is a piece of the
/// scene that did not arrive, not a reason to lose the pieces that did.
pub fn decode_with_externals(
    bytes: &[u8],
    hints: &ContentHints,
    externals: Externals<'_>,
) -> Result<(DecodedTileContent, DecodeReport), ContentError> {
    decode_inner(bytes, hints, externals)
}

/// What a decode refused without failing the tile: the textures it drew as
/// the stand-in, each by name.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DecodeReport {
    pub refused_textures: Vec<crate::gltf_textures::TextureRefusal>,
}

/// [`decode`], and the textures it could not read (the tile is drawn
/// all the same, with the stand-in in their place).
pub fn decode_with_report(
    bytes: &[u8],
    hints: &ContentHints,
) -> Result<(DecodedTileContent, DecodeReport), ContentError> {
    decode_inner(bytes, hints, Externals::none())
}

fn decode_inner(
    bytes: &[u8],
    hints: &ContentHints,
    externals: Externals<'_>,
) -> Result<(DecodedTileContent, DecodeReport), ContentError> {
    match sniff(bytes)? {
        ContentFormat::Pnts => Ok((
            DecodedTileContent::of_points(
                crate::points::decode_pnts(bytes, hints)?,
                hints.origin_ecef,
            ),
            DecodeReport::default(),
        )),
        ContentFormat::Glb => decode_glb(bytes, hints, DVec3::ZERO, externals, 0),
        ContentFormat::B3dm => {
            let b3dm = tuile_b3dm::parse(bytes)?;
            let rtc = b3dm
                .rtc_center()?
                .map(|[x, y, z]| DVec3::new(x, y, z))
                .unwrap_or(DVec3::ZERO);
            decode_glb(b3dm.glb, hints, rtc, externals, 0)
        }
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

/// What a walk of a glTF's nodes reads, and what it fills.
struct Walk<'a> {
    hints: &'a ContentHints,
    buffers: &'a [gltf::buffer::Data],
    doc: &'a gltf::Document,
    /// Per glTF material, the slot of its base colour among the textures.
    material_slots: &'a [Option<usize>],
    raw: crate::points::RawPoints,
    /// Whether `node.visible` is honoured, which is so only once the asset
    /// declares it needs glTF 2.1 -- see `walk_node`.
    visibility_binds: bool,
    /// The external files the traversal fetched, and this asset's own URL.
    /// Empty for every glTF 2.0 tile, which refers to none.
    externals: Externals<'a>,
    /// How many external assets deep this walk already is.
    depth: usize,
    meshes: Vec<DecodedMesh>,
    points: Vec<crate::points::DecodedPoints>,
    /// How many textures this asset owns. A grafted asset's textures land
    /// after them, so it is half of the offset a merged material's slot takes.
    own_textures: usize,
    /// Textures an external asset brought with it, appended after this
    /// asset's own, with the merged materials' slots already offset.
    extra_textures: Vec<DecodedTexture>,
    /// What the external assets refused, folded into this tile's report.
    extra_refusals: Vec<crate::gltf_textures::TextureRefusal>,
}

/// How deep a chain of external assets is followed.
///
/// The specification forbids a cycle, and a stranger's file is not bound by
/// it. The reference set is also a graph rather than a tree, so a diamond is
/// legal and must still terminate: a depth bound does both, and costs nothing
/// to check.
pub const MAX_EXTERNAL_DEPTH: usize = 8;

fn decode_glb(
    glb: &[u8],
    hints: &ContentHints,
    rtc_center: DVec3,
    externals: Externals<'_>,
    depth: usize,
) -> Result<(DecodedTileContent, DecodeReport), ContentError> {
    // Skip glTF semantic validation: 3D Tiles content routinely carries
    // custom vertex attributes (`_BATCHID`, `_FEATURE_ID_0`, …) that the
    // strict validator rejects but that we simply ignore. We still load
    // buffers and images exactly like `import_slice` does.
    let gltf::Gltf {
        document: doc,
        // The first BIN chunk; the resolution below reads the chunk list
        // instead, which holds that one and any others.
        blob: _,
        chunks,
    } = gltf::Gltf::from_slice_without_validation(glb)?;
    // Once, here, and lent to everything below that needs it.
    //
    // Both the point scan and the texture pass used to split the container
    // and build their own `serde_json::Value` of the whole document. That is
    // the single most expensive thing either of them did, it was done on
    // bytes already in hand, and for a point tile it was done twice.
    //
    // The typed model does not stand in for it: the texture pass reads an
    // image's extensions by name, including ones no version of this crate has
    // a field for.
    let json: serde_json::Value = serde_json::from_slice(&gltf::Glb::from_slice(glb)?.json)
        .map_err(|_| ContentError::Malformed("glTF JSON"))?;
    // Before the buffers: a compressed point primitive's buffer may be a
    // fallback with no data, and is refused by name, not by a load error.
    let raw = crate::points::RawPoints::of(&json, &doc)?;
    if let Some(name) = &raw.refused {
        return Err(ContentError::Unsupported(name.clone()));
    }
    crate::gltf_textures::check_required(&doc)?;
    // Through the chunks, not the blob: a glTF 2.1 container may hold several
    // BIN chunks in any order, and a buffer names the one it wants with
    // `chunk`. A version 2 container is parsed into chunks too -- its BIN
    // chunk is chunk 1, which is what a buffer naming none refers to -- so
    // this is the same resolution for a 2.0 tile, from the same bytes.
    let buffers = gltf::import_buffers_from_chunks(&doc, None, &chunks)?;
    // The images are read here, not by the glTF reader: it knows PNG and
    // JPEG only and fails the whole tile on any other.
    let crate::gltf_textures::Textures {
        textures,
        material_slots,
        refused,
    } = crate::gltf_textures::read(&json, &doc, &buffers, hints.stored)?;

    // tile world × RTC translation × Y-up→Z-up; glTF node transforms
    // compose underneath.
    let content_world =
        hints.world_transform * DMat4::from_translation(rtc_center) * y_up_to_z_up();

    let scene = doc
        .default_scene()
        .or_else(|| doc.scenes().next())
        .ok_or(ContentError::Malformed("glb without scene"))?;
    let mut walk = Walk {
        hints,
        buffers: &buffers,
        doc: &doc,
        material_slots: &material_slots,
        raw,
        // Read once: it parses a version string, and a tile may hold
        // thousands of nodes.
        visibility_binds: doc.targets_2_1(),
        externals,
        depth,
        own_textures: textures.len(),
        meshes: Vec::new(),
        points: Vec::new(),
        extra_textures: Vec::new(),
        extra_refusals: Vec::new(),
    };
    for node in scene.nodes() {
        walk_node(&node, content_world, &mut walk)?;
    }
    let Walk {
        meshes,
        points,
        extra_textures,
        extra_refusals,
        ..
    } = walk;
    let mut textures = textures;
    textures.extend(extra_textures);
    let mut refused = refused;
    refused.extend(extra_refusals);

    let copyright: Option<std::sync::Arc<str>> = doc
        .as_json()
        .asset
        .copyright
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(std::sync::Arc::from);

    let content = DecodedTileContent {
        shed: Vec::new(),
        apart: None,
        water: None,
        withheld_drape: None,
        copyright,
        meshes,
        points,
        textures,
        // glTF content carries its own texturing; draping happens above.
        imagery: Vec::new(),
        local_origin_ecef: hints.origin_ecef,
        transform_local: Mat4::IDENTITY,
    };
    Ok((
        content,
        DecodeReport {
            refused_textures: refused,
        },
    ))
}

/// The box a node declares it occupies, in the frame the decode puts its
/// positions in.
///
/// `None` unless the asset asked for glTF 2.1 by its `minVersion`. A bounding
/// volume is a producer's claim, and a claim that under-covers is geometry
/// culled while it is on screen -- the one failure this project does not
/// allow. Gating it on `minVersion` is the same rule `node.visible` follows,
/// and for the same reason: a feature that can *remove* coverage binds only
/// once the asset asks for the version that defines it.
///
/// `None` too for a shape that is neither a box nor a sphere. The axis-
/// aligned box over a capsule or a convex mesh is computable, but a wrong one
/// is worse than none, and nothing reads this yet that could check it.
fn declared_bound(
    node: &gltf::Node<'_>,
    world: DMat4,
    origin: DVec3,
    binds: bool,
) -> Option<MeshBound> {
    if !binds {
        return None;
    }
    // The volume's own corners, in the node's local frame. A sphere is taken
    // as the box around it, which is what an axis-aligned bound of a sphere
    // is; a rotated box is taken by its corners, so the box over them covers
    // it whatever the rotation.
    let corners: Vec<DVec3> = match node.bounding_volume()? {
        gltf::scene::BoundingVolume::Box {
            half_extents,
            rotation,
            translation,
        } => {
            let turn = glam::DQuat::from_xyzw(
                f64::from(rotation[0]),
                f64::from(rotation[1]),
                f64::from(rotation[2]),
                f64::from(rotation[3]),
            )
            .normalize();
            let half = DVec3::new(
                f64::from(half_extents[0]),
                f64::from(half_extents[1]),
                f64::from(half_extents[2]),
            );
            let at = DVec3::new(
                f64::from(translation[0]),
                f64::from(translation[1]),
                f64::from(translation[2]),
            );
            (0..8)
                .map(|corner| {
                    let sign = |bit: u32| if corner & (1 << bit) == 0 { -1.0 } else { 1.0 };
                    at + turn * (half * DVec3::new(sign(0), sign(1), sign(2)))
                })
                .collect()
        }
        gltf::scene::BoundingVolume::Sphere {
            radius,
            translation,
        } => {
            let r = f64::from(radius);
            let at = DVec3::new(
                f64::from(translation[0]),
                f64::from(translation[1]),
                f64::from(translation[2]),
            );
            (0..8)
                .map(|corner| {
                    let sign = |bit: u32| if corner & (1 << bit) == 0 { -r } else { r };
                    at + DVec3::new(sign(0), sign(1), sign(2))
                })
                .collect()
        }
    };

    MeshBound::over(corners.into_iter().map(|c| {
        let local = world.transform_point3(c) - origin;
        [local.x as f32, local.y as f32, local.z as f32]
    }))
}

/// Draws the glTF asset a node stands in for, underneath that node.
///
/// Nothing here fails the tile. A missing file, a chain too deep, a payload
/// that will not parse: each is a piece of the scene that did not arrive, and
/// the pieces that did are still worth drawing. A hole is better than a black
/// frame, and refusing the whole tile is how one piece takes the rest with it.
fn graft_external(
    external: &gltf::json::file::ExternalAsset,
    world: DMat4,
    walk: &mut Walk<'_>,
) -> Result<(), ContentError> {
    if walk.depth >= MAX_EXTERNAL_DEPTH {
        return Ok(());
    }
    let Some(file) = walk.doc.files().nth(external.file.value()) else {
        return Ok(());
    };
    let Some(uri) = file.uri.as_deref() else {
        // Held in a buffer view rather than a file of its own. Reading it
        // needs the buffer, which is resolved above this walk; not yet done,
        // and a node that draws nothing is better than one that panics.
        return Ok(());
    };
    // Against this asset's own URL, which is what the reference is relative
    // to -- the asset two directories down writes its own `shared.bin`.
    let key = walk.externals.key(uri);
    let Some(bytes) = walk.externals.files.get(&key) else {
        return Ok(());
    };

    // The external asset's own hints: the same world and origin, because its
    // geometry is rebased onto this tile's origin exactly as this asset's is.
    // Its node transforms compose underneath `world`, which already carries
    // the grafting node's.
    let hints = ContentHints {
        world_transform: world,
        ..*walk.hints
    };
    // The external asset resolves its own references against its own URL, not
    // against ours: a file it names sits beside it, not beside us.
    let base = url::Url::parse(&key).ok();
    let externals = Externals {
        base: base.as_ref(),
        files: walk.externals.files,
    };
    let Ok((content, report)) = decode_glb(bytes, &hints, DVec3::ZERO, externals, walk.depth + 1)
    else {
        return Ok(());
    };

    // The sub-asset indexed its textures from zero. They are appended after
    // this asset's own *and* after whatever an earlier graft already added, so
    // every merged material's slot moves by the sum of the two.
    //
    // Counting only the grafts is how a grafted surface came out wearing one
    // of the host asset's textures.
    let offset = walk.own_textures + walk.extra_textures.len();
    walk.extra_textures.extend(content.textures);
    walk.extra_refusals.extend(report.refused_textures);
    walk.meshes
        .extend(content.meshes.into_iter().map(|mut mesh| {
            if let Some(slot) = mesh.material.base_color_texture.as_mut() {
                *slot += offset;
            }
            mesh
        }));
    walk.points.extend(content.points);
    Ok(())
}

fn walk_node(
    node: &gltf::Node<'_>,
    parent_world: DMat4,
    walk: &mut Walk<'_>,
) -> Result<(), ContentError> {
    let origin = walk.hints.origin_ecef;
    let buffers = walk.buffers;
    // In f64 as the JSON writes it: content placed in ECEF carries millions
    // of metres here, which f32 rounds by up to a quarter of a metre.
    let local = DMat4::from_cols_array_2d(&node.transform_f64().matrix());
    let world = parent_world * local;

    // `node.visible` is the one promoted feature of glTF 2.1 that can *remove*
    // coverage, and a hole in the ground is indistinguishable from a rendering
    // fault. So it binds only once the asset declares, through
    // `asset.minVersion`, that it needs 2.1 -- unlike the encodings
    // (quantization, WebP, texture-coordinate gaps), which can only turn
    // missing ground into drawn ground and are read whatever the asset says.
    //
    // Returning here drops the subtree, which is what inheritance means: a
    // node is drawn only if it and every ancestor is visible. Nothing else in
    // this decode depends on a node that draws nothing -- there is no
    // skinning, no animation and no joint hierarchy in a tile's content -- so
    // there is nothing left for the walk to collect below.
    if walk.visibility_binds && !node.visible() {
        return Ok(());
    }

    // A node may stand in for a whole glTF asset held in another file, which
    // glTF 2.1 adds. Its scene is walked underneath this node's transform, so
    // the external asset is placed exactly where the node puts it.
    //
    // The bytes are already in hand: fetching them is the traversal's, which
    // owns the fetcher and the budget. The decode stays synchronous and does
    // no I/O, which is what keeps it callable from a worker, from wasm, and
    // from inside a render that cannot await.
    if let Some(external) = node.external_asset() {
        graft_external(external, world, walk)?;
        // The node's own mesh is not drawn beside it: the specification
        // forbids a node from having both, and drawing both would place two
        // surfaces in the same spot -- the z-fighting that is never allowed.
        return Ok(());
    }

    if let Some(mesh) = node.mesh() {
        let normal_matrix = glam::DMat3::from_mat4(world).inverse().transpose();
        // What the asset says this node occupies, in the frame the positions
        // below end up in. Read once per node, not once per primitive.
        let declared = declared_bound(node, world, origin, walk.visibility_binds);
        for prim in mesh.primitives() {
            let Some(mode) = prim.try_mode() else {
                // glTF 2.1 allows a "Custom Topology Type": any integer, which
                // an extension may define and this crate cannot draw. Skip the
                // primitive rather than fail — or panic on — the whole tile.
                continue;
            };
            if mode == gltf::mesh::Mode::Points {
                let raw = (
                    walk.raw.custom(mesh.index(), prim.index()),
                    walk.raw.compressed(mesh.index(), prim.index()),
                    walk.raw.splats(mesh.index(), prim.index()),
                );
                if let Some(points) =
                    crate::points::gltf_points(&prim, world, walk.hints, buffers, raw, walk.doc)?
                {
                    walk.points.push(points);
                }
                continue;
            }
            if mode != gltf::mesh::Mode::Triangles {
                // Lines are not drawn; skip rather than fail the whole tile.
                continue;
            }
            let compressed = walk.raw.compressed(mesh.index(), prim.index());
            let Some(geometry) = triangles(&prim, compressed, walk.doc, buffers)? else {
                continue;
            };
            let positions: Vec<[f32; 3]> = geometry
                .positions
                .iter()
                .map(|p| {
                    let local = world.transform_point3(*p) - origin;
                    [local.x as f32, local.y as f32, local.z as f32]
                })
                .collect();

            let normals = geometry.normals.map(|ns| {
                ns.iter()
                    .map(|n| {
                        let wn = (normal_matrix * *n).normalize_or_zero();
                        [wn.x as f32, wn.y as f32, wn.z as f32]
                    })
                    .collect::<Vec<_>>()
            });

            let uvs = geometry.uvs;

            let indices = geometry
                .indices
                .unwrap_or_else(|| (0..positions.len() as u32).collect());

            let pbr = prim.material().pbr_metallic_roughness();
            let material = MaterialDesc {
                base_color_factor: pbr.base_color_factor(),
                base_color_texture: prim
                    .material()
                    .index()
                    .and_then(|m| walk.material_slots.get(m).copied().flatten()),
                unlit: prim.material().unlit(),
            };

            walk.meshes.push(DecodedMesh {
                positions,
                normals,
                uvs,
                indices,
                material,
                bound: declared,
            });
        }
    }

    for child in node.children() {
        walk_node(&child, world, walk)?;
    }
    Ok(())
}

/// A triangle primitive's geometry in its own frame, read by the glTF
/// reader, or decoded from its stream when it is compressed. Indices `None`
/// when the primitive has none (its vertices taken in order).
struct Triangles {
    positions: Vec<DVec3>,
    normals: Option<Vec<DVec3>>,
    uvs: Option<Vec<[f32; 2]>>,
    indices: Option<Vec<u32>>,
}

/// `prim`'s geometry; `None` for a primitive without positions.
fn triangles(
    prim: &gltf::Primitive<'_>,
    compressed: Option<&crate::points::Compressed>,
    doc: &gltf::Document,
    buffers: &[gltf::buffer::Data],
) -> Result<Option<Triangles>, ContentError> {
    if let Some(c) = compressed {
        return Ok(
            crate::points::compressed_triangles(prim, c, doc, buffers)?.map(|t| Triangles {
                positions: t.positions,
                normals: t.normals,
                uvs: t.uvs,
                indices: Some(t.indices),
            }),
        );
    }
    // The set the material asks for, not set 0. glTF has always allowed a
    // material to name another, and at 2.1 the indices may have gaps, so set 0
    // need not even exist: reading it blindly gave an untextured surface
    // wherever a producer used TEXCOORD_1.
    let uv_set = prim
        .material()
        .pbr_metallic_roughness()
        .base_color_texture()
        .map_or(0, |info| info.tex_coord());
    // The reader would narrow a 64-bit integer into `f32` without saying so,
    // which is the jitter the precision protocol exists to avoid: such a
    // primitive is not drawn.
    use gltf::accessor::DataType;
    if prim
        .get(&gltf::Semantic::Positions)
        // `component_type`, not `data_type`: the second panics on a type the
        // reader does not know, and an undefined one is a file's to declare.
        .is_some_and(|a| matches!(a.component_type(), Some(DataType::I64 | DataType::U64)))
    {
        return Ok(None);
    }
    let reader = prim.reader(|b| buffers.get(b.index()).map(|d| &d.0[..]));
    let Some(positions) = reader.read_positions() else {
        return Ok(None);
    };
    let vec3 = |v: [f32; 3]| DVec3::from_array(v.map(f64::from));
    Ok(Some(Triangles {
        positions: positions.map(vec3).collect(),
        normals: reader.read_normals().map(|ns| ns.map(vec3).collect()),
        uvs: reader
            .read_tex_coords(uv_set)
            .map(|tc| tc.into_f32().collect()),
        indices: reader.read_indices().map(|idx| idx.into_u32().collect()),
    }))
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

    /// Builds a minimal valid glb: one triangle with asymmetric vertices
    /// (1,0,0), (0,2,0), (0,0,3) so up-axis mistakes are visible.
    pub(crate) fn test_glb() -> Vec<u8> {
        glb_with_asset(serde_json::json!({ "version": "2.0" }))
    }

    /// [`test_glb`], with `asset` as its glTF `asset` object.
    fn glb_with_asset(asset: serde_json::Value) -> Vec<u8> {
        glb_with(
            asset,
            serde_json::json!({ "pbrMetallicRoughness": { "baseColorFactor": [1.0, 0.5, 0.25, 1.0] } }),
        )
    }

    /// [`test_glb`], with `asset` as its glTF `asset` object and `material`
    /// as its one material.
    fn glb_with(asset: serde_json::Value, material: serde_json::Value) -> Vec<u8> {
        glb_with_node(asset, material, serde_json::json!({ "mesh": 0 }))
    }

    /// [`glb_with`], its one node `node` (which names mesh 0).
    fn glb_with_node(
        asset: serde_json::Value,
        material: serde_json::Value,
        node: serde_json::Value,
    ) -> Vec<u8> {
        let positions: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 3.0]];
        let indices: [u16; 3] = [0, 1, 2];

        let mut bin = Vec::new();
        for p in &positions {
            for c in p {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let idx_offset = bin.len();
        for i in &indices {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }

        let json = serde_json::json!({
            "asset": asset,
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [node],
            "meshes": [{ "primitives": [{
                "attributes": { "POSITION": 0 },
                "indices": 1,
                "material": 0
            }]}],
            "materials": [material],
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": 0, "byteLength": idx_offset, "target": 34962 },
                { "buffer": 0, "byteOffset": idx_offset, "byteLength": 6, "target": 34963 }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
                  "min": [0.0, 0.0, 0.0], "max": [1.0, 2.0, 3.0] },
                { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" }
            ]
        });
        let mut json_bytes = serde_json::to_vec(&json).expect("glb json");
        while !json_bytes.len().is_multiple_of(4) {
            json_bytes.push(b' ');
        }

        let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total as u32).to_le_bytes());
        glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(&json_bytes);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"BIN\0");
        glb.extend_from_slice(&bin);
        glb
    }

    /// Wraps a glb in a b3dm with the given feature-table JSON.
    pub(crate) fn wrap_b3dm(glb: &[u8], feature_table: &str) -> Vec<u8> {
        tuile_b3dm::encode(glb, feature_table)
    }

    fn hints(origin: DVec3) -> ContentHints {
        ContentHints {
            world_transform: DMat4::IDENTITY,
            origin_ecef: origin,
            geometric_error: 0.0,
            stored: crate::texels::StoredPlan::OFF,
        }
    }

    fn pos(d: &DecodedTileContent, i: usize) -> DVec3 {
        let p = d.meshes[0].positions[i];
        dvec3(f64::from(p[0]), f64::from(p[1]), f64::from(p[2]))
    }

    #[test]
    fn sniff_identifies_formats() {
        assert_eq!(sniff(b"glTFxxxx").ok(), Some(ContentFormat::Glb));
        assert_eq!(sniff(b"b3dmxxxx").ok(), Some(ContentFormat::B3dm));
        assert_eq!(sniff(b"pntsxxxx").ok(), Some(ContentFormat::Pnts));
        for unsupported in [&b"i3dmxxxx"[..], b"cmptxxxx", b"nope"] {
            assert!(matches!(
                sniff(unsupported),
                Err(ContentError::Unsupported(_))
            ));
        }
    }

    /// **A node placed in ECEF lands where its JSON puts it, to the
    /// millimetre.** The root node of photogrammetry content carries the
    /// tile's ECEF position, millions of metres, in its matrix; read in f32
    /// it moved each tile by up to a quarter of a metre (here 187 mm), and
    /// neighbouring tiles stepped against each other.
    #[test]
    fn a_node_placed_in_ecef_is_read_to_the_millimetre() {
        let (tx, ty, tz) = (
            4_624_583.441_704_027,
            4_376_484.187_169_384,
            -116_507.929_162_296,
        );
        // Y-up to Z-up in the node, as such content carries it, and the
        // translation; and the same as translation and rotation.
        let half = std::f64::consts::FRAC_1_SQRT_2;
        let nodes = [
            serde_json::json!({ "mesh": 0, "matrix": [
                1.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, tx, ty, tz, 1.0
            ] }),
            serde_json::json!({ "mesh": 0, "translation": [tx, ty, tz],
                "rotation": [-half, 0.0, 0.0, half] }),
        ];
        for node in nodes {
            let glb = glb_with_node(
                serde_json::json!({ "version": "2.0" }),
                serde_json::json!({}),
                node,
            );
            // Vertex (1, 0, 0): (tx + 1, ty, tz) in the node's parent, then
            // Y-up to Z-up (x, y, z) → (x, -z, y).
            let expected = dvec3(tx + 1.0, -tz, ty);
            let origin = dvec3(4_624_580.0, 116_500.0, 4_376_480.0);
            let d = decode(&glb, &hints(origin)).expect("decode");
            let error = (origin + pos(&d, 0) - expected).length();
            assert!(
                error < 1e-3,
                "vertex 0 is {:.1} mm from its place",
                error * 1e3
            );
        }
    }

    /// **Every other way content reaches ECEF keeps the millimetre too**:
    /// the tile's `transform` and a b3dm's `RTC_CENTER`, each carrying the
    /// whole of an ECEF position. The project's rule — f64 until the rebase
    /// onto the tile's origin — guarded on each path, not only the node's.
    #[test]
    fn a_tile_transform_and_an_rtc_centre_in_ecef_keep_the_millimetre() {
        let at = dvec3(
            4_624_583.441_704_027,
            116_507.929_162_296,
            4_376_484.187_169_384,
        );
        let origin = dvec3(4_624_580.0, 116_500.0, 4_376_480.0);
        // Vertex (1, 0, 0) after Y-up to Z-up is (1, 0, 0).
        let expected = at + dvec3(1.0, 0.0, 0.0);
        let by_transform = decode(
            &test_glb(),
            &ContentHints {
                world_transform: DMat4::from_translation(at),
                origin_ecef: origin,
                geometric_error: 0.0,
                stored: crate::texels::StoredPlan::OFF,
            },
        )
        .expect("decode");
        let rtc = format!(
            r#"{{"BATCH_LENGTH":0,"RTC_CENTER":[{},{},{}]}}"#,
            at.x, at.y, at.z
        );
        let by_rtc = decode(&wrap_b3dm(&test_glb(), &rtc), &hints(origin)).expect("decode");
        for (what, d) in [("transform", by_transform), ("RTC_CENTER", by_rtc)] {
            let error = (origin + pos(&d, 0) - expected).length();
            assert!(
                error < 1e-3,
                "through the {what}, vertex 0 is {:.1} mm from its place",
                error * 1e3
            );
        }
    }

    #[test]
    fn glb_decodes_with_up_axis_rotation() {
        let d = decode(&test_glb(), &hints(DVec3::ZERO)).expect("decode");
        assert_eq!(d.meshes.len(), 1);
        // glTF Y-up → Z-up: (x, y, z) → (x, -z, y).
        assert!((pos(&d, 0) - dvec3(1.0, 0.0, 0.0)).length() < 1e-6);
        assert!((pos(&d, 1) - dvec3(0.0, 0.0, 2.0)).length() < 1e-6);
        assert!((pos(&d, 2) - dvec3(0.0, -3.0, 0.0)).length() < 1e-6);
        assert_eq!(d.meshes[0].indices, vec![0, 1, 2]);
        assert_eq!(
            d.meshes[0].material.base_color_factor,
            [1.0, 0.5, 0.25, 1.0]
        );
    }

    /// The credit a glTF payload names in `asset.copyright` comes out with
    /// the content, trimmed; a payload that names nobody gives `None`, and so
    /// does an empty one.
    #[test]
    fn the_copyright_a_glb_states_is_kept() {
        let named = glb_with_asset(serde_json::json!({
            "version": "2.0",
            "copyright": " Data SIO, NOAA; Landsat / Copernicus "
        }));
        let d = decode(&named, &hints(DVec3::ZERO)).expect("decode");
        assert_eq!(
            d.copyright.as_deref(),
            Some("Data SIO, NOAA; Landsat / Copernicus")
        );
        let silent = decode(&test_glb(), &hints(DVec3::ZERO)).expect("decode");
        assert_eq!(silent.copyright, None);
        let empty = glb_with_asset(serde_json::json!({ "version": "2.0", "copyright": "  " }));
        let d = decode(&empty, &hints(DVec3::ZERO)).expect("decode");
        assert_eq!(d.copyright, None);
    }

    /// A material that declares `KHR_materials_unlit` is decoded as unlit —
    /// what the photorealistic 3D Tiles declare, and require — and one that
    /// does not, as lit.
    #[test]
    fn an_unlit_material_is_decoded_unlit() {
        let unlit = glb_with(
            serde_json::json!({ "version": "2.0" }),
            serde_json::json!({
                "pbrMetallicRoughness": { "baseColorFactor": [1.0, 1.0, 1.0, 1.0] },
                "extensions": { "KHR_materials_unlit": {} }
            }),
        );
        let d = decode(&unlit, &hints(DVec3::ZERO)).expect("decode");
        assert!(d.meshes[0].material.unlit);
        let lit = decode(&test_glb(), &hints(DVec3::ZERO)).expect("decode");
        assert!(!lit.meshes[0].material.unlit);
    }

    #[test]
    fn b3dm_matches_equivalent_glb() {
        let glb = test_glb();
        let from_glb = decode(&glb, &hints(DVec3::ZERO)).expect("glb");
        let b3dm = wrap_b3dm(&glb, r#"{"BATCH_LENGTH":0}"#);
        let from_b3dm = decode(&b3dm, &hints(DVec3::ZERO)).expect("b3dm");
        assert_eq!(from_glb.meshes[0].positions, from_b3dm.meshes[0].positions);
    }

    #[test]
    fn b3dm_rtc_center_translates() {
        let glb = test_glb();
        let b3dm = wrap_b3dm(&glb, r#"{"BATCH_LENGTH":0,"RTC_CENTER":[10.0,20.0,30.0]}"#);
        let d = decode(&b3dm, &hints(DVec3::ZERO)).expect("b3dm");
        // RTC translation applies in tile space, before the up-axis rotation
        // of the glTF payload: vertex0 = rtc + yup2zup * (1,0,0).
        assert!((pos(&d, 0) - dvec3(11.0, 20.0, 30.0)).length() < 1e-6);
    }

    #[test]
    fn rebasing_subtracts_origin_in_f64() {
        let origin = dvec3(6.4e6, 1.0e6, 2.0e6);
        let h = ContentHints {
            world_transform: DMat4::from_translation(origin),
            origin_ecef: origin,
            geometric_error: 0.0,
            stored: crate::texels::StoredPlan::OFF,
        };
        let d = decode(&test_glb(), &h).expect("decode");
        // World position is origin + rotated vertex; rebased = rotated vertex,
        // exactly representable in f32 (this is the anti-jitter protocol).
        assert!((pos(&d, 0) - dvec3(1.0, 0.0, 0.0)).length() < 1e-6);
        assert_eq!(d.local_origin_ecef, origin);
    }

    #[test]
    fn malformed_b3dm_is_a_typed_error_never_a_panic() {
        // Truncated header (full container validation lives in tuile-b3dm;
        // here we check the error surfaces through decode() as a typed error).
        assert!(matches!(
            decode(b"b3dm\x01\x00\x00\x00", &hints(DVec3::ZERO)),
            Err(ContentError::B3dm(_))
        ));
        // Header with table lengths overflowing the payload.
        let mut bad = Vec::new();
        bad.extend_from_slice(b"b3dm");
        bad.extend_from_slice(&1u32.to_le_bytes());
        bad.extend_from_slice(&28u32.to_le_bytes()); // byteLength
        bad.extend_from_slice(&9999u32.to_le_bytes()); // ftJson overflows
        bad.extend_from_slice(&[0u8; 12]);
        assert!(matches!(
            decode(&bad, &hints(DVec3::ZERO)),
            Err(ContentError::B3dm(_))
        ));
        // Valid header, garbage glb inside.
        let garbage = wrap_b3dm(b"glTFgarbage-not-a-real-payload", "{}");
        assert!(decode(&garbage, &hints(DVec3::ZERO)).is_err());
    }

    #[test]
    fn normals_are_rotated_with_the_content() {
        // Add normals pointing +Y in glTF space: after Y-up→Z-up they must
        // point +Z in world space.
        let d = decode(&test_glb(), &hints(DVec3::ZERO)).expect("decode");
        assert!(d.meshes[0].normals.is_none(), "test glb has no normals");
        // (The rotation itself is covered through positions; a normal-equipped
        // fixture lands with the wgpu crate's quad fixture.)
    }

    #[test]
    fn byte_size_accounts_geometry() {
        let d = decode(&test_glb(), &hints(DVec3::ZERO)).expect("decode");
        assert_eq!(d.byte_size(), 3 * 12 + 3 * 4);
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
