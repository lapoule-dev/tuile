// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Decoded content → GPU resources. This is the crate's implementation of
//! the core's `PrepareRenderResources` contract: the core decodes, this
//! materializes.
//!
//! A tile's mesh and its drapes are resources of their own (D-A2): a mesh is
//! uploaded undressed ([`prepare`]), a drape on its own ([`prepare_drape`]),
//! and a mesh is dressed with the drapes the budget's draw set says it wears
//! — its own, or an ancestor's through a uv transform — when it is drawn
//! ([`PreparedTile::dress`]). Dressing binds the drapes' textures; it uploads
//! nothing.

use crate::context::{GpuContext, GpuImagery, IMAGERY_BINDING_0, TEXTURE_FORMAT};
use glam::{DVec3, Mat4, Vec3};
use std::sync::Arc;
use tuile_core::budget::{LayerId, Micros, ResourceId, UvTransform};
use tuile_core::content::{DecodedMesh, DecodedTexture, DecodedTileContent, DrapeContent};
use tuile_core::raster::{self, ImageryCoord, Placement};
use tuile_core::texels::{BlockFormat, ImageryFormat, Texels};

/// Bytes per texel in [`TEXTURE_FORMAT`].
const BYTES_PER_TEXEL: u32 = 4;

/// Rows of strips a tile's uniform holds for one state of its stitching:
/// `Stitch::packed`'s ten, and up to 246 knots — more than twice what the
/// fullest tile of the films measured carried (105). A tile whose plan asks
/// for more is drawn as its mesh has it; see `PreparedTile::restitch`.
pub const STITCH_ROWS: usize = 256;

/// Bytes of a tile's uniform: its model matrix, a row for the stitching's
/// progress, the frame's remainder, the opening, and the strips twice — now,
/// and before.
const TILE_UNIFORM_BYTES: usize = 64 + 16 + 16 + 3 * 16 + 2 * STITCH_ROWS * 16;
/// Where, in it, the progress row, the remainder, the opening and the two
/// sets of strips are.
const STITCH_AT: u64 = 64;
const FINE_AT: u64 = 80;
const OPENING_AT: u64 = 96;
const STRIPS_AT: u64 = 144;

/// Where a surface is drawn in place of the ground: a rectangle over the
/// globe, by its centre and its two half sides, ECEF metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Footprint {
    centre: DVec3,
    along: DVec3,
    across: DVec3,
}

impl Footprint {
    /// The rectangle of these corners, longitudes and latitudes in degrees,
    /// in order round it. `None` for corners that enclose nothing.
    pub fn of(corners: [[f64; 2]; 4]) -> Option<Self> {
        let [a, b, c, d] = corners.map(|[lon, lat]| {
            tuile_core::geo::geodetic_to_ecef(tuile_core::geo::Geodetic {
                lon: lon.to_radians(),
                lat: lat.to_radians(),
                height: 0.0,
            })
        });
        let along = (b + c - a - d) / 4.0;
        let across = (c + d - a - b) / 4.0;
        let sound =
            along.length() > 1.0 && across.length() > 1.0 && along.cross(across).length() > 1.0;
        let centre = (a + b + c + d) / 4.0;
        // Along then across turn about the way up.
        let across = if along.cross(across).dot(centre) < 0.0 {
            -across
        } else {
            across
        };
        sound.then_some(Self {
            centre,
            along,
            across,
        })
    }

    /// As the shader reads it for a tile of this origin: the centre from it
    /// and 1, there being one, then each half side's direction and length.
    fn rows(&self, origin: DVec3) -> [[f32; 4]; 3] {
        let row = |v: DVec3, w: f64| [v.x as f32, v.y as f32, v.z as f32, w as f32];
        [
            row(self.centre - origin, 1.0),
            row(self.along.normalize(), self.along.length()),
            row(self.across.normalize(), self.across.length()),
        ]
    }
}

/// Interleaved vertex layout: position, normal, uv.
///
/// The normal is two floats, folded onto the octahedron
/// ([`tuile_core::stitch::folded_normal`]): the vertex is 28 bytes.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 2],
    pub uv: [f32; 2],
}

// The vertex is what the budget's estimate charges a vertex: the two move
// together or the build stops.
const _: () = assert!(std::mem::size_of::<Vertex>() as u64 == tuile_core::content::VERTEX_STRIDE);

impl Vertex {
    pub const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Vertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x2, 2 => Float32x2],
    };
}

pub struct PreparedMesh {
    pub vertex_buf: wgpu::Buffer,
    pub index_buf: wgpu::Buffer,
    pub index_count: u32,
    /// One bind group per imagery pass, in the order they must be drawn.
    ///
    /// Never empty: a mesh with no imagery still has one pass, carrying its base
    /// colour and a table of slots that all mask themselves out. The first is
    /// drawn opaque and writes depth; the rest are the same geometry again, with
    /// the next batch of layers, composed by alpha blending — see
    /// [`crate::TileRenderer::render`] and `raster::MAX_IMAGERY_PASSES`.
    pub material_bgs: Vec<wgpu::BindGroup>,
    _material_bufs: Vec<wgpu::Buffer>,
    /// The pieces the mesh is drawn as when its tile stands in cut to what
    /// is missing (`tuile_core::stitch::drawn_cut`), each placed by its own
    /// origin; empty otherwise. With pieces, the mesh's own buffers draw
    /// nothing and each piece is drawn in their place, with the mesh's
    /// material.
    pub pieces: Vec<PieceDraw>,
}

/// A piece of a cut tile on the GPU: its buffers, about its own origin, and
/// the uniform placing it — the tile's, but for its model and its strips
/// (none: its corrections are in its vertices).
pub struct PieceDraw {
    pub vertex_buf: wgpu::Buffer,
    pub index_buf: wgpu::Buffer,
    pub index_count: u32,
    pub tile_bg: wgpu::BindGroup,
    tile_buf: wgpu::Buffer,
    origin: DVec3,
}

impl PreparedMesh {
    /// Each draw the mesh is made of: its buffers and the tile bind group
    /// they are placed by — the tile's own (`tile_bg`) for a mesh drawn
    /// whole, each piece's for a mesh drawn as the pieces of a cut.
    pub fn draws<'a>(
        &'a self,
        tile_bg: &'a wgpu::BindGroup,
    ) -> Vec<(&'a wgpu::BindGroup, &'a wgpu::Buffer, &'a wgpu::Buffer, u32)> {
        if self.pieces.is_empty() {
            vec![(tile_bg, &self.vertex_buf, &self.index_buf, self.index_count)]
        } else {
            self.pieces
                .iter()
                .map(|p| (&p.tile_bg, &p.vertex_buf, &p.index_buf, p.index_count))
                .collect()
        }
    }
}

/// One batch of imagery layers: as many as a single draw can bind, and the
/// packed table that places them.
pub(crate) struct ImageryPass {
    pub(crate) textures: Vec<Arc<GpuImagery>>,
    pub(crate) table: wgpu::Buffer,
}

/// A tile's sea as its source states it: its water mask as a texture, and
/// what the derivation needs to know about the tile. Only for a tile whose
/// source says there is water somewhere in it. The texture the ground binds
/// is derived from this mask and a drape — the drape's ([`PreparedDrape`]),
/// since it is the picture that decides the waterline and the depth, and a
/// tile wearing an ancestor's drape must wear the same sea.
pub(crate) struct SeaTile {
    /// The mask, one texel a mask texel: one channel, the coverage, where
    /// the device derives from it; RGBA with the coverage in alpha where it
    /// cannot, bound as the sea texture then, which reads it as a depth.
    mask: wgpu::TextureView,
    mask_side: u32,
    /// The water the mask shows: a shoreline (a grid) or all water.
    water: tuile_core::budget::Water,
    /// How far across the tile is, metres: what the derivation's bands and
    /// blurs are stated in.
    tile_metres: f32,
    /// The sea derived from the mask alone — the waterline the mask gives,
    /// no colour of the imagery — for a tile wearing no drape's sea: bare,
    /// or dressed with a drape whose own tile is not held to lend its mask,
    /// as a stand-in far out is when the budget never loads its ancestor.
    /// Derived once, the first time it is bound; the drape's own sea takes
    /// its place when it comes. `None` inside on a device that cannot
    /// derive, where the mask is bound as it is.
    alone: std::cell::OnceCell<Option<Arc<SeaDerived>>>,
}

impl SeaTile {
    /// `None` for a mask that is all land: the land texel is bound then.
    fn new(
        gpu: &GpuContext,
        mask: &tuile_core::ground::WaterMask,
        tile_metres: f32,
        gpu_bytes: &mut usize,
    ) -> Option<Self> {
        let water = mask.water()?;
        let (view, mask_side, bytes) = sea_texture(gpu, mask);
        *gpu_bytes += bytes;
        Some(Self {
            mask: view,
            mask_side,
            water,
            tile_metres,
            alone: std::cell::OnceCell::new(),
        })
    }

    /// What the ground binds while no drape's sea is worn: the sea of the
    /// mask alone, made the first time it is asked for — the bytes it is
    /// charged come back then, 0 after — or the mask as it is where nothing
    /// can derive.
    /// Returns the view, the bytes charged this time, and whether the
    /// view is a sea derived — with its gain level — rather than the mask.
    fn alone(&self, gpu: &GpuContext) -> (&wgpu::TextureView, usize, bool) {
        let mut charged = 0;
        let derived = self.alone.get_or_init(|| {
            let derive = gpu.sea_derive.as_ref()?;
            // At the tile's own level: what the mesh's cost counts.
            let side = tuile_core::budget::cost::sea_side(self.water, 0);
            let (texture, view, blind) = derive.run(
                gpu,
                &crate::sea_derive::SeaDeriveOver {
                    mask: &self.mask,
                    mask_side: self.mask_side,
                    side,
                    tile_metres: self.tile_metres,
                },
                &[],
                [None; 4],
            );
            let bytes = tuile_sea::derived_bytes(side);
            charged = bytes;
            Some(Arc::new(SeaDerived {
                texture,
                view,
                bytes,
                blind,
            }))
        });
        match derived {
            Some(d) => (&d.view, charged, true),
            None => (&self.mask, 0, false),
        }
    }
}

/// A sea texture derived from a tile's mask and a drape's imagery
/// (`tuile_sea::derive_wgsl`): colour display bytes, alpha the depth
/// ladder. Shared between the drape's wearers.
pub(crate) struct SeaDerived {
    pub(crate) texture: wgpu::Texture,
    pub(crate) view: wgpu::TextureView,
    /// What it is charged, bytes.
    pub(crate) bytes: usize,
    /// How many water texels it found no colour about, once the GPU says.
    pub(crate) blind: tuile_sea::gpu::SeaBlind,
}

/// How many levels finer than the tile its sharpest imagery is: 0 when
/// either is unknown.
fn imagery_finer_by(sharpest_imagery_level: Option<u32>, cell: Option<(u32, u64, u64)>) -> u32 {
    match (sharpest_imagery_level, cell) {
        (Some(imagery), Some((level, _, _))) => imagery.saturating_sub(level),
        _ => 0,
    }
}

/// A sphere round every vertex of `meshes` once placed by `transform`, in
/// metres from the tile's origin: the centre of their box and the farthest
/// vertex from it, plus what stitching may move an edge by — a correction
/// reaches `tuile_core::stitch::BAND` of the tile inward, and is at most of
/// the order of a side's height difference, well within that band's width
/// on a tile `metres` across.
fn bounding_sphere(transform: Mat4, meshes: &[DecodedMesh], metres: f32) -> (Vec3, f32) {
    let placed = || {
        meshes
            .iter()
            .flat_map(|m| m.positions.iter())
            .map(|p| transform.transform_point3(Vec3::from(*p)))
    };
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for p in placed() {
        lo = lo.min(p);
        hi = hi.max(p);
    }
    if !lo.is_finite() || !hi.is_finite() {
        return (Vec3::ZERO, 0.0);
    }
    let centre = (lo + hi) * 0.5;
    let radius = placed().map(|p| p.distance(centre)).fold(0.0f32, f32::max);
    (centre, radius + tuile_core::stitch::BAND * metres)
}

/// How far across a tile is, metres: the mean of its four sides as its mesh
/// states them, or — content that is not a whole tile — its surface's
/// extent, a square's diagonal over √2.
fn tile_metres(edges: &tuile_core::stitch::Edges, meshes: &[DecodedMesh]) -> f32 {
    let sides: Vec<f64> = edges
        .sides
        .iter()
        .filter_map(|posts| {
            let (first, last) = (posts.first()?, posts.last()?);
            let span = (Vec3::from(last.local) - Vec3::from(first.local)).as_dvec3();
            Some(span.length())
        })
        .filter(|m| *m > 0.0)
        .collect();
    if sides.len() == 4 {
        return (sides.iter().sum::<f64>() / 4.0) as f32;
    }
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for p in meshes.iter().flat_map(|m| m.positions.iter()) {
        lo = lo.min(Vec3::from(*p));
        hi = hi.max(Vec3::from(*p));
    }
    if !lo.is_finite() || !hi.is_finite() {
        return 1.0;
    }
    ((hi - lo).length() / std::f32::consts::SQRT_2).max(1e-3)
}

/// What one draw of one mesh is told about its material. Mirrors
/// `MaterialUniform` in `shader.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MaterialUniform {
    base_color: [f32; 4],
    /// x = 1 on the first pass, 0 after; y = 1 for a material that declares
    /// `KHR_materials_unlit`; z = 1 where the sea texture bound is a sea
    /// derived, with its gain level (`sea_bottom`) — the rest is padding the
    /// uniform alignment would cost anyway. Named `flags` rather than `pass`
    /// because WGSL reserves that word, and the two declarations must match.
    flags: [f32; 4],
    /// [`Levels::row`]: what the two level views colour the tile by.
    levels: [f32; 4],
    /// Where the sea texture sits in the tile's uv square: `offset.xy`,
    /// `scale.xy` — the uv transform the tile wears its sea's drape through,
    /// the identity for its own.
    sea_place: [f32; 4],
}

/// Where [`Levels::row`] sits in the material uniform: after the base
/// colour and the flags.
const LEVELS_AT: u64 = 32;

