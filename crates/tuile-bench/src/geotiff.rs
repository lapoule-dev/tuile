// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A GeoTIFF, read as a [`Raster`]: decoded by strips or tiles, on demand,
//! behind a bounded cache.
//!
//! **Memory is bounded by the algorithm, not by the input.** An orthophoto at
//! 20 cm is tens of thousands of pixels a side: it is never decoded whole.
//! A pixel is read from its strip or tile, which is decoded once and kept in
//! an LRU cache whose size is a parameter ([`GeoTiff::open`]'s `cache_bytes`);
//! the decoded chunks are held as `f32` samples (four bytes each, whatever
//! the file's depth), and the cache's high-water mark is reported
//! ([`GeoTiff::cache_peak_bytes`]) so a run can state what it used. A cache
//! smaller than one chunk is raised to one chunk: that is the floor, and the
//! reader says so in [`GeoTiff::cache_limit_bytes`].
//!
//! **What is read**: one image, chunky (interleaved) layout, strips or tiles,
//! uncompressed, LZW, deflate or JPEG-in-TIFF; 8 and 16 bit integers and 32
//! bit floats (with the horizontal and floating-point predictors); a single
//! tiepoint and a pixel scale; the GeoKeys that say the system
//! ([`Crs::from_epsg`]), `PixelIsArea` or `PixelIsPoint`, and the vertical
//! reference. **What is refused, naming the file and what was found**: any
//! file that is not a TIFF (JPEG 2000, ECW and the rest are named by their
//! signature), any other compression, planar layout, a rotated or sheared
//! transformation, several tiepoints, a user-defined or unsupported system,
//! projected units other than metres, no georeferencing at all.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::{Arc, Mutex};

use tiff::decoder::{Decoder, DecodingResult};
use tiff::tags::Tag;
use tiff::ColorType;

use crate::crs::Crs;
use crate::raster::{GeoRef, PixelIs, Raster};

const TAG_COMPRESSION: u16 = 259;
const TAG_PLANAR: u16 = 284;
const TAG_MODEL_PIXEL_SCALE: u16 = 33550;
const TAG_MODEL_TIEPOINT: u16 = 33922;
const TAG_MODEL_TRANSFORMATION: u16 = 34264;
const TAG_GEO_KEYS: u16 = 34735;
const TAG_GDAL_NODATA: u16 = 42113;

const KEY_MODEL_TYPE: u16 = 1024;
const KEY_RASTER_TYPE: u16 = 1025;
const KEY_GEOGRAPHIC_TYPE: u16 = 2048;
const KEY_PROJECTED_TYPE: u16 = 3072;
const KEY_PROJ_LINEAR_UNITS: u16 = 3076;
const KEY_VERTICAL_TYPE: u16 = 4096;

/// GeoTIFF's "user defined" value for a key that should have a code.
const USER_DEFINED: u32 = 32767;
/// EPSG's metre.
const LINEAR_UNIT_METRE: u32 = 9001;

/// What the first bytes of a file say it is, for a refusal that names it.
pub fn format_of(head: &[u8]) -> String {
    let starts = |p: &[u8]| head.len() >= p.len() && &head[..p.len()] == p;
    if starts(b"II*\0") || starts(b"MM\0*") {
        "TIFF".to_owned()
    } else if starts(b"II+\0") || starts(b"MM\0+") {
        "BigTIFF".to_owned()
    } else if starts(&[0, 0, 0, 12, b'j', b'P', b' ', b' ']) {
        "JPEG 2000 (JP2)".to_owned()
    } else if starts(&[0xff, 0x4f, 0xff, 0x51]) {
        "JPEG 2000 (raw codestream)".to_owned()
    } else if starts(b"ERSM") || starts(b"ECW") || starts(&[0x65, 0x63, 0x77]) {
        "ECW".to_owned()
    } else if starts(&[0xff, 0xd8, 0xff]) {
        "JPEG".to_owned()
    } else if starts(b"\x89PNG") {
        "PNG".to_owned()
    } else if starts(b"GIF8") {
        "GIF".to_owned()
    } else if starts(b"<?xml") || starts(b"<") {
        "XML".to_owned()
    } else {
        format!(
            "an unknown format (first bytes {:02x?})",
            &head[..head.len().min(8)]
        )
    }
}

