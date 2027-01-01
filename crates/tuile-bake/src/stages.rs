// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What a bake makes of the frames it converged, up to the pack.
//!
//! Three stages, each a function of what it is handed — [`Selecting`] in
//! the frames' order, [`ToReady::make`] on any thread in any order,
//! [`InOrder`] in their order again — and nothing here that waits, times or
//! opens a file. What moves the frames from one to the next is the driver
//! (`driver.rs`).

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tuile_pack::{BakedTile, NightWorn, PackWriter, TextureFormat};

use crate::tile::TileNight;
use crate::{Frame, HeldDrape, TileGeometry};

/// How a pack is named.
#[derive(Clone)]
pub enum SceneName {
    /// The caller knows the scene: every pose was known before the bake.
    Given(String),
    /// Named over the poses actually baked, with these settings (see
    /// [`crate::bake::bake_settings`]).
    OfPoses { settings: String },
}

/// What the pack already holds, mirrored for the loader so it never fetches a
/// drape twice.
///
/// The pack is the authority — `FrameWriter::push_known` reads its real index
/// — and this mirrors it for the one caller that has to know the answer
/// *before* the request goes out: the loader asks from a worker thread, deep
/// inside a fetch, while the writer is borrowed mutably by the frame loop.
///
/// A divergence cannot pass silently: a tile the loader withheld arrives with
/// no imagery, so if `push_known` then fails to find it, [`baked_tile`] refuses
/// a drape with no texture rather than storing bare ground.
#[derive(Clone, Default)]
pub struct PackedMirror(Arc<Mutex<HashSet<(u64, u64)>>>);

impl PackedMirror {
    pub fn new() -> Self {
        Self::default()
    }

    /// The loader's side, for [`crate::GlobeConfig::held_drape`].
    pub fn held_drape(&self) -> HeldDrape {
        let packed = Arc::clone(&self.0);
        HeldDrape::new(move |id, drape| packed.lock().is_ok_and(|held| held.contains(&(id, drape))))
    }

    /// Says the pack holds tile `id` with drape `drape`: what a bake says
    /// as soon as the frame that adds it is selected.
    pub fn hold(&self, id: u64, drape: u64) {
        if let Ok(mut held) = self.0.lock() {
            held.insert((id, drape));
        }
    }
}

/// What a pack carries for its tiles: the tiles, references to them in the
/// tile store, or both — and which layers of the store the references name.
#[derive(Debug, Clone, PartialEq)]
pub struct PackContent {
    pub content: tuile_pack::Content,
    pub terrain_layer: String,
    pub imagery_layer: String,
    /// The store's layer of the night lights, empty for none.
    pub night_layer: String,
    /// The store's layers of the imagery's substitutes, in order: empty
    /// for none ([`tuile_pack::StoreTile::substitute_index`]).
    pub substitute_layers: Vec<String>,
    /// What relief the pack is the bake of, in words
    /// ([`tuile_pack::Relief`]): kept by every pack, embedded or not,
    /// because a store layer's number names nothing a person reads.
    /// Unsaid where the caller does not name it.
    pub relief: tuile_pack::Relief,
}

impl PackContent {
    /// The tiles themselves and nothing of the store: what a pack always was.
    pub fn embedded() -> Self {
        Self {
            content: tuile_pack::Content::Embedded,
            terrain_layer: String::new(),
            imagery_layer: String::new(),
            night_layer: String::new(),
            substitute_layers: Vec::new(),
            relief: tuile_pack::Relief::unsaid(),
        }
    }
}

/// What is baked: the range, the picture, and what the pack says and holds.
pub(crate) struct Order {
    pub first: u32,
    pub last: u32,
    pub viewport: (f64, f64),
    pub scene: SceneName,
    /// How the selection was culled, written into the pack.
    pub culling: String,
    pub content: PackContent,
    pub packed: PackedMirror,
}

impl Order {
    /// Refuses a range that is not one of frames.
    pub(crate) fn checked(self) -> Result<Self, String> {
        if self.first == 0 || self.first > self.last {
            return Err(format!(
                "frames {}:{} is not a range of frames",
                self.first, self.last
            ));
        }
        Ok(self)
    }

    /// How many frames it is.
    pub(crate) fn frames(&self) -> usize {
        (self.last - self.first) as usize + 1
    }
}

/// How many frames ahead of the one it converges a bake announces, unless
/// its shell says otherwise.
pub(crate) const FRAMES_AHEAD: usize = 8;

