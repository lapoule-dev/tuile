// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

use serde_json::{Map, Value};

pub mod codec;
pub mod compressed;

/// The header's length: magic, version, byte length, and the four table
/// lengths.
pub const HEADER_LEN: usize = 28;
/// The four bytes a pnts payload starts with.
pub const MAGIC: &[u8; 4] = b"pnts";
/// The extension that compresses some or all of a tile's attributes into
/// one stream of its feature table's binary body, named in the feature table
/// and, for batch-table properties, in the batch table: decoded
/// ([`compressed`]).
pub const DRACO_EXTENSION: &str = "3DTILES_draco_point_compression";

#[derive(Debug, thiserror::Error)]
pub enum PntsError {
    #[error("not a pnts payload (bad magic)")]
    BadMagic,
    #[error("unsupported pnts version {0} (expected 1)")]
    UnsupportedVersion(u32),
    #[error("truncated or inconsistent pnts: {0}")]
    Truncated(&'static str),
    #[error("pnts table JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("pnts feature table lacks {0}")]
    Missing(&'static str),
    #[error("pnts semantic {name}: {reason}")]
    Malformed { name: String, reason: &'static str },
    #[error("pnts compressed attributes: {0}")]
    Compressed(#[from] compressed::CompressedError),
}

fn malformed(name: &str, reason: &'static str) -> PntsError {
    PntsError::Malformed {
        name: name.to_owned(),
        reason,
    }
}

/// A parsed point-cloud tile: every semantic it states, typed.
#[derive(Debug, Clone, PartialEq)]
pub struct Pnts {
    /// `POINTS_LENGTH`: how many points the tile holds.
    pub points_length: u32,
    pub positions: Positions,
    /// `RTC_CENTER`: the translation every position is relative to.
    pub rtc_center: Option<[f64; 3]>,
    pub colours: Colours,
    pub normals: Normals,
    /// `BATCH_ID` and `BATCH_LENGTH`, when the points are grouped in batches:
    /// the batch table's rows are then the batches', not the points'.
    pub batch: Option<Batch>,
    /// The batch table's properties, each a column of its rows.
    pub properties: Vec<Property>,
    /// Extensions named in the feature or batch table that are not read: a
    /// batch-table hierarchy, for one. Said, never dropped without a word.
    pub unread: Vec<String>,
}

/// Where each point is, as the tile stores it.
#[derive(Debug, Clone, PartialEq)]
pub enum Positions {
    /// `POSITION`: float32, relative to [`Pnts::rtc_center`] when there is one.
    Float(Vec<[f32; 3]>),
    /// `POSITION_QUANTIZED`: uint16 steps across the quantized volume,
    /// `offset + value × scale / 65535`.
    Quantized {
        values: Vec<[u16; 3]>,
        offset: [f64; 3],
        scale: [f64; 3],
    },
    /// `POSITION` decoded from a compressed stream, its grid applied in f64
    /// ([`compressed::Quantized`]), relative to [`Pnts::rtc_center`].
    Exact(Vec<[f64; 3]>),
}

impl Positions {
    /// How many positions there are.
    pub fn len(&self) -> usize {
        match self {
            Positions::Float(v) => v.len(),
            Positions::Quantized { values, .. } => values.len(),
            Positions::Exact(v) => v.len(),
        }
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Point `i`, in f64: a quantized position is decoded here and nowhere
    /// else, so the offset — often whole metres of the Earth's radius — never
    /// passes through an f32.
    pub fn get(&self, i: usize) -> Option<[f64; 3]> {
        match self {
            Positions::Float(v) => v
                .get(i)
                .map(|p| [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]),
            Positions::Quantized {
                values,
                offset,
                scale,
            } => values.get(i).map(|q| {
                let at = |k: usize| offset[k] + f64::from(q[k]) * scale[k] / f64::from(u16::MAX);
                [at(0), at(1), at(2)]
            }),
            Positions::Exact(v) => v.get(i).copied(),
        }
    }
}

/// What colour each point is, as the tile stores it.
#[derive(Debug, Clone, PartialEq)]
pub enum Colours {
    /// No colour semantic: the points take the consumer's default.
    None,
    /// `RGBA`: uint8, translucent.
    Rgba(Vec<[u8; 4]>),
    /// `RGB`: uint8, opaque.
    Rgb(Vec<[u8; 3]>),
    /// `RGB565`: 5, 6 and 5 bits in a uint16, opaque.
    Rgb565(Vec<u16>),
    /// `CONSTANT_RGBA`: one colour for every point.
    Constant([u8; 4]),
}

impl Colours {
    /// Point `i`'s colour as RGBA8, `None` when the tile states none.
    pub fn rgba8(&self, i: usize) -> Option<[u8; 4]> {
        match self {
            Colours::None => None,
            Colours::Rgba(v) => v.get(i).copied(),
            Colours::Rgb(v) => v.get(i).map(|c| [c[0], c[1], c[2], u8::MAX]),
            Colours::Rgb565(v) => v.get(i).map(|c| {
                let [r, g, b] = rgb565_to_rgb8(*c);
                [r, g, b, u8::MAX]
            }),
            Colours::Constant(c) => Some(*c),
        }
    }

    /// Whether the colours carry an alpha: `RGBA` and `CONSTANT_RGBA`.
    pub fn translucent(&self) -> bool {
        matches!(self, Colours::Rgba(_) | Colours::Constant(_))
    }
}

/// An `RGB565` colour as RGB8: each field scaled from its own bit depth to
/// eight bits, rounded.
pub fn rgb565_to_rgb8(c: u16) -> [u8; 3] {
    let widen =
        |v: u16, max: u16| ((u32::from(v) * 255 + u32::from(max) / 2) / u32::from(max)) as u8;
    [
        widen((c >> 11) & 0x1f, 0x1f),
        widen((c >> 5) & 0x3f, 0x3f),
        widen(c & 0x1f, 0x1f),
    ]
}

/// Which way each point faces, as the tile stores it.
#[derive(Debug, Clone, PartialEq)]
pub enum Normals {
    None,
    /// `NORMAL`: float32 unit vectors.
    Float(Vec<[f32; 3]>),
    /// `NORMAL_OCT16P`: unit vectors oct-encoded in two uint8.
    Oct16P(Vec<[u8; 2]>),
}

impl Normals {
    /// Point `i`'s normal as a unit vector, `None` when the tile states none.
    pub fn get(&self, i: usize) -> Option<[f32; 3]> {
        match self {
            Normals::None => None,
            Normals::Float(v) => v.get(i).copied(),
            Normals::Oct16P(v) => v.get(i).map(|e| oct16p_decode(*e)),
        }
    }
}

/// Decodes an oct-encoded unit vector of two 8-bit components: the
/// octahedron's two coordinates, its lower half folded over the upper.
pub fn oct16p_decode(encoded: [u8; 2]) -> [f32; 3] {
    let unit = |v: u8| f32::from(v) / f32::from(u8::MAX) * 2.0 - 1.0;
    let (mut x, mut y) = (unit(encoded[0]), unit(encoded[1]));
    let z = 1.0 - x.abs() - y.abs();
    if z < 0.0 {
        let (ox, oy) = (x, y);
        x = (1.0 - oy.abs()) * sign_not_zero(ox);
        y = (1.0 - ox.abs()) * sign_not_zero(oy);
    }
    let length = (x * x + y * y + z * z).sqrt();
    if length > 0.0 {
        [x / length, y / length, z / length]
    } else {
        [0.0, 0.0, 1.0]
    }
}

fn sign_not_zero(v: f32) -> f32 {
    if v < 0.0 {
        -1.0
    } else {
        1.0
    }
}

/// `BATCH_ID` per point and `BATCH_LENGTH`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    pub ids: Vec<u32>,
    pub length: u32,
}

/// One batch-table property: a column of the table's rows.
#[derive(Debug, Clone, PartialEq)]
pub struct Property {
    pub name: String,
    pub column: Column,
}

/// A column of values, as the batch table wrote it.
#[derive(Debug, Clone, PartialEq)]
pub enum Column {
    /// In the binary body: `components` values a row, of one type.
    Binary { components: u8, values: Values },
    /// In the JSON: one value a row, whatever JSON it is.
    Json(Vec<Value>),
}

impl Column {
    /// Row `row`'s component `component` as a number, `None` when it is not
    /// one (a string, a missing row). A JSON boolean reads 0 or 1.
    pub fn get(&self, row: usize, component: usize) -> Option<f64> {
        match self {
            Column::Binary { components, values } => {
                let components = usize::from(*components);
                if component >= components {
                    return None;
                }
                values.get(row.checked_mul(components)?.checked_add(component)?)
            }
            Column::Json(rows) => {
                let value = rows.get(row)?;
                let value = match value {
                    Value::Array(a) => a.get(component)?,
                    v if component == 0 => v,
                    _ => return None,
                };
                match value {
                    Value::Bool(b) => Some(f64::from(u8::from(*b))),
                    v => v.as_f64(),
                }
            }
        }
    }

    /// How many components a row has: a JSON row of an array counts its
    /// first row's length, any other JSON row one.
    pub fn components(&self) -> usize {
        match self {
            Column::Binary { components, .. } => usize::from(*components),
            Column::Json(rows) => match rows.first() {
                Some(Value::Array(a)) => a.len(),
                _ => 1,
            },
        }
    }
}

/// The values of a binary column, in their component type.
#[derive(Debug, Clone, PartialEq)]
pub enum Values {
    I8(Vec<i8>),
    U8(Vec<u8>),
    I16(Vec<i16>),
    U16(Vec<u16>),
    I32(Vec<i32>),
    U32(Vec<u32>),
    F32(Vec<f32>),
    F64(Vec<f64>),
}

impl Values {
    /// Value `i`, widened to f64 (exact for every type but none).
    pub fn get(&self, i: usize) -> Option<f64> {
        match self {
            Values::I8(v) => v.get(i).map(|x| f64::from(*x)),
            Values::U8(v) => v.get(i).map(|x| f64::from(*x)),
            Values::I16(v) => v.get(i).map(|x| f64::from(*x)),
            Values::U16(v) => v.get(i).map(|x| f64::from(*x)),
            Values::I32(v) => v.get(i).map(|x| f64::from(*x)),
            Values::U32(v) => v.get(i).map(|x| f64::from(*x)),
            Values::F32(v) => v.get(i).map(|x| f64::from(*x)),
            Values::F64(v) => v.get(i).copied(),
        }
    }

    /// How many values there are.
    pub fn len(&self) -> usize {
        match self {
            Values::I8(v) => v.len(),
            Values::U8(v) => v.len(),
            Values::I16(v) => v.len(),
            Values::U16(v) => v.len(),
            Values::I32(v) => v.len(),
            Values::U32(v) => v.len(),
            Values::F32(v) => v.len(),
            Values::F64(v) => v.len(),
        }
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A binary component type, as the tables name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentType {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl ComponentType {
    /// Its size in bytes.
    pub fn size(self) -> usize {
        match self {
            ComponentType::I8 | ComponentType::U8 => 1,
            ComponentType::I16 | ComponentType::U16 => 2,
            ComponentType::I32 | ComponentType::U32 | ComponentType::F32 => 4,
            ComponentType::F64 => 8,
        }
    }

    /// The type a table names, `None` for a name the format does not have.
    pub fn named(name: &str) -> Option<Self> {
        Some(match name {
            "BYTE" => ComponentType::I8,
            "UNSIGNED_BYTE" => ComponentType::U8,
            "SHORT" => ComponentType::I16,
            "UNSIGNED_SHORT" => ComponentType::U16,
            "INT" => ComponentType::I32,
            "UNSIGNED_INT" => ComponentType::U32,
            "FLOAT" => ComponentType::F32,
            "DOUBLE" => ComponentType::F64,
            _ => return None,
        })
    }

    /// `bytes`, read as little-endian values of this type.
    fn values(self, bytes: &[u8]) -> Values {
        match self {
            ComponentType::I8 => {
                Values::I8(bytes.iter().map(|b| i8::from_le_bytes([*b])).collect())
            }
            ComponentType::U8 => Values::U8(bytes.to_vec()),
            ComponentType::I16 => Values::I16(words(bytes).map(i16::from_le_bytes).collect()),
            ComponentType::U16 => Values::U16(words(bytes).map(u16::from_le_bytes).collect()),
            ComponentType::I32 => Values::I32(dwords(bytes).map(i32::from_le_bytes).collect()),
            ComponentType::U32 => Values::U32(dwords(bytes).map(u32::from_le_bytes).collect()),
            ComponentType::F32 => Values::F32(dwords(bytes).map(f32::from_le_bytes).collect()),
            ComponentType::F64 => Values::F64(
                bytes
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|c| f64::from_le_bytes(*c))
                    .collect(),
            ),
        }
    }
}

fn words(bytes: &[u8]) -> impl Iterator<Item = [u8; 2]> + '_ {
    bytes.as_chunks::<2>().0.iter().copied()
}

fn dwords(bytes: &[u8]) -> impl Iterator<Item = [u8; 4]> + '_ {
    bytes.as_chunks::<4>().0.iter().copied()
}

/// Three little-endian float32.
fn vec3(c: &[u8; 12]) -> [f32; 3] {
    let f = |o: usize| f32::from_le_bytes([c[o], c[o + 1], c[o + 2], c[o + 3]]);
    [f(0), f(4), f(8)]
}

fn floats(bytes: &[u8]) -> impl Iterator<Item = f32> + '_ {
    dwords(bytes).map(f32::from_le_bytes)
}

/// The four tables of a container, borrowed from its bytes.
struct Container<'a> {
    feature_json: &'a [u8],
    feature_binary: &'a [u8],
    batch_json: &'a [u8],
    batch_binary: &'a [u8],
}

fn container(bytes: &[u8]) -> Result<Container<'_>, PntsError> {
    if bytes.len() < HEADER_LEN {
        return Err(PntsError::Truncated("header"));
    }
    if &bytes[0..4] != MAGIC {
        return Err(PntsError::BadMagic);
    }
    let u32_at = |o: usize| -> usize {
        let mut b = [0u8; 4];
        b.copy_from_slice(&bytes[o..o + 4]);
        u32::from_le_bytes(b) as usize
    };
    let version = u32_at(4) as u32;
    if version != 1 {
        return Err(PntsError::UnsupportedVersion(version));
    }
    let byte_length = u32_at(8);
    let lengths = [u32_at(12), u32_at(16), u32_at(20), u32_at(24)];
    let end = lengths
        .iter()
        .try_fold(HEADER_LEN, |at, len| at.checked_add(*len))
        .ok_or(PntsError::Truncated("table lengths overflow"))?;
    if byte_length > bytes.len() || end > byte_length {
        return Err(PntsError::Truncated("table lengths"));
    }
    let mut at = HEADER_LEN;
    let mut take = |len: usize| {
        let s = &bytes[at..at + len];
        at += len;
        s
    };
    Ok(Container {
        feature_json: take(lengths[0]),
        feature_binary: take(lengths[1]),
        batch_json: take(lengths[2]),
        batch_binary: take(lengths[3]),
    })
}

/// A table's JSON as an object; an empty one is an empty object.
fn object(json: &[u8]) -> Result<Map<String, Value>, PntsError> {
    if json.iter().all(u8::is_ascii_whitespace) {
        return Ok(Map::new());
    }
    match serde_json::from_slice(json)? {
        Value::Object(map) => Ok(map),
        _ => Err(PntsError::Truncated("a table's JSON is not an object")),
    }
}

/// A feature table: its JSON and its binary body.
struct Table<'a> {
    json: Map<String, Value>,
    binary: &'a [u8],
}

