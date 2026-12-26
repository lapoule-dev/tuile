// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The loader's CPU work, stated as data so it can leave the thread that
//! polls the server — and the worker, where a thread is a Web Worker that
//! shares no memory.
//!
//! Two jobs, and they are the whole of what a load does that is both heavy and
//! pure, bytes in and buffers out:
//!
//! - [`ImageryDecode`]: a JPEG or PNG to RGBA8, resampled onto geographic
//!   spacing when the provider's grid is not, and the opaque-black check. By
//!   far the largest: a drape binds up to a dozen imagery tiles, each a full
//!   image decode and a per-texel resample. A tile stored already compressed
//!   (KTX 2.0) is transcoded or unpacked instead, by the consumer's
//!   [`StoredPlan`].
//! - [`TerrainDecode`]: a quantized-mesh tile to its vertices, indices,
//!   normals, edges and the availability it reveals.
//!
//! What stays on the loader's thread is what reads or writes its state — the
//! caches, the shared availability, the drape's composition — and the mesh
//! built from a decoded tile, which needs the tile's rectangle and is small
//! beside the two above.
//!
//! Each job implements [`Portable`]: natively it runs as a closure on the
//! host's pool and is never encoded; in a browser it is written to bytes,
//! posted to a decode worker, run there by [`serve`], and read back.

use bytes::Bytes;
use tuile_core::content::DecodedTexture;
use tuile_core::ground::WaterMask;
use tuile_core::offload::{self, Portable};
use tuile_core::raster::{self, ImageryCoord, Projection, TilingScheme};
use tuile_core::texels::{
    BlockFormat, ImageryEncode, ImageryFormat, ImageryPlan, StoredPlan, Texels,
};
use tuile_core::tone::{Tone, Tones};
use tuile_terrain::{AvailabilityRange, Header, QuantizedMesh};

/// Runs the job of this kind from its bytes: the whole registry a decode
/// worker needs. An unknown kind is a host built from another version of this
/// crate, and is said so rather than guessed at.
pub fn serve(kind: &str, input: Vec<u8>) -> Result<Vec<u8>, String> {
    match kind {
        ImageryDecode::KIND => offload::serve::<ImageryDecode>(input),
        TerrainDecode::KIND => offload::serve::<TerrainDecode>(input),
        other => Err(format!("no decode job is called {other:?}")),
    }
}

/// One imagery tile's bytes, to the texture drawn from it.
#[derive(Debug, Clone)]
pub struct ImageryDecode {
    /// The provider's encoded image.
    pub bytes: Bytes,
    /// The provider's grid, which says whether and how to resample.
    pub scheme: TilingScheme,
    /// The tile, which places the resampling.
    pub coord: ImageryCoord,
    /// What the consumer does with a tile stored already compressed: its own
    /// choice, [`StoredPlan::OFF`] unless it opted in. A JPEG or PNG ignores
    /// it.
    pub stored: StoredPlan,
    /// How the consumer holds a JPEG or PNG tile: its own choice,
    /// [`ImageryPlan::RGBA8`] unless it opted in. Under
    /// [`ImageryEncode::Cpu`] the job encodes the tile into the plan's block
    /// format here, mip chain included, and the blocks cross instead of the
    /// RGBA8 ([`tuile_core::texels::encode_on_cpu`]); a tile it cannot encode
    /// crosses as RGBA8. Every other plan leaves the RGBA8 as it is.
    pub plan: ImageryPlan,
    /// The tones a JPEG or PNG tile may be given ([`tuile_core::tone`]):
    /// at most [`tuile_core::tone::MAX_TONES`], with at most
    /// [`tuile_core::tone::MAX_MARKS`] marks each, checked where they are
    /// stated, so all of them cross to a worker.
    pub tones: Tones,
}

/// The texture, and whether it is entirely opaque black — a provider's way
/// of saying "no data", named where it is decoded. The error is the decoder's,
/// in its words.
pub type ImageryDecoded = Result<(DecodedTexture, bool), String>;

/// The scheme, the coord, the stored plan, the plan and the number of tones,
/// after the image and the tones: 29 + 20 + 3 + 2 + 1 bytes.
const IMAGERY_TRAILER: usize = 1 + 8 + 8 + 4 + 4 + 4 + 4 + 8 + 8 + 3 + 2 + 1;

/// One mark of a tone: its colour and its grey.
const MARK: usize = 3 + 1;

/// After the marks of a tone: its curve and their number.
const TONE_TRAILER: usize = 256 + 1;

/// The number of tones, and of a tone's marks, each cross as one byte
/// (`FITS`).
const _: () = assert!(
    tuile_core::tone::MAX_TONES <= u8::MAX as usize
        && tuile_core::tone::MAX_MARKS <= u8::MAX as usize
);

/// The form of an imagery answer's texels, before its outcome byte.
const FORM_RGBA8: u8 = 0;
const FORM_BC7: u8 = 1;
const FORM_ASTC: u8 = 2;

/// An imagery answer's numbers, after its texels: width, height, the black
/// flag, the form and the level count.
const ANSWER_TRAILER: usize = 4 + 4 + 1 + 1 + 1;

fn format_tag(f: ImageryFormat) -> u8 {
    match f {
        ImageryFormat::Rgba8 => FORM_RGBA8,
        ImageryFormat::Bc7 => FORM_BC7,
        ImageryFormat::Astc4x4 => FORM_ASTC,
    }
}

fn encode_tag(e: ImageryEncode) -> u8 {
    match e {
        ImageryEncode::None => 0,
        ImageryEncode::Gpu => 1,
        ImageryEncode::Cpu => 2,
        ImageryEncode::Transcode => 3,
    }
}