/// The frames announced at the frame `index` of a sequence of `len`, `ahead`
/// of them: a frame's tiles are its neighbours', and the session's pass over
/// the views ahead costs as many views as it is given, so they are renewed
/// each half of that, and the pass runs again only when the frames ahead
/// moved on. `None` where the frames announced last still hold.
pub(crate) fn coming(ahead: usize, index: usize, len: usize) -> Option<std::ops::Range<usize>> {
    index
        .is_multiple_of((ahead / 2).max(1))
        .then(|| (index + 1).min(len)..(index + 1 + ahead).min(len))
}

/// How long a frame's pose took to decide and its selection to converge, as
/// the shell's clock says: said in the log, and nothing else.
#[derive(Clone, Copy, Default)]
pub(crate) struct Took {
    pub selected_in: Duration,
    pub pose_in: Duration,
}

/// The first stage: frames as they converge, one after the other, and what
/// the pack will hold once all of them are written.
pub(crate) struct Selecting {
    pub order: Arc<Order>,
    /// What the pack will hold once every frame selected so far is written:
    /// the writer's index, ahead of it.
    will_hold: HashSet<(u64, u64)>,
    /// The night drapes the pack will hold: a pool of their own.
    will_hold_night: HashSet<(u64, u64)>,
    /// The poses baked, frame `first` first.
    pub poses: Vec<tuile_tape::Frame>,
    /// What each frame converged on, frame `first` first.
    pub selections: Vec<u64>,
}

impl Selecting {
    pub(crate) fn new(order: Arc<Order>) -> Self {
        let frames = order.frames();
        Self {
            order,
            will_hold: HashSet::new(),
            will_hold_night: HashSet::new(),
            poses: Vec::with_capacity(frames),
            selections: Vec::with_capacity(frames),
        }
    }

    /// Takes frame `number` in, converged from `pose`: decides which of its
    /// tiles are new to the pack, and tells the loader the pack holds them.
    pub(crate) fn took(
        &mut self,
        number: u32,
        pose: tuile_tape::Frame,
        frame: Frame,
        took: Took,
    ) -> ToReady {
        self.selections.push(tuile_core::determinism::digest(
            frame.tiles.iter().map(|t| t.tile.0),
        ));
        // The loader is told of each record as soon as it is chosen, by
        // the identity it asks about before it composes the drape again:
        // the ground's, and the night drape's.
        let packed = &self.order.packed;
        let hold = |set: &mut HashSet<(u64, u64)>, key: (u64, u64)| {
            let new = set.insert(key);
            if new {
                packed.hold(key.0, key.1);
            }
            new
        };
        let new: Vec<Fresh> = frame
            .tiles
            .iter()
            .map(|tile| Fresh {
                ground: hold(&mut self.will_hold, (tile.tile.0, tile.drape())),
                night: tile
                    .night_drape()
                    .is_some_and(|n| hold(&mut self.will_hold_night, (tile.tile.0, n))),
            })
            .collect();
        self.poses.push(pose);
        ToReady {
            number,
            view: tuile_pack::BakedView {
                position: pose.position,
                direction: pose.direction,
                up: pose.up,
                viewport_px: [self.order.viewport.0, self.order.viewport.1],
                fovy_rad: pose.fovy,
            },
            origin: self.poses[0].position,
            frame,
            new,
            content: self.order.content.content,
            took,
        }
    }

    /// The name of the scene baked: given, or taken over the poses baked.
    pub(crate) fn scene(&self) -> String {
        match &self.order.scene {
            SceneName::Given(scene) => scene.clone(),
            SceneName::OfPoses { settings } => {
                digest_of_scene(&self.poses, self.order.viewport, settings)
            }
        }
    }
}

/// The second stage's work: a converged frame to be made ready. It owns
/// all it touches, and is made on any thread.
pub(crate) struct ToReady {
    number: u32,
    view: tuile_pack::BakedView,
    origin: [f64; 3],
    frame: Frame,
    new: Vec<Fresh>,
    content: tuile_pack::Content,
    took: Took,
}

impl ToReady {
    /// The frame as the writer takes it: its new tiles encoded for the pack.
    pub(crate) fn make(self) -> Ready {
        let entries = self
            .frame
            .tiles
            .iter()
            .zip(&self.new)
            .enumerate()
            .map(|(index, (tile, new))| self.entry(index, tile, *new))
            .collect();
        Ready {
            number: self.number,
            view: self.view,
            origin: self.origin,
            entries,
            selected: self.frame.tiles.len(),
            reused: self.new.iter().filter(|new| !new.ground).count(),
            selected_in: self.took.selected_in,
            pose_in: self.took.pose_in,
        }
    }