impl<'a> Table<'a> {
    /// `len` bytes of the binary body at the `byteOffset` `name` states.
    fn bytes_at(&self, name: &str, value: &Value, len: usize) -> Result<&'a [u8], PntsError> {
        let offset = value
            .get("byteOffset")
            .and_then(Value::as_u64)
            .ok_or_else(|| malformed(name, "expects a byteOffset into the binary body"))?;
        let start = usize::try_from(offset).map_err(|_| malformed(name, "byteOffset too large"))?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| malformed(name, "runs past the binary body"))?;
        self.binary
            .get(start..end)
            .ok_or_else(|| malformed(name, "runs past the binary body"))
    }

    /// A per-point semantic of `size` bytes a point, if the table states it.
    fn per_point(&self, name: &str, n: usize, size: usize) -> Result<Option<&'a [u8]>, PntsError> {
        let Some(value) = self.json.get(name) else {
            return Ok(None);
        };
        let len = n
            .checked_mul(size)
            .ok_or_else(|| malformed(name, "too many points"))?;
        self.bytes_at(name, value, len).map(Some)
    }

    /// A global of `N` numbers: inline in the JSON, or float32 in the
    /// binary body.
    fn global_f64<const N: usize>(&self, name: &str) -> Result<Option<[f64; N]>, PntsError> {
        let Some(value) = self.json.get(name) else {
            return Ok(None);
        };
        let inline: Vec<f64> = match value {
            Value::Array(a) => a.iter().filter_map(Value::as_f64).collect(),
            Value::Number(n) => n.as_f64().into_iter().collect(),
            Value::Object(_) => floats(self.bytes_at(name, value, N * 4)?)
                .map(f64::from)
                .collect(),
            _ => Vec::new(),
        };
        <[f64; N]>::try_from(inline)
            .map(Some)
            .map_err(|_| malformed(name, "has the wrong number of components"))
    }

    /// A uint32 global: inline, or in the binary body.
    fn global_u32(&self, name: &str) -> Result<Option<u32>, PntsError> {
        let Some(value) = self.json.get(name) else {
            return Ok(None);
        };
        let n = match value {
            Value::Object(_) => dwords(self.bytes_at(name, value, 4)?)
                .map(u32::from_le_bytes)
                .next(),
            v => v.as_u64().and_then(|n| u32::try_from(n).ok()),
        };
        n.map(Some)
            .ok_or_else(|| malformed(name, "is not an unsigned 32-bit integer"))
    }

    /// The `CONSTANT_RGBA` global: inline, or four bytes of the body.
    fn constant_rgba(&self) -> Result<Option<[u8; 4]>, PntsError> {
        const NAME: &str = "CONSTANT_RGBA";
        let Some(value) = self.json.get(NAME) else {
            return Ok(None);
        };
        let bytes: Vec<u8> = match value {
            Value::Array(a) => a
                .iter()
                .filter_map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                .collect(),
            Value::Object(_) => self.bytes_at(NAME, value, 4)?.to_vec(),
            _ => Vec::new(),
        };
        <[u8; 4]>::try_from(bytes)
            .map(Some)
            .map_err(|_| malformed(NAME, "is not four bytes"))
    }

    /// The names of the extensions the table states.
    fn extensions(&self) -> Vec<String> {
        self.json
            .get("extensions")
            .and_then(Value::as_object)
            .map(|e| e.keys().cloned().collect())
            .unwrap_or_default()
    }
}

