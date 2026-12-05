// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **Where a fine tile meets a coarser one, the air reads the ground.**
//!
//! A fine tile's corner that falls on the middle of a coarser neighbour's
//! side is pinned onto that side, a chord: 30 km under the ground in the
//! middle of an 11.25° side, 122 km in the middle of a 22.5° one. The air
//! read its height from where the vertex is drawn, and read the ground
//! there as at the bottom of a hole: over a dark sea the veil of 100 km
//! more air, a square of light along the seam with an X through it from
//! the tile's centre. A pin now carries the ground's height above it (its
//! lift), and every reader of the ground's height adds it.
//!
//! Minimal ocean tiles: level-5 fans (four triangles from a centre vertex)
//! east of the level-1 border at 90°W, and west of it the same ground as
//! level-5 fans (the control), four level-4 fans or one level-3 fan.

mod support;

use glam::{DVec3, Vec3, Vec4Swizzles};

use support::{exacts, gpu, mesh, Scripted};
use tuile_core::budget::FrameDeadline;
use tuile_core::content::DecodedTileContent;
use tuile_core::geo::{ecef_to_geodetic, geodetic_to_ecef, Geodetic, WGS84_A};
use tuile_core::source::TileId;
use tuile_core::stitch;
use tuile_terrain::{Ellipsoid, GeoRect, GeographicTilingScheme, Header, TileCoord};
use tuile_wgpu::{
    ContentPump, GpuContext, TileRenderer, ViewUniform, DEPTH_FORMAT, SAMPLES, TEXTURE_FORMAT,
};

/// The picture's side, pixels.
const SIZE: u32 = 256;

/// The views recorded: name, `params`.
const VIEWS: [(&str, [f32; 4]); 2] = [
    ("geometry", [0.0, 3.0, 0.0, 0.0]),
    ("lit", [0.25, 0.0, 0.0, 0.0]),
];

fn rect_of(tile: TileId) -> GeoRect {
    let (z, x, y) = tile.terrain_coord();
    GeographicTilingScheme::default().tile_rect(TileCoord::new(z, x, y))
}

/// East, north and up at `lon`, `lat` (radians, geodetic).
fn enu(lon: f64, lat: f64) -> (DVec3, DVec3, DVec3) {
    let (so, co, sa, ca) = (lon.sin(), lon.cos(), lat.sin(), lat.cos());
    (
        DVec3::new(-so, co, 0.0),
        DVec3::new(-sa * co, -sa * so, ca),
        DVec3::new(ca * co, ca * so, sa),
    )
}

/// A ground point, radians and metres.
fn ground(lon: f64, lat: f64, height: f64) -> DVec3 {
    geodetic_to_ecef(Geodetic { lon, lat, height })
}

/// The direction a sun at `elevation` and `azimuth` (radians, from north
/// toward east) over `lon`, `lat` travels.
fn sun(lon: f64, lat: f64, elevation: f64, azimuth: f64) -> DVec3 {
    let (e, n, u) = enu(lon, lat);
    -((e * azimuth.sin() + n * azimuth.cos()) * elevation.cos() + u * elevation.sin())
}

/// An eye straight above `lon`, `lat` at `height`, `up` up the picture,
/// with a field of `fov` degrees.
struct Camera {
    eye: DVec3,
    view_proj: glam::Mat4,
    fov: f32,
}

impl Camera {
    fn above(lon: f64, lat: f64, height: f64, up: DVec3, fov: f32) -> Self {
        let eye = ground(lon, lat, height);
        let (_, _, vertical) = enu(lon, lat);
        let view =
            glam::camera::rh::view::look_to_mat4(Vec3::ZERO, (-vertical).as_vec3(), up.as_vec3());
        let near = (height * 1.0e-3).max(1.0) as f32;
        let proj = glam::camera::rh::proj::directx::perspective(
            fov.to_radians(),
            1.0,
            near,
            (height * 4.0 + 2.0 * WGS84_A) as f32,
        );
        Self {
            eye,
            view_proj: proj * view,
            fov,
        }
    }

    /// The uniform of view `params`, lit by `sun`; the Earth's centre
    /// stated, which the reference reads.
    fn uniform(&self, params: [f32; 4], sun: DVec3) -> ViewUniform {
        let mut view = ViewUniform {
            view_proj: self.view_proj.to_cols_array(),
            sun_dir: [sun.x as f32, sun.y as f32, sun.z as f32, 0.0],
            params,
            ..Default::default()
        };
        let centre = -self.eye;
        view.atmosphere.earth = [
            centre.x as f32,
            centre.y as f32,
            centre.z as f32,
            WGS84_A as f32,
        ];
        view
    }

    /// The physical atmosphere over this view, the sun travelling `sun`:
    /// what a viewer with its lighting on draws the ground through.
    fn sky(&self, sun: DVec3) -> tuile_wgpu::SkyFrame {
        let forward = -self.eye.normalize();
        let up = (DVec3::Z - forward * DVec3::Z.dot(forward)).normalize_or(DVec3::X);
        tuile_wgpu::SkyFrame {
            bodies: tuile_wgpu::Lights::fixed(-sun, None).at(0.0, self.eye),
            view: tuile_wgpu::SkyView {
                eye: self.eye,
                render_origin: self.eye,
                forward,
                up,
                fov_y: f64::from(self.fov).to_radians(),
                aspect: 1.0,
                height_px: SIZE,
                ground_height: 0.0,
            },
            wall: 0.0,
        }
    }

    /// Where `p` (ECEF) falls on the picture, in pixels, if in front.
    fn projected(&self, p: DVec3) -> Option<glam::Vec2> {
        let clip = self.view_proj * (p - self.eye).as_vec3().extend(1.0);
        if clip.w <= 0.0 {
            return None;
        }
        let ndc = clip.xy() / clip.w;
        Some(glam::Vec2::new(
            (ndc.x * 0.5 + 0.5) * SIZE as f32,
            (0.5 - ndc.y * 0.5) * SIZE as f32,
        ))
    }

