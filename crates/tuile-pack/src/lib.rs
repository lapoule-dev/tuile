// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]
#![allow(clippy::needless_lifetimes, reason = "flatbuffers generates them")]

mod generated {
    #![allow(
        clippy::all,
        clippy::pedantic,
        clippy::unwrap_used,
        clippy::panic,
        dead_code,
        unused_imports,
        non_snake_case,
        non_camel_case_types,
        reason = "flatc output, committed verbatim"
    )]
    include!("tuile_pack_generated.rs");
}

pub use generated::tuile::pack::TextureFormat;

/// The generated accessors, for a consumer that walks a pack in place rather
/// than materialising it. `Pack::frame` hands these back.
pub use generated::tuile::pack as fb;

/// What every pack starts with, so a wrong file says so instead of parsing.
pub const MAGIC: &[u8; 8] = b"TUILEPK\0";

/// The layout version written. Bumped when an old reader would misread a new
/// file.
pub const VERSION: u32 = 3;

/// The version a pack that only embeds is still written as: nothing in it
/// differs from a version-2 pack, so every reader already deployed keeps
/// reading the packs it could read yesterday.
pub const EMBEDDED_VERSION: u32 = 2;

pub use fb::Content;

/// The layout versions read. A bucket outlives the formats written to it,
/// and a pack is hours of baking: an older one is read, not re-baked.
///
/// - **1** — every block is LZ4, the texture's included (a PNG run through
///   LZ4: a PNG plus a header).
/// - **2** — a texture keeps the compression it already has and is stored as
///   produced; `Tile.texture_format` says what the block carries.
///
/// - **3** — a tile may say where it comes from in the tile store
///   ([`TileRefs`]), and may then carry no payload at all; `Pack.content`
///   says which ([`Content`]). A pack that only embeds is not written as 3.
///
/// Nothing else differs: same table, same blocks, same blob digest.
pub const READABLE: std::ops::RangeInclusive<u32> = 1..=3;

/// What relief a pack was baked with, in words.
///
/// A pack is a film's ground frozen. Which relief went into it was, until
/// this, knowable only from the tile store's layer name — a number, and for
/// a relief that is not an asset of a service a number worked out from a
/// hash, which names nothing a person can read or bake again. A film that
/// cannot say what it was baked with is not a film anybody can reproduce.
///
/// Each name is one of:
///
/// - `asset:3956` — an asset of the service the bake's token is for.
/// - `catalogue:<id>@<revision>` — an entry of a catalogue document, with
///   the revision of the document it was read from: the same id names
///   another relief in a later document, so the id alone does not say it.
/// - `url:<address>` — a relief named by the address of its `layer.json`,
///   **without its query**. A pack travels, and a query may carry a
///   credential; what is left still says which service and which layer.
///
/// Empty ([`Relief::unsaid`]) is what a pack written before this says, and
/// what a bake that cannot name its relief writes. It is read as *unknown*,
/// never as a default: naming a default here would be a pack claiming a
/// relief it was not baked with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Relief {
    /// The ground, named; empty when the pack does not say.
    pub ground: String,
    /// The reliefs surveyed from the air laid over `ground`, in the order
    /// they are laid. Empty: none was laid.
    pub surveyed: Vec<String>,
}

impl Relief {
    /// A pack that does not say what relief it was baked with.
    pub fn unsaid() -> Self {
        Self::default()
    }

    /// Whether it says nothing.
    pub fn is_unsaid(&self) -> bool {
        self.ground.is_empty() && self.surveyed.is_empty()
    }
}

impl std::fmt::Display for Relief {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_unsaid() {
            return f.write_str("(the pack does not say)");
        }
        let ground = if self.ground.is_empty() {
            "(unsaid)"
        } else {
            &self.ground
        };
        f.write_str(ground)?;
        for survey in &self.surveyed {
            write!(f, " + {survey}")?;
        }
        Ok(())
    }
}

/// A tile of the store a pack refers to, and what its bytes digested to at
/// the bake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreTile {
    /// The tile's level; for an imagery tile of one of the scene's
    /// **substitute** imagery stores rather than its imagery's, with
    /// [`StoreTile::SUBSTITUTE`] set and the substitute's place in the
    /// pack's list ([`Pack::substitute_layers`]) in
    /// [`StoreTile::SUBSTITUTE_INDEX`].
    pub level: u8,
    pub x: u32,
    pub y: u32,
    /// FNV-1a of the bytes as the store held them ([`Fnv1a`]).
    pub digest: u64,
}

impl StoreTile {
    /// The bit of [`StoreTile::level`] that names an imagery tile of a
    /// substitute store (`docs/explorations/imagery-layer-substitution.md`).
    /// Levels are below 32, so it was always clear: a pack baked without a
    /// substitute is the pack it was.
    pub const SUBSTITUTE: u8 = 0x80;

    /// The bits of [`StoreTile::level`] under [`StoreTile::SUBSTITUTE`]
    /// that say which substitute, by its place in the pack's ordered list:
    /// 0 — the first, `0x80 | level` alone — to 3.
    pub const SUBSTITUTE_INDEX: u8 = 0x60;

    /// How many substitutes a level can name.
    pub const SUBSTITUTES: usize = 4;

    /// The level a tile of substitute `index` at `level` is named by.
    pub fn substitute_level(level: u8, index: usize) -> u8 {
        debug_assert!(level < 32 && index < Self::SUBSTITUTES);
        Self::SUBSTITUTE | (((index as u8) << 5) & Self::SUBSTITUTE_INDEX) | (level & 0x1f)
    }

    /// Whether it is a tile of a substitute imagery store.
    pub fn is_substitute(&self) -> bool {
        self.level & Self::SUBSTITUTE != 0
    }

    /// The place of its substitute in the pack's list, for a substitute's
    /// tile.
    pub fn substitute_index(&self) -> Option<usize> {
        self.is_substitute()
            .then(|| usize::from((self.level & Self::SUBSTITUTE_INDEX) >> 5))
    }

    /// Its level in its store, the substitute's bits apart.
    pub fn store_level(&self) -> u8 {
        self.level & !(Self::SUBSTITUTE | Self::SUBSTITUTE_INDEX)
    }
}

/// One imagery tile of a drape, and where it lies on the terrain tile.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageryPlacement {
    pub tile: StoreTile,
    /// The part of the terrain tile's uv it covers: west, south, east, north.
    pub coverage: [f32; 4],
    /// uv of the imagery tile = uv of the terrain tile × scale + translation.
    pub translation: [f32; 2],
    pub scale: [f32; 2],
}

impl ImageryPlacement {
    /// The same imagery tile placed in a descendant terrain tile's uv
    /// square rather than its owner's, `uv` mapping the descendant's uv into
    /// the owner's: [`tuile_core::raster::Placement::through`], the one
    /// rule a tile wears an ancestor's drape by. `None` when it covers none
    /// of the descendant.
    pub fn through(&self, uv: tuile_core::budget::UvTransform) -> Option<Self> {
        let placed = tuile_core::raster::Placement {
            coverage: self.coverage,
            translation: self.translation,
            scale: self.scale,
        }
        .through(uv)?;
        Some(Self {
            tile: self.tile,
            coverage: placed.coverage,
            translation: placed.translation,
            scale: placed.scale,
        })
    }
}

/// Where a tile comes from in the tile store: enough to build its mesh and
/// compose its texture again from the store's own tiles.
#[derive(Debug, Clone, PartialEq)]
pub struct TileRefs {
    /// The terrain tile the mesh was built from — the tile itself, or the
    /// ancestor it was cut from where the source has none at its level.
    pub terrain: StoreTile,
    /// How deep the mesh's skirts hang, in metres.
    pub skirt_height: f32,
    /// The drape, bottom layer first.
    pub imagery: Vec<ImageryPlacement>,
    /// The side of the composed texture, in texels.
    pub composed_side: u32,
}

/// A tile's night drape as a frame takes it: one the pack holds already, or
/// one to add. Its identity is the drape's, as the loader that composed it
/// gives it: the same number the loader asks the pack about before it
/// composes the drape again.
#[derive(Debug, Clone, PartialEq)]
pub enum NightWorn {
    /// Held by the pack already, under this identity.
    Known { drape: u64 },
    /// To add: its identity, and where its tiles lie on the terrain tile.
    New {
        drape: u64,
        placements: Vec<ImageryPlacement>,
    },
    /// To add from a record the pack holds: an ancestor's night drape,
    /// held under the ancestor's tile and identity, worn through `uv` —
    /// the descendant's uv into the ancestor's — and recorded under
    /// `drape`. The tiles are the ancestor's, each placed in the tile's uv
    /// square ([`ImageryPlacement::through`]).
    Through {
        drape: u64,
        ancestor: HeldNight,
        uv: tuile_core::budget::UvTransform,
    },
}

/// A night drape a pack holds: the tile it was recorded for, and its
/// identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HeldNight {
    pub tile: u64,
    pub drape: u64,
}

impl NightWorn {
    /// Its identity.
    pub fn drape(&self) -> u64 {
        match self {
            NightWorn::Known { drape }
            | NightWorn::New { drape, .. }
            | NightWorn::Through { drape, .. } => *drape,
        }
    }
}

/// The index a frame writes for a tile with no night drape.
const NO_NIGHT: u32 = u32::MAX;

#[derive(Debug, thiserror::Error)]
pub enum PackError {
    #[error("not a tuile pack (bad magic)")]
    NotAPack,
    #[error("pack layout version {found}, this build reads {} to {}", READABLE.start(), READABLE.end())]
    Version { found: u32 },
    #[error("truncated: the {what} runs past the end of the file")]
    Truncated { what: &'static str },
    #[error("malformed table: {0}")]
    Malformed(String),
    #[error("this pack is a bake of scene {found}, and the scene is {wanted}")]
    WrongScene { found: String, wanted: String },
    #[error("frame {0} is not in this pack")]
    NoSuchFrame(u32),
    #[error(
        "no baked frame answers this camera: the nearest is frame {frame}, \
         {metres:.3} m and {radians:.6} rad away (tolerances {VIEW_TOLERANCE_M} m, \
         {VIEW_TOLERANCE_RAD} rad). The stage and the pack are not of the same shot."
    )]
    NoSuchView {
        frame: u32,
        metres: f64,
        radians: f64,
    },
    #[error("this pack holds no frames at all")]
    Empty,
    #[error(
        "the payloads are not the ones this pack was written with \
         (digest {found:016x}, expected {expected:016x}) — it was damaged in \
         transit or on disk"
    )]
    Corrupt { found: u64, expected: u64 },
    #[error("decompressing {what}: {source}")]
    Decompress {
        what: &'static str,
        #[source]
        source: lz4_flex::block::DecompressError,
    },
}

/// One tile's geometry and imagery, as the writer was handed it.
///
/// Owned, because this is what crosses into a bake: the fields mirror
/// `TuileTile` on the ABI so a round-trip is a comparison of like with like.
#[derive(Debug, Clone, PartialEq)]
pub struct BakedTile {
    pub id: u64,
    pub drape: u64,
    pub origin_ecef: [f64; 3],
    pub positions: Vec<u8>,
    pub normals: Vec<u8>,
    pub uvs: Vec<u8>,
    pub indices: Vec<u8>,
    pub vertex_count: u32,
    pub index_count: u32,
    pub base_color_factor: [f32; 4],
    pub texture: Option<Vec<u8>>,
    pub texture_format: TextureFormat,
    /// Where the tile comes from in the tile store, when the bake knows.
    pub refs: Option<TileRefs>,
}

/// One camera, twelve doubles — the same shape the ABI's `TuileViewState`
/// carries, and the key a frame is addressed by.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BakedView {
    pub position: [f64; 3],
    pub direction: [f64; 3],
    pub up: [f64; 3],
    pub viewport_px: [f64; 2],
    pub fovy_rad: f64,
}

impl BakedView {
    fn to_fb(self) -> fb::View {
        fb::View::new(
            self.position[0],
            self.position[1],
            self.position[2],
            self.direction[0],
            self.direction[1],
            self.direction[2],
            self.up[0],
            self.up[1],
            self.up[2],
            self.viewport_px[0],
            self.viewport_px[1],
            self.fovy_rad,
        )
    }

    fn from_fb(v: &fb::View) -> Self {
        Self {
            position: [v.px(), v.py(), v.pz()],
            direction: [v.dx(), v.dy(), v.dz()],
            up: [v.ux(), v.uy(), v.uz()],
            viewport_px: [v.vw(), v.vh()],
            fovy_rad: v.fovy(),
        }
    }

    /// How far this camera is from another, in metres.
    ///
    /// Position only. Orientation is checked separately because the two have
    /// different units and mixing them into one number makes the tolerance
    /// meaningless — and because a camera in the right place looking the wrong
    /// way is a different kind of mistake from a camera in the wrong place.
    fn metres_from(&self, other: &Self) -> f64 {
        let d = [
            self.position[0] - other.position[0],
            self.position[1] - other.position[1],
            self.position[2] - other.position[2],
        ];
        (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
    }

    /// The angle between where the two cameras look, in radians.
    fn radians_from(&self, other: &Self) -> f64 {
        let norm = |v: [f64; 3]| {
            let m = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            if m > 0.0 {
                [v[0] / m, v[1] / m, v[2] / m]
            } else {
                v
            }
        };
        let a = norm(self.direction);
        let b = norm(other.direction);
        (a[0] * b[0] + a[1] * b[1] + a[2] * b[2])
            .clamp(-1.0, 1.0)
            .acos()
    }
}

/// How far a render's camera may sit from a baked one and still be it.
///
/// Not zero, and the reason is worth stating: the camera does not travel from
/// the bake to the render as twelve doubles. It goes through a `.usda`
/// manifest as a transform matrix and comes back out of Hydra decomposed, so
/// the last bits do not survive. A metre is a thousand times looser than that
/// round trip needs and a thousand times tighter than the gap between two
/// frames of any real shot, which is what makes the match unambiguous.
pub const VIEW_TOLERANCE_M: f64 = 1.0;
/// Likewise for where it looks: a milliradian is far below what a decomposition
/// loses and far above nothing.
pub const VIEW_TOLERANCE_RAD: f64 = 1.0e-3;

/// Builds a pack. Payloads are compressed here, on the machine that has time.
pub struct PackWriter {
    /// The layout version being written: [`VERSION`], unless a test asked for
    /// an older one.
    version: u32,
    scene_digest: String,
    culling: String,
    render_origin: [f64; 3],
    /// The deduplicated pool, in insertion order; `index` maps identity to
    /// position so a tile seen on forty frames is stored once.
    ///
    /// **Metadata only.** The pixels and the vertices are compressed on the
    /// way in and pushed straight into `blob`; what survives here is five
    /// [`fb::Block`]s and a handful of scalars — sixty-odd bytes a tile,
    /// whatever the tile weighs.
    tiles: Vec<StoredTile>,
    index: std::collections::HashMap<(u64, u64), u32>,
    frames: Vec<(u32, BakedView, Vec<u32>)>,
    /// Each frame's night drapes, beside `frames`: one index a tile into
    /// `night_drapes`, or [`NO_NIGHT`].
    frame_night: Vec<Vec<u32>>,
    /// The deduplicated pool of night drapes, by `(id, drape)` as `tiles`.
    night_drapes: Vec<(u64, u64, Vec<ImageryPlacement>)>,
    night_index: std::collections::HashMap<(u64, u64), u32>,
    blob: BlobSink,
    /// La première erreur d'écriture du blob, gardée pour être rendue par
    /// `finish_to`. Voir [`PackWriter::put`].
    spill_error: Option<std::io::Error>,
    /// What the tiles carry, and the store layers references are into.
    content: Content,
    terrain_layer: String,
    imagery_layer: String,
    /// The store's layer of the night lights, empty for none.
    night_layer: String,
    /// The store's layers of the imagery's substitutes, in order; empty for
    /// none.
    substitute_layers: Vec<String>,
    /// What relief this was baked with ([`Relief`]); unsaid unless the bake
    /// names it.
    relief: Relief,
}

/// One tile, once its payloads are already in the blob.
struct StoredTile {
    id: u64,
    drape: u64,
    origin_ecef: [f64; 3],
    vertex_count: u32,
    index_count: u32,
    base_color_factor: [f32; 4],
    /// The geometry's four blocks: positions, normals, uvs, indices. `None`
    /// in a pack of references.
    geometry: Option<[fb::Block; 4]>,
    texture: Option<fb::Block>,
    texture_format: TextureFormat,
    /// Where the tile comes from: metadata too — a few dozen bytes a layer —
    /// and boxed, so that a tile without any costs a pointer.
    refs: Option<Box<TileRefs>>,
}

/// The compressed payloads, spilled as they are produced.
///
/// # Why there is only one of these
///
/// The blob used to be built in one go at the end, and the cost of that was
/// not one copy but three, all live at the same instant: every tile held
/// **decompressed** until `finish`, then the whole blob compressed beside it,
/// then a third buffer concatenating table and blob before a single
/// `fs::write`. The peak was roughly three times the finished pack, on a
/// machine that has to hold the tile cache as well; a minute of film did not
/// fit in sixteen gigabytes.
///
/// The offsets a [`fb::Block`] carries are relative to the start of the blob,
/// so they never depended on the table's size — nothing ever required the blob
/// to be in memory. Writing it out as it is produced makes the peak
/// independent of how long the bake is: 1440 frames cost the resident bytes
/// that 48 cost.
///
/// An in-memory variant existed beside this one for a few minutes and was
/// removed on purpose. Two paths mean the short one is the one the tests
/// exercise and the long one is the one that runs in anger — which is the
/// arrangement that let the peak go unnoticed in the first place.
///
/// So there is one sink, and what differs from a host to another is only where
/// its bytes rest ([`Spill`]): offsets, digest and errors are computed here for
/// every one of them.
struct BlobSink {
    spill: Box<dyn Spill + Send>,
    len: u64,
    /// FNV-1a folded in as the bytes go past, because `blob_digest` is over
    /// the whole blob and there is no longer a whole blob to hash.
    digest: u64,
}

/// Where a pack's blob rests between a tile's arrival and the pack's end:
/// a file on a machine that has one ([`PackWriter::new`]), nowhere for a pack that
/// has no payload ([`NoPayload`]).
pub trait Spill {
    /// Takes `bytes` after those already taken.
    fn push(&mut self, bytes: &[u8]) -> std::io::Result<()>;

