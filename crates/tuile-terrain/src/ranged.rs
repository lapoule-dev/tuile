// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A tiled GeoTIFF read by parts: the few blocks of it a terrain tile
//! needs, never the whole file.
//!
//! Some surveys publish their terrain model as files far too big to fetch
//! whole — a 50 km square at a metre, ten gigabytes — but tiled (blocks of
//! 256 × 256 samples, each compressed on its own) and with overviews (the
//! same heights at half, a quarter… the resolution). Such a file is read
//! here a byte range at a time ([`TileFetcher::fetch_range`]):
//!
//! - its header and its directories (one an image: the full resolution,
//!   then each overview), wherever they lie — some files put them after
//!   the data;
//! - of the image whose samples are as fine as the places asked are near,
//!   and no finer, the offsets of its blocks;
//! - and the blocks the places fall in, each decoded alone and kept in a
//!   bounded cache.
//!
//! A block is decoded by the same decoder as a whole file: it is wrapped in
//! a TIFF of one strip, its own size, in the file's byte order and with its
//! compression and predictor.

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use tuile_core::fetch::TileFetcher;
use url::Url;

/// TIFF tags read here.
mod tag {
    pub const SUBFILE: u16 = 254;
    pub const WIDTH: u16 = 256;
    pub const HEIGHT: u16 = 257;
    pub const BITS: u16 = 258;
    pub const COMPRESSION: u16 = 259;
    pub const TILE_WIDTH: u16 = 322;
    pub const TILE_HEIGHT: u16 = 323;
    pub const TILE_OFFSETS: u16 = 324;
    pub const TILE_COUNTS: u16 = 325;
    pub const PREDICTOR: u16 = 317;
    pub const SAMPLE_FORMAT: u16 = 339;
    pub const PIXEL_SCALE: u16 = 33550;
    pub const TIEPOINT: u16 = 33922;
    pub const NO_DATA: u16 = 42113;
}

/// One directory entry: its tag, type, count, and the bytes of its value
/// or where they are.
#[derive(Debug, Clone)]
struct Entry {
    kind: u16,
    count: u64,
    /// The value itself when it fits in the entry, else its offset.
    inline: Vec<u8>,
}

/// One image of the file: the full resolution or an overview.
#[derive(Debug, Clone)]
struct Image {
    width: u64,
    height: u64,
    tile_width: u64,
    tile_height: u64,
    bits: u16,
    compression: u16,
    predictor: u16,
    sample_format: u16,
    offsets: Entry,
    counts: Entry,
    /// Where its samples lie: the north-west corner of the first cell and
    /// the metres between samples.
    west: f64,
    north: f64,
    step_e: f64,
    step_n: f64,
}

/// The offsets and byte counts of an image's blocks, once read.
type Blocks = Arc<(Vec<u64>, Vec<u64>)>;

/// Blocks kept decoded, across the files of a source: a few terrain tiles'
/// worth.
const BLOCKS_KEPT: usize = 192;

/// A block by its image and its index within it.
type BlockKey = (usize, u64);

/// The blocks kept decoded, and the order they came in: the first goes
/// first.
type Decoded = (HashMap<BlockKey, Arc<Vec<f32>>>, VecDeque<BlockKey>);

/// A tiled GeoTIFF read by parts: see the module.
pub struct RangedTiff {
    url: Url,
    little: bool,
    big: bool,
    images: Vec<Image>,
    no_data: Option<f32>,
    blocks: Mutex<HashMap<usize, Blocks>>,
    decoded: Mutex<Decoded>,
}

impl std::fmt::Debug for RangedTiff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RangedTiff")
            .field("url", &tuile_core::fetch::redact(self.url.as_str()))
            .field("images", &self.images.len())
            .finish_non_exhaustive()
    }
}

/// The bytes `range` of the file, said as a failure in words.
async fn part(fetcher: &dyn TileFetcher, url: &Url, range: Range<u64>) -> Result<Bytes, String> {
    let want = range.end - range.start;
    let bytes = fetcher
        .fetch_range(url, range)
        .await
        .map_err(|e| e.to_string())?;
    if (bytes.len() as u64) < want {
        return Err(format!("{} bytes of {want} asked", bytes.len()));
    }
    Ok(bytes)
}

