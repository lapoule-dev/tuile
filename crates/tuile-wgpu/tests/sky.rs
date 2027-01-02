// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! GPU in the loop: the physical atmosphere of a stated instant, through the
//! viewer's own frame (`draw_to_texture`, `paint`).
//!
//! The sun and the Moon are one direction each at an instant, and every
//! ground point and every line of sight is lit by them where it is: these
//! scenes hold that to pictures — noon, sunset and night over the Pyrenees,
//! France lit while Australia is dark in one view from far away, a midnight
//! sun over Svalbard, the camera's own sky by day and by night — with the
//! one rule that is never relaxed: no black ground, and no black above a
//! low horizon.
//!
//! The ground is plain terrain tiles of one grey (`fill_content`), so what a
//! picture shows is light and air and nothing of any imagery. Every picture
//! is written to `target/test-renders/sky-*.png`.

use glam::{DMat4, DVec3, DVec4};
use tuile_atmosphere::baked::BakedFilter;
use tuile_core::content::DecodedTileContent;
use tuile_core::geo::{ecef_to_geodetic, enu_frame, geodetic_to_ecef, Geodetic};
use tuile_terrain::{fill_content, GeographicTilingScheme, TileCoord};
use tuile_wgpu::{
    draw_to_texture, prepare, view_proj_from_world, Bodies, DayNight, FrameOnTexture, FrameTargets,
    GpuContext, PreparedTile, Readback, SkyView, TileRenderer, ViewUniform, NOTHING_AFTER,
};

const WIDTH: u32 = 384;
const HEIGHT: u32 = 256;
const FOV_Y: f64 = 50.0 * std::f64::consts::PI / 180.0;

/// The ground's grey: about what decoded satellite imagery of fields and
/// woods is, linear.
const GROUND: f32 = 0.08;

/// The Pic du Midi de Bigorre's summit.
const PIC_LON: f64 = 0.1418;
const PIC_LAT: f64 = 42.9365;

fn gpu() -> Option<GpuContext> {
    match pollster::block_on(GpuContext::headless()) {
        Ok(gpu) => Some(gpu),
        Err(e) => {
            assert!(
                std::env::var("TUILE_REQUIRE_GPU").is_err(),
                "TUILE_REQUIRE_GPU is set and there is no usable adapter: {e}"
            );
            eprintln!("skipping GPU test: no usable adapter ({e})");
            None
        }
    }
}

/// Unix seconds of a UTC date and time.
fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> f64 {
    // Days from the civil date (H. Hinnant's algorithm).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe as u32 * 365 + yoe as u32 / 4 - yoe as u32 / 100 + doy;
    let days = era as i64 * 146_097 + i64::from(doe) - 719_468;
    (days * 86_400 + i64::from(h) * 3600 + i64::from(mi) * 60) as f64
}

fn grey(mut content: DecodedTileContent) -> DecodedTileContent {
    for mesh in &mut content.meshes {
        mesh.material.base_color_factor = [GROUND, GROUND, GROUND, 1.0];
        mesh.material.base_color_texture = None;
    }
    content.textures.clear();
    content
}

/// Every tile of `level` over the whole Earth: the globe a view from far
/// away sees.
fn globe(gpu: &GpuContext, origin: DVec3, level: u32) -> Vec<PreparedTile> {
    let scheme = GeographicTilingScheme::default();
    let mut out = Vec::new();
    for y in 0..(1u32 << level) {
        for x in 0..(2u32 << level) {
            let rect = scheme.tile_rect(TileCoord::new(level, u64::from(x), u64::from(y)));
            out.push(prepare(
                gpu,
                &grey(fill_content(&rect, [Some(0.0); 4], 0.0)),
                origin,
            ));
        }
    }
    out
}

/// The tiles of `level` within `reach` tiles of the place, at `height`.
fn ground_around(
    gpu: &GpuContext,
    origin: DVec3,
    lon_deg: f64,
    lat_deg: f64,
    level: u32,
    reach: i64,
    height: f64,
) -> Vec<PreparedTile> {
    let scheme = GeographicTilingScheme::default();
    let columns = 2i64 << level;
    let rows = 1i64 << level;
    let x0 = ((lon_deg + 180.0) / 360.0 * columns as f64).floor() as i64;
    let y0 = ((90.0 - lat_deg) / 180.0 * rows as f64).floor() as i64;
    let mut out = Vec::new();
    for dy in -reach..=reach {
        for dx in -reach..=reach {
            let (x, y) = ((x0 + dx).rem_euclid(columns), y0 + dy);
            if !(0..rows).contains(&y) {
                continue;
            }
            let rect = scheme.tile_rect(TileCoord::new(level, x as u64, y as u64));
            out.push(prepare(
                gpu,
                &grey(fill_content(&rect, [Some(height); 4], height)),
                origin,
            ));
        }
    }
    out
}

/// An eye: where, and which way — a heading from north and a pitch from
/// the horizon, degrees.
#[derive(Clone, Copy)]
struct Eye {
    at: DVec3,
    forward: DVec3,
    up: DVec3,
    /// The vertical field of view, radians.
    fov_y: f64,
}

fn eye_at(lon: f64, lat: f64, height: f64, heading: f64, pitch: f64) -> Eye {
    let g = Geodetic {
        lon: lon.to_radians(),
        lat: lat.to_radians(),
        height,
    };
    let enu = enu_frame(g);
    let (h, p) = (heading.to_radians(), pitch.to_radians());
    let level = enu.x_axis * h.sin() + enu.y_axis * h.cos();
    let forward = level * p.cos() + enu.z_axis * p.sin();
    let up = (enu.z_axis - forward * enu.z_axis.dot(forward)).normalize();
    Eye {
        at: geodetic_to_ecef(g),
        forward,
        up,
        fov_y: FOV_Y,
    }
}

/// An eye `distance` metres from the Earth's centre over a place, looking
/// at the centre.
fn eye_far(lon: f64, lat: f64, distance: f64) -> Eye {
    let over = geodetic_to_ecef(Geodetic {
        lon: lon.to_radians(),
        lat: lat.to_radians(),
        height: 0.0,
    })
    .normalize();
    // The Earth filling most of the picture's height.
    let fov_y = 2.4 * (tuile_core::geo::WGS84_A / distance).atan();
    Eye {
        at: over * distance,
        forward: -over,
        up: (DVec3::Z - over * over.z).normalize(),
        fov_y,
    }
}

fn clip_from_world(eye: &Eye) -> DMat4 {
    let height = ecef_to_geodetic(eye.at).height.max(1.0);
    let near = (height * 0.25).clamp(0.5, 1.0e6);
    let far = eye.at.length() + 2.0e7;
    glam::dcamera::rh::proj::directx::perspective(
        eye.fov_y,
        f64::from(WIDTH) / f64::from(HEIGHT),
        near,
        far,
    ) * glam::dcamera::rh::view::look_at_mat4(eye.at, eye.at + eye.forward, eye.up)
}

/// Where the direction `d` from the eye falls in the picture, pixels, if
/// in front of it.
fn on_picture(eye: &Eye, d: DVec3) -> Option<(f64, f64)> {
    let c = clip_from_world(eye) * (eye.at + d * 1.0e5).extend(1.0);
    if c.w <= 0.0 {
        return None;
    }
    let (x, y) = (c.x / c.w, c.y / c.w);
    Some((
        (x * 0.5 + 0.5) * f64::from(WIDTH),
        (0.5 - y * 0.5) * f64::from(HEIGHT),
    ))
}