/// Parses a pnts tile: every semantic, typed. The result owns its values.
pub fn parse(bytes: &[u8]) -> Result<Pnts, PntsError> {
    let c = container(bytes)?;
    let features = Table {
        json: object(c.feature_json)?,
        binary: c.feature_binary,
    };
    let points_length = features
        .global_u32("POINTS_LENGTH")?
        .ok_or(PntsError::Missing("POINTS_LENGTH"))?;
    let n = points_length as usize;
    let batches = Table {
        json: object(c.batch_json)?,
        binary: c.batch_binary,
    };
    let mut squeezed = Squeezed::of(&features, &batches, n)?;
    let batch = batch(&features, n, &mut squeezed)?;
    let rows = batch.as_ref().map_or(n, |b| b.length as usize);
    let unread = features
        .extensions()
        .into_iter()
        .chain(batches.extensions())
        .filter(|e| e != DRACO_EXTENSION)
        .collect();
    Ok(Pnts {
        points_length,
        positions: positions(&features, n, &mut squeezed)?,
        rtc_center: features.global_f64::<3>("RTC_CENTER")?,
        colours: colours(&features, n, &mut squeezed)?,
        normals: normals(&features, n, &mut squeezed)?,
        batch,
        properties: properties(&batches, rows, &mut squeezed)?,
        unread,
    })
}