impl RangedTiff {
    /// The file at `url`, its header and directories read; `Ok(None)` for
    /// a file that is not tiled — read whole, it is small.
    pub async fn open(fetcher: &dyn TileFetcher, url: &Url) -> Result<Option<Self>, String> {
        let head = part(fetcher, url, 0..16).await?;
        let (little, big) = match &head[..4] {
            b"II*\0" => (true, false),
            b"MM\0*" => (false, false),
            b"II+\0" => (true, true),
            b"MM\0+" => (false, true),
            // Another format (a zipped file, text): read whole.
            _ => return Ok(None),
        };
        let mut file = Self {
            url: url.clone(),
            little,
            big,
            images: Vec::new(),
            no_data: None,
            blocks: Mutex::new(HashMap::new()),
            decoded: Mutex::new((HashMap::new(), VecDeque::new())),
        };
        let mut next = if big {
            file.uint(&head[8..16])
        } else {
            file.uint(&head[4..8])
        };
        // A file holds a few images; a chain that loops is not followed.
        for _ in 0..32 {
            if next == 0 {
                break;
            }
            let (entries, after) = file.directory(fetcher, next).await?;
            next = after;
            if !file.image(fetcher, &entries).await? {
                return Ok(None);
            }
        }
        if file.images.is_empty() {
            return Err("a TIFF without an image".into());
        }
        Ok(Some(file))
    }

    /// An unsigned integer of 2, 4 or 8 bytes in the file's byte order.
    fn uint(&self, b: &[u8]) -> u64 {
        let mut v = 0u64;
        for i in 0..b.len() {
            let byte = if self.little {
                b[b.len() - 1 - i]
            } else {
                b[i]
            };
            v = (v << 8) | u64::from(byte);
        }
        v
    }

    /// The directory at `offset`, and the offset of the next.
    async fn directory(
        &self,
        fetcher: &dyn TileFetcher,
        offset: u64,
    ) -> Result<(HashMap<u16, Entry>, u64), String> {
        let (count_len, entry_len, next_len) = if self.big { (8, 20, 8) } else { (2, 12, 4) };
        let count = self.uint(&part(fetcher, &self.url, offset..offset + count_len).await?);
        if count == 0 || count > 512 {
            return Err(format!("a TIFF directory of {count} entries"));
        }
        let start = offset + count_len;
        let body = part(
            fetcher,
            &self.url,
            start..start + count * entry_len + next_len,
        )
        .await?;
        let inline_len = if self.big { 8 } else { 4 };
        let mut entries = HashMap::new();
        for i in 0..count as usize {
            let e = &body[i * entry_len as usize..(i + 1) * entry_len as usize];
            let tag = self.uint(&e[0..2]) as u16;
            let kind = self.uint(&e[2..4]) as u16;
            let (count, value) = if self.big {
                (self.uint(&e[4..12]), &e[12..20])
            } else {
                (self.uint(&e[4..8]), &e[8..12])
            };
            debug_assert_eq!(value.len(), inline_len);
            entries.insert(
                tag,
                Entry {
                    kind,
                    count,
                    inline: value.to_vec(),
                },
            );
        }
        let at = (count * entry_len) as usize;
        let next = self.uint(&body[at..at + next_len as usize]);
        Ok((entries, next))
    }

    /// The size in bytes of one value of a TIFF type.
    fn type_len(kind: u16) -> Option<u64> {
        match kind {
            1 | 2 | 6 | 7 => Some(1),
            3 | 8 => Some(2),
            4 | 9 | 11 => Some(4),
            5 | 10 | 12 | 16 | 17 => Some(8),
            _ => None,
        }
    }