fn tag_encode(tag: u8) -> Result<ImageryEncode, String> {
    match tag {
        0 => Ok(ImageryEncode::None),
        1 => Ok(ImageryEncode::Gpu),
        2 => Ok(ImageryEncode::Cpu),
        3 => Ok(ImageryEncode::Transcode),
        other => Err(format!("no encoder is numbered {other}")),
    }
}

fn tag_format(tag: u8) -> Result<ImageryFormat, String> {
    match tag {
        FORM_RGBA8 => Ok(ImageryFormat::Rgba8),
        FORM_BC7 => Ok(ImageryFormat::Bc7),
        FORM_ASTC => Ok(ImageryFormat::Astc4x4),
        other => Err(format!("no texel form is numbered {other}")),
    }
}

impl Portable for ImageryDecode {
    const KIND: &'static str = "imagery";
    type Output = ImageryDecoded;

    fn run(self) -> ImageryDecoded {
        // Black is named on the tile as its origin sent it — before its tone,
        // which may make a sea that is not black look it — and before any
        // encode: block-compressed texels are never called black.
        let (tex, black) = raster::decode_imagery_judged(
            &self.bytes,
            &self.scheme,
            self.coord,
            self.stored,
            &self.tones,
        )
        .map_err(|e| e.to_string())?;
        Ok((encoded_on_cpu(tex, self.plan), black))
    }

    /// The image first and the numbers after, so the far side reads them off
    /// the end and keeps the image where it lies: no copy of the bulk.
    fn encode(&self) -> Vec<u8> {
        let tones: &[Tone] = &self.tones;
        let sizes = tones.iter().map(|t| t.marks().len() * MARK + TONE_TRAILER);
        let size = self.bytes.len() + sizes.sum::<usize>() + IMAGERY_TRAILER;
        let mut out = Vec::with_capacity(size);
        out.extend_from_slice(&self.bytes);
        // Read from the end, so the last goes first.
        for tone in tones.iter().rev() {
            for (colour, grey) in tone.marks() {
                out.extend_from_slice(colour);
                out.push(*grey);
            }
            out.extend_from_slice(tone.curve());
            // At most `MAX_MARKS`, a byte's worth (`FITS`).
            out.push(tone.marks().len() as u8);
        }
        let s = &self.scheme;
        out.push(match s.projection {
            Projection::WebMercator => 0,
            Projection::Geographic => 1,
        });
        out.extend_from_slice(&s.root_tiles_x.to_le_bytes());
        out.extend_from_slice(&s.root_tiles_y.to_le_bytes());
        out.extend_from_slice(&s.tile_size.to_le_bytes());
        out.extend_from_slice(&s.minimum_level.to_le_bytes());
        out.extend_from_slice(&s.maximum_level.to_le_bytes());
        out.extend_from_slice(&self.coord.level.to_le_bytes());
        out.extend_from_slice(&self.coord.x.to_le_bytes());
        out.extend_from_slice(&self.coord.y.to_le_bytes());
        out.push(format_tag(self.stored.uastc));
        out.push(u8::from(self.stored.keep_bc7));
        out.push(u8::from(self.stored.keep_astc));
        out.push(format_tag(self.plan.target));
        out.push(encode_tag(self.plan.encode));
        // At most `MAX_TONES`, a byte's worth (`FITS`).
        out.push(tones.len() as u8);
        out
    }

    fn decode(mut bytes: Vec<u8>) -> Result<Self, String> {
        let start = bytes
            .len()
            .checked_sub(IMAGERY_TRAILER)
            .ok_or("an imagery job shorter than its own numbers")?;
        let mut r = Reader::new(&bytes[start..]);
        let projection = match r.u8()? {
            0 => Projection::WebMercator,
            1 => Projection::Geographic,
            other => return Err(format!("no projection is numbered {other}")),
        };
        let scheme = TilingScheme {
            projection,
            root_tiles_x: r.u64()?,
            root_tiles_y: r.u64()?,
            tile_size: r.u32()?,
            minimum_level: r.u32()?,
            maximum_level: r.u32()?,
        };
        let coord = ImageryCoord {
            level: r.u32()?,
            x: r.u64()?,
            y: r.u64()?,
        };
        let stored = StoredPlan {
            uastc: tag_format(r.u8()?)?,
            keep_bc7: r.u8()? != 0,
            keep_astc: r.u8()? != 0,
        };
        let plan = ImageryPlan {
            target: tag_format(r.u8()?)?,
            encode: tag_encode(r.u8()?)?,
        };
        let mut start = start;
        let mut tones = Vec::new();
        for _ in 0..r.u8()? {
            let short = "an imagery job shorter than its tones";
            let end = start;
            let count = *bytes[..end].last().ok_or(short)?;
            start = end
                .checked_sub(usize::from(count) * MARK + TONE_TRAILER)
                .ok_or(short)?;
            let mut r = Reader::new(&bytes[start..end]);
            let marks = (0..count).map(|_| Ok((r.take()?, r.u8()?)));
            let marks = marks.collect::<Result<Vec<_>, String>>()?;
            let tone = Tone::from_parts(marks, r.take()?).map_err(|e| e.to_string())?;
            tones.push(tone);
        }
        bytes.truncate(start);
        Ok(Self {
            bytes: Bytes::from(bytes),
            scheme,
            coord,
            stored,
            plan,
            tones: Tones::new(tones).map_err(|e| e.to_string())?,
        })
    }