    /// Hands everything taken to `out`, in order, gives up the storage, and
    /// says how many bytes that was. Never by holding them all at once: not
    /// holding the blob is what a spill is for.
    fn drain_into(self: Box<Self>, out: &mut dyn std::io::Write) -> std::io::Result<u64>;
}

/// The spill of a pack that carries no payload ([`Content::References`]): it
/// holds nothing, and refuses the first byte. What a host without a disk
/// bakes through, its memory bounded by what it cannot be given.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoPayload;

impl Spill for NoPayload {
    fn push(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        Err(std::io::Error::other(
            "this pack is written without storage for payloads: only references into the \
             tile store can go into it",
        ))
    }

    fn drain_into(self: Box<Self>, _out: &mut dyn std::io::Write) -> std::io::Result<u64> {
        Ok(0)
    }
}

/// A spill in a file beside the pack.
struct FileSpill {
    file: std::io::BufWriter<std::fs::File>,
    path: std::path::PathBuf,
}

impl FileSpill {
    fn create(path: std::path::PathBuf) -> std::io::Result<Self> {
        let file = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&path)?);
        Ok(Self { file, path })
    }
}

impl Spill for FileSpill {
    fn push(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write as _;
        self.file.write_all(bytes)
    }

    /// Read back a megabyte at a time and removed. Never mapped, never
    /// slurped: the point of spilling was to stop holding the blob, and
    /// slurping it here would give every byte back at the worst moment.
    fn drain_into(self: Box<Self>, out: &mut dyn std::io::Write) -> std::io::Result<u64> {
        use std::io::Write as _;
        let Self { mut file, path } = *self;
        file.flush()?;
        drop(file);
        let mut source = std::io::BufReader::with_capacity(1 << 20, std::fs::File::open(&path)?);
        let copied = std::io::copy(&mut source, out)?;
        drop(source);
        // Best effort: a leftover temporary is untidy; a failed bake that also
        // fails to clean up is not worse than the failure.
        let _ = std::fs::remove_file(&path);
        Ok(copied)
    }
}

impl BlobSink {
    fn new(spill: Box<dyn Spill + Send>) -> Self {
        Self {
            spill,
            len: 0,
            digest: FNV_OFFSET,
        }
    }

    fn len(&self) -> u64 {
        self.len
    }

    fn push(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.spill.push(bytes)?;
        self.len += bytes.len() as u64;
        self.digest = fnv1a_fold(self.digest, bytes);
        Ok(())
    }

    fn digest(&self) -> u64 {
        self.digest
    }

    /// Hands the blob to `out` and gives up its storage.
    fn drain_into(self, out: &mut dyn std::io::Write) -> std::io::Result<u64> {
        let copied = self.spill.drain_into(out)?;
        if copied != self.len {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("blob spill is {copied} bytes, expected {}", self.len),
            ));
        }
        Ok(copied)
    }
}

/// Une texture de ce format porte-t-elle déjà sa propre compression ?
///
/// La seule fonction qui décide, lue par l'écriture ET par la lecture. Il n'y
/// a pas de champ pour redire ce que `Tile.texture_format` dit déjà : un
/// second champ serait une valeur en double, donc deux choses à garder
/// d'accord.
///
/// Mesuré sur une cuisson de 24 frames en septembre 2026 : le LZ4 sur des PNG
/// rend le pack **plus gros** de 0,2 %, et les textures y font 94 % des
/// octets. On payait donc une compression à la cuisson et une décompression à
/// chaque lecture pour perdre de la place. La géométrie, elle, garde de la
/// structure à exploiter : 26 % sur les indices, 48 % sur les normales.
fn carries_its_own_compression(format: TextureFormat) -> bool {
    match format {
        // PNG, c'est-à-dire du DEFLATE.
        TextureFormat::Png => true,
        _ => false,
    }
}

impl PackWriter {
    /// A writer that keeps its blob in `blob_path` while it fills.
    ///
    /// The path is required, not optional: see `BlobSink`. It is removed by
    /// [`PackWriter::finish_to`]; a bake that dies before then leaves it
    /// behind, which is the right trade — a stray temporary is cheap, and a
    /// crashed bake is worth inspecting.
    pub fn new(
        scene_digest: impl Into<String>,
        render_origin: [f64; 3],
        blob_path: impl Into<std::path::PathBuf>,
    ) -> std::io::Result<Self> {
        let spill = FileSpill::create(blob_path.into())?;
        Ok(Self::with_spill(
            scene_digest,
            render_origin,
            Box::new(spill),
        ))
    }

    /// A writer that keeps its blob in `spill` while it fills: what
    /// [`PackWriter::new`] is with a file, for a host that has none.
    pub fn with_spill(
        scene_digest: impl Into<String>,
        render_origin: [f64; 3],
        spill: Box<dyn Spill + Send>,
    ) -> Self {
        Self {
            scene_digest: scene_digest.into(),
            // The honest default. A writer that says nothing about how it
            // culled has to be assumed to have culled the usual way, and
            // `culling` is what a reader complains about.
            culling: "full".into(),
            version: EMBEDDED_VERSION,
            render_origin,
            tiles: Vec::new(),
            index: std::collections::HashMap::new(),
            frames: Vec::new(),
            frame_night: Vec::new(),
            night_drapes: Vec::new(),
            night_index: std::collections::HashMap::new(),
            blob: BlobSink::new(spill),
            spill_error: None,
            content: Content::Embedded,
            terrain_layer: String::new(),
            imagery_layer: String::new(),
            night_layer: String::new(),
            substitute_layers: Vec::new(),
            relief: Relief::unsaid(),
        }
    }

    /// States how the selection was culled while this was baked.
    ///
    /// **Read this before baking anything with it set to something else.** A
    /// pack freezes its selection. If the traversal that produced it left a
    /// patch of ground unselected, that patch is bare in every render made
    /// from the pack, for ever, and nothing downstream reports it — a count of
    /// tiles is blind to ground nobody selected. Recording how the cull was
    /// configured is what stops a pack baked under a known-imperfect cull from
    /// later passing for a good one.
    pub fn culling(mut self, how: impl Into<String>) -> Self {
        self.culling = how.into();
        self
    }

    /// Names the scene once its poses are all known.
    ///
    /// A bake whose poses are decided frame by frame — each camera lifted over
    /// the ground it has just loaded — cannot name its scene up front, since
    /// the name is taken over the poses. The name is only written by
    /// [`PackWriter::finish_to`], so setting it any time before is enough.
    pub fn set_scene_digest(&mut self, scene_digest: impl Into<String>) {
        self.scene_digest = scene_digest.into();
    }

    /// Whether this identity is already stored, and so needs no bytes.
    ///
    /// A camera orbit re-selects nearly the same tiles every frame, and every
    /// one of them arrives here already held. Asking first lets a caller skip
    /// building the tile at all — the PNG, the four geometry buffers — instead
    /// of building it so that [`PackWriter::frame`] can drop it. See
    /// [`FrameWriter::push_known`].
    pub fn holds(&self, id: u64, drape: u64) -> bool {
        self.index.contains_key(&(id, drape))
    }

    /// Opens a frame that takes its tiles **one at a time**.
    ///
    /// [`PackWriter::frame`] wants every tile of the frame at once, so a caller
    /// builds them all into a vector first: for one frame that is every PNG and
    /// every geometry buffer of the selection, alive together, on top of the
    /// frame they were built from. The writer does not need them together — it
    /// compresses and spills each one as it arrives — so this hands them over
    /// as they are made and the peak becomes one tile.
    ///
    /// It also lets the caller propagate an error from the middle of a frame,
    /// which an `IntoIterator<Item = BakedTile>` cannot.
    pub fn begin_frame(&mut self, frame: u32, view: BakedView) -> FrameWriter<'_> {
        FrameWriter {
            writer: self,
            frame,
            view,
            refs: Vec::new(),
            night: Vec::new(),
        }
    }

    /// Where tile `id`'s night drape `night` is in the pool: added when it
    /// is new, found when it is known. `None` for a known one the pool does
    /// not hold.
    fn intern_night(&mut self, id: u64, night: NightWorn) -> Option<u32> {
        let key = (id, night.drape());
        if let Some(&at) = self.night_index.get(&key) {
            return Some(at);
        }
        let (drape, placements) = match night {
            NightWorn::Known { .. } => return None,
            NightWorn::New { drape, placements } => (drape, placements),
            NightWorn::Through {
                drape,
                ancestor,
                uv,
            } => (drape, self.night_through(ancestor, uv)?),
        };
        let at = self.night_drapes.len() as u32;
        self.night_index.insert(key, at);
        self.night_drapes.push((id, drape, placements));
        Some(at)
    }

    /// The tiles of the night drape `ancestor` the pack holds, each placed
    /// through `uv` in a descendant's uv square: `None` when the pack does
    /// not hold it.
    fn night_through(
        &self,
        ancestor: HeldNight,
        uv: tuile_core::budget::UvTransform,
    ) -> Option<Vec<ImageryPlacement>> {
        let &at = self.night_index.get(&(ancestor.tile, ancestor.drape))?;
        let (_, _, placements) = &self.night_drapes[at as usize];
        Some(placements.iter().filter_map(|p| p.through(uv)).collect())
    }

    /// Makes this a pack of references into the tile store's `terrain` and
    /// `imagery` layers — alone ([`Content::References`]) or beside the
    /// payloads ([`Content::Both`]) — written as [`VERSION`]. Tiles pushed
    /// without [`BakedTile::refs`] are then tiles the store cannot give back,
    /// and [`PackWriter::finish_to`] refuses a pack of references that has
    /// any. Call before the first tile.
    pub fn with_content(mut self, content: Content, terrain: &str, imagery: &str) -> Self {
        self.content = content;
        self.terrain_layer = terrain.to_string();
        self.imagery_layer = imagery.to_string();
        self.version = if content == Content::Embedded {
            EMBEDDED_VERSION
        } else {
            VERSION
        };
        self
    }

    /// Names the tile store's layer of the night lights a render lays under
    /// a physical atmosphere; empty for none. Kept by a pack of references
    /// only: one that embeds its tiles has no store to read them from.
    pub fn with_night_layer(mut self, layer: &str) -> Self {
        self.night_layer = layer.to_string();
        self
    }

    /// Names the tile store's layers of the imagery's substitutes, in the
    /// order a reference's [`StoreTile::substitute_index`] counts them;
    /// empty for none, and then the pack is the pack it always was. Kept by
    /// a pack of references only.
    pub fn with_substitute_layers(mut self, layers: &[String]) -> Self {
        self.substitute_layers = layers.to_vec();
        self
    }

    /// Names what relief this is the bake of ([`Relief`]), so a render says
    /// what it drew and a person bakes the same thing again.
    ///
    /// Kept by every pack, whether it embeds its tiles or refers to the
    /// store: an embedded pack is exactly the one whose store layers say
    /// nothing, and it is the one that most needs to say this. Left unsaid,
    /// the pack is the pack it always was.
    pub fn with_relief(mut self, relief: Relief) -> Self {
        self.relief = relief;
        self
    }

    /// Writes an older layout instead of the current one. For tests of the
    /// readers: nothing bakes an old pack on purpose.
    #[doc(hidden)]
    pub fn as_version(mut self, version: u32) -> Self {
        self.version = version;
        self
    }

    /// Adds one frame's selection, deduplicating tiles against every frame
    /// already added.
    pub fn frame(
        &mut self,
        frame: u32,
        view: BakedView,
        tiles: impl IntoIterator<Item = BakedTile>,
    ) {
        let mut open = self.begin_frame(frame, view);
        for tile in tiles {
            open.push(tile);
        }
        open.end();
    }

    /// Stores one tile if it is new, and says where it landed.
    fn intern(&mut self, tile: BakedTile) -> u32 {
        {
            let key = (tile.id, tile.drape);
            let at = match self.index.get(&key) {
                Some(&at) => at,
                None => {
                    let at = self.tiles.len() as u32;
                    self.index.insert(key, at);
                    // Compressé et déversé ICI, pas à la fin. C'est ce qui
                    // rend le pic indépendant de la longueur du film : une
                    // tuile qui vient d'entrer ne pèse plus que ses cinq
                    // blocs dès la ligne suivante.
                    let embeds = self.content != Content::References;
                    let stored = StoredTile {
                        id: tile.id,
                        drape: tile.drape,
                        origin_ecef: tile.origin_ecef,
                        vertex_count: tile.vertex_count,
                        index_count: tile.index_count,
                        base_color_factor: tile.base_color_factor,
                        // La géométrie garde de la structure à exploiter —
                        // 26 à 48 % mesurés. L'image, elle, porte déjà son
                        // propre codec.
                        geometry: embeds.then(|| {
                            [
                                self.put(&tile.positions, true),
                                self.put(&tile.normals, true),
                                self.put(&tile.uvs, true),
                                self.put(&tile.indices, true),
                            ]
                        }),
                        texture: tile.texture.as_deref().filter(|_| embeds).map(|t| {
                            let as_produced = self.version >= 2
                                && carries_its_own_compression(tile.texture_format);
                            self.put(t, !as_produced)
                        }),
                        texture_format: tile.texture_format,
                        // A pack that only embeds says nothing of the store.
                        refs: tile
                            .refs
                            .filter(|_| self.content != Content::Embedded)
                            .map(Box::new),
                    };
                    self.tiles.push(stored);
                    at
                }
            };
            at
        }
    }

    /// Compresses one payload into the blob and describes where it landed.
    ///
    /// An I/O error is recorded rather than returned, so that `frame` keeps
    /// its infallible signature: a bake that cannot write its blob is going to
    /// fail, but it should fail once, at [`PackWriter::finish_to`], with the
    /// error that caused it — not by poisoning every call that follows.
    fn put(&mut self, bytes: &[u8], compress: bool) -> fb::Block {
        let offset = self.blob.len();
        let compressed;
        let stored: &[u8] = if compress {
            compressed = lz4_flex::block::compress(bytes);
            &compressed
        } else {
            bytes
        };
        let block = fb::Block::new(offset, stored.len() as u32, bytes.len() as u32);
        if let Err(e) = self.blob.push(stored) {
            if self.spill_error.is_none() {
                self.spill_error = Some(e);
            }
        }
        block
    }

    /// Writes the pack to `path`, streaming the blob rather than copying it.
    ///
    /// Two passes by construction: the blob region is built first, because a
    /// [`fb::Block`] cannot be written until its offset and its compressed
    /// length are known.
    ///
    /// The table is small — identities, offsets, and one `u32` per tile per
    /// frame — so it is built in memory as before. The blob is not: it is
    /// handed straight from wherever it was accumulated to the output file, a
    /// megabyte at a time. Nothing ever holds two copies.
    pub fn finish_to(self, path: impl AsRef<std::path::Path>) -> std::io::Result<u64> {
        let path = path.as_ref();
        let mut file = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(path)?);
        let written = self.finish_into(&mut file)?;
        use std::io::Write as _;
        file.flush()?;
        Ok(written)
    }
}