    fn entry(&self, index: usize, tile: &Arc<TileGeometry>, new: Fresh) -> Result<Entry, String> {
        let night = night_entry(tile, new.night)?;
        if new.ground {
            return packed_tile(&self.frame, index, tile, self.content)
                .map(|t| Entry::New(Box::new(t), night));
        }
        Ok(Entry::Known {
            id: tile.tile.0,
            drape: tile.drape(),
            night,
        })
    }
}

/// The last stage: frames as they are made ready, written in the order of
/// their numbers — each one as soon as every frame before it is.
///
/// `open` opens the pack, for a scene and a render origin: where its
/// payload rests until it is finished is the shell's to say.
pub(crate) struct InOrder<O> {
    order: Arc<Order>,
    open: O,
    writer: Option<PackWriter>,
    waiting: BTreeMap<u32, Ready>,
    next: u32,
}

impl<O> InOrder<O>
where
    O: FnMut(String, [f64; 3]) -> Result<PackWriter, String>,
{
    pub(crate) fn new(order: Arc<Order>, open: O) -> Self {
        Self {
            next: order.first,
            order,
            open,
            writer: None,
            waiting: BTreeMap::new(),
        }
    }

    /// Takes a frame made ready, whichever it is.
    pub(crate) fn take(&mut self, ready: Ready) {
        self.waiting.insert(ready.number, ready);
    }

    /// Whether the next frame to write is there.
    pub(crate) fn has_next(&self) -> bool {
        self.waiting.contains_key(&self.next)
    }

    /// Writes the next frame, if it is there: whether it was.
    pub(crate) fn write_next(&mut self) -> Result<bool, String> {
        let Some(ready) = self.waiting.remove(&self.next) else {
            return Ok(false);
        };
        let entries = ready
            .entries
            .map_err(|e| format!("frame {}: {e}", ready.number))?;
        // The writer is opened on the first pose, which is the render
        // origin the pack's positions are relative to. The pack stores
        // each tile's own ECEF origin, so this is carried for the
        // consumer that rebases, not used to move anything here.
        let writer = match &mut self.writer {
            Some(writer) => writer,
            None => {
                let scene = match &self.order.scene {
                    SceneName::Given(scene) => scene.clone(),
                    SceneName::OfPoses { .. } => String::new(),
                };
                let content = &self.order.content;
                self.writer.insert(
                    (self.open)(scene, ready.origin)?
                        .culling(&self.order.culling)
                        .with_content(
                            content.content,
                            &content.terrain_layer,
                            &content.imagery_layer,
                        )
                        .with_night_layer(&content.night_layer)
                        .with_substitute_layers(&content.substitute_layers)
                        .with_relief(content.relief.clone()),
                )
            }
        };
        let mut open = writer.begin_frame(ready.number, ready.view);
        for entry in entries {
            match entry {
                Entry::Known { id, drape, night } => {
                    if !open.push_known_wearing(id, drape, night) {
                        return Err(format!(
                            "frame {}: tile {id} with drape {drape:016x}, or its night \
                             drape, was to be in the pack by now, and is not",
                            ready.number
                        ));
                    }
                }
                Entry::New(tile, night) => {
                    let id = tile.id;
                    if !open.push_wearing(*tile, night) {
                        return Err(format!(
                            "frame {}: tile {id}'s night drape was to be in the pack by \
                             now, and is not",
                            ready.number
                        ));
                    }
                }
            }
        }
        open.end();
        tracing::info!(
            frame = ready.number,
            selected = ready.selected,
            reused = ready.reused,
            seconds = ready.selected_in.as_secs_f64(),
            pose_seconds = ready.pose_in.as_secs_f64(),
            "BAKE-FRAME"
        );
        self.next += 1;
        Ok(true)
    }

    /// The pack, every frame taken being written; `None` when none was.
    pub(crate) fn done(self) -> Result<Option<PackWriter>, String> {
        // Every frame selected was made ready, or the bake stopped short of
        // one and says why elsewhere: one left waiting is a frame lost.
        if let Some(number) = self.waiting.keys().next() {
            return Err(format!(
                "frame {} never came to be written, frame {number} waits for it",
                self.next
            ));
        }
        Ok(self.writer)
    }
}

