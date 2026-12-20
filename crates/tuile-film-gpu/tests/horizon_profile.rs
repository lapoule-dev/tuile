// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The horizon's profile, measured: the light along the vertical through
//! the horizon, read on a real GPU and sampled finer than a pixel, beside
//! what the CPU model gives for the same lines of sight.
//!
//! Each case is an eye over level ground (a plain, a sea, or a summit
//! standing on the plain), looking north along the tangent to the
//! ellipsoid: the geometric horizon runs across the middle of the picture.
//! The picture is at a film's scale — a 1080-line frame forty degrees high,
//! 2.22 arc-minutes a pixel — and is drawn [`JITTER`] times, the camera
//! pitched a fraction of a pixel further each time, so that the pixels of
//! the drawings together sample the profile every eighth of a pixel, 0.28 arc-minutes
//! (the edge-spread function of a slanted edge, by steps instead of a
//! slant). Each pixel is placed by its angle above the geometric horizon,
//! the tangent from the eye to the ellipsoid in its column, worked out in
//! f64.
//!
//! The CPU twin is `LutAtmosphere::march` along the same angles from the
//! tables' sphere: the air along each line of sight and, under the horizon,
//! the ground it ends on lit by the sun at the model's own albedo. Its
//! transmittance at the horizon is the share of the ground's contrast the
//! air leaves (Koschmieder's law, `C = C₀·T`).
//!
//! Two probes, run with `--ignored --nocapture`, `HORIZON_OUT` the
//! directory the profiles are written to (JSON, one object a case); and one
//! check, `the_horizon_is_as_hard_as_the_air_leaves_it`, which holds the
//! jump across the drawn horizon to the model's.

use glam::DVec3;
use tuile_atmosphere::{AtmosphereParams, LutAtmosphere};
use tuile_core::geo::{enu_frame, geodetic_to_ecef, Geodetic, WGS84_A, WGS84_B};
use tuile_core::ground::WaterMask;
use tuile_film::ground::{prepared, Prepare};
use tuile_film::smoothing::Smooth;
use tuile_film::{BakedView, FrameCamera, Look, Mesh, TileKey};
use tuile_film_gpu::{FilmGpu, SeaTileIn, Settings, TileMesh};
use tuile_sea::SeaField;
use tuile_terrain::{GeoRect, GeographicTilingScheme, HeightfieldSource, Heights, TileCoord};

/// A film's scale: forty degrees over 1080 lines, arc-minutes a pixel.
const PIXEL_ARCMIN: f64 = 40.0 * 60.0 / 1080.0;
/// The measuring picture: narrow, and tall enough for ±150′.
const WIDTH: u32 = 96;
const HEIGHT: u32 = 160;
/// The columns read about the middle, either side.
const COLUMNS: u32 = 8;
/// How many drawings, each pitched 1/JITTER of a pixel further.
const JITTER: u32 = 8;
/// The profile's reach either side of the horizon, and its bins,
/// arc-minutes.
const SPAN: f64 = 150.0;
const BIN: f64 = PIXEL_ARCMIN / JITTER as f64;
/// The picture to look at: the same scale, wider.
const CONTEXT: (u32, u32) = (960, 540);

/// A grey land whose decoded value times the look's `reflectance` (6.5)
/// is the model's own ground albedo, 0.3: the CPU twin's ground.
const LAND: [u8; 3] = [61, 61, 61];
const SEA: [u8; 3] = [20, 40, 60];

/// Level ground at sea level, with a summit `peak` metres high at the eye
/// (0° E, 45° N) when it is not nought.
struct Ground {
    peak: f64,
}

/// Kilometres a degree of longitude and of latitude at 45° north.
const KM_LON: f64 = 78.85;
const KM_LAT: f64 = 111.13;

impl Heights for Ground {
    fn height(&self, lon_deg: f64, lat_deg: f64) -> f64 {
        if self.peak == 0.0 {
            return 0.0;
        }
        let (x, y) = (lon_deg * KM_LON, (lat_deg - 45.0) * KM_LAT);
        let d2 = x * x + y * y;
        self.peak * (-d2 / (2.0 * 4.0 * 4.0)).exp()
    }