/// The name of a TIFF compression code, for a refusal.
fn compression_name(code: u16) -> String {
    match code {
        2..=4 => "CCITT fax".to_owned(),
        6 => "old-style JPEG".to_owned(),
        32773 => "PackBits".to_owned(),
        34712 => "JPEG 2000".to_owned(),
        34925 => "LZMA".to_owned(),
        50000 => "zstd".to_owned(),
        50001 => "WebP".to_owned(),
        other => format!("compression code {other}"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    Strips,
    Tiles,
}

struct Cache {
    chunks: HashMap<u32, Arc<Vec<f32>>>,
    order: VecDeque<u32>,
    bytes: u64,
    peak: u64,
    limit: u64,
    decoded: u64,
}

struct Inner {
    decoder: Decoder<BufReader<File>>,
    cache: Cache,
}

/// JFIF's YCbCr to RGB, full range, rounded and clamped to 8 bits.
fn ycbcr_to_rgb(y: u8, cb: u8, cr: u8) -> [f32; 3] {
    let (y, cb, cr) = (f32::from(y), f32::from(cb) - 128.0, f32::from(cr) - 128.0);
    let c = |v: f32| v.round().clamp(0.0, 255.0);
    [
        c(y + 1.402 * cr),
        c(y - 0.344_136 * cb - 0.714_136 * cr),
        c(y + 1.772 * cb),
    ]
}

/// A GeoTIFF read on demand.
pub struct GeoTiff {
    name: String,
    width: u32,
    height: u32,
    channels: usize,
    georef: GeoRef,
    nodata: Option<f32>,
    vertical_epsg: Option<u32>,
    layout: Layout,
    chunk_w: u32,
    chunk_h: u32,
    ycbcr: bool,
    inner: Mutex<Inner>,
}

fn read_head(path: &Path) -> Result<Vec<u8>, String> {
    let mut head = vec![0u8; 16];
    let n = File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    head.truncate(n);
    Ok(head)
}

/// The GeoKeys of a directory, by id: the value of each key stored inline
/// (those that point into the double or ascii parameters are not read).
fn geo_keys(directory: &[u16]) -> HashMap<u16, u32> {
    let mut keys = HashMap::new();
    let count = directory.get(3).copied().unwrap_or(0) as usize;
    for k in 0..count {
        let at = 4 + k * 4;
        if let Some(entry) = directory.get(at..at + 4) {
            if entry[1] == 0 {
                keys.insert(entry[0], u32::from(entry[3]));
            }
        }
    }
    keys
}

impl GeoTiff {
    /// Opens `path`. `cache_bytes` bounds the decoded chunks kept (see the
    /// module's note on what it is and its floor).
    pub fn open(path: &Path, cache_bytes: u64) -> Result<Self, String> {
        let name = path.display().to_string();
        let refuse = |why: String| format!("{name}: {why}");
        let head = read_head(path)?;
        let found = format_of(&head);
        if found != "TIFF" && found != "BigTIFF" {
            return Err(refuse(format!(
                "this is {found}, not a GeoTIFF: the bake reads GeoTIFF only"
            )));
        }
        let file = File::open(path).map_err(|e| refuse(e.to_string()))?;
        let mut decoder = Decoder::new(BufReader::new(file)).map_err(|e| refuse(e.to_string()))?;
        let (width, height) = decoder.dimensions().map_err(|e| refuse(e.to_string()))?;

        let compression = decoder
            .find_tag_unsigned::<u16>(Tag::from_u16_exhaustive(TAG_COMPRESSION))
            .map_err(|e| refuse(e.to_string()))?
            .unwrap_or(1);
        if !matches!(compression, 1 | 5 | 7 | 8 | 32946) {
            return Err(refuse(format!(
                "TIFF compressed with {} ({compression}): the bake reads uncompressed, LZW, \
                 deflate and JPEG",
                compression_name(compression)
            )));
        }
        let planar = decoder
            .find_tag_unsigned::<u16>(Tag::from_u16_exhaustive(TAG_PLANAR))
            .map_err(|e| refuse(e.to_string()))?
            .unwrap_or(1);
        if planar != 1 {
            return Err(refuse(
                "planar (separate) sample layout is not read".to_owned(),
            ));
        }

        let color = decoder.colortype().map_err(|e| refuse(e.to_string()))?;
        let channels = match color {
            ColorType::Gray(8 | 16 | 32) => 1,
            ColorType::RGB(8) => 3,
            // JPEG-in-TIFF of the usual kind: the codec's output is left as
            // YCbCr and converted here (JFIF, full range).
            ColorType::YCbCr(8) if compression == 7 => 3,
            ColorType::RGBA(8) => 4,
            other => {
                return Err(refuse(format!(
                "samples of type {other:?} are not read (gray 8, 16 or 32 bit, RGB or RGBA 8 bit)"
            )))
            }
        };

        // Georeferencing, every part stated or refused.
        let scale = decoder
            .find_tag(Tag::from_u16_exhaustive(TAG_MODEL_PIXEL_SCALE))
            .map_err(|e| refuse(e.to_string()))?
            .map(|v| v.into_f64_vec())
            .transpose()
            .map_err(|e| refuse(e.to_string()))?;
        let tiepoints = decoder
            .find_tag(Tag::from_u16_exhaustive(TAG_MODEL_TIEPOINT))
            .map_err(|e| refuse(e.to_string()))?
            .map(|v| v.into_f64_vec())
            .transpose()
            .map_err(|e| refuse(e.to_string()))?;
        if decoder
            .find_tag(Tag::from_u16_exhaustive(TAG_MODEL_TRANSFORMATION))
            .map_err(|e| refuse(e.to_string()))?
            .is_some()
        {
            return Err(refuse(
                "a model transformation matrix (rotated or sheared raster) is not read: only a \
                 tiepoint and a pixel scale"
                    .to_owned(),
            ));
        }
        let (Some(scale), Some(tiepoints)) = (scale, tiepoints) else {
            return Err(refuse(
                "no georeferencing: a tiepoint and a pixel scale are needed".to_owned(),
            ));
        };
        if tiepoints.len() != 6 || scale.len() < 2 {
            return Err(refuse(format!(
                "{} tiepoint values and {} scale values: exactly one tiepoint is read",
                tiepoints.len(),
                scale.len()
            )));
        }
        if !(scale[0] > 0.0 && scale[1] > 0.0) {
            return Err(refuse(format!(
                "pixel scale {:?} is not positive",
                &scale[..2]
            )));
        }
        let directory = decoder
            .find_tag(Tag::from_u16_exhaustive(TAG_GEO_KEYS))
            .map_err(|e| refuse(e.to_string()))?
            .map(|v| v.into_u32_vec())
            .transpose()
            .map_err(|e| refuse(e.to_string()))?
            .ok_or_else(|| refuse("no GeoKeys: the reference system is not stated".to_owned()))?;
        let directory: Vec<u16> = directory.iter().map(|v| *v as u16).collect();
        let keys = geo_keys(&directory);
        let model = keys.get(&KEY_MODEL_TYPE).copied().unwrap_or(0);
        let epsg = match model {
            1 => keys.get(&KEY_PROJECTED_TYPE).copied(),
            2 => keys.get(&KEY_GEOGRAPHIC_TYPE).copied(),
            other => {
                return Err(refuse(format!(
                    "GTModelType {other} is not read (1 projected, 2 geographic)"
                )))
            }
        };
        let epsg = match epsg {
            Some(code) if code != USER_DEFINED && code != 0 => code,
            _ => {
                return Err(refuse(
                    "the reference system is user-defined or not stated by an EPSG code".to_owned(),
                ))
            }
        };
        let crs = Crs::from_epsg(epsg).map_err(&refuse)?;
        if model == 1 {
            if let Some(unit) = keys.get(&KEY_PROJ_LINEAR_UNITS) {
                if *unit != LINEAR_UNIT_METRE {
                    return Err(refuse(format!(
                        "projected units {unit} are not read: metres only"
                    )));
                }
            }
        }
        let pixel_is = match keys.get(&KEY_RASTER_TYPE).copied().unwrap_or(1) {
            1 => PixelIs::Area,
            2 => PixelIs::Point,
            other => return Err(refuse(format!("GTRasterType {other} is not read"))),
        };
        // The tiepoint ties pixel (i, j) to (x, y): pixel (0, 0) is at
        // (x − i·sx, y + j·sy), rows growing south.
        let georef = GeoRef {
            crs,
            pixel_is,
            origin_x: tiepoints[3] - tiepoints[0] * scale[0],
            origin_y: tiepoints[4] + tiepoints[1] * scale[1],
            pixel_w: scale[0],
            pixel_h: scale[1],
        };
        let vertical_epsg = keys.get(&KEY_VERTICAL_TYPE).copied();

        let nodata = decoder
            .get_tag_ascii_string(Tag::from_u16_exhaustive(TAG_GDAL_NODATA))
            .ok()
            .and_then(|s| s.trim_matches(char::from(0)).trim().parse::<f32>().ok());

        let layout = match decoder.get_chunk_type() {
            tiff::decoder::ChunkType::Strip => Layout::Strips,
            tiff::decoder::ChunkType::Tile => Layout::Tiles,
        };
        let (chunk_w, chunk_h) = decoder.chunk_dimensions();
        if chunk_w == 0 || chunk_h == 0 {
            return Err(refuse("chunks of no size".to_owned()));
        }
        let one_chunk = u64::from(chunk_w) * u64::from(chunk_h) * channels as u64 * 4;
        let limit = cache_bytes.max(one_chunk);
        Ok(Self {
            name,
            width,
            height,
            channels,
            georef,
            nodata,
            vertical_epsg,
            layout,
            chunk_w,
            chunk_h,
            ycbcr: matches!(color, ColorType::YCbCr(_)),
            inner: Mutex::new(Inner {
                decoder,
                cache: Cache {
                    chunks: HashMap::new(),
                    order: VecDeque::new(),
                    bytes: 0,
                    peak: 0,
                    limit,
                    decoded: 0,
                },
            }),
        })
    }

    /// The EPSG code of the vertical reference the file states (GeoKey 4096),
    /// if it states one: 5773 is EGM96 geoid height, 3855 EGM2008, 4979 and
    /// 4326 and the like an ellipsoidal height.
    pub fn vertical_epsg(&self) -> Option<u32> {
        self.vertical_epsg
    }

    /// The most bytes the cache held at once.
    pub fn cache_peak_bytes(&self) -> u64 {
        self.inner.lock().expect("cache").cache.peak
    }

    /// The cache's limit, bytes: the parameter, or one chunk when that is
    /// larger.
    pub fn cache_limit_bytes(&self) -> u64 {
        self.inner.lock().expect("cache").cache.limit
    }

    /// Chunks decoded so far (a chunk decoded again after eviction counts again).
    pub fn chunks_decoded(&self) -> u64 {
        self.inner.lock().expect("cache").cache.decoded
    }

    fn chunks_across(&self) -> u32 {
        match self.layout {
            Layout::Strips => 1,
            Layout::Tiles => self.width.div_ceil(self.chunk_w),
        }
    }

    fn chunk(&self, index: u32) -> Result<Arc<Vec<f32>>, String> {
        let mut inner = self.inner.lock().expect("cache");
        let Inner { decoder, cache } = &mut *inner;
        if let Some(c) = cache.chunks.get(&index) {
            let c = c.clone();
            cache.order.retain(|i| *i != index);
            cache.order.push_back(index);
            return Ok(c);
        }
        let decoded = decoder
            .read_chunk(index)
            .map_err(|e| format!("{}: chunk {index}: {e}", self.name))?;
        let samples: Vec<f32> = match decoded {
            DecodingResult::U8(v) if self.ycbcr => v
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|&[y, cb, cr]| ycbcr_to_rgb(y, cb, cr))
                .collect(),
            DecodingResult::U8(v) => v.into_iter().map(f32::from).collect(),
            DecodingResult::U16(v) => v.into_iter().map(f32::from).collect(),
            DecodingResult::I16(v) => v.into_iter().map(f32::from).collect(),
            DecodingResult::F32(v) => v,
            DecodingResult::F64(v) => v.into_iter().map(|x| x as f32).collect(),
            _ => {
                return Err(format!(
                    "{}: chunk {index}: samples of an unread type",
                    self.name
                ))
            }
        };
        cache.decoded += 1;
        let size = samples.len() as u64 * 4;
        while cache.bytes + size > cache.limit {
            let Some(old) = cache.order.pop_front() else {
                break;
            };
            if let Some(c) = cache.chunks.remove(&old) {
                cache.bytes -= c.len() as u64 * 4;
            }
        }
        let samples = Arc::new(samples);
        cache.chunks.insert(index, samples.clone());
        cache.order.push_back(index);
        cache.bytes += size;
        cache.peak = cache.peak.max(cache.bytes);
        Ok(samples)
    }
}

impl Raster for GeoTiff {
    fn width(&self) -> u32 {
        self.width
    }
    fn height(&self) -> u32 {
        self.height
    }
    fn channels(&self) -> usize {
        self.channels
    }
    fn georef(&self) -> &GeoRef {
        &self.georef
    }
    fn nodata(&self) -> Option<f32> {
        self.nodata
    }

    fn read(&self, col: u32, row: u32, out: &mut [f32]) -> Result<(), String> {
        if col >= self.width || row >= self.height {
            return Err(format!(
                "{}: pixel {col},{row} is outside a {}x{} raster",
                self.name, self.width, self.height
            ));
        }
        let (tx, ty) = (col / self.chunk_w, row / self.chunk_h);
        let index = ty * self.chunks_across() + tx;
        // Edge chunks hold their data cropped: the row stride is the data's.
        let data_w = match self.layout {
            Layout::Strips => self.width,
            Layout::Tiles => self.chunk_w.min(self.width - tx * self.chunk_w),
        };
        let (lc, lr) = match self.layout {
            Layout::Strips => (col, row - ty * self.chunk_h),
            Layout::Tiles => (col - tx * self.chunk_w, row - ty * self.chunk_h),
        };
        let chunk = self.chunk(index)?;
        let at = (lr as usize * data_w as usize + lc as usize) * self.channels;
        out.copy_from_slice(&chunk[at..at + self.channels]);
        Ok(())
    }
}

impl std::fmt::Debug for GeoTiff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeoTiff")
            .field("name", &self.name)
            .field("size", &(self.width, self.height))
            .field("channels", &self.channels)
            .finish()
    }
}