/// One tile of a frame as the writer takes it: one the pack will already
/// hold by then, or one to add — each with the night drape it wears, held
/// or to add on its own.
pub(crate) enum Entry {
    Known {
        id: u64,
        drape: u64,
        night: Option<NightWorn>,
    },
    New(Box<BakedTile>, Option<NightWorn>),
}

/// What of a tile the pack will hold by the time its frame is written: its
/// ground's record, its night drape's.
#[derive(Clone, Copy)]
struct Fresh {
    ground: bool,
    night: bool,
}

/// The night drape `tile` wears as its frame's writer takes it: held by the
/// pack already unless `fresh`. A fresh one an ancestor's withheld drape
/// stood in for is made from the ancestor's record; a fresh one the source
/// noted nothing of is refused: there is nothing to refer to.
pub(crate) fn night_entry(tile: &TileGeometry, fresh: bool) -> Result<Option<NightWorn>, String> {
    Ok(match &tile.night {
        None => None,
        Some(TileNight::Placed { drape, placements }) if fresh => Some(NightWorn::New {
            drape: *drape,
            placements: placements.clone(),
        }),
        Some(TileNight::HeldThrough {
            drape,
            ancestor,
            uv,
        }) if fresh => Some(NightWorn::Through {
            drape: *drape,
            ancestor: *ancestor,
            uv: *uv,
        }),
        Some(TileNight::Unnamed(_)) if fresh => {
            return Err(format!(
                "tile {} wears a night drape its source noted nothing of: there is \
                 nothing to refer to",
                tile.tile.0
            ))
        }
        Some(night) => Some(NightWorn::Known {
            drape: night.drape(),
        }),
    })
}

/// A frame, made ready for the writer.
pub(crate) struct Ready {
    pub number: u32,
    pub view: tuile_pack::BakedView,
    /// The first pose: the render origin a pack is opened with.
    pub origin: [f64; 3],
    pub entries: Result<Vec<Entry>, String>,
    pub selected: usize,
    pub reused: usize,
    pub selected_in: std::time::Duration,
    pub pose_in: std::time::Duration,
}

/// The name of the scene a pack is the bake of.
///
/// Everything that changes what a frame contains goes in, and nothing else. In
/// particular the frame range does **not**: two shards of one shot bake
/// different ranges of the same scene, and they must agree on its name.
///
/// # The camera path, not the file that carried it
///
/// Taken over the **poses**, canonically: ten little-endian `f64` per frame, in
/// order. Hashing the tape's bytes renamed every scene whenever the container
/// changed — writer version, repeated schemas, `HashMap` order — measured on 16
/// September 2026, when two bakes of one trajectory landed under
/// `fb45fe68fb26e559` and `05274f175b83df6a`, and both were right.
pub fn digest_of_scene(
    poses: &[tuile_tape::Frame],
    viewport: (f64, f64),
    settings: &str,
) -> String {
    let mut path = Vec::with_capacity(poses.len() * 10 * 8);
    for pose in poses {
        for value in pose
            .position
            .iter()
            .chain(&pose.direction)
            .chain(&pose.up)
            .chain(std::slice::from_ref(&pose.fovy))
        {
            path.extend_from_slice(&value.to_le_bytes());
        }
    }
    tuile_pack::scene_digest(&[
        &path,
        &viewport.0.to_le_bytes(),
        &viewport.1.to_le_bytes(),
        settings.as_bytes(),
    ])
}

