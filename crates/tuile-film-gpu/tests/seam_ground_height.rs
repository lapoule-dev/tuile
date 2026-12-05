// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **A film reads the ground where the finest tile has it, across a level
//! change.**
//!
//! Where fine tiles met a coarser one, the stitch pinned each fine corner
//! on the middle of the coarse side onto that side's chord: 30 km under the
//! ground in the middle of an 11.25° side, 122 km in the middle of a 22.5°
//! one. The film's air reads the ground's height where the triangle meets
//! the pixel (`meant_ground`, resolve.wgsl), from the vertices as drawn: it
//! read the bottom of that hole, and the fine tiles along a level change
//! were veiled as through 30 to 120 km more air. A lift carried with each
//! pin made up the height, but not the place: the fine corner was still
//! drawn on the chord, and the sky showed through at the limb.
//!
//! The finest tile with a vertex at a point now decides it
//! (`tuile_core::stitch`): the fine corners stay where their source put
//! them, and the coarse side takes them. Held here as the interactive
//! path's `seam_ground_height` holds it: a block of level-5 tiles beside a
//! level-4 and a level-3 side — fans, and the ellipsoid's own dense grid —
//! against the same block beside level-5 tiles (the control), over a
//! bright ground and an ocean-dark one, sun 45° and 20°, from above and
//! from afar: every case within the frame without air, 1/255 at least,
//! plus half a level.
//!
//! Skipped when the machine has no adapter; `TUILE_REQUIRE_GPU=1` turns the
//! skip into a failure.

use glam::{DVec3, Vec4};
use tuile_atmosphere::AtmosphereParams;
use tuile_core::geo::WGS84_A;
use tuile_core::geo::{enu_frame, geodetic_to_ecef, Geodetic};
use tuile_core::seam::Footprint;
use tuile_core::source::TileId;
use tuile_film::stitching::Stitching;
use tuile_film::{BakedView, FrameCamera, Look, Mesh, TileKey};
use tuile_film_gpu::{FilmGpu, Settings, TileMesh};
use tuile_terrain::{GeographicTilingScheme, Header, TileCoord};

const WIDTH: u32 = 512;
const HEIGHT: u32 = 512;

fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let found = pollster::block_on(async {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions::default())
            .await
            .ok()?;
        adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("film seam ground height"),
                required_limits: adapter.limits(),
                ..Default::default()
            })
            .await
            .ok()
    });
    assert!(
        found.is_some() || std::env::var_os("TUILE_REQUIRE_GPU").is_none(),
        "TUILE_REQUIRE_GPU is set and no adapter was found"
    );
    found
}

fn le<T: Copy + bytemuck::Pod>(v: &[T]) -> Vec<u8> {
    bytemuck::cast_slice(v).to_vec()
}

/// A minimal ocean tile, as a terrain service serves one over open sea: a
/// fan of four triangles from a centre vertex over the tile's corners,
/// every height 0, the geodetic vertical for its normals. Its sides are
/// single edges — the chords a pin on a coarse side lies on.
fn fan(coord: TileCoord) -> Vec<u8> {
    let rect = GeographicTilingScheme::default().tile_rect(coord);
    // South-west, south-east, centre, north-east, north-west: the order the
    // triangles first name them in, as the format's index coding asks.
    let (u, v) = ([0.0, 1.0, 0.5, 1.0, 0.0], [0.0, 0.0, 0.5, 1.0, 1.0]);
    let at = |fu: f64, fv: f64| Geodetic {
        lon: rect.west + fu * (rect.east - rect.west),
        lat: rect.south + fv * (rect.north - rect.south),
        height: 0.0,
    };
    let centre = geodetic_to_ecef(at(0.5, 0.5));
    let normals: Vec<[f32; 3]> = u
        .iter()
        .zip(v)
        .map(|(fu, fv)| enu_frame(at(*fu, fv)).z_axis.as_vec3().to_array())
        .collect();
    let header = Header {
        center: centre.to_array(),
        min_height: 0.0,
        max_height: 0.0,
        bounding_sphere_center: centre.to_array(),
        bounding_sphere_radius: (rect.east - rect.west).max(rect.north - rect.south) * WGS84_A,
        horizon_occlusion: (centre / WGS84_A).to_array(),
    };
    tuile_terrain::decode::encode(
        &header,
        &u,
        &v,
        &[0.0; 5],
        &[0, 1, 2, 1, 3, 2, 3, 4, 2, 4, 0, 2],
        Some(normals.as_slice()),
        &[vec![0, 4], vec![0, 1], vec![1, 3], vec![4, 3]],
    )
}