/// One frame being filled, tile by tile.
///
/// Dropping it without calling [`FrameWriter::end`] discards the frame rather
/// than recording a half one: a pack whose frame is missing tiles renders bare
/// ground and reports success, which is the single thing this format must never
/// do.
pub struct FrameWriter<'a> {
    writer: &'a mut PackWriter,
    frame: u32,
    view: BakedView,
    refs: Vec<u32>,
    /// One a tile of `refs`: its night drape's index, or [`NO_NIGHT`].
    night: Vec<u32>,
}

impl FrameWriter<'_> {
    /// Whether this identity is already stored. See [`PackWriter::holds`].
    pub fn holds(&self, id: u64, drape: u64) -> bool {
        self.writer.holds(id, drape)
    }

    /// Records a tile the pack already holds, carrying no bytes for it.
    ///
    /// Returns `false` — and records nothing — when the identity is not there,
    /// which can only mean the caller asked [`FrameWriter::holds`] about one
    /// tile and pushed another. Silently dropping it would leave a frame short
    /// of ground, so the caller is told.
    #[must_use]
    pub fn push_known(&mut self, id: u64, drape: u64) -> bool {
        self.push_known_wearing(id, drape, None)
    }

    /// [`Self::push_known`], the tile wearing `night`. Returns `false`, and
    /// records nothing, when the tile, a known night drape or the ancestor's
    /// a night drape is worn through is not there.
    #[must_use]
    pub fn push_known_wearing(&mut self, id: u64, drape: u64, night: Option<NightWorn>) -> bool {
        let Some(&at) = self.writer.index.get(&(id, drape)) else {
            return false;
        };
        let Some(night) = self.night_of(id, night) else {
            return false;
        };
        self.refs.push(at);
        self.night.push(night);
        true
    }

    /// Adds one tile, compressing and spilling it now.
    pub fn push(&mut self, tile: BakedTile) {
        let at = self.writer.intern(tile);
        self.refs.push(at);
        self.night.push(NO_NIGHT);
    }

    /// [`Self::push`], the tile wearing `night`. Returns `false`, and
    /// records nothing of the frame, when a known night drape, or the
    /// ancestor's a night drape is worn through, is not there.
    #[must_use]
    pub fn push_wearing(&mut self, tile: BakedTile, night: Option<NightWorn>) -> bool {
        let Some(night) = self.night_of(tile.id, night) else {
            return false;
        };
        let at = self.writer.intern(tile);
        self.refs.push(at);
        self.night.push(night);
        true
    }

    /// The index tile `id` records for `night`: [`NO_NIGHT`] for none,
    /// `None` for a known one, or one through an ancestor's, the pack does
    /// not hold.
    fn night_of(&mut self, id: u64, night: Option<NightWorn>) -> Option<u32> {
        match night {
            None => Some(NO_NIGHT),
            Some(night) => self.writer.intern_night(id, night),
        }
    }

    /// Closes the frame and records it.
    pub fn end(self) {
        self.writer.frames.push((self.frame, self.view, self.refs));
        self.writer.frame_night.push(self.night);
    }
}

impl PackWriter {
    /// Writes the pack into `out` and says how many bytes that was: the one
    /// serialiser, which [`PackWriter::finish_to`] points at a file. Nothing
    /// is flushed: `out` is the caller's.
    pub fn finish_into(mut self, out: &mut dyn std::io::Write) -> std::io::Result<u64> {
        // A blob that could not be written is a pack with holes in it, and it
        // would pass every check a reader makes — the table would describe
        // payloads that are not there. It fails here, once, with the error
        // that actually happened.
        if let Some(e) = self.spill_error.take() {
            return Err(e);
        }
        // A pack of references with a tile that refers to nothing is a frame
        // short of ground, found out at render time. It is refused here.
        if self.content == Content::References {
            if let Some(tile) = self.tiles.iter().find(|t| t.refs.is_none()) {
                return Err(std::io::Error::other(format!(
                    "tile {} has no reference into the tile store, and this pack embeds nothing",
                    tile.id
                )));
            }
        }

        let mut fbb = flatbuffers::FlatBufferBuilder::with_capacity(1 << 20);
        let tiles: Vec<_> = self
            .tiles
            .iter()
            .map(|tile| {
                let origin = fbb.create_vector(&tile.origin_ecef);
                let factor = fbb.create_vector(&tile.base_color_factor);
                let imagery = tile.refs.as_ref().map(|refs| {
                    let placed: Vec<fb::ImageryRef> =
                        refs.imagery.iter().map(placement_to_fb).collect();
                    fbb.create_vector(&placed)
                });
                let mut b = fb::TileBuilder::new(&mut fbb);
                b.add_id(tile.id);
                b.add_drape(tile.drape);
                b.add_origin_ecef(origin);
                b.add_vertex_count(tile.vertex_count);
                b.add_index_count(tile.index_count);
                b.add_base_color_factor(factor);
                if let Some([positions, normals, uvs, indices]) = tile.geometry.as_ref() {
                    b.add_positions(positions);
                    b.add_normals(normals);
                    b.add_uvs(uvs);
                    b.add_indices(indices);
                }
                if let Some(tex) = tile.texture.as_ref() {
                    b.add_texture(tex);
                }
                b.add_texture_format(tile.texture_format);
                if let Some(refs) = tile.refs.as_ref() {
                    b.add_terrain(&store_tile_to_fb(&refs.terrain));
                    b.add_skirt_height(refs.skirt_height);
                    b.add_composed_side(refs.composed_side);
                }
                if let Some(imagery) = imagery {
                    b.add_imagery(imagery);
                }
                b.finish()
            })
            .collect();
        let tiles = fbb.create_vector(&tiles);

        // Night drapes are written only by a pack that has one: a pack
        // without is, byte for byte, what it was before they existed.
        let has_night = self.content != Content::Embedded && !self.night_drapes.is_empty();
        let frames: Vec<_> = self
            .frames
            .iter()
            .zip(&self.frame_night)
            .map(|((n, view, refs), night)| {
                let refs = fbb.create_vector(refs);
                let night = has_night.then(|| fbb.create_vector(night));
                let view = view.to_fb();
                let mut b = fb::FrameBuilder::new(&mut fbb);
                b.add_frame(*n);
                b.add_tiles(refs);
                b.add_view(&view);
                if let Some(night) = night {
                    b.add_night(night);
                }
                b.finish()
            })
            .collect();
        let frames = fbb.create_vector(&frames);
        let night_drapes = has_night.then(|| {
            let drapes: Vec<_> = self
                .night_drapes
                .iter()
                .map(|(id, drape, placements)| {
                    let placed: Vec<fb::ImageryRef> =
                        placements.iter().map(placement_to_fb).collect();
                    let placed = fbb.create_vector(&placed);
                    let mut b = fb::NightDrapeBuilder::new(&mut fbb);
                    b.add_id(*id);
                    b.add_drape(*drape);
                    b.add_placements(placed);
                    b.finish()
                })
                .collect();
            fbb.create_vector(&drapes)
        });

        let blob_digest = self.blob.digest();
        let digest = fbb.create_string(&self.scene_digest);
        let culling = fbb.create_string(&self.culling);
        let origin = fbb.create_vector(&self.render_origin);
        let terrain_layer = fbb.create_string(&self.terrain_layer);
        let imagery_layer = fbb.create_string(&self.imagery_layer);
        let night_layer =
            (!self.night_layer.is_empty()).then(|| fbb.create_string(&self.night_layer));
        let substitute_layers = (!self.substitute_layers.is_empty()).then(|| {
            let names: Vec<_> = self
                .substitute_layers
                .iter()
                .map(|l| fbb.create_string(l))
                .collect();
            fbb.create_vector(&names)
        });
        // What it was baked with, beside the tiles and whatever they carry:
        // an embedded pack says it too, and is the one with no store layer
        // to say it for it.
        let relief =
            (!self.relief.ground.is_empty()).then(|| fbb.create_string(&self.relief.ground));
        let surveyed = (!self.relief.surveyed.is_empty()).then(|| {
            let names: Vec<_> = self
                .relief
                .surveyed
                .iter()
                .map(|s| fbb.create_string(s))
                .collect();
            fbb.create_vector(&names)
        });
        let first = self.frames.first().map_or(0, |(n, _, _)| *n);
        let last = self.frames.last().map_or(0, |(n, _, _)| *n);
        let mut b = fb::PackBuilder::new(&mut fbb);
        b.add_version(self.version);
        b.add_scene_digest(digest);
        b.add_blob_digest(blob_digest);
        b.add_first_frame(first);
        b.add_last_frame(last);
        b.add_render_origin(origin);
        b.add_culling(culling);
        b.add_tiles(tiles);
        b.add_frames(frames);
        if let Some(ground) = relief {
            b.add_relief(ground);
        }
        if let Some(names) = surveyed {
            b.add_surveyed(names);
        }
        if self.content != Content::Embedded {
            b.add_content(self.content);
            b.add_terrain_layer(terrain_layer);
            b.add_imagery_layer(imagery_layer);
            if let Some(night) = night_layer {
                b.add_night_layer(night);
            }
            if let Some(layers) = substitute_layers {
                b.add_substitute_layers(layers);
            }
            if let Some(drapes) = night_drapes {
                b.add_night_drapes(drapes);
            }
        }
        let root = b.finish();
        fbb.finish(root, Some("TUIL"));
        let table = fbb.finished_data();

        out.write_all(MAGIC)?;
        out.write_all(&(table.len() as u64).to_le_bytes())?;
        out.write_all(table)?;
        let blob_len = self.blob.drain_into(out)?;
        Ok(MAGIC.len() as u64 + 8 + table.len() as u64 + blob_len)
    }
}

fn store_tile_to_fb(tile: &StoreTile) -> fb::TerrainRef {
    fb::TerrainRef::new(tile.x, tile.y, tile.level, tile.digest)
}

fn placement_to_fb(p: &ImageryPlacement) -> fb::ImageryRef {
    fb::ImageryRef::new(
        p.tile.x,
        p.tile.y,
        p.tile.level,
        p.coverage[0],
        p.coverage[1],
        p.coverage[2],
        p.coverage[3],
        p.translation[0],
        p.translation[1],
        p.scale[0],
        p.scale[1],
        p.tile.digest,
    )
}

/// Where a tile comes from in the tile store, when its pack says.
pub fn refs_of(tile: &fb::Tile<'_>) -> Option<TileRefs> {
    let terrain = tile.terrain()?;
    Some(TileRefs {
        terrain: StoreTile {
            level: terrain.level(),
            x: terrain.x(),
            y: terrain.y(),
            digest: terrain.digest(),
        },
        skirt_height: tile.skirt_height(),
        imagery: placements_of(tile.imagery()),
        composed_side: tile.composed_side(),
    })
}