    /// The pixel `p` (ECEF) falls on, if in the picture.
    fn pixel(&self, p: DVec3) -> Option<(u32, u32)> {
        let clip = self.view_proj * (p - self.eye).as_vec3().extend(1.0);
        if clip.w <= 0.0 {
            return None;
        }
        let ndc = clip.xy() / clip.w;
        let col = (ndc.x * 0.5 + 0.5) * SIZE as f32;
        let row = (0.5 - ndc.y * 0.5) * SIZE as f32;
        let inside = |v: f32| (1.0..(SIZE - 1) as f32).contains(&v);
        (inside(col) && inside(row)).then_some((col as u32, row as u32))
    }
}

/// A picture's luminance, row by row, 1/255; 0 where nothing is drawn.
struct Picture(Vec<f32>);

impl Picture {
    /// The mean over the 3 × 3 pixels round `p`'s, if `p` is in the
    /// picture and drawn.
    fn at(&self, camera: &Camera, p: DVec3) -> Option<f32> {
        let (col, row) = camera.pixel(p)?;
        let mut sum = 0.0;
        for r in row - 1..=row + 1 {
            for c in col - 1..=col + 1 {
                let v = self.0[(r * SIZE + c) as usize];
                if v <= 0.0 {
                    return None;
                }
                sum += v;
            }
        }
        Some(sum / 9.0)
    }
}

/// [`picture`], under the physical atmosphere of `sky` when there is one:
/// the lit picture of a viewer with its lighting on.
fn picture_under(
    gpu: &GpuContext,
    pump: &mut ContentPump,
    eye: DVec3,
    view: &ViewUniform,
    sky: Option<&tuile_wgpu::SkyFrame>,
) -> Picture {
    let make = |label, format, usage, samples| {
        gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: SIZE,
                height: SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };
    let msaa = make(
        "record msaa",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let target = make(
        "record target",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        1,
    );
    let depth = make(
        "record depth",
        DEPTH_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let (msaa_view, view_of_target, depth_view) = (
        msaa.create_view(&wgpu::TextureViewDescriptor::default()),
        target.create_view(&wgpu::TextureViewDescriptor::default()),
        depth.create_view(&wgpu::TextureViewDescriptor::default()),
    );
    let mut renderer = TileRenderer::new(gpu, TEXTURE_FORMAT);
    pump.rebase(&gpu.queue, eye);
    renderer.set_view(&gpu.queue, view);
    renderer.set_sky(gpu, sky);
    let (drawn, _) = pump.resolve(gpu);
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("record pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &msaa_view,
                depth_slice: None,
                resolve_target: Some(&view_of_target),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0),
                    store: wgpu::StoreOp::Discard,
                }),
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        renderer.render(&mut pass, drawn.exact.into_iter(), false);
        renderer.render_fallback(&mut pass, drawn.fallback.into_iter());
    }
    let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("record readback"),
        size: u64::from(SIZE * SIZE * 4),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(SIZE * 4),
                rows_per_image: Some(SIZE),
            },
        },
        wgpu::Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
    );
    gpu.queue.submit([encoder.finish()]);
    let slice = readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let rgba = slice.get_mapped_range().expect("map range").to_vec();
    readback.unmap();
    Picture(
        rgba.as_chunks::<4>()
            .0
            .iter()
            .map(|px| (f32::from(px[0]) + f32::from(px[1]) + f32::from(px[2])) / 3.0)
            .collect(),
    )
}

/// A terrain source of minimal ocean tiles: each tile a fan of four
/// triangles from a centre vertex over its four corners, every height 0,
/// with the geodetic vertical as its normals when `normals`.
struct Fans {
    normals: bool,
    /// The heights of the tiles of level 5 in column `.0`: its corners'
    /// and its centre's, metres.
    deep: Option<(u64, f64, f64)>,
    /// Tiles coarser than level 5 served dense: the ellipsoid's own grid.
    dense: bool,
}

impl Fans {
    fn tile(&self, coord: TileCoord) -> Vec<u8> {
        if self.dense && coord.level < 5 {
            return Ellipsoid::tile(coord);
        }
        let rect = GeographicTilingScheme::default().tile_rect(coord);
        let (corner, middle) = match self.deep {
            Some((x, corner, middle)) if coord.level == 5 && coord.x == x => (corner, middle),
            _ => (0.0, 0.0),
        };
        let heights = [corner, corner, middle, corner, corner];
        let (low, high) = (corner.min(middle), corner.max(middle));
        // South-west, south-east, centre, north-east, north-west: the order
        // the triangles first name them in, as the format's index coding
        // asks.
        let (u, v) = ([0.0, 1.0, 0.5, 1.0, 0.0], [0.0, 0.0, 0.5, 1.0, 1.0]);
        let (lon, lat) = rect.center();
        let centre = ground(lon, lat, 0.0);
        let normals: Vec<[f32; 3]> = u
            .iter()
            .zip(v)
            .map(|(fu, fv)| {
                let (_, _, up) = enu(
                    rect.west + fu * rect.width(),
                    rect.south + fv * rect.height(),
                );
                up.as_vec3().to_array()
            })
            .collect();
        let header = Header {
            center: centre.to_array(),
            min_height: low as f32,
            max_height: high as f32,
            bounding_sphere_center: centre.to_array(),
            bounding_sphere_radius: rect.width().max(rect.height()) * WGS84_A,
            horizon_occlusion: (centre / WGS84_A).to_array(),
        };
        tuile_terrain::decode::encode(
            &header,
            &u,
            &v,
            &heights.map(|h| (h - low) / (high - low).max(1.0)),
            &[0, 1, 2, 1, 3, 2, 3, 4, 2, 4, 0, 2],
            self.normals.then_some(normals.as_slice()),
            &[vec![0, 4], vec![0, 1], vec![1, 3], vec![4, 3]],
        )
    }
}

#[async_trait::async_trait]
impl tuile_terrain::TerrainSource for Fans {
    async fn fetch_tile(
        &self,
        coord: TileCoord,
    ) -> Result<tuile_core::fetch::Fetched<Vec<u8>>, tuile_terrain::TerrainSourceError> {
        Ok(tuile_core::fetch::Fetched::undated(self.tile(coord)))
    }
}

/// Web Mercator imagery of one colour.
struct Flat;