    /// The bytes of an entry's values, read where they are.
    async fn bytes_of(&self, fetcher: &dyn TileFetcher, entry: &Entry) -> Result<Bytes, String> {
        let len =
            Self::type_len(entry.kind).ok_or("a TIFF value of an unknown type")? * entry.count;
        if len <= entry.inline.len() as u64 {
            return Ok(Bytes::copy_from_slice(&entry.inline[..len as usize]));
        }
        let at = self.uint(&entry.inline);
        part(fetcher, &self.url, at..at + len).await
    }

    /// An entry's values as unsigned integers.
    async fn uints(&self, fetcher: &dyn TileFetcher, entry: &Entry) -> Result<Vec<u64>, String> {
        let len = Self::type_len(entry.kind).ok_or("a TIFF value of an unknown type")? as usize;
        if !matches!(entry.kind, 1 | 3 | 4 | 16) {
            return Err(format!("a TIFF count of type {}", entry.kind));
        }
        let bytes = self.bytes_of(fetcher, entry).await?;
        Ok(bytes.chunks(len).map(|c| self.uint(c)).collect())
    }

    /// An entry's first value, or `default` without the entry.
    async fn first_or(
        &self,
        fetcher: &dyn TileFetcher,
        entry: Option<Entry>,
        default: u64,
    ) -> Result<u64, String> {
        match entry {
            Some(e) => Ok(self
                .uints(fetcher, &e)
                .await?
                .first()
                .copied()
                .unwrap_or(default)),
            None => Ok(default),
        }
    }

    /// An entry's values as doubles.
    async fn doubles(&self, fetcher: &dyn TileFetcher, entry: &Entry) -> Result<Vec<f64>, String> {
        if entry.kind != 12 {
            return Err(format!("a TIFF double of type {}", entry.kind));
        }
        let bytes = self.bytes_of(fetcher, entry).await?;
        Ok(bytes
            .chunks(8)
            .map(|c| f64::from_bits(self.uint(c)))
            .collect())
    }

    /// The image a directory describes, added; `false` for an image that
    /// is not tiled.
    async fn image(
        &mut self,
        fetcher: &dyn TileFetcher,
        entries: &HashMap<u16, Entry>,
    ) -> Result<bool, String> {
        let one = |t: u16| entries.get(&t).cloned();
        let (Some(tw), Some(th)) = (one(tag::TILE_WIDTH), one(tag::TILE_HEIGHT)) else {
            return Ok(false);
        };
        // A transparency mask beside an image is not heights.
        if self.first_or(fetcher, one(tag::SUBFILE), 0).await? & 4 != 0 {
            return Ok(true);
        }
        let first = |v: Vec<u64>| v.first().copied().unwrap_or(0);
        let need = |t: u16, what: &str| one(t).ok_or(format!("a TIFF image without its {what}"));
        let width = first(self.uints(fetcher, &need(tag::WIDTH, "width")?).await?);
        let height = first(self.uints(fetcher, &need(tag::HEIGHT, "height")?).await?);
        let bits = self.first_or(fetcher, one(tag::BITS), 1).await? as u16;
        let compression = self.first_or(fetcher, one(tag::COMPRESSION), 1).await? as u16;
        let predictor = self.first_or(fetcher, one(tag::PREDICTOR), 1).await? as u16;
        let sample_format = self.first_or(fetcher, one(tag::SAMPLE_FORMAT), 1).await? as u16;
        let tile_width = first(self.uints(fetcher, &tw).await?);
        let tile_height = first(self.uints(fetcher, &th).await?);
        if width == 0 || height == 0 || tile_width == 0 || tile_height == 0 {
            return Err("a TIFF image of no size".into());
        }
        let (west, north, step_e, step_n) = match self.images.first() {
            // An overview covers the full image's extent at its own size.
            Some(full) => {
                let (e, n) = (
                    full.step_e * full.width as f64,
                    full.step_n * full.height as f64,
                );
                (full.west, full.north, e / width as f64, n / height as f64)
            }
            None => {
                let scale = self
                    .doubles(fetcher, &need(tag::PIXEL_SCALE, "pixel scale")?)
                    .await?;
                let tie = self
                    .doubles(fetcher, &need(tag::TIEPOINT, "tiepoint")?)
                    .await?;
                if scale.len() < 2 || tie.len() < 6 || scale[0] <= 0.0 || scale[1] <= 0.0 {
                    return Err("a TIFF image without a pixel scale and a tiepoint".into());
                }
                if let Some(entry) = one(tag::NO_DATA) {
                    let text = self.bytes_of(fetcher, &entry).await?;
                    self.no_data = String::from_utf8_lossy(&text)
                        .trim_matches(char::from(0))
                        .trim()
                        .parse()
                        .ok();
                }
                (
                    tie[3] - tie[0] * scale[0],
                    tie[4] + tie[1] * scale[1],
                    scale[0],
                    scale[1],
                )
            }
        };
        self.images.push(Image {
            width,
            height,
            tile_width,
            tile_height,
            bits,
            compression,
            predictor,
            sample_format,
            offsets: need(tag::TILE_OFFSETS, "block offsets")?,
            counts: need(tag::TILE_COUNTS, "block sizes")?,
            west,
            north,
            step_e,
            step_n,
        });
        Ok(true)
    }