    /// The texels first and the numbers after, for the same reason as the
    /// job's: the answer is a quarter of a megabyte, its header a few bytes.
    ///
    /// RGBA8 crosses as its pixels; blocks as their levels end to end, each
    /// level's length following from the size and the format.
    fn encode_output(output: ImageryDecoded) -> Vec<u8> {
        match output {
            Ok((tex, black)) => {
                let (width, height) = (tex.width, tex.height);
                let (mut out, form, levels) = match tex.texels {
                    Texels::Rgba8 { pixels, .. } => (pixels, FORM_RGBA8, 1),
                    Texels::Blocks { format, levels } => {
                        let Ok(count) = u8::try_from(levels.len()) else {
                            return failed(format!("{} levels of blocks", levels.len()));
                        };
                        (levels.concat(), format_tag(format.into()), count)
                    }
                };
                out.extend_from_slice(&width.to_le_bytes());
                out.extend_from_slice(&height.to_le_bytes());
                out.push(u8::from(black));
                out.push(form);
                out.push(levels);
                out.push(OK);
                out
            }
            Err(why) => failed(why),
        }
    }

    fn decode_output(mut bytes: Vec<u8>) -> Result<ImageryDecoded, String> {
        match bytes.pop() {
            Some(OK) => {}
            Some(FAILED) => return Ok(Err(utf8(bytes)?)),
            _ => return Err("an imagery answer with no outcome".into()),
        }
        let start = bytes
            .len()
            .checked_sub(ANSWER_TRAILER)
            .ok_or("an imagery answer shorter than its own numbers")?;
        let mut r = Reader::new(&bytes[start..]);
        let (width, height, black) = (r.u32()?, r.u32()?, r.u8()? != 0);
        let (form, count) = (tag_format(r.u8()?)?, r.u8()?);
        bytes.truncate(start);
        let Some(format) = form.block() else {
            if bytes.len() != width as usize * height as usize * 4 {
                return Err(format!(
                    "{} bytes of pixels for a {width}×{height} texture",
                    bytes.len()
                ));
            }
            return Ok(Ok((
                DecodedTexture::from_rgba8(width, height, bytes),
                black,
            )));
        };
        let mut levels = Vec::with_capacity(usize::from(count));
        let mut rest = bytes.as_slice();
        for level in 0..u32::from(count) {
            let len = BlockFormat::level_bytes(
                width.checked_shr(level).unwrap_or(0).max(1),
                height.checked_shr(level).unwrap_or(0).max(1),
            );
            if rest.len() < len {
                return Err(format!(
                    "level {level} of a {width}×{height} texture cut short"
                ));
            }
            let (head, tail) = rest.split_at(len);
            levels.push(head.to_vec());
            rest = tail;
        }
        if !rest.is_empty() || levels.is_empty() {
            return Err(format!(
                "{} bytes of blocks that are not {count} levels of a {width}×{height} texture",
                bytes.len()
            ));
        }
        Ok(Ok((
            DecodedTexture {
                width,
                height,
                texels: Texels::Blocks { format, levels },
            },
            black,
        )))
    }
}

/// `tex` as `plan` sends it: encoded into the plan's block format when the
/// plan encodes on the CPU and the texture is RGBA8, as it is otherwise. An
/// encode that cannot be done sends the RGBA8 — the ground is never left
/// without its texture.
fn encoded_on_cpu(tex: DecodedTexture, plan: ImageryPlan) -> DecodedTexture {
    let (ImageryEncode::Cpu, Some(format)) = (plan.encode, plan.target.block()) else {
        return tex;
    };
    if tex.rgba8().is_none() {
        return tex;
    }
    let started = web_time::Instant::now();
    match tuile_core::texels::encode_on_cpu(&tex, format) {
        Ok(texels) => {
            encode_took(format, started.elapsed());
            DecodedTexture {
                width: tex.width,
                height: tex.height,
                texels,
            }
        }
        Err(why) => {
            tracing::debug!(
                width = tex.width,
                height = tex.height,
                "imagery sent as RGBA8, not encoded on the CPU: {why}"
            );
            tex
        }
    }
}

/// Tiles the CPU encoder's console line sums over.
const ENCODES_PER_LINE: u32 = 32;

std::thread_local! {
    /// This thread's encodes since its last line: count, total, slowest.
    static ENCODES: std::cell::Cell<(u32, std::time::Duration, std::time::Duration)> =
        const { std::cell::Cell::new((0, std::time::Duration::ZERO, std::time::Duration::ZERO)) };
}

/// One console line every [`ENCODES_PER_LINE`] tiles a thread encodes: the
/// CPU path's cost per tile, mip chain included, where it is paid — a
/// browser's decode worker.
fn encode_took(format: BlockFormat, took: std::time::Duration) {
    tuile_core::metrics::metrics()
        .cpu_encode_seconds
        .record(took);
    let (count, total, peak) = ENCODES.get();
    let (count, total, peak) = (count + 1, total + took, peak.max(took));
    if count < ENCODES_PER_LINE {
        ENCODES.set((count, total, peak));
        return;
    }
    ENCODES.set((0, std::time::Duration::ZERO, std::time::Duration::ZERO));
    tracing::info!(
        ?format,
        tiles = count,
        mean_ms = format!("{:.1}", total.as_secs_f64() * 1000.0 / f64::from(count)),
        peak_ms = format!("{:.1}", peak.as_secs_f64() * 1000.0),
        "imagery encoded on the CPU"
    );
}

/// One terrain tile's quantized-mesh bytes, to the mesh.
#[derive(Debug, Clone)]
pub struct TerrainDecode {
    /// The tile as the source served it, already out of any transfer encoding.
    pub bytes: Vec<u8>,
}

/// The mesh, or the decoder's reason in its words.
pub type TerrainDecoded = Result<QuantizedMesh, String>;

impl Portable for TerrainDecode {
    const KIND: &'static str = "terrain";
    type Output = TerrainDecoded;