/// The imagery levels a drawn tile is told, for the diagnostic views that
/// colour tiles by them (`DIAGNOSTIC_LEVELS`, `DIAGNOSTIC_LAG` and
/// `DIAGNOSTIC_CAP` in `shader.wgsl`): what its base layer wears and what
/// that layer asked for this step, the tile's own level, the role it is
/// drawn in and the levels the terrain denied it. They
/// change without the dressing changing — the budget asks for a finer
/// level as the eye comes down while the tile wears the same drape — so a
/// tile dressed as it was is told them again, in place.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Levels {
    /// The imagery level of the base layer's drape the tile wears; 0 for
    /// none.
    pub worn: u32,
    /// The level that layer asked for this step; 0 when it asked nothing.
    pub asked: u32,
    /// The tile's own level in its tree.
    pub tile: u32,
    /// How the mesh is drawn: 0 as itself, 1 held in a coarser tile's
    /// place, 2 standing in for finer ones (a fallback, or the backdrop).
    pub role: u32,
    /// The levels the terrain's level denied the base layer: how far the
    /// level the screen alone asks lies above the tile's terrain level plus
    /// the imagery cap ([`tuile_core::budget::DrapeChoice::capped`]).
    pub capped: u32,
}

impl Levels {
    /// The row the uniform carries, in the shader's order.
    fn row(self) -> [f32; 4] {
        [
            self.worn as f32,
            self.asked as f32,
            self.tile as f32,
            // One lane for two small numbers: the role in the low two
            // bits, the capped levels above them.
            (self.role.min(3) + 4 * self.capped.min(1 << 20)) as f32,
        ]
    }
}

/// One drape a tile is dressed with ([`PreparedTile::dress_fading_in`]):
/// the drape, the uv transform it is worn through, whether its sea is worn
/// with it (the budget's [`DrapeChoice::sea`](tuile_core::budget::DrapeChoice::sea)),
/// and — for a drape fading in over the ones before it, or out over them —
/// when the consumer first drew its fade, in the host's time, its scene's
/// weight and whether it landed late (laws S1, S3).
pub(crate) struct Worn<'a> {
    pub resource: ResourceId,
    pub drape: &'a PreparedDrape,
    pub uv: UvTransform,
    pub sea: bool,
    pub fading_since: Option<Micros>,
    /// It fades out (the picture of a mesh this tile took the ground of):
    /// its opacity is one minus the crossfade's weight.
    pub fading_out: bool,
    /// The scene's weight this step (`tuile_core::fade::driven`): 1 when
    /// the clock drives the fade.
    pub scene: f32,
    /// The ramp from `fading_since` caps the scene's weight: a picture
    /// that landed after it was asked, or any fade the clock drives.
    pub landed: bool,
}

/// One layer fading on a tile: its pass and slot, when the consumer first
/// drew its fade, whether it fades out, whether it landed late, which of
/// the tile's drapes it is, and its scene's weight.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Fading {
    pass: usize,
    slot: usize,
    since: Micros,
    out: bool,
    landed: bool,
    worn: usize,
    scene: f32,
}

impl Fading {
    /// Its weight at `fade`'s time (`tuile_core::fade::drawn`), and whether
    /// the ramp of a landing still holds it under the scene's.
    fn weight(&self, fade: Fade) -> (f32, bool) {
        let w =
            tuile_core::fade::drawn(self.scene, self.landed, fade.now, self.since, fade.duration);
        (w, w < self.scene)
    }
}

/// The imagery crossfade's clock for one frame: the host's time and the
/// fade's duration (`tuile_core::fade`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Fade {
    pub now: Micros,
    pub duration: Micros,
}

impl Fade {
    /// No fade: every weight 1.
    pub const NONE: Fade = Fade {
        now: Micros(0),
        duration: Micros(0),
    };
}

/// What of a drape's fade changes the dressing: when it was first drawn,
/// whether it fades out, whether it landed. Its scene's weight does not.
fn key(w: &Worn<'_>) -> Option<(Micros, bool, bool)> {
    w.fading_since.map(|s| (s, w.fading_out, w.landed))
}

/// GPU-resident tile, ready to draw.
pub struct PreparedTile {
    pub meshes: Vec<PreparedMesh>,
    /// The tile's point clouds, drawn beside its meshes with the same
    /// uniform ([`crate::TileRenderer::render`]). Their bytes are in
    /// [`Self::gpu_bytes`].
    pub points: Vec<crate::points::PreparedPoints>,
    /// The fields of gaussian splats hanging off those clouds, drawn after
    /// every pass of the ground. Their bytes are in [`Self::gpu_bytes`].
    pub splats: Vec<crate::splats::PreparedSplats>,
    pub tile_bg: wgpu::BindGroup,
    tile_buf: wgpu::Buffer,
    /// The tile's own rebasing origin (ECEF) and intrinsic transform, kept so
    /// the model matrix can be recomputed against a moving render origin.
    origin_ecef: DVec3,
    transform_local: Mat4,
    /// A sphere round every vertex the tile draws, in metres from
    /// `origin_ecef`, stitching allowed for: what the sun's map is fitted
    /// to ([`Self::bounding_sphere_from`]).
    bounds: (Vec3, f32),
    /// The tile's sides as its mesh states them, and where it is in the
    /// geographic quadtree by its own corners — `None` for content that is
    /// not a whole tile of it, which is then never stitched.
    pub(crate) edges: tuile_core::stitch::Edges,
    pub(crate) cell: Option<(u32, u64, u64)>,
    /// The box its meshes fill, ECEF, along the ways there: east, north, up.
    pub(crate) boxed: Option<tuile_core::math::Obb>,
    /// The meshes as they came, normals included: what a mesh that gains
    /// vertices on an edge is made again from — and what the drawn surface
    /// is answered from on the CPU, shared ([`Self::kept_meshes`]).
    source: Arc<[DecodedMesh]>,
    /// How the tile is stitched: see [`Self::restitch`].
    stitching: Stitching,
    /// Whether what the tile draws is ground no finer tile drawn is on:
    /// drawn whole with none within it, or cut to what they leave
    /// (`tuile_core::stitch::plan_cut`). An ancestor standing in is then the
    /// one surface there, and is drawn as such
    /// ([`crate::TileRenderer::render_fallback`]).
    pub(crate) alone: bool,
    /// The lattice point the uniform's model is placed against, and the
    /// render origin its remainder is for (`tuile_core::stitch::placed`).
    ///
    /// `Cell`s so a tile can bring itself up to date through a shared
    /// reference, at the moment it is about to be drawn, rather than being
    /// swept along with every other resident tile whether or not anyone will
    /// look at it. See [`Self::rebase`].
    rebased_to: std::cell::Cell<DVec3>,
    fine_for: std::cell::Cell<DVec3>,
    /// The opening the uniforms hold: see [`Self::open_under`].
    opened: std::cell::Cell<Option<Footprint>>,
    _textures: Vec<GpuImagery>,
    /// The imagery the content carries itself (a loader that drapes its own
    /// meshes, or a mesh a consumer dressed on the CPU): always worn, under
    /// whatever drapes the tile is dressed with.
    own: Vec<DrapedLayer>,
    /// What this tile wears — its own imagery, then its drapes — batched into
    /// the passes that bind them, held so the shared textures and their
    /// tables outlive the dressing.
    _imagery: Vec<ImageryPass>,
    /// What the tile is dressed with: each drape and the uv transform it is
    /// worn through. Empty while undressed.
    dressing: Vec<(ResourceId, [u64; 4])>,
    /// Which preparation of each of those drapes it wears
    /// ([`PreparedDrape::serial`]): a drape delivered again under the same
    /// resource — its imagery's new generation, a new form of the same
    /// pictures — is a new preparation, and its wearers are dressed in it
    /// at their next draw, the old textures bound until then.
    dressed_in: Vec<u64>,
    /// Which of those drapes fade in or out, and since when: what the
    /// imagery crossfade dressed it with ([`Self::dress_fading_in`]).
    fading_key: Vec<Option<(Micros, bool, bool)>>,
    /// The layers fading.
    fades: Vec<Fading>,
    /// The fade's time the weights were last written for.
    faded_at: Option<Fade>,
    /// The levels the tile was last told ([`Self::dress`]).
    levels: Levels,
    /// The tile's sea, when its source says where it is water
    /// (`DecodedTileContent::water`): its mask. `None` binds the land texel
    /// — or, for a tile whose source said nothing of water, the unmasked
    /// one, which the sea view tells apart.
    sea: Option<SeaTile>,
    /// Whether the source said anything of water at all.
    masked: bool,
    /// The sea texture the tile wears, and through which uv transform: the
    /// one derived for the drape it is dressed with (`PreparedDrape::sea`),
    /// so a tile wearing an ancestor's drape wears the same sea cut the
    /// same way. `None` while it wears none.
    sea_worn: Option<(Arc<SeaDerived>, UvTransform)>,
    /// The sea last derived over this tile, for a drape of its own
    /// (`PreparedDrape::derive_sea_at`), as long as that drape keeps it:
    /// what the tile lends a neighbour's derivation when it wears no sea
    /// itself — a tile standing by undrawn is never dressed, and its
    /// drape's sea would be lent to no one.
    sea_derived_over: std::cell::RefCell<std::sync::Weak<SeaDerived>>,
    /// Approximate GPU memory of this tile, bytes — **excluding draped
    /// imagery**, which is its drapes' own (see [`PreparedDrape`]).
    pub gpu_bytes: usize,
    /// The deepest imagery level of what the tile wears, if anything — the
    /// measure of how sharp its ground can look. A tile whose sharpest layer sits
    /// several levels above its own is a smear: one texel stretched over the
    /// whole surface. A recorder gates on the gap; a viewer tolerates it for
    /// the frames the drape needs to catch up.
    pub sharpest_imagery_level: Option<u32>,
    /// Which imagery set this tile is dressed with, when it is dressed at
    /// all: the newest [`source`](tuile_core::raster::ImageryLayer::source)
    /// among its layers. What a host reads to know how far a switch of
    /// imagery has crossed the screen.
    pub imagery_source: Option<u32>,
    /// Who the content credits, as it named itself
    /// ([`tuile_core::content::DecodedTileContent::copyright`]): what a host
    /// puts on screen while it draws this tile.
    pub copyright: Option<Arc<str>>,
}

/// A tile's stitching: what it was last told, the strips its band morphs
/// from, and how far it has, while what is drawn beside it is what that
/// plan was for.
#[derive(Default)]
struct Stitching {
    told: tuile_core::stitch::Stitch,
    was: tuile_core::stitch::Strips,
    morph: Option<Morph>,
}

/// What moves a band from the strips it had to the ones its new plan gives
/// it, when what is drawn beside it changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Driver {
    /// The camera moved and the traversal drew other tiles beside it, all of
    /// them already on the GPU: the eye's place ([`morphed`]).
    Camera,
    /// A tile beside it was waiting for its load and landed: the time since
    /// it did, over `seconds` ([`landed`]).
    Landing { seconds: f32 },
}

#[derive(Clone, Copy, Debug)]
struct Morph {
    /// The sides whose neighbourhood changed: the seams it morphs along.
    sides: [bool; 4],
    drive: Drive,
    /// The factor last written.
    written: f32,
}

#[derive(Clone, Copy, Debug)]
enum Drive {
    /// The eye's distance to the seams when the neighbourhood changed, and
    /// whether the neighbours became finer there.
    Camera { from: f64, finer: bool },
    /// When the neighbour landed, on the host's time
    /// (`ContentPump::set_time`), and over how long the band goes.
    Clock { since: Micros, seconds: f32 },
}

/// The eye's distance, in metres, to the nearest point a tile shares
/// along the `sides` of `plan` (its pins, in `f64` about its origin); to
/// its origin when it has none there.
fn seam_distance(
    origin: DVec3,
    plan: &tuile_core::stitch::Stitch,
    sides: [bool; 4],
    eye: DVec3,
) -> f64 {
    let local = eye - origin;
    (0..4)
        .filter(|side| sides[*side])
        .flat_map(|side| &plan.pins[side])
        .map(|pin| (local - Vec3::from(pin.local).as_dvec3()).length())
        .reduce(f64::min)
        .unwrap_or_else(|| local.length())
}

/// How far a band has morphed when the eye is `distance` from its seam, the
/// neighbourhood having changed at `from`: none there, all of it once the
/// eye has come twice as near (for finer neighbours) or gone twice as far
/// (for coarser ones), linear in the logarithm of the distance between, and
/// eased at both ends.
///
/// That is the screen-space error the traversal refines on, read at the
/// seam: a tile's error is its geometric error over its distance, so
/// `log2(from / distance)` is how far the error of the tiles met there has
/// grown since it crossed the threshold that changed them. Twice is the
/// scene's own number, not a tuning: the geometric error halves a level, so
/// the traversal that drew finer neighbours at `from` draws finer ones again
/// at half of it, when the band has just arrived. A camera that stops stops
/// the morph where it is; one that goes back runs it back through the same
/// values.
pub(crate) fn morphed(from: f64, finer: bool, distance: f64) -> f32 {
    let (from, distance) = (from.max(1.0e-3), distance.max(1.0e-3));
    let doublings = if finer {
        (from / distance).log2()
    } else {
        (distance / from).log2()
    };
    eased(doublings.clamp(0.0, 1.0) as f32)
}

/// How far a band has morphed `elapsed` seconds after its neighbour landed,
/// going over `seconds`: the one morph a clock drives, because nothing of
/// the scene moved — the tile was asked for and came late.
pub(crate) fn landed(elapsed: f32, seconds: f32) -> f32 {
    if seconds <= 0.0 {
        return 1.0;
    }
    eased((elapsed / seconds).clamp(0.0, 1.0))
}

/// The rows a tile's uniform carries for `strips`, its sides pinned as
/// `plan` has them: `Stitch::packed`'s, padded to [`STITCH_ROWS`]. Strips
/// with more knots than the rows hold are fitted to them
/// (`Strips::fitted`): a pinned side gives up knots of its band first, its
/// edge staying on its pins — the plan is never dropped for its size.
fn band_rows(
    strips: &tuile_core::stitch::Strips,
    plan: &tuile_core::stitch::Stitch,
) -> Vec<[f32; 4]> {
    const HEADER: usize = 10;
    let pinned = std::array::from_fn(|side| !plan.pins[side].is_empty());
    let mut rows = strips.fitted(STITCH_ROWS - HEADER, pinned).packed(plan);
    rows.resize(STITCH_ROWS, [0.0; 4]);
    rows
}