/// The semantics a compressed stream may carry, and their components.
const SQUEEZABLE: [(&str, u64); 5] = [
    ("POSITION", 3),
    ("RGBA", 4),
    ("RGB", 3),
    ("NORMAL", 3),
    ("BATCH_ID", 1),
];

/// A tile's compressed stream, decoded, and the ids the two tables name its
/// attributes by. Each attribute is taken out once, by the semantic or the
/// property that names it.
#[derive(Default)]
struct Squeezed {
    decoded: Option<compressed::Decoded>,
    features: Map<String, Value>,
    batch: Map<String, Value>,
}

impl Squeezed {
    /// The stream the feature table's extension points at, decoded within the
    /// tile's own counts; nothing when the tile compresses nothing.
    fn of(features: &Table<'_>, batches: &Table<'_>, n: usize) -> Result<Self, PntsError> {
        let Some(ext) = extension(&features.json) else {
            return Ok(Self::default());
        };
        let ids = |ext: &Map<String, Value>| {
            ext.get("properties")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default()
        };
        let feature_ids = ids(ext);
        let batch_ids = extension(&batches.json).map(ids).unwrap_or_default();
        if let Some(name) = feature_ids
            .keys()
            .find(|k| !SQUEEZABLE.iter().any(|(s, _)| s == k))
        {
            return Err(malformed(
                name,
                "is not a semantic the extension compresses",
            ));
        }
        let field = |name: &'static str| {
            ext.get(name)
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| malformed(DRACO_EXTENSION, name_reason(name)))
        };
        let (offset, length) = (field("byteOffset")?, field("byteLength")?);
        let stream = offset
            .checked_add(length)
            .and_then(|end| features.binary.get(offset..end))
            .ok_or(PntsError::Truncated(
                "the compressed stream runs past the feature table's binary body",
            ))?;
        let components = feature_ids
            .keys()
            .filter_map(|k| SQUEEZABLE.iter().find(|(s, _)| s == k).map(|(_, c)| *c))
            .chain(
                batch_ids
                    .keys()
                    .map(|k| declared_components(&batches.json, k)),
            )
            .sum();
        let decoded = compressed::decode(stream, compressed::Limits::of(n as u64, 0, components))?;
        if decoded.points != n {
            return Err(malformed(
                DRACO_EXTENSION,
                "holds another number of points than POINTS_LENGTH",
            ));
        }
        Ok(Self {
            decoded: Some(decoded),
            features: feature_ids,
            batch: batch_ids,
        })
    }

    /// The attribute the feature table's extension names `semantic`, taken.
    fn semantic(&mut self, semantic: &str) -> Result<Option<compressed::Attribute>, PntsError> {
        let id = self.features.get(semantic).cloned();
        self.take(semantic, id)
    }

    /// The attribute the batch table's extension names `property`, taken.
    fn property(&mut self, property: &str) -> Result<Option<compressed::Attribute>, PntsError> {
        let id = self.batch.get(property).cloned();
        self.take(property, id)
    }

    fn take(
        &mut self,
        name: &str,
        id: Option<Value>,
    ) -> Result<Option<compressed::Attribute>, PntsError> {
        let (Some(id), Some(decoded)) = (id, self.decoded.as_mut()) else {
            return Ok(None);
        };
        let id = id
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| malformed(name, "has no attribute id the stream could hold"))?;
        let at = decoded
            .attributes
            .iter()
            .position(|a| a.id == id)
            .ok_or(compressed::CompressedError::MissingAttribute(id))?;
        Ok(Some(decoded.attributes.swap_remove(at)))
    }
}