/// Where the ECEF point `p` falls in the picture, pixels.
fn point_on_picture(eye: &Eye, p: DVec3) -> (u32, u32) {
    let c: DVec4 = clip_from_world(eye) * p.extend(1.0);
    let (x, y) = (c.x / c.w, c.y / c.w);
    (
        ((x * 0.5 + 0.5) * f64::from(WIDTH)) as u32,
        ((0.5 - y * 0.5) * f64::from(HEIGHT)) as u32,
    )
}

struct Picture {
    rgba: image::RgbaImage,
    uniform: tuile_atmosphere::gpu::AtmosphereUniform,
}

impl Picture {
    fn px(&self, x: u32, y: u32) -> [u8; 3] {
        let p = self.rgba.get_pixel(x.min(WIDTH - 1), y.min(HEIGHT - 1));
        [p[0], p[1], p[2]]
    }

    fn luma(&self, x: u32, y: u32) -> f64 {
        let [r, g, b] = self.px(x, y).map(f64::from);
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    /// The mean luma over a box of `half` pixels about a point.
    fn luma_about(&self, x: u32, y: u32, half: u32) -> f64 {
        let mut sum = 0.0;
        let mut n = 0.0;
        for j in y.saturating_sub(half)..=(y + half).min(HEIGHT - 1) {
            for i in x.saturating_sub(half)..=(x + half).min(WIDTH - 1) {
                sum += self.luma(i, j);
                n += 1.0;
            }
        }
        sum / n
    }

    /// Pixels no channel of which reaches `floor`: black, to the eye.
    fn black(&self, rows: std::ops::Range<u32>, floor: u8) -> usize {
        let mut n = 0;
        for y in rows {
            for x in 0..WIDTH {
                if self.px(x, y).iter().all(|&c| c < floor) {
                    n += 1;
                }
            }
        }
        n
    }
}

/// One picture of `tiles` from `eye` at `instant`, through the viewer's
/// frame, with the physical atmosphere on — a renderer of its own, so that
/// its light is this instant's and no other's.
fn view_of(eye: &Eye, origin: DVec3) -> SkyView {
    SkyView {
        eye: eye.at,
        render_origin: origin,
        forward: eye.forward,
        up: eye.up,
        fov_y: eye.fov_y,
        aspect: f64::from(WIDTH) / f64::from(HEIGHT),
        height_px: HEIGHT,
        ground_height: 0.0,
    }
}

fn shoot(
    gpu: &GpuContext,
    tiles: &[PreparedTile],
    origin: DVec3,
    eye: Eye,
    instant: f64,
    name: &str,
) -> Picture {
    shoot_frame(
        gpu,
        tiles,
        origin,
        eye,
        view_of(&eye, origin).at(instant, 0.0),
        name,
    )
}

/// One picture under `frame`'s sky.
fn shoot_frame(
    gpu: &GpuContext,
    tiles: &[PreparedTile],
    origin: DVec3,
    eye: Eye,
    frame: tuile_wgpu::SkyFrame,
    name: &str,
) -> Picture {
    shoot_stated(gpu, tiles, origin, eye, frame, BakedFilter::default(), name)
}

/// [`shoot_frame`], a surface whose colour carries its light filtered as
/// `stated` says.
fn shoot_stated(
    gpu: &GpuContext,
    tiles: &[PreparedTile],
    origin: DVec3,
    eye: Eye,
    frame: tuile_wgpu::SkyFrame,
    stated: BakedFilter,
    name: &str,
) -> Picture {
    let mut renderer = TileRenderer::new(gpu, FORMAT);
    renderer.set_baked_filter(stated);
    let view = view_for(&eye, origin, &frame);
    let rgba = draw(gpu, &mut renderer, tiles, &view, Some(&frame), name);
    Picture {
        rgba,
        uniform: renderer.sky_uniform().expect("the sky is on"),
    }
}

/// The target every picture here is drawn to.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

/// The view a host states for `eye` under `frame`'s sun: the closed-form
/// light's ambient, no closed-form haze.
fn view_for(eye: &Eye, origin: DVec3, frame: &tuile_wgpu::SkyFrame) -> ViewUniform {
    let sun = tuile_atmosphere::Sun::from_direction(frame.bodies.to_sun);
    let travel = sun.light_travel_direction().as_vec3();
    ViewUniform {
        view_proj: view_proj_from_world(clip_from_world(eye), origin),
        sun_dir: [travel.x, travel.y, travel.z, 0.0],
        params: [0.25, 0.0, 0.0, 0.0],
        atmosphere: tuile_atmosphere::AerialPerspective::new(eye.at, origin, &sun, 0.0),
    }
}

/// One frame of `tiles` drawn by `renderer` as it stands, `view` and then
/// `sky` stated first, as a host states them every frame: the physical
/// atmosphere, or none.
fn draw(
    gpu: &GpuContext,
    renderer: &mut TileRenderer,
    tiles: &[PreparedTile],
    view: &ViewUniform,
    sky: Option<&tuile_wgpu::SkyFrame>,
    name: &str,
) -> image::RgbaImage {
    renderer.set_view(&gpu.queue, view);
    renderer.set_sky(gpu, sky);
    let targets = FrameTargets::new(gpu, FORMAT, (WIDTH, HEIGHT));
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("sky test"),
        size: wgpu::Extent3d {
            width: WIDTH,
            height: HEIGHT,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let mut readback = Readback::default();
    draw_to_texture(
        FrameOnTexture {
            gpu,
            texture: &texture,
            targets: &targets,
            clear: wgpu::Color::BLACK,
            capture: Some(&mut readback),
        },
        |pass| {
            renderer.paint(
                pass,
                std::iter::empty(),
                tiles.iter(),
                std::iter::empty(),
                None,
                false,
            )
        },
        tuile_wgpu::NOTHING_OVER,
        NOTHING_AFTER,
    );
    let pixels = readback.take(gpu, (WIDTH, HEIGHT)).expect("read back");
    let rgba = image::RgbaImage::from_raw(WIDTH, HEIGHT, pixels).expect("image");
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-renders");
    std::fs::create_dir_all(&dir).expect("renders dir");
    let path = dir.join(format!("sky-{name}.png"));
    rgba.save(&path).expect("save");
    eprintln!("{}", path.display());
    rgba
}

/// The Pic du Midi, 2 877 m, looking west over the Pyrenees, a few degrees
/// down: the horizon a third of the way down the picture.
fn pic_du_midi(gpu: &GpuContext) -> (Vec<PreparedTile>, DVec3, Eye) {
    let eye = eye_at(PIC_LON, PIC_LAT, 2_877.0, 270.0, -4.0);
    let origin = eye.at;
    let mut tiles = globe(gpu, origin, 2);
    tiles.extend(ground_around(gpu, origin, PIC_LON, PIC_LAT, 9, 3, 600.0));
    (tiles, origin, eye)
}

/// The sun's direction the frame was lit by is the ephemeris's at the
/// instant, to what an f32 holds of it: the light is the frame's own.
fn assert_sun_is_the_ephemeris(picture: &Picture, instant: f64) {
    let s = picture.uniform.sun;
    let drawn = DVec3::new(f64::from(s[0]), f64::from(s[1]), f64::from(s[2]));
    let ephemeris = tuile_atmosphere::Sun::at_unix_seconds(instant).direction_ecef;
    let off = drawn.angle_between(ephemeris);
    assert!(
        off <= 1e-5,
        "the sun drawn is {:.3}° from the ephemeris's",
        off.to_degrees()
    );
}

#[test]
fn noon_sunset_and_night_over_the_pyrenees_keep_the_ground_and_the_sky() {
    let Some(gpu) = gpu() else { return };
    let (tiles, origin, eye) = pic_du_midi(&gpu);
    // Midsummer 2026: noon, the sun on the horizon, and an hour and a half
    // after it.
    let noon = utc(2026, 6, 21, 11, 50);
    let sunset = sunset_at_the_pic(utc(2026, 6, 21, 12, 0));
    let night = sunset + 5_400.0;
    let ground_row = HEIGHT * 3 / 4;
    let sky_row = HEIGHT / 8;
    let mut lumas = Vec::new();
    for (name, instant) in [("noon", noon), ("sunset", sunset), ("night", night)] {
        let p = shoot(&gpu, &tiles, origin, eye, instant, &format!("pic-{name}"));
        assert_sun_is_the_ephemeris(&p, instant);
        let ground = p.luma_about(WIDTH / 2, ground_row, 20);
        let sky = p.luma_about(WIDTH / 2, sky_row, 20);
        eprintln!("{name}: ground {ground:.1}, sky {sky:.1}");
        assert_eq!(
            p.black(HEIGHT / 2..HEIGHT, 3),
            0,
            "{name}: black ground under the horizon"
        );
        assert_eq!(
            p.black(0..HEIGHT / 4, 2),
            0,
            "{name}: black sky over the horizon"
        );
        lumas.push((ground, sky, p));
    }
    let (noon_ground, noon_sky, noon_p) = &lumas[0];
    let (_, sunset_sky, _) = &lumas[1];
    let (night_ground, night_sky, _) = &lumas[2];
    // Noon's sky is blue; the night's darker than noon's, ground and sky.
    let [r, _, b] = noon_p.px(WIDTH / 2, sky_row);
    assert!(b > r, "noon's sky is blue: {r} red, {b} blue");
    assert!(
        night_ground < noon_ground,
        "night ground {night_ground} under noon's {noon_ground}"
    );
    assert!(night_sky < sunset_sky && night_sky < noon_sky);
}

/// The sun on the horizon, seen from the Pic du Midi looking at it: its
/// disc is where the ephemeris puts it, the brightest thing in the
/// picture, and the sky about it warm.
#[test]
fn the_setting_sun_is_drawn_where_the_ephemeris_puts_it() {
    let Some(gpu) = gpu() else { return };
    let (tiles, origin, _) = pic_du_midi(&gpu);
    // A quarter of an hour before sunset: the disc two degrees up.
    let instant = sunset_at_the_pic(utc(2026, 6, 21, 12, 0)) - 900.0;
    let at = Geodetic {
        lon: PIC_LON.to_radians(),
        lat: PIC_LAT.to_radians(),
        height: 2_877.0,
    };
    let seen = tuile_atmosphere::Sun::seen_from(instant, at).expect("the sun");
    let eye = eye_at(
        PIC_LON,
        PIC_LAT,
        2_877.0,
        seen.azimuth_deg,
        seen.elevation_deg - 2.0,
    );
    let p = shoot(&gpu, &tiles, origin, eye, instant, "pic-sun-low");
    let (x, y) = on_picture(&eye, seen.direction_ecef).expect("the sun is in front");
    let (x, y) = (x as u32, y as u32);
    let [r, g, b] = p.px(x, y);
    eprintln!(
        "the sun at ({x}, {y}): {r} {g} {b}, elevation {:.2}°",
        seen.elevation_deg
    );
    assert!(
        r >= 250,
        "the sun's disc is bright where the ephemeris puts it: {r} {g} {b}"
    );
    assert!(r >= b, "a low sun is not blue: {r} {g} {b}");
    // Ten degrees to its side, the sky is far dimmer than the disc.
    let side = p.luma(x.saturating_sub(WIDTH / 5), y);
    assert!(
        side < p.luma(x, y) * 0.9,
        "the disc stands out of the sky: {side}"
    );
}

/// A sunset from the Pic du Midi on the given day, from the ephemeris: the
/// sun's centre at 0.833° under the horizon.
fn sunset_at_the_pic(after: f64) -> f64 {
    tuile_atmosphere::Sun::next_sunset(
        after,
        Geodetic {
            lon: PIC_LON.to_radians(),
            lat: PIC_LAT.to_radians(),
            height: 0.0,
        },
    )
    .expect("the sun sets over the Pyrenees in June")
}

/// One instant, one view from far away: France in the afternoon, Australia
/// at night — each lit by the sun where it is, not by the camera's — and
/// the night side never black.
#[test]
fn france_is_lit_while_australia_is_dark_in_one_frame() {
    let Some(gpu) = gpu() else { return };
    let instant = utc(2026, 6, 21, 14, 0);
    // Over the Arabian Sea, from beyond the Moon's distance: a whole
    // hemisphere at once, France on one side and Perth on the other.
    let eye = eye_far(60.0, 8.0, 6.0e8);
    let origin = DVec3::ZERO;
    let tiles = globe(&gpu, origin, 3);
    // Narrow enough to hold the Earth: the field is the picture's.
    let p = shoot(&gpu, &tiles, origin, eye, instant, "france-australia");
    let place = |lon: f64, lat: f64| {
        geodetic_to_ecef(Geodetic {
            lon: lon.to_radians(),
            lat: lat.to_radians(),
            height: 0.0,
        })
    };
    let france = point_on_picture(&eye, place(2.35, 46.0));
    let perth = point_on_picture(&eye, place(115.9, -31.9));
    let lit = p.luma(france.0, france.1);
    let dark = p.luma(perth.0, perth.1);
    eprintln!("France {france:?}: {lit:.1}; Perth {perth:?}: {dark:.1}");
    assert!(
        lit > 3.0 * dark.max(1.0),
        "France lit ({lit}) and Perth dark ({dark})"
    );
    assert!(
        p.px(perth.0, perth.1).iter().any(|&c| c >= 2),
        "the night side is dark, never black"
    );
}

#[test]
fn svalbard_has_the_midnight_sun_in_june_and_the_polar_night_in_december() {
    let Some(gpu) = gpu() else { return };
    let (lon, lat) = (15.6, 78.2);
    let eye = eye_at(lon, lat, 2_000.0, 0.0, -8.0);
    let origin = eye.at;
    let mut tiles = globe(&gpu, origin, 2);
    tiles.extend(ground_around(&gpu, origin, lon, lat, 8, 2, 0.0));
    // Local midnight: the sun at its lowest, due north.
    let june = utc(2026, 6, 21, 23, 0);
    let december = utc(2026, 12, 21, 23, 0);
    let at = Geodetic {
        lon: lon.to_radians(),
        lat: lat.to_radians(),
        height: 0.0,
    };
    let up_in_june = tuile_atmosphere::Sun::seen_from(june, at)
        .unwrap()
        .elevation_deg;
    assert!(up_in_june > 5.0, "the midnight sun: {up_in_june}°");
    let summer = shoot(&gpu, &tiles, origin, eye, june, "svalbard-june-midnight");
    let winter = shoot(
        &gpu,
        &tiles,
        origin,
        eye,
        december,
        "svalbard-december-midnight",
    );
    let row = HEIGHT * 3 / 4;
    let (s, w) = (
        summer.luma_about(WIDTH / 2, row, 20),
        winter.luma_about(WIDTH / 2, row, 20),
    );
    eprintln!("Svalbard at midnight: June {s:.1}, December {w:.1}");
    // The camera exposes for the night it is in — a polar night is shown
    // dark, not black — so the two differ by less than the light does.
    assert!(
        s > 1.4 * w,
        "lit at midnight in June ({s}), dark in December ({w})"
    );
    let sun_up = |p: &Picture| {
        let s = p.uniform.sun;
        let up = p.uniform.up;
        s[0] * up[0] + s[1] * up[1] + s[2] * up[2]
    };
    assert!(sun_up(&summer) > 0.0 && sun_up(&winter) < 0.0);
    assert_eq!(
        winter.black(HEIGHT / 2..HEIGHT, 2),
        0,
        "the polar night keeps its ground"
    );
}

/// The camera's own sky follows where it is: at one instant, a blue sky
/// over France and a dark one over Australia.
#[test]
fn the_cameras_sky_is_its_own_places() {
    let Some(gpu) = gpu() else { return };
    let instant = utc(2026, 6, 21, 12, 0);
    let mut seen = Vec::new();
    for (name, lon, lat) in [("france", 2.35, 46.0), ("australia", 133.0, -25.0)] {
        let eye = eye_at(lon, lat, 1_500.0, 90.0, 5.0);
        let origin = eye.at;
        let mut tiles = globe(&gpu, origin, 2);
        tiles.extend(ground_around(&gpu, origin, lon, lat, 9, 2, 0.0));
        let p = shoot(
            &gpu,
            &tiles,
            origin,
            eye,
            instant,
            &format!("own-sky-{name}"),
        );
        assert_eq!(p.black(0..HEIGHT, 2), 0, "{name}: black in the picture");
        seen.push((
            p.luma_about(WIDTH / 2, HEIGHT / 8, 20),
            p.px(WIDTH / 2, HEIGHT / 8),
        ));
    }
    let (day, [r, _, b]) = seen[0];
    let (night, _) = seen[1];
    eprintln!("the sky over France {day:.1}, over Australia {night:.1}");
    assert!(b > r, "a blue sky by day");
    assert!(day > 4.0 * night, "day {day}, night {night}");
}

/// From 106 m, looking at the horizon by day: sky over it, not black.
#[test]
fn a_low_view_shows_sky_over_the_horizon() {
    let Some(gpu) = gpu() else { return };
    let (lon, lat) = (1.44, 43.6);
    let eye = eye_at(lon, lat, 106.0, 200.0, 0.0);
    let origin = eye.at;
    let mut tiles = globe(&gpu, origin, 2);
    tiles.extend(ground_around(&gpu, origin, lon, lat, 11, 3, 0.0));
    let p = shoot(
        &gpu,
        &tiles,
        origin,
        eye,
        utc(2026, 6, 21, 10, 0),
        "low-106m",
    );
    assert_eq!(p.black(0..HEIGHT / 2, 8), 0, "black over the horizon");
    let [r, _, b] = p.px(WIDTH / 2, HEIGHT / 10);
    assert!(b > r, "the sky is blue: {r} red, {b} blue");
}

/// However the instant runs — a real second a frame or a thousand times
/// faster — the light is worked out every frame, and every frame's sun is
/// the clock's at that frame: no step to wait for, no interval.
#[test]
#[ignore = "slow: gpu: the light follows the clock, ~64 s in debug"]
fn the_light_is_worked_out_every_frame_and_follows_the_clock() {
    let Some(gpu) = gpu() else { return };
    let eye = eye_at(PIC_LON, PIC_LAT, 2_877.0, 270.0, -4.0);
    let origin = eye.at;
    let view = view_of(&eye, origin);
    let start = utc(2026, 6, 21, 18, 0);
    for rate in [1.0, 1000.0] {
        let mut renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
        for f in 0..240 {
            let wall = f64::from(f) / 240.0;
            let instant = start + wall * rate;
            renderer.set_sky(&gpu, Some(&view.at(instant, wall)));
            let s = renderer.sky_uniform().expect("on").sun;
            let drawn = DVec3::new(f64::from(s[0]), f64::from(s[1]), f64::from(s[2]));
            let ephemeris = tuile_atmosphere::Sun::at_unix_seconds(instant).direction_ecef;
            assert!(
                drawn.angle_between(ephemeris) < 1e-5,
                "rate {rate}, frame {f}: the sun drawn is not the clock's"
            );
        }
        assert_eq!(renderer.sky_updates(), (240, 240), "rate {rate}");
    }
}

/// A host setting its clock forward a quarter of an hour is answered at
/// once, not an interval later.
#[test]
fn a_jump_of_the_clock_is_lit_at_once() {
    let Some(gpu) = gpu() else { return };
    let eye = eye_at(PIC_LON, PIC_LAT, 2_877.0, 270.0, -4.0);
    let view = view_of(&eye, eye.at);
    let start = utc(2026, 6, 21, 18, 0);
    let mut renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    renderer.set_sky(&gpu, Some(&view.at(start, 0.0)));
    renderer.set_sky(&gpu, Some(&view.at(start + 900.0, 1.0 / 60.0)));
    assert_eq!(renderer.sky_updates().0, 2, "the jump was lit at once");
    let s = renderer.sky_uniform().expect("on").sun;
    let drawn = DVec3::new(f64::from(s[0]), f64::from(s[1]), f64::from(s[2]));
    let ephemeris = tuile_atmosphere::Sun::at_unix_seconds(start + 900.0).direction_ecef;
    assert!(drawn.angle_between(ephemeris) < 1e-4);
}

/// A world of its own: a twenty-minute day. Its sun goes round once in
/// twenty minutes of the clock, and a place on its equator has noon, then a
/// night half a day later — the same per-point light, another sun.
#[test]
fn a_fictional_day_turns_its_sun_and_lights_its_ground() {
    let Some(gpu) = gpu() else { return };
    let lights = tuile_wgpu::Lights::orbit(1200.0);
    // At the clock's zero the sun is over the prime meridian; a quarter of
    // a day later, a quarter of a turn west.
    let at = |t: f64| lights.at(t, DVec3::X).to_sun;
    assert!(at(0.0).angle_between(DVec3::X) < 1e-9);
    assert!(at(300.0).angle_between(DVec3::NEG_Y) < 1e-9);
    assert!(at(1200.0).angle_between(DVec3::X) < 1e-9);
    let eye = eye_at(0.0, 0.0, 2_000.0, 90.0, -6.0);
    let origin = eye.at;
    let mut tiles = globe(&gpu, origin, 2);
    tiles.extend(ground_around(&gpu, origin, 0.0, 0.0, 9, 2, 0.0));
    let mut ground = Vec::new();
    for (name, t) in [("noon", 0.0), ("midnight", 600.0)] {
        let atmosphere = tuile_wgpu::Atmosphere::new(
            tuile_wgpu::AtmosphereConfig::default()
                .enabled(true)
                .with_lights(lights)
                .with_clock(tuile_atmosphere::ClockSettings {
                    start: tuile_atmosphere::Start::At(t),
                    offset: 0.0,
                    rate: 0.0,
                }),
            0.0,
            eye.at,
        );
        let frame = atmosphere.frame(view_of(&eye, origin), 0.0);
        let p = shoot_frame(&gpu, &tiles, origin, eye, frame, &format!("orbit-{name}"));
        assert_eq!(p.black(HEIGHT / 2..HEIGHT, 2), 0, "{name}: black ground");
        ground.push(p.luma_about(WIDTH / 2, HEIGHT * 3 / 4, 20));
    }
    eprintln!(
        "a twenty-minute day: noon {:.1}, midnight {:.1}",
        ground[0], ground[1]
    );
    assert!(ground[0] > 1.4 * ground[1]);
}

/// The same configuration and the same clock give the same sky, to the
/// bit: no clock is read but the one handed in.
#[test]
#[ignore = "slow: gpu: the same clock, the same sky, ~41 s in debug"]
fn the_same_clock_gives_the_same_sky() {
    let Some(gpu) = gpu() else { return };
    let eye = eye_at(PIC_LON, PIC_LAT, 2_877.0, 270.0, -4.0);
    let view = view_of(&eye, eye.at);
    let run = || {
        let mut renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
        let start = utc(2026, 6, 21, 19, 0);
        for f in 0..120 {
            let wall = f64::from(f) / 60.0;
            renderer.set_sky(&gpu, Some(&view.at(start + wall * 120.0, wall)));
        }
        let light = renderer.read_sky_light(&gpu).expect("on");
        (renderer.sky_updates(), light.uniform, light.exposure)
    };
    assert_eq!(run(), run());
}

/// A host's own directions: a sun fixed low in the west lights the slopes
/// that face it and leaves the rest dark, whatever the clock.
#[test]
fn a_fixed_sun_is_where_the_host_puts_it() {
    let Some(gpu) = gpu() else { return };
    let eye = eye_at(PIC_LON, PIC_LAT, 2_877.0, 270.0, -4.0);
    let enu = enu_frame(Geodetic {
        lon: PIC_LON.to_radians(),
        lat: PIC_LAT.to_radians(),
        height: 0.0,
    });
    let to_sun = (-enu.x_axis * 0.99 + enu.z_axis * 0.1).normalize();
    let lights = tuile_wgpu::Lights::fixed(to_sun, None);
    let bodies = lights.at(0.0, eye.at);
    assert!(bodies.to_sun.angle_between(to_sun) < 1e-12);
    assert_eq!(
        lights.at(1.0e9, eye.at),
        bodies,
        "the clock does not move it"
    );
    let origin = eye.at;
    let (tiles, _, _) = pic_du_midi(&gpu);
    let frame = tuile_wgpu::SkyFrame {
        bodies,
        view: view_of(&eye, origin),
        wall: 0.0,
    };
    let p = shoot_frame(&gpu, &tiles, origin, eye, frame, "fixed-golden-hour");
    assert_sun_is_the_ephemeris_of(&p, to_sun);
    assert_eq!(p.black(HEIGHT / 2..HEIGHT, 3), 0, "black ground");
}

fn assert_sun_is_the_ephemeris_of(picture: &Picture, to_sun: DVec3) {
    let s = picture.uniform.sun;
    let drawn = DVec3::new(f64::from(s[0]), f64::from(s[1]), f64::from(s[2]));
    assert!(drawn.angle_between(to_sun) < 1e-5);
}

/// What the physical atmosphere costs a frame, on this machine's GPU: the
/// same scene at 1920×1080 (MSAA 4×) without it and with it, the mean of
/// 60 frames each, waited for. A measurement, not an assertion: run it with
/// `cargo test -p tuile-wgpu --test integration -- --ignored --nocapture sky::frame_time`.
#[test]
#[ignore]
fn frame_time_with_and_without_the_atmosphere() {
    let Some(gpu) = gpu() else { return };
    let (w, h) = (1920u32, 1080u32);
    for (name, eye) in [
        (
            "pic du midi",
            eye_at(PIC_LON, PIC_LAT, 2_877.0, 270.0, -4.0),
        ),
        ("orbit", eye_far(10.0, 40.0, 2.0e7)),
    ] {
        let origin = eye.at;
        let mut tiles = globe(&gpu, origin, 4);
        tiles.extend(ground_around(&gpu, origin, PIC_LON, PIC_LAT, 9, 6, 600.0));
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let targets = FrameTargets::new(&gpu, format, (w, h));
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let instant = utc(2026, 6, 21, 19, 30);
        let fewer = tuile_atmosphere::SkyLook {
            march_steps: [6, 12],
            ..Default::default()
        };
        for (sky, look, label) in [
            (false, None, "without"),
            (true, None, "with the atmosphere"),
            (true, Some(fewer), "with the atmosphere, half the march"),
        ] {
            let mut renderer = TileRenderer::new(&gpu, format);
            if let Some(look) = look {
                renderer.set_air(Default::default(), look);
            }
            let sun = tuile_atmosphere::Sun::at_unix_seconds(instant);
            let t = sun.light_travel_direction().as_vec3();
            let clip =
                glam::dcamera::rh::proj::directx::perspective(
                    eye.fov_y,
                    f64::from(w) / f64::from(h),
                    (ecef_to_geodetic(eye.at).height * 0.25).clamp(0.5, 1.0e6),
                    eye.at.length() + 2.0e7,
                ) * glam::dcamera::rh::view::look_at_mat4(eye.at, eye.at + eye.forward, eye.up);
            renderer.set_view(
                &gpu.queue,
                &ViewUniform {
                    view_proj: view_proj_from_world(clip, origin),
                    sun_dir: [t.x, t.y, t.z, 0.0],
                    params: [0.25, 0.0, 0.0, 0.0],
                    atmosphere: tuile_atmosphere::AerialPerspective::new(eye.at, origin, &sun, 1.0),
                },
            );
            let mut view = view_of(&eye, origin);
            view.aspect = f64::from(w) / f64::from(h);
            view.height_px = h;
            let frame = |renderer: &mut TileRenderer, f: u32| {
                if sky {
                    renderer.set_sky(&gpu, Some(&view.at(instant, f64::from(f) / 60.0)));
                }
                draw_to_texture(
                    FrameOnTexture {
                        gpu: &gpu,
                        texture: &texture,
                        targets: &targets,
                        clear: wgpu::Color::BLACK,
                        capture: None,
                    },
                    |pass| {
                        renderer.paint(
                            pass,
                            std::iter::empty(),
                            tiles.iter(),
                            std::iter::empty(),
                            None,
                            false,
                        )
                    },
                    tuile_wgpu::NOTHING_OVER,
                    NOTHING_AFTER,
                );
                gpu.device
                    .poll(wgpu::PollType::wait_indefinitely())
                    .expect("poll");
            };
            for f in 0..10 {
                frame(&mut renderer, f);
            }
            let began = web_time::Instant::now();
            for f in 10..70 {
                frame(&mut renderer, f);
            }
            let ms = began.elapsed().as_secs_f64() * 1000.0 / 60.0;
            eprintln!("{name}: {label} {ms:.2} ms a frame");
        }
        // The light worked out again: the CPU's share, once.
        let mut renderer = TileRenderer::new(&gpu, format);
        let view = view_of(&eye, origin);
        let began = web_time::Instant::now();
        renderer.set_sky(&gpu, Some(&view.at(instant, 0.0)));
        eprintln!(
            "{name}: a light and its sky-view worked out: {:.1} ms (CPU, and the submit)",
            began.elapsed().as_secs_f64() * 1000.0
        );
    }
}

/// A star behind a mountainside is not drawn through it. The stars are
/// always in the sky; the terrain, drawn over it, hides them. One night,
/// a slope rising north of the Pic to 9 km, and the stars turned two ways:
/// over the slope nothing changes, and where the slope is taken away the
/// stars that were behind it show.
#[test]
fn the_terrain_hides_the_stars_behind_it() {
    let Some(gpu) = gpu() else { return };
    let instant = utc(2026, 6, 22, 0, 0);
    let eye = eye_at(PIC_LON, PIC_LAT, 2_877.0, 0.0, 12.0);
    let origin = eye.at;
    let scheme = GeographicTilingScheme::default();
    let level = 11u32;
    let x0 = ((PIC_LON + 180.0) / 360.0 * f64::from(2u32 << level)).floor() as u64;
    // TMS rows: 0 at the south pole.
    let y0 = ((PIC_LAT + 90.0) / 180.0 * f64::from(1u32 << level)).floor() as u64;
    let here = scheme.tile_rect(TileCoord::new(level, x0, y0));
    let north = scheme.tile_rect(TileCoord::new(level, x0, y0 + 1));
    // [sw, se, nw, ne]: from under the eye to 9 km at the far edge.
    let (low, high) = (2_800.0, 9_000.0);
    let slope = vec![
        prepare(
            &gpu,
            &grey(fill_content(&here, [Some(low); 4], low)),
            origin,
        ),
        prepare(
            &gpu,
            &grey(fill_content(
                &north,
                [Some(low), Some(low), Some(high), Some(high)],
                low,
            )),
            origin,
        ),
    ];
    // Where the slope surely is: its inner part, over the horizon by a
    // degree at least — so that what hides a star there is the terrain,
    // not the planet.
    let up = enu_frame(ecef_to_geodetic(eye.at)).z_axis;
    let mut core = std::collections::BTreeSet::new();
    for j in 0..=40 {
        for i in 0..=40 {
            let (u, v) = (
                0.2 + 0.6 * f64::from(i) / 40.0,
                0.3 + 0.6 * f64::from(j) / 40.0,
            );
            let p = geodetic_to_ecef(Geodetic {
                lon: north.west + (north.east - north.west) * u,
                lat: north.south + (north.north - north.south) * v,
                height: low + (high - low) * v,
            });
            if (p - eye.at).normalize().dot(up) < 1f64.to_radians().sin() {
                continue;
            }
            let (x, y) = point_on_picture(&eye, p);
            if x < WIDTH && y < HEIGHT {
                core.insert((x, y));
            }
        }
    }
    assert!(
        core.len() > 200,
        "the slope's core is {} pixels",
        core.len()
    );
    let to_sun = tuile_atmosphere::Sun::at_unix_seconds(instant).direction_ecef;
    let frame = |turn: f64| {
        let mut bodies = tuile_wgpu::Bodies::fixed(to_sun, None);
        bodies.stars = tuile_atmosphere::stars::j2000_to_ecef(instant + turn);
        tuile_wgpu::SkyFrame {
            bodies,
            view: view_of(&eye, origin),
            wall: 0.0,
        }
    };
    let differ = |a: &Picture, b: &Picture| -> Vec<(u32, u32)> {
        core.iter()
            .copied()
            .filter(|&(x, y)| a.px(x, y) != b.px(x, y))
            .collect()
    };
    let a = shoot_frame(&gpu, &slope, origin, eye, frame(0.0), "stars-slope-a");
    let b = shoot_frame(&gpu, &slope, origin, eye, frame(7_200.0), "stars-slope-b");
    let c = shoot_frame(&gpu, &[], origin, eye, frame(0.0), "stars-open-a");
    let d = shoot_frame(&gpu, &[], origin, eye, frame(7_200.0), "stars-open-b");
    let open = differ(&c, &d);
    assert!(
        open.len() > 5,
        "without the slope, the stars turned show where it stood: {} pixels",
        open.len()
    );
    let through = differ(&a, &b);
    assert!(
        through.is_empty(),
        "{} pixels of the slope show the stars behind it: {:?}",
        through.len(),
        &through[..through.len().min(8)]
    );
}

/// A photogrammetry dataset's paving: its texel, sRGB.
const PAVING: [u8; 3] = [150, 120, 100];

fn srgb_to_linear(v: u8) -> f32 {
    let c = f32::from(v) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_luminance(p: [u8; 3]) -> f64 {
    let l = p.map(|v| f64::from(srgb_to_linear(v)));
    0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2]
}

/// Null island under a surface whose material carries its light
/// (`KHR_materials_unlit`), its texel [`PAVING`], seen from 30 m straight
/// down with the sun `elevation` degrees up due south, the dataset stating
/// `stated`: the middle pixel.
fn baked_paving(gpu: &GpuContext, elevation: f64, stated: BakedFilter, name: &str) -> [u8; 3] {
    baked_paving_under(
        gpu,
        elevation,
        (stated, tuile_atmosphere::SkyLook::default()),
        name,
    )
}

/// [`baked_paving`], under a stated look.
fn baked_paving_under(
    gpu: &GpuContext,
    elevation: f64,
    (stated, look): (BakedFilter, tuile_atmosphere::SkyLook),
    name: &str,
) -> [u8; 3] {
    let eye = eye_at(0.0, 0.0, 30.0, 0.0, -89.9);
    let origin = eye.at;
    let paving = PAVING.map(srgb_to_linear);
    // Only the paving: a globe under it would be a second surface in its
    // plane.
    let mut tiles = Vec::new();
    let scheme = GeographicTilingScheme::default();
    // The four tiles of level 14 meeting at null island.
    for (x, y) in [
        (16_383_u64, 8_191_u64),
        (16_384, 8_191),
        (16_383, 8_192),
        (16_384, 8_192),
    ] {
        let rect = scheme.tile_rect(TileCoord::new(14, x, y));
        let mut content = grey(fill_content(&rect, [Some(0.0); 4], 0.0));
        for mesh in &mut content.meshes {
            mesh.material.base_color_factor = [paving[0], paving[1], paving[2], 1.0];
            mesh.material.unlit = true;
        }
        tiles.push(prepare(gpu, &content, origin));
    }
    // Up is +X at null island, north +Z: the sun due south, `elevation` up.
    let e = elevation.to_radians();
    let to_sun = DVec3::new(e.sin(), 0.0, -e.cos());
    let frame = tuile_wgpu::SkyFrame {
        bodies: tuile_wgpu::Bodies::fixed(to_sun, None),
        view: view_of(&eye, origin),
        wall: 0.0,
    };
    let mut renderer = TileRenderer::new(gpu, FORMAT);
    renderer.set_baked_filter(stated);
    renderer.set_air(Default::default(), look);
    let view = view_for(&eye, origin, &frame);
    let rgba = draw(gpu, &mut renderer, &tiles, &view, Some(&frame), name);
    rgba.get_pixel(WIDTH / 2, HEIGHT / 2).0[..3]
        .try_into()
        .expect("three channels")
}

/// **The viewer shows a surface whose colour carries its light as the film
/// does** (`tuile_atmosphere::baked`, one law, one shader): under the
/// reference light — a clear day, the sun 45° up — its texel as itself,
/// within the film's own tolerance (a few code values, never brighter);
/// darker with the sun low; and a stated brightness honoured. Lit again as
/// a reflectance it was lit twice: pale stone clipped to white.
#[test]
fn a_surface_carrying_its_light_is_its_photograph_under_the_reference_light() {
    let Some(gpu) = gpu() else { return };
    let shown = baked_paving(&gpu, 45.0, BakedFilter::default(), "baked-reference");
    for c in 0..3 {
        assert!(
            shown[c] <= PAVING[c] + 3,
            "channel {c}: shown {shown:?}, brighter than its texel {PAVING:?}"
        );
        assert!(
            shown[c] + 8 >= PAVING[c],
            "channel {c}: shown {shown:?}, far darker than its texel {PAVING:?}"
        );
    }
    let low = baked_paving(&gpu, 5.0, BakedFilter::default(), "baked-low-sun");
    assert!(
        linear_luminance(low) < linear_luminance(shown),
        "the sun 5° up: {low:?}, not darker than at 45°: {shown:?}"
    );
    let stated = BakedFilter {
        brightness: Some(0.5),
        contrast: Some(1.0),
        pivot: None,
    };
    let half = baked_paving(&gpu, 45.0, stated, "baked-stated");
    let want = 0.5 * linear_luminance(PAVING);
    let got = linear_luminance(half);
    assert!(
        (got / want - 1.0).abs() < 0.04,
        "a stated brightness of a half: {half:?}, luminance {got} against {want}"
    );
}

/// **A compensation opens the whole shot, a photographed ground with it**:
/// a stop down, the ground that carries its light is half as bright. A stop
/// of the look's own exposure leaves it as it was, its brightness being set
/// against that exposure.
#[test]
fn a_compensation_moves_the_photographed_ground_an_exposure_does_not() {
    let Some(gpu) = gpu() else { return };
    let look = tuile_atmosphere::SkyLook::default();
    let shown = |look, name: &str| {
        let stated = BakedFilter::default();
        linear_luminance(baked_paving_under(&gpu, 45.0, (stated, look), name))
    };
    let as_metered = shown(look, "compensation-none");
    let compensated = shown(
        tuile_atmosphere::SkyLook {
            compensation_ev: -1.0,
            ..look
        },
        "compensation-down",
    );
    let exposed = shown(
        tuile_atmosphere::SkyLook {
            exposure_ev: look.exposure_ev - 1.0,
            ..look
        },
        "exposure-down",
    );
    let ratio = compensated / as_metered;
    assert!((0.47..0.53).contains(&ratio), "{ratio} a stop down");
    let ratio = exposed / as_metered;
    assert!((0.97..1.03).contains(&ratio), "{ratio} by the exposure");
}

/// **Whether there is a physical atmosphere is stated frame by frame.** One
/// renderer, its atmosphere set, cleared and set again: each frame's ground
/// is the ground a renderer only ever in that state draws, from the next
/// frame on, both ways. At night, with the closed-form light's ambient at
/// 1, so that the two states differ: without the air the ground is then its
/// own grey (`GROUND`, about 79 in the target), and the air's night leaves
/// it far darker.
#[test]
fn an_atmosphere_set_cleared_and_set_again_takes_effect_at_the_next_frame() {
    let Some(gpu) = gpu() else { return };
    let (tiles, origin, eye) = pic_du_midi(&gpu);
    let night = sunset_at_the_pic(utc(2026, 6, 21, 12, 0)) + 5_400.0;
    let frame = view_of(&eye, origin).at(night, 0.0);
    let mut view = view_for(&eye, origin, &frame);
    view.params[0] = 1.0;
    let ground = |rgba: image::RgbaImage| {
        Picture {
            rgba,
            uniform: bytemuck::Zeroable::zeroed(),
        }
        .luma_about(WIDTH / 2, HEIGHT * 3 / 4, 20)
    };
    let only = |sky: Option<&tuile_wgpu::SkyFrame>, name: &str| {
        let mut renderer = TileRenderer::new(&gpu, FORMAT);
        ground(draw(&gpu, &mut renderer, &tiles, &view, sky, name))
    };
    let with_air = only(Some(&frame), "air-only-set");
    let without = only(None, "air-only-cleared");
    eprintln!("ground with the air {with_air:.2}, without {without:.2}");
    assert!(
        (with_air - without).abs() > 10.0,
        "the air changes nothing to see: {with_air:.2} and {without:.2}"
    );
    let mut renderer = TileRenderer::new(&gpu, FORMAT);
    for (i, sky) in [Some(&frame), None, Some(&frame)].into_iter().enumerate() {
        let name = format!("air-stated-{i}");
        let seen = ground(draw(&gpu, &mut renderer, &tiles, &view, sky, &name));
        let wanted = if sky.is_some() { with_air } else { without };
        assert!(
            (seen - wanted).abs() <= 0.5,
            "frame {i}: ground {seen:.2}, where a renderer only in that state draws {wanted:.2}"
        );
    }
}

/// **Under a physical atmosphere, the ground's own day and night change
/// nothing**: the air's own sunset and twilight light the ground, the
/// reference. At sunset, where the stated edge is at its steepest, the
/// ground is the same whether a day and a night are stated or not. Without
/// the air, the same statement does change it: the test can see one.
#[test]
fn a_day_and_night_change_nothing_under_the_air() {
    let Some(gpu) = gpu() else { return };
    let (tiles, origin, eye) = pic_du_midi(&gpu);
    let sunset = sunset_at_the_pic(utc(2026, 6, 21, 12, 0));
    let frame = view_of(&eye, origin).at(sunset, 0.0);
    let view = view_for(&eye, origin, &frame);
    let stated = view.with_day_night(Some(DayNight::new(1.5, 0.2)));
    let rows = [HEIGHT / 2 + 10, HEIGHT * 3 / 4, HEIGHT - 20];
    let ground = |view: &ViewUniform, sky: Option<&tuile_wgpu::SkyFrame>, name: &str| {
        let mut renderer = TileRenderer::new(&gpu, FORMAT);
        let picture = Picture {
            rgba: draw(&gpu, &mut renderer, &tiles, view, sky, name),
            uniform: bytemuck::Zeroable::zeroed(),
        };
        rows.map(|row| picture.luma_about(WIDTH / 2, row, 20))
    };
    let under_air = [
        ground(&view, Some(&frame), "day-night-unstated-air"),
        ground(&stated, Some(&frame), "day-night-stated-air"),
    ];
    for ((a, b), row) in under_air[0].iter().zip(&under_air[1]).zip(rows) {
        assert!(
            (a - b).abs() <= 0.25,
            "under the air, row {row}: {a:.2} unstated, {b:.2} stated"
        );
    }
    let airless = [
        ground(&view, None, "day-night-unstated"),
        ground(&stated, None, "day-night-stated"),
    ];
    let moved = (airless[0].iter().zip(&airless[1])).any(|(a, b)| (a - b).abs() > 2.0);
    assert!(
        moved,
        "without the air the statement changes nothing: {airless:?}"
    );
}

/// **The ground the viewer's exposure meter reads over is a value a host
/// states** (`SkyLook::metered_over`), the meter's law unchanged. Stated as
/// the ground the view already has, nothing moves; stated as a summit under
/// an eye that sees far over low ground, the meter meets other ground and
/// the frame is exposed otherwise.
#[test]
fn the_ground_the_meter_reads_over_is_a_value_a_host_states() {
    let Some(gpu) = gpu() else { return };
    let eye = eye_at(PIC_LON, PIC_LAT, 2_877.0, 270.0, -4.0);
    // The view knows the ground under the eye at sea level.
    let frame = view_of(&eye, eye.at).at(utc(2026, 6, 21, 12, 0), 0.0);
    let metered = |over: Option<f64>| {
        let mut renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
        renderer.set_air(
            tuile_atmosphere::AtmosphereParams::default(),
            tuile_atmosphere::SkyLook {
                metered_over: over,
                ..tuile_atmosphere::SkyLook::default()
            },
        );
        renderer.set_sky(&gpu, Some(&frame));
        renderer.read_sky_light(&gpu).expect("on").ev100
    };
    let under = metered(None);
    assert_eq!(metered(Some(0.0)), under, "the view's own ground, stated");
    let summit = metered(Some(2_800.0));
    eprintln!("metered over the view's ground {under:.3} EV, over 2 800 m {summit:.3} EV");
    assert!(
        (summit - under).abs() > 0.01,
        "metered over 2 800 m the frame is exposed as over the sea: {summit} against {under}"
    );
}

/// One still frame drawn by `renderer` as it stands, kept as it is from one
/// call to the next.
fn still(
    gpu: &GpuContext,
    renderer: &mut TileRenderer,
    tiles: &[PreparedTile],
    origin: DVec3,
    eye: Eye,
    instant: f64,
    name: &str,
) -> image::RgbaImage {
    let frame = view_of(&eye, origin).at(instant, 0.0);
    let view = view_for(&eye, origin, &frame);
    draw(gpu, renderer, tiles, &view, Some(&frame), name)
}

/// The stops the close Moon is taken down by.
const MOON_STOPS: f32 = -9.0;

/// The sky's data arriving under a still camera: nothing waits for it. With
/// none of it the ground is drawn as without an atmosphere; with the air
/// alone, a sky without stars and a smooth Moon; with all of it, the very
/// picture a renderer that embeds it draws — and never a black ground.
#[test]
fn the_sky_draws_before_its_data_and_takes_it_as_it_arrives() {
    use tuile_wgpu::sky_data::{load, Embedded, SkyAsset, SkyData};
    let Some(gpu) = gpu() else { return };

    // A lit ground by day, the Pyrenees' night sky, and the Moon near its
    // fifth day, close up: the three the data changes.
    let (day_tiles, day_origin, day_eye) = pic_du_midi(&gpu);
    let day = utc(2026, 6, 21, 12, 0);
    let night = utc(2026, 1, 25, 20, 0);
    let mut sky_eye = eye_at(PIC_LON, PIC_LAT, 2_877.0, 0.0, 30.0);
    sky_eye.fov_y = FOV_Y;
    let towards = Bodies::ephemeris(night, sky_eye.at)
        .moon
        .expect("a moon")
        .to_moon_ecef;
    let moon_eye = Eye {
        forward: towards,
        up: (sky_eye.at.normalize() - towards * sky_eye.at.normalize().dot(towards)).normalize(),
        fov_y: 1.0_f64.to_radians(),
        ..sky_eye
    };
    let scenes: [(&str, &[PreparedTile], DVec3, Eye, f64); 3] = [
        ("day", &day_tiles, day_origin, day_eye, day),
        ("stars", &day_tiles, day_origin, sky_eye, night),
        ("moon", &day_tiles, day_origin, moon_eye, night),
    ];

    for (scene, tiles, origin, eye, instant) in scenes {
        let name = |state: &str| format!("data-{scene}-{state}");
        // The Moon stopped down until its face is not burnt out.
        let renderer = || {
            let mut renderer = TileRenderer::new(&gpu, FORMAT);
            let mut look = tuile_atmosphere::SkyLook::default();
            if scene == "moon" {
                look.exposure_ev += MOON_STOPS;
            }
            renderer.set_air(tuile_atmosphere::AtmosphereParams::default(), look);
            renderer
        };
        let mut embedding = renderer();
        let whole = still(
            &gpu,
            &mut embedding,
            tiles,
            origin,
            eye,
            instant,
            &name("embedded"),
        );

        let data = SkyData::empty();
        let mut renderer = renderer();
        renderer.set_sky_data(data.clone());

        let none = still(
            &gpu,
            &mut renderer,
            tiles,
            origin,
            eye,
            instant,
            &name("none"),
        );
        assert!(
            renderer.sky_uniform().is_none(),
            "{scene}: an atmosphere drawn before its tables arrived"
        );
        let frame = view_of(&eye, origin).at(instant, 0.0);
        let view = view_for(&eye, origin, &frame);
        let without = draw(&gpu, &mut renderer, tiles, &view, None, &name("without"));
        assert!(none == without, "{scene}: not the picture of no atmosphere");

        pollster::block_on(load(&Embedded, &data, SkyAsset::AirTables)).expect("air");
        let air = still(
            &gpu,
            &mut renderer,
            tiles,
            origin,
            eye,
            instant,
            &name("air-only"),
        );
        let uniform = renderer.sky_uniform().expect("the air has arrived");
        assert_eq!(
            uniform.moon_body, [[0.0; 4]; 3],
            "{scene}: a surface laid on the Moon before it arrived"
        );

        pollster::block_on(load(&Embedded, &data, SkyAsset::Stars)).expect("stars");
        pollster::block_on(load(&Embedded, &data, SkyAsset::Moon)).expect("moon");
        let arrived = still(
            &gpu,
            &mut renderer,
            tiles,
            origin,
            eye,
            instant,
            &name("arrived"),
        );
        assert!(
            arrived == whole,
            "{scene}: what arrived is not drawn as what is embedded"
        );

        let black = |rgba: &image::RgbaImage, rows: std::ops::Range<u32>| {
            rows.flat_map(|y| (0..WIDTH).map(move |x| (x, y)))
                .filter(|&(x, y)| rgba.get_pixel(x, y).0[..3].iter().all(|&c| c < 2))
                .count()
        };
        match scene {
            "day" => {
                for (state, rgba) in [("none", &none), ("air only", &air), ("arrived", &arrived)] {
                    // Under the horizon: past it, without an air, is the
                    // host's clear colour, black here.
                    assert_eq!(
                        black(rgba, HEIGHT * 5 / 8..HEIGHT),
                        0,
                        "{state}: black ground"
                    );
                }
            }
            "stars" => assert!(air != arrived, "no star came with the table"),
            _ => {
                let middle = air.get_pixel(WIDTH / 2, HEIGHT / 2).0;
                assert!(
                    air != arrived && middle[..3].iter().any(|&c| c > 8),
                    "the smooth Moon: {middle:?}"
                );
            }
        }
    }
}