    /// The value the file says stands for no height, if it says one.
    pub fn no_data(&self) -> Option<f32> {
        self.no_data
    }

    /// The extent of its samples' cells: west, south, east, north.
    pub fn extent(&self) -> (f64, f64, f64, f64) {
        let full = &self.images[0];
        (
            full.west,
            full.north - full.step_n * full.height as f64,
            full.west + full.step_e * full.width as f64,
            full.north,
        )
    }

    /// Of its images, the coarsest whose samples are at most `step` metres
    /// apart; the finest when none is.
    fn image_for(&self, step: f64) -> usize {
        let mut best = 0;
        for (i, image) in self.images.iter().enumerate() {
            if image.step_e.max(image.step_n) <= step * 1.0001
                && image.step_e >= self.images[best].step_e
            {
                best = i;
            }
        }
        best
    }

    /// The offsets and sizes of image `i`'s blocks, read once.
    async fn blocks(&self, fetcher: &dyn TileFetcher, i: usize) -> Result<Blocks, String> {
        if let Some(b) = self.blocks.lock().expect("blocks").get(&i) {
            return Ok(Arc::clone(b));
        }
        let image = &self.images[i];
        let offsets = self.uints(fetcher, &image.offsets).await?;
        let counts = self.uints(fetcher, &image.counts).await?;
        if offsets.len() != counts.len() {
            return Err("a TIFF image whose blocks and sizes differ in number".into());
        }
        let blocks = Arc::new((offsets, counts));
        self.blocks
            .lock()
            .expect("blocks")
            .insert(i, Arc::clone(&blocks));
        Ok(blocks)
    }

    /// Block `index` of image `i`, decoded: `tile_width × tile_height`
    /// values, row 0 north.
    async fn block(
        &self,
        fetcher: &dyn TileFetcher,
        i: usize,
        index: u64,
    ) -> Result<Arc<Vec<f32>>, String> {
        if let Some(b) = self.decoded.lock().expect("decoded").0.get(&(i, index)) {
            return Ok(Arc::clone(b));
        }
        let blocks = self.blocks(fetcher, i).await?;
        let image = &self.images[i];
        let (Some(&offset), Some(&count)) =
            (blocks.0.get(index as usize), blocks.1.get(index as usize))
        else {
            return Err(format!("a block {index} past the image's"));
        };
        let samples = (image.tile_width * image.tile_height) as usize;
        let values = if count == 0 {
            // A block never written: no heights there.
            vec![f32::NAN; samples]
        } else {
            let data = part(fetcher, &self.url, offset..offset + count).await?;
            decode_block(image, self.little, &data)?
        };
        let values = Arc::new(values);
        let mut decoded = self.decoded.lock().expect("decoded");
        let (map, order) = &mut *decoded;
        if map.insert((i, index), Arc::clone(&values)).is_none() {
            order.push_back((i, index));
            while order.len() > BLOCKS_KEPT {
                if let Some(old) = order.pop_front() {
                    map.remove(&old);
                }
            }
        }
        Ok(values)
    }