fn name_reason(name: &str) -> &'static str {
    match name {
        "byteOffset" => "expects a byteOffset into the feature table's binary body",
        _ => "expects a byteLength",
    }
}

/// A table's compression extension, if it states one.
fn extension(json: &Map<String, Value>) -> Option<&Map<String, Value>> {
    json.get("extensions")?.get(DRACO_EXTENSION)?.as_object()
}

/// The components a batch-table property declares (`SCALAR` to `VEC4`).
fn declared_components(json: &Map<String, Value>, name: &str) -> u64 {
    match json
        .get(name)
        .and_then(|v| v.get("type"))
        .and_then(Value::as_str)
    {
        Some("VEC2") => 2,
        Some("VEC3") => 3,
        Some("VEC4") => 4,
        _ => 1,
    }
}

/// `n` rows of `C` components of a compressed attribute, each through `f`.
fn rows_of<T, const C: usize>(
    a: &compressed::Attribute,
    name: &str,
    n: usize,
    f: impl Fn(f64) -> T,
) -> Result<Vec<[T; C]>, PntsError> {
    if usize::from(a.components) != C {
        return Err(malformed(
            name,
            "is compressed with another number of components",
        ));
    }
    (0..n)
        .map(|i| {
            let mut row = Vec::with_capacity(C);
            for c in 0..C {
                let v = a
                    .get(i, c)
                    .ok_or_else(|| malformed(name, "holds fewer values than its points"))?;
                row.push(f(v));
            }
            row.try_into()
                .map_err(|_| malformed(name, "holds fewer values than its points"))
        })
        .collect()
}

