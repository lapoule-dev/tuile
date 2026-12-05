// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The GeoTIFF reader, on small GeoTIFFs the tests write themselves: each
//! compression, predictor and layout read back to the values written; the
//! georeferencing read as stated; what is not understood refused by name; and
//! the memory bound held.

mod common;

use common::tiff_writer::{write, Compression, Geo, Layout, Pixels, Predictor};
use tuile_bench::geotiff::GeoTiff;
use tuile_bench::raster::{PixelIs, Raster};

const W: u32 = 70;
const H: u32 = 50;
/// Large enough that nothing is evicted.
const BIG: u64 = 1 << 30;

fn dem() -> Vec<f32> {
    (0..H)
        .flat_map(|r| {
            (0..W).map(move |c| {
                100.0 + c as f32 * 1.5 + r as f32 * 0.25 + ((c * 7 + r * 3) % 11) as f32 * 0.125
            })
        })
        .collect()
}

/// A pattern without structure, for the lossless compressions.
fn rgb_lossless() -> Vec<u8> {
    (0..H)
        .flat_map(|r| {
            (0..W).flat_map(move |c| {
                [
                    (c * 3 + r) as u8,
                    ((c * c + r * 5) % 251) as u8,
                    ((c ^ r) * 4 % 256) as u8,
                ]
            })
        })
        .collect()
}

/// A smooth one, for JPEG.
fn rgb_smooth() -> Vec<u8> {
    (0..H)
        .flat_map(|r| {
            (0..W).flat_map(move |c| [(c * 3) as u8, (r * 4) as u8, 128 + (c + r) as u8 / 2])
        })
        .collect()
}

fn geo() -> Geo {
    Geo::geographic(4326, (1.0, 45.0), (0.001, 0.001))
}

fn read_all(t: &GeoTiff) -> Vec<f32> {
    let n = t.channels();
    let mut out = Vec::new();
    let mut px = vec![0.0f32; n];
    for r in 0..t.height() {
        for c in 0..t.width() {
            t.read(c, r, &mut px).expect("read");
            out.extend_from_slice(&px);
        }
    }
    out
}

#[test]
fn float_dem_with_the_floating_point_predictor_and_deflate_reads_back_exactly() {
    let dir = tempfile::tempdir().expect("dir");
    let want = dem();
    for (name, layout) in [
        ("strips", Layout::Strips { rows: 8 }),
        ("tiles", Layout::Tiles { w: 16, h: 16 }),
    ] {
        let path = dir.path().join(format!("{name}.tif"));
        write(
            &path,
            W,
            H,
            Pixels::F32(&want),
            Compression::Deflate,
            Predictor::Float,
            layout,
            &geo(),
        );
        let t = GeoTiff::open(&path, BIG).expect("opens");
        assert_eq!((t.width(), t.height(), t.channels()), (W, H, 1));
        assert_eq!(read_all(&t), want, "{name}");
    }
}

#[test]
fn float_dem_uncompressed_and_with_lzw_reads_back_exactly() {
    let dir = tempfile::tempdir().expect("dir");
    let want = dem();
    for (name, c, p) in [
        ("none", Compression::None, Predictor::None),
        ("lzw", Compression::Lzw, Predictor::None),
        ("lzw-float", Compression::Lzw, Predictor::Float),
    ] {
        let path = dir.path().join(format!("{name}.tif"));
        write(
            &path,
            W,
            H,
            Pixels::F32(&want),
            c,
            p,
            Layout::Strips { rows: 7 },
            &geo(),
        );
        let t = GeoTiff::open(&path, BIG).expect("opens");
        assert_eq!(read_all(&t), want, "{name}");
    }
}

#[test]
fn rgb_with_lzw_and_the_horizontal_predictor_reads_back_exactly() {
    let dir = tempfile::tempdir().expect("dir");
    let bytes = rgb_lossless();
    let want: Vec<f32> = bytes.iter().map(|b| f32::from(*b)).collect();
    for (name, layout) in [
        ("strips", Layout::Strips { rows: 9 }),
        ("tiles", Layout::Tiles { w: 32, h: 16 }),
    ] {
        for predictor in [Predictor::None, Predictor::Horizontal] {
            let path = dir.path().join(format!("{name}-{predictor:?}.tif"));
            write(
                &path,
                W,
                H,
                Pixels::Rgb8(&bytes),
                Compression::Lzw,
                predictor,
                layout,
                &geo(),
            );
            let t = GeoTiff::open(&path, BIG).expect("opens");
            assert_eq!(t.channels(), 3);
            assert_eq!(read_all(&t), want, "{name} {predictor:?}");
        }
    }
}