/// The placements of a vector of [`fb::ImageryRef`]; none when it is absent.
fn placements_of(placed: Option<flatbuffers::Vector<'_, fb::ImageryRef>>) -> Vec<ImageryPlacement> {
    placed
        .map(|placed| {
            placed
                .iter()
                .map(|p| ImageryPlacement {
                    tile: StoreTile {
                        level: p.level(),
                        x: p.x(),
                        y: p.y(),
                        digest: p.digest(),
                    },
                    coverage: [p.cover_w(), p.cover_s(), p.cover_e(), p.cover_n()],
                    translation: [p.translate_u(), p.translate_v()],
                    scale: [p.scale_u(), p.scale_v()],
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A pack, read in place.
///
/// Borrows the bytes: hand it a `mmap`, a `Vec`, or a slice of either. Nothing
/// is copied until [`Pack::payload`] is asked for one.
pub struct Pack<'a> {
    root: fb::Pack<'a>,
    blobs: &'a [u8],
}

impl<'a> Pack<'a> {
    pub fn open(bytes: &'a [u8]) -> Result<Self, PackError> {
        if bytes.len() < MAGIC.len() + 8 || &bytes[..MAGIC.len()] != MAGIC {
            return Err(PackError::NotAPack);
        }
        let mut len = [0u8; 8];
        len.copy_from_slice(&bytes[MAGIC.len()..MAGIC.len() + 8]);
        let table_len = u64::from_le_bytes(len) as usize;
        let start = MAGIC.len() + 8;
        let end = start
            .checked_add(table_len)
            .filter(|e| *e <= bytes.len())
            .ok_or(PackError::Truncated { what: "table" })?;
        let root = fb::root_as_pack(&bytes[start..end])
            .map_err(|e| PackError::Malformed(e.to_string()))?;
        if !READABLE.contains(&root.version()) {
            return Err(PackError::Version {
                found: root.version(),
            });
        }
        let blobs = &bytes[end..];
        // Once, at open. A payload that arrives bent does not reliably fail to
        // decompress — it can hand back plausible bytes, and a renderer then
        // draws slightly wrong ground and reports success. Byte-for-byte
        // comparison downstream cannot see it either, because both sides of
        // such a comparison read the same damaged file.
        //
        // **Once really does mean once.** FNV-1a is a byte-at-a-time fold with
        // a carried dependency: it does not vectorise, and it costs seconds per
        // gigabyte. Charging it again on every frame is a toll that grows with
        // the pack — see [`Pack::reopen`], which exists because that toll was
        // being paid 24 times a second.
        let expected = root.blob_digest();
        let found = fnv1a(blobs);
        if found != expected {
            return Err(PackError::Corrupt { found, expected });
        }
        Ok(Self { root, blobs })
    }

    /// Reopens bytes this process has already verified.
    ///
    /// Same parsing and the same version check — the table is read in place,
    /// so this is a handful of bounds checks — but **no digest**. It is for
    /// the caller who verified the very same buffer with [`Pack::open`] and
    /// has held it, unmodified, ever since.
    ///
    /// # Why it exists
    ///
    /// A packed render opened the pack once per frame, and every one of those
    /// opens re-folded FNV-1a over the whole blob. On a 2.4 GB pack that is
    /// seconds of pure CPU per frame, spent proving again what was proved at
    /// startup about bytes nobody could have touched. Integrity is a property
    /// of the bytes when they arrive, not of how often they are looked at.
    ///
    /// Never point this at a file that could have changed, at a mapping shared
    /// with a writer, or at bytes that have crossed a wire since they were
    /// checked: use [`Pack::open`] for those, which is why it is the one with
    /// the plain name.
    pub fn reopen(bytes: &'a [u8]) -> Result<Self, PackError> {
        if bytes.len() < MAGIC.len() + 8 || &bytes[..MAGIC.len()] != MAGIC {
            return Err(PackError::NotAPack);
        }
        let mut len = [0u8; 8];
        len.copy_from_slice(&bytes[MAGIC.len()..MAGIC.len() + 8]);
        let table_len = u64::from_le_bytes(len) as usize;
        let start = MAGIC.len() + 8;
        let end = start
            .checked_add(table_len)
            .filter(|e| *e <= bytes.len())
            .ok_or(PackError::Truncated { what: "table" })?;
        let root = fb::root_as_pack(&bytes[start..end])
            .map_err(|e| PackError::Malformed(e.to_string()))?;
        if !READABLE.contains(&root.version()) {
            return Err(PackError::Version {
                found: root.version(),
            });
        }
        Ok(Self {
            root,
            blobs: &bytes[end..],
        })
    }

    /// Parses the table alone: `head` is the file up to [`blob_start`], and
    /// the blob region is not in hand.
    ///
    /// This is how a pack is read **in place, remotely**: a browser holds the
    /// file as a `Blob` (or behind an HTTP server) and fetches only the byte
    /// ranges of the tiles a frame brings in — see [`Pack::span_of`] and
    /// [`Pack::payload_in`]. Nothing about the blob region is verified here;
    /// a reader that downloads the whole file folds [`Fnv1a`] over it on the
    /// way in and compares with [`Pack::blob_digest`].
    pub fn open_table(head: &'a [u8]) -> Result<Self, PackError> {
        let start = blob_start(head)? as usize;
        if head.len() < start {
            return Err(PackError::Truncated { what: "table" });
        }
        let root = fb::root_as_pack(&head[MAGIC.len() + 8..start])
            .map_err(|e| PackError::Malformed(e.to_string()))?;
        if !READABLE.contains(&root.version()) {
            return Err(PackError::Version {
                found: root.version(),
            });
        }
        Ok(Self { root, blobs: &[] })
    }

    /// What the blob region must digest to.
    pub fn blob_digest(&self) -> u64 {
        self.root.blob_digest()
    }

    /// The bytes of the blob region a tile's payloads occupy, from the start
    /// of that region. The bake writes a tile's blocks together, so this is
    /// one short range, and tiles that entered the bake together sit side by
    /// side — a frame's newcomers coalesce into few requests.
    pub fn span_of(&self, tile: &fb::Tile<'a>) -> Option<std::ops::Range<u64>> {
        let blocks = [
            tile.positions(),
            tile.normals(),
            tile.uvs(),
            tile.indices(),
            tile.texture(),
        ];
        let mut span: Option<std::ops::Range<u64>> = None;
        for b in blocks.into_iter().flatten() {
            let (a, z) = (b.offset(), b.offset() + u64::from(b.stored()));
            span = Some(match span {
                Some(r) => r.start.min(a)..r.end.max(z),
                None => a..z,
            });
        }
        span
    }

    /// [`Pack::payload`], from a span of the blob region the caller fetched:
    /// `bytes` are the region's bytes starting at blob offset `at`.
    pub fn payload_in(
        &self,
        block: &fb::Block,
        at: u64,
        bytes: &[u8],
        what: &'static str,
    ) -> Result<Vec<u8>, PackError> {
        let stored = Self::stored_in(block, at, bytes, what)?;
        lz4_flex::block::decompress(stored, block.raw() as usize)
            .map_err(|source| PackError::Decompress { what, source })
    }

    /// [`Pack::texture`], from a fetched span (see [`Pack::payload_in`]).
    pub fn texture_in(
        &self,
        tile: &fb::Tile<'a>,
        at: u64,
        bytes: &[u8],
    ) -> Result<Vec<u8>, PackError> {
        let Some(block) = tile.texture() else {
            return Ok(Vec::new());
        };
        if self.stores_textures_as_produced() && carries_its_own_compression(tile.texture_format())
        {
            return Ok(Self::stored_in(block, at, bytes, "texture")?.to_vec());
        }
        self.payload_in(block, at, bytes, "texture")
    }

    fn stored_in<'b>(
        block: &fb::Block,
        at: u64,
        bytes: &'b [u8],
        what: &'static str,
    ) -> Result<&'b [u8], PackError> {
        let start = block
            .offset()
            .checked_sub(at)
            .ok_or(PackError::Truncated { what })? as usize;
        let end = start
            .checked_add(block.stored() as usize)
            .filter(|e| *e <= bytes.len())
            .ok_or(PackError::Truncated { what })?;
        Ok(&bytes[start..end])
    }

    /// The layout version this pack was written as.
    pub fn version(&self) -> u32 {
        self.root.version()
    }

    /// What the tiles carry. A pack written before this was said reads as
    /// [`Content::Embedded`], which is what every such pack is.
    pub fn content(&self) -> Content {
        self.root.content()
    }

    /// The tile store's layers the references are into: terrain, imagery.
    /// `None` for a pack that only embeds.
    pub fn store_layers(&self) -> Option<(&'a str, &'a str)> {
        if self.content() == Content::Embedded {
            return None;
        }
        Some((self.root.terrain_layer()?, self.root.imagery_layer()?))
    }

    /// What relief this was baked with ([`Relief`]). A pack written before
    /// this was said reads as [`Relief::unsaid`] — *unknown*, and a reader
    /// says so rather than naming a default it was not baked with.
    pub fn relief(&self) -> Relief {
        Relief {
            ground: self.root.relief().unwrap_or_default().to_owned(),
            surveyed: self
                .root
                .surveyed()
                .map(|names| names.iter().map(str::to_owned).collect())
                .unwrap_or_default(),
        }
    }

    /// The tile store's layer of the night lights, `None` for a pack that
    /// names none (every pack written before it could).
    pub fn night_layer(&self) -> Option<&'a str> {
        if self.content() == Content::Embedded {
            return None;
        }
        self.root.night_layer().filter(|l| !l.is_empty())
    }

    /// The tile store's layers of the imagery's substitutes, in order:
    /// empty for a pack that names none (every pack written before it
    /// could).
    pub fn substitute_layers(&self) -> Vec<&'a str> {
        if self.content() == Content::Embedded {
            return Vec::new();
        }
        self.root
            .substitute_layers()
            .map(|layers| layers.iter().collect())
            .unwrap_or_default()
    }

    /// The store layer an imagery tile of this pack is read from, and its
    /// level there: the imagery's, or its substitute's for a tile with
    /// [`StoreTile::SUBSTITUTE`] set. `None` for a pack that names no such
    /// layer — a substitute's tile with no substitute layer is a pack that
    /// cannot be rendered, and says so.
    pub fn imagery_store_of(&self, tile: &StoreTile) -> Option<(&'a str, u8)> {
        let layer = match tile.substitute_index() {
            None => self.store_layers()?.1,
            Some(index) => *self.substitute_layers().get(index)?,
        };
        Some((layer, tile.store_level()))
    }

    /// From version 2 on a texture is stored as its codec produced it;
    /// before, it went through LZ4 like every other block.
    fn stores_textures_as_produced(&self) -> bool {
        self.root.version() >= 2
    }

    /// Fails unless this pack is the bake of the scene the caller means.
    ///
    /// A render that silently accepts a pack from another scene renders the
    /// wrong ground and reports success, which is the one failure mode a
    /// pre-baked pipeline adds that a live one does not have.
    pub fn expect_scene(&self, wanted: &str) -> Result<(), PackError> {
        let found = self.root.scene_digest().unwrap_or_default();
        if found == wanted {
            Ok(())
        } else {
            Err(PackError::WrongScene {
                found: found.to_string(),
                wanted: wanted.to_string(),
            })
        }
    }

    pub fn scene_digest(&self) -> &'a str {
        self.root.scene_digest().unwrap_or_default()
    }

    /// How the selection in this pack was culled. See [`PackWriter::culling`].
    pub fn culling(&self) -> &'a str {
        self.root.culling().unwrap_or_default()
    }

    pub fn render_origin(&self) -> [f64; 3] {
        let v = self.root.render_origin();
        match v {
            Some(v) if v.len() == 3 => [v.get(0), v.get(1), v.get(2)],
            _ => [0.0; 3],
        }
    }

    pub fn frame_range(&self) -> (u32, u32) {
        (self.root.first_frame(), self.root.last_frame())
    }

    pub fn tile_count(&self) -> usize {
        self.root.tiles().map_or(0, |t| t.len())
    }

    /// Where the pack's imagery lies, as tiles of `level`: each such tile
    /// some imagery tile the pack refers to is in or is, with how many.
    /// Imagery coarser than `level` is in none. Empty for a pack that
    /// holds no reference.
    pub fn imagery_regions(&self, level: u8) -> std::collections::BTreeMap<(u32, u32), u32> {
        let mut regions = std::collections::BTreeMap::new();
        for tile in self.root.tiles().into_iter().flatten() {
            for placed in refs_of(&tile).map(|r| r.imagery).unwrap_or_default() {
                if placed.tile.level >= level {
                    let down = placed.tile.level - level;
                    *regions
                        .entry((placed.tile.x >> down, placed.tile.y >> down))
                        .or_default() += 1;
                }
            }
        }
        regions
    }

    /// Every imagery tile of the store the pack refers to — level, column,
    /// row — with how many of the pack's tiles it is draped on. Empty for a
    /// pack that holds no reference.
    pub fn imagery_tiles(&self) -> std::collections::BTreeMap<(u8, u32, u32), u32> {
        let mut tiles = std::collections::BTreeMap::new();
        for tile in self.root.tiles().into_iter().flatten() {
            for placed in refs_of(&tile).map(|r| r.imagery).unwrap_or_default() {
                *tiles
                    .entry((placed.tile.level, placed.tile.x, placed.tile.y))
                    .or_default() += 1;
            }
        }
        tiles
    }

    /// The tiles one frame selected, in the order the bake recorded them.
    pub fn frame(&self, frame: u32) -> Result<Vec<fb::Tile<'a>>, PackError> {
        let frames = self
            .root
            .frames()
            .ok_or_else(|| PackError::Malformed("no frames".into()))?;
        let tiles = self
            .root
            .tiles()
            .ok_or_else(|| PackError::Malformed("no tiles".into()))?;
        let entry = frames
            .iter()
            .find(|f| f.frame() == frame)
            .ok_or(PackError::NoSuchFrame(frame))?;
        let refs = entry
            .tiles()
            .ok_or_else(|| PackError::Malformed("a frame with no selection".into()))?;
        let mut out = Vec::with_capacity(refs.len());
        for at in refs.iter() {
            let at = at as usize;
            if at >= tiles.len() {
                return Err(PackError::Malformed(format!(
                    "frame {frame} names tile {at} of {}",
                    tiles.len()
                )));
            }
            out.push(tiles.get(at));
        }
        Ok(out)
    }

    /// The night drape each tile of [`Self::frame`]`(frame)` wears, in the
    /// same order: its placements, or `None` for a tile that wears none —
    /// every tile of a pack written without night drapes, or before there
    /// were any.
    pub fn night_of(&self, frame: u32) -> Result<Vec<Option<Vec<ImageryPlacement>>>, PackError> {
        let frames = self
            .root
            .frames()
            .ok_or_else(|| PackError::Malformed("no frames".into()))?;
        let entry = frames
            .iter()
            .find(|f| f.frame() == frame)
            .ok_or(PackError::NoSuchFrame(frame))?;
        let count = entry.tiles().map_or(0, |t| t.len());
        let Some(night) = entry.night() else {
            return Ok(vec![None; count]);
        };
        if night.len() != count {
            return Err(PackError::Malformed(format!(
                "frame {frame} names {} night drapes for {count} tiles",
                night.len()
            )));
        }
        let drapes = self.root.night_drapes();
        night
            .iter()
            .map(|at| {
                if at == NO_NIGHT {
                    return Ok(None);
                }
                let drape = drapes
                    .as_ref()
                    .filter(|d| (at as usize) < d.len())
                    .map(|d| d.get(at as usize))
                    .ok_or_else(|| {
                        PackError::Malformed(format!("frame {frame} names night drape {at}"))
                    })?;
                Ok(Some(placements_of(drape.placements())))
            })
            .collect()
    }

    /// The frame baked for this camera, and what it selected.
    ///
    /// **This is how a render addresses a pack**, because a render has no
    /// frame number to ask with: a Hydra host cooks at a timecode and hands
    /// the session a camera. So the camera is the key.
    ///
    /// Nearest match within a tolerance rather than an exact one, and neither
    /// half of that is arbitrary. Not exact, because the camera does not
    /// travel from the bake to the render as twelve doubles — it goes through
    /// a `.usda` as a transform matrix and comes back decomposed, and the last
    /// bits do not survive. Not unbounded, because a camera that matches
    /// nothing is a stage and a pack from different shots, and the one thing
    /// that must not happen then is rendering the closest thing to hand and
    /// reporting success.
    pub fn frame_for_view(&self, view: &BakedView) -> Result<(u32, Vec<fb::Tile<'a>>), PackError> {
        let frames = self.root.frames().ok_or(PackError::Empty)?;
        let mut best: Option<(u32, f64, f64)> = None;
        for entry in frames.iter() {
            let Some(baked) = entry.view() else { continue };
            let baked = BakedView::from_fb(baked);
            let metres = view.metres_from(&baked);
            let radians = view.radians_from(&baked);
            if best.is_none_or(|(_, m, _)| metres < m) {
                best = Some((entry.frame(), metres, radians));
            }
        }
        let (frame, metres, radians) = best.ok_or(PackError::Empty)?;
        if metres > VIEW_TOLERANCE_M || radians > VIEW_TOLERANCE_RAD {
            return Err(PackError::NoSuchView {
                frame,
                metres,
                radians,
            });
        }
        Ok((frame, self.frame(frame)?))
    }

    /// The camera one frame was baked for.
    pub fn view_of(&self, frame: u32) -> Result<BakedView, PackError> {
        let frames = self.root.frames().ok_or(PackError::Empty)?;
        frames
            .iter()
            .find(|f| f.frame() == frame)
            .and_then(|f| f.view().map(BakedView::from_fb))
            .ok_or(PackError::NoSuchFrame(frame))
    }

    /// Every frame's camera, in the order the frames were baked.
    ///
    /// [`Pack::view_of`] finds one frame by walking the list; asking it for
    /// each frame of a long film in turn is quadratic. A reader that wants
    /// the whole path asks here, once.
    pub fn views(&self) -> Vec<(u32, BakedView)> {
        self.root
            .frames()
            .map(|frames| {
                frames
                    .iter()
                    .filter_map(|f| Some((f.frame(), BakedView::from_fb(f.view()?))))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Decompresses one payload. The only copy a pack ever makes.
    pub fn payload(&self, block: &fb::Block, what: &'static str) -> Result<Vec<u8>, PackError> {
        let stored = self.stored(block, what)?;
        lz4_flex::block::decompress(stored, block.raw() as usize)
            .map_err(|source| PackError::Decompress { what, source })
    }

    /// The bytes of a block, still as they lie in the blob region.
    fn stored(&self, block: &fb::Block, what: &'static str) -> Result<&[u8], PackError> {
        let at = block.offset() as usize;
        let end = at
            .checked_add(block.stored() as usize)
            .filter(|e| *e <= self.blobs.len())
            .ok_or(PackError::Truncated { what })?;
        Ok(&self.blobs[at..end])
    }

    /// A tile's texture, decoded according to what its format already carries.
    ///
    /// The one place the rule is applied on the read side, mirroring
    /// `carries_its_own_compression` on the write side. Callers must not
    /// reach for [`Self::payload`] on a texture block: it would decompress
    /// something that was never compressed, and the PNG that came out of the
    /// bake would come back as a decoder error nobody would connect to a pack
    /// that is perfectly intact.
    pub fn texture(&self, tile: &fb::Tile<'a>) -> Result<Vec<u8>, PackError> {
        let Some(block) = tile.texture() else {
            return Ok(Vec::new());
        };
        if self.stores_textures_as_produced() && carries_its_own_compression(tile.texture_format())
        {
            return Ok(self.stored(block, "texture")?.to_vec());
        }
        self.payload(block, "texture")
    }

    /// Everything one tile carries, back in the shape it was baked from.
    ///
    /// This is what the round-trip test compares, and it is why it can: the
    /// only faithful test of a substitute is that it hands back exactly what
    /// the thing it replaces would have.
    pub fn baked(&self, tile: &fb::Tile<'a>) -> Result<BakedTile, PackError> {
        let block = |b: Option<&fb::Block>, what: &'static str| match b {
            Some(b) => self.payload(b, what),
            None => Ok(Vec::new()),
        };
        let origin = tile.origin_ecef();
        let origin = match origin {
            Some(v) if v.len() == 3 => [v.get(0), v.get(1), v.get(2)],
            _ => return Err(PackError::Malformed("a tile with no origin".into())),
        };
        let factor = tile.base_color_factor();
        let factor = match factor {
            Some(v) if v.len() == 4 => [v.get(0), v.get(1), v.get(2), v.get(3)],
            _ => [1.0; 4],
        };
        Ok(BakedTile {
            id: tile.id(),
            drape: tile.drape(),
            origin_ecef: origin,
            positions: block(tile.positions(), "positions")?,
            normals: block(tile.normals(), "normals")?,
            uvs: block(tile.uvs(), "uvs")?,
            indices: block(tile.indices(), "indices")?,
            vertex_count: tile.vertex_count(),
            index_count: tile.index_count(),
            base_color_factor: factor,
            texture: match tile.texture() {
                // Par `texture`, pas par `payload` : c'est elle qui sait si
                // ce format porte déjà sa compression.
                Some(_) => Some(self.texture(tile)?),
                None => None,
            },
            texture_format: tile.texture_format(),
            refs: None,
        })
    }
}

#[cfg(test)]
mod tests {

    /// Rouvrir ne doit pas reprendre le prix de l'intégrité.
    ///
    /// Un rendu depuis un pack rouvre le conteneur à chaque image. Tant que
    /// `open` était le seul chemin, chacune de ces ouvertures repliait FNV-1a
    /// sur tout le blob : sur 2,4 Go, des secondes de CPU par image, pour
    /// reprouver ce qui avait été prouvé au démarrage sur des octets que
    /// personne n'avait pu toucher.
    ///
    /// Le test compare les deux sur le même tampon. Le rapport exact dépend de
    /// la machine ; ce qui est vrai partout, c'est que `reopen` ne parcourt pas
    /// le blob et que `open` le parcourt entièrement.
    /// A pack read through its table and byte ranges hands back exactly what
    /// a pack held whole does — and the streamed digest is the stored one.
    /// A tile with a texture, written at `version` and read back whole.
    fn written_at(version: u32, texture: &[u8]) -> Vec<u8> {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut tile = a_tile(1, 9);
        tile.texture = Some(texture.to_vec());
        tile.texture_format = TextureFormat::Png;
        let mut w = PackWriter::new("s", [0.0; 3], dir.path().join("blob"))
            .expect("writer")
            .as_version(version);
        w.frame(1, a_view(0.0), [tile]);
        let path = dir.path().join("p.tuilepack");
        w.finish_to(&path).expect("finish");
        std::fs::read(path).expect("read")
    }

    /// **Both layouts are read, and a texture comes back the same from
    /// either** — whole, and by range. Version 1 ran it through LZ4; version
    /// 2 stores it as produced. A reader that treated one as the other would
    /// hand an image decoder LZ4 framing, or decompress a PNG.
    #[test]
    fn both_layout_versions_are_read() {
        // Compressible on purpose: under LZ4 it is stored shorter, so the two
        // layouts really do lay different bytes down.
        let texture: Vec<u8> = b"\x89PNG\r\n\x1a\n"
            .iter()
            .copied()
            .chain(std::iter::repeat_n(7u8, 4000))
            .collect();
        let mut stored = Vec::new();
        for version in READABLE {
            let bytes = written_at(version, &texture);
            let pack = Pack::open(&bytes).expect("open");
            assert_eq!(pack.version(), version);
            let tile = pack.frame(1).expect("frame")[0];
            assert_eq!(
                pack.texture(&tile).expect("texture"),
                texture,
                "version {version}, whole"
            );
            assert_eq!(
                pack.baked(&tile).expect("baked").texture.as_deref(),
                Some(texture.as_slice())
            );

            let start = blob_start(&bytes).expect("start") as usize;
            let table = Pack::open_table(&bytes[..start]).expect("table");
            let tile = table.frame(1).expect("frame")[0];
            let span = table.span_of(&tile).expect("span");
            let fetched = &bytes[start + span.start as usize..start + span.end as usize];
            assert_eq!(
                table
                    .texture_in(&tile, span.start, fetched)
                    .expect("ranged"),
                texture,
                "version {version}, by range"
            );
            stored.push(tile.texture().expect("block").stored());
        }
        assert!(
            stored[0] < stored[1],
            "v1 compressed the texture ({}), v2 did not ({})",
            stored[0],
            stored[1]
        );
        assert_eq!(stored[1] as usize, texture.len());
    }

    #[test]
    fn a_layout_from_the_future_is_refused() {
        let bytes = written_at(READABLE.end() + 1, b"x");
        assert!(
            matches!(Pack::open(&bytes), Err(PackError::Version { found }) if found == READABLE.end() + 1)
        );
        let start = blob_start(&bytes).expect("start") as usize;
        assert!(matches!(
            Pack::open_table(&bytes[..start]),
            Err(PackError::Version { .. })
        ));
    }

    /// Drives a future that never waits on anything but its own reads.
    fn now<T>(future: impl std::future::Future<Output = T>) -> T {
        let mut future = std::pin::pin!(future);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Ready(value) => value,
            std::task::Poll::Pending => panic!("a read of a slice does not wait"),
        }
    }

    /// The outline of a pack held in memory, read by ranges, and how many
    /// bytes that took.
    fn outline_by_ranges(bytes: &[u8]) -> (Result<Outline, PackError>, usize) {
        let start = blob_start(&bytes[..PREAMBLE]).expect("preamble");
        let read = std::cell::Cell::new(0);
        let range = now(outline_by(start, |range| {
            let part = bytes[range.start as usize..range.end as usize].to_vec();
            read.set(read.get() + part.len());
            async move { Ok::<_, std::convert::Infallible>(part) }
        }))
        .expect("infallible");
        (range, read.get())
    }

    #[test]
    fn the_outline_is_read_without_the_table() {
        // A table far larger than what is read of it: hundreds of frames,
        // each with its own tiles.
        let mut w = Bake::new("s", [0.0; 3]);
        for frame in 7..=406u32 {
            let tiles: Vec<_> = (0..12)
                .map(|i| a_tile(u64::from(frame) * 100 + i, 0))
                .collect();
            w.frame(frame, a_view(f64::from(frame)), tiles);
        }
        let bytes = w.finish();
        let start = blob_start(&bytes[..PREAMBLE]).expect("preamble") as usize;
        let whole = Pack::open_table(&bytes[..start]).expect("table");
        assert_eq!(whole.frame_range(), (7, 406));
        assert!(start > 200_000, "a table of {start} bytes proves nothing");

        let (outline, read) = outline_by_ranges(&bytes);
        let outline = outline.expect("outline");
        assert_eq!((outline.first, outline.last), whole.frame_range());
        assert_eq!(outline.frames, 400);
        let baked = whole.view_of(7).expect("view").viewport_px;
        assert_eq!(
            outline.viewport,
            Some([baked[0] as u32, baked[1] as u32]),
            "the viewport the first frame was baked for"
        );
        assert!(
            read <= 2 * ROOT_WINDOW as usize,
            "{read} bytes read of {start}"
        );
    }

    #[test]
    fn a_pack_of_one_frame_in_several_says_how_many_it_holds() {
        let mut w = Bake::new("s", [0.0; 3]);
        for frame in [10u32, 20, 30] {
            w.frame(frame, a_view(f64::from(frame)), vec![a_tile(1, 0)]);
        }
        let outline = outline_by_ranges(&w.finish()).0.expect("outline");
        assert_eq!((outline.first, outline.last, outline.frames), (10, 30, 3));
    }

    #[test]
    fn the_outline_by_ranges_holds_for_every_version_and_refuses_the_others() {
        for version in READABLE {
            let bytes = written_at(version, b"texture");
            let start = blob_start(&bytes[..PREAMBLE]).expect("preamble") as usize;
            let whole = Pack::open_table(&bytes[..start]).expect("table");
            let outline = outline_by_ranges(&bytes).0.expect("outline");
            assert_eq!((outline.first, outline.last), whole.frame_range());
            assert_eq!(outline.frames as usize, whole.views().len());
        }
        let other = written_at(READABLE.end() + 1, b"texture");
        assert!(matches!(
            outline_by_ranges(&other).0,
            Err(PackError::Version { found }) if found == READABLE.end() + 1
        ));
        // A table that is not one says so instead of answering.
        let mut noise = written_at(*READABLE.end(), b"texture");
        let start = blob_start(&noise[..PREAMBLE]).expect("preamble") as usize;
        noise[PREAMBLE..PREAMBLE + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(start > PREAMBLE + 4);
        assert!(matches!(
            outline_by_ranges(&noise).0,
            Err(PackError::Malformed(_))
        ));
    }

    #[test]
    fn the_whole_path_is_each_frames_view() {
        let mut w = Bake::new("s", [0.0; 3]);
        w.frame(4, a_view(0.0), [a_tile(1, 0)]);
        w.frame(5, a_view(2.5), [a_tile(1, 0)]);
        let bytes = w.finish();
        let pack = Pack::open(&bytes).expect("open");
        let views = pack.views();
        assert_eq!(views.iter().map(|(f, _)| *f).collect::<Vec<_>>(), [4, 5]);
        for (frame, view) in views {
            assert_eq!(view, pack.view_of(frame).expect("view"));
        }
    }

    #[test]
    fn ranges_read_what_the_whole_file_holds() {
        let mut w = Bake::new("s", [0.0; 3]);
        w.frame(1, a_view(0.0), [a_tile(1, 0), a_tile(2, 5)]);
        w.frame(2, a_view(1.0), [a_tile(2, 5), a_tile(3, 0)]);
        let bytes = w.finish();
        let whole = Pack::open(&bytes).expect("open");

        let start = blob_start(&bytes[..PREAMBLE]).expect("preamble") as usize;
        let table = Pack::open_table(&bytes[..start]).expect("table");
        let blobs = &bytes[start..];
        let mut digest = Fnv1a::default();
        for chunk in blobs.chunks(7) {
            digest.update(chunk);
        }
        assert_eq!(digest.finish(), table.blob_digest());

        for frame in [1, 2] {
            for (a, b) in table
                .frame(frame)
                .expect("frame")
                .iter()
                .zip(whole.frame(frame).expect("frame"))
            {
                let span = table.span_of(a).expect("span");
                let fetched = &blobs[span.start as usize..span.end as usize];
                let positions = a.positions().expect("positions");
                assert_eq!(
                    table
                        .payload_in(positions, span.start, fetched, "positions")
                        .expect("ranged"),
                    whole.baked(&b).expect("whole").positions
                );
                assert_eq!(
                    table.texture_in(a, span.start, fetched).expect("tex"),
                    whole.texture(&b).expect("tex")
                );
            }
        }
        // A span that misses the block is an error, not a short payload.
        let tile = table.frame(1).expect("frame")[0];
        let span = table.span_of(&tile).expect("span");
        let short = &blobs[span.start as usize..span.end as usize - 1];
        assert!(table.texture_in(&tile, span.start, short).is_err() || tile.texture().is_none());
    }

    #[test]
    fn reopening_does_not_re_fold_the_whole_blob() {
        let mut w = Bake::new("s", [0.0; 3]);
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut heavy = a_tile(7, 100);
        heavy.positions = (0..8_000_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state & 0xff) as u8
            })
            .collect();
        w.frame(1, a_view(0.0), [heavy]);
        let bytes = w.finish();
        assert!(
            bytes.len() > 4 << 20,
            "le pack de test est trop petit pour mesurer"
        );

        let checked = std::time::Instant::now();
        Pack::open(&bytes).expect("opens");
        let checked = checked.elapsed();

        let trusted = std::time::Instant::now();
        Pack::reopen(&bytes).expect("reopens");
        let trusted = trusted.elapsed();

        assert!(
            trusted * 4 < checked,
            "reopen a coûté {trusted:?} contre {checked:?} pour open : \
             la vérification n'a pas été retirée du chemin par image"
        );
    }

    /// Ce que `reopen` refuse quand même.
    ///
    /// Sauter le digest n'est pas sauter la lecture. Un fichier qui n'est pas
    /// un pack, une table tronquée ou une version étrangère restent des
    /// erreurs — ce sont des pannes de forme, et elles ne coûtent rien à voir.
    #[test]
    fn reopening_still_refuses_what_is_not_a_pack() {
        let bytes = Bake::new("s", [0.0; 3]).finish();
        assert!(matches!(
            Pack::reopen(b"pas un pack du tout"),
            Err(PackError::NotAPack)
        ));
        assert!(matches!(
            Pack::reopen(&bytes[..MAGIC.len() + 4]),
            Err(PackError::NotAPack)
        ));
        let mut short = bytes.clone();
        short.truncate(MAGIC.len() + 16);
        assert!(matches!(
            Pack::reopen(&short),
            Err(PackError::Truncated { .. }) | Err(PackError::Malformed(_))
        ));
    }

    /// Le blob est sur disque AVANT la fin, pas retenu jusque-là.
    ///
    /// C'est toute la propriété : le pic cesse de dépendre de la longueur du
    /// film. Une cuisson d'une minute tenait trois fois le pack fini —
    /// tuiles décompressées, blob compressé, puis une copie concaténant table
    /// et blob — et ne rentrait pas dans seize gigaoctets.
    ///
    /// Le tampon d'écriture fait un mégaoctet, donc la charge utile ici est
    /// plus grosse que lui : une tuile minuscule resterait légitimement dans
    /// le tampon et le test ne prouverait rien.
    #[test]
    fn the_payloads_reach_the_disk_before_the_pack_is_finished() {
        let dir = tempfile::tempdir().expect("tempdir");
        let spill = dir.path().join("blob.part");
        let mut w = PackWriter::new("s", [0.0; 3], &spill).expect("spill");

        let mut fat = a_tile(7, 100);
        // Incompressible, et vraiment.
        //
        // Première tentative : `(i * K).to_le_bytes()[0]`, qui a l'air
        // désordonné et ne l'est pas — l'octet de poids faible d'une
        // multiplication par un impair boucle toutes les 256 valeurs. LZ4 a
        // ramené trois mégaoctets sous le mégaoctet du tampon d'écriture, le
        // fichier est resté à zéro, et le test a accusé le writer. Un
        // xorshift n'a pas cette période.
        let mut state: u64 = 0x2545_f491_4f6c_dd1d;
        fat.positions = (0..3_000_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state & 0xff) as u8
            })
            .collect();
        w.frame(1, a_view(0.0), [fat]);

        let on_disk = std::fs::metadata(&spill).expect("stat").len();
        assert!(
            on_disk > 1 << 20,
            "le blob n'a que {on_disk} octets sur disque : le writer le retient \
             encore, et le pic est reparti pour croître avec le film"
        );
    }

    /// A pack of references finished into memory, through a spill that holds
    /// nothing, is the file the same bake writes through its spill on disk:
    /// where the blob rests is no part of a pack.
    #[test]
    fn a_pack_of_references_needs_no_storage_and_is_the_same_bytes() {
        let filled = |mut w: PackWriter| {
            let mut tile = a_tile(7, 3);
            tile.refs = Some(TileRefs {
                terrain: StoreTile {
                    level: 3,
                    x: 1,
                    y: 2,
                    digest: 0xfeed,
                },
                skirt_height: 12.5,
                imagery: Vec::new(),
                composed_side: 256,
            });
            w = w.with_content(Content::References, "terrain", "imagery");
            w.frame(1, a_view(0.0), [tile]);
            w
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("p.tuilepack");
        filled(PackWriter::new("s", [0.0; 3], dir.path().join("blob")).expect("spill"))
            .finish_to(&path)
            .expect("finish_to");
        let mut bytes = Vec::new();
        let said = filled(PackWriter::with_spill("s", [0.0; 3], Box::new(NoPayload)))
            .finish_into(&mut bytes)
            .expect("finish_into");
        assert_eq!(said, bytes.len() as u64);
        assert_eq!(bytes, std::fs::read(&path).expect("read"));
    }

    /// And a tile with a payload is an error there, never a pack short of it.
    #[test]
    fn a_payload_with_nowhere_to_rest_fails_the_pack() {
        let mut w = PackWriter::with_spill("s", [0.0; 3], Box::new(NoPayload));
        w.frame(1, a_view(0.0), [a_tile(7, 100)]);
        let mut bytes = Vec::new();
        assert!(w.finish_into(&mut bytes).is_err());
        assert!(bytes.is_empty(), "nothing was written before the refusal");
    }

    /// Une tuile en attente ne coûte que ses métadonnées.
    ///
    /// Si quelqu'un remet un `Vec<u8>` dans `StoredTile`, la structure grossit
    /// et le pic redevient proportionnel au nombre de tuiles uniques —
    /// silencieusement, parce que tout continue de marcher sur un pack court.
    #[test]
    fn a_pending_tile_is_metadata_and_nothing_else() {
        let size = std::mem::size_of::<StoredTile>();
        assert!(
            size <= 200,
            "StoredTile fait {size} octets : quelque chose y porte à nouveau \
             des données, et non cinq Blocks et des scalaires"
        );
    }

    /// Le digest incrémental est le digest tout court.
    ///
    /// `blob_digest` couvre le blob entier, et il n'y a plus de blob entier à
    /// hacher : il est replié morceau par morceau. Un repli qui diverge du
    /// calcul en une fois ferait échouer l'ouverture de chaque pack, avec un
    /// message parlant de corruption.
    #[test]
    fn folding_the_digest_in_pieces_matches_hashing_it_whole() {
        let bytes: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        let whole = fnv1a(&bytes);
        let mut folded = FNV_OFFSET;
        for chunk in bytes.chunks(7) {
            folded = fnv1a_fold(folded, chunk);
        }
        assert_eq!(folded, whole);
    }

    /// Un writer jetable, et les octets qu'il finit par produire.
    ///
    /// Chaque test écrit deux vrais fichiers — le déversoir et le pack — parce
    /// qu'il n'y a plus qu'un chemin. Un raccourci en mémoire pour les tests
    /// remettrait exactement l'asymétrie qu'on vient de retirer : le court
    /// éprouvé, le long exécuté pour de bon. C'est ainsi qu'un pic de mémoire
    /// trois fois trop gros a tenu jusqu'à ce qu'une cuisson d'une minute le
    /// rencontre.
    struct Bake {
        dir: tempfile::TempDir,
        writer: Option<PackWriter>,
    }

    impl Bake {
        fn new(scene: &str, origin: [f64; 3]) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let writer = PackWriter::new(scene, origin, dir.path().join("blob.part"))
                .expect("opening the spill");
            Self {
                dir,
                writer: Some(writer),
            }
        }

        fn with(mut self, f: impl FnOnce(PackWriter) -> PackWriter) -> Self {
            self.writer = Some(f(self.writer.take().expect("writer")));
            self
        }

        fn frame(
            &mut self,
            frame: u32,
            view: BakedView,
            tiles: impl IntoIterator<Item = BakedTile>,
        ) {
            self.writer
                .as_mut()
                .expect("writer")
                .frame(frame, view, tiles);
        }

        fn writer(&mut self) -> &mut PackWriter {
            self.writer.as_mut().expect("writer")
        }

        fn finish(mut self) -> Vec<u8> {
            let out = self.dir.path().join("pack.tuilepack");
            self.writer
                .take()
                .expect("writer")
                .finish_to(&out)
                .expect("finish_to");
            std::fs::read(&out).expect("reading the pack back")
        }
    }

    use super::*;

    /// A tile the pack already holds costs nothing to reference.
    ///
    /// The point is not the bytes on disk — `frame` already deduplicated those
    /// — it is that the caller never has to BUILD the duplicate. An orbit
    /// re-selects almost the same ground every frame, and every one of those
    /// tiles was being encoded to PNG, converted to four little-endian buffers
    /// and then dropped by the writer as a duplicate.
    ///
    /// So the pack produced by referencing must be byte-identical to the pack
    /// produced by building the tile again and letting the writer throw it
    /// away. Anything less and this is a shortcut, not a saving.
    #[test]
    fn referencing_a_held_tile_builds_the_same_pack_as_rebuilding_it() {
        let mut rebuilt = Bake::new("s", [0.0; 3]);
        rebuilt.frame(1, a_view(0.0), [a_tile(7, 100)]);
        rebuilt.frame(2, a_view(1.0), [a_tile(7, 100), a_tile(9, 100)]);
        let rebuilt = rebuilt.finish();

        let mut referenced = Bake::new("s", [0.0; 3]);
        referenced.frame(1, a_view(0.0), [a_tile(7, 100)]);
        {
            let mut open = referenced.writer().begin_frame(2, a_view(1.0));
            assert!(open.holds(7, 100), "frame 1 stored it");
            assert!(open.push_known(7, 100), "and it can be referenced");
            assert!(!open.holds(9, 100), "this one is new");
            open.push(a_tile(9, 100));
            open.end();
        }
        let referenced = referenced.finish();

        assert_eq!(rebuilt, referenced, "the two packs differ");
    }

    /// And an identity the pack does not hold is refused rather than dropped.
    ///
    /// Recording nothing would leave that frame one tile short of its ground,
    /// and a pack with a hole renders bare terrain and reports success — the
    /// one failure this format must not have.
    #[test]
    fn an_unheld_identity_cannot_be_referenced() {
        let mut bake = Bake::new("s", [0.0; 3]);
        let mut open = bake.writer().begin_frame(1, a_view(0.0));
        assert!(!open.push_known(7, 100), "nothing was ever stored");
        // The same tile under a different drape is a different picture, and
        // holding one must not answer for the other.
        open.push(a_tile(7, 100));
        assert!(!open.push_known(7, 101), "a redrape is not the same tile");
        assert!(open.push_known(7, 100), "the one that was stored");
        open.end();
    }

    /// **A pack says what relief it was baked with, in words.**
    ///
    /// Until it did, the only answer was the tile store's layer — a number,
    /// and for a relief that is neither an asset nor an address a number
    /// worked out from a hash. A film baked over a LiDAR survey and one
    /// baked over the world's coarse relief were then told apart by
    /// nothing a person could read, and neither could be baked again from
    /// what the pack said.
    ///
    /// An **embedded** pack says it too, and is the one that most needs
    /// to: it has no store layer at all to say it for it.
    #[test]
    fn a_pack_says_what_relief_it_was_baked_with() {
        let dir = tempfile::tempdir().expect("tempdir");
        let relief = Relief {
            ground: "catalogue:a.relief@1f2e3d4c5b6a7988".into(),
            surveyed: vec!["catalogue:a.survey@1f2e3d4c5b6a7988".into()],
        };
        let mut w = PackWriter::new("s", [0.0; 3], dir.path().join("blob"))
            .expect("writer")
            .with_relief(relief.clone());
        w.frame(1, a_view(0.0), [a_tile(1, 9)]);
        let path = dir.path().join("p.tuilepack");
        w.finish_to(&path).expect("finish");
        let bytes = std::fs::read(&path).expect("read");
        let pack = Pack::open(&bytes).expect("open");
        assert_eq!(pack.content(), Content::Embedded, "an embedded pack");
        assert_eq!(pack.relief(), relief);
        assert_eq!(
            pack.relief().to_string(),
            "catalogue:a.relief@1f2e3d4c5b6a7988 + catalogue:a.survey@1f2e3d4c5b6a7988"
        );
    }

    /// **A pack that does not say reads as unknown, never as a default.**
    /// Every pack written before this could say it is such a pack, and one
    /// that answered "the world's relief" for them would be claiming a
    /// relief it was not baked with.
    #[test]
    fn a_pack_that_does_not_say_its_relief_reads_as_unknown() {
        let bytes = written_at(*READABLE.end(), &[1, 2, 3, 4]);
        let relief = Pack::open(&bytes).expect("open").relief();
        assert!(relief.is_unsaid(), "{relief:?}");
        assert_eq!(relief, Relief::unsaid());
        assert_eq!(relief.to_string(), "(the pack does not say)");
    }

    fn a_view(km_east: f64) -> BakedView {
        BakedView {
            position: [4_700_959.9 + km_east * 1000.0, 186_133.4, 4_314_027.3],
            direction: [0.0, 0.0, -1.0],
            up: [0.0, 1.0, 0.0],
            viewport_px: [1280.0, 960.0],
            fovy_rad: std::f64::consts::FRAC_PI_4,
        }
    }

    fn a_tile(id: u64, drape: u64) -> BakedTile {
        BakedTile {
            id,
            drape,
            origin_ecef: [
                4_700_959.945_556_212,
                186_133.405_820_756_92,
                4_314_027.341_856_181,
            ],
            // Deliberately not round numbers and not compressible: a payload
            // that happens to compress to nothing proves nothing about the
            // block plumbing.
            positions: (0..1024u32)
                .flat_map(|i| (i.wrapping_mul(2_654_435_761)).to_le_bytes())
                .collect(),
            normals: (0..512u32)
                .flat_map(|i| (i ^ 0xdead_beef).to_le_bytes())
                .collect(),
            uvs: (0..256u32).flat_map(|i| i.to_le_bytes()).collect(),
            indices: (0..300u32).flat_map(|i| (i % 97).to_le_bytes()).collect(),
            vertex_count: 341,
            index_count: 300,
            base_color_factor: [1.0, 0.5, 0.25, 1.0],
            texture: Some((0..4096u32).map(|i| (i % 251) as u8).collect()),
            texture_format: TextureFormat::Png,
            refs: None,
        }
    }

    /// The test the whole crate exists to pass.
    ///
    /// A pack is a substitute for a live session, and a substitute that hands
    /// back *nearly* the same geometry is not a substitute — it is a second
    /// implementation, and the difference shows up as a render that does not
    /// match the one it was supposed to reproduce. Byte for byte, or nothing.
    /// Where a tile comes from, with values no default would produce.
    fn some_refs(seed: u32) -> TileRefs {
        TileRefs {
            terrain: StoreTile {
                level: 13,
                x: 8_300 + seed,
                y: 6_100,
                digest: 0xfeed_0000_0000_0000 | u64::from(seed),
            },
            skirt_height: 61.5,
            imagery: vec![
                ImageryPlacement {
                    tile: StoreTile {
                        level: 4,
                        x: 8,
                        y: 5,
                        digest: 11,
                    },
                    coverage: [0.0, 0.0, 1.0, 1.0],
                    translation: [0.25, 0.5],
                    scale: [0.001, 0.002],
                },
                ImageryPlacement {
                    tile: StoreTile {
                        level: 15,
                        x: 16_600 + seed,
                        y: 12_090,
                        digest: 12,
                    },
                    coverage: [0.5, 0.0, 1.0, 0.5],
                    translation: [-1.0, 0.0],
                    scale: [2.0, 2.0],
                },
            ],
            composed_side: 512,
        }
    }

    fn with_refs(mut tile: BakedTile, seed: u32) -> BakedTile {
        tile.refs = Some(some_refs(seed));
        tile
    }

    #[test]
    fn a_pack_of_references_names_the_layer_of_its_night_lights() {
        let mut w = Bake::new("s", [0.0; 3]).with(|w| {
            w.with_content(Content::References, "terrain", "imagery")
                .with_night_layer("night")
        });
        w.frame(1, a_view(0.0), [with_refs(a_tile(7, 100), 1)]);
        let pack_bytes = w.finish();
        let pack = Pack::open(&pack_bytes).expect("open");
        assert_eq!(pack.night_layer(), Some("night"));
        // One that embeds has no store to read lights from.
        let mut w = Bake::new("s", [0.0; 3]).with(|w| w.with_night_layer("night"));
        w.frame(1, a_view(0.0), [a_tile(7, 100)]);
        let embedded = w.finish();
        assert_eq!(Pack::open(&embedded).expect("open").night_layer(), None);
    }

    /// **A pack names its substitutes' store layers in order, and a
    /// substitute's tile is read from the one its index names**: the first
    /// substitute is `0x80 | level` as it always was, the second has its
    /// index under the bit; a pack without substitutes writes the bytes it
    /// always wrote, and one that names a substitute's tile and no layer for
    /// it says it has none to read it from.
    #[test]
    fn a_pack_names_its_substitutes_layers_in_order() {
        let plain = |w: &mut Bake| {
            w.frame(1, a_view(0.0), [with_refs(a_tile(7, 100), 1)]);
        };
        let mut w = Bake::new("s", [0.0; 3])
            .with(|w| w.with_content(Content::References, "terrain", "imagery"));
        plain(&mut w);
        let before = w.finish();
        let mut w = Bake::new("s", [0.0; 3]).with(|w| {
            w.with_content(Content::References, "terrain", "imagery")
                .with_substitute_layers(&[])
        });
        plain(&mut w);
        assert_eq!(w.finish(), before, "no substitute, the same bytes");
        // And the same header as a pack baked before substitutes were named:
        // the field is absent, not an empty list.
        let opened = Pack::open(&before).expect("open");
        assert!(
            opened.root.substitute_layers().is_none(),
            "no substitute, no `substitute_layers` field in the header"
        );

        let layers = [
            "imagery-template-a".to_owned(),
            "imagery-template-b".to_owned(),
        ];
        let mut w = Bake::new("s", [0.0; 3]).with(|w| {
            w.with_content(Content::References, "terrain", "imagery")
                .with_substitute_layers(&layers)
        });
        plain(&mut w);
        let bytes = w.finish();
        let pack = Pack::open(&bytes).expect("open");
        assert_eq!(
            pack.substitute_layers(),
            ["imagery-template-a", "imagery-template-b"]
        );
        let at = |level| StoreTile {
            level,
            x: 3,
            y: 4,
            digest: 0,
        };
        assert_eq!(StoreTile::substitute_level(12, 0), 0x80 | 12);
        let first = at(StoreTile::substitute_level(12, 0));
        let second = at(StoreTile::substitute_level(12, 1));
        assert_eq!(
            (first.substitute_index(), second.substitute_index()),
            (Some(0), Some(1))
        );
        assert_eq!((first.store_level(), second.store_level()), (12, 12));
        assert_eq!(at(12).substitute_index(), None);
        assert_eq!(pack.imagery_store_of(&at(12)), Some(("imagery", 12)));
        assert_eq!(
            pack.imagery_store_of(&first),
            Some(("imagery-template-a", 12))
        );
        assert_eq!(
            pack.imagery_store_of(&second),
            Some(("imagery-template-b", 12))
        );
        let third = at(StoreTile::substitute_level(12, 2));
        assert_eq!(pack.imagery_store_of(&third), None);
        let without = Pack::open(&before).expect("open");
        assert_eq!(without.imagery_store_of(&first), None);
    }

    /// Two night drapes with values no default would produce: an own one,
    /// and an ancestor's through the quarter of it the tile is.
    fn some_night(seed: u32) -> Vec<ImageryPlacement> {
        vec![
            ImageryPlacement {
                tile: StoreTile {
                    level: 4,
                    x: 20 + seed,
                    y: 6,
                    digest: 21,
                },
                coverage: [0.0, 0.0, 1.0, 1.0],
                translation: [0.125, 0.375],
                scale: [0.0625, 0.0625],
            },
            ImageryPlacement {
                tile: StoreTile {
                    level: 7,
                    x: 161,
                    y: 49 + seed,
                    digest: 22,
                },
                coverage: [0.0, 0.5, 0.5, 1.0],
                translation: [0.5, 0.0],
                scale: [0.5, 0.5],
            },
        ]
    }

    /// A pack of references with a night layer, of `frames`, each a list of
    /// tiles and the night drape each wears.
    fn lit_pack(frames: &[Vec<(BakedTile, Option<NightWorn>)>]) -> Result<Vec<u8>, String> {
        let mut w = Bake::new("s", [0.0; 3]).with(|w| {
            w.with_content(Content::References, "terrain", "imagery")
                .with_night_layer("night")
        });
        for (n, tiles) in frames.iter().enumerate() {
            let mut open = w.writer().begin_frame(n as u32 + 1, a_view(n as f64));
            for (tile, night) in tiles {
                if !open.push_wearing(tile.clone(), night.clone()) {
                    return Err(format!("frame {}: tile {} refused", n + 1, tile.id));
                }
            }
            open.end();
        }
        Ok(w.finish())
    }

    /// **A tile's night drape is stored on its own, beside its ground**:
    /// read back per frame in the order of the frame's tiles, every
    /// placement as written; a tile that wears none reads none.
    #[test]
    fn a_tiles_night_drape_is_read_back_beside_its_ground() {
        let lit = with_refs(a_tile(7, 100), 1);
        let dark = with_refs(a_tile(9, 200), 2);
        let night = NightWorn::New {
            drape: 0xa11,
            placements: some_night(0),
        };
        let bytes =
            lit_pack(&[vec![(lit.clone(), Some(night)), (dark.clone(), None)]]).expect("written");
        let pack = Pack::open(&bytes).expect("open");
        let tiles = pack.frame(1).expect("frame");
        assert_eq!(refs_of(&tiles[0]), lit.refs);
        assert_eq!(refs_of(&tiles[1]), dark.refs);
        assert_eq!(
            pack.night_of(1).expect("night"),
            vec![Some(some_night(0)), None]
        );
    }

    /// **A night drape is stored once per state, apart from the ground's
    /// record**: the same ground under two nights is one tile record and two
    /// night drapes; the same night again is known by its identity, and a
    /// known one the pack does not hold is refused, never recorded as none.
    #[test]
    fn night_drapes_are_deduplicated_apart_from_the_ground() {
        let tile = with_refs(a_tile(7, 100), 1);
        let first = NightWorn::New {
            drape: 1,
            placements: some_night(0),
        };
        let second = NightWorn::New {
            drape: 2,
            placements: some_night(1),
        };
        let bytes = lit_pack(&[
            vec![(tile.clone(), Some(first))],
            vec![(tile.clone(), Some(second))],
            vec![(tile.clone(), Some(NightWorn::Known { drape: 1 }))],
        ])
        .expect("written");
        let pack = Pack::open(&bytes).expect("open");
        assert_eq!(pack.tile_count(), 1, "one ground record");
        let night = |n| pack.night_of(n).expect("night");
        assert_eq!(night(1), vec![Some(some_night(0))]);
        assert_eq!(night(2), vec![Some(some_night(1))]);
        assert_eq!(night(3), night(1), "known by its identity");
        assert!(
            lit_pack(&[vec![(tile, Some(NightWorn::Known { drape: 9 }))]]).is_err(),
            "a known night drape the pack does not hold"
        );
    }

    /// **An ancestor's night drape the pack holds is worn through the
    /// tile's uv from its record**: the tile's night drape is the
    /// ancestor's tiles, each placed in the tile's quarter of it, recorded
    /// under the tile's own identity; worn again, it is known by that
    /// identity; and one through an ancestor's the pack does not hold is
    /// refused, never recorded as none.
    #[test]
    fn an_ancestors_night_drape_is_worn_through_the_tiles_uv_from_its_record() {
        let parent = with_refs(a_tile(7, 100), 1);
        let child = with_refs(a_tile(9, 200), 2);
        let quarter = tuile_core::budget::UvTransform {
            scale: [0.5, 0.5],
            offset: [0.5, 0.0],
        };
        let through = |ancestor| NightWorn::Through {
            drape: 0xc1,
            ancestor,
            uv: quarter,
        };
        let held = HeldNight {
            tile: parent.id,
            drape: 0xa11,
        };
        let bytes = lit_pack(&[
            vec![(
                parent.clone(),
                Some(NightWorn::New {
                    drape: held.drape,
                    placements: some_night(0),
                }),
            )],
            vec![(child.clone(), Some(through(held)))],
            vec![(child.clone(), Some(NightWorn::Known { drape: 0xc1 }))],
        ])
        .expect("written");
        let pack = Pack::open(&bytes).expect("open");
        let night = |n| pack.night_of(n).expect("night");
        let worn: Vec<_> = some_night(0)
            .iter()
            .filter_map(|p| p.through(quarter))
            .collect();
        assert!(!worn.is_empty(), "the ancestor's drape covers the quarter");
        assert_ne!(worn, some_night(0), "placed in the tile's uv square");
        assert_eq!(night(2), vec![Some(worn)]);
        assert_eq!(night(3), night(2), "known by the tile's identity");
        assert!(
            lit_pack(&[vec![(
                child,
                Some(through(HeldNight { tile: 7, drape: 9 }))
            )]])
            .is_err(),
            "an ancestor's night drape the pack does not hold"
        );
    }

    /// **A pack without night drapes is the pack written before they
    /// existed**: nothing of them is written, and every tile reads none.
    #[test]
    fn a_pack_without_night_drapes_writes_nothing_of_them() {
        let tile = with_refs(a_tile(7, 100), 1);
        let bytes = lit_pack(&[vec![(tile.clone(), None)]]).expect("written");
        let mut w = Bake::new("s", [0.0; 3]).with(|w| {
            w.with_content(Content::References, "terrain", "imagery")
                .with_night_layer("night")
        });
        w.frame(1, a_view(0.0), [tile]);
        assert_eq!(
            bytes,
            w.finish(),
            "the same bytes as a writer told of no night"
        );
        let pack = Pack::open(&bytes).expect("open");
        assert!(pack.root.night_drapes().is_none());
        assert!(pack.root.frames().expect("frames").get(0).night().is_none());
        assert_eq!(pack.night_of(1).expect("night"), vec![None]);
    }

    #[test]
    fn a_pack_of_both_carries_the_payloads_and_where_they_come_from() {
        let mut w =
            Bake::new("s", [0.0; 3]).with(|w| w.with_content(Content::Both, "terrain", "imagery"));
        let (a, b) = (with_refs(a_tile(7, 100), 1), with_refs(a_tile(9, 200), 2));
        w.frame(1, a_view(0.0), [a.clone(), b.clone()]);
        let bytes = w.finish();
        let pack = Pack::open(&bytes).expect("open");
        assert_eq!(pack.version(), VERSION);
        assert_eq!(pack.content(), Content::Both);
        assert_eq!(pack.store_layers(), Some(("terrain", "imagery")));
        assert_eq!(pack.night_layer(), None);
        let tiles = pack.frame(1).expect("frame");
        for (stored, written) in tiles.iter().zip([&a, &b]) {
            assert_eq!(refs_of(stored), written.refs);
            let positions = stored.positions().expect("the payload is there too");
            assert_eq!(
                pack.payload(positions, "positions").expect("payload"),
                written.positions
            );
        }
    }

    #[test]
    fn a_pack_of_references_carries_no_payload_at_all() {
        let mut w = Bake::new("s", [0.0; 3])
            .with(|w| w.with_content(Content::References, "terrain", "imagery"));
        let a = with_refs(a_tile(7, 100), 1);
        w.frame(1, a_view(0.0), [a.clone()]);
        w.frame(2, a_view(1.0), [a.clone()]);
        let bytes = w.finish();
        let start = blob_start(&bytes[..PREAMBLE]).expect("preamble") as usize;
        assert_eq!(start, bytes.len(), "nothing follows the table");
        let pack = Pack::open(&bytes).expect("open");
        assert_eq!(pack.content(), Content::References);
        assert_eq!(pack.frame_range(), (1, 2));
        let tile = &pack.frame(2).expect("frame")[0];
        assert_eq!(refs_of(tile), a.refs);
        assert!(tile.positions().is_none() && tile.texture().is_none());
        assert_eq!((tile.vertex_count(), tile.index_count()), (341, 300));
        assert!(pack.span_of(tile).is_none());
    }

    #[test]
    fn a_pack_says_which_imagery_tiles_it_refers_to_and_how_often() {
        let mut w = Bake::new("s", [0.0; 3])
            .with(|w| w.with_content(Content::References, "terrain", "imagery"));
        // Two tiles of the film, each with its own drape, and a third that
        // shares the first one's imagery.
        let (a, b) = (with_refs(a_tile(7, 100), 1), with_refs(a_tile(8, 101), 2));
        let mut c = a_tile(9, 102);
        c.refs = a.refs.clone();
        w.frame(1, a_view(0.0), [a.clone(), b.clone(), c]);
        let bytes = w.finish();
        let pack = Pack::open(&bytes).expect("open");
        let listed = pack.imagery_tiles();
        let of = |tile: &BakedTile| -> Vec<(u8, u32, u32)> {
            tile.refs
                .as_ref()
                .expect("refs")
                .imagery
                .iter()
                .map(|p| (p.tile.level, p.tile.x, p.tile.y))
                .collect()
        };
        assert!(!of(&a).is_empty() && of(&a) != of(&b));
        // Counted here from the tiles as they went in: `a` twice — the
        // third tile has its drape — and `b` once.
        let mut expected = std::collections::BTreeMap::new();
        for at in of(&a).into_iter().chain(of(&a)).chain(of(&b)) {
            *expected.entry(at).or_insert(0u32) += 1;
        }
        assert_eq!(listed, expected);
        assert!(listed.values().any(|n| *n >= 2));
    }

    #[test]
    fn a_pack_of_references_refuses_a_tile_that_refers_to_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut w = PackWriter::new("s", [0.0; 3], dir.path().join("blob.part"))
            .expect("writer")
            .with_content(Content::References, "terrain", "imagery");
        w.frame(
            1,
            a_view(0.0),
            [with_refs(a_tile(7, 100), 1), a_tile(9, 200)],
        );
        let refused = w
            .finish_to(dir.path().join("p.tuilepack"))
            .expect_err("refused");
        assert!(refused.to_string().contains("tile 9"), "{refused}");
    }

    #[test]
    fn a_pack_that_only_embeds_is_written_as_it_always_was() {
        // Version 2, no word of the store — even when the bake knew where
        // each tile came from — so every reader already out there reads it.
        let mut w = Bake::new("s", [0.0; 3]);
        w.frame(1, a_view(0.0), [with_refs(a_tile(7, 100), 1)]);
        let with = w.finish();
        let mut w = Bake::new("s", [0.0; 3]);
        w.frame(1, a_view(0.0), [a_tile(7, 100)]);
        let without = w.finish();
        assert_eq!(with, without);
        let pack = Pack::open(&with).expect("open");
        assert_eq!(pack.version(), EMBEDDED_VERSION);
        assert_eq!(pack.content(), Content::Embedded);
        assert_eq!(pack.store_layers(), None);
        assert_eq!(refs_of(&pack.frame(1).expect("frame")[0]), None);
    }

    #[test]
    fn a_tile_survives_the_round_trip_byte_for_byte() {
        let mut w = Bake::new("scene-abc", [1.0, 2.0, 3.0]);
        let a = a_tile(7, 100);
        let b = a_tile(9, 200);
        w.frame(1, a_view(0.0), [a.clone(), b.clone()]);
        let bytes = w.finish();

        let pack = Pack::open(&bytes).expect("opens");
        assert_eq!(pack.scene_digest(), "scene-abc");
        assert_eq!(pack.render_origin(), [1.0, 2.0, 3.0]);
        assert_eq!(pack.frame_range(), (1, 1));
        let tiles = pack.frame(1).expect("frame 1");
        assert_eq!(tiles.len(), 2);
        assert_eq!(pack.baked(&tiles[0]).expect("tile 0"), a);
        assert_eq!(pack.baked(&tiles[1]).expect("tile 1"), b);
    }

    /// A tile seen on many frames is stored once — the only reason a pack of a
    /// long shot is not the sum of its frames.
    #[test]
    fn the_same_tile_at_the_same_draping_is_stored_once() {
        let mut w = Bake::new("s", [0.0; 3]);
        for frame in 1..=40u32 {
            w.frame(frame, a_view(f64::from(frame)), [a_tile(7, 100)]);
        }
        let bytes = w.finish();
        let pack = Pack::open(&bytes).expect("opens");
        assert_eq!(pack.tile_count(), 1, "forty frames, one tile");
        assert_eq!(pack.frame_range(), (1, 40));
        for frame in 1..=40u32 {
            assert_eq!(pack.frame(frame).expect("every frame is present").len(), 1);
        }
    }

    /// …but a re-draping is a different picture and must not be folded in.
    ///
    /// `drape` is in the identity for exactly this reason: a tile keeps its id
    /// across frames while its imagery is recomposed as the camera moves.
    /// Deduplicating on the id alone would hand frame 40 the pixels of frame 1.
    #[test]
    fn a_redraped_tile_is_a_different_tile() {
        let mut w = Bake::new("s", [0.0; 3]);
        w.frame(1, a_view(0.0), [a_tile(7, 100)]);
        w.frame(2, a_view(1.0), [a_tile(7, 200)]);
        let bytes = w.finish();
        let pack = Pack::open(&bytes).expect("opens");
        assert_eq!(pack.tile_count(), 2);
        assert_eq!(pack.frame(1).expect("f1")[0].drape(), 100);
        assert_eq!(pack.frame(2).expect("f2")[0].drape(), 200);
    }

    #[test]
    fn the_wrong_scene_is_refused_rather_than_rendered() {
        let bytes = Bake::new("scene-abc", [0.0; 3]).finish();
        let pack = Pack::open(&bytes).expect("opens");
        assert!(pack.expect_scene("scene-abc").is_ok());
        assert!(matches!(
            pack.expect_scene("scene-xyz"),
            Err(PackError::WrongScene { .. })
        ));
    }

    /// A pack baked under a known-imperfect cull must never pass for a good
    /// one: the admission travels with the data.
    /// Une image n'est pas recompressée, la géométrie l'est.
    ///
    /// Mesuré sur une cuisson de 24 frames en septembre 2026 : le LZ4 rend les
    /// PNG **plus gros** de 0,2 %, et ils font 94 % des octets d'un pack. On
    /// payait donc une compression à la cuisson et une décompression à chaque
    /// lecture pour perdre de la place. La géométrie, elle, gagne 26 à 48 %.
    ///
    /// Le test porte sur les deux moitiés de la règle : retirer la première
    /// referait grossir le pack, retirer la seconde le ferait doubler.
    #[test]
    fn an_already_compressed_payload_is_not_compressed_again() {
        let mut w = Bake::new("s", [0.0; 3]);
        w.frame(1, a_view(0.0), [a_tile(1, 1)]);
        let bytes = w.finish();
        let pack = Pack::open(&bytes).expect("opens");
        let tiles = pack.frame(1).expect("the frame");
        let tile = tiles.first().expect("one tile");

        let texture = tile.texture().expect("a textured tile");
        assert_eq!(
            texture.stored(),
            texture.raw(),
            "un PNG est déjà compressé : stocké tel quel, les deux longueurs \
             sont la même"
        );

        // La géométrie, elle, passe bien par LZ4 — vérifié en la décodant,
        // pas en mesurant un ratio : les octets de cette fixture sont
        // synthétiques et ne se compressent pas, si bien qu'un test sur la
        // taille ne dirait rien du code. Le gain réel (26 à 48 %) se mesure
        // sur un vrai pack, et c'est la mesure citée en tête de
        // `carries_its_own_compression`.
        let source = a_tile(1, 1);
        for (block, what, want) in [
            (tile.positions(), "positions", &source.positions),
            (tile.normals(), "normals", &source.normals),
            (tile.uvs(), "uvs", &source.uvs),
            (tile.indices(), "indices", &source.indices),
        ] {
            let block = block.expect(what);
            assert_eq!(
                &pack.payload(block, "geometry").expect("décode"),
                want,
                "{what} doit se décoder par LZ4 et rendre ses octets"
            );
        }

        // Et le tour complet reste exact : une règle d'écriture ne vaut que si
        // la lecture applique la même.
        let baked = pack.baked(tile).expect("decodes");
        assert_eq!(baked.texture.as_deref(), source.texture.as_deref());
        assert_eq!(baked.positions, source.positions);
    }

    #[test]
    fn the_pack_carries_how_it_was_culled() {
        let bytes = Bake::new("s", [0.0; 3])
            .with(|w| w.culling("disabled"))
            .finish();
        assert_eq!(Pack::open(&bytes).expect("opens").culling(), "disabled");
        let bytes = Bake::new("s", [0.0; 3]).finish();
        assert_eq!(Pack::open(&bytes).expect("opens").culling(), "full");
    }

    /// A payload bent in transit is caught at open, not drawn.
    ///
    /// Written because the first round-trip check could not see it: it
    /// compared what the render session decoded against what the pack reader
    /// decoded, and both read the same damaged file. Two readings of one
    /// corrupt byte agree perfectly.
    #[test]
    fn a_payload_damaged_in_transit_is_caught_at_open() {
        let mut w = Bake::new("s", [0.0; 3]);
        w.frame(1, a_view(0.0), [a_tile(1, 1)]);
        let mut bytes = w.finish();
        assert!(Pack::open(&bytes).is_ok());
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        assert!(
            matches!(Pack::open(&bytes), Err(PackError::Corrupt { .. })),
            "one flipped byte in a payload must not open"
        );
    }

    #[test]
    fn something_that_is_not_a_pack_says_so() {
        assert!(matches!(
            Pack::open(b"not a pack at all"),
            Err(PackError::NotAPack)
        ));
        let mut bytes = Bake::new("s", [0.0; 3]).finish();
        bytes.truncate(MAGIC.len() + 4);
        assert!(matches!(Pack::open(&bytes), Err(PackError::NotAPack)));
    }

    /// A render addresses a pack by camera, and the match must survive the
    /// trip a camera actually makes — out through a `.usda` as a matrix, back
    /// through Hydra decomposed.
    #[test]
    fn a_camera_that_drifted_in_its_last_bits_still_finds_its_frame() {
        let mut w = Bake::new("s", [0.0; 3]);
        w.frame(1, a_view(0.0), [a_tile(1, 1)]);
        w.frame(2, a_view(1.0), [a_tile(2, 1)]);
        w.frame(3, a_view(2.0), [a_tile(3, 1)]);
        let bytes = w.finish();
        let pack = Pack::open(&bytes).expect("opens");

        let mut drifted = a_view(1.0);
        drifted.position[0] += 0.2;
        drifted.position[2] -= 0.3;
        let (frame, tiles) = pack.frame_for_view(&drifted).expect("finds frame 2");
        assert_eq!(frame, 2);
        assert_eq!(tiles[0].id(), 2);
    }

    /// …and a camera from another shot is refused rather than served the
    /// nearest thing to hand. This is the failure a split pipeline adds:
    /// rendering the wrong ground, successfully.
    #[test]
    fn a_camera_from_another_shot_is_refused_not_approximated() {
        let mut w = Bake::new("s", [0.0; 3]);
        w.frame(1, a_view(0.0), [a_tile(1, 1)]);
        let bytes = w.finish();
        let pack = Pack::open(&bytes).expect("opens");

        // A kilometre away: closer than any two frames of a slow shot, and
        // still nothing this pack was baked for.
        let err = pack.frame_for_view(&a_view(1.0)).expect_err("refused");
        assert!(
            matches!(err, PackError::NoSuchView { frame: 1, .. }),
            "{err}"
        );

        // Right place, wrong way round.
        let mut turned = a_view(0.0);
        turned.direction = [0.0, 0.0, 1.0];
        let err = pack.frame_for_view(&turned).expect_err("refused");
        assert!(matches!(err, PackError::NoSuchView { .. }), "{err}");
    }

    #[test]
    fn a_frame_the_pack_does_not_hold_is_an_error_not_an_empty_selection() {
        let mut w = Bake::new("s", [0.0; 3]);
        w.frame(1, a_view(0.0), [a_tile(1, 1)]);
        let bytes = w.finish();
        let pack = Pack::open(&bytes).expect("opens");
        assert!(matches!(pack.frame(2), Err(PackError::NoSuchFrame(2))));
    }
}