    fn run(self) -> TerrainDecoded {
        tuile_terrain::decode(&self.bytes).map_err(|e| e.to_string())
    }

    fn encode(&self) -> Vec<u8> {
        self.bytes.clone()
    }

    fn decode(bytes: Vec<u8>) -> Result<Self, String> {
        Ok(Self { bytes })
    }

    fn encode_output(output: TerrainDecoded) -> Vec<u8> {
        let mesh = match output {
            Ok(mesh) => mesh,
            Err(why) => return failed(why),
        };
        let n = mesh.vertex_count();
        let mut w = Writer(Vec::with_capacity(
            128 + n * 3 * 8 + mesh.indices.len() * 4 + n * 12,
        ));
        let h = &mesh.header;
        w.f64s(&h.center);
        w.f32(h.min_height);
        w.f32(h.max_height);
        w.f64s(&h.bounding_sphere_center);
        w.f64(h.bounding_sphere_radius);
        w.f64s(&h.horizon_occlusion);
        w.len(n);
        w.f64s(&mesh.u);
        w.f64s(&mesh.v);
        w.f64s(&mesh.height);
        w.u32s(&mesh.indices);
        match &mesh.normals {
            Some(normals) => {
                w.0.push(1);
                w.len(normals.len());
                for normal in normals {
                    for c in normal {
                        w.f32(*c);
                    }
                }
            }
            None => w.0.push(0),
        }
        for edge in &mesh.edges {
            w.u32s(edge);
        }
        match &mesh.metadata_available {
            Some(levels) => {
                w.0.push(1);
                w.len(levels.len());
                for ranges in levels {
                    w.len(ranges.len());
                    for range in ranges {
                        for v in [range.start_x, range.start_y, range.end_x, range.end_y] {
                            w.0.extend_from_slice(&v.to_le_bytes());
                        }
                    }
                }
            }
            None => w.0.push(0),
        }
        match &mesh.watermask {
            None => w.0.push(WATER_NONE),
            Some(WaterMask::Uniform(coverage)) => {
                w.0.push(WATER_UNIFORM);
                w.0.push(*coverage);
            }
            Some(WaterMask::Grid { side, coverage }) => {
                w.0.push(WATER_GRID);
                w.0.extend_from_slice(&side.to_le_bytes());
                w.len(coverage.len());
                w.0.extend_from_slice(coverage);
            }
        }
        w.0.extend_from_slice(&mesh.cut.to_le_bytes());
        w.0.push(OK);
        w.0
    }

    fn decode_output(mut bytes: Vec<u8>) -> Result<TerrainDecoded, String> {
        match bytes.pop() {
            Some(OK) => {}
            Some(FAILED) => return Ok(Err(utf8(bytes)?)),
            _ => return Err("a terrain answer with no outcome".into()),
        }
        let mut r = Reader::new(&bytes);
        let header = Header {
            center: r.f64x3()?,
            min_height: r.f32()?,
            max_height: r.f32()?,
            bounding_sphere_center: r.f64x3()?,
            bounding_sphere_radius: r.f64()?,
            horizon_occlusion: r.f64x3()?,
        };
        let n = r.len()?;
        let u = r.f64s(n)?;
        let v = r.f64s(n)?;
        let height = r.f64s(n)?;
        let count = r.len()?;
        let indices = r.u32s(count)?;
        let normals = match r.u8()? {
            0 => None,
            _ => {
                let count = r.len()?;
                let mut normals = Vec::with_capacity(count);
                for _ in 0..count {
                    normals.push([r.f32()?, r.f32()?, r.f32()?]);
                }
                Some(normals)
            }
        };
        let mut edges: [Vec<u32>; 4] = Default::default();
        for edge in &mut edges {
            let count = r.len()?;
            *edge = r.u32s(count)?;
        }
        let metadata_available = match r.u8()? {
            0 => None,
            _ => {
                let levels = r.len()?;
                let mut out = Vec::with_capacity(levels);
                for _ in 0..levels {
                    let count = r.len()?;
                    let mut ranges = Vec::with_capacity(count);
                    for _ in 0..count {
                        ranges.push(AvailabilityRange {
                            start_x: r.u64()?,
                            start_y: r.u64()?,
                            end_x: r.u64()?,
                            end_y: r.u64()?,
                        });
                    }
                    out.push(ranges);
                }
                Some(out)
            }
        };
        let watermask = match r.u8()? {
            WATER_NONE => None,
            WATER_UNIFORM => Some(WaterMask::Uniform(r.u8()?)),
            WATER_GRID => {
                let side = r.u32()?;
                let count = r.len()?;
                let coverage = r.bytes(count)?;
                Some(
                    WaterMask::grid(side, coverage)
                        .ok_or_else(|| "a water grid of the wrong size".to_owned())?,
                )
            }
            _ => return Err("a water mask of an unknown kind".into()),
        };
        let cut = r.u32()?;
        if !r.rest().is_empty() {
            return Err(format!("{} bytes after a terrain answer", r.rest().len()));
        }
        Ok(Ok(QuantizedMesh {
            header,
            u,
            v,
            height,
            indices,
            normals,
            edges,
            metadata_available,
            watermask,
            cut,
        }))
    }
}

/// The last byte of an answer: the job's own outcome.
const OK: u8 = 1;
const FAILED: u8 = 0;

/// A mesh's water mask in a terrain answer: none, one coverage, or a grid.
const WATER_NONE: u8 = 0;
const WATER_UNIFORM: u8 = 1;
const WATER_GRID: u8 = 2;