/// A [`fan`] as a film is handed it: made ground (`tuile_terrain::to_ground`).
fn ocean_mesh(coord: TileCoord) -> Mesh {
    let quantized = tuile_terrain::decode(&fan(coord)).expect("decode");
    let rect = GeographicTilingScheme::default().tile_rect(coord);
    let content = tuile_terrain::to_ground(&quantized, &rect);
    let built = content.meshes.first().expect("a mesh");
    let flat3 = |values: &[[f32; 3]]| le(&values.iter().flatten().copied().collect::<Vec<_>>());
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
    }
}

/// A coarse tile served dense, as a terrain service serves land: the
/// ellipsoid's own grid (`tuile_terrain::Ellipsoid::tile`), lit by the
/// geodetic vertical. Its sides have a vertex wherever a level-5 tile's
/// corner falls, and more between: the finer statement at those corners is
/// the fan's, at the vertices between them the coarse tile's.
fn dense_mesh(coord: TileCoord) -> Mesh {
    let quantized = tuile_terrain::decode(&tuile_terrain::Ellipsoid::tile(coord)).expect("decode");
    let rect = GeographicTilingScheme::default().tile_rect(coord);
    let content = tuile_terrain::to_ground(&quantized, &rect);
    let built = content.meshes.first().expect("a mesh");
    let origin = content.local_origin_ecef;
    let normals: Vec<[f32; 3]> = built
        .positions
        .iter()
        .map(|p| {
            let g = tuile_core::geo::ecef_to_geodetic(origin + glam::Vec3::from(*p).as_dvec3());
            enu_frame(Geodetic { height: 0.0, ..g })
                .z_axis
                .as_vec3()
                .to_array()
        })
        .collect();
    let flat3 = |values: &[[f32; 3]]| le(&values.iter().flatten().copied().collect::<Vec<_>>());
    Mesh {
        origin_ecef: origin.to_array(),
        positions: flat3(&built.positions),
        normals: flat3(&normals),
        uvs: built
            .uvs
            .as_deref()
            .map(|uvs| le(&uvs.iter().flatten().copied().collect::<Vec<_>>()))
            .unwrap_or_default(),
        indices: le(&built.indices),
        index_count: built.indices.len() as u32,
        base_color_factor: [1.0; 4],
        water: None,
    }
}

fn key_of(coord: TileCoord) -> TileKey {
    TileKey {
        id: TileId::from_terrain(coord.level, coord.x, coord.y).0,
        drape: 0,
    }
}

/// The fine block: level 5, four by four.
fn fine() -> Vec<TileCoord> {
    let mut tiles = Vec::new();
    for x in 16..20 {
        for y in 16..20 {
            tiles.push(TileCoord::new(5, x, y));
        }
    }
    tiles
}

/// What lies west of the fine block: level-5 tiles (the control), level-4
/// ones, one level-3 one — the same ground.
fn wests() -> Vec<(&'static str, Vec<TileCoord>)> {
    let mut control = Vec::new();
    for x in 12..16 {
        for y in 16..20 {
            control.push(TileCoord::new(5, x, y));
        }
    }
    let mut four = Vec::new();
    for x in 6..8 {
        for y in 8..10 {
            four.push(TileCoord::new(4, x, y));
        }
    }
    vec![
        ("level 5", control),
        ("level 4", four),
        ("level 3", vec![TileCoord::new(3, 3, 4)]),
    ]
}

/// The middle of the fine block's western side.
fn border() -> (f64, f64) {
    let scheme = GeographicTilingScheme::default();
    let (a, b) = (
        scheme.tile_rect(TileCoord::new(5, 16, 16)),
        scheme.tile_rect(TileCoord::new(5, 16, 19)),
    );
    (a.west, (a.north.max(b.north) + a.south.min(b.south)) / 2.0)
}

fn view_from(lon: f64, lat: f64, height: f64, fovy_deg: f64) -> BakedView {
    let eye = geodetic_to_ecef(Geodetic { lon, lat, height });
    let (bl, bt) = border();
    let target = geodetic_to_ecef(Geodetic {
        lon: bl,
        lat: bt,
        height: 0.0,
    });
    let direction = (target - eye).normalize();
    let up = (DVec3::Z - direction * DVec3::Z.dot(direction)).normalize();
    BakedView {
        position: eye.to_array(),
        direction: direction.to_array(),
        up: up.to_array(),
        viewport_px: [f64::from(WIDTH), f64::from(HEIGHT)],
        fovy_rad: fovy_deg.to_radians(),
    }
}

/// From above the border, 4 000 km up; and from 25 000 km, 44° of
/// longitude east of it, the border well off the middle of the view.
fn cameras() -> Vec<(&'static str, BakedView)> {
    let (lon, lat) = border();
    vec![
        ("above", view_from(lon, lat, 4.0e6, 50.0)),
        (
            "from afar",
            view_from(lon + 44f64.to_radians(), lat, 2.5e7, 28.0),
        ),
    ]
}