    /// The heights at `places` (east, north, metres on the file's grid),
    /// bilinear between the four samples around each, read from the image
    /// whose samples are about `step` metres apart; `None` outside the
    /// samples' centres or beside a sample with no height (`no_data`, or
    /// the file's own).
    pub async fn heights(
        &self,
        fetcher: &dyn TileFetcher,
        places: &[(f64, f64)],
        step: f64,
        no_data: f32,
    ) -> Result<Vec<Option<f32>>, String> {
        let i = self.image_for(step);
        let image = &self.images[i];
        let across = image.width.div_ceil(image.tile_width);
        // The four samples around each place, by column and row.
        let corners = |(e, n): (f64, f64)| -> Option<(u64, u64, f64, f64)> {
            let c = (e - image.west) / image.step_e - 0.5;
            let r = (image.north - n) / image.step_n - 0.5;
            let (last_c, last_r) = ((image.width - 1) as f64, (image.height - 1) as f64);
            if !(0.0..=last_c).contains(&c) || !(0.0..=last_r).contains(&r) || last_c < 1.0 {
                return None;
            }
            let (c0, r0) = (c.floor().min(last_c - 1.0), r.floor().min(last_r - 1.0));
            Some((c0 as u64, r0 as u64, c - c0, r - r0))
        };
        let block_of =
            |col: u64, row: u64| (row / image.tile_height) * across + col / image.tile_width;
        let mut wanted: Vec<u64> = Vec::new();
        for &place in places {
            if let Some((c0, r0, _, _)) = corners(place) {
                for (dc, dr) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    wanted.push(block_of(c0 + dc, r0 + dr));
                }
            }
        }
        wanted.sort_unstable();
        wanted.dedup();
        let mut held = HashMap::with_capacity(wanted.len());
        for index in wanted {
            held.insert(index, self.block(fetcher, i, index).await?);
        }
        let own = self.no_data;
        let at = |col: u64, row: u64| -> Option<f64> {
            let block = held.get(&block_of(col, row))?;
            let (x, y) = (col % image.tile_width, row % image.tile_height);
            let v = block[(y * image.tile_width + x) as usize];
            (v != no_data && Some(v) != own && v.is_finite()).then_some(f64::from(v))
        };
        Ok(places
            .iter()
            .map(|&place| {
                let (c0, r0, fc, fr) = corners(place)?;
                let top = at(c0, r0)? * (1.0 - fc) + at(c0 + 1, r0)? * fc;
                let bottom = at(c0, r0 + 1)? * (1.0 - fc) + at(c0 + 1, r0 + 1)? * fc;
                Some((top * (1.0 - fr) + bottom * fr) as f32)
            })
            .collect())
    }
}

