// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **Where a fine tile meets a coarser one, the air reads the ground.**
//!
//! A fine tile's corner that falls on the middle of a coarser neighbour's
//! side was pinned onto that side, a chord: 30 km under the ground in the
//! middle of an 11.25° side, 122 km in the middle of a 22.5° one. The air
//! read its height from where the vertex is drawn, and read the ground
//! there as at the bottom of a hole: over a dark sea the veil of 100 km
//! more air, a square of light along the seam with an X through it from
//! the tile's centre. The finest tile with a vertex at a point now decides
//! it (`tuile_core::stitch`): the fine corner stays where its source put
//! it, the coarse side takes it, and a pin's lift is only its rounding.
//!
//! Minimal ocean tiles: level-5 fans (four triangles from a centre vertex)
//! east of the level-1 border at 90°W, and west of it the same ground as
//! level-5 fans (the control), four level-4 fans or one level-3 fan, and
//! the same level-4 and level-3 ground as the ellipsoid's own dense grid.

mod support;

use glam::{DVec3, Vec3, Vec4Swizzles};

use support::{exacts, gpu, mesh, Scripted};
use tuile_core::budget::FrameDeadline;
use tuile_core::content::DecodedTileContent;
use tuile_core::geo::{ecef_to_geodetic, geodetic_to_ecef, Geodetic, WGS84_A};
use tuile_core::seam::Footprint;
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
}

/// A picture's luminance, row by row, 1/255; 0 where nothing is drawn.
struct Picture(Vec<f32>);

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
/// with the geodetic vertical as its normals when `normals`; the tiles
/// coarser than level 5 the ellipsoid's own grid instead when `dense`.
struct Fans {
    normals: bool,
    /// The heights of the tiles of level 5 in column `.0`: its corners'
    /// and its centre's, metres.
    deep: Option<(u64, f64, f64)>,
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
/// control at level 5; four level-4 tiles and one level-3 tile, each as
/// fans and dense (the ellipsoid's own grid: a vertex at every fine corner
/// on the border, and more between).
#[allow(clippy::type_complexity)]
fn blocks() -> (
    Vec<(TileId, DecodedTileContent)>,
    [(&'static str, Vec<(TileId, DecodedTileContent)>); 5],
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
            (
                "level 4 dense",
                fans_as(
                    &[t(4, 6, 8), t(4, 7, 8), t(4, 6, 9), t(4, 7, 9)],
                    true,
                    None,
                    true,
                ),
            ),
            ("level 3 dense", fans_as(&[t(3, 3, 4)], true, None, true)),
        ],
    )
}

/// **(a) A point two tiles share carries one ground height, the
/// ground's.** The fine block planned with a level-4 and with a level-3
/// side across the border, each as fans and dense, as the engine plans it:
/// at every pin, the height the air reads — the pin's distance from the
/// Earth's centre and its lift — is the same in every tile that has the
/// point, and is the distance from the centre of the ground a source puts
/// there (the vertex of whichever tile has one at the point), to 5 cm;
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
        // The ground as the tiles' sources put it: their surface vertices,
        // the fine tiles' and the coarse side's.
        let sources: Vec<DVec3> = all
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
        for (((id, content), plan), own) in all.iter().zip(&plans).zip(&edges) {
            let origin = content.local_origin_ecef;
            let mesh = &content.meshes[0];
            let (drawn, lifts) = stitch::drawn_with_lifts(mesh, origin, plan);
            // How deep the tile's own side is where each pin is: its chord.
            for (side, pins) in plan.pins.iter().enumerate() {
                for pin in pins {
                    let posts = &own.sides[side];
                    let next = posts
                        .partition_point(|p| p.along <= pin.along)
                        .clamp(1, posts.len() - 1);
                    let (a, b) = (&posts[next - 1], &posts[next]);
                    let t = (pin.along - a.along) / (b.along - a.along).max(f32::MIN_POSITIVE);
                    let chord = Vec3::from(a.local).lerp(Vec3::from(b.local), t.clamp(0.0, 1.0));
                    deepest = deepest.min(ecef_to_geodetic(origin + chord.as_dvec3()).height);
                }
            }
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
        // A precondition of the fixture, not a claim of the stitch: it has
        // what it guards, pins where a tile's own side is a chord
        // kilometres under the ground (30 km and more on the fans,
        // 7.6 km between the dense level 4's vertices).
        assert!(
            deepest < -5.0e3,
            "{name}: no pin where a side is under the ground ({deepest:.0} m)"
        );
    }
}