/// Eased at both ends: a band sets off and arrives without a jerk.
fn eased(m: f32) -> f32 {
    m * m * (3.0 - 2.0 * m)
}

impl PreparedTile {
    /// Lets go of the meshes as they came: a tile never stitched — a 3D
    /// Tiles tile, which is not ground — has no use for them, and the copy
    /// is not charged for it (`DecodedTileContent::cost_held`).
    pub(crate) fn forget_source(&mut self) {
        self.source = Vec::new().into();
        self.cell = None;
    }

    /// The meshes as they came, kept for the tile's stitches and charged
    /// with it (`mesh_bytes` in the pump), with the origin and the
    /// transform their positions are about: `None` for a tile that keeps no
    /// copy (not ground). Shared, never copied: what the drawn surface is
    /// answered from on the CPU (`tuile_core::surface::Surface::with_kept`)
    /// at no memory of its own.
    pub fn kept_meshes(&self) -> Option<(&Arc<[DecodedMesh]>, DVec3, Mat4)> {
        (!self.source.is_empty()).then_some((&self.source, self.origin_ecef, self.transform_local))
    }

    /// Whether the tile keeps the meshes as they came, for its stitches.
    pub(crate) fn keeps_source(&self) -> bool {
        !self.source.is_empty()
    }

    /// The tile's one mesh as it came, which a stitch may cut into the
    /// pieces it draws beside finer tiles (`tuile_core::stitch::plan_cut`):
    /// `None` for a tile of several meshes, or of none kept, drawn whole.
    pub(crate) fn cut_source(&self) -> Option<&DecodedMesh> {
        match &*self.source {
            [mesh] => Some(mesh),
            _ => None,
        }
    }

    /// Puts the tile on the line `plan` says it shares with its
    /// neighbours: the mesh split and pinned as it says, with buffers made
    /// again from the mesh as it came (`tuile_core::stitch::drawn_mesh`):
    /// the new ones first, the old let go after — the tile is drawable at
    /// every instant. A pinned side is where the plan says at once; the band
    /// behind it morphs, as `driver` says, from the strips it is drawn with
    /// now — part-way through an earlier morph, from where that one is, so
    /// nothing jumps — or is there at once (`None`).
    ///
    /// Returns whether anything changed.
    pub(crate) fn restitch(
        &mut self,
        gpu: &GpuContext,
        plan: &tuile_core::stitch::Stitch,
        eye: DVec3,
        driver: Option<Driver>,
        now: Micros,
    ) -> bool {
        use tuile_core::stitch::Strips;
        // More knots than the uniform holds: the band is fitted to its rows
        // (`band_rows`), never the plan dropped — the mesh is split and
        // pinned as the plan says whatever its band, so the edge its
        // neighbours are pinned to is the one drawn.
        if plan.packed().len() > STITCH_ROWS {
            tuile_core::metrics::metrics().stitch_overflows.inc();
        }
        let told = &self.stitching.told;
        if told.sides == plan.sides
            && told.inserts == plan.inserts
            && told.pins == plan.pins
            && told.cut == plan.cut
        {
            return false;
        }
        // A tile cut into the pieces that are its own to draw — finer tiles
        // drawn within it — is made again from them: the new buffers made
        // before the old are let go, in the frame the finer tiles are drawn.
        if told.inserts != plan.inserts || told.pins != plan.pins || told.cut != plan.cut {
            let lattice = self.rebased_to.get();
            let fine = fine_row(self.fine_for.get());
            let opened = self.opened.get();
            for (prepared, mesh) in self.meshes.iter_mut().zip(self.source.iter()) {
                // Cut: each piece placed by its own origin, made before the
                // pieces or the whole mesh it replaces are let go.
                let pieces: Vec<PieceDraw> = match &plan.cut {
                    Some(cut) if mesh.uvs.is_some() => {
                        tuile_core::stitch::drawn_cut(mesh, self.origin_ecef, cut)
                            .into_iter()
                            .map(|(at, piece)| {
                                let piece = piece_draw(
                                    gpu,
                                    &piece,
                                    at,
                                    self.transform_local,
                                    lattice,
                                    fine,
                                );
                                if opened.is_some() {
                                    piece.open_under(gpu, opened);
                                }
                                piece
                            })
                            .collect()
                    }
                    _ => Vec::new(),
                };
                let before: usize = prepared.pieces.iter().map(PieceDraw::bytes).sum();
                let after: usize = pieces.iter().map(PieceDraw::bytes).sum();
                self.gpu_bytes = self.gpu_bytes + after - before;
                let cut_into_pieces = plan.cut.is_some() && mesh.uvs.is_some();
                prepared.pieces = pieces;
                if cut_into_pieces {
                    // The whole mesh's buffers stay bound to nothing drawn.
                    prepared.index_count = 0;
                    continue;
                }
                let cut = tuile_core::stitch::drawn_mesh(mesh, self.origin_ecef, plan);
                if gpu.spares_buffers() {
                    // GL with staged writes: the cut mesh written over the
                    // buffers it had where it fits, and into buffers with
                    // room to spare where it does not — a seam that moves
                    // again finds them. The bytes counted are the buffers'.
                    let vertices = vertices_of(&cut);
                    let v: &[u8] = bytemuck::cast_slice(&vertices);
                    let i: &[u8] = bytemuck::cast_slice(&cut.indices);
                    if v.len() as u64 <= prepared.vertex_buf.size()
                        && i.len() as u64 <= prepared.index_buf.size()
                    {
                        gpu.write_buffer(&prepared.vertex_buf, 0, v);
                        gpu.write_buffer(&prepared.index_buf, 0, i);
                    } else {
                        let before =
                            (prepared.vertex_buf.size() + prepared.index_buf.size()) as usize;
                        prepared.vertex_buf =
                            spare_buffer(gpu, "tuile vertices", wgpu::BufferUsages::VERTEX, v);
                        prepared.index_buf =
                            spare_buffer(gpu, "tuile indices", wgpu::BufferUsages::INDEX, i);
                        self.gpu_bytes = self.gpu_bytes
                            + (prepared.vertex_buf.size() + prepared.index_buf.size()) as usize
                            - before;
                    }
                    prepared.index_count = cut.indices.len() as u32;
                    continue;
                }
                let (vertex_buf, index_buf, bytes) = mesh_buffers(gpu, &cut);
                self.gpu_bytes = self.gpu_bytes + bytes
                    - (prepared.vertex_buf.size() + prepared.index_buf.size()) as usize;
                prepared.index_count = cut.indices.len() as u32;
                prepared.vertex_buf = vertex_buf;
                prepared.index_buf = index_buf;
            }
        }
        // The strips the band is drawn with at this instant: the plan's it
        // had, or, part-way through a morph, the mix it shows.
        let shown = match self.stitching.morph {
            Some(morph) if morph.written < 1.0 => Strips::between(
                &self.stitching.was,
                &Strips::of(&self.stitching.told),
                morph.written.max(0.0),
            ),
            _ => Strips::of(&self.stitching.told),
        };
        let target = Strips::of(plan);
        let now_rows = band_rows(&target, plan);
        // Nothing to morph when the band is drawn as the plan has it (a side
        // newly pinned, or let go, is where it belongs at once), or when told
        // to be there at once.
        let was_rows = (driver.is_some() && shown != target).then(|| band_rows(&shown, plan));
        gpu.write_buffer(&self.tile_buf, STRIPS_AT, bytemuck::cast_slice(&now_rows));
        gpu.write_buffer(
            &self.tile_buf,
            STRIPS_AT + (STITCH_ROWS * 16) as u64,
            bytemuck::cast_slice(was_rows.as_ref().unwrap_or(&now_rows)),
        );
        self.stitching.morph = match (was_rows.is_some(), driver) {
            (true, Some(driver)) => {
                // Which seams moved, and which way: a side across which a
                // finer tile is drawn than was.
                let was = &self.stitching.told.across;
                let sides = std::array::from_fn(|side| plan.across[side] != was[side]);
                let finer = (0..4).any(|side| plan.across[side] > was[side]);
                let drive = match driver {
                    Driver::Camera => Drive::Camera {
                        from: seam_distance(self.origin_ecef, plan, sides, eye),
                        finer,
                    },
                    Driver::Landing { seconds } => Drive::Clock {
                        since: now,
                        seconds,
                    },
                };
                Some(Morph {
                    sides,
                    drive,
                    written: f32::NAN,
                })
            }
            _ => None,
        };
        self.stitching.was = shown;
        self.stitching.told = plan.clone();
        if self.stitching.morph.is_some() {
            self.morph(gpu, eye, now);
        } else {
            let any = f32::from(!plan.is_nothing());
            gpu.write_buffer(
                &self.tile_buf,
                STITCH_AT,
                bytemuck::cast_slice(&[1.0f32, any, 0.0, 0.0]),
            );
        }
        true
    }

    /// Puts the tile's band where its driver has it: the eye at `eye`
    /// ([`morphed`]) or the host's time at `now` ([`landed`]) — never the
    /// real clock, so that a slow frame leaves the band where the host's
    /// time has it. Returns whether the
    /// tile still morphs — a band the camera drives does for as long as its
    /// neighbourhood stays, one the clock drives until it has arrived — and
    /// whether the factor moved.
    pub(crate) fn morph(&mut self, gpu: &GpuContext, eye: DVec3, now: Micros) -> (bool, bool) {
        let Some(morph) = self.stitching.morph.as_mut() else {
            return (false, false);
        };
        let (m, goes_on) = match morph.drive {
            Drive::Camera { from, finer } => {
                let at = seam_distance(self.origin_ecef, &self.stitching.told, morph.sides, eye);
                (morphed(from, finer, at), true)
            }
            Drive::Clock { since, seconds } => {
                let elapsed = now.0.saturating_sub(since.0) as f64 / 1e6;
                let m = landed(elapsed as f32, seconds);
                (m, m < 1.0)
            }
        };
        let moved = m.to_bits() != morph.written.to_bits();
        if moved {
            morph.written = m;
            let any = f32::from(!self.stitching.told.is_nothing() || m < 1.0);
            gpu.write_buffer(
                &self.tile_buf,
                STITCH_AT,
                bytemuck::cast_slice(&[m, any, 0.0, 0.0]),
            );
        }
        if !goes_on {
            self.stitching.morph = None;
        }
        (goes_on, moved)
    }

    /// How far the tile's band has morphed to the strips it was last given,
    /// from 0 (where it was) to 1 (arrived): `None` when it took them at
    /// once.
    pub fn morph_factor(&self) -> Option<f32> {
        self.stitching.morph.map(|m| m.written)
    }

    /// How the tile is stitched: the plan it was last given.
    pub fn stitch(&self) -> &tuile_core::stitch::Stitch {
        &self.stitching.told
    }

    /// The tile's meshes as they are uploaded, about [`Self::origin_ecef`]:
    /// split and pinned as its plan says, with the normals they are lit by —
    /// what its vertex stage is handed, before its band moves anything
    /// (`tuile_core::stitch::drawn_mesh`). Empty for a tile that keeps no
    /// copy of its meshes (not ground).
    pub fn uploaded_meshes(&self) -> Vec<DecodedMesh> {
        self.source
            .iter()
            .map(|mesh| {
                tuile_core::stitch::drawn_mesh(mesh, self.origin_ecef, &self.stitching.told)
            })
            .collect()
    }

    /// What the tile is dressed with: each drape it wears and the bits of the
    /// uv transform it is worn through.
    pub fn dressing(&self) -> &[(ResourceId, [u64; 4])] {
        &self.dressing
    }

    /// Whether the tile wears `drape`.
    pub fn wears(&self, drape: ResourceId) -> bool {
        self.dressing.iter().any(|(r, _)| *r == drape)
    }

    /// Where the tile stands: the origin its vertices are relative to, in
    /// ECEF metres.
    pub fn origin_ecef(&self) -> DVec3 {
        self.origin_ecef
    }

    /// Puts every field of gaussian splats this tile holds in order for an
    /// eye at `eye_ecef`, and says whether any of them was reordered.
    ///
    /// A field is blended, so it is drawn back to front or it is drawn
    /// wrong; and a field is not drawn at all until this has been called
    /// once for it, because the one order that is certainly wrong over a
    /// globe is the order the source happened to write.
    ///
    /// Each field decides for itself whether the eye has moved far enough
    /// to matter ([`tuile_core::splat_order::order_still_holds`]), so
    /// calling this every frame costs a comparison a field on the frames
    /// where nothing moved.
    pub fn reorder_splats(&mut self, queue: &wgpu::Queue, eye_ecef: DVec3) -> bool {
        if self.splats.is_empty() {
            return false;
        }
        // Into the frame the means are in: about the tile's origin, and
        // before the residual transform the renderer applies.
        let about = eye_ecef - self.origin_ecef;
        let eye = self
            .transform_local
            .inverse()
            .transform_point3(about.as_vec3());
        let mut reordered = false;
        for field in &mut self.splats {
            reordered |= field.reorder(queue, eye);
        }
        reordered
    }

    /// Whether the tile's own mask says there is water on it: a sea stated
    /// is drawn there.
    pub fn has_water(&self) -> bool {
        self.sea.is_some()
    }

    /// Whether its source said where the water is at all. A tile without a
    /// mask draws no sea, wherever it lies.
    pub fn has_water_mask(&self) -> bool {
        self.masked
    }

    /// A sphere round everything the tile draws — its centre from `from`
    /// (ECEF) and its radius, metres — with room for what stitching moves
    /// its edges by. What the sun's map is fitted to
    /// ([`crate::TileRenderer::set_shadows`]).
    pub fn bounding_sphere_from(&self, from: DVec3) -> (DVec3, f64) {
        let (centre, radius) = self.bounds;
        (
            self.origin_ecef - from + centre.as_dvec3(),
            f64::from(radius),
        )
    }

    /// The levels the tile was last told ([`Self::dress`]).
    pub fn levels(&self) -> Levels {
        self.levels
    }

    /// Dresses the tile with `drapes`, each worn through its uv transform:
    /// the layers of each, placed in this tile's uv square, in stacking
    /// order, and tells it `levels`. Nothing is uploaded — the drapes'
    /// textures are bound — and a tile already dressed so is left as it
    /// is, its levels rewritten in place when they moved. The sea a drape
    /// has derived is worn with it.
    pub fn dress(
        &mut self,
        gpu: &GpuContext,
        drapes: &[(ResourceId, &PreparedDrape, UvTransform)],
        levels: Levels,
    ) {
        self.dress_in(gpu, drapes, levels, true);
        gpu.flush_uploads();
    }