/// FNV-1a over a byte run. Stable across processes and architectures, which is
/// the only property that matters for something written on one machine and
/// checked on another.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

/// Bytes a reader needs before it knows where the blob region starts.
pub const PREAMBLE: usize = MAGIC.len() + 8;

/// Where the blob region starts — the length of the head [`Pack::open_table`]
/// wants — read from the file's first [`PREAMBLE`] bytes.
pub fn blob_start(preamble: &[u8]) -> Result<u64, PackError> {
    if preamble.len() < PREAMBLE || &preamble[..MAGIC.len()] != MAGIC {
        return Err(PackError::NotAPack);
    }
    let mut len = [0u8; 8];
    len.copy_from_slice(&preamble[MAGIC.len()..PREAMBLE]);
    (PREAMBLE as u64)
        .checked_add(u64::from_le_bytes(len))
        .ok_or(PackError::Truncated { what: "table" })
}

/// How much of a table's start is asked for at once when only its root is
/// wanted: the root, its vtable and the scalars it holds sit there, since a
/// FlatBuffers table is built back to front and its root is written last.
const ROOT_WINDOW: u64 = 4096;
/// A vtable of the root: a few fields, two bytes each. Anything larger is not
/// one.
const VTABLE_LIMIT: u64 = 1024;

/// What a listing says of a pack: which frames it holds, how many, and the
/// picture they were baked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outline {
    pub first: u32,
    pub last: u32,
    /// How many frames the pack holds — not `last - first + 1` when a bake
    /// kept one frame in several.
    pub frames: u32,
    /// The viewport its first frame was baked for, in pixels. `None` for a
    /// pack of no frame.
    pub viewport: Option<[u32; 2]>,
}