/// The sun `elevation` over the horizon at the border, from the east.
fn sun(elevation: f64) -> glam::Vec3 {
    let (lon, lat) = border();
    let frame = enu_frame(Geodetic {
        lon,
        lat,
        height: 0.0,
    });
    (frame.x_axis * elevation.cos() + frame.z_axis * elevation.sin())
        .normalize()
        .as_vec3()
}

/// `tiles`, stitched as a film stitches them, drawn by one film with the
/// ground one `colour`, `physical` air or none; the tiles coarser than
/// level 5 fans, or `dense`.
fn drawn(
    gpu: &(wgpu::Device, wgpu::Queue),
    tiles: &[TileCoord],
    view: &BakedView,
    colour: [u8; 3],
    to_sun: glam::Vec3,
    physical: bool,
    dense: bool,
) -> Vec<u8> {
    let look = Look {
        to_sun,
        atmosphere: physical.then(AtmosphereParams::default),
        ..Look::default()
    };
    let mut film = FilmGpu::new(
        gpu.0.clone(),
        gpu.1.clone(),
        Settings {
            width: WIDTH,
            height: HEIGHT,
            supersample: 1,
            look,
        },
    );
    let mut stitching = Stitching::default();
    let mut keys = Vec::new();
    for coord in tiles {
        let mesh = if dense && coord.level < 5 {
            dense_mesh(*coord)
        } else {
            ocean_mesh(*coord)
        };
        let key = key_of(*coord);
        let texture = film.create_albedo(4, 4);
        film.write_rgba(&texture, &[colour[0], colour[1], colour[2], 255].repeat(16));
        film.enter(
            key,
            &TileMesh {
                origin_ecef: mesh.origin_ecef,
                positions: &mesh.positions,
                normals: &mesh.normals,
                lifts: &[],
                uvs: &mesh.uvs,
                indices: &mesh.indices,
                index_count: mesh.index_count,
                base_color_factor: mesh.base_color_factor,
            },
            Some(texture),
        )
        .expect("enter");
        stitching.enter(key, Some(coord.level), &mesh);
        keys.push(key);
    }
    for tile in stitching.frame(&keys) {
        film.stitch(
            &tile.key,
            tile.mesh
                .as_ref()
                .map(|mesh| TileMesh {
                    origin_ecef: mesh.origin_ecef,
                    positions: &mesh.positions,
                    normals: &mesh.normals,
                    lifts: &tile.lifts,
                    uvs: &mesh.uvs,
                    indices: &mesh.indices,
                    index_count: mesh.index_count,
                    base_color_factor: mesh.base_color_factor,
                })
                .as_ref(),
            &tile.strips,
            tile.reach,
        )
        .expect("stitch");
    }
    let camera = FrameCamera::of(view, WIDTH as f32 / HEIGHT as f32);
    let encoder = film.render(&camera, &keys).expect("render");
    film.queue().submit([encoder.finish()]);
    let texture = film.output().clone();
    let size = texture.size();
    let row = size.width * 4;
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

/// The largest departure of `seen` from `want`, in 1/255 of luma, over the
/// fine block's border tiles (x 16) and the row behind them (x 17): read one
/// pixel at a time at each of `Footprint::PLACES` across each tile, where
/// its outline holds the whole pixel (`tuile_core::seam::Footprint`, the
/// interactive path's reading too).
fn largest_deviation(seen: &[u8], want: &[u8], view: &BakedView) -> f32 {
    let camera = FrameCamera::of(view, WIDTH as f32 / HEIGHT as f32);
    let scheme = GeographicTilingScheme::default();
    let luma = |rgba: &[u8], i: usize| {
        0.2126 * f32::from(rgba[4 * i])
            + 0.7152 * f32::from(rgba[4 * i + 1])
            + 0.0722 * f32::from(rgba[4 * i + 2])
    };
    let projected = |lon: f64, lat: f64| {
        let at = geodetic_to_ecef(Geodetic {
            lon,
            lat,
            height: 0.0,
        });
        let p = (at - camera.eye).as_vec3();
        let clip = camera.view_projection() * Vec4::new(p.x, p.y, p.z, 1.0);
        (clip.w > 0.0).then(|| {
            glam::Vec2::new(
                (clip.x / clip.w * 0.5 + 0.5) * WIDTH as f32,
                (0.5 - clip.y / clip.w * 0.5) * HEIGHT as f32,
            )
        })
    };
    let mut most = 0.0f32;
    for x in [16, 17] {
        for y in 16..20 {
            let r = scheme.tile_rect(TileCoord::new(5, x, y));
            let at = |fu: f64, fv: f64| {
                projected(
                    r.west + fu * (r.east - r.west),
                    r.south + fv * (r.north - r.south),
                )
            };
            let corners: Option<Vec<glam::Vec2>> = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]
                .iter()
                .map(|(u, v)| at(*u, *v))
                .collect();
            let Some(outline) = corners.map(Footprint) else {
                continue;
            };
            for fu in Footprint::PLACES {
                for fv in Footprint::PLACES {
                    let Some((px, py)) = at(fu, fv)
                        .and_then(|p| outline.pixel(p))
                        .filter(|(px, py)| *px < WIDTH && *py < HEIGHT)
                    else {
                        continue;
                    };
                    let i = (py * WIDTH + px) as usize;
                    most = most.max((luma(seen, i) - luma(want, i)).abs());
                }
            }
        }
    }
    most
}