/// A colour component as the stream holds it: a byte, a 16-bit value, or a
/// float in [0, 1].
fn colour_byte(a: &compressed::Attribute) -> impl Fn(f64) -> u8 {
    let scale = match &a.values {
        compressed::Stored::Plain(Values::U16(_)) => f64::from(u8::MAX) / f64::from(u16::MAX),
        compressed::Stored::Plain(Values::F32(_) | Values::F64(_))
        | compressed::Stored::Quantized(_) => f64::from(u8::MAX),
        compressed::Stored::Plain(_) => 1.0,
    };
    move |v| (v * scale).round().clamp(0.0, f64::from(u8::MAX)) as u8
}

fn positions(t: &Table<'_>, n: usize, s: &mut Squeezed) -> Result<Positions, PntsError> {
    if let Some(a) = s.semantic("POSITION")? {
        return Ok(Positions::Exact(rows_of::<f64, 3>(
            &a,
            "POSITION",
            n,
            |v| v,
        )?));
    }
    if let Some(bytes) = t.per_point("POSITION", n, 12)? {
        let v = bytes.as_chunks::<12>().0.iter().map(vec3).collect();
        return Ok(Positions::Float(v));
    }
    let Some(bytes) = t.per_point("POSITION_QUANTIZED", n, 6)? else {
        return Err(PntsError::Missing("POSITION or POSITION_QUANTIZED"));
    };
    let offset = t
        .global_f64::<3>("QUANTIZED_VOLUME_OFFSET")?
        .ok_or(PntsError::Missing("QUANTIZED_VOLUME_OFFSET"))?;
    let scale = t
        .global_f64::<3>("QUANTIZED_VOLUME_SCALE")?
        .ok_or(PntsError::Missing("QUANTIZED_VOLUME_SCALE"))?;
    let values = bytes
        .as_chunks::<6>()
        .0
        .iter()
        .map(|c| {
            [
                u16::from_le_bytes([c[0], c[1]]),
                u16::from_le_bytes([c[2], c[3]]),
                u16::from_le_bytes([c[4], c[5]]),
            ]
        })
        .collect();
    Ok(Positions::Quantized {
        values,
        offset,
        scale,
    })
}