/// A pack's [`Outline`], read without its table.
///
/// A table lists every tile and every frame of its pack and can run to more
/// than a hundred megabytes — more than some readers have memory for, when
/// all they want is which frames the pack holds. Those are scalars of the
/// table's root and of its first frame, and FlatBuffers says where a root,
/// a vector and their fields are: this follows the offsets and reads them, a
/// few bytes each, through `read`, which is handed ranges of the *file*.
///
/// `start` is where the blob region starts ([`blob_start`]). The layout
/// version is checked, as [`Pack::open_table`] checks it. The table is not
/// verified beyond what is read: a pack this calls readable may still be
/// refused by whoever opens its table in full.
///
/// The outer error is the reader's; the inner one is the pack's.
pub async fn outline_by<R, Fut, E>(start: u64, read: R) -> Result<Result<Outline, PackError>, E>
where
    R: Fn(std::ops::Range<u64>) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<u8>, E>>,
{
    let base = PREAMBLE as u64;
    let Some(len) = start.checked_sub(base).filter(|len| *len >= 4) else {
        return Ok(Err(PackError::Truncated { what: "table" }));
    };
    let window = read(base..base + len.min(ROOT_WINDOW)).await?;

    // `n` bytes at `at`, an offset within the table: from the window when it
    // holds them, from the file otherwise.
    let bytes = async |at: u64, n: u64| -> Result<Option<Vec<u8>>, E> {
        let Some(end) = at.checked_add(n).filter(|end| *end <= len) else {
            return Ok(None);
        };
        if let Some(held) = window.get(at as usize..end as usize) {
            return Ok(Some(held.to_vec()));
        }
        let got = read(base + at..base + end).await?;
        Ok((got.len() as u64 == n).then_some(got))
    };
    let u16_at = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
    let u32_of = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let bad = |what: &str| Ok(Err(PackError::Malformed(what.to_string())));

    // The vtable of the table at `table`: where each of its fields is.
    let slots_of = async |table: u64| -> Result<Result<Vec<u8>, &'static str>, E> {
        let Some(to_vtable) = bytes(table, 4).await? else {
            return Ok(Err("a table lies outside the table region"));
        };
        // A table points back to its vtable by a signed offset.
        let to_vtable = i64::from(i32::from_le_bytes([
            to_vtable[0],
            to_vtable[1],
            to_vtable[2],
            to_vtable[3],
        ]));
        let Some(vtable) = (table as i64)
            .checked_sub(to_vtable)
            .and_then(|v| u64::try_from(v).ok())
        else {
            return Ok(Err("a vtable lies outside the table region"));
        };
        let Some(sizes) = bytes(vtable, 4).await? else {
            return Ok(Err("a vtable lies outside the table region"));
        };
        let vtable_len = u64::from(u16_at(&sizes, 0));
        if !(4..=VTABLE_LIMIT).contains(&vtable_len) {
            return Ok(Err("a vtable is not one"));
        }
        Ok(bytes(vtable, vtable_len)
            .await?
            .ok_or("a vtable runs past the table region"))
    };
    // Where a field is from its table's start, or 0 when the writer left it
    // out.
    let offset_of = |slots: &[u8], slot: u16| {
        let slot = usize::from(slot);
        if slot + 2 > slots.len() {
            0
        } else {
            u64::from(u16_at(slots, slot))
        }
    };

    let Some(root) = bytes(0, 4).await? else {
        return bad("no root offset");
    };
    let table = u64::from(u32_of(&root));
    let slots = match slots_of(table).await? {
        Ok(slots) => slots,
        Err(what) => return bad(what),
    };

    // A field the writer left out is its default, which for these is 0.
    let mut fields = [0u32; 3];
    let wanted = [
        fb::Pack::VT_VERSION,
        fb::Pack::VT_FIRST_FRAME,
        fb::Pack::VT_LAST_FRAME,
    ];
    for (value, slot) in fields.iter_mut().zip(wanted) {
        let offset = offset_of(&slots, slot);
        if offset == 0 {
            continue;
        }
        let Some(field) = bytes(table + offset, 4).await? else {
            return bad("a field of the root lies outside the table");
        };
        *value = u32_of(&field);
    }
    let [version, first, last] = fields;
    if !READABLE.contains(&version) {
        return Ok(Err(PackError::Version { found: version }));
    }

    // The frames: a vector of tables, each reached by its own offset. Its
    // length is how many there are, and the first one's view is the picture.
    let (mut frames, mut viewport) = (0, None);
    let offset = offset_of(&slots, fb::Pack::VT_FRAMES);
    if offset != 0 {
        let at = table + offset;
        let Some(to_vector) = bytes(at, 4).await? else {
            return bad("the frames lie outside the table");
        };
        let vector = at + u64::from(u32_of(&to_vector));
        let Some(head) = bytes(vector, 4).await? else {
            return bad("the frames lie outside the table");
        };
        frames = u32_of(&head);
        if frames > 0 {
            let Some(to_frame) = bytes(vector + 4, 4).await? else {
                return bad("the frames run past the table");
            };
            let frame = vector + 4 + u64::from(u32_of(&to_frame));
            let slots = match slots_of(frame).await? {
                Ok(slots) => slots,
                Err(what) => return bad(what),
            };
            let offset = offset_of(&slots, fb::Frame::VT_VIEW);
            if offset != 0 {
                // A view is a struct, held in its frame: twelve doubles, the
                // viewport the tenth and eleventh.
                let Some(view) = bytes(frame + offset, 96).await? else {
                    return bad("a view lies outside the table");
                };
                let f64_at = |at: usize| {
                    let mut b = [0u8; 8];
                    b.copy_from_slice(&view[at..at + 8]);
                    f64::from_le_bytes(b)
                };
                let side = |v: f64| (v.is_finite() && v >= 1.0).then_some(v.round() as u32);
                viewport = side(f64_at(72)).zip(side(f64_at(80))).map(|(w, h)| [w, h]);
            }
        }
    }
    Ok(Ok(Outline {
        first,
        last,
        frames,
        viewport,
    }))
}