/// **Fine tiles beside a coarser one read as beside their own level.**
/// Against a level-4 and a level-3 side, each served as fans and dense,
/// the sun 45° and 20° high, over a bright ground and over an ocean-dark
/// one, from above and from afar, every border tile and the row behind is
/// compared with the same tiles beside level-5 ones, under the physical
/// atmosphere.
///
/// The bound, every case alike: what the same frame drawn without air
/// departs there, and 1/255 at least, plus half a level — the two pictures
/// are quantised to whole sRGB levels separately, so their departures can
/// differ by half a level without the air adding anything. What is asked is
/// that the air adds nothing to what the frame without it already shows.
///
/// The level-3 fan from afar, on the bright ground, read 3.57 at sun 20°
/// against 2.07 without air (on the software rasteriser 2.93), and the dense
/// level-3 tile up to 27 at sun 20°, while the coarsest tile at a point
/// decided where the fine tiles' corners were drawn: on its chord, and the
/// air read the ground at the lift the finest tile's chord gave it.
#[test]
fn fine_tiles_beside_a_coarser_one_read_as_beside_their_level() {
    let Some(gpu) = device() else { return };
    let fine = fine();
    let wests = wests();
    let (mut table, mut failed) = (Vec::new(), Vec::new());
    for colour in [[40u8, 70, 120], [6, 14, 30]] {
        for (camera_name, view) in cameras() {
            for elevation in [45f64, 20.0] {
                let to_sun = sun(elevation.to_radians());
                let with = |west: &[TileCoord], physical: bool, dense: bool| {
                    let tiles: Vec<TileCoord> = fine.iter().chain(west).copied().collect();
                    drawn(&gpu, &tiles, &view, colour, to_sun, physical, dense)
                };
                let (want, bare) = (
                    with(&wests[0].1, true, false),
                    with(&wests[0].1, false, false),
                );
                if let Some(dir) = std::env::var_os("TUILE_SEAM_PICTURES") {
                    image::RgbaImage::from_raw(WIDTH, HEIGHT, want.clone())
                        .expect("image")
                        .save(std::path::Path::new(&dir).join("film-control.png"))
                        .expect("save");
                }
                for ((name, west), dense) in wests[1..].iter().flat_map(|w| [(w, false), (w, true)])
                {
                    let seen = with(west, true, dense);
                    // Set to a directory, the level-3 case's pictures are
                    // written there: to look at, never compared.
                    if let Some(dir) = std::env::var_os("TUILE_SEAM_PICTURES") {
                        let at = std::path::Path::new(&dir).join(format!(
                            "film-{}{}-{}-sun{elevation}-{}.png",
                            name.replace(' ', ""),
                            if dense { "-dense" } else { "" },
                            camera_name.replace(' ', "-"),
                            if colour[0] < 10 { "ocean" } else { "bright" }
                        ));
                        image::RgbaImage::from_raw(WIDTH, HEIGHT, seen.clone())
                            .expect("image")
                            .save(at)
                            .expect("save");
                    }
                    let most = largest_deviation(&seen, &want, &view);
                    let apart = largest_deviation(&with(west, false, dense), &bare, &view);
                    let bound = apart.max(1.0) + 0.5;
                    let case = format!(
                        "{name} {}, {camera_name}, sun {elevation}°, ground {colour:?}: {most:.2} \
                         (no air {apart:.2}, bound {bound:.2})",
                        if dense { "dense" } else { "fans" }
                    );
                    if most > bound {
                        failed.push(case.clone());
                    }
                    table.push(case);
                }
            }
        }
    }
    println!(
        "largest departure from the control, 1/255:\n{}",
        table.join("\n")
    );
    assert!(
        failed.is_empty(),
        "the border tiles read past their bound: {}",
        failed.join("; ")
    );
}