/// The colour [`Flat`] serves, sRGB: a bright blue unless set darker.
static FLAT_COLOUR: std::sync::Mutex<[u8; 3]> = std::sync::Mutex::new([40, 70, 120]);

#[async_trait::async_trait]
impl tuile_core::raster::ImageryProvider for Flat {
    fn tiling_scheme(&self) -> tuile_core::raster::TilingScheme {
        tuile_core::raster::TilingScheme::web_mercator()
    }

    async fn fetch_tile_bytes(
        &self,
        _: tuile_core::raster::ImageryCoord,
    ) -> Result<tuile_core::fetch::Fetched<bytes::Bytes>, tuile_core::raster::RasterError> {
        let [r, g, b] = *FLAT_COLOUR.lock().expect("the colour");
        let img = image::RgbaImage::from_pixel(256, 256, image::Rgba([r, g, b, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png)
            .map_err(|e| tuile_core::raster::RasterError::Image(e.to_string()))?;
        Ok(tuile_core::fetch::Fetched::undated(bytes::Bytes::from(
            png.into_inner(),
        )))
    }
}

/// `ids` as the globe's loader makes them over [`Fans`]: mesh and drape.
fn fans(
    ids: &[TileId],
    normals: bool,
    deep: Option<(u64, f64, f64)>,
) -> Vec<(TileId, DecodedTileContent)> {
    fans_as(ids, normals, deep, false)
}

/// [`fans`], the tiles coarser than level 5 dense when `dense`.
fn fans_as(
    ids: &[TileId],
    normals: bool,
    deep: Option<(u64, f64, f64)>,
    dense: bool,
) -> Vec<(TileId, DecodedTileContent)> {
    let (_tree, loader, _heights) = tuile_planetary::globe(
        Fans {
            normals,
            deep,
            dense,
        },
        Flat,
        Ellipsoid::layer(),
        tuile_planetary::GlobeOptions {
            deterministic_floor: true,
            decode_normals: true,
            ..Default::default()
        },
    );
    ids.iter()
        .map(|id| {
            let loaded = futures_executor::block_on(loader.load(*id)).expect("a tile");
            let mut content = match loaded {
                tuile_core::source::Loaded::Content(c) => Some(c),
                tuile_core::source::Loaded::Expanded => None,
            }
            .expect("content");
            let (z, _, _) = id.terrain_coord();
            let drape = futures_executor::block_on(loader.load_drape(
                *id,
                tuile_core::budget::LayerId(0),
                z + 1,
            ))
            .expect("a drape");
            content.imagery = drape.tiles;
            (*id, content)
        })
        .collect()
}

/// The fine block east of the border, and the ground west of it: the
/// control at level 5, four level-4 fans, one level-3 fan.
#[allow(clippy::type_complexity)]
fn blocks() -> (
    Vec<(TileId, DecodedTileContent)>,
    [(&'static str, Vec<(TileId, DecodedTileContent)>); 3],
) {
    let t = TileId::from_terrain;
    let fine_ids: Vec<TileId> = (16..20u64)
        .flat_map(|y| (16..20u64).map(move |x| t(5, x, y)))
        .collect();
    let control_ids: Vec<TileId> = (16..20u64)
        .flat_map(|y| (12..16u64).map(move |x| t(5, x, y)))
        .collect();
    (
        fans(&fine_ids, true, None),
        [
            ("level 5 (control)", fans(&control_ids, true, None)),
            (
                "level 4",
                fans(
                    &[t(4, 6, 8), t(4, 7, 8), t(4, 6, 9), t(4, 7, 9)],
                    true,
                    None,
                ),
            ),
            ("level 3", fans(&[t(3, 3, 4)], true, None)),
        ],
    )
}

/// **(a) A point two tiles share carries one ground height, the
/// ground's.** The fine block planned with a level-4 and with a level-3
/// side across the border, as the engine plans it: at every pin, the
/// height the air reads — the pin's distance from the Earth's centre and
/// its lift — is the same in every tile that has the point, and is the
/// distance from the centre of the ground the fine tiles' sources put
/// there, to 5 cm;
/// and the vertex the mesh puts on the pin carries that lift. No GPU.
#[test]
fn a_point_two_tiles_share_carries_one_ground_height() {
    let (fine, wests) = blocks();
    for (name, west) in wests.iter().skip(1) {
        let all: Vec<&(TileId, DecodedTileContent)> = fine.iter().chain(west).collect();
        let edges: Vec<stitch::Edges> = all.iter().map(|(_, c)| stitch::Edges::of(c)).collect();
        let tiles: Vec<stitch::Tile<'_>> = all
            .iter()
            .zip(&edges)
            .map(|((id, _), edges)| {
                let (level, x, y) = id.terrain_coord();
                stitch::Tile {
                    level,
                    x,
                    y,
                    source: level,
                    edges,
                }
            })
            .collect();
        let plans = stitch::plan(&tiles, (2, 1), stitch::BAND);
        // The ground as the fine tiles' sources put it: their surface
        // vertices.
        let sources: Vec<DVec3> = fine
            .iter()
            .flat_map(|(_, c)| {
                let origin = c.local_origin_ecef;
                c.meshes[0]
                    .positions
                    .iter()
                    .map(move |p| origin + Vec3::from(*p).as_dvec3())
            })
            .filter(|p| ecef_to_geodetic(*p).height > -1.0)
            .collect();
        let mut carried: Vec<(DVec3, f64, TileId)> = Vec::new();
        let (mut deepest, mut pins) = (0.0f64, 0);
        for ((id, content), plan) in all.iter().zip(&plans) {
            let origin = content.local_origin_ecef;
            let mesh = &content.meshes[0];
            let (drawn, lifts) = stitch::drawn_with_lifts(mesh, origin, plan);
            for pin in plan.pins.iter().flatten() {
                let at = origin + Vec3::from(pin.local).as_dvec3();
                let height = at.length() + f64::from(pin.lift);
                let g = ecef_to_geodetic(at);
                // The source's vertex at the pin's place: the nearest in
                // direction (a pin is a few kilometres off the vertical of
                // its place at most, the vertices hundreds apart).
                let source = sources
                    .iter()
                    .min_by(|a, b| {
                        a.normalize()
                            .angle_between(at.normalize())
                            .total_cmp(&b.normalize().angle_between(at.normalize()))
                    })
                    .expect("a source vertex");
                let ground = source.length();
                assert!(
                    (height - ground).abs() < 0.05,
                    "{name}, {id:?}: a pin {:.0} m under the ellipsoid carries {:.1} m for the \
                     ground",
                    g.height,
                    height - ground
                );
                deepest = deepest.min(g.height);
                pins += 1;
                carried.push((at, height, *id));
                // The vertex the mesh puts on the pin carries its lift.
                for (p, lift) in drawn.positions.iter().zip(&lifts) {
                    if *p == pin.local && *lift != pin.lift {
                        assert_eq!(
                            *lift, 0.0,
                            "{name}, {id:?}: a vertex on a pin, another lift"
                        );
                    }
                }
                assert!(
                    drawn
                        .positions
                        .iter()
                        .zip(&lifts)
                        .any(|(p, lift)| *p == pin.local && *lift == pin.lift),
                    "{name}, {id:?}: no vertex on the pin carries its lift"
                );
            }
        }
        // Every point two tiles have: one height.
        let mut shared = 0;
        for (i, a) in carried.iter().enumerate() {
            for b in &carried[i + 1..] {
                if a.2 != b.2 && (a.0 - b.0).length() < 1.0e-3 {
                    shared += 1;
                    assert!(
                        (a.1 - b.1).abs() < 0.05,
                        "{name}: {:?} and {:?} read the ground {:.3} m apart",
                        a.2,
                        b.2,
                        a.1 - b.1
                    );
                }
            }
        }
        assert!(shared > 0 && pins > 0, "{name}: no point shared");
        // The fixture has what it guards: pins deep on a chord.
        assert!(
            deepest < -25.0e3,
            "{name}: no pin under the ground ({deepest:.0} m)"
        );
    }
}

/// `tiles` drawn together by one pump, stitched at once, from `camera`.
fn drawn(
    gpu: &GpuContext,
    tiles: &[&[(TileId, DecodedTileContent)]],
    camera: &Camera,
    view: &ViewUniform,
    sky: Option<&tuile_wgpu::SkyFrame>,
) -> Picture {
    let ids: Vec<TileId> = tiles.iter().flat_map(|s| s.iter().map(|t| t.0)).collect();
    let mut messages = vec![support::select(exacts(&ids), 1)];
    messages.extend(
        tiles
            .iter()
            .flat_map(|s| s.iter().map(|(id, c)| mesh(*id, 1, c.clone()))),
    );
    let mut pump = ContentPump::new(camera.eye);
    pump.set_stitching(Some(tuile_wgpu::Morphing::AtOnce));
    pump.pump(&mut Scripted::new(messages), gpu, FrameDeadline::UNBOUNDED);
    picture_under(gpu, &mut pump, camera.eye, view, sky)
}

/// [`drawn`], or each tile where its source puts it when not `stitched`.
fn drawn_as(
    gpu: &GpuContext,
    tiles: &[&[(TileId, DecodedTileContent)]],
    camera: &Camera,
    view: &ViewUniform,
    sky: Option<&tuile_wgpu::SkyFrame>,
    stitched: bool,
) -> Picture {
    let ids: Vec<TileId> = tiles.iter().flat_map(|s| s.iter().map(|t| t.0)).collect();
    let mut messages = vec![support::select(exacts(&ids), 1)];
    messages.extend(
        tiles
            .iter()
            .flat_map(|s| s.iter().map(|(id, c)| mesh(*id, 1, c.clone()))),
    );
    let mut pump = ContentPump::new(camera.eye);
    pump.set_stitching(stitched.then_some(tuile_wgpu::Morphing::AtOnce));
    pump.pump(&mut Scripted::new(messages), gpu, FrameDeadline::UNBOUNDED);
    picture_under(gpu, &mut pump, camera.eye, view, sky)
}

/// The largest deviation from the control over the border tiles (x 16) and
/// the row behind them (x 17): centre, mid-sides and corners.
fn largest_deviation(seen: &Picture, want: &Picture, camera: &Camera) -> f32 {
    let place = |id: TileId, fu: f64, fv: f64| {
        let r = rect_of(id);
        ground(r.west + fu * r.width(), r.south + fv * r.height(), 0.0)
    };
    let mut most = 0.0f32;
    for x in [16u64, 17] {
        for y in 16..20u64 {
            let id = TileId::from_terrain(5, x, y);
            for (u, v) in [
                (0.5, 0.5),
                (0.04, 0.5),
                (0.96, 0.5),
                (0.5, 0.04),
                (0.5, 0.96),
                (0.04, 0.04),
                (0.04, 0.96),
                (0.96, 0.04),
                (0.96, 0.96),
            ] {
                let p = place(id, u, v);
                if let (Some(a), Some(b)) = (seen.at(camera, p), want.at(camera, p)) {
                    most = most.max((a - b).abs());
                }
            }
        }
    }
    most
}

/// The largest departure over the same tiles, read one pixel at a time at
/// each of `Footprint::PLACES`, where the tile's outline holds
/// the pixel's centre (`tuile_core::seam::Footprint`).
fn largest_deviation_inside(seen: &Picture, want: &Picture, camera: &Camera) -> f32 {
    largest_deviation_over(seen, want, camera, &[16, 17])
}

fn largest_deviation_over(seen: &Picture, want: &Picture, camera: &Camera, xs: &[u64]) -> f32 {
    use tuile_core::seam::Footprint;
    let place = |id: TileId, fu: f64, fv: f64| {
        let r = rect_of(id);
        ground(r.west + fu * r.width(), r.south + fv * r.height(), 0.0)
    };
    let mut most = 0.0f32;
    for &x in xs {
        for y in 16..20u64 {
            let id = TileId::from_terrain(5, x, y);
            let corners: Option<Vec<glam::Vec2>> = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]
                .iter()
                .map(|(u, v)| camera.projected(place(id, *u, *v)))
                .collect();
            let Some(outline) = corners.map(Footprint) else { continue };
            for u in Footprint::PLACES {
                for v in Footprint::PLACES {
                    let Some((col, row)) = camera
                        .projected(place(id, u, v))
                        .and_then(|at| outline.pixel(at))
                        .filter(|(c, r)| *c < SIZE && *r < SIZE)
                    else {
                        continue;
                    };
                    let i = (row * SIZE + col) as usize;
                    let (a, b) = (seen.0[i], want.0[i]);
                    if a > 0.0 && b > 0.0 {
                        most = most.max((a - b).abs());
                    }
                }
            }
        }
    }
    most
}

/// The views the seam is read in: from above it, and from afar with the
/// border off to the side of the globe, the sun in the east.
fn cameras() -> Vec<(&'static str, Camera, f64, f64)> {
    let (lon, lat) = (-84f64.to_radians(), 11.25f64.to_radians());
    let near = {
        let (_, up, _) = enu(lon, lat);
        Camera::above(lon, lat, 4.0e6, up, 50.0)
    };
    let far_lon = -40f64.to_radians();
    let far = {
        let (_, up, _) = enu(far_lon, lat);
        Camera::above(far_lon, lat, 2.5e7, up, 28.0)
    };
    vec![("above", near, lon, lat), ("from afar", far, lon, lat)]
}

/// **(b) The border tiles read as the control under the physical air.**
/// Against a level-4 and a level-3 side, the sun 45° and 20° high, over a
/// bright ground and over an ocean-dark one, from above and from afar,
/// every border tile and the row behind is compared with the same tiles
/// beside level-5 ones.
///
/// From above the border tiles depart by no more than the view without air
/// does there, and 1/255 at least, plus a tenth (that view is itself held
/// within 1/255 by (c); what it shows is the pins' shared normals).
///
/// From afar the bound is relative, and here is why. Seen from 25 000 km
/// with the border 50° off the view, the fine tiles pinned to a coarse
/// side are drawn on its chord, a little aside of the ground, with the
/// pins' normals: the geometry view, which draws no air at all, already
/// departs from the control there by up to 5.4/255 (level 3, sun 20°).
/// This change leaves positions where they are, so that part stays. What
/// the test asks is that the air adds nothing beyond it: the border tiles
/// depart by no more than the view without air does, and 1/255 at least,
/// plus half a level: the two pictures are quantised to whole sRGB levels
/// separately, so their departures can differ by half a level without the
/// air adding anything (lavapipe showed 1.15 against a floor of 1.0).
///
/// Before the lift the seams read up to 30/255 off.
#[test]
fn fine_tiles_beside_a_coarser_one_read_as_beside_their_level() {
    let Some(gpu) = gpu() else { return };
    let (mut worst, mut failed) = (Vec::new(), Vec::new());
    for colour in [[40u8, 70, 120], [6, 14, 30]] {
        *FLAT_COLOUR.lock().expect("the colour") = colour;
        let (fine, wests) = blocks();
        for (camera_name, camera, lon, lat) in cameras() {
            for elevation in [45f64, 20.0] {
                let light = sun(lon, lat, elevation.to_radians(), 90f64.to_radians());
                let physical = camera.sky(light);
                let view = camera.uniform(VIEWS[1].1, light);
                let want = drawn(&gpu, &[&fine, &wests[0].1], &camera, &view, Some(&physical));
                let geometry = camera.uniform(VIEWS[0].1, light);
                let surface = drawn(&gpu, &[&fine, &wests[0].1], &camera, &geometry, None);
                for (name, west) in &wests[1..] {
                    let seen = drawn(&gpu, &[&fine, west], &camera, &view, Some(&physical));
                    let most = largest_deviation(&seen, &want, &camera);
                    let drawn_apart = largest_deviation(
                        &drawn(&gpu, &[&fine, west], &camera, &geometry, None),
                        &surface,
                        &camera,
                    );
                    let margin = if camera_name == "above" { 0.1 } else { 0.5 };
                    let bound = drawn_apart.max(1.0) + margin;
                    let case = format!(
                        "{name}, {camera_name}, sun {elevation}°, ground {colour:?}: {most:.2} \
                         (geometry {drawn_apart:.2}, bound {bound:.2})"
                    );
                    if most > bound {
                        failed.push(case.clone());
                    }
                    worst.push(case);
                }
            }
        }
    }
    println!(
        "largest deviation from the control, 1/255: {}",
        worst.join("; ")
    );
    assert!(
        failed.is_empty(),
        "the border tiles read past their bound: {}",
        failed.join("; ")
    );
}

/// **(c) The geometry view is unmoved, and the closed-form air reads the
/// ground too.** (The closed-form air read the chord as well: from afar
/// its border tiles were 21/255 off before the lift.) The same
/// seams in the geometry view and lit under the closed-form air, sun 45°
/// and 20°, from above and from afar: from above the geometry view within
/// 1/255 of the control, as before the lift (the pins' shared normals);
/// under the closed-form air, the border tiles no further from the control
/// than the geometry view is, and 1/255 at least, plus a tenth.
#[test]
fn the_geometry_view_and_the_closed_form_air_read_as_the_control() {
    let Some(gpu) = gpu() else { return };
    *FLAT_COLOUR.lock().expect("the colour") = [40, 70, 120];
    let (fine, wests) = blocks();
    for (camera_name, camera, lon, lat) in cameras() {
        for elevation in [45f64, 20.0] {
            let light = sun(lon, lat, elevation.to_radians(), 90f64.to_radians());
            let mut air = camera.uniform(VIEWS[1].1, light);
            air.atmosphere = tuile_atmosphere::AerialPerspective::new(
                camera.eye,
                camera.eye,
                &tuile_atmosphere::Sun::from_direction(-light),
                1.0,
            );
            let geometry = camera.uniform(VIEWS[0].1, light);
            let (surface, hazed) = (
                drawn(&gpu, &[&fine, &wests[0].1], &camera, &geometry, None),
                drawn(&gpu, &[&fine, &wests[0].1], &camera, &air, None),
            );
            for (name, west) in &wests[1..] {
                let drawn_apart = largest_deviation(
                    &drawn(&gpu, &[&fine, west], &camera, &geometry, None),
                    &surface,
                    &camera,
                );
                if camera_name == "above" {
                    assert!(
                        drawn_apart <= 1.0,
                        "{name}, {camera_name}, sun {elevation}°, geometry: {drawn_apart:.2}/255 \
                         off the control"
                    );
                }
                let most = largest_deviation(
                    &drawn(&gpu, &[&fine, west], &camera, &air, None),
                    &hazed,
                    &camera,
                );
                let bound = drawn_apart.max(1.0) + 0.1;
                assert!(
                    most <= bound,
                    "{name}, {camera_name}, sun {elevation}°, closed-form air: {most:.2}/255 off \
                     the control, past {bound:.2}"
                );
            }
        }
    }
}

/// **Measurement, not a claim: the chord's residual taken apart.** Each
/// coarse side, view, sun and ground: the largest departure from the
/// control under the physical air and in the geometry view, as drawn today
/// (stitched, coarse fans); each tile where its source puts it (not
/// stitched); the coarse tiles dense; and both.
#[test]
fn measure_the_chord_terms() {
    let Some(gpu) = gpu() else { return };
    let t = TileId::from_terrain;
    let fine_ids: Vec<TileId> = (16..20u64)
        .flat_map(|y| (16..20u64).map(move |x| t(5, x, y)))
        .collect();
    let control_ids: Vec<TileId> = (16..20u64)
        .flat_map(|y| (12..16u64).map(move |x| t(5, x, y)))
        .collect();
    let sides: [(&str, Vec<TileId>); 2] = [
        (
            "level 4",
            vec![t(4, 6, 8), t(4, 7, 8), t(4, 6, 9), t(4, 7, 9)],
        ),
        ("level 3", vec![t(3, 3, 4)]),
    ];
    let mut rows = Vec::new();
    for colour in [[40u8, 70, 120], [6, 14, 30]] {
        *FLAT_COLOUR.lock().expect("the colour") = colour;
        let fine = fans(&fine_ids, true, None);
        let control = fans(&control_ids, true, None);
        for (camera_name, camera, lon, lat) in cameras() {
            for elevation in [45f64, 20.0] {
                let light = sun(lon, lat, elevation.to_radians(), 90f64.to_radians());
                let physical = camera.sky(light);
                let view = camera.uniform(VIEWS[1].1, light);
                let geometry = camera.uniform(VIEWS[0].1, light);
                let want = drawn(&gpu, &[&fine, &control], &camera, &view, Some(&physical));
                let surface = drawn(&gpu, &[&fine, &control], &camera, &geometry, None);
                for (name, ids) in &sides {
                    let mut cells = Vec::new();
                    for (stitched, dense) in
                        [(true, false), (false, false), (true, true), (false, true)]
                    {
                        let west = fans_as(ids, true, None, dense);
                        let air = largest_deviation(
                            &drawn_as(
                                &gpu,
                                &[&fine, &west],
                                &camera,
                                &view,
                                Some(&physical),
                                stitched,
                            ),
                            &want,
                            &camera,
                        );
                        let bare = largest_deviation(
                            &drawn_as(&gpu, &[&fine, &west], &camera, &geometry, None, stitched),
                            &surface,
                            &camera,
                        );
                        let seen_air = drawn_as(
                            &gpu,
                            &[&fine, &west],
                            &camera,
                            &view,
                            Some(&physical),
                            stitched,
                        );
                        let seen_bare =
                            drawn_as(&gpu, &[&fine, &west], &camera, &geometry, None, stitched);
                        let (air8, bare8) = (
                            largest_deviation_inside(&seen_air, &want, &camera),
                            largest_deviation_inside(&seen_bare, &surface, &camera),
                        );
                        let (band_air, band_bare) = (
                            largest_deviation_over(&seen_air, &want, &camera, &[15]),
                            largest_deviation_over(&seen_bare, &surface, &camera, &[15]),
                        );
                        cells.push(format!(
                            "{air:.2}/{bare:.2} ({air8:.2}/{bare8:.2}) [band {band_air:.2}/{band_bare:.2}]"
                        ));
                    }
                    rows.push(format!(
                        "{name} | {camera_name} | sun {elevation} | {} | {}",
                        if colour[0] < 10 { "ocean" } else { "bright" },
                        cells.join(" | ")
                    ));
                }
            }
        }
    }
    println!(
        "side | view | sun | ground | today | unstitched | dense | dense unstitched (air/geometry)"
    );
    println!("{}", rows.join("\n"));
}

/// **Measurement: what stays with no stitch.** The fine block beside its
/// level-5 control and beside the level-3 fan, each drawn stitched and not:
/// every pair's largest departure in the geometry view, 8% inside the
/// tiles, from afar, sun 20° and 45°, the bright ground.
#[test]
fn measure_what_stays_unstitched() {
    let Some(gpu) = gpu() else { return };
    let t = TileId::from_terrain;
    let fine_ids: Vec<TileId> = (16..20u64)
        .flat_map(|y| (16..20u64).map(move |x| t(5, x, y)))
        .collect();
    let control_ids: Vec<TileId> = (16..20u64)
        .flat_map(|y| (12..16u64).map(move |x| t(5, x, y)))
        .collect();
    *FLAT_COLOUR.lock().expect("the colour") = [40, 70, 120];
    let fine = fans(&fine_ids, true, None);
    let control = fans(&control_ids, true, None);
    let coarse = fans(&[t(3, 3, 4)], true, None);
    for (camera_name, camera, lon, lat) in cameras() {
        for elevation in [45f64, 20.0] {
            let light = sun(lon, lat, elevation.to_radians(), 90f64.to_radians());
            let geometry = camera.uniform(VIEWS[0].1, light);
            let draw = |west: &[(TileId, DecodedTileContent)], stitched: bool| {
                drawn_as(&gpu, &[&fine, west], &camera, &geometry, None, stitched)
            };
            let (control_s, control_u) = (draw(&control, true), draw(&control, false));
            let (coarse_s, coarse_u) = (draw(&coarse, true), draw(&coarse, false));
            let d = |a: &Picture, b: &Picture| largest_deviation_inside(a, b, &camera);
            if let Some(dir) = std::env::var_os("TUILE_CHORD_PICTURES") {
                for (name, p) in [("control-u", &control_u), ("coarse-u", &coarse_u)] {
                    let bytes: Vec<u8> =
                        p.0.iter()
                            .map(|v| v.round().clamp(0.0, 255.0) as u8)
                            .collect();
                    image::GrayImage::from_raw(SIZE, SIZE, bytes)
                        .expect("image")
                        .save(std::path::Path::new(&dir).join(format!(
                            "{}-sun{elevation}-{name}.png",
                            camera_name.replace(' ', "-")
                        )))
                        .expect("save");
                }
            }
            println!(
                "{camera_name}, sun {elevation}: control unstitched vs stitched {:.2}; \
                 coarse stitched vs control stitched {:.2}; coarse unstitched vs control \
                 stitched {:.2}; coarse unstitched vs control unstitched {:.2}",
                d(&control_u, &control_s),
                d(&coarse_s, &control_s),
                d(&coarse_u, &control_s),
                d(&coarse_u, &control_u),
            );
            let (near, far, close) = deviation_by_distance(&coarse_u, &control_u, &camera);
            let (near_s, far_s, _) = deviation_by_distance(&coarse_s, &control_s, &camera);
            println!(
                "  unstitched: {near:.2} at the {close} samples within 2 px of the border's \
                 pixel, {far:.2} at the others; stitched: {near_s:.2} and {far_s:.2}"
            );
        }
    }
}

/// The tiles of `level` over longitudes `lon` and latitudes `lat`
/// (degrees, on the level's grid), as [`fans`].
fn block(level: u32, lon: (f64, f64), lat: (f64, f64)) -> Vec<(TileId, DecodedTileContent)> {
    let size = 180.0 / f64::from(1u32 << level);
    let xs = ((lon.0 + 180.0) / size).round() as u64..((lon.1 + 180.0) / size).round() as u64;
    let ys = ((lat.0 + 90.0) / size).round() as u64..((lat.1 + 90.0) / size).round() as u64;
    let ids: Vec<TileId> = ys
        .flat_map(|y| xs.clone().map(move |x| TileId::from_terrain(level, x, y)))
        .collect();
    fans(&ids, true, None)
}

/// **Measurement: a level change at the limb.** Seen from 25 000 km over
/// the equator at 55.5°W, north up: the limb runs down the picture's right
/// side near 22.5°E, and the equator across its middle row. North of it
/// level-5 fans from 0° to 45°E; south of it level-3 fans, or level-5 ones
/// for the control. Read: the silhouette (each row's outermost drawn
/// pixel) against the control's, near the border row; and the light's step
/// across the border row against the step inside each band, in the
/// geometry view and under the physical air, sun 20° and 45° from the east
/// at the limb.
#[test]
fn measure_a_level_change_at_the_limb() {
    let Some(gpu) = gpu() else { return };
    *FLAT_COLOUR.lock().expect("the colour") = [40, 70, 120];
    let lon_c = -55.5f64;
    let camera = Camera::above(lon_c.to_radians(), 0.0, 2.5e7, DVec3::Z, 28.0);
    let fine = block(5, (0.0, 45.0), (0.0, 11.25));
    let control = block(5, (0.0, 45.0), (-22.5, 0.0));
    let coarse = block(3, (0.0, 45.0), (-22.5, 0.0));
    let border_row = camera
        .pixel(ground(22.5f64.to_radians() - 0.3, 0.0, 0.0))
        .map(|p| p.1)
        .expect("the border in the picture");
    let rightmost = |p: &Picture, row: u32| {
        (0..SIZE)
            .rev()
            .find(|c| p.0[(row * SIZE + c) as usize] > 0.0)
            .unwrap_or(0) as i32
    };
    // The step across row `r` beyond what the slope either side carries,
    // the mean over the columns `cols`.
    let step_at = |p: &Picture, r: u32, cols: std::ops::Range<u32>| {
        let at = |row: u32, col: u32| p.0[(row * SIZE + col) as usize];
        let n = cols.len() as f32;
        cols.map(|c| {
            let across = at(r + 1, c) - at(r - 2, c);
            let carried = 0.5 * ((at(r - 2, c) - at(r - 5, c)) + (at(r + 4, c) - at(r + 1, c)));
            (across - carried).abs()
        })
        .sum::<f32>()
            / n
    };
    for elevation in [20f64, 45.0] {
        let light = sun(
            22.5f64.to_radians(),
            0.0,
            elevation.to_radians(),
            90f64.to_radians(),
        );
        for (view_name, params, air) in [("geometry", VIEWS[0].1, false), ("air", VIEWS[1].1, true)]
        {
            let view = camera.uniform(params, light);
            let sky = camera.sky(light);
            let seen = drawn(&gpu, &[&fine, &coarse], &camera, &view, air.then_some(&sky));
            let want = drawn(
                &gpu,
                &[&fine, &control],
                &camera,
                &view,
                air.then_some(&sky),
            );
            let limb = rightmost(&want, border_row);
            let cols = (limb - 60).max(8) as u32..(limb - 8) as u32;
            let (across, across_control) = (
                step_at(&seen, border_row, cols.clone()),
                step_at(&want, border_row, cols.clone()),
            );
            let inside = step_at(&seen, border_row - 12, cols.clone()).max(step_at(
                &seen,
                border_row + 12,
                cols.clone(),
            ));
            let mut silhouette = String::new();
            if !air {
                let rows = border_row - 10..border_row + 11;
                let moved: Vec<i32> = rows
                    .clone()
                    .map(|r| rightmost(&seen, r) - rightmost(&want, r))
                    .collect();
                silhouette = format!(
                    "; silhouette against the control, rows {} to {} (border {border_row}): {moved:?}",
                    rows.start, rows.end - 1
                );
            }
            println!(
                "sun {elevation}, {view_name}: limb at column {limb}; step across the border \
                 {across:.2}/255 (control {across_control:.2}), inside {inside:.2}{silhouette}"
            );
        }
    }
}

/// The largest departure of [`largest_deviation_inside`]'s samples, split
/// by how far each sample's pixel is from the border's pixel at its
/// latitude (the fine block's west side): within 2 pixels, and farther.
fn deviation_by_distance(seen: &Picture, want: &Picture, camera: &Camera) -> (f32, f32, usize) {
    let (mut near, mut far, mut close) = (0.0f32, 0.0f32, 0);
    for x in [16u64, 17] {
        for y in 16..20u64 {
            let r = rect_of(TileId::from_terrain(5, x, y));
            let west = rect_of(TileId::from_terrain(5, 16, y)).west;
            for (u, v) in [
                (0.5, 0.5),
                (0.08, 0.5),
                (0.92, 0.5),
                (0.5, 0.08),
                (0.5, 0.92),
                (0.08, 0.08),
                (0.08, 0.92),
                (0.92, 0.08),
                (0.92, 0.92),
            ] {
                let lat = r.south + v * r.height();
                let p = ground(r.west + u * r.width(), lat, 0.0);
                let (Some(px), Some(edge)) =
                    (camera.pixel(p), camera.pixel(ground(west, lat, 0.0)))
                else {
                    continue;
                };
                if let (Some(a), Some(b)) = (seen.at(camera, p), want.at(camera, p)) {
                    let d = (a - b).abs();
                    let apart = (px.0 as i64 - edge.0 as i64)
                        .abs()
                        .max((px.1 as i64 - edge.1 as i64).abs());
                    if apart <= 2 {
                        near = near.max(d);
                        close += 1;
                    } else {
                        far = far.max(d);
                    }
                }
            }
        }
    }
    (near, far, close)
}

/// **Diagnosis: which pixels carry the unstitched departure** under the
/// footprint reading: from afar, the geometry view, the fine block beside
/// the level-3 fan and beside its control, both unstitched.
#[test]
fn diagnose_the_unstitched_departure() {
    use tuile_core::seam::Footprint;
    let Some(gpu) = gpu() else { return };
    let t = TileId::from_terrain;
    let fine_ids: Vec<TileId> = (16..20u64)
        .flat_map(|y| (16..20u64).map(move |x| t(5, x, y)))
        .collect();
    let control_ids: Vec<TileId> = (16..20u64)
        .flat_map(|y| (12..16u64).map(move |x| t(5, x, y)))
        .collect();
    *FLAT_COLOUR.lock().expect("the colour") = [40, 70, 120];
    let fine = fans(&fine_ids, true, None);
    let control = fans(&control_ids, true, None);
    let coarse = fans(&[t(3, 3, 4)], true, None);
    let place = |id: TileId, fu: f64, fv: f64| {
        let r = rect_of(id);
        ground(r.west + fu * r.width(), r.south + fv * r.height(), 0.0)
    };
    for (camera_name, camera, lon, lat) in cameras() {
        for elevation in [45f64, 20.0] {
            let light = sun(lon, lat, elevation.to_radians(), 90f64.to_radians());
            let geometry = camera.uniform(VIEWS[0].1, light);
            let draw = |west: &[(TileId, DecodedTileContent)], stitched: bool| {
                drawn_as(&gpu, &[&fine, west], &camera, &geometry, None, stitched)
            };
            let (want, seen) = (draw(&control, false), draw(&coarse, false));
            let outline_of = |id: TileId| -> Option<Footprint> {
                [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]
                    .iter()
                    .map(|(u, v)| camera.projected(place(id, *u, *v)))
                    .collect::<Option<Vec<_>>>()
                    .map(Footprint)
            };
            let coarse_outline = outline_of(t(3, 3, 4));
            let border_px: Vec<glam::Vec2> = (0..=64)
                .filter_map(|k| {
                    let r = rect_of(t(5, 16, 16));
                    let lat0 = r.south;
                    let lat1 = rect_of(t(5, 16, 19)).north;
                    camera.projected(ground(r.west, lat0 + (lat1 - lat0) * k as f64 / 64.0, 0.0))
                })
                .collect();
            for x in [16u64, 17] {
                for y in 16..20u64 {
                    let id = t(5, x, y);
                    let Some(outline) = outline_of(id) else { continue };
                    for u in Footprint::PLACES {
                        for v in Footprint::PLACES {
                            let Some(at) = camera.projected(place(id, u, v)) else { continue };
                            let Some((col, row)) =
                                outline.pixel(at).filter(|(c, r)| *c < SIZE && *r < SIZE)
                            else {
                                continue;
                            };
                            let i = (row * SIZE + col) as usize;
                            let (a, b) = (seen.0[i], want.0[i]);
                            if a <= 0.0 || b <= 0.0 || (a - b).abs() < 1.0 {
                                continue;
                            }
                            let centre = glam::Vec2::new(col as f32 + 0.5, row as f32 + 0.5);
                            let to_border = border_px
                                .iter()
                                .map(|p| p.distance(centre))
                                .fold(f32::MAX, f32::min);
                            let edge = (0..4)
                                .map(|k| {
                                    let (p, q) = (outline.0[k], outline.0[(k + 1) % 4]);
                                    let d = q - p;
                                    let s = ((centre - p).dot(d) / d.length_squared()).clamp(0.0, 1.0);
                                    (p + d * s).distance(centre)
                                })
                                .fold(f32::MAX, f32::min);
                            let hood = |pic: &Picture| -> String {
                                (row - 2..=row + 2)
                                    .map(|r| {
                                        (col - 2..=col + 2)
                                            .map(|c| format!("{:5.1}", pic.0[(r * SIZE + c) as usize]))
                                            .collect::<Vec<_>>()
                                            .join(" ")
                                    })
                                    .collect::<Vec<_>>()
                                    .join(" / ")
                            };
                            println!(
                                "{camera_name}, sun {elevation}: tile 5/{x}/{y} at ({u},{v}) pixel ({col},{row}): \
                                 beside level 3 {a:.2}, beside control {b:.2}; centre {edge:.2} px inside the \
                                 tile's outline, {to_border:.2} px from the border line; inside the level-3 \
                                 tile's outline: {}; outline {:?}\n   level 3: {}\n   control: {}",
                                coarse_outline.as_ref().is_some_and(|o| o.holds(centre)),
                                outline.0,
                                hood(&seen),
                                hood(&want)
                            );
                        }
                    }
                }
            }
        }
    }
}