    /// [`Self::dress`], its writes left in the frame's uploads, the drapes'
    /// seas worn or not.
    pub(crate) fn dress_in(
        &mut self,
        gpu: &GpuContext,
        drapes: &[(ResourceId, &PreparedDrape, UvTransform)],
        levels: Levels,
        seas: bool,
    ) {
        let worn: Vec<Worn<'_>> = drapes
            .iter()
            .map(|(r, d, uv)| Worn {
                resource: *r,
                drape: d,
                uv: *uv,
                sea: seas,
                fading_since: None,
                fading_out: false,
                scene: 1.0,
                landed: false,
            })
            .collect();
        self.dress_fading_in(gpu, &worn, Fade::NONE, levels);
    }

    /// Dresses the tile with `drapes` as [`Self::dress`] does, some of them
    /// fading in over what is under them: a drape with a `fading_since` is
    /// mixed over the layers before it by the crossfade's weight at `fade`'s
    /// time (`tuile_core::fade`), on this one surface. Its writes are left
    /// in the frame's uploads; [`Self::fade_to`] moves the weights on.
    pub(crate) fn dress_fading_in(
        &mut self,
        gpu: &GpuContext,
        drapes: &[Worn<'_>],
        fade: Fade,
        levels: Levels,
    ) {
        // Read in place: the same dressing, most frames, allocates nothing.
        let unchanged = drapes.len() == self.dressing.len()
            && drapes.len() == self.dressed_in.len()
            && drapes.len() == self.fading_key.len()
            && drapes.iter().enumerate().all(|(i, w)| {
                self.dressing[i] == (w.resource, uv_bits(w.uv))
                    && self.dressed_in[i] == w.drape.serial
                    && self.fading_key[i] == key(w)
            });
        // The sea worn is the lowest layer's drape's, when it is worn with
        // it and derived: the base imagery is the picture of the water. A
        // sea derived since the last dressing is a new dressing.
        let worn: Option<(Arc<SeaDerived>, UvTransform)> = self.sea.as_ref().and_then(|_| {
            drapes
                .iter()
                .filter(|w| w.sea)
                .filter_map(|w| w.drape.sea().map(|s| (w.drape.layer, s, w.uv)))
                .min_by_key(|(layer, _, _)| *layer)
                .map(|(_, s, uv)| (s, uv))
        });
        let same_sea = match (&worn, &self.sea_worn) {
            (None, None) => true,
            (Some((a, _)), Some((b, _))) => Arc::ptr_eq(a, b),
            _ => false,
        };
        if unchanged && same_sea && !self._imagery.is_empty() {
            // The same dressing: the scene's weights move with the step.
            for f in &mut self.fades {
                let scene = drapes[f.worn].scene;
                if f.scene != scene {
                    f.scene = scene;
                    self.faded_at = None;
                }
            }
            if levels != self.levels {
                self.levels = levels;
                let row = levels.row();
                for buf in self.meshes.iter().flat_map(|m| &m._material_bufs) {
                    gpu.write_buffer(buf, LEVELS_AT, bytemuck::cast_slice(&row));
                }
            }
            return;
        }
        self.levels = levels;
        let mut layers: Vec<(Placement, &Arc<GpuImagery>, ImageryCoord, u32)> = self
            .own
            .iter()
            .map(|l| (l.placement, &l.texture, l.coord, l.source))
            .collect();
        // Each layer's fade, by its place in `layers`: none for what the
        // tile owns.
        let mut since: Vec<Option<(usize, &Worn<'_>)>> = vec![None; layers.len()];
        for (i, w) in drapes.iter().enumerate() {
            for l in &w.drape.layers {
                let placed = if w.uv == UvTransform::IDENTITY {
                    Some(l.placement)
                } else {
                    l.placement.through(w.uv)
                };
                if let Some(p) = placed {
                    layers.push((p, &l.texture, l.coord, l.source));
                    since.push(w.fading_since.map(|_| (i, w)));
                }
            }
        }
        self.sharpest_imagery_level = layers.iter().map(|(_, _, c, _)| c.level).max();
        self.imagery_source = layers.iter().map(|(_, _, _, s)| *s).max();
        let passes = passes(gpu, &layers);
        let slots = (gpu.imagery_slots as usize).max(1);
        self.fades = since
            .iter()
            .enumerate()
            .filter_map(|(k, s)| {
                let (i, w) = (*s)?;
                Some(Fading {
                    pass: k / slots,
                    slot: k % slots,
                    since: w.fading_since?,
                    out: w.fading_out,
                    landed: w.landed,
                    worn: i,
                    scene: w.scene,
                })
            })
            .filter(|f| f.pass < passes.len())
            .collect();
        // What the ground binds as the sea: the drape's derived texture
        // through the drape's transform; and, while no drape's sea is worn
        // — bare, or under a drape whose tile is not held to lend its mask
        // — the sea of the mask alone, so that water far out is never left
        // to the raster, whatever the imagery there is.
        let mut charged = 0;
        let (sea, place, derived) = match (&self.sea, &worn) {
            (None, _) if self.masked => (&gpu.land_view, UvTransform::IDENTITY, false),
            (None, _) => (&gpu.unmasked_view, UvTransform::IDENTITY, false),
            (Some(_), Some((derived, uv))) => (&derived.view, *uv, true),
            (Some(mask), None) => {
                let (view, bytes, derived) = mask.alone(gpu);
                charged = bytes;
                // Said on the console: a tile that wears a drape fit to
                // carry a sea, yet binds the sea of its mask alone — no
                // colour, open water everywhere — is the dark square seen
                // in the middle of the sea, when it lasts.
                if !drapes.is_empty() {
                    let worn: Vec<String> = drapes
                        .iter()
                        .map(|w| {
                            format!(
                                "{:?} sea flag {} derived {}",
                                w.resource,
                                w.sea,
                                w.drape.sea().is_some()
                            )
                        })
                        .collect();
                    tracing::debug!(
                        ?worn,
                        "SEA OF THE MASK ALONE under a drape: no drape's sea is worn"
                    );
                }
                (view, UvTransform::IDENTITY, derived)
            }
        };
        if self.sea_worn.is_none() && worn.is_some() && self.sea.is_some() {
            if let Some(w) = drapes
                .iter()
                .filter(|w| w.sea)
                .min_by_key(|w| w.drape.layer)
            {
                tracing::debug!(drape = ?w.resource, "sea worn: the drape's sea, derived");
            }
        }
        self.gpu_bytes += charged;
        for (prepared, mesh) in self.meshes.iter_mut().zip(self.source.iter()) {
            let (bgs, bufs) = materials(
                gpu,
                mesh,
                &self._textures,
                &passes,
                levels,
                SeaWorn {
                    view: sea,
                    place,
                    derived,
                },
            );
            prepared.material_bgs = bgs;
            prepared._material_bufs = bufs;
        }
        self._imagery = passes;
        self.dressing = drapes.iter().map(|w| (w.resource, uv_bits(w.uv))).collect();
        self.dressed_in = drapes.iter().map(|w| w.drape.serial).collect();
        self.fading_key = drapes.iter().map(key).collect();
        self.sea_worn = worn;
        self.faded_at = None;
        self.fade_to(gpu, fade);
    }

    /// Moves the weights of the drapes fading on to `fade`'s time: each is
    /// [`tuile_core::fade::drawn`] — its scene's weight, capped for a
    /// landing by the ramp from when its fade was first drawn — one minus
    /// it for a drape fading out, written into its pass's table, on the GPU
    /// for the next draw. Returns whether a landing's ramp is still under
    /// way — the tile changes with the time alone. A blend the scene holds
    /// does not: it moves with the camera. A tile with nothing fading, or
    /// already told this time, writes nothing.
    pub(crate) fn fade_to(&mut self, gpu: &GpuContext, fade: Fade) -> bool {
        if self.fades.is_empty() {
            return false;
        }
        let fading = self.fades.iter().any(|f| f.weight(fade).1);
        if self.faded_at == Some(fade) {
            return fading;
        }
        self.faded_at = Some(fade);
        let slots = gpu.imagery_slots;
        let at = 2 * u64::from(slots) * 16;
        for (index, pass) in self._imagery.iter().enumerate() {
            let mut opacities = vec![1.0f32; slots as usize];
            let mut any = false;
            for f in self.fades.iter().filter(|f| f.pass == index) {
                let (w, _) = f.weight(fade);
                opacities[f.slot] = if f.out { 1.0 - w } else { w };
                any = true;
            }
            if any {
                let table = raster::opacity_table(opacities, slots);
                gpu.write_buffer(&pass.table, at, bytemuck::cast_slice(&table));
            }
        }
        fading
    }

    /// Whether a drape is fading in on this tile, as last told
    /// (by the pump's resolve, every frame).
    pub fn fading(&self) -> bool {
        !self.fades.is_empty()
    }

    /// Takes every drape off: the tile shows its base colour (and the
    /// textures it owns) until it is dressed again. What an evicted drape's
    /// wearers are left in, so its textures are let go of with it.
    pub fn undress(&mut self, gpu: &GpuContext) {
        self.undress_in(gpu);
        gpu.flush_uploads();
    }

    /// [`Self::undress`], its writes left in the frame's uploads.
    pub(crate) fn undress_in(&mut self, gpu: &GpuContext) {
        if self.dressing.is_empty() {
            return;
        }
        self.dress_in(gpu, &[], Levels::default(), false);
        self.dressing.clear();
        self.dressed_in.clear();
        self.fading_key.clear();
    }

    /// Whether any mesh here carries more layers than one draw could bind.
    ///
    /// Asked before switching pipelines rather than discovered mesh by mesh: a
    /// scene where nothing needs a second pass must not pay for a pipeline
    /// switch, and most scenes are that scene.
    pub fn needs_more_passes(&self) -> bool {
        self.meshes.iter().any(|m| m.material_bgs.len() > 1)
    }

    /// The triangles and the draw calls the tile submits in one frame's
    /// ground pass ([`crate::TileRenderer::render`]): each mesh's indices
    /// over three, once for every imagery pass the mesh is drawn in, and a
    /// cut tile's pieces in place of the mesh they were cut from.
    ///
    /// The count the engine publishes
    /// ([`tuile_core::metrics::Metrics::drawn_triangles_by_level`]), and the
    /// one thing a tile's own level does not say: a source that declares
    /// four times the steps along a side (`tuile_core::tile_steps`) is still
    /// one tile and four times this.
    pub fn geometry_drawn(&self) -> (u64, u64) {
        let mut triangles = 0u64;
        let mut draws = 0u64;
        for mesh in &self.meshes {
            // Never nought: a mesh with no imagery still has the one pass
            // that carries its base colour.
            let passes = mesh.material_bgs.len().max(1) as u64;
            let counts: Vec<u32> = if mesh.pieces.is_empty() {
                vec![mesh.index_count]
            } else {
                mesh.pieces.iter().map(|p| p.index_count).collect()
            };
            draws += passes * counts.len() as u64;
            triangles += passes * counts.iter().map(|c| u64::from(*c) / 3).sum::<u64>();
        }
        (triangles, draws)
    }

    /// The sea texture the tile wears, once it is dressed with a drape
    /// whose sea the device has derived (`PreparedDrape::derive_sea`):
    /// colour display bytes, alpha the depth ladder (`tuile_sea::derive_wgsl`).
    /// `None` undressed, under a drape with no sea yet, on a tile that is
    /// all land, and on a device that cannot compute.
    pub fn sea_texture(&self) -> Option<&wgpu::Texture> {
        self.sea_worn.as_ref().map(|(s, _)| &s.texture)
    }

    /// What the tile lends a neighbour's derivation: the sea it wears, cut
    /// the way it wears it, or else the sea last derived over it for a
    /// drape of its own, whole, while that drape keeps it.
    pub(crate) fn sea_lent(&self) -> Option<(Arc<SeaDerived>, UvTransform)> {
        self.sea_worn.clone().or_else(|| {
            self.sea_derived_over
                .borrow()
                .upgrade()
                .map(|s| (s, UvTransform::IDENTITY))
        })
    }

    /// Places the tile against a new render origin and rewrites the tile
    /// uniform — the second half of the anti-jitter protocol for a MOVING
    /// camera: keep the render origin near the eye so the f32 the GPU sees
    /// stays small (sub-meter precise), even at planetary ECEF scale.
    pub fn rebase(&self, queue: &wgpu::Queue, render_origin: DVec3) {
        let (model, fine) = self.rebased(render_origin);
        if let Some(model) = model {
            queue.write_buffer(&self.tile_buf, 0, bytemuck::cast_slice(&model));
        }
        if let Some(fine) = fine {
            queue.write_buffer(&self.tile_buf, FINE_AT, bytemuck::cast_slice(&fine));
        }
        for piece in self.meshes.iter().flat_map(|m| &m.pieces) {
            if model.is_some() {
                let model = piece.model(self.transform_local, self.rebased_to.get());
                queue.write_buffer(&piece.tile_buf, 0, bytemuck::cast_slice(&model));
            }
            if let Some(fine) = fine {
                queue.write_buffer(&piece.tile_buf, FINE_AT, bytemuck::cast_slice(&fine));
            }
        }
    }

    /// [`Self::rebase`], its writes left in the frame's uploads.
    pub(crate) fn rebase_in(&self, gpu: &GpuContext, render_origin: DVec3) {
        let (model, fine) = self.rebased(render_origin);
        if let Some(model) = model {
            gpu.write_buffer(&self.tile_buf, 0, bytemuck::cast_slice(&model));
        }
        if let Some(fine) = fine {
            gpu.write_buffer(&self.tile_buf, FINE_AT, bytemuck::cast_slice(&fine));
        }
        for piece in self.meshes.iter().flat_map(|m| &m.pieces) {
            if model.is_some() {
                let model = piece.model(self.transform_local, self.rebased_to.get());
                gpu.write_buffer(&piece.tile_buf, 0, bytemuck::cast_slice(&model));
            }
            if let Some(fine) = fine {
                gpu.write_buffer(&piece.tile_buf, FINE_AT, bytemuck::cast_slice(&fine));
            }
        }
    }

    /// Cuts the tile where a surface is drawn in its place: ground inside
    /// `footprint` is not drawn. `None` closes it. What the ground's height
    /// is asked for is untouched. The renderer is told with
    /// [`crate::TileRenderer::set_ground_cut`].
    pub fn open_under(&self, gpu: &GpuContext, footprint: Option<Footprint>) {
        if self.opened.replace(footprint) == footprint {
            return;
        }
        let rows = opening_rows(footprint, self.origin_ecef);
        gpu.write_buffer(&self.tile_buf, OPENING_AT, bytemuck::cast_slice(&rows));
        for piece in self.meshes.iter().flat_map(|m| &m.pieces) {
            piece.open_under(gpu, footprint);
        }
    }

    /// The model against the lattice point of `render_origin`, when it is
    /// another than the uniform holds, and the remainder from that point to
    /// `render_origin`, when that moved.
    ///
    /// Exactly, every frame: two tiles drawn side by side are placed against
    /// the same origin, so a point they share is drawn to the same bits by
    /// both (`tuile_core::stitch`). A tile placed a metre stale against its
    /// neighbour is a metre-wide seam.
    fn rebased(&self, render_origin: DVec3) -> (Option<[f32; 16]>, Option<[f32; 4]>) {
        let lattice = tuile_core::stitch::on_lattice(render_origin);
        let model = (lattice != self.rebased_to.get()).then(|| {
            self.rebased_to.set(lattice);
            tuile_core::geo::rebased_model(self.origin_ecef, self.transform_local, lattice)
                .to_cols_array()
        });
        let fine = (render_origin != self.fine_for.get()).then(|| {
            self.fine_for.set(render_origin);
            fine_row(render_origin)
        });
        (model, fine)
    }
}

/// Uploads a decoded tile. `render_origin` is the f64 world point the view
/// matrix is relative to: the tile's model matrix is the (f32) translation
/// from its own rebasing origin to that render origin — the second half of
/// the anti-jitter protocol.
pub fn prepare(
    gpu: &GpuContext,
    content: &DecodedTileContent,
    render_origin: DVec3,
) -> PreparedTile {
    let tile = prepare_in(gpu, content, render_origin);
    gpu.flush_uploads();
    tile
}

/// [`prepare`], its writes left in the frame's uploads.
pub(crate) fn prepare_in(
    gpu: &GpuContext,
    content: &DecodedTileContent,
    render_origin: DVec3,
) -> PreparedTile {
    let lattice = tuile_core::stitch::on_lattice(render_origin);
    let model =
        tuile_core::geo::rebased_model(content.local_origin_ecef, content.transform_local, lattice);

    // The model and the remainder, and no stitching: zeros say a tile has
    // none. Only those are written; the device gives a new buffer's every
    // other byte as zero, and the eight kilobytes of strips cost no copy.
    crate::ops::OpCounters::add(&gpu.ops.buffers_created, 1);
    crate::ops::OpCounters::add(&gpu.ops.bind_groups_created, 1);
    let tile_buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("tuile tile uniform"),
        size: TILE_UNIFORM_BYTES as u64,
        // COPY_DST so the model can be rewritten on rebase (moving camera).
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    gpu.write_buffer(&tile_buf, 0, bytemuck::cast_slice(&model.to_cols_array()));
    gpu.write_buffer(
        &tile_buf,
        FINE_AT,
        bytemuck::cast_slice(&fine_row(render_origin)),
    );
    let tile_bg = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("tuile tile"),
        layout: &gpu.tile_bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: tile_buf.as_entire_binding(),
        }],
    });

    // Textures the tile owns, uploaded for it alone.
    let textures: Vec<GpuImagery> = content
        .textures
        .iter()
        .map(|t| upload_texture_in(gpu, t))
        .collect();
    let mut gpu_bytes: usize = textures.iter().map(|t| t.bytes).sum();

    // The imagery the content carries itself, uploaded once per imagery
    // tile however many tiles name it. Most content carries none: it is
    // drawn undressed — one pass, the base colour, every slot masked out —
    // and the drapes it wears are bound when it is drawn (`dress`).
    let own: Vec<DrapedLayer> = content
        .imagery
        .iter()
        .filter(|l| l.is_visible())
        .map(|l| DrapedLayer {
            placement: l.placement(),
            texture: gpu.shared_imagery(l.source, l.coord, || upload_texture_in(gpu, &l.texture)),
            coord: l.coord,
            source: l.source,
            charge: (0, 0),
        })
        .collect();
    let worn: Vec<(Placement, &Arc<GpuImagery>, ImageryCoord, u32)> = own
        .iter()
        .map(|l| (l.placement, &l.texture, l.coord, l.source))
        .collect();
    let passes = passes(gpu, &worn);
    let sharpest_imagery_level = own.iter().map(|l| l.coord.level).max();
    // The imagery generation the tile shows, read off its source tiles: a
    // substitute's tiles carry their own lane's generation, and the floor
    // under them — the source's — says which source picture this is.
    let imagery_source = own
        .iter()
        .filter(|l| l.source & tuile_core::raster::SUBSTITUTE_SOURCE == 0)
        .map(|l| l.source)
        .max();
    drop(worn);

    // Each mesh with its normals, made where it has none: what is uploaded,
    // and what a mesh that gains vertices is made again from. A tile of the
    // ground is lit smooth, by the rule every renderer lights the ground by
    // (`tuile_core::smoothing`); any other mesh by its faces.
    let as_it_came = tuile_core::stitch::Edges::of(content);
    let cell = as_it_came.cell();
    let origin = content.local_origin_ecef;
    let source: Vec<DecodedMesh> = content
        .meshes
        .iter()
        .map(|mesh| {
            let mut mesh = mesh.clone();
            if mesh.normals.is_none() {
                mesh.normals = Some(match cell {
                    Some(_) => tuile_core::smoothing::vertex_normals(&mesh, origin),
                    None => compute_normals(&mesh.positions, &mesh.indices),
                });
            }
            mesh
        })
        .collect();
    // The sides with the normals the tile is lit by: what a point it shares
    // with a neighbour is lit by (`tuile_core::stitch::Pin::normal`).
    let edges = if content.meshes.iter().any(|m| m.normals.is_none()) {
        tuile_core::stitch::Edges::of_meshes(origin, content.transform_local, &source)
    } else {
        as_it_came
    };
    let sea = content
        .water
        .as_ref()
        .and_then(|mask| SeaTile::new(gpu, mask, tile_metres(&edges, &source), &mut gpu_bytes));
    // Undressed, the tile wears the sea of its mask alone.
    let mut charged = 0;
    let (bound, derived) = match sea.as_ref() {
        Some(s) => {
            let (view, bytes, derived) = s.alone(gpu);
            charged = bytes;
            (view, derived)
        }
        None if content.water.is_some() => (&gpu.land_view, false),
        None => (&gpu.unmasked_view, false),
    };
    let meshes = source
        .iter()
        .map(|m| prepare_mesh(gpu, m, &textures, &passes, bound, derived, &mut gpu_bytes))
        .collect::<Vec<_>>();
    gpu_bytes += charged;
    let points: Vec<crate::points::PreparedPoints> =
        crate::splats::drawn_as_points(&content.points)
            .map(|p| crate::points::prepare_points(gpu, p))
            .collect();
    gpu_bytes += points.iter().map(|p| p.bytes).sum::<usize>();
    let splats: Vec<crate::splats::PreparedSplats> = content
        .points
        .iter()
        .filter_map(|p| crate::splats::prepare_splats(gpu, p))
        .collect();
    gpu_bytes += splats.iter().map(|s| s.bytes).sum::<usize>();
    let bounds = bounding_sphere(
        content.transform_local,
        &source,
        tile_metres(&edges, &source),
    );

    PreparedTile {
        bounds,
        sharpest_imagery_level,
        imagery_source,
        copyright: content.copyright.clone(),
        meshes,
        points,
        splats,
        tile_bg,
        tile_buf,
        edges,
        cell,
        boxed: bounds_of(origin, content.transform_local, &source),
        source: source.into(),
        alone: false,
        stitching: Stitching::default(),
        origin_ecef: content.local_origin_ecef,
        transform_local: content.transform_local,
        // Built against this origin just above, so it starts up to date — a
        // fresh tile that claimed otherwise would be rewritten on its first
        // frame for nothing.
        rebased_to: std::cell::Cell::new(lattice),
        fine_for: std::cell::Cell::new(render_origin),
        opened: std::cell::Cell::new(None),
        _textures: textures,
        own,
        _imagery: passes,
        dressing: Vec::new(),
        dressed_in: Vec::new(),
        fading_key: Vec::new(),
        fades: Vec::new(),
        faded_at: None,
        levels: Levels::default(),
        sea,
        masked: content.water.is_some(),
        sea_worn: None,
        sea_derived_over: std::cell::RefCell::new(std::sync::Weak::new()),
        gpu_bytes,
    }
}