/// The colour semantics, in the specification's order of precedence:
/// `RGBA`, `RGB`, `RGB565`, then `CONSTANT_RGBA`.
fn colours(t: &Table<'_>, n: usize, s: &mut Squeezed) -> Result<Colours, PntsError> {
    if let Some(a) = s.semantic("RGBA")? {
        return Ok(Colours::Rgba(rows_of::<u8, 4>(
            &a,
            "RGBA",
            n,
            colour_byte(&a),
        )?));
    }
    if let Some(a) = s.semantic("RGB")? {
        return Ok(Colours::Rgb(rows_of::<u8, 3>(
            &a,
            "RGB",
            n,
            colour_byte(&a),
        )?));
    }
    if let Some(bytes) = t.per_point("RGBA", n, 4)? {
        return Ok(Colours::Rgba(bytes.as_chunks::<4>().0.to_vec()));
    }
    if let Some(bytes) = t.per_point("RGB", n, 3)? {
        return Ok(Colours::Rgb(bytes.as_chunks::<3>().0.to_vec()));
    }
    if let Some(bytes) = t.per_point("RGB565", n, 2)? {
        return Ok(Colours::Rgb565(
            words(bytes).map(u16::from_le_bytes).collect(),
        ));
    }
    Ok(t.constant_rgba()?.map_or(Colours::None, Colours::Constant))
}

/// The normal semantics, the plain one first: it is the more precise.
fn normals(t: &Table<'_>, n: usize, s: &mut Squeezed) -> Result<Normals, PntsError> {
    if let Some(a) = s.semantic("NORMAL")? {
        return Ok(Normals::Float(rows_of::<f32, 3>(&a, "NORMAL", n, |v| {
            v as f32
        })?));
    }
    if let Some(bytes) = t.per_point("NORMAL", n, 12)? {
        let v = bytes.as_chunks::<12>().0.iter().map(vec3).collect();
        return Ok(Normals::Float(v));
    }
    if let Some(bytes) = t.per_point("NORMAL_OCT16P", n, 2)? {
        return Ok(Normals::Oct16P(bytes.as_chunks::<2>().0.to_vec()));
    }
    Ok(Normals::None)
}

/// `BATCH_ID`, 16 bits unless it says otherwise, and the `BATCH_LENGTH` it
/// requires.
fn batch(t: &Table<'_>, n: usize, s: &mut Squeezed) -> Result<Option<Batch>, PntsError> {
    const NAME: &str = "BATCH_ID";
    if let Some(a) = s.semantic(NAME)? {
        if matches!(
            a.values,
            compressed::Stored::Quantized(_)
                | compressed::Stored::Plain(Values::F32(_) | Values::F64(_))
        ) {
            return Err(malformed(NAME, "is compressed as other than integers"));
        }
        let ids = rows_of::<u32, 1>(&a, NAME, n, |v| v as u32)?
            .into_iter()
            .map(|[id]| id)
            .collect();
        let length = t
            .global_u32("BATCH_LENGTH")?
            .ok_or(PntsError::Missing("BATCH_LENGTH (BATCH_ID is defined)"))?;
        return Ok(Some(Batch { ids, length }));
    }
    let Some(value) = t.json.get(NAME) else {
        return Ok(None);
    };
    let component = match value.get("componentType").and_then(Value::as_str) {
        None => ComponentType::U16,
        Some(name) => match ComponentType::named(name) {
            Some(c @ (ComponentType::U8 | ComponentType::U16 | ComponentType::U32)) => c,
            _ => {
                return Err(malformed(
                    NAME,
                    "is not an unsigned 8, 16 or 32-bit integer",
                ))
            }
        },
    };
    let bytes = t
        .per_point(NAME, n, component.size())?
        .ok_or(PntsError::Missing(NAME))?;
    let ids = match component.values(bytes) {
        Values::U8(v) => v.into_iter().map(u32::from).collect(),
        Values::U16(v) => v.into_iter().map(u32::from).collect(),
        Values::U32(v) => v,
        _ => return Err(malformed(NAME, "is not an unsigned integer")),
    };
    let length = t
        .global_u32("BATCH_LENGTH")?
        .ok_or(PntsError::Missing("BATCH_LENGTH (BATCH_ID is defined)"))?;
    Ok(Some(Batch { ids, length }))
}

/// Every property of the batch table, `rows` rows each.
fn properties(t: &Table<'_>, rows: usize, s: &mut Squeezed) -> Result<Vec<Property>, PntsError> {
    t.json
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "extensions" | "extras"))
        .map(|(name, value)| -> Result<Property, PntsError> {
            let column = match s.property(name)? {
                Some(a) => squeezed_column(t, name, a, rows)?,
                None => column(t, name, value, rows)?,
            };
            Ok(Property {
                name: name.clone(),
                column,
            })
        })
        .collect()
}