    fn footprint(&self) -> GeoRect {
        GeoRect {
            west: -std::f64::consts::PI,
            south: -std::f64::consts::FRAC_PI_2,
            east: std::f64::consts::PI,
            north: std::f64::consts::FRAC_PI_2,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Floor {
    Plain,
    Sea,
    Summit,
}

/// One case: what the eye stands over, how high, and where the sun is
/// (azimuth from north, elevation, degrees, at the eye's nadir).
#[derive(Clone)]
struct Case {
    name: String,
    floor: Floor,
    height: f64,
    sun: (f64, f64),
}

/// How a case is drawn: the film's settings a diagnosis changes.
#[derive(Clone, Copy)]
struct Variant {
    name: &'static str,
    supersample: u32,
    veil_bound: Option<f32>,
    march_steps: Option<[u32; 2]>,
}

const AS_IT_IS: Variant = Variant {
    name: "as-it-is",
    supersample: 2,
    veil_bound: None,
    march_steps: None,
};

const SUMMIT: f64 = 3_500.0;

fn suns() -> [(&'static str, (f64, f64)); 3] {
    [
        ("noon", (180.0, 60.0)),
        ("low-sun", (270.0, 5.0)),
        ("twilight", (270.0, -4.0)),
    ]
}

fn cases() -> Vec<Case> {
    let places: [(&str, Floor, f64); 7] = [
        ("sea-level-plain", Floor::Plain, 2.0),
        ("sea-level-sea", Floor::Sea, 2.0),
        ("summit-3500m", Floor::Summit, SUMMIT + 2.0),
        ("alt-10km", Floor::Plain, 10_000.0),
        ("alt-100km", Floor::Plain, 100_000.0),
        ("alt-500km", Floor::Plain, 500_000.0),
        ("alt-20000km", Floor::Plain, 20_000_000.0),
    ];
    let mut out = Vec::new();
    for (place, floor, height) in places {
        for (sun_name, sun) in suns() {
            out.push(Case {
                name: format!("{place}-{sun_name}"),
                floor,
                height,
                sun,
            });
        }
    }
    out
}

fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
    pollster::block_on(async {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions::default())
            .await
            .ok()?;
        adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("horizon profile"),
                ..Default::default()
            })
            .await
            .ok()
    })
    .inspect(|(device, _)| {
        device.on_uncaptured_error(std::sync::Arc::new(|e| eprintln!("GPU ERROR: {e}")));
        device.set_device_lost_callback(|r, m| eprintln!("GPU LOST: {r:?} {m}"));
    })
}

fn le<T: Copy + bytemuck::Pod>(v: &[T]) -> Vec<u8> {
    bytemuck::cast_slice(v).to_vec()
}

fn eye_geodetic(case: &Case) -> Geodetic {
    Geodetic {
        lon: 0.0,
        lat: 45f64.to_radians(),
        height: case.height,
    }
}

/// Towards azimuth `az` and elevation `el`, degrees, at `at`.
fn towards(at: Geodetic, az: f64, el: f64) -> DVec3 {
    let enu = enu_frame(Geodetic { height: 0.0, ..at });
    let (a, e) = (az.to_radians(), el.to_radians());
    enu.x_axis * a.sin() * e.cos() + enu.y_axis * a.cos() * e.cos() + enu.z_axis * e.sin()
}

/// Whether a ray from `p` along `d` meets the ellipsoid ahead.
fn meets_ellipsoid(p: DVec3, d: DVec3) -> bool {
    let s = DVec3::new(1.0 / WGS84_A, 1.0 / WGS84_A, 1.0 / WGS84_B);
    let (p, d) = (p * s, d * s);
    let b = p.dot(d);
    let c = p.length_squared() - 1.0;
    let disc = b * b - d.length_squared() * c;
    disc >= 0.0 && (-b - disc.sqrt()) > 0.0
}