/// Vertex data as the pack stores it: little-endian, whatever the host is.
///
/// Spelled out rather than cast, because a cast would write the host's order
/// and makes the format a thing the file says rather than a thing the writer
/// remembers.
pub(crate) fn f32x3_le(values: &[[f32; 3]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(values.len() * 12);
    for v in values {
        for c in v {
            out.extend_from_slice(&c.to_le_bytes());
        }
    }
    out
}

pub(crate) fn f32x2_le(values: &[[f32; 2]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(values.len() * 8);
    for v in values {
        for c in v {
            out.extend_from_slice(&c.to_le_bytes());
        }
    }
    out
}

pub(crate) fn u32_le(values: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(values.len() * 4);
    for v in values {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Whether a tile can be stored, given the drape it names and what it carries.
///
/// - drape 0, no texture — terrain with no imagery. Legitimate: the geometry
///   debug view, and any tile the provider covers with nothing.
/// - drape 0, a texture — a texture the tile owns rather than one we composed.
/// - a drape, a texture — the ordinary draped tile.
/// - **a drape, no texture** — the pixels are nowhere. Refused.
pub(crate) fn drape_has_its_pixels(drape: u64, has_texture: bool) -> bool {
    drape == 0 || has_texture
}

/// One tile, in the shape the pack stores and the ABI hands out.
///
/// The mapping is deliberately the same one `tuile_frame_tile` makes, field for
/// field: a pack is a substitute for a live session, and a substitute that
/// reshapes the data is a second implementation.
/// One tile as a pack of `content` takes it.
///
/// A tile that still has its mesh and its picture goes as [`baked_tile`]
/// makes it, whatever the pack keeps of it. A tile finished by identity
/// ([`crate::Finish::Identity`]) has neither: it can only go into a pack that
/// refers to the tile store, and only with its references — then the record
/// is the one the same tile would have left with its pictures, since such a
/// pack stores a tile's counts and never its bytes.
pub fn packed_tile(
    frame: &Frame,
    index: usize,
    tile: &Arc<TileGeometry>,
    content: tuile_pack::Content,
) -> Result<BakedTile, String> {
    let Some(shape) = tile.shape else {
        return baked_tile(frame, index, tile);
    };
    if content != tuile_pack::Content::References {
        return Err(format!(
            "tile {} was finished by identity and has no mesh or picture to embed: \
             only a pack by reference can take it",
            tile.tile.0
        ));
    }
    let Some(refs) = tile.refs.clone() else {
        return Err(format!(
            "tile {} was finished by identity and its source noted nothing of where it \
             comes from: there is nothing to refer to",
            tile.tile.0
        ));
    };
    Ok(BakedTile {
        id: tile.tile.0,
        drape: tile.drape(),
        origin_ecef: tile.origin_ecef.to_array(),
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        indices: Vec::new(),
        vertex_count: shape.vertex_count,
        index_count: shape.index_count,
        base_color_factor: shape.base_color_factor,
        // What the picture would have been encoded as, had it been made.
        texture_format: if tile.drape() != 0 {
            TextureFormat::Png
        } else {
            TextureFormat::None
        },
        refs: Some(refs),
        texture: None,
    })
}

pub fn baked_tile(
    frame: &Frame,
    index: usize,
    tile: &Arc<TileGeometry>,
) -> Result<BakedTile, String> {
    // One prim per tile, as the consumer expects; terrain produces one mesh.
    let mesh = tile
        .content
        .meshes
        .first()
        .ok_or_else(|| format!("tile {} carries no mesh", tile.tile.0))?;

    // Index 0 only: a terrain tile carries one draped mosaic. A tile with
    // several would need the pack to hold several, and nothing produces one —
    // so this fails loudly rather than silently baking the first of many.
    let texture = frame
        .texture_png(index, 0)
        .map_err(|e| format!("tile {}: {e}", tile.tile.0))?;
    if frame
        .texture_png(index, 1)
        .map_err(|e| format!("tile {}: {e}", tile.tile.0))?
        .is_some()
    {
        return Err(format!(
            "tile {} carries more than one texture; the pack holds one",
            tile.tile.0
        ));
    }

    // A tile that names a drape and carries no texture is bare ground: the
    // loader withheld the imagery because the pack was said to hold this drape,
    // and then the pack did not hold it. Storing it would put real terrain in
    // the film under no picture at all, with every counter reading green.
    if !drape_has_its_pixels(tile.drape(), texture.is_some()) {
        return Err(format!(
            "tile {} names drape {:016x} and carries no texture: its imagery was \
             withheld for a pack that does not hold it",
            tile.tile.0,
            tile.drape()
        ));
    }

    Ok(BakedTile {
        id: tile.tile.0,
        drape: tile.drape(),
        origin_ecef: tile.origin_ecef.to_array(),
        positions: f32x3_le(&mesh.positions),
        normals: mesh
            .normals
            .as_ref()
            .map(|n| f32x3_le(n))
            .unwrap_or_default(),
        uvs: mesh.uvs.as_ref().map(|u| f32x2_le(u)).unwrap_or_default(),
        indices: u32_le(&mesh.indices),
        vertex_count: mesh.positions.len() as u32,
        index_count: mesh.indices.len() as u32,
        base_color_factor: mesh.material.base_color_factor,
        texture_format: if texture.is_some() {
            TextureFormat::Png
        } else {
            TextureFormat::None
        },
        refs: tile.refs.clone(),
        texture: texture.map(|t| t.png.clone()),
    })
}