/// A batch-table property decoded from the stream: one row a point, so only
/// where the rows are the points'; its grid, if any, applied in f64.
fn squeezed_column(
    t: &Table<'_>,
    name: &str,
    a: compressed::Attribute,
    rows: usize,
) -> Result<Column, PntsError> {
    let declared = declared_components(&t.json, name);
    if u64::from(a.components) != declared {
        return Err(malformed(
            name,
            "is compressed with another number of components",
        ));
    }
    let values = match a.values {
        compressed::Stored::Plain(values) => values,
        compressed::Stored::Quantized(ref q) => {
            let c = usize::from(a.components);
            Values::F64(
                (0..q.values.len())
                    .filter_map(|at| q.get(at, at % c))
                    .collect(),
            )
        }
    };
    if values.len() != rows * usize::from(a.components) {
        return Err(malformed(
            name,
            "is compressed with another number of rows than the table's",
        ));
    }
    Ok(Column::Binary {
        components: a.components,
        values,
    })
}

fn column(t: &Table<'_>, name: &str, value: &Value, rows: usize) -> Result<Column, PntsError> {
    match value {
        Value::Array(a) if a.len() == rows => Ok(Column::Json(a.clone())),
        Value::Array(_) => Err(malformed(name, "has a row count other than the table's")),
        Value::Object(o) => {
            let component = o
                .get("componentType")
                .and_then(Value::as_str)
                .and_then(ComponentType::named)
                .ok_or_else(|| malformed(name, "has no component type the format names"))?;
            let components: u8 = match o.get("type").and_then(Value::as_str) {
                Some("SCALAR") => 1,
                Some("VEC2") => 2,
                Some("VEC3") => 3,
                Some("VEC4") => 4,
                _ => return Err(malformed(name, "has no type the format names")),
            };
            let len = rows
                .checked_mul(usize::from(components))
                .and_then(|v| v.checked_mul(component.size()))
                .ok_or_else(|| malformed(name, "too many rows"))?;
            let bytes = t.bytes_at(name, value, len)?;
            Ok(Column::Binary {
                components,
                values: component.values(bytes),
            })
        }
        _ => Err(malformed(
            name,
            "is neither a JSON array nor a binary reference",
        )),
    }
}

impl Pnts {
    /// The property called `name`, if the batch table has one.
    pub fn property(&self, name: &str) -> Option<&Property> {
        self.properties.iter().find(|p| p.name == name)
    }

    /// The batch-table row point `point` reads: its batch's when the points
    /// are batched, its own otherwise.
    pub fn row_of(&self, point: usize) -> Option<usize> {
        match &self.batch {
            Some(b) => b.ids.get(point).map(|id| *id as usize),
            None => (point < self.points_length as usize).then_some(point),
        }
    }

    /// Point `point`'s value of `property`, component `component`.
    pub fn value(&self, property: &Property, point: usize, component: usize) -> Option<f64> {
        property.column.get(self.row_of(point)?, component)
    }
}

/// Builds a pnts container around tables a caller wrote. Each JSON table is
/// padded with spaces so the next part starts on an 8-byte boundary of the
/// file, each binary body with zeros to a multiple of 8, as the format asks.
pub fn encode(
    feature_table_json: &str,
    feature_table_binary: &[u8],
    batch_table_json: &str,
    batch_table_binary: &[u8],
) -> Vec<u8> {
    let ft_json = padded_json(feature_table_json, HEADER_LEN);
    let ft_bin = padded_binary(feature_table_binary);
    let bt_json = padded_json(batch_table_json, HEADER_LEN + ft_json.len() + ft_bin.len());
    let bt_bin = padded_binary(batch_table_binary);
    let total = HEADER_LEN + ft_json.len() + ft_bin.len() + bt_json.len() + bt_bin.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&1u32.to_le_bytes());
    for len in [
        total,
        ft_json.len(),
        ft_bin.len(),
        bt_json.len(),
        bt_bin.len(),
    ] {
        out.extend_from_slice(&(len as u32).to_le_bytes());
    }
    for part in [&ft_json, &ft_bin, &bt_json, &bt_bin] {
        out.extend_from_slice(part);
    }
    out
}

fn padded_json(json: &str, at: usize) -> Vec<u8> {
    let mut v = json.as_bytes().to_vec();
    if v.is_empty() {
        return v;
    }
    while !(at + v.len()).is_multiple_of(8) {
        v.push(b' ');
    }
    v
}

fn padded_binary(binary: &[u8]) -> Vec<u8> {
    let mut v = binary.to_vec();
    while !v.len().is_multiple_of(8) {
        v.push(0);
    }
    v
}

#[cfg(test)]
mod tests;