/// One block's compressed bytes decoded, by wrapping them in a TIFF of one
/// strip of the block's size, in the file's byte order, compression and
/// predictor.
fn decode_block(image: &Image, little: bool, data: &[u8]) -> Result<Vec<f32>, String> {
    use tiff::decoder::{Decoder, DecodingResult};
    let (w, h) = (image.tile_width as u32, image.tile_height as u32);
    let short = |v: u16| {
        if little {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        }
    };
    let long = |v: u32| {
        if little {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        }
    };
    // Tags in ascending order: (tag, type, value).
    let entries: [(u16, u16, u32); 11] = [
        (256, 4, w),
        (257, 4, h),
        (258, 3, u32::from(image.bits)),
        (259, 3, u32::from(image.compression)),
        (262, 3, 1),
        (273, 4, 0), // the strip's offset, set below
        (277, 3, 1),
        (278, 4, h),
        (279, 4, data.len() as u32),
        (317, 3, u32::from(image.predictor)),
        (339, 3, u32::from(image.sample_format)),
    ];
    let ifd_len = 2 + entries.len() * 12 + 4;
    let strip_at = (8 + ifd_len) as u32;
    let mut out = Vec::with_capacity(strip_at as usize + data.len());
    out.extend_from_slice(if little { b"II*\0" } else { b"MM\0*" });
    out.extend_from_slice(&long(8));
    out.extend_from_slice(&short(entries.len() as u16));
    for (tag, kind, value) in entries {
        let value = if tag == 273 { strip_at } else { value };
        out.extend_from_slice(&short(tag));
        out.extend_from_slice(&short(kind));
        out.extend_from_slice(&long(1));
        if kind == 3 {
            out.extend_from_slice(&short(value as u16));
            out.extend_from_slice(&[0, 0]);
        } else {
            out.extend_from_slice(&long(value));
        }
    }
    out.extend_from_slice(&long(0));
    out.extend_from_slice(data);
    let fault = |e: tiff::TiffError| format!("a block: {e}");
    let mut decoder = Decoder::new(std::io::Cursor::new(out)).map_err(fault)?;
    let values: Vec<f32> = match decoder.read_image().map_err(fault)? {
        DecodingResult::F32(v) => v,
        DecodingResult::F64(v) => v.into_iter().map(|x| x as f32).collect(),
        DecodingResult::I16(v) => v.into_iter().map(f32::from).collect(),
        DecodingResult::U16(v) => v.into_iter().map(f32::from).collect(),
        DecodingResult::I32(v) => v.into_iter().map(|x| x as f32).collect(),
        _ => return Err("a block of a sample type heights are not given in".into()),
    };
    if values.len() != (w * h) as usize {
        return Err(format!("a block of {} values, not {w}×{h}", values.len()));
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuile_core::fetch::FetchError;

    /// A file served by parts, counting the bytes handed out.
    struct Parts {
        bytes: Bytes,
        served: Mutex<u64>,
    }

    #[async_trait::async_trait]
    impl TileFetcher for Parts {
        async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
            Err(FetchError::Io {
                url: url.clone(),
                message: "read by parts only".into(),
            })
        }

        async fn fetch_range(&self, _: &Url, range: Range<u64>) -> Result<Bytes, FetchError> {
            *self.served.lock().unwrap() += range.end - range.start;
            let end = (range.end as usize).min(self.bytes.len());
            Ok(self.bytes.slice(range.start as usize..end))
        }
    }

    /// A plane, metres east and north.
    fn plane(e: f64, n: f64) -> f64 {
        300.0 + 0.01 * (e - 4_650_000.0) + 0.02 * (n - 2_600_000.0)
    }

    /// A tiled GeoTIFF of [`plane`] at a metre, `size` a side, in blocks of
    /// 16 stored as they are, its north-west corner at (4 650 000,
    /// 2 600 000 + size), its first block no data — and, as some published
    /// files do, its directory after the data.
    fn tiled(size: u32) -> Bytes {
        let (west, north) = (4_650_000.0, 2_600_000.0 + f64::from(size));
        let block = 16u32;
        let across = size / block;
        let mut out: Vec<u8> = b"II*\0\0\0\0\0".to_vec();
        let (mut offsets, mut counts) = (Vec::new(), Vec::new());
        for by in 0..across {
            for bx in 0..across {
                offsets.push(out.len() as u32);
                for y in 0..block {
                    for x in 0..block {
                        let (col, row) = (bx * block + x, by * block + y);
                        let e = west + f64::from(col) + 0.5;
                        let n = north - f64::from(row) - 0.5;
                        let v = if bx == 0 && by == 0 {
                            -9999.0
                        } else {
                            plane(e, n) as f32
                        };
                        out.extend_from_slice(&v.to_le_bytes());
                    }
                }
                counts.push(block * block * 4);
            }
        }
        let mut array = |values: &[u8]| {
            let at = out.len() as u32;
            out.extend_from_slice(values);
            at
        };
        let le32 = |v: &[u32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        let le64 = |v: &[f64]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        let offsets_at = array(&le32(&offsets));
        let counts_at = array(&le32(&counts));
        let scale_at = array(&le64(&[1.0, 1.0, 0.0]));
        let tie_at = array(&le64(&[0.0, 0.0, 0.0, west, north, 0.0]));
        let no_data_at = array(b"-9999\0");
        let n = offsets.len() as u32;
        let entries: [(u16, u16, u32, u32); 13] = [
            (256, 4, 1, size),
            (257, 4, 1, size),
            (258, 3, 1, 32),
            (259, 3, 1, 1),
            (262, 3, 1, 1),
            (277, 3, 1, 1),
            (322, 4, 1, block),
            (323, 4, 1, block),
            (324, 4, n, offsets_at),
            (325, 4, n, counts_at),
            (339, 3, 1, 3),
            (33550, 12, 3, scale_at),
            (33922, 12, 6, tie_at),
        ];
        let ifd = out.len() as u32;
        out[4..8].copy_from_slice(&ifd.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16 + 1).to_le_bytes());
        for (tag, kind, count, value) in entries.into_iter().chain([(42113, 2, 6, no_data_at)]) {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&count.to_le_bytes());
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        Bytes::from(out)
    }

    /// **A block compressed as the file says is decoded alone**: LZW, as
    /// the published files are.
    #[test]
    fn a_compressed_block_is_decoded_alone() {
        use tiff::encoder::{colortype::Gray32Float, Compression, TiffEncoder};
        use tiff::tags::Tag;
        let values: Vec<f32> = (0..256).map(|i| 100.0 + i as f32 * 0.25).collect();
        let mut out = std::io::Cursor::new(Vec::new());
        TiffEncoder::new(&mut out)
            .unwrap()
            .with_compression(Compression::Lzw)
            .write_image::<Gray32Float>(16, 16, &values)
            .unwrap();
        let file = out.into_inner();
        let mut decoder = tiff::decoder::Decoder::new(std::io::Cursor::new(&file)).unwrap();
        let at = decoder.get_tag_u64_vec(Tag::StripOffsets).unwrap();
        let len = decoder.get_tag_u64_vec(Tag::StripByteCounts).unwrap();
        assert_eq!(at.len(), 1, "one strip");
        let data = &file[at[0] as usize..(at[0] + len[0]) as usize];
        let image = Image {
            width: 16,
            height: 16,
            tile_width: 16,
            tile_height: 16,
            bits: 32,
            compression: 5,
            predictor: 1,
            sample_format: 3,
            offsets: Entry {
                kind: 4,
                count: 1,
                inline: vec![0; 4],
            },
            counts: Entry {
                kind: 4,
                count: 1,
                inline: vec![0; 4],
            },
            west: 0.0,
            north: 0.0,
            step_e: 1.0,
            step_n: 1.0,
        };
        assert_eq!(decode_block(&image, true, data).unwrap(), values);
    }

    /// **A tiled file is read by the blocks its places fall in**, each
    /// height the plane's, a fraction of the file fetched; a place beside
    /// the block of no data, or outside the file, is no height.
    #[test]
    fn a_tiled_file_is_read_by_parts() {
        let bytes = tiled(256);
        let total = bytes.len() as u64;
        let parts = Parts {
            bytes,
            served: Mutex::new(0),
        };
        let url = Url::parse("https://f.example/big.tif").unwrap();
        let file = futures_executor::block_on(RangedTiff::open(&parts, &url))
            .unwrap()
            .expect("a tiled file");
        let places = [
            (4_650_100.25, 2_600_100.75),
            (4_650_180.5, 2_600_030.5),
            (4_650_005.0, 2_600_250.0),
            (4_649_000.0, 2_600_100.0),
        ];
        assert_eq!(file.no_data(), Some(-9999.0));
        let got = futures_executor::block_on(file.heights(&parts, &places, 1.0, f32::NAN)).unwrap();
        for (h, (e, n)) in got.iter().zip(places).take(2) {
            let h = h.expect("a height");
            assert!((f64::from(h) - plane(e, n)).abs() < 1e-3, "{h} at {e},{n}");
        }
        assert_eq!(got[2], None, "beside the block of no data");
        assert_eq!(got[3], None, "outside the file");
        let served = *parts.served.lock().unwrap();
        assert!(served < total / 2, "{served} of {total} bytes");
    }
}