/// The blob digest, folded as the bytes arrive — for a reader that streams a
/// pack in rather than holding it whole before checking it.
#[derive(Debug, Clone, Copy)]
pub struct Fnv1a(u64);

impl Default for Fnv1a {
    fn default() -> Self {
        Self(FNV_OFFSET)
    }
}

impl Fnv1a {
    pub fn update(&mut self, bytes: &[u8]) {
        self.0 = fnv1a_fold(self.0, bytes);
    }

    pub fn finish(self) -> u64 {
        self.0
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    fnv1a_fold(FNV_OFFSET, bytes)
}

/// FNV-1a continued from a running state.
///
/// The blob no longer exists as one slice — it is written as it is produced —
/// so `blob_digest` is folded in chunk by chunk. FNV-1a is a pure fold over
/// bytes, so this is the same number the one-shot version gives for the same
/// stream; [`fnv1a`] is now that fold started from the offset basis, and the
/// tests hold the two against each other.
fn fnv1a_fold(mut hash: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// A stable name for the scene a pack is the bake of.
///
/// FNV-1a over whatever the caller declares the scene to be — the camera path,
/// the asset ids, the viewport, the settings that move a selection. Stable
/// across processes and architectures, which `DefaultHasher` explicitly is
/// not, and a digest that changed for its own reasons would be worse than none.
///
/// It exists so the two halves of a split pipeline can disagree **loudly**.
/// A bake writes it; a render computes it from the scene it was asked for and
/// refuses a pack that answers differently. Without it, rendering last week's
/// bake of a different trajectory is a silent success.
pub fn scene_digest(parts: &[&[u8]]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (i, part) in parts.iter().enumerate() {
        // The separator is what stops ("ab", "c") and ("a", "bc") colliding.
        for byte in part.iter().copied().chain(std::iter::once(0xff)) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= i as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The pack format is little-endian, and the payloads are handed back to a C
/// ABI as raw memory.
///
/// Stated as a compile error rather than left implicit: on a big-endian target
/// a reader would hand a renderer byte-swapped vertices, which does not fail —
/// it draws a scrambled globe. Every target this ships to is little-endian, so
/// this is a guard against a surprise, not a limitation anyone is living with.
#[cfg(target_endian = "big")]
compile_error!("tuile-pack payloads are little-endian; add a conversion first");

#[cfg(test)]
mod digest_tests {
    use super::*;

    #[test]
    fn the_digest_is_the_same_string_every_run() {
        // Pinned: the whole point is that two processes agree.
        assert_eq!(scene_digest(&[b"orbit", b"1:48"]), "ef3ab95ffe76ab43");
    }

    #[test]
    fn the_parts_cannot_be_reshuffled_into_the_same_name() {
        assert_ne!(scene_digest(&[b"ab", b"c"]), scene_digest(&[b"a", b"bc"]));
        assert_ne!(scene_digest(&[b"a", b"b"]), scene_digest(&[b"b", b"a"]));
        assert_ne!(scene_digest(&[b"a"]), scene_digest(&[b"a", b""]));
    }
}