/// The box `meshes` fill, along the east, north and up of `origin`.
fn bounds_of(
    origin: DVec3,
    transform: Mat4,
    meshes: &[DecodedMesh],
) -> Option<tuile_core::math::Obb> {
    let up = origin.try_normalize()?;
    let east = DVec3::Z.cross(up).try_normalize().unwrap_or(DVec3::X);
    let ways = glam::DMat3::from_cols(east, up.cross(east), up);
    let there = ways.transpose() * glam::Mat3::from_mat4(transform).as_dmat3();
    let moved = ways.transpose() * transform.w_axis.truncate().as_dvec3();
    // What the asset declared, where every mesh declared something, and the
    // vertices otherwise.
    //
    // Eight corners a mesh instead of every vertex: a tile of a hundred
    // thousand vertices is bounded by reading none of them. All or nothing,
    // because a union over the meshes that declared a volume does not cover
    // the ones that did not -- and a box that does not cover its geometry is
    // geometry culled while it is on screen.
    let declared: Option<Vec<[f32; 3]>> = meshes
        .iter()
        .map(|m| m.bound.map(|b| b.corners()))
        .collect::<Option<Vec<_>>>()
        .filter(|all| !all.is_empty())
        .map(|all| all.into_iter().flatten().collect());
    let widen = |held: Option<(DVec3, DVec3)>, p: [f32; 3]| {
        let p = there * glam::Vec3::from(p).as_dvec3() + moved;
        Some(held.map_or((p, p), |(low, high)| (low.min(p), high.max(p))))
    };
    let (low, high) = match declared {
        Some(corners) => corners.into_iter().fold(None, widen),
        None => meshes
            .iter()
            .flat_map(|m| m.positions.iter().copied())
            .fold(None, widen),
    }?;
    let half = (high - low) / 2.0;
    Some(tuile_core::math::Obb {
        center: origin + ways * ((low + high) / 2.0),
        half_axes: ways * glam::DMat3::from_diagonal(half),
    })
}

/// A tile's water mask as a texture ([`tuile_sea::gpu::mask_texture`]):
/// one channel where the device derives the sea texture from it; where it
/// cannot, RGBA with the coverage in alpha and no colour, which the ground
/// binds as the sea texture and reads as a depth. Returns the view, the
/// side and the bytes.
fn sea_texture(
    gpu: &GpuContext,
    mask: &tuile_core::ground::WaterMask,
) -> (wgpu::TextureView, u32, usize) {
    let (_, view, side, bytes) =
        tuile_sea::gpu::mask_texture(&gpu.device, &gpu.queue, mask, gpu.sea_derive.is_some());
    (view, side, bytes)
}

/// The remainder every tile adds after its model, as the uniform holds it:
/// from the lattice point of `render_origin` to it; and in `w`, that
/// lattice point modulo [`GROUND_PERIOD_M`] (`ground_anchor`), what the
/// shader adds to a tile's model to place a fragment on the ground itself.
fn fine_row(render_origin: DVec3) -> [f32; 4] {
    let (_, fine) = tuile_core::stitch::placed(DVec3::ZERO, render_origin);
    let anchor = ground_anchor(tuile_core::stitch::on_lattice(render_origin));
    [fine.x, fine.y, fine.z, f32::from_bits(anchor)]
}

/// The period, metres, of a place on the ground as the shader knows it
/// (`fixed` in `shader.wgsl`): whatever is drawn from it (a grain) repeats
/// no more often.
pub(crate) const GROUND_PERIOD_M: f64 = 4096.0;

/// A lattice point modulo [`GROUND_PERIOD_M`], in lattice steps, ten bits
/// an axis: x, y, z from the lowest bits up.
fn ground_anchor(lattice: DVec3) -> u32 {
    let steps = (GROUND_PERIOD_M / tuile_core::stitch::LATTICE) as i64;
    let axis = |v: f64| ((v / tuile_core::stitch::LATTICE).round() as i64).rem_euclid(steps) as u32;
    axis(lattice.x) | (axis(lattice.y) << 10) | (axis(lattice.z) << 20)
}

/// One imagery tile of a drape on the GPU: where it sits in its tile, and
/// the shared texture.
pub(crate) struct DrapedLayer {
    pub(crate) placement: Placement,
    pub(crate) texture: Arc<GpuImagery>,
    pub(crate) coord: ImageryCoord,
    pub(crate) source: u32,
    /// What the drape is charged for it as uploaded, and once compressed
    /// in place (CB9): its share of the tile, zero for the shared floor.
    pub(crate) charge: (u64, u64),
}

/// A drape on the GPU: its imagery tiles' textures, shared with every other
/// drape that names them, and where each sits in its tile.
pub struct PreparedDrape {
    /// The layer it is of.
    pub layer: LayerId,
    /// The budget's imagery level.
    pub level: u32,
    pub(crate) layers: Vec<DrapedLayer>,
    /// What it is charged: the budget's estimate of its textures, the shared
    /// floor excepted — what [`DrapeContent::cost`] says.
    pub gpu_bytes: u64,
    /// This preparation, among every drape this process prepared: what tells
    /// a wearer that the drape under a resource it wears is a new one.
    pub(crate) serial: u64,
    /// The sea derived from this drape's imagery and the water mask of the
    /// tile it is of (`tuile_sea::derive_wgsl`), once [`Self::derive_sea`]
    /// has run: `None` inside for a tile that is all land, or a device that
    /// cannot derive. Empty until then; derived again when a neighbour it
    /// lacked arrives (`sea_lacking`).
    ///
    /// The sea is the drape's rather than its wearer's because the picture
    /// decides the waterline and the depth the water's colour says, and
    /// one imagery source changes picture between its levels — a coarser
    /// mosaic, darker, reads deeper. A tile standing in for finer ones in
    /// an ancestor's drape wears that drape's sea through the same uv
    /// transform, so the sea is cut where the picture is cut and nowhere
    /// else.
    sea: std::cell::RefCell<Option<Option<Arc<SeaDerived>>>>,
    /// Which of the four neighbours, west, east, north, south, were not
    /// there to lend their mask when the sea was derived, or had no sea
    /// derived yet to lend its colour: a bit a side.
    sea_lacking: std::cell::Cell<u8>,
    /// How many times the sea was derived again for having been blind
    /// over much of its tile ([`Self::sea_blind`]): once at most.
    sea_healed: std::cell::Cell<u8>,
    /// The side the sea was last derived at, texels: what deriving it again
    /// for a neighbour it lacked keeps, so its bytes do not move.
    sea_side: std::cell::Cell<u32>,
}