/// The elevation, degrees, of the tangent from the eye to the ellipsoid
/// towards the north.
fn tangent_elevation(at: Geodetic) -> f64 {
    let eye = geodetic_to_ecef(at);
    let (mut lo, mut hi) = (-89.9, 0.0);
    for _ in 0..80 {
        let mid = 0.5 * (lo + hi);
        if meets_ellipsoid(eye, towards(at, 0.0, mid)) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

/// A camera's basis as `look_to_rh` builds it.
struct Basis {
    eye: DVec3,
    forward: DVec3,
    right: DVec3,
    up: DVec3,
    tan_y: f64,
    aspect: f64,
}

impl Basis {
    fn of(view: &BakedView) -> Self {
        let forward = DVec3::from_array(view.direction).normalize();
        let right = forward.cross(DVec3::from_array(view.up)).normalize();
        let up = right.cross(forward);
        Self {
            eye: DVec3::from_array(view.position),
            forward,
            right,
            up,
            tan_y: (view.fovy_rad * 0.5).tan(),
            aspect: view.viewport_px[0] / view.viewport_px[1],
        }
    }

    fn ray(&self, x: f64, y: f64) -> DVec3 {
        (self.forward + self.right * (x * self.tan_y * self.aspect) + self.up * (y * self.tan_y))
            .normalize()
    }

    /// The `y` (NDC) at which the column `x` grazes the ellipsoid.
    fn grazing_y(&self, x: f64) -> f64 {
        let (mut lo, mut hi) = (-1.5, 1.5);
        for _ in 0..80 {
            let mid = 0.5 * (lo + hi);
            if meets_ellipsoid(self.eye, self.ray(x, mid)) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        0.5 * (lo + hi)
    }
}

fn cut(eye: DVec3, max_level: u32) -> Vec<TileCoord> {
    let scheme = GeographicTilingScheme::default();
    let mut out = Vec::new();
    let mut todo = vec![TileCoord::new(0, 0, 0), TileCoord::new(0, 1, 0)];
    while let Some(c) = todo.pop() {
        let rect = scheme.tile_rect(c);
        let (lon, lat) = rect.center();
        let centre = geodetic_to_ecef(Geodetic {
            lon,
            lat,
            height: 0.0,
        });
        let size = 6.371e6 * ((rect.east - rect.west) * lat.cos()).hypot(rect.north - rect.south);
        if c.level < max_level && eye.distance(centre) < 2.5 * size {
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                todo.push(TileCoord::new(c.level + 1, 2 * c.x + dx, 2 * c.y + dy));
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn mesh_of(source: &HeightfieldSource<Ground>, coord: TileCoord) -> Mesh {
    let bytes = source.tile(coord).expect("a tile");
    let quantized = tuile_terrain::decode(&bytes).expect("decode");
    let rect = GeographicTilingScheme::default().tile_rect(coord);
    let content = tuile_terrain::to_ground(&quantized, &rect);
    let built = content.meshes.first().expect("a mesh");
    let flat3 = |values: &[[f32; 3]]| le(&values.iter().flatten().copied().collect::<Vec<_>>());
    let (mesh, _) = prepared(
        Mesh {
            origin_ecef: content.local_origin_ecef.to_array(),
            positions: flat3(&built.positions),
            normals: built.normals.as_deref().map(flat3).unwrap_or_default(),
            uvs: built
                .uvs
                .as_deref()
                .map(|uvs| le(&uvs.iter().flatten().copied().collect::<Vec<_>>()))
                .unwrap_or_default(),
            indices: le(&built.indices),
            index_count: built.indices.len() as u32,
            base_color_factor: [1.0; 4],
            water: None,
        },
        Prepare {
            skirts: true,
            smooth: Smooth::Off,
        },
    );
    mesh
}

/// The meshes a case's eye draws, made once for its three suns.
fn meshes(case: &Case) -> Vec<(TileCoord, Mesh)> {
    let peak = if case.floor == Floor::Summit {
        SUMMIT
    } else {
        0.0
    };
    let source = HeightfieldSource::new(Ground { peak }, 10);
    let eye = geodetic_to_ecef(eye_geodetic(case));
    cut(eye, 10)
        .into_iter()
        .map(|c| (c, mesh_of(&source, c)))
        .collect()
}

fn film_of(
    case: &Case,
    variant: Variant,
    size: (u32, u32),
    meshes: &[(TileCoord, Mesh)],
) -> Option<(FilmGpu, Vec<TileKey>)> {
    let (device, queue) = device()?;
    let at = eye_geodetic(case);
    let mut look = Look {
        to_sun: towards(at, case.sun.0, case.sun.1).as_vec3(),
        atmosphere: Some(AtmosphereParams::default()),
        ..Look::default()
    };
    if let Some(bound) = variant.veil_bound {
        look.veil_bound = bound;
    }
    if let Some(steps) = variant.march_steps {
        look.march_steps = steps;
    }
    let mut film = FilmGpu::new(
        device,
        queue,
        Settings {
            width: size.0,
            height: size.1,
            supersample: variant.supersample,
            look,
        },
    );
    let sea = case.floor == Floor::Sea;
    if sea {
        film.set_sea(Some(SeaField {
            anchor: geodetic_to_ecef(Geodetic { height: 0.0, ..at }),
            swell: 1.0,
            wind_bearing_deg: 90.0,
            lips: false,
            time: 0.0,
            deep: SeaField::DEEP,
            gusts: SeaField::GUSTS,
        }));
    }
    let water = WaterMask::Uniform(WaterMask::WATER);
    let colour = if sea { SEA } else { LAND };
    let mut keys = Vec::new();
    for (id, (_, mesh)) in meshes.iter().enumerate() {
        let texture = film.create_albedo(4, 4);
        film.write_rgba(&texture, &[colour[0], colour[1], colour[2], 255].repeat(16));
        let key = TileKey {
            id: id as u64,
            drape: 0,
        };
        let tile = TileMesh {
            origin_ecef: mesh.origin_ecef,
            positions: &mesh.positions,
            normals: &mesh.normals,
            uvs: &mesh.uvs,
            indices: &mesh.indices,
            index_count: mesh.index_count,
            base_color_factor: mesh.base_color_factor,
        };
        // Water on the tiles about the eye, out past its horizon: a sea
        // on every tile of the globe loses the device.
        let near = DVec3::from_array(mesh.origin_ecef).distance(geodetic_to_ecef(at)) < 60_000.0;
        let entered = if sea && near {
            film.enter_with_sea(
                key,
                &tile,
                Some(texture),
                Some(SeaTileIn {
                    mask: &water,
                    coord: None,
                }),
            )
        } else {
            film.enter(key, &tile, Some(texture))
        };
        entered.expect("enter");
        keys.push(key);
    }
    Some((film, keys))
}

/// The view along the case's tangent, pitched up by `pitch` pixels.
fn view_of(case: &Case, size: (u32, u32), pitch: f64) -> BakedView {
    let at = eye_geodetic(case);
    let fovy = f64::from(size.1) * PIXEL_ARCMIN / 60.0;
    let el = tangent_elevation(at) + pitch * PIXEL_ARCMIN / 60.0;
    let f = towards(at, 0.0, el);
    let zenith = enu_frame(Geodetic { height: 0.0, ..at }).z_axis;
    let up = (zenith - f * f.dot(zenith)).normalize();
    BakedView {
        position: geodetic_to_ecef(at).to_array(),
        direction: f.to_array(),
        up: up.to_array(),
        viewport_px: [f64::from(size.0), f64::from(size.1)],
        fovy_rad: fovy.to_radians(),
    }
}

fn read(film: &FilmGpu, texture: &wgpu::Texture, bytes_per_pixel: u32) -> Vec<u8> {
    let size = texture.size();
    let row = size.width * bytes_per_pixel;
    let padded = row.div_ceil(256) * 256;
    let buffer = film.device().create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(padded * size.height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = film.device().create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(size.height),
            },
        },
        size,
    );
    film.queue().submit([encoder.finish()]);
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.expect("map"));
    film.device()
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let bytes = slice.get_mapped_range().expect("map range").to_vec();
    bytes
        .chunks(padded as usize)
        .flat_map(|r| r[..row as usize].to_vec())
        .collect()
}

/// One drawing: its linear light (renderer's units, before exposure) and
/// its display bytes.
fn draw(film: &mut FilmGpu, keys: &[TileKey], view: &BakedView) -> (Vec<f32>, Vec<u8>) {
    let camera = FrameCamera::of(view, (view.viewport_px[0] / view.viewport_px[1]) as f32);
    let mut encoder = film.render(&camera, keys).expect("render");
    let linear = film.write_linear(&mut encoder).clone();
    film.queue().submit([encoder.finish()]);
    let lin = read(film, &linear, 16);
    let out = film.output().clone();
    let display = read(film, &out, 4);
    (bytemuck::cast_slice(&lin).to_vec(), display)
}

fn srgb_to_linear(v: u8) -> f64 {
    let c = f64::from(v) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

const LUMA: [f64; 3] = tuile_atmosphere::REC709_LUMA;

fn luma(c: [f64; 3]) -> f64 {
    c[0] * LUMA[0] + c[1] * LUMA[1] + c[2] * LUMA[2]
}

/// A profile across the horizon: per bin of angle above the geometric
/// horizon, the mean linear light and display light (sRGB decoded), RGB.
struct Profile {
    linear: Vec<[f64; 3]>,
    display: Vec<[f64; 3]>,
    count: Vec<u32>,
}

fn bins() -> usize {
    (2.0 * SPAN / BIN).round() as usize
}

fn bin_centre(i: usize) -> f64 {
    -SPAN + (i as f64 + 0.5) * BIN
}

fn gpu_profile(case: &Case, variant: Variant, meshes: &[(TileCoord, Mesh)]) -> Option<Profile> {
    let size = (WIDTH, HEIGHT);
    let (mut film, keys) = film_of(case, variant, size, meshes)?;
    let n = bins();
    let mut p = Profile {
        linear: vec![[0.0; 3]; n],
        display: vec![[0.0; 3]; n],
        count: vec![0; n],
    };
    for k in 0..JITTER {
        let view = view_of(case, size, f64::from(k) / f64::from(JITTER));
        let (lin, display) = draw(&mut film, &keys, &view);
        let basis = Basis::of(&view);
        for c in (WIDTH / 2 - COLUMNS)..(WIDTH / 2 + COLUMNS) {
            let x = (f64::from(c) + 0.5) / f64::from(WIDTH) * 2.0 - 1.0;
            let graze = (basis.grazing_y(x) * basis.tan_y).atan();
            for r in 0..HEIGHT {
                let y = 1.0 - (f64::from(r) + 0.5) / f64::from(HEIGHT) * 2.0;
                let a = ((y * basis.tan_y).atan() - graze).to_degrees() * 60.0;
                let i = ((a + SPAN) / BIN).floor();
                if i < 0.0 || i >= n as f64 {
                    continue;
                }
                let i = i as usize;
                let o = (r * WIDTH + c) as usize;
                for ch in 0..3 {
                    p.linear[i][ch] += f64::from(lin[o * 4 + ch]);
                    p.display[i][ch] += srgb_to_linear(display[o * 4 + ch]);
                }
                p.count[i] += 1;
            }
        }
    }
    for i in 0..n {
        let k = f64::from(p.count[i].max(1));
        for ch in 0..3 {
            p.linear[i][ch] /= k;
            p.display[i][ch] /= k;
        }
    }
    Some(p)
}

/// The CPU model along the same angles: light (the ground at the model's
/// albedo included under the horizon), transmittance, and the distance to
/// the ground under it.
struct Model {
    light: Vec<[f64; 3]>,
    through: Vec<[f64; 3]>,
}

/// [`tuile_atmosphere::horizon::horizon_profile`], the model's own, at the
/// bins' angles.
fn cpu_model(case: &Case) -> Model {
    let lut = LutAtmosphere::of(AtmosphereParams::default());
    let (az, el) = (case.sun.0.to_radians(), case.sun.1.to_radians());
    let sun = DVec3::new(az.sin() * el.cos(), az.cos() * el.cos(), el.sin());
    let elevations: Vec<f64> = (0..bins())
        .map(|i| (bin_centre(i) / 60.0).to_radians())
        .collect();
    let profile = tuile_atmosphere::horizon::horizon_profile(
        &lut,
        case.height.max(0.0),
        sun,
        &elevations,
        1024,
    );
    Model {
        light: profile.samples.iter().map(|s| s.light).collect(),
        through: profile.samples.iter().map(|s| s.through).collect(),
    }
}

/// The width of the transition, arc-minutes: between where the light
/// crosses 10 % and 90 % of the way from its level `reach` under the
/// horizon to its level `reach` over it, the outermost crossings.
fn width(l: &[f64], reach: f64) -> f64 {
    let at = |a: f64| {
        let i = ((a + SPAN) / BIN).floor() as usize;
        let k = (1.0 / BIN).round() as usize;
        l[i.saturating_sub(k)..(i + k).min(l.len())]
            .iter()
            .sum::<f64>()
            / (i + k).min(l.len()).saturating_sub(i.saturating_sub(k)) as f64
    };
    let (lo, hi) = (at(-reach), at(reach));
    let span = hi - lo;
    if span.abs() < 1e-12 {
        return 0.0;
    }
    let share = |i: usize| (l[i] - lo) / span;
    let range: Vec<usize> = (0..l.len())
        .filter(|&i| bin_centre(i).abs() <= reach)
        .collect();
    let first90 = range.iter().copied().find(|&i| share(i) >= 0.9);
    let last10 = range.iter().copied().rev().find(|&i| share(i) <= 0.1);
    match (last10, first90) {
        (Some(a), Some(b)) => (bin_centre(b) - bin_centre(a)).abs(),
        _ => f64::NAN,
    }
}

/// The share of the whole change from `−reach` to `+reach` made within the
/// steepest one pixel: 1 for an edge, small for a gradient.
fn edge_share(l: &[f64], reach: f64) -> f64 {
    let k = (PIXEL_ARCMIN / BIN).round() as usize;
    let lo_i = ((-reach + SPAN) / BIN) as usize;
    let hi_i = ((reach + SPAN) / BIN) as usize;
    let whole = (l[hi_i] - l[lo_i]).abs().max(1e-30);
    (lo_i..hi_i.saturating_sub(k))
        .map(|i| (l[i + k] - l[i]).abs())
        .fold(0.0, f64::max)
        / whole
}

/// The mean of `l` over the bins of `[a0, a1]`.
fn mean(l: &[[f64; 3]], a0: f64, a1: f64) -> [f64; 3] {
    let mut s = [0.0; 3];
    let mut k = 0.0_f64;
    for (i, v) in l.iter().enumerate() {
        let a = bin_centre(i);
        if a >= a0 && a <= a1 {
            for c in 0..3 {
                s[c] += v[c];
            }
            k += 1.0;
        }
    }
    s.map(|x| x / k.max(1.0))
}

/// The CPU profile box-filtered over one pixel: the model as a picture of
/// this scale can show it.
fn box_filtered(l: &[f64]) -> Vec<f64> {
    let k = (PIXEL_ARCMIN / BIN).round() as isize;
    (0..l.len() as isize)
        .map(|i| {
            let (a, b) = ((i - k / 2).max(0), (i + k / 2 + 1).min(l.len() as isize));
            l[a as usize..b as usize].iter().sum::<f64>() / (b - a) as f64
        })
        .collect()
}

fn json_array(v: &[f64]) -> String {
    let items: Vec<String> = v.iter().map(|x| format!("{x:.6e}")).collect();
    format!("[{}]", items.join(","))
}

fn json_rgb(v: [f64; 3]) -> String {
    format!("[{:.5e},{:.5e},{:.5e}]", v[0], v[1], v[2])
}

fn out_dir() -> std::path::PathBuf {
    let dir = std::env::var_os("HORIZON_OUT").map_or_else(
        || {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-renders/horizon")
        },
        std::path::PathBuf::from,
    );
    std::fs::create_dir_all(&dir).expect("create the profiles' directory");
    dir
}

/// The jump across the horizon: (sky − ground) over the larger, each read
/// between 1.25 and 1.75 pixels from it — just outside what a pixel's own
/// filter spreads. Positive where the sky is the brighter.
fn jump(l: &[f64]) -> f64 {
    let px = PIXEL_ARCMIN;
    let as_rgb: Vec<[f64; 3]> = l.iter().map(|&x| [x; 3]).collect();
    let b = mean(&as_rgb, -1.75 * px, -1.25 * px)[0];
    let a = mean(&as_rgb, 1.25 * px, 1.75 * px)[0];
    (a - b) / a.max(b).max(1e-30)
}

/// Measures one case under one variant, prints its line and writes its
/// profile; returns whether a GPU was there.
fn measure(case: &Case, variant: Variant, meshes: &[(TileCoord, Mesh)], context: bool) -> bool {
    let Some(p) = gpu_profile(case, variant, meshes) else {
        eprintln!("SKIP: no adapter");
        return false;
    };
    let model = cpu_model(case);
    let dir = out_dir();
    let px = PIXEL_ARCMIN;
    let lin: Vec<f64> = p.linear.iter().map(|&c| luma(c)).collect();
    let disp: Vec<f64> = p.display.iter().map(|&c| luma(c)).collect();
    let cpu: Vec<f64> = model.light.iter().map(|&c| luma(c)).collect();
    let cpu_px = box_filtered(&cpu);
    let reach = 20.0 * px;
    let below = mean(&p.linear, -3.5 * px, -2.5 * px);
    let above = mean(&p.linear, 2.5 * px, 3.5 * px);
    let below_d = mean(&p.display, -3.5 * px, -2.5 * px);
    let above_d = mean(&p.display, 2.5 * px, 3.5 * px);
    // The model's transmittance just under the horizon: what of the
    // ground's contrast the air leaves there.
    let under = ((-BIN * 0.5 + SPAN) / BIN) as usize;
    let t_h = model.through[under];
    let tau = -t_h[1].max(1e-300).ln();
    let w_lin = width(&lin, reach);
    let w_disp = width(&disp, reach);
    let w_cpu = width(&cpu, reach);
    let w_cpu_px = width(&cpu_px, reach);
    println!(
        "{:<28} {:<11} width′ lin {:6.2} disp {:6.2} | cpu {:6.2} cpu@px {:6.2} | px lin {:5.2} \
         | edge-share lin {:4.2} disp {:4.2} cpu@px {:4.2} | jump lin {:+5.2} disp {:+5.2} cpu@px {:+5.2} \
         | T_h {:.3} τ_h {:.2}",
        case.name,
        variant.name,
        w_lin,
        w_disp,
        w_cpu,
        w_cpu_px,
        w_lin / px,
        edge_share(&lin, reach),
        edge_share(&disp, reach),
        edge_share(&cpu_px, reach),
        jump(&lin),
        jump(&disp),
        jump(&cpu_px),
        t_h[1],
        tau,
    );
    let angles: Vec<f64> = (0..bins()).map(bin_centre).collect();
    let rgb = |v: &[[f64; 3]], ch: usize| v.iter().map(|c| c[ch]).collect::<Vec<_>>();
    let json = format!(
        concat!(
            "{{\"case\":\"{}\",\"variant\":\"{}\",\"height\":{},\"sun\":[{},{}],",
            "\"pixel_arcmin\":{},\"angles\":{},",
            "\"linear\":[{},{},{}],\"display\":[{},{},{}],\"count\":{},",
            "\"cpu\":[{},{},{}],\"cpu_through\":[{},{},{}],",
            "\"below\":{},\"above\":{},\"below_display\":{},\"above_display\":{},",
            "\"width_linear\":{},\"width_display\":{},\"width_cpu\":{},\"width_cpu_px\":{},",
            "\"t_horizon\":{},\"tau_horizon\":{}}}\n"
        ),
        case.name,
        variant.name,
        case.height,
        case.sun.0,
        case.sun.1,
        px,
        json_array(&angles),
        json_array(&rgb(&p.linear, 0)),
        json_array(&rgb(&p.linear, 1)),
        json_array(&rgb(&p.linear, 2)),
        json_array(&rgb(&p.display, 0)),
        json_array(&rgb(&p.display, 1)),
        json_array(&rgb(&p.display, 2)),
        json_array(&p.count.iter().map(|&c| f64::from(c)).collect::<Vec<_>>()),
        json_array(&rgb(&model.light, 0)),
        json_array(&rgb(&model.light, 1)),
        json_array(&rgb(&model.light, 2)),
        json_array(&rgb(&model.through, 0)),
        json_array(&rgb(&model.through, 1)),
        json_array(&rgb(&model.through, 2)),
        json_rgb(below),
        json_rgb(above),
        json_rgb(below_d),
        json_rgb(above_d),
        w_lin,
        w_disp,
        w_cpu,
        w_cpu_px,
        json_rgb(t_h),
        tau,
    )
    .replace("NaN", "null");
    std::fs::write(
        dir.join(format!("{}--{}.json", case.name, variant.name)),
        json,
    )
    .expect("write the profile");
    if context {
        let size = CONTEXT;
        let (mut film, keys) = film_of(case, variant, size, meshes).expect("a device");
        let view = view_of(case, size, 0.0);
        let (_, display) = draw(&mut film, &keys, &view);
        image::RgbaImage::from_raw(size.0, size.1, display)
            .expect("image")
            .save(dir.join(format!("{}--{}.png", case.name, variant.name)))
            .expect("save png");
    }
    true
}

#[test]
#[ignore = "probe: the horizon's profile in 21 cases, minutes on a GPU"]
fn the_horizons_profile() {
    let all: Vec<Case> = cases()
        .into_iter()
        .filter(|c| {
            std::env::var("HORIZON_CASES")
                .map(|w| w.split(',').any(|w| c.name == w))
                .unwrap_or(true)
        })
        .collect();
    let mut made: Option<(String, Vec<(TileCoord, Mesh)>)> = None;
    for case in &all {
        let key = format!("{}:{}", case.height, case.floor as u8);
        if made.as_ref().map(|(k, _)| k != &key).unwrap_or(true) {
            made = Some((key, meshes(case)));
        }
        let meshes = &made.as_ref().expect("made above").1;
        if !measure(case, AS_IT_IS, meshes, true) {
            return;
        }
    }
}

/// The diagnoses: each suspect switched off or widened, alone, on the
/// cases it would show in.
#[test]
#[ignore = "probe: the horizon's suspects isolated, minutes on a GPU"]
fn the_horizons_suspects() {
    let variants = [
        Variant {
            name: "ss1",
            supersample: 1,
            ..AS_IT_IS
        },
        Variant {
            name: "ss4",
            supersample: 4,
            ..AS_IT_IS
        },
        Variant {
            name: "no-veil-bound",
            veil_bound: Some(1.0e9),
            ..AS_IT_IS
        },
        Variant {
            name: "march-x16",
            march_steps: Some([192, 384]),
            ..AS_IT_IS
        },
    ];
    let wanted = std::env::var("HORIZON_CASES").unwrap_or_default();
    let mut made: Option<(String, Vec<(TileCoord, Mesh)>)> = None;
    for case in cases()
        .into_iter()
        .filter(|c| wanted.is_empty() || wanted.split(',').any(|w| c.name == w))
    {
        let key = format!("{}:{}", case.height, case.floor as u8);
        if made.as_ref().map(|(k, _)| k != &key).unwrap_or(true) {
            made = Some((key, meshes(&case)));
        }
        let meshes = &made.as_ref().expect("made above").1;
        let only = std::env::var("HORIZON_VARIANTS").unwrap_or_default();
        for v in variants
            .into_iter()
            .filter(|v| only.is_empty() || only.split(',').any(|w| v.name == w))
        {
            if !measure(&case, v, meshes, true) {
                return;
            }
        }
    }
}

/// The cases of the check: a plain under a sun 5° up seen from 2 m to
/// 500 km, and from 10 km under a sun from 30° up to 4° under.
fn check_cases() -> Vec<Case> {
    let mut cases: Vec<Case> = [
        2.0, 300.0, 1_000.0, 3_500.0, 10_000.0, 30_000.0, 100_000.0, 500_000.0,
    ]
    .into_iter()
    .map(|height| Case {
        name: format!("plain-{height}m-sun-5"),
        floor: Floor::Plain,
        height,
        sun: (270.0, 5.0),
    })
    .collect();
    for el in [30.0, 10.0, 2.0, 0.0, -2.0, -4.0] {
        cases.push(Case {
            name: format!("plain-10000m-sun-{el}"),
            floor: Floor::Plain,
            height: 10_000.0,
            sun: (270.0, el),
        });
    }
    cases
}

/// How far under the horizon the ground is held to how it was drawn,
/// degrees.
const UNDER: [f64; 2] = [5.0, 10.0];

/// The ground under the horizon as it was drawn under the veil's bound of
/// six, before it let go where the air hides the ground (`the_ground_under_the_horizon`,
/// on the commit before it): case, degrees under the horizon, mean linear
/// luminance. Recorded once, never re-recorded: it is what the fix is held
/// against.
const DRAWN_BEFORE: [(&str, f64, f64); 28] = [
    ("plain-2m-sun-5", 5.0, 1.213617e-1),
    ("plain-2m-sun-5", 10.0, 1.214401e-1),
    ("plain-300m-sun-5", 5.0, 1.032128e-1),
    ("plain-300m-sun-5", 10.0, 1.099130e-1),
    ("plain-1000m-sun-5", 5.0, 9.084264e-2),
    ("plain-1000m-sun-5", 10.0, 9.980660e-2),
    ("plain-3500m-sun-5", 5.0, 7.207293e-2),
    ("plain-3500m-sun-5", 10.0, 8.533454e-2),
    ("plain-10000m-sun-5", 5.0, 5.506637e-2),
    ("plain-10000m-sun-5", 10.0, 6.923952e-2),
    ("plain-30000m-sun-5", 5.0, 5.054202e-2),
    ("plain-30000m-sun-5", 10.0, 6.257730e-2),
    ("plain-100000m-sun-5", 5.0, 5.553520e-2),
    ("plain-100000m-sun-5", 10.0, 6.776052e-2),
    ("plain-500000m-sun-5", 5.0, 6.449324e-2),
    ("plain-500000m-sun-5", 10.0, 7.704181e-2),
    ("plain-10000m-sun-30", 5.0, 1.479638e-1),
    ("plain-10000m-sun-30", 10.0, 1.603909e-1),
    ("plain-10000m-sun-10", 5.0, 8.856247e-2),
    ("plain-10000m-sun-10", 10.0, 1.032490e-1),
    ("plain-10000m-sun-2", 5.0, 3.719510e-2),
    ("plain-10000m-sun-2", 10.0, 4.896164e-2),
    ("plain-10000m-sun-0", 5.0, 3.251759e-2),
    ("plain-10000m-sun-0", 10.0, 4.220757e-2),
    ("plain-10000m-sun--2", 5.0, 3.314804e-2),
    ("plain-10000m-sun--2", 10.0, 4.277835e-2),
    ("plain-10000m-sun--4", 5.0, 2.998029e-2),
    ("plain-10000m-sun--4", 10.0, 3.392685e-2),
];

/// What one GPU's light may stand from another's for the same frame.
const DEVICES: f64 = 0.01;

/// How far the drawn jump across the horizon may stand from the model's.
/// At sea level the two agree to 0.07 (the night's floor lifts twilight
/// ground a little over the model's, which has none).
const JUMP_TOLERANCE: f64 = 0.1;

/// The horizon is as hard as the air leaves it, and no harder: from 2 m to
/// 500 km over a plain, and from a sun 30° up to 4° under at 10 km, the
/// jump across the drawn horizon is the CPU model's for the same lines of
/// sight within [`JUMP_TOLERANCE`]. At sea level the model has an edge —
/// the air leaves two thirds of the ground's contrast over its 5 km — and
/// so must the drawing; from a height the grazing line crosses an optical
/// depth of ten and more, the far ground is all veil and meets the sky
/// beside it with no edge, and so must the drawing. Both follow the model
/// through every height and elevation between, so neither steps.
#[test]
#[ignore = "slow: gpu: the horizon's jump in 14 cases, a minute or two on a GPU"]
fn the_horizon_is_as_hard_as_the_air_leaves_it() {
    let cases = check_cases();
    let mut made: Option<(String, Vec<(TileCoord, Mesh)>)> = None;
    let mut failures = Vec::new();
    for case in &cases {
        let key = format!("{}", case.height);
        if made.as_ref().map(|(k, _)| k != &key).unwrap_or(true) {
            made = Some((key, meshes(case)));
        }
        let meshes = &made.as_ref().expect("made above").1;
        let Some(p) = gpu_profile(case, AS_IT_IS, meshes) else {
            assert!(
                std::env::var("TUILE_REQUIRE_GPU").is_err(),
                "TUILE_REQUIRE_GPU is set and there is no usable adapter"
            );
            eprintln!("SKIP: no adapter");
            return;
        };
        let drawn = jump(&p.linear.iter().map(|&c| luma(c)).collect::<Vec<_>>());
        let model = cpu_model(case);
        let expected = jump(&box_filtered(
            &model.light.iter().map(|&c| luma(c)).collect::<Vec<_>>(),
        ));
        println!("{:<28} drawn {drawn:+.3} model {expected:+.3}", case.name);
        if (drawn - expected).abs() > JUMP_TOLERANCE {
            failures.push(format!(
                "{}: drawn {drawn:+.3}, model {expected:+.3}",
                case.name
            ));
        }
    }
    // Under the horizon, the ground is the ground it was with the air's
    // whole veil given back: never darker than the bound left it, and no
    // brighter than the veil can make it — over ground drawn `before` with
    // a bounded veil, the air's whole veil `v` (a share `s` of the light
    // the model sends along the line) brings it to at most before/(1 − s).
    for case in &cases {
        let m = meshes(case);
        for below in UNDER {
            let Some((drawn, t, share)) = under_the_horizon(case, below, &m) else {
                return;
            };
            let before = DRAWN_BEFORE
                .iter()
                .find(|(n, b, _)| *n == case.name && *b == below)
                .expect("a recorded value for every case")
                .2;
            let low = before * (1.0 - DEVICES);
            let high = before / (1.0 - share).max(1e-6) * (1.0 + DEVICES);
            println!(
                "{:<28} {below:>4}° under: drawn {drawn:.4e} (before {before:.4e}, at most {high:.4e}; T {t:.3}, air's share {share:.3})",
                case.name
            );
            if drawn < low || drawn > high {
                failures.push(format!(
                    "{} {below}° under the horizon: drawn {drawn:.4e}, between {low:.4e} and {high:.4e}",
                    case.name
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "the horizon stands off the model's, or the ground under it off what it was: {failures:#?}"
    );
}

/// The ground `below` degrees under the geometric horizon, as drawn: the
/// mean linear luminance of the middle 16 × 8 pixels of a frame pitched
/// down so that its middle row looks there; and the model's transmittance
/// (luminance-weighted) and veil's share of the light along that line.
fn under_the_horizon(
    case: &Case,
    below: f64,
    meshes: &[(TileCoord, Mesh)],
) -> Option<(f64, f64, f64)> {
    let size = (WIDTH, HEIGHT);
    let (mut film, keys) = film_of(case, AS_IT_IS, size, meshes)?;
    let view = view_of(case, size, -below * 60.0 / PIXEL_ARCMIN);
    let (lin, _) = draw(&mut film, &keys, &view);
    let mut sum = 0.0;
    let mut n = 0.0;
    for r in (HEIGHT / 2 - 4)..(HEIGHT / 2 + 4) {
        for c in (WIDTH / 2 - 8)..(WIDTH / 2 + 8) {
            let o = (r * WIDTH + c) as usize * 4;
            sum += luma([
                f64::from(lin[o]),
                f64::from(lin[o + 1]),
                f64::from(lin[o + 2]),
            ]);
            n += 1.0;
        }
    }
    let (t, share) = model_along(case, -below * 60.0);
    Some((sum / n, t, share))
}

/// The model along the line `arcmin` above the geometric horizon: its
/// transmittance and the share of its light that is the air's own.
fn model_along(case: &Case, arcmin: f64) -> (f64, f64) {
    let lut = LutAtmosphere::of(AtmosphereParams::default());
    let r = tuile_atmosphere::hillaire::LUT_RADIUS;
    let h = case.height.max(0.0);
    let e = -(r / (r + h)).acos() + (arcmin / 60.0).to_radians();
    let (az, el) = (case.sun.0.to_radians(), case.sun.1.to_radians());
    let sun = DVec3::new(az.sin() * el.cos(), az.cos() * el.cos(), el.sin());
    let dir = DVec3::new(0.0, e.cos(), e.sin());
    let whole = lut.march(h, dir, sun, None, 1024, false);
    // The air alone: the same line, stopped short of the ground.
    let r0 = r + h;
    let disc = r0 * r0 * dir.z * dir.z - (r0 * r0 - r * r);
    let t_ground = -r0 * dir.z - disc.max(0.0).sqrt();
    let air = lut.march(h, dir, sun, Some(t_ground * 0.999_999), 1024, false);
    (
        luma(whole.transmittance),
        luma(air.inscattered) / luma(whole.inscattered).max(1e-30),
    )
}

#[test]
#[ignore = "probe: the ground under the horizon, drawn, and the model's air there"]
fn the_ground_under_the_horizon() {
    for (h, sun) in [(10_000.0, (180.0, 60.0)), (10_000.0, (270.0, 5.0))] {
        let case = Case {
            name: format!("plain-{h}m-sun-{}", sun.1),
            floor: Floor::Plain,
            height: h,
            sun,
        };
        for below in [5.0, 10.0, 30.0] {
            let (t, share) = model_along(&case, -below * 60.0);
            println!(
                "MODEL {:<22} {below:>4}° under the horizon: T {t:.4}, veil's share {share:.3}",
                case.name
            );
        }
    }
    for case in check_cases() {
        let m = meshes(&case);
        for below in UNDER {
            let Some((drawn, t, share)) = under_the_horizon(&case, below, &m) else {
                eprintln!("SKIP: no adapter");
                return;
            };
            println!(
                "DRAWN {:<26} {below:>4}°: {drawn:.6e}  T {t:.4} share {share:.3}",
                case.name
            );
        }
    }
}