/// A job's own failure, as an answer: the reason, then [`FAILED`].
fn failed(why: String) -> Vec<u8> {
    let mut out = why.into_bytes();
    out.push(FAILED);
    out
}

fn utf8(bytes: Vec<u8>) -> Result<String, String> {
    String::from_utf8(bytes).map_err(|_| "a reason that is not text".to_owned())
}

/// Little-endian, front to back.
struct Writer(Vec<u8>);

impl Writer {
    fn len(&mut self, n: usize) {
        self.0.extend_from_slice(&(n as u64).to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f64(&mut self, v: f64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f64s(&mut self, vs: &[f64]) {
        for v in vs {
            self.f64(*v);
        }
    }
    fn u32s(&mut self, vs: &[u32]) {
        self.len(vs.len());
        for v in vs {
            self.0.extend_from_slice(&v.to_le_bytes());
        }
    }
}

/// [`Writer`]'s mirror, refusing to read past the end.
struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }
    fn take<const N: usize>(&mut self) -> Result<[u8; N], String> {
        if self.bytes.len() < N {
            return Err("a decode answer cut short".into());
        }
        let (head, rest) = self.bytes.split_at(N);
        self.bytes = rest;
        Ok(head.try_into().expect("N bytes"))
    }
    fn rest(&self) -> &'a [u8] {
        self.bytes
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take::<1>()?[0])
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take()?))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take()?))
    }
    fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_le_bytes(self.take()?))
    }
    fn f64(&mut self) -> Result<f64, String> {
        Ok(f64::from_le_bytes(self.take()?))
    }
    fn f64x3(&mut self) -> Result<[f64; 3], String> {
        Ok([self.f64()?, self.f64()?, self.f64()?])
    }
    /// A count, checked against what is left so a corrupt one cannot ask for
    /// an allocation the size of the address space.
    fn len(&mut self) -> Result<usize, String> {
        let n = usize::try_from(self.u64()?).map_err(|_| "a count too large")?;
        if n > self.bytes.len() {
            return Err(format!(
                "a count of {n} with {} bytes left",
                self.bytes.len()
            ));
        }
        Ok(n)
    }
    fn f64s(&mut self, n: usize) -> Result<Vec<f64>, String> {
        (0..n).map(|_| self.f64()).collect()
    }
    /// `n` bytes, which [`Self::len`] has already checked are there.
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.bytes.len() < n {
            return Err("a decode answer cut short".into());
        }
        let (head, rest) = self.bytes.split_at(n);
        self.bytes = rest;
        Ok(head)
    }
    fn u32s(&mut self, n: usize) -> Result<Vec<u32>, String> {
        (0..n).map(|_| self.u32()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real PNG, encoded here: 8×4, a gradient, so a texel out of place
    /// shows.
    fn png() -> Vec<u8> {
        let img = image::RgbaImage::from_fn(8, 4, |x, y| {
            image::Rgba([x as u8 * 30, y as u8 * 60, 7, 255])
        });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png)
            .expect("encode png");
        out.into_inner()
    }

    fn geographic_job() -> ImageryDecode {
        ImageryDecode {
            bytes: Bytes::from(png()),
            scheme: TilingScheme::geographic(),
            coord: ImageryCoord {
                level: 3,
                x: 5,
                y: 2,
            },
            stored: StoredPlan::OFF,
            plan: ImageryPlan::RGBA8,
            tones: Tones::default(),
        }
    }

    fn some_tones() -> Tones {
        let tones = [
            Tone::through([([9; 3], 27), ([38; 3], 16)], &[(0, 30), (255, 150)]),
            // The second mark is the picture's first pixel.
            Tone::through(
                [([1, 2, 3], 4), ([0, 0, 7], 160), ([5; 3], 6)],
                &[(0, 90), (255, 31)],
            ),
            // No tile is given this one.
            Tone::through([], &[(0, 1), (255, 2)]),
        ];
        Tones::new(tones.map(|t| t.expect("a tone"))).expect("tones")
    }

    /// The job crosses whole: the far side reads exactly the bytes, grid and
    /// tile the near side wrote.
    #[test]
    fn an_imagery_job_reads_back_as_it_was_written() {
        let mut job = geographic_job();
        job.scheme = TilingScheme {
            minimum_level: 1,
            maximum_level: 17,
            ..TilingScheme::web_mercator()
        };
        job.coord = ImageryCoord {
            level: 17,
            x: u64::from(u32::MAX) + 3,
            y: 99,
        };
        job.stored = StoredPlan {
            uastc: ImageryFormat::Astc4x4,
            keep_bc7: false,
            keep_astc: true,
        };
        job.plan = ImageryPlan {
            target: ImageryFormat::Bc7,
            encode: ImageryEncode::Cpu,
        };
        let back = ImageryDecode::decode(job.encode()).expect("decode");
        assert_eq!(back.plan, job.plan);
        assert_eq!(back.bytes, job.bytes);
        assert_eq!(back.scheme, job.scheme);
        assert_eq!(back.coord, job.coord);
        assert_eq!(back.stored, job.stored);
        assert!(ImageryDecode::decode(vec![0; 10]).is_err());
    }

    /// Tones, or none, arrive as they left, and the image with them.
    #[test]
    fn tones_cross_with_their_job() {
        for tones in [some_tones(), Tones::default()] {
            let job = ImageryDecode {
                tones,
                ..geographic_job()
            };
            let back = ImageryDecode::decode(job.encode()).expect("decode");
            assert_eq!(back.tones, job.tones);
            assert_eq!(back.bytes, job.bytes);
            assert_eq!((back.scheme, back.coord), (job.scheme, job.coord));
            assert_eq!((back.stored, back.plan), (job.stored, job.plan));
        }
    }

    /// A worker gives a tile the tone it would be given here.
    #[test]
    fn a_tone_is_applied_on_the_far_side() {
        let job = ImageryDecode {
            tones: some_tones(),
            ..geographic_job()
        };
        let here = job.clone().run().expect("decodes").0;
        let there =
            ImageryDecode::decode_output(serve(ImageryDecode::KIND, job.encode()).expect("served"))
                .expect("readable")
                .expect("decodes")
                .0;
        assert_eq!(there.texels, here.texels);
        assert_eq!(there.rgba8().expect("RGBA8")[..4], [160, 160, 160, 255]);
    }

    /// A job that lost part of its tones is an error, and one cut anywhere
    /// is never a panic.
    #[test]
    fn a_job_cut_short_is_an_error() {
        let whole = ImageryDecode {
            tones: some_tones(),
            ..geographic_job()
        }
        .encode();
        let image = png().len();
        assert!(ImageryDecode::decode(whole[image..].to_vec()).is_ok());
        for start in image + 1..whole.len() {
            assert!(
                ImageryDecode::decode(whole[start..].to_vec()).is_err(),
                "from {start}"
            );
        }
        for end in 0..whole.len() {
            let _ = ImageryDecode::decode(whole[..end].to_vec());
        }
    }

    /// Through bytes and back, the answer is the one running the job here
    /// gives: pixel for pixel, size, and the black flag.
    #[test]
    fn an_imagery_answer_through_bytes_is_the_answer_run_here() {
        for scheme in [TilingScheme::geographic(), TilingScheme::web_mercator()] {
            let job = ImageryDecode {
                scheme,
                ..geographic_job()
            };
            let here = job.clone().run().expect("decodes");
            let there = ImageryDecode::decode_output(
                serve(ImageryDecode::KIND, job.encode()).expect("served"),
            )
            .expect("readable")
            .expect("decodes");
            assert_eq!(
                (there.0.width, there.0.height),
                (here.0.width, here.0.height)
            );
            assert_eq!(there.0.rgba8().unwrap(), here.0.rgba8().unwrap());
            assert_eq!(there.1, here.1);
        }
    }

    /// A tile that does not decode is an answer, not a transport failure: it
    /// comes back as the decoder's own error, so nobody runs it twice.
    #[test]
    fn a_corrupt_image_comes_back_as_the_decoders_error() {
        let job = ImageryDecode {
            bytes: Bytes::from_static(b"not an image"),
            ..geographic_job()
        };
        let here = job.clone().run().expect_err("not an image");
        let answer = serve(ImageryDecode::KIND, job.encode()).expect("an answer");
        let there = ImageryDecode::decode_output(answer)
            .expect("readable")
            .expect_err("not an image");
        assert_eq!(there, here);
    }

    /// An all-black tile is named on the far side too.
    #[test]
    fn a_black_tile_is_named_through_bytes() {
        let black = image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 0, 0, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        black
            .write_to(&mut png, image::ImageFormat::Png)
            .expect("encode");
        let job = ImageryDecode {
            bytes: Bytes::from(png.into_inner()),
            ..geographic_job()
        };
        let (_, is_black) =
            ImageryDecode::decode_output(serve(ImageryDecode::KIND, job.encode()).expect("served"))
                .expect("readable")
                .expect("decodes");
        assert!(is_black);
    }

    /// A tile toned down to a black tile's greys is not called black, here
    /// or on the far side: black is judged on the tile as it came. A black
    /// tile with tones stated is still called black.
    #[test]
    fn black_is_judged_before_the_tone() {
        let level = tuile_core::empty_imagery::BLACK_LEVEL;
        // The gradient's first pixel is a mark; every other red goes as dark.
        let dark = Tone::through([([0, 0, 7], level)], &[(0, level), (255, level)]);
        let tones = Tones::new([dark.expect("a tone")]).expect("tones");
        let job = ImageryDecode {
            tones: tones.clone(),
            ..geographic_job()
        };
        let (here, black_here) = job.clone().run().expect("decodes");
        let pixels = here.rgba8().expect("RGBA8");
        assert!(
            tuile_core::empty_imagery::is_black_rgba8(pixels),
            "toned dark"
        );
        assert!(!black_here, "called black here");
        let (_, black_there) =
            ImageryDecode::decode_output(serve(ImageryDecode::KIND, job.encode()).expect("served"))
                .expect("readable")
                .expect("decodes");
        assert!(!black_there, "called black on the far side");

        let black = image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 0, 0, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        black
            .write_to(&mut png, image::ImageFormat::Png)
            .expect("encode");
        let job = ImageryDecode {
            bytes: Bytes::from(png.into_inner()),
            tones,
            ..geographic_job()
        };
        assert!(job.run().expect("decodes").1, "a black tile, toned");
    }

    const UASTC: &[u8] = include_bytes!("../../tuile-core/tests/fixtures/uastc/alps-0-crop.uastc");
    const ASTC: &[u8] = include_bytes!("../../tuile-core/tests/fixtures/uastc/alps-0-crop.astc");

    /// A KTX 2.0 tile of texcomp's reference UASTC blocks, 64² with its full
    /// chain (each level the first blocks of level 0).
    fn ktx2_tile() -> Vec<u8> {
        use texcomp::ktx2::{Format, Texture, UastcChannels};
        let levels = (0..7)
            .map(|l| UASTC[..BlockFormat::level_bytes(64 >> l, 64 >> l)].to_vec())
            .collect();
        texcomp::ktx2::write(&Texture::new(
            Format::Uastc(UastcChannels::Rgb),
            true,
            64,
            64,
            levels,
        ))
        .expect("a valid texture")
    }

    fn ktx2_job(stored: StoredPlan) -> ImageryDecode {
        ImageryDecode {
            bytes: Bytes::from(ktx2_tile()),
            stored,
            ..geographic_job()
        }
    }

    /// A stored tile, for a client that chose ASTC: transcoded in the worker,
    /// and every level crosses back as upstream's blocks, byte for byte.
    #[test]
    fn a_transcoded_tile_crosses_as_its_blocks() {
        let stored = StoredPlan {
            uastc: ImageryFormat::Astc4x4,
            keep_bc7: false,
            keep_astc: true,
        };
        let job = ktx2_job(stored);
        let here = job.clone().run().expect("transcodes");
        let there =
            ImageryDecode::decode_output(serve(ImageryDecode::KIND, job.encode()).expect("served"))
                .expect("readable")
                .expect("transcodes");
        assert_eq!((there.0.width, there.0.height), (64, 64));
        assert_eq!(there.0.texels, here.0.texels);
        let Texels::Blocks { format, levels } = &there.0.texels else {
            panic!("blocks expected");
        };
        assert_eq!(*format, BlockFormat::Astc4x4);
        assert_eq!(levels.len(), 7);
        for (l, level) in levels.iter().enumerate() {
            assert!(level[..] == ASTC[..level.len()], "level {l}");
        }
        assert!(!there.1, "blocks are never called black");
        assert_eq!(there.0.cost().gpu, here.0.cost().gpu);
    }

    /// Not opted in: the same tile comes back as RGBA8, unpacked, the same
    /// on both sides of the wire.
    #[test]
    fn a_stored_tile_unpacks_when_not_opted_in() {
        let job = ktx2_job(StoredPlan::OFF);
        let here = job.clone().run().expect("unpacks");
        let there =
            ImageryDecode::decode_output(serve(ImageryDecode::KIND, job.encode()).expect("served"))
                .expect("readable")
                .expect("unpacks");
        assert_eq!(there.0.resident_format(), ImageryFormat::Rgba8);
        assert_eq!(there.0.rgba8().map(<[u8]>::len), Some(64 * 64 * 4));
        assert_eq!(there.0.texels, here.0.texels);
    }

    /// A client whose plan encodes on the CPU (WebGL2): the decode worker
    /// sends the tile as blocks of the plan's format, its whole chain built
    /// there, and they cross the wire byte for byte. Black is still named on
    /// the decoded pixels. Any other plan leaves the RGBA8 as it was.
    #[test]
    fn a_cpu_planned_tile_crosses_as_its_blocks() {
        for format in [BlockFormat::Astc4x4, BlockFormat::Bc7] {
            let job = ImageryDecode {
                plan: ImageryPlan {
                    target: format.into(),
                    encode: ImageryEncode::Cpu,
                },
                ..geographic_job()
            };
            let rgba = geographic_job().run().expect("decodes").0;
            let here = job.clone().run().expect("encodes");
            let there = ImageryDecode::decode_output(
                serve(ImageryDecode::KIND, job.encode()).expect("served"),
            )
            .expect("readable")
            .expect("encodes");
            assert_eq!(there.0.texels, here.0.texels, "{format:?}");
            assert_eq!(
                there.0.texels,
                tuile_core::texels::encode_on_cpu(&rgba, format).expect("blocks"),
                "{format:?}"
            );
            let Texels::Blocks { levels, .. } = &there.0.texels else {
                panic!("{format:?}: blocks expected");
            };
            assert_eq!(levels.len(), 4, "8×4 down to 1×1");
            assert_eq!(there.0.resident_format(), format.into());
            assert!(there.0.cost().gpu < rgba.cost().gpu);
        }
        for plan in [
            ImageryPlan::RGBA8,
            ImageryPlan {
                target: ImageryFormat::Bc7,
                encode: ImageryEncode::Gpu,
            },
        ] {
            let tex = ImageryDecode {
                plan,
                ..geographic_job()
            }
            .run()
            .expect("decodes")
            .0;
            assert!(tex.rgba8().is_some(), "{plan:?}: RGBA8 crosses");
        }
    }

    /// A tile the CPU path cannot encode — not whole blocks — crosses as
    /// RGBA8: never a hole.
    #[test]
    fn a_tile_the_cpu_cannot_encode_crosses_as_rgba8() {
        let img = image::RgbaImage::from_pixel(6, 3, image::Rgba([40, 80, 120, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png)
            .expect("encode");
        let job = ImageryDecode {
            bytes: Bytes::from(png.into_inner()),
            plan: ImageryPlan {
                target: ImageryFormat::Astc4x4,
                encode: ImageryEncode::Cpu,
            },
            ..geographic_job()
        };
        let there =
            ImageryDecode::decode_output(serve(ImageryDecode::KIND, job.encode()).expect("served"))
                .expect("readable")
                .expect("decodes");
        assert_eq!(there.0.rgba8().map(<[u8]>::len), Some(6 * 3 * 4));
    }

    /// A corrupt KTX 2.0 tile is the decoder's error on both sides — a failed
    /// tile the ancestor covers — never a panic and never a texture.
    #[test]
    fn a_corrupt_ktx2_tile_comes_back_as_the_decoders_error() {
        let mut bytes = ktx2_tile();
        bytes.truncate(bytes.len() - 5);
        for stored in [
            StoredPlan::OFF,
            StoredPlan {
                uastc: ImageryFormat::Bc7,
                keep_bc7: true,
                keep_astc: false,
            },
        ] {
            let job = ImageryDecode {
                bytes: Bytes::from(bytes.clone()),
                ..ktx2_job(stored)
            };
            let here = job.clone().run().expect_err("corrupt");
            assert!(here.contains("KTX2"), "{here}");
            let there = ImageryDecode::decode_output(
                serve(ImageryDecode::KIND, job.encode()).expect("an answer"),
            )
            .expect("readable")
            .expect_err("corrupt");
            assert_eq!(there, here);
        }
    }

    /// Blocks whose levels do not add up to their size are refused.
    #[test]
    fn short_blocks_are_refused() {
        let blocks = DecodedTexture {
            width: 8,
            height: 8,
            texels: Texels::Blocks {
                format: BlockFormat::Bc7,
                levels: vec![vec![1; 64], vec![2; 16], vec![3; 16], vec![4; 16]],
            },
        };
        let answer = ImageryDecode::encode_output(Ok((blocks.clone(), false)));
        let back = ImageryDecode::decode_output(answer.clone())
            .expect("readable")
            .expect("blocks");
        assert_eq!(back.0.texels, blocks.texels);
        let mut short = answer;
        short.remove(0);
        assert!(ImageryDecode::decode_output(short).is_err());
    }

    /// A pixel count that does not match the size is refused, not drawn.
    #[test]
    fn a_short_texture_is_refused() {
        let mut answer = ImageryDecode::encode_output(Ok((
            DecodedTexture::from_rgba8(2, 2, vec![9; 16]),
            false,
        )));
        answer.remove(0);
        assert!(ImageryDecode::decode_output(answer).is_err());
        assert!(ImageryDecode::decode_output(Vec::new()).is_err());
    }

    fn mesh(normals: bool, metadata: bool) -> QuantizedMesh {
        QuantizedMesh {
            header: Header {
                center: [4_000_000.5, 300_000.25, 4_800_000.125],
                min_height: -12.5,
                max_height: 4810.0,
                bounding_sphere_center: [1.0, 2.0, 3.0],
                bounding_sphere_radius: 9876.5,
                horizon_occlusion: [0.1, 0.2, 0.3],
            },
            u: vec![0.0, 1.0, 0.0, 1.0 / 3.0],
            v: vec![0.0, 0.0, 1.0, 0.7],
            height: vec![0.5, 0.25, 1.0, 0.0],
            indices: vec![0, 1, 2, 1, 3, 2],
            normals: normals.then(|| vec![[0.0, 0.0, 1.0]; 4]),
            edges: [vec![0, 2], vec![0, 1], vec![1, 3], vec![2, 3]],
            metadata_available: metadata.then(|| {
                vec![
                    vec![AvailabilityRange {
                        start_x: 0,
                        start_y: 1,
                        end_x: 2,
                        end_y: 3,
                    }],
                    Vec::new(),
                ]
            }),
            watermask: None,
            cut: 2,
        }
    }

    /// Every field of a mesh crosses bit for bit, with and without its
    /// optional parts.
    #[test]
    fn a_mesh_reads_back_bit_for_bit() {
        for (normals, metadata) in [(false, false), (true, false), (false, true), (true, true)] {
            let sent = mesh(normals, metadata);
            let back = TerrainDecode::decode_output(TerrainDecode::encode_output(Ok(sent.clone())))
                .expect("readable")
                .expect("a mesh");
            assert_eq!(format!("{back:?}"), format!("{sent:?}"));
        }
        let truncated = {
            let mut answer = TerrainDecode::encode_output(Ok(mesh(true, true)));
            answer.remove(40);
            answer
        };
        assert!(TerrainDecode::decode_output(truncated).is_err());
    }

    /// The water mask crosses as it was: one coverage, or every texel of a
    /// grid, in its order.
    #[test]
    fn a_water_mask_crosses_a_job_as_it_was() {
        let mut coverage = vec![WaterMask::LAND; 256 * 256];
        coverage[..3 * 256].fill(WaterMask::WATER);
        coverage[1000] = 128;
        for mask in [
            WaterMask::Uniform(WaterMask::WATER),
            WaterMask::grid(256, coverage).expect("a grid"),
        ] {
            let mut sent = mesh(true, true);
            sent.watermask = Some(mask.clone());
            let back = TerrainDecode::decode_output(TerrainDecode::encode_output(Ok(sent)))
                .expect("readable")
                .expect("a mesh");
            assert_eq!(back.watermask, Some(mask));
        }
    }

    /// A real tile, decoded on the far side, is the mesh decoding it here
    /// gives.
    #[test]
    fn a_decoded_tile_through_bytes_is_the_tile_decoded_here() {
        let m = mesh(true, false);
        let bytes = tuile_terrain::decode::encode(
            &m.header,
            &m.u,
            &m.v,
            &m.height,
            &m.indices,
            m.normals.as_deref(),
            &m.edges,
        );
        let job = TerrainDecode { bytes };
        let here = job.clone().run().expect("decodes");
        let there =
            TerrainDecode::decode_output(serve(TerrainDecode::KIND, job.encode()).expect("served"))
                .expect("readable")
                .expect("decodes");
        assert_eq!(format!("{there:?}"), format!("{here:?}"));
    }

    /// The decoder's refusal of a corrupt tile comes back as itself.
    #[test]
    fn a_corrupt_terrain_tile_comes_back_as_the_decoders_error() {
        let job = TerrainDecode {
            bytes: vec![1, 2, 3],
        };
        let here = job.clone().run().expect_err("truncated");
        let there = TerrainDecode::decode_output(
            serve(TerrainDecode::KIND, job.encode()).expect("an answer"),
        )
        .expect("readable")
        .expect_err("truncated");
        assert_eq!(there, here);
    }

    #[test]
    fn an_unknown_job_is_named() {
        assert!(serve("teapot", Vec::new()).unwrap_err().contains("teapot"));
    }
}