#[test]
fn rgb_with_jpeg_in_tiff_reads_back_within_the_codecs_error() {
    let dir = tempfile::tempdir().expect("dir");
    let bytes = rgb_smooth();
    for (name, layout) in [
        ("strips", Layout::Strips { rows: 16 }),
        ("tiles", Layout::Tiles { w: 16, h: 16 }),
    ] {
        let path = dir.path().join(format!("{name}.tif"));
        write(
            &path,
            W,
            H,
            Pixels::Rgb8(&bytes),
            Compression::Jpeg,
            Predictor::None,
            layout,
            &geo(),
        );
        let t = GeoTiff::open(&path, BIG).expect("opens");
        let got = read_all(&t);
        assert_eq!(got.len(), bytes.len());
        let worst = got
            .iter()
            .zip(&bytes)
            .map(|(g, b)| (g - f32::from(*b)).abs())
            .fold(0.0f32, f32::max);
        assert!(worst <= 8.0, "{name}: worst error {worst} code values");
    }
}

#[test]
fn the_georeferencing_is_read_as_stated() {
    let dir = tempfile::tempdir().expect("dir");
    let want = dem();
    let path = dir.path().join("a.tif");

    // Geographic, pixel is area (the default).
    write(
        &path,
        W,
        H,
        Pixels::F32(&want),
        Compression::None,
        Predictor::None,
        Layout::Strips { rows: 10 },
        &geo(),
    );
    let t = GeoTiff::open(&path, BIG).expect("opens");
    let g = t.georef();
    assert_eq!(g.pixel_is, PixelIs::Area);
    assert_eq!(
        (g.origin_x, g.origin_y, g.pixel_w, g.pixel_h),
        (1.0, 45.0, 0.001, 0.001)
    );
    assert_eq!(g.area_origin(), (1.0, 45.0));

    // The same numbers, pixel is point: the corner is half a pixel out.
    let mut point = geo();
    point.pixel_is_point = true;
    write(
        &path,
        W,
        H,
        Pixels::F32(&want),
        Compression::None,
        Predictor::None,
        Layout::Strips { rows: 10 },
        &point,
    );
    let t = GeoTiff::open(&path, BIG).expect("opens");
    assert_eq!(t.georef().pixel_is, PixelIs::Point);
    let (x, y) = t.georef().area_origin();
    assert!(
        (x - 0.9995).abs() < 1e-12 && (y - 45.0005).abs() < 1e-12,
        "{x} {y}"
    );

    // Projected: Lambert-93, with a vertical reference and a no-data value.
    let mut lambert = Geo::projected(2154, (600_000.0, 6_300_000.0), (5.0, 5.0));
    lambert.vertical = Some(3855);
    lambert.nodata = Some("-9999".to_owned());
    write(
        &path,
        W,
        H,
        Pixels::F32(&want),
        Compression::None,
        Predictor::None,
        Layout::Strips { rows: 10 },
        &lambert,
    );
    let t = GeoTiff::open(&path, BIG).expect("opens");
    assert!(matches!(t.georef().crs, tuile_bench::crs::Crs::Lambert(_)));
    assert_eq!(t.georef().origin_x, 600_000.0);
    assert_eq!(t.georef().pixel_w, 5.0);
    assert_eq!(t.vertical_epsg(), Some(3855));
    assert_eq!(t.nodata(), Some(-9999.0));
}

fn refused(geo: &Geo, compression: Compression) -> String {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("refused.tif");
    write(
        &path,
        W,
        H,
        Pixels::F32(&dem()),
        compression,
        Predictor::None,
        Layout::Strips { rows: 10 },
        geo,
    );
    let e = GeoTiff::open(&path, BIG).expect_err("refused");
    assert!(e.contains("refused.tif"), "the file is named: {e}");
    e
}