/// The four neighbours of a terrain tile that lend their masks to the
/// derivation of its sea, west, east, north, south: the neighbour at the
/// tile's own level, or its parent's quadrant standing in for it, among
/// the tiles `lookup` finds. `None` where there is neither — or nothing at
/// all, past a pole. For a tile that is not of the terrain quadtree, none.
pub fn sea_neighbours<'a>(
    owner: tuile_core::budget::TileId,
    lookup: impl Fn(tuile_core::budget::TileId) -> Option<&'a PreparedTile>,
) -> [Option<(&'a PreparedTile, tuile_sea::SeaNeighbour)>; 4] {
    use tuile_core::budget::TileId;
    let (level, x, y) = owner.terrain_coord();
    let across = 2u64 << level;
    let down = 1u64 << level;
    // West, east, north (y up in TMS rows), south.
    let sides: [(u64, Option<u64>); 4] = [
        ((x + across - 1) % across, Some(y)),
        ((x + 1) % across, Some(y)),
        (x, (y + 1 < down).then_some(y + 1)),
        (x, y.checked_sub(1)),
    ];
    sides.map(|(nx, ny)| {
        let ny = ny?;
        if let Some(t) = lookup(TileId::from_terrain(level, nx, ny)) {
            return Some((t, tuile_sea::SeaNeighbour::WHOLE));
        }
        if level > 0 {
            if let Some(t) = lookup(TileId::from_terrain(level - 1, nx / 2, ny / 2)) {
                return Some((t, tuile_sea::SeaNeighbour::quadrant_of_parent(nx, ny)));
            }
        }
        None
    })
}

/// The sides of `neighbours` with none — or with a tile that has water
/// but wears no sea derived over it yet, whose colour is still to be lent
/// — a bit a side: what a drape's sea was derived without
/// (`PreparedDrape::sea_lacking`), and is derived again with when it comes.
pub fn sea_lacking_of(neighbours: &[Option<(&PreparedTile, tuile_sea::SeaNeighbour)>; 4]) -> u8 {
    neighbours
        .iter()
        .enumerate()
        .filter(|(_, n)| match n {
            None => true,
            Some((tile, _)) => tile.sea.is_some() && tile.sea_lent().is_none(),
        })
        .fold(0u8, |bits, (side, _)| bits | (1 << side))
}

/// The next [`PreparedDrape::serial`].
pub(crate) fn next_drape_serial() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl PreparedDrape {
    /// Derives this drape's sea over `tile` — the tile it was prepared for,
    /// whose mask it is cut by — with the masks of the `neighbours` found
    /// ([`sea_neighbours`]) lent past its edges, on a device that can.
    /// Derived once; derived again only when asked with a neighbour it
    /// lacked ([`Self::sea_lacking`]). Returns the change in the bytes
    /// charged: the new texture's, less the one it replaces.
    pub fn derive_sea(
        &self,
        gpu: &GpuContext,
        tile: &PreparedTile,
        neighbours: [Option<(&PreparedTile, tuile_sea::SeaNeighbour)>; 4],
    ) -> isize {
        let lacking = sea_lacking_of(&neighbours);
        if let Some(before) = self.sea.borrow().as_ref() {
            // Derived already: again only for a neighbour lacked then.
            if self.sea_lacking.get() & !lacking == 0 {
                return 0;
            }
            if before.is_none() {
                return 0;
            }
        }
        let sharpest = self.layers.iter().map(|l| l.coord.level).max();
        let side = tile.sea.as_ref().map_or(0, |mask| {
            tuile_core::budget::cost::sea_side(mask.water, imagery_finer_by(sharpest, tile.cell))
        });
        self.derive_sea_at(gpu, tile, neighbours, side)
    }

    /// Derives this drape's sea over `tile` at `side` texels — the side
    /// the budget counted it at ([`tuile_core::protocol::SeaOrder`]) —
    /// with the masks of the `neighbours` found lent past its edges,
    /// replacing any derived before. Returns the change in the bytes
    /// charged.
    pub fn derive_sea_at(
        &self,
        gpu: &GpuContext,
        tile: &PreparedTile,
        neighbours: [Option<(&PreparedTile, tuile_sea::SeaNeighbour)>; 4],
        side: u32,
    ) -> isize {
        let lacking = sea_lacking_of(&neighbours);
        // What the neighbours lend, held for the derivation's length.
        let held: [Option<(Arc<SeaDerived>, UvTransform)>; 4] =
            neighbours.map(|n| n.and_then(|(t, _)| t.sea_lent()));
        let lent = sea_neighbours_views(gpu, &neighbours, &held);
        let derived = match (tile.sea.as_ref(), gpu.sea_derive.as_ref()) {
            (Some(mask), Some(derive)) => {
                let worn: Vec<(Placement, &Arc<GpuImagery>, ImageryCoord, u32)> = self
                    .layers
                    .iter()
                    .map(|l| (l.placement, &l.texture, l.coord, l.source))
                    .collect();
                // What the bake reads: every texel of the tile under some
                // layer, or the sea is derived with no picture there — open
                // water at 150 m, uncoloured, a rectangle darker than the
                // sea about it. Said on the console when it is not so.
                let full = worn.iter().any(|(p, ..)| {
                    p.coverage[0] <= 0.0
                        && p.coverage[1] <= 0.0
                        && p.coverage[2] >= 1.0
                        && p.coverage[3] >= 1.0
                });
                let area: f32 = worn
                    .iter()
                    .map(|(p, ..)| {
                        let c = p.coverage;
                        (c[2].min(1.0) - c[0].max(0.0)).max(0.0)
                            * (c[3].min(1.0) - c[1].max(0.0)).max(0.0)
                    })
                    .sum();
                if !full && area < 0.999 {
                    let layers: Vec<String> = worn
                        .iter()
                        .map(|(p, _, c, s)| {
                            format!(
                                "{}/{}/{} src {s} covers {:.3?}",
                                c.level, c.x, c.y, p.coverage
                            )
                        })
                        .collect();
                    tracing::warn!(
                        side,
                        tile_metres = mask.tile_metres,
                        area,
                        ?layers,
                        "SEA UNDER NO PICTURE: the drape's layers leave part of the tile \
                         uncovered, derived as open water with no colour"
                    );
                }
                let passes = passes(gpu, &worn);
                let (texture, view, blind) = derive.run(
                    gpu,
                    &crate::sea_derive::SeaDeriveOver {
                        mask: &mask.mask,
                        mask_side: mask.mask_side,
                        side,
                        tile_metres: mask.tile_metres,
                    },
                    &passes,
                    lent,
                );
                let bytes = tuile_sea::derived_bytes(side);
                Some(Arc::new(SeaDerived {
                    texture,
                    view,
                    bytes,
                    blind,
                }))
            }
            _ => None,
        };
        let after = derived.as_ref().map_or(0, |d| d.bytes) as isize;
        if let Some(d) = derived.as_ref() {
            tile.sea_derived_over.replace(Arc::downgrade(d));
        }
        let before = self
            .sea
            .replace(Some(derived))
            .flatten()
            .map_or(0, |d| d.bytes) as isize;
        self.sea_lacking.set(lacking);
        self.sea_side.set(side);
        after - before
    }

    /// Lets go of the sea derived, as if [`Self::derive_sea`] had never
    /// run. Returns the bytes it was charged.
    pub(crate) fn forget_sea(&self) -> usize {
        let bytes = self.sea_bytes();
        self.sea.replace(None);
        self.sea_lacking.set(0);
        bytes
    }

    /// The side the sea was derived at, when one was derived.
    pub fn sea_side(&self) -> Option<u32> {
        self.sea().map(|_| self.sea_side.get())
    }

    /// The neighbours, a bit a side as [`sea_neighbours`] counts them,
    /// that were not there when the sea was derived: when one is, the sea
    /// is worth deriving again.
    pub fn sea_lacking(&self) -> u8 {
        self.sea_lacking.get()
    }

    /// The sea derived, when there is one.
    fn sea(&self) -> Option<Arc<SeaDerived>> {
        self.sea.borrow().as_ref().and_then(|s| s.clone())
    }

    /// Whether the sea derived was blind over much of its tile — water
    /// texels with no colour about them, a picture not there when it was
    /// derived — once the GPU has said how many: the count out of the
    /// texels, given once. Then whether it may be derived again for it,
    /// which it is once at most; asking marks it so.
    pub(crate) fn sea_blind(&self, checked: &mut u32) -> Option<(u32, u32, bool)> {
        let sea = self.sea()?;
        let count = sea.blind.take()?;
        *checked += 1;
        let texels = sea.blind.texels();
        if count * 32 < texels {
            return None;
        }
        let again = self.sea_healed.get() == 0;
        if again {
            self.sea_healed.set(1);
        }
        Some((count, texels, again))
    }

    /// The formats its layers are held in, for a word on the console.
    pub(crate) fn layer_formats(&self) -> Vec<String> {
        self.layers
            .iter()
            .map(|l| {
                format!(
                    "{}/{}/{} {:?}",
                    l.coord.level, l.coord.x, l.coord.y, l.texture.format
                )
            })
            .collect()
    }

    /// What the derived sea is charged, bytes: 0 until derived.
    pub fn sea_bytes(&self) -> usize {
        self.sea().map_or(0, |s| s.bytes)
    }
}

/// What each neighbour lends: the sea it has (`PreparedTile::sea_lent`,
/// `held` for the derivation's length) — its colour lent too, read
/// through the transform it is worn by — its mask alone until it has one,
/// and the land texel, which says so, for a tile that is all land or came
/// with no mask.
fn sea_neighbours_views<'a>(
    gpu: &'a GpuContext,
    neighbours: &[Option<(&'a PreparedTile, tuile_sea::SeaNeighbour)>; 4],
    held: &'a [Option<(Arc<SeaDerived>, UvTransform)>; 4],
) -> [Option<(&'a wgpu::TextureView, tuile_sea::SeaNeighbour)>; 4] {
    std::array::from_fn(|side| {
        let (tile, where_) = neighbours[side]?;
        Some(match (&tile.sea, &held[side]) {
            (None, _) => (&gpu.land_view, where_),
            (Some(_), Some((derived, uv))) => (
                &derived.view,
                where_
                    .through(
                        [uv.offset[0] as f32, uv.offset[1] as f32],
                        uv.scale[0] as f32,
                    )
                    .derived(),
            ),
            (Some(mask), None) => (&mask.mask, where_),
        })
    })
}

/// Uploads a drape: each of its imagery tiles once however many drapes name
/// it (keyed by imagery set and coord), and its placements.
///
/// Its charge is the budget's estimate in the format each tile really went
/// resident in: what [`DrapeContent::cost`] says wherever a tile went up as
/// it came, and the share of what it is held in otherwise.
pub fn prepare_drape(gpu: &GpuContext, drape: &DrapeContent) -> PreparedDrape {
    let prepared = prepare_drape_in(gpu, drape);
    gpu.flush_uploads();
    prepared
}

/// [`prepare_drape`], its writes left in the frame's uploads.
pub(crate) fn prepare_drape_in(gpu: &GpuContext, drape: &DrapeContent) -> PreparedDrape {
    let mut held: Vec<Option<ImageryFormat>> = Vec::with_capacity(drape.tiles.len());
    let mut layers = Vec::with_capacity(drape.tiles.len());
    for l in &drape.tiles {
        if !l.is_visible() {
            held.push(None);
            continue;
        }
        let texture = gpu.shared_imagery(l.source, l.coord, || upload_texture_in(gpu, &l.texture));
        held.push(Some(texture.format));
        layers.push(DrapedLayer {
            placement: l.placement(),
            texture,
            coord: l.coord,
            source: l.source,
            charge: (0, 0),
        });
    }
    let whole =
        |i: usize, l: &tuile_core::raster::ImageryLayer| match held.get(i).copied().flatten() {
            // Held otherwise than it crosses: blocks shown by a stand-in, or a
            // tile another drape had compressed already.
            Some(format) if format != l.texture.uploaded_format() => l.texture.cost_as(format),
            _ => l.texture.cost(),
        };
    let charged = drape.cost_with(whole);
    // Each visible tile's share, as uploaded and once compressed.
    let mut at = 0;
    for (i, l) in drape.tiles.iter().enumerate() {
        if !l.is_visible() {
            continue;
        }
        let one = drape.cost_with(|j, l| {
            if j == i {
                whole(j, l)
            } else {
                tuile_core::budget::cost::Cost::default()
            }
        });
        if let Some(layer) = layers.get_mut(at) {
            layer.charge = (one.gpu.0, one.compresses_to().unwrap_or(one.gpu).0);
        }
        at += 1;
    }
    PreparedDrape {
        layer: drape.layer,
        level: drape.level,
        layers,
        gpu_bytes: charged.gpu.0,
        serial: next_drape_serial(),
        sea: std::cell::RefCell::new(None),
        sea_lacking: std::cell::Cell::new(0),
        sea_healed: std::cell::Cell::new(0),
        sea_side: std::cell::Cell::new(0),
    }
}

/// A uv transform's bits, for telling dressings apart.
fn uv_bits(uv: UvTransform) -> [u64; 4] {
    [
        uv.scale[0].to_bits(),
        uv.scale[1].to_bits(),
        uv.offset[0].to_bits(),
        uv.offset[1].to_bits(),
    ]
}

/// The imagery passes that bind `layers`, in stacking order: as many as one
/// draw can bind per pass, at most `MAX_IMAGERY_PASSES`. Never none: content
/// with no imagery still has one pass, carrying its base colour, every slot
/// masking itself out.
fn passes(
    gpu: &GpuContext,
    layers: &[(Placement, &Arc<GpuImagery>, ImageryCoord, u32)],
) -> Vec<ImageryPass> {
    let slots = gpu.imagery_slots as usize;
    let table = |batch: &[(Placement, &Arc<GpuImagery>, ImageryCoord, u32)]| {
        // The placements, then the slots' crossfade weights — all 1 here;
        // a drape fading in has its own written by `fade_to`.
        let mut rows = raster::placement_table(batch.iter().map(|l| l.0), gpu.imagery_slots);
        rows.extend(raster::opacity_table(std::iter::empty(), gpu.imagery_slots));
        gpu.buffer_with(
            "tuile imagery layers",
            wgpu::BufferUsages::UNIFORM,
            bytemuck::cast_slice(&rows),
        )
    };
    let passes: Vec<ImageryPass> = layers
        .chunks(slots.max(1))
        .take(raster::MAX_IMAGERY_PASSES as usize)
        .map(|batch| ImageryPass {
            textures: batch.iter().map(|l| Arc::clone(l.1)).collect(),
            table: table(batch),
        })
        .collect();
    if passes.is_empty() {
        vec![ImageryPass {
            textures: Vec::new(),
            table: table(&[]),
        }]
    } else {
        passes
    }
}

/// Uploads a base-color texture with its full mip chain, as its texels
/// come.
///
/// - **RGBA8**: the chain built on the CPU and uploaded, as it always was —
///   also when it is marked for a block format the context's GPU encoder
///   writes (CB9: display at once). Then it is kept readable (`COPY_SRC`)
///   and marked compressible: the graphics budget may later have it
///   compressed in place ([`crate::in_place`]).
/// - **Blocks**, already encoded with their chain: uploaded block row by
///   block row where the device samples the format and the levels are whole;
///   the stand-in slate otherwise — ground shown flat, never a hole and never
///   black. Blocks have no RGBA8 to fall back to.
///
/// Whichever path, the texture is complete before this returns and anything
/// binds it: the swap order is the same for every format.
///
/// The chain is built on the CPU ([`raster::mip_chain`]) rather than blitted
/// level-by-level on the GPU. Apple's Metal driver leaks memory in proportion
/// to the number of **render passes** created — `AGX::Compiler::compileProgram`
/// under `renderCommandEncoderWithDescriptor`, see gfx-rs/wgpu#8768; Dawn has
/// it too, and no wgpu-side workaround exists. A GPU chain costs one render
/// pass per level per texture: at eight uploads a frame that is ~80 passes a
/// frame, enough to exhaust the driver in minutes and take the machine down
/// with it. Filtering on the CPU costs zero render passes; the encoder is one
/// compute pass per tile, which that leak does not concern.
#[cfg(test)]
pub(crate) fn upload_texture(gpu: &GpuContext, t: &DecodedTexture) -> GpuImagery {
    let imagery = upload_texture_in(gpu, t);
    gpu.flush_uploads();
    imagery
}

/// Uploads a texture as it comes: RGBA8 with its chain, or blocks. Nothing
/// encodes on the way (CB9: display at once); RGBA8 marked for this
/// context's encoder stays readable, to be compressed in place later.
fn upload_texture_in(gpu: &GpuContext, t: &DecodedTexture) -> GpuImagery {
    match &t.texels {
        Texels::Blocks { format, levels } => upload_blocks(gpu, t, *format, levels)
            .unwrap_or_else(|| upload_rgba8(gpu, &DecodedTexture::stand_in(), &[], None)),
        Texels::Rgba8 { resident, .. } => {
            // Built off the render thread when it could be (`crate::chains`):
            // the same chain either way.
            let mips = match gpu.chains.take(t) {
                Some(mips) => {
                    crate::ops::OpCounters::add(&gpu.ops.chains_ready, 1);
                    mips
                }
                None => {
                    crate::ops::OpCounters::add(&gpu.ops.chains_inline, 1);
                    raster::mip_chain(t)
                }
            };
            upload_rgba8(gpu, t, &mips, compressible(gpu, t, resident.block()))
        }
    }
}

/// The block format `t` may be compressed into in place: the one it is
/// marked for, when this context's encoder writes it and level 0 is whole
/// blocks — the size the cost said it could be compressed at.
fn compressible(
    gpu: &GpuContext,
    t: &DecodedTexture,
    marked: Option<BlockFormat>,
) -> Option<BlockFormat> {
    let format = marked?;
    let encodes = gpu
        .compressor
        .as_ref()
        .and_then(|c| c.lock().ok().map(|c| c.format()))
        == Some(format);
    (encodes && t.cost().compresses_to().is_some()).then_some(format)
}

/// Blocks, uploaded as they are, level by level: `None` where the device was
/// not created to sample `format`, level 0 is not whole blocks, or the levels
/// are not the start of its chain.
fn upload_blocks(
    gpu: &GpuContext,
    t: &DecodedTexture,
    format: BlockFormat,
    levels: &[Vec<u8>],
) -> Option<GpuImagery> {
    let side = BlockFormat::BLOCK_SIDE;
    let wanted = crate::compress::plan_features(tuile_core::texels::ImageryPlan {
        target: format.into(),
        encode: tuile_core::texels::ImageryEncode::Cpu,
    });
    if !gpu.device.features().contains(wanted)
        || t.width == 0
        || t.height == 0
        || !t.width.is_multiple_of(side)
        || !t.height.is_multiple_of(side)
    {
        return None;
    }
    // The levels carried, level 0 first: the whole chain, or the first few of
    // it — a stored tile may carry its base alone.
    let chain = 1 + t.width.max(t.height).ilog2();
    let size = |level: u32| ((t.width >> level).max(1), (t.height >> level).max(1));
    if levels.is_empty()
        || levels.len() > chain as usize
        || levels.iter().enumerate().any(|(l, bytes)| {
            let (w, h) = size(l as u32);
            bytes.len() != BlockFormat::level_bytes(w, h)
        })
    {
        return None;
    }
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("tuile base color, blocks"),
        size: wgpu::Extent3d {
            width: t.width,
            height: t.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: levels.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: texcomp::gpu::texture_format(crate::compress::to_texcomp(format), true),
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    crate::ops::OpCounters::add(&gpu.ops.textures_created, 1);
    for (level, bytes) in levels.iter().enumerate() {
        let (w, h) = size(level as u32);
        let (across, down) = (w.div_ceil(side), h.div_ceil(side));
        gpu.write_texture(
            &texture,
            level as u32,
            bytes,
            across * BlockFormat::BLOCK_BYTES as u32,
            down,
            // A level smaller than a block is copied as the whole block it
            // is stored in: its physical size.
            wgpu::Extent3d {
                width: across * side,
                height: down * side,
                depth_or_array_layers: 1,
            },
        );
    }
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bytes = levels.iter().map(Vec::len).sum();
    Some(GpuImagery::new(texture, view, bytes, format.into()))
}

/// RGBA8 and its chain, as they are; readable by a copy when it may be
/// compressed in place into `compressible`.
fn upload_rgba8(
    gpu: &GpuContext,
    t: &DecodedTexture,
    mips: &[DecodedTexture],
    compressible: Option<BlockFormat>,
) -> GpuImagery {
    // Read by the encoder's copy only when it may be compressed: under
    // `Off`, the texture it always was.
    let read = if compressible.is_some() {
        wgpu::TextureUsages::COPY_SRC
    } else {
        wgpu::TextureUsages::empty()
    };
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("tuile base color"),
        size: wgpu::Extent3d {
            width: t.width,
            height: t.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1 + mips.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: TEXTURE_FORMAT,
        // No RENDER_ATTACHMENT: nothing draws into this texture any more.
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | read,
        view_formats: &[],
    });

    crate::ops::OpCounters::add(&gpu.ops.textures_created, 1);
    let mut bytes = 0usize;
    for (level, image) in std::iter::once(t).chain(mips.iter()).enumerate() {
        gpu.write_texture(
            &texture,
            level as u32,
            image.rgba8().unwrap_or_default(),
            image.width * BYTES_PER_TEXEL,
            image.height,
            wgpu::Extent3d {
                width: image.width,
                height: image.height,
                depth_or_array_layers: 1,
            },
        );
        bytes += image.texels.byte_len();
    }

    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let imagery = GpuImagery::new(texture, view, bytes, ImageryFormat::Rgba8);
    match compressible {
        Some(format) => imagery.compressible_into(format),
        None => imagery,
    }
}

fn prepare_mesh(
    gpu: &GpuContext,
    mesh: &DecodedMesh,
    textures: &[GpuImagery],
    passes: &[ImageryPass],
    sea: &wgpu::TextureView,
    sea_derived: bool,
    gpu_bytes: &mut usize,
) -> PreparedMesh {
    let (vertex_buf, index_buf, bytes) = mesh_buffers(gpu, mesh);
    *gpu_bytes += bytes;
    let (material_bgs, material_bufs) = materials(
        gpu,
        mesh,
        textures,
        passes,
        Levels::default(),
        SeaWorn {
            view: sea,
            place: UvTransform::IDENTITY,
            derived: sea_derived,
        },
    );
    PreparedMesh {
        vertex_buf,
        index_buf,
        index_count: mesh.indices.len() as u32,
        material_bgs,
        _material_bufs: material_bufs,
        pieces: Vec::new(),
    }
}

/// The sea a mesh wears: the texture bound as its sea, where it sits in the
/// mesh's uv square (`sea_place`, the drape's transform for an ancestor's),
/// and whether it was derived from a picture rather than the mask alone.
struct SeaWorn<'a> {
    view: &'a wgpu::TextureView,
    place: UvTransform,
    derived: bool,
}

/// One bind group per imagery pass for `mesh`. They differ in two things
/// and only two: which batch of layers is bound, and whether the shader is
/// told this is the first pass — which is what decides that a later pass
/// starts from nothing and writes only where its own layers reached.
fn materials(
    gpu: &GpuContext,
    mesh: &DecodedMesh,
    textures: &[GpuImagery],
    passes: &[ImageryPass],
    levels: Levels,
    sea: SeaWorn<'_>,
) -> (Vec<wgpu::BindGroup>, Vec<wgpu::Buffer>) {
    let SeaWorn {
        view: sea,
        place: sea_place,
        derived: sea_derived,
    } = sea;
    let texture_view = mesh
        .material
        .base_color_texture
        .and_then(|i| textures.get(i))
        .map(|t| &t.view)
        .unwrap_or(&gpu.white_view);
    let mut material_bufs = Vec::with_capacity(passes.len());
    let mut material_bgs = Vec::with_capacity(passes.len());
    for (index, imagery) in passes.iter().enumerate() {
        let first = f32::from(index == 0);
        let uniform = MaterialUniform {
            base_color: mesh.material.base_color_factor,
            flags: [
                first,
                f32::from(u8::from(mesh.material.unlit)),
                f32::from(u8::from(sea_derived)),
                0.0,
            ],
            levels: levels.row(),
            sea_place: [
                sea_place.offset[0] as f32,
                sea_place.offset[1] as f32,
                sea_place.scale[0] as f32,
                sea_place.scale[1] as f32,
            ],
        };
        // Written to when the levels move under an unchanged dressing.
        crate::ops::OpCounters::add(&gpu.ops.bind_groups_created, 1);
        let material_buf = gpu.buffer_with(
            "tuile material",
            wgpu::BufferUsages::UNIFORM,
            bytemuck::bytes_of(&uniform),
        );
        // Every slot is bound, always. An unused one reads the 1×1 white texture
        // and is masked out by an empty coverage rectangle, so the shader needs
        // no count and no branch — see `raster::imagery_layer_table`.
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: material_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(texture_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(&gpu.sampler),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: imagery.table.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: crate::context::SEA_BINDING,
                resource: wgpu::BindingResource::TextureView(sea),
            },
        ];
        entries.extend((0..gpu.imagery_slots).map(|slot| {
            wgpu::BindGroupEntry {
                binding: IMAGERY_BINDING_0 + slot,
                resource: wgpu::BindingResource::TextureView(
                    imagery
                        .textures
                        .get(slot as usize)
                        .map(|t| &t.view)
                        .unwrap_or(&gpu.white_view),
                ),
            }
        }));
        material_bgs.push(gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tuile material"),
            layout: &gpu.material_bgl,
            entries: &entries,
        }));
        material_bufs.push(material_buf);
    }
    (material_bgs, material_bufs)
}