/// The power of two at or above `x`.
fn power_of_two_above(x: f64) -> f64 {
    x.log2().ceil().exp2()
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

/// The largest deviation from the control over the border tiles (x 16) and
/// the row behind them (x 17), read one pixel at a time at each of
/// `Footprint::PLACES` across each tile, where its outline holds the whole
/// pixel (`tuile_core::seam::Footprint`, the film's reading too); a pixel
/// nothing is drawn at in either picture is not read.
fn largest_deviation(seen: &Picture, want: &Picture, camera: &Camera) -> f32 {
    let place = |id: TileId, fu: f64, fv: f64| {
        let r = rect_of(id);
        ground(r.west + fu * r.width(), r.south + fv * r.height(), 0.0)
    };
    let mut most = 0.0f32;
    for x in [16u64, 17] {
        for y in 16..20u64 {
            let id = TileId::from_terrain(5, x, y);
            let corners: Option<Vec<glam::Vec2>> = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]
                .iter()
                .map(|(u, v)| camera.projected(place(id, *u, *v)))
                .collect();
            let Some(outline) = corners.map(Footprint) else {
                continue;
            };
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
/// Against a level-4 and a level-3 side, each as fans and dense, the sun
/// 45° and 20° high, over a bright ground and over an ocean-dark one, from
/// above and from afar, every border tile and the row behind is compared
/// with the same tiles beside level-5 ones.
///
/// The bound, from above and from afar: the border tiles depart by no more
/// than the view without air does there, and 1/255 at least, plus half a
/// level. The pictures are read one pixel at a time (`largest_deviation`),
/// each quantised to whole sRGB levels on its own, so two departures can
/// differ by half a level without the air adding anything (lavapipe showed
/// 1.15 against a floor of 1.0).
///
/// While the coarsest tile at a point decided, the dense level-3 tile read
/// up to 22/255 off here: the fine tiles' corners took the lift of a fan's
/// chord, kilometres under the ground the dense tile states.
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
                    let bound = drawn_apart.max(1.0) + 0.5;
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
/// and 20°, from above and from afar: the geometry view within 1/255 of the
/// control (the pins' shared normals) — from afar too, where the fine
/// tiles drawn on a coarse side's chord read up to 5/255 off while the
/// coarsest tile at a point decided; under the closed-form air, the border
/// tiles no further from the control than the geometry view is, and 1/255
/// at least, plus a tenth.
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
                assert!(
                    drawn_apart <= 1.0,
                    "{name}, {camera_name}, sun {elevation}°, geometry: {drawn_apart:.2}/255 \
                     off the control"
                );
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

/// **(d) An ancestor standing in beside and under finer tiles moves none
/// of them, and leaves no ground undrawn.** The level-3 tile over the fine
/// block stands in for its level-5 tiles as they arrive — none, the
/// western half, all — and as they go again, level-5 ground all round it
/// drawn throughout: one pump, one frame each, seen from above in the
/// geometry view. In every frame no pixel the block's tiles hold whole is
/// left undrawn. Between two frames, no vertex of a level-5 tile drawn in
/// both moves (as the engine plans the set the pump stitches: the tiles
/// drawn exact and the ancestor) by more than a shared point's rounding,
/// on a grid as coarse as the ancestor's own `f32` places; and where the
/// ancestor is drawn, its side has every vertex the fine tiles have on it,
/// where they have it.
#[test]
fn an_ancestor_standing_in_moves_no_finer_tile_and_leaves_no_hole() {
    use support::{exact, fallback};
    let t = TileId::from_terrain;
    let ancestor = t(3, 4, 4);
    let fine_ids: Vec<TileId> = (16..20u64)
        .flat_map(|y| (16..20u64).map(move |x| t(5, x, y)))
        .collect();
    // Level-5 ground all round the block, so that every pixel of it has
    // ground drawn on each side.
    let control_ids: Vec<TileId> = (12..24u64)
        .flat_map(|y| (12..24u64).map(move |x| t(5, x, y)))
        .filter(|id| !fine_ids.contains(id))
        .collect();
    let fine = fans(&fine_ids, true, None);
    let control = fans(&control_ids, true, None);
    let coarse = fans(&[ancestor], true, None);
    let all: Vec<&(TileId, DecodedTileContent)> =
        fine.iter().chain(&control).chain(&coarse).collect();
    let content = |id: TileId| &all.iter().find(|(i, _)| *i == id).expect("made").1;
    let west_half: Vec<TileId> = fine_ids
        .iter()
        .copied()
        .filter(|id| id.terrain_coord().1 < 18)
        .collect();
    let frames: [(&str, Vec<TileId>); 5] = [
        ("none arrived", Vec::new()),
        ("the western half arrived", west_half.clone()),
        ("all arrived", fine_ids.clone()),
        ("the eastern half gone", west_half),
        ("all gone", Vec::new()),
    ];
    // The set the pump stitches, as the engine plans it: each tile drawn,
    // where its vertices are drawn, by texture coordinate.
    type Placed = std::collections::HashMap<TileId, Vec<([u32; 2], DVec3)>>;
    let planned = |drawn: &[TileId]| -> Placed {
        let edges: Vec<stitch::Edges> = drawn
            .iter()
            .map(|id| stitch::Edges::of(content(*id)))
            .collect();
        let tiles: Vec<stitch::Tile<'_>> = drawn
            .iter()
            .zip(&edges)
            .map(|(id, edges)| {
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
        drawn
            .iter()
            .zip(stitch::plan(&tiles, (2, 1), stitch::BAND))
            .map(|(id, plan)| {
                let shown = stitch::displaced(content(*id), &plan, stitch::BAND, 1.0);
                let origin = shown.local_origin_ecef;
                let mesh = &shown.meshes[0];
                let uvs = mesh.uvs.as_ref().expect("uvs");
                let placed = mesh
                    .positions
                    .iter()
                    .zip(uvs)
                    .map(|(p, uv)| (uv.map(f32::to_bits), origin + Vec3::from(*p).as_dvec3()))
                    .collect();
                (*id, placed)
            })
            .collect()
    };
    // A point tiles share is put on a grid on which it is exact in `f32`
    // about every origin touching it (`stitch::Pin`): with the ancestor
    // there, the power of two at or above 1/2²³ of the way to the
    // ancestor's origin — 0.125 m here. Rounding to the nearest node of a
    // grid of step g moves a point by at most g/2 on each of three axes,
    // (√3/2)·g. Between a frame where the ancestor touches a fine vertex and
    // one where it does not, the vertex is rounded once on its own finer
    // grid and once on the ancestor's: the two places are at most
    // (√3/2)·(g_fine + g) ≤ √3·g apart. That is the bound, derived, not
    // fitted: 0.22 m against the 0.14 m measured.
    let ancestor_grid = |at: DVec3| {
        let far = (at - content(ancestor).local_origin_ecef)
            .abs()
            .max_element();
        power_of_two_above(far / f64::from(1u32 << 23))
    };
    let mut failed = Vec::new();
    let mut last: Option<Placed> = None;
    for (name, arrived) in &frames {
        let standing_in = arrived.len() < fine_ids.len();
        let mut drawn: Vec<TileId> = control_ids.iter().chain(arrived).copied().collect();
        if standing_in {
            drawn.push(ancestor);
        }
        let now = planned(&drawn);
        if let Some(was) = &last {
            for id in arrived {
                let (Some(a), Some(b)) = (was.get(id), now.get(id)) else {
                    continue;
                };
                let moved = a
                    .iter()
                    .filter_map(|(uv, pa)| {
                        let pb = b.iter().find(|(u, _)| u == uv)?.1;
                        let rounding = ancestor_grid(*pa) * 3.0f64.sqrt();
                        ((pb - *pa).length() > rounding).then_some((pb - *pa).length())
                    })
                    .fold(0.0f64, f64::max);
                if moved > 0.0 {
                    failed.push(format!("{name}: a vertex of {id:?} moved {moved:.4} m"));
                }
            }
        }
        if standing_in {
            // Every vertex an arrived tile has on the ancestor's sides is a
            // vertex of the ancestor's, at the same place.
            let theirs = &now[&ancestor];
            let r = rect_of(ancestor);
            for id in arrived {
                for (_, p) in &now[id] {
                    let g = ecef_to_geodetic(*p);
                    let on_side = [
                        (g.lon - r.west).abs(),
                        (g.lon - r.east).abs(),
                        (g.lat - r.south).abs(),
                        (g.lat - r.north).abs(),
                    ]
                    .iter()
                    .any(|d| *d < 1.0e-9);
                    if on_side
                        && g.height > -1.0e5
                        && !theirs.iter().any(|(_, q)| (*q - *p).length() < 1.0e-3)
                    {
                        failed.push(format!(
                            "{name}: the ancestor's side misses a vertex of {id:?}"
                        ));
                    }
                }
            }
        }
        last = Some(now);
    }
    // The pictures: one pump through the frames.
    if let Some(gpu) = gpu() {
        let (camera_name, camera, lon, lat) = cameras().remove(0);
        let light = sun(lon, lat, 45f64.to_radians(), 90f64.to_radians());
        let view = camera.uniform(VIEWS[0].1, light);
        let mut pump = ContentPump::new(camera.eye);
        pump.set_stitching(Some(tuile_wgpu::Morphing::AtOnce));
        let mut sent: Vec<TileId> = Vec::new();
        for (generation, (name, arrived)) in frames.iter().enumerate() {
            let mut items: Vec<_> = control_ids
                .iter()
                .chain(arrived)
                .map(|id| exact(*id))
                .collect();
            let waiting: Vec<TileId> = fine_ids
                .iter()
                .copied()
                .filter(|id| !arrived.contains(id))
                .collect();
            if !waiting.is_empty() {
                items.push(fallback(ancestor, &waiting));
            }
            let mut messages = Vec::new();
            for id in control_ids.iter().chain(arrived).chain([&ancestor]) {
                if !sent.contains(id) {
                    messages.push(mesh(*id, 1, content(*id).clone()));
                    sent.push(*id);
                }
            }
            messages.push(support::select(items, generation as u64 + 1));
            pump.pump(&mut Scripted::new(messages), &gpu, FrameDeadline::UNBOUNDED);
            let picture = picture_under(&gpu, &mut pump, camera.eye, &view, None);
            let mut holes = 0usize;
            for id in &fine_ids {
                let r = rect_of(*id);
                let corners: Option<Vec<glam::Vec2>> =
                    [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]
                        .iter()
                        .map(|(u, v)| {
                            camera.projected(ground(
                                r.west + u * r.width(),
                                r.south + v * r.height(),
                                0.0,
                            ))
                        })
                        .collect();
                let Some(outline) = corners.map(Footprint) else {
                    continue;
                };
                for row in 0..SIZE {
                    for col in 0..SIZE {
                        let at = glam::Vec2::new(col as f32 + 0.5, row as f32 + 0.5);
                        if outline.pixel(at).is_some()
                            && picture.0[(row * SIZE + col) as usize] <= 0.0
                        {
                            holes += 1;
                        }
                    }
                }
            }
            if holes > 0 {
                failed.push(format!(
                    "{name}, {camera_name}: {holes} pixels left undrawn"
                ));
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("; "));
}