#[test]
fn what_is_not_understood_is_refused_naming_the_file_and_what_was_found() {
    let e = refused(
        &Geo::geographic(3857, (0.0, 0.0), (1.0, 1.0)),
        Compression::None,
    );
    assert!(e.contains("EPSG:3857"), "{e}");

    let mut miles = Geo::projected(2154, (0.0, 0.0), (1.0, 1.0));
    miles.linear_unit = Some(9002);
    assert!(refused(&miles, Compression::None).contains("9002"));

    let mut matrix = geo();
    matrix.transformation = true;
    assert!(refused(&matrix, Compression::None).contains("transformation"));

    let mut bare = geo();
    bare.none = true;
    assert!(refused(&bare, Compression::None).contains("georeferencing"));

    let mut planar = geo();
    planar.planar_separate = true;
    assert!(refused(&planar, Compression::None).contains("planar"));

    for (code, name) in [
        (34712, "JPEG 2000"),
        (34925, "LZMA"),
        (50000, "zstd"),
        (6, "old-style JPEG"),
    ] {
        let e = refused(&geo(), Compression::Other(code));
        assert!(e.contains(name) && e.contains(&code.to_string()), "{e}");
    }
}

/// A file that is not a TIFF is named by what it is.
#[test]
fn a_file_that_is_not_a_tiff_is_named_by_its_format() {
    let dir = tempfile::tempdir().expect("dir");
    let cases: [(&str, &[u8], &str); 4] = [
        (
            "a.jp2",
            &[0, 0, 0, 12, b'j', b'P', b' ', b' ', 13, 10, 0x87, 10],
            "JPEG 2000",
        ),
        (
            "b.j2k",
            &[0xff, 0x4f, 0xff, 0x51, 0, 0x2f, 0, 0],
            "JPEG 2000",
        ),
        ("c.png", b"\x89PNG\r\n\x1a\n....", "PNG"),
        ("d.ecw", b"ECW 3.3 header bytes", "ECW"),
    ];
    for (name, bytes, format) in cases {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).expect("write");
        let e = GeoTiff::open(&path, BIG).expect_err("refused");
        assert!(
            e.contains(name) && e.contains(format) && e.contains("GeoTIFF"),
            "{e}"
        );
    }
}

/// Memory is bounded by the cache, not by the file: a scan of the whole
/// raster, and a scattered one, never hold more than the limit, and the
/// values are right whatever was evicted.
#[test]
fn the_cache_bounds_memory_whatever_the_file_and_the_values_stay_right() {
    let (w, h) = (512u32, 512u32);
    let values: Vec<f32> = (0..h)
        .flat_map(|r| (0..w).map(move |c| (c * 31 + r * 17 % 1000) as f32 * 0.5))
        .collect();
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("big.tif");
    // Strips of 16 rows: 32 strips of 512 × 16 × 4 B = 32 KiB decoded.
    write(
        &path,
        w,
        h,
        Pixels::F32(&values),
        Compression::Deflate,
        Predictor::Float,
        Layout::Strips { rows: 16 },
        &geo(),
    );
    let limit = 4 * 32 * 1024;
    let t = GeoTiff::open(&path, limit).expect("opens");
    assert_eq!(t.cache_limit_bytes(), limit);
    let mut px = [0.0f32];
    for r in 0..h {
        for c in (0..w).step_by(7) {
            t.read(c, r, &mut px).expect("read");
            assert_eq!(px[0], values[(r * w + c) as usize]);
        }
    }
    let scanned = t.chunks_decoded();
    assert_eq!(scanned, 32, "a scan decodes each strip once");
    // Scattered reads over the whole raster, far more than the cache holds.
    let mut state = 12345u32;
    for _ in 0..2000 {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let (c, r) = ((state >> 8) % w, (state >> 20) % h);
        t.read(c, r, &mut px).expect("read");
        assert_eq!(px[0], values[(r * w + c) as usize]);
    }
    assert!(
        t.chunks_decoded() > scanned,
        "evicted strips are decoded again"
    );
    assert!(
        t.cache_peak_bytes() <= limit,
        "peak {} over the limit {limit}",
        t.cache_peak_bytes()
    );
    assert!(
        t.cache_peak_bytes() >= 2 * 32 * 1024,
        "and the cache did hold several strips"
    );
}

/// A cache smaller than one chunk is raised to one chunk: the floor, stated.
#[test]
fn a_cache_smaller_than_one_chunk_is_raised_to_one_chunk() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("a.tif");
    write(
        &path,
        W,
        H,
        Pixels::F32(&dem()),
        Compression::None,
        Predictor::None,
        Layout::Strips { rows: 10 },
        &geo(),
    );
    let t = GeoTiff::open(&path, 1).expect("opens");
    assert_eq!(t.cache_limit_bytes(), u64::from(W) * 10 * 4);
    assert_eq!(read_all(&t), dem());
}