/// A buffer holding `bytes` with an eighth more room, for a mesh that will
/// be cut again a few vertices larger ([`GpuContext::spares_buffers`]).
fn spare_buffer(
    gpu: &GpuContext,
    label: &str,
    usage: wgpu::BufferUsages,
    bytes: &[u8],
) -> wgpu::Buffer {
    let size = (bytes.len() as u64 + bytes.len() as u64 / 8).next_multiple_of(256);
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: usage | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    gpu.write_buffer(&buffer, 0, bytes);
    buffer
}

/// `mesh`'s vertex and index buffers, and their bytes.
fn mesh_buffers(gpu: &GpuContext, mesh: &DecodedMesh) -> (wgpu::Buffer, wgpu::Buffer, usize) {
    let vertices = vertices_of(mesh);
    let vertex_buf = gpu.buffer_with(
        "tuile vertices",
        wgpu::BufferUsages::VERTEX,
        bytemuck::cast_slice(&vertices),
    );
    let index_buf = gpu.buffer_with(
        "tuile indices",
        wgpu::BufferUsages::INDEX,
        bytemuck::cast_slice(&mesh.indices),
    );
    let bytes = mesh_bytes(mesh);
    (vertex_buf, index_buf, bytes)
}

/// A piece of a cut on the GPU ([`PieceDraw`]): its buffers, and a uniform
/// placing it from `at` against the lattice point the tile is placed
/// against, with the tile's remainder `fine` and no strips.
fn piece_draw(
    gpu: &GpuContext,
    piece: &DecodedMesh,
    at: DVec3,
    transform: Mat4,
    lattice: DVec3,
    fine: [f32; 4],
) -> PieceDraw {
    let (vertex_buf, index_buf, _) = mesh_buffers(gpu, piece);
    crate::ops::OpCounters::add(&gpu.ops.buffers_created, 1);
    crate::ops::OpCounters::add(&gpu.ops.bind_groups_created, 1);
    let tile_buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("tuile piece uniform"),
        size: TILE_UNIFORM_BYTES as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let model = tuile_core::geo::rebased_model(at, transform, lattice).to_cols_array();
    gpu.write_buffer(&tile_buf, 0, bytemuck::cast_slice(&model));
    gpu.write_buffer(&tile_buf, FINE_AT, bytemuck::cast_slice(&fine));
    let tile_bg = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("tuile piece"),
        layout: &gpu.tile_bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: tile_buf.as_entire_binding(),
        }],
    });
    PieceDraw {
        vertex_buf,
        index_buf,
        index_count: piece.indices.len() as u32,
        tile_bg,
        tile_buf,
        origin: at,
    }
}

