// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A small GeoTIFF writer, by hand, for the tests: the compressions, the
//! predictors and the strip and tile layouts the reader must read, which the
//! `tiff` crate's own encoder does not all write (it writes no tiles, no
//! JPEG, no floating-point predictor). Little-endian classic TIFF, one image.

#![allow(dead_code)]

use std::io::Write;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Compression {
    None,
    Lzw,
    Deflate,
    Jpeg,
    /// A code the reader does not take, written with an empty payload.
    Other(u16),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Predictor {
    None,
    /// 2: horizontal differencing (8-bit samples).
    Horizontal,
    /// 3: floating point (32-bit floats, one channel).
    Float,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Layout {
    Strips { rows: u32 },
    Tiles { w: u32, h: u32 },
}

pub enum Pixels<'a> {
    /// One float32 channel.
    F32(&'a [f32]),
    /// Three 8-bit channels, interleaved.
    Rgb8(&'a [u8]),
}

#[derive(Clone, Debug)]
pub struct Geo {
    /// `Some(epsg)` of a geographic system, or of a projected one.
    pub geographic: Option<u32>,
    pub projected: Option<u32>,
    pub pixel_is_point: bool,
    /// The tiepoint's position for pixel (0, 0), and the pixel scale.
    pub origin: (f64, f64),
    pub scale: (f64, f64),
    pub vertical: Option<u32>,
    pub nodata: Option<String>,
    pub linear_unit: Option<u32>,
    /// Write a model transformation matrix as well (refused by the reader).
    pub transformation: bool,
    /// Leave the GeoKeys and the georeferencing tags out.
    pub none: bool,
    pub planar_separate: bool,
}

impl Geo {
    pub fn geographic(epsg: u32, origin: (f64, f64), scale: (f64, f64)) -> Self {
        Self {
            geographic: Some(epsg),
            projected: None,
            pixel_is_point: false,
            origin,
            scale,
            vertical: None,
            nodata: None,
            linear_unit: None,
            transformation: false,
            none: false,
            planar_separate: false,
        }
    }

    pub fn projected(epsg: u32, origin: (f64, f64), scale: (f64, f64)) -> Self {
        Self {
            geographic: None,
            projected: Some(epsg),
            ..Self::geographic(0, origin, scale)
        }
    }
}

struct Entry {
    tag: u16,
    kind: u16,
    count: u32,
    /// Either the value itself (up to four bytes, left-aligned) or the offset
    /// of the payload.
    payload: Vec<u8>,
}

fn short(v: u16) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}
fn long(v: u32) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

const SHORT: u16 = 3;
const LONG: u16 = 4;
const DOUBLE: u16 = 12;
const ASCII: u16 = 2;

fn lzw(data: &[u8]) -> Vec<u8> {
    weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
        .encode(data)
        .expect("lzw")
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data).expect("deflate");
    e.finish().expect("deflate")
}

/// One chunk's samples as bytes, predicted, then compressed.
fn encode_chunk(
    raw: &[u8],
    row_samples: usize,
    channels: usize,
    float: bool,
    predictor: Predictor,
    compression: Compression,
    dims: (u32, u32),
) -> Vec<u8> {
    let mut data = raw.to_vec();
    match predictor {
        Predictor::None => {}
        Predictor::Horizontal => {
            let row_bytes = row_samples;
            for row in data.chunks_mut(row_bytes) {
                for i in (channels..row.len()).rev() {
                    row[i] = row[i].wrapping_sub(row[i - channels]);
                }
            }
        }
        Predictor::Float => {
            assert!(float && channels == 1);
            let row_bytes = row_samples * 4;
            let mut out = Vec::with_capacity(data.len());
            for row in data.chunks(row_bytes) {
                let mut planes = vec![0u8; row_bytes];
                for i in 0..row_samples {
                    // Little-endian samples: byte 3 is the most significant.
                    for b in 0..4 {
                        planes[b * row_samples + i] = row[i * 4 + (3 - b)];
                    }
                }
                for i in (1..planes.len()).rev() {
                    planes[i] = planes[i].wrapping_sub(planes[i - 1]);
                }
                out.extend_from_slice(&planes);
            }
            data = out;
        }
    }
    match compression {
        Compression::None => data,
        Compression::Lzw => lzw(&data),
        Compression::Deflate => deflate(&data),
        Compression::Other(_) => Vec::new(),
        Compression::Jpeg => {
            let mut out = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95)
                .encode(&data, dims.0, dims.1, image::ExtendedColorType::Rgb8)
                .expect("jpeg");
            out
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn write(
    path: &Path,
    width: u32,
    height: u32,
    pixels: Pixels<'_>,
    compression: Compression,
    predictor: Predictor,
    layout: Layout,
    geo: &Geo,
) {
    let (channels, float, bytes): (usize, bool, Vec<u8>) = match pixels {
        Pixels::F32(v) => (1, true, v.iter().flat_map(|f| f.to_le_bytes()).collect()),
        Pixels::Rgb8(v) => (3, false, v.to_vec()),
    };
    let sample_bytes = if float { 4 } else { 1 };
    let pixel_bytes = channels * sample_bytes;
    let row_stride = width as usize * pixel_bytes;
    assert_eq!(bytes.len(), row_stride * height as usize);

    // The chunks, in order, each as its raw bytes and its dimensions.
    let mut chunks: Vec<(Vec<u8>, (u32, u32))> = Vec::new();
    match layout {
        Layout::Strips { rows } => {
            let mut r = 0;
            while r < height {
                let n = rows.min(height - r);
                let raw = bytes[r as usize * row_stride..(r + n) as usize * row_stride].to_vec();
                chunks.push((raw, (width, n)));
                r += n;
            }
        }
        Layout::Tiles { w, h } => {
            for ty in 0..height.div_ceil(h) {
                for tx in 0..width.div_ceil(w) {
                    let mut raw = vec![0u8; w as usize * h as usize * pixel_bytes];
                    for j in 0..h {
                        let y = ty * h + j;
                        if y >= height {
                            break;
                        }
                        for i in 0..w {
                            let x = tx * w + i;
                            if x >= width {
                                break;
                            }
                            let src = y as usize * row_stride + x as usize * pixel_bytes;
                            let dst = (j as usize * w as usize + i as usize) * pixel_bytes;
                            raw[dst..dst + pixel_bytes]
                                .copy_from_slice(&bytes[src..src + pixel_bytes]);
                        }
                    }
                    chunks.push((raw, (w, h)));
                }
            }
        }
    }

    let mut file: Vec<u8> = b"II*\0\0\0\0\0".to_vec();
    let mut offsets = Vec::new();
    let mut counts = Vec::new();
    for (raw, dims) in &chunks {
        let row_samples = dims.0 as usize * channels;
        let encoded = encode_chunk(
            raw,
            row_samples,
            channels,
            float,
            predictor,
            compression,
            *dims,
        );
        offsets.push(file.len() as u32);
        counts.push(encoded.len() as u32);
        file.extend_from_slice(&encoded);
        if file.len() % 2 == 1 {
            file.push(0);
        }
    }

    let mut entries: Vec<Entry> = Vec::new();
    let mut add = |tag: u16, kind: u16, count: u32, payload: Vec<u8>| {
        entries.push(Entry {
            tag,
            kind,
            count,
            payload,
        });
    };
    add(256, LONG, 1, long(width));
    add(257, LONG, 1, long(height));
    let bits: Vec<u8> = (0..channels)
        .flat_map(|_| short(if float { 32 } else { 8 }))
        .collect();
    add(258, SHORT, channels as u32, bits);
    let code = match compression {
        Compression::None => 1,
        Compression::Lzw => 5,
        Compression::Deflate => 8,
        Compression::Jpeg => 7,
        Compression::Other(c) => c,
    };
    add(259, SHORT, 1, short(code));
    // JPEG's samples are YCbCr: the photometric says so (6).
    let photometric = match (channels, compression) {
        (3, Compression::Jpeg) => 6,
        (3, _) => 2,
        _ => 1,
    };
    add(262, SHORT, 1, short(photometric));
    let long_array = |v: &[u32]| -> Vec<u8> { v.iter().flat_map(|x| x.to_le_bytes()).collect() };
    match layout {
        Layout::Strips { rows } => {
            add(273, LONG, offsets.len() as u32, long_array(&offsets));
            add(278, LONG, 1, long(rows));
            add(279, LONG, counts.len() as u32, long_array(&counts));
        }
        Layout::Tiles { w, h } => {
            add(322, LONG, 1, long(w));
            add(323, LONG, 1, long(h));
            add(324, LONG, offsets.len() as u32, long_array(&offsets));
            add(325, LONG, counts.len() as u32, long_array(&counts));
        }
    }
    add(277, SHORT, 1, short(channels as u16));
    add(
        284,
        SHORT,
        1,
        short(if geo.planar_separate { 2 } else { 1 }),
    );
    let predictor_code = match predictor {
        Predictor::None => 1,
        Predictor::Horizontal => 2,
        Predictor::Float => 3,
    };
    if predictor_code != 1 {
        add(317, SHORT, 1, short(predictor_code));
    }
    if float {
        add(339, SHORT, 1, short(3));
    }
    if !geo.none {
        let doubles = |v: &[f64]| -> Vec<u8> { v.iter().flat_map(|x| x.to_le_bytes()).collect() };
        add(33550, DOUBLE, 3, doubles(&[geo.scale.0, geo.scale.1, 0.0]));
        add(
            33922,
            DOUBLE,
            6,
            doubles(&[0.0, 0.0, 0.0, geo.origin.0, geo.origin.1, 0.0]),
        );
        if geo.transformation {
            add(34264, DOUBLE, 16, doubles(&[0.0; 16]));
        }
        let mut keys: Vec<(u16, u16)> = Vec::new();
        keys.push((1024, if geo.projected.is_some() { 1 } else { 2 }));
        keys.push((1025, if geo.pixel_is_point { 2 } else { 1 }));
        if let Some(e) = geo.geographic {
            keys.push((2048, e as u16));
        }
        if let Some(e) = geo.projected {
            keys.push((3072, e as u16));
        }
        if let Some(u) = geo.linear_unit {
            keys.push((3076, u as u16));
        }
        if let Some(v) = geo.vertical {
            keys.push((4096, v as u16));
        }
        let mut directory: Vec<u16> = vec![1, 1, 0, keys.len() as u16];
        for (id, value) in keys {
            directory.extend_from_slice(&[id, 0, 1, value]);
        }
        let payload: Vec<u8> = directory.iter().flat_map(|v| v.to_le_bytes()).collect();
        add(34735, SHORT, directory.len() as u32, payload);
    }
    if let Some(nd) = &geo.nodata {
        let mut text = nd.clone().into_bytes();
        text.push(0);
        add(42113, ASCII, text.len() as u32, text);
    }
    entries.sort_by_key(|e| e.tag);

    // Payloads that do not fit in four bytes go after the data.
    let mut ifd = Vec::new();
    ifd.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    let mut external: Vec<u8> = Vec::new();
    let ifd_len = 2 + entries.len() * 12 + 4;
    let external_start = file.len() + ifd_len;
    for e in &entries {
        ifd.extend_from_slice(&e.tag.to_le_bytes());
        ifd.extend_from_slice(&e.kind.to_le_bytes());
        ifd.extend_from_slice(&e.count.to_le_bytes());
        if e.payload.len() <= 4 {
            let mut v = e.payload.clone();
            v.resize(4, 0);
            ifd.extend_from_slice(&v);
        } else {
            let at = (external_start + external.len()) as u32;
            ifd.extend_from_slice(&at.to_le_bytes());
            external.extend_from_slice(&e.payload);
            if external.len() % 2 == 1 {
                external.push(0);
            }
        }
    }
    ifd.extend_from_slice(&0u32.to_le_bytes());
    let ifd_at = file.len() as u32;
    file.extend_from_slice(&ifd);
    file.extend_from_slice(&external);
    file[4..8].copy_from_slice(&ifd_at.to_le_bytes());
    std::fs::write(path, file).expect("write the tiff");
}