/// The uniform's opening rows for ground placed from `origin`: all zero
/// where there is none.
fn opening_rows(footprint: Option<Footprint>, origin: DVec3) -> [[f32; 4]; 3] {
    footprint.map_or([[0.0; 4]; 3], |f| f.rows(origin))
}

impl PieceDraw {
    /// [`PreparedTile::open_under`], from the piece's own origin.
    fn open_under(&self, gpu: &GpuContext, footprint: Option<Footprint>) {
        let rows = opening_rows(footprint, self.origin);
        gpu.write_buffer(&self.tile_buf, OPENING_AT, bytemuck::cast_slice(&rows));
    }

    /// The model placing the piece against `lattice`.
    fn model(&self, transform: Mat4, lattice: DVec3) -> [f32; 16] {
        tuile_core::geo::rebased_model(self.origin, transform, lattice).to_cols_array()
    }

    /// What the piece holds on the GPU: its buffers and its uniform.
    fn bytes(&self) -> usize {
        (self.vertex_buf.size() + self.index_buf.size()) as usize + TILE_UNIFORM_BYTES
    }
}

/// What a mesh's buffers hold, in bytes: its vertices and its indices.
pub(crate) fn mesh_bytes(mesh: &DecodedMesh) -> usize {
    mesh.positions.len() * std::mem::size_of::<Vertex>() + mesh.indices.len() * 4
}

/// `mesh`'s vertices as uploaded: [`mesh_buffers`]' data.
pub(crate) fn vertices_of(mesh: &DecodedMesh) -> Vec<Vertex> {
    let normals = match &mesh.normals {
        Some(n) => n.clone(),
        None => compute_normals(&mesh.positions, &mesh.indices),
    };
    mesh.positions
        .iter()
        .enumerate()
        .map(|(i, p)| Vertex {
            position: *p,
            normal: tuile_core::stitch::folded_normal(
                normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]),
            ),
            uv: mesh
                .uvs
                .as_ref()
                .and_then(|uv| uv.get(i))
                .copied()
                .unwrap_or([0.0, 0.0]),
        })
        .collect()
}

/// Area-weighted vertex normals for meshes that ship without them.
fn compute_normals(positions: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let mut acc = vec![Vec3::ZERO; positions.len()];
    for tri in indices.as_chunks::<3>().0 {
        let [a, b, c] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
        let (pa, pb, pc) = (
            Vec3::from(positions[a]),
            Vec3::from(positions[b]),
            Vec3::from(positions[c]),
        );
        let n = (pb - pa).cross(pc - pa);
        acc[a] += n;
        acc[b] += n;
        acc[c] += n;
    }
    acc.into_iter()
        .map(|n| n.normalize_or_zero().to_array())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ground's place the shader rebuilds (`ground_anchor` in
    /// `shader.wgsl`) is the lattice point modulo the period, whatever the
    /// render origin's sign, and the same for two origins a period apart.
    #[test]
    fn the_ground_anchor_is_the_lattice_point_modulo_the_period() {
        let unpack = |a: u32| {
            DVec3::new(
                f64::from(a & 1023),
                f64::from((a >> 10) & 1023),
                f64::from((a >> 20) & 1023),
            ) * tuile_core::stitch::LATTICE
        };
        for at in [
            DVec3::new(4_395_141.3, 501_211.9, 4_588_310.2),
            DVec3::new(-4_395_141.3, -501_211.9, -4_588_310.2),
        ] {
            let lattice = tuile_core::stitch::on_lattice(at);
            let anchor = unpack(ground_anchor(lattice));
            let wrapped = (lattice - anchor) / GROUND_PERIOD_M;
            assert_eq!(wrapped, wrapped.round(), "{at} {anchor}");
            assert!(anchor.max_element() < GROUND_PERIOD_M && anchor.min_element() >= 0.0);
            let further = lattice + DVec3::splat(GROUND_PERIOD_M);
            assert_eq!(ground_anchor(further), ground_anchor(lattice));
        }
        // The fine row carries it, bit for bit.
        let at = DVec3::new(4_395_141.3, 501_211.9, 4_588_310.2);
        assert_eq!(
            fine_row(at)[3].to_bits(),
            ground_anchor(tuile_core::stitch::on_lattice(at))
        );
    }

    /// **A vertex is 28 bytes**, its normal folded to two floats, and a
    /// mesh's bytes — what the budget is charged — are its vertices and its
    /// indices.
    #[test]
    fn a_vertex_is_28_bytes_and_a_mesh_its_cost() {
        assert_eq!(std::mem::size_of::<Vertex>(), 28);
        assert_eq!(Vertex::LAYOUT.array_stride, 28);
        assert_eq!(
            tuile_core::content::VERTEX_STRIDE,
            28,
            "what the estimate charges"
        );
        let offsets: Vec<(u64, wgpu::VertexFormat)> = Vertex::LAYOUT
            .attributes
            .iter()
            .map(|a| (a.offset, a.format))
            .collect();
        assert_eq!(
            offsets,
            vec![
                (0, wgpu::VertexFormat::Float32x3),
                (12, wgpu::VertexFormat::Float32x2),
                (20, wgpu::VertexFormat::Float32x2),
            ],
            "the layout every pipeline binds"
        );
        let mesh = DecodedMesh {
            bound: None,
            positions: vec![[0.0; 3]; 7],
            normals: None,
            uvs: None,
            indices: vec![0, 1, 2, 2, 3, 4, 4, 5, 6],
            material: tuile_core::content::MaterialDesc::default(),
        };
        assert_eq!(mesh_bytes(&mesh), 7 * 28 + 9 * 4);
        assert_eq!(std::mem::size_of_val(vertices_of(&mesh).as_slice()), 7 * 28);
    }

    use tuile_core::texels::ImageryCompression;

    /// The band's morph is the eye's place, not the clock's: none where the
    /// neighbourhood changed, half at a doubling's half, all of it at the
    /// doubling, the same bits for the same distance whichever way the eye
    /// came, and continuous between.
    #[test]
    fn a_band_morphs_with_the_eye_and_only_with_it() {
        let from = 40_000.0;
        assert_eq!(morphed(from, true, from), 0.0);
        assert_eq!(morphed(from, true, from / 2.0), 1.0);
        assert_eq!(morphed(from, true, from / 4.0), 1.0, "held at its end");
        assert_eq!(morphed(from, true, from * 2.0), 0.0, "held at its start");
        assert!((morphed(from, true, from / 2f64.sqrt()) - 0.5).abs() < 1e-6);
        assert_eq!(morphed(from, false, from * 2.0), 1.0);
        assert!((morphed(from, false, from * 2f64.sqrt()) - 0.5).abs() < 1e-6);
        // Closer and closer, then back out over the same distances: the
        // same values, in reverse.
        let path: Vec<f64> = (0..=64)
            .map(|k| from * 0.5f64.powf(k as f64 / 64.0))
            .collect();
        let going: Vec<f32> = path.iter().map(|d| morphed(from, true, *d)).collect();
        let coming: Vec<f32> = path.iter().rev().map(|d| morphed(from, true, *d)).collect();
        assert!(going
            .iter()
            .rev()
            .zip(&coming)
            .all(|(a, b)| a.to_bits() == b.to_bits()));
        assert!(going.windows(2).all(|w| w[1] >= w[0] && w[1] - w[0] < 0.05));
    }

    /// A band beside a tile that landed late goes by the clock: none when
    /// it lands, half at half the time, all of it at the end, and held there.
    #[test]
    fn a_band_beside_a_late_tile_goes_by_the_clock() {
        assert_eq!(landed(0.0, 0.25), 0.0);
        assert!((landed(0.125, 0.25) - 0.5).abs() < 1e-6);
        assert_eq!(landed(0.25, 0.25), 1.0);
        assert_eq!(landed(3.0, 0.25), 1.0);
        assert_eq!(landed(0.0, 0.0), 1.0, "no time to go over: at once");
    }

    fn gpu_with(compression: ImageryCompression) -> Option<GpuContext> {
        match pollster::block_on(GpuContext::headless_with(compression)) {
            Ok(gpu) => Some(gpu),
            Err(e) => {
                assert!(
                    std::env::var("TUILE_REQUIRE_GPU").is_err(),
                    "TUILE_REQUIRE_GPU is set and there is no usable adapter: {e}"
                );
                eprintln!("SKIP: {e}");
                None
            }
        }
    }

    fn planned(width: u32, height: u32, resident: ImageryFormat) -> DecodedTexture {
        DecodedTexture {
            width,
            height,
            texels: Texels::Rgba8 {
                pixels: vec![120; (width * height * 4) as usize],
                resident,
            },
        }
    }

    /// RGBA8 uploads its chain as before, whatever the context's plan: Off
    /// is byte for byte what it was.
    #[test]
    fn rgba8_uploads_its_chain() {
        let Some(gpu) = gpu_with(ImageryCompression::Off) else {
            return;
        };
        let rgba = upload_texture(&gpu, &DecodedTexture::from_rgba8(2, 2, vec![9; 16]));
        assert_eq!(rgba.bytes, 16 + 4);
        assert_eq!(rgba.format, ImageryFormat::Rgba8);
        // Marked for a block format, on a context with no encoder: RGBA8.
        let unplanned = upload_texture(&gpu, &planned(8, 8, ImageryFormat::Bc7));
        assert_eq!(unplanned.format, ImageryFormat::Rgba8);
        assert_eq!(unplanned.bytes, 4 * (64 + 16 + 4 + 1));
    }

    /// **Display at once (CB9): under each block plan, RGBA8 marked for it
    /// is uploaded as RGBA8** — nothing encodes on the way — kept readable
    /// and marked compressible into the plan's format; a size that is not
    /// whole blocks is not compressible. Nothing is encoded at upload.
    #[test]
    fn marked_rgba8_is_uploaded_whole_and_compressible_later() {
        for format in [BlockFormat::Bc7, BlockFormat::Astc4x4] {
            let Some(gpu) = gpu_with(ImageryCompression::Format(format)) else {
                return;
            };
            if gpu.imagery_plan().target != format.into() {
                eprintln!("SKIP {format:?}: this adapter does not sample it");
                continue;
            }
            let marked = upload_texture(&gpu, &planned(256, 256, format.into()));
            assert_eq!(marked.format, ImageryFormat::Rgba8, "{format:?}");
            assert_eq!(marked.bytes, 349_524, "{format:?}: RGBA8 with its chain");
            assert!(marked.compresses_into(format), "{format:?}");
            assert!(marked
                .texture()
                .usage()
                .contains(wgpu::TextureUsages::COPY_SRC));
            let odd = upload_texture(&gpu, &planned(250, 250, format.into()));
            assert_eq!(odd.format, ImageryFormat::Rgba8, "{format:?}");
            assert!(!odd.compresses_into(format), "{format:?}: not whole blocks");
            let stats = gpu.imagery_encode_stats().expect("an encoder");
            assert_eq!((stats.encoded, stats.fell_back), (0, 0), "{format:?}");
        }
        // Off: no copy usage added, nothing compressible.
        let Some(off) = gpu_with(ImageryCompression::Off) else {
            return;
        };
        let plain = upload_texture(&off, &planned(256, 256, ImageryFormat::Bc7));
        assert!(!plain.compresses_into(BlockFormat::Bc7));
        assert!(!plain
            .texture()
            .usage()
            .contains(wgpu::TextureUsages::COPY_SRC));
    }

    /// **Blocks upload as blocks** where the device samples them; a broken
    /// chain, or a device that does not, draws the stand-in slate — a real
    /// texture, never an empty one.
    #[test]
    fn blocks_upload_as_blocks_or_the_stand_in() {
        let Some(gpu) = gpu_with(ImageryCompression::Format(BlockFormat::Bc7)) else {
            return;
        };
        let blocks = |levels: usize| DecodedTexture {
            width: 4,
            height: 4,
            texels: Texels::Blocks {
                format: BlockFormat::Bc7,
                levels: vec![vec![0; 16]; levels],
            },
        };
        if gpu.imagery_plan().target == ImageryFormat::Bc7 {
            let uploaded = upload_texture(&gpu, &blocks(3));
            assert_eq!((uploaded.bytes, uploaded.format), (48, ImageryFormat::Bc7));
        }
        if gpu.imagery_plan().target == ImageryFormat::Bc7 {
            // The base alone, as a stored tile may carry it.
            let base = upload_texture(&gpu, &blocks(1));
            assert_eq!((base.bytes, base.format), (16, ImageryFormat::Bc7));
        }
        let broken = upload_texture(&gpu, &blocks(4));
        assert_eq!((broken.bytes, broken.format), (4, ImageryFormat::Rgba8));
        let Some(off) = gpu_with(ImageryCompression::Off) else {
            return;
        };
        let unsampled = upload_texture(&off, &blocks(3));
        assert_eq!(
            (unsampled.bytes, unsampled.format),
            (4, ImageryFormat::Rgba8)
        );
    }
    /// A footprint is the rectangle its corners say, whichever way round
    /// they are given, and its sides turn about the way up.
    #[test]
    fn a_footprint_reads_its_corners_either_way_round() {
        let corners = [[6.88, 45.87], [6.89, 45.87], [6.89, 45.88], [6.88, 45.88]];
        let mut back = corners;
        back.reverse();
        for corners in [corners, back] {
            let f = Footprint::of(corners).expect("a rectangle");
            assert!(f.along.cross(f.across).dot(f.centre) > 0.0);
            let (long, short) = (
                f.along.length().max(f.across.length()),
                f.along.length().min(f.across.length()),
            );
            assert!((long - 556.0).abs() < 2.0, "{long}");
            assert!((short - 388.0).abs() < 2.0, "{short}");
            assert_eq!(f.rows(f.centre)[0], [0.0, 0.0, 0.0, 1.0]);
        }
        assert!(Footprint::of([[6.88, 45.87]; 4]).is_none());
    }
}
