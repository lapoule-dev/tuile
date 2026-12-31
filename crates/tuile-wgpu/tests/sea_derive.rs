// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The sea texture a drape derives over its tile's water mask from the
//! imagery it carries (`tuile_sea::derive_wgsl`), worn by the tile dressed
//! with it: the waterline is the imagery's within a band about the mask's,
//! the depth leaves the beach gently and follows the water's colour, land
//! along the waterline borrows the sea's colour, the same drape derives the
//! same bytes twice, and a tile standing in for finer ones in an ancestor's
//! drape wears that drape's sea through the same uv transform.

use super::support;

use glam::{DVec3, Mat4};
use support::{gpu, painted, whole_drape};
use tuile_core::budget::{ResourceId, TileId, UvTransform};
use tuile_core::content::{DecodedMesh, DecodedTileContent, MaterialDesc};
use tuile_core::ground::WaterMask;
use tuile_sea::SeaNeighbour;
use tuile_sea::DERIVED_SIDE_COARSE as SIDE;
use tuile_wgpu::{prepare, prepare_drape, GpuContext, Levels, PreparedDrape, PreparedTile};

/// Five kilometres across: a quad is no tile of the quadtree, so it derives
/// at the coarse side, 256 texels, nineteen and a half metres each.
const HALF: f32 = 2_500.0;
const ORIGIN: DVec3 = DVec3::new(0.0, 0.0, 6_400_000.0);
const MASK_SIDE: u32 = 32;

/// Where the imagery changes, as a share of the tile west to east: sand,
/// then a lagoon the mask calls land, a strip of sand the mask calls water,
/// the lagoon again, then deep water. The mask's shoreline is at a half.
const LAGOON_FROM: f32 = 0.46;
const SAND_STRIP: (f32, f32) = (0.50, 0.52);
const DEEP_FROM: f32 = 0.60;
const SAND: [u8; 3] = [210, 200, 170];
/// Darker than a bright lagoon on purpose: five metres by its colour, so
/// the shore's cap is seen to bite under it.
const LAGOON: [u8; 3] = [80, 120, 160];
const DEEP: [u8; 3] = [20, 60, 120];

/// A flat quad in the local XY plane, u east, v south, west half land in
/// its mask and east half water.
fn coast() -> DecodedTileContent {
    let coverage: Vec<u8> = (0..MASK_SIDE * MASK_SIDE)
        .map(|i| {
            if i % MASK_SIDE < MASK_SIDE / 2 {
                WaterMask::LAND
            } else {
                WaterMask::WATER
            }
        })
        .collect();
    DecodedTileContent {
        points: Vec::new(),
        shed: Vec::new(),
        apart: None,
        water: Some(WaterMask::grid(MASK_SIDE, coverage).expect("a grid")),
        withheld_drape: None,
        copyright: None,
        meshes: vec![DecodedMesh {
            bound: None,
            positions: vec![
                [-HALF, HALF, 0.0],
                [HALF, HALF, 0.0],
                [-HALF, -HALF, 0.0],
                [HALF, -HALF, 0.0],
            ],
            normals: Some(vec![[0.0, 0.0, 1.0]; 4]),
            uvs: Some(vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]]),
            indices: vec![0, 2, 1, 1, 2, 3],
            material: MaterialDesc {
                base_color_factor: [1.0; 4],
                base_color_texture: None,
                unlit: false,
            },
        }],
        textures: Vec::new(),
        imagery: Vec::new(),
        local_origin_ecef: ORIGIN,
        transform_local: Mat4::IDENTITY,
    }
}

fn imagery_at(u: f32) -> [u8; 3] {
    if u < LAGOON_FROM || (u >= SAND_STRIP.0 && u < SAND_STRIP.1) {
        SAND
    } else if u < DEEP_FROM {
        LAGOON
    } else {
        DEEP
    }
}

/// A drape of the imagery above over `id`, or — `with_imagery` false — a
/// drape carrying no imagery tile at all, which derives from the mask alone.
fn drape_of(gpu: &GpuContext, id: TileId, with_imagery: bool) -> (ResourceId, PreparedDrape) {
    let texture = painted(gpu, 256, 256, |x, _| {
        let [r, g, b] = imagery_at((x as f32 + 0.5) / 256.0);
        [r, g, b, 255]
    });
    let mut content = whole_drape(id, 5, texture);
    if !with_imagery {
        content.tiles.clear();
    }
    let resource = ResourceId::drape(id, content.layer, content.level);
    (resource, prepare_drape(gpu, &content))
}

/// A tile twenty kilometres across that is all water, and a drape of deep
/// water's colour over it: a far tile of the open sea, which derives at
/// the open side — sixty-four texels, three hundred metres each.
const OPEN_HALF: f32 = 10_000.0;
fn open_sea() -> DecodedTileContent {
    let mut content = coast();
    content.water = Some(WaterMask::Uniform(WaterMask::WATER));
    for p in &mut content.meshes[0].positions {
        p[0] = p[0].signum() * OPEN_HALF;
        p[1] = p[1].signum() * OPEN_HALF;
    }
    content
}

fn drape_deep(gpu: &GpuContext, id: TileId) -> (ResourceId, PreparedDrape) {
    let texture = painted(gpu, 256, 256, |_, _| [DEEP[0], DEEP[1], DEEP[2], 255]);
    let content = whole_drape(id, 5, texture);
    let resource = ResourceId::drape(id, content.layer, content.level);
    (resource, prepare_drape(gpu, &content))
}

/// A drape of imagery that is black everywhere over `id`: what Bing serves
/// over the open sea at many levels.
fn drape_black(gpu: &GpuContext, id: TileId) -> (ResourceId, PreparedDrape) {
    let texture = painted(gpu, 256, 256, |_, _| [0, 0, 0, 255]);
    let content = whole_drape(id, 5, texture);
    let resource = ResourceId::drape(id, content.layer, content.level);
    (resource, prepare_drape(gpu, &content))
}

/// The tile, dressed with a drape of the imagery above whose sea was
/// derived over it, and that sea read back: RGBA8, `SIDE` square.
fn derived(gpu: &GpuContext, with_imagery: bool) -> (PreparedTile, Vec<u8>) {
    let mut tile = prepare(gpu, &coast(), ORIGIN);
    let (resource, drape) = drape_of(gpu, TileId::from_terrain(5, 3, 7), with_imagery);
    let charged = drape.derive_sea(gpu, &tile, [None; 4]);
    assert_eq!(
        charged,
        (SIDE * SIDE * 4 + SIDE * SIDE) as isize,
        "charged once, at the coarse side, the gain level with it"
    );
    assert_eq!(
        drape.derive_sea(gpu, &tile, [None; 4]),
        0,
        "and never again"
    );
    tile.dress(
        gpu,
        &[(resource, &drape, UvTransform::IDENTITY)],
        Levels::default(),
    );
    let texture = tile
        .sea_texture()
        .expect("a derived sea texture on a device with compute");
    assert_eq!(texture.width(), SIDE, "a quad is no tile: the coarse side");
    let bytes = read_back(gpu, texture);
    (tile, bytes)
}

fn read_back(gpu: &GpuContext, texture: &wgpu::Texture) -> Vec<u8> {
    read_back_level(gpu, texture, 0)
}

/// The texture's `level` read back: RGBA8, its side square — the gain
/// level, 1, at half the side.
fn read_back_level(gpu: &GpuContext, texture: &wgpu::Texture, level: u32) -> Vec<u8> {
    let side = (texture.width() >> level).max(1);
    let bytes_per_row = side * 4;
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("sea derive readback"),
        size: u64::from(bytes_per_row * side),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: level,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(side),
            },
        },
        wgpu::Extent3d {
            width: side,
            height: side,
            depth_or_array_layers: 1,
        },
    );
    gpu.queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.expect("map readback"));
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    slice.get_mapped_range().expect("map range").to_vec()
}

/// The texel at `u` across, on the middle row.
fn texel(bytes: &[u8], u: f32) -> [u8; 4] {
    let x = ((u * SIDE as f32) as u32).min(SIDE - 1);
    let i = ((SIDE / 2 * SIDE + x) * 4) as usize;
    [bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]
}

/// The gain the gain level (`read_back_level(.., 1)`) encodes at `u`
/// across, on its middle row: `sea_gain_of` in sea.wgsl.
fn gain_at(level: &[u8], u: f32) -> [f32; 3] {
    let side = SIDE / 2;
    let x = ((u * side as f32) as u32).min(side - 1);
    let i = ((side / 2 * side + x) * 4) as usize;
    let of = |b: u8| 2f32.powf((f32::from(b) - 127.0) / 127.0);
    [of(level[i]), of(level[i + 1]), of(level[i + 2])]
}

/// The alpha under which a texel is land, as a byte: `SEA_SHORE_ALPHA` in
/// sea.wgsl. The waterline is a ramp about it, so a land texel at the
/// water's edge is under it, not at zero.
const SHORE: u8 = 31;

/// The depth a texel's alpha says, metres: `sea_depth_of` in sea.wgsl.
fn depth_of(a: u8) -> f32 {
    if a < SHORE {
        return -1.0;
    }
    0.1 * 2000f32.powf((f32::from(a) - 1.0) / 254.0)
}

fn close(c: [u8; 4], to: [u8; 3], tolerance: u8) -> bool {
    c[0].abs_diff(to[0]) <= tolerance
        && c[1].abs_diff(to[1]) <= tolerance
        && c[2].abs_diff(to[2]) <= tolerance
}

#[test]
fn the_waterline_is_the_imagerys_within_the_band_about_the_masks() {
    let Some(gpu) = gpu() else { return };
    let (_tile, bytes) = derived(&gpu, true);
    // Well inside the mask's land: land, whatever the imagery.
    assert_eq!(texel(&bytes, 0.20)[3], 0, "sand far from the shore is land");
    // The lagoon the mask called land, within the band: water, shallow, the
    // lagoon's own colour.
    let lagoon = texel(&bytes, 0.48);
    let d = depth_of(lagoon[3]);
    assert!(
        d > 0.0 && d < 8.0,
        "the lagoon is shallow water: {lagoon:?} = {d} m"
    );
    assert!(
        close(lagoon, LAGOON, 12),
        "the lagoon keeps its colour: {lagoon:?}"
    );
    // The strip of sand the mask called water, within the band: land, and
    // it borrows the water's colour so the filtered texture stays the sea's.
    let strip = texel(&bytes, 0.51);
    assert!(strip[3] < SHORE, "sand within the band is land: {strip:?}");
    assert!(
        close(strip, LAGOON, 30),
        "land at the waterline borrows the water's colour: {strip:?}"
    );
    // Past the band the mask decides, and the colour says the depth: the
    // deep blue reads deep.
    let deep = texel(&bytes, 0.85);
    let d = depth_of(deep[3]);
    assert!(d > 20.0, "deep blue water is deep: {deep:?} = {d} m");
    assert!(
        close(deep, DEEP, 12),
        "deep water keeps its colour: {deep:?}"
    );
}

#[test]
fn the_depth_leaves_the_beach_gently() {
    let Some(gpu) = gpu() else { return };
    let (_tile, bytes) = derived(&gpu, true);
    // The first water texel east of the sand strip is less than a metre
    // and a half deep whatever its colour says; a hundred metres on it is
    // not, and it only gets deeper to the lagoon's edge.
    let at = |x: u32| depth_of(texel(&bytes, (x as f32 + 0.5) / SIDE as f32)[3]);
    let strip_end = (SAND_STRIP.1 * SIDE as f32) as u32;
    let first = (strip_end - 2..strip_end + 3)
        .find(|x| at(*x) > 0.0)
        .expect("water east of the sand strip");
    assert_eq!(at(first - 1), -1.0, "and sand west of it");
    assert!(
        at(first) > 0.0 && at(first) <= 1.3,
        "a texel from the shore: {} m",
        at(first)
    );
    assert!(
        at(first + 5) > 2.0 * at(first),
        "deeper five texels on: {} then {}",
        at(first),
        at(first + 5)
    );
}

#[test]
fn without_imagery_the_mask_alone_gives_a_shore_that_deepens_to_open_water() {
    let Some(gpu) = gpu() else { return };
    let (_tile, bytes) = derived(&gpu, false);
    assert_eq!(texel(&bytes, 0.3)[3], 0);
    let near = depth_of(texel(&bytes, 0.505)[3]);
    let mid = depth_of(texel(&bytes, 0.53)[3]);
    let far = depth_of(texel(&bytes, 0.95)[3]);
    assert!(
        near > 0.0 && near < mid && mid < far,
        "deepening: {near} {mid} {far}"
    );
    assert!(far > 100.0, "open water without imagery is deep: {far}");
    let c = texel(&bytes, 0.7);
    assert_eq!([c[0], c[1], c[2]], [0, 0, 0], "no imagery, no local colour");
}

#[test]
fn open_water_at_coarse_texels_is_as_deep_as_its_colour_says() {
    let Some(gpu) = gpu() else { return };
    let mut tile = prepare(&gpu, &open_sea(), ORIGIN);
    let (resource, drape) = drape_deep(&gpu, TileId::from_terrain(5, 3, 7));
    drape.derive_sea(&gpu, &tile, [None; 4]);
    tile.dress(
        &gpu,
        &[(resource, &drape, UvTransform::IDENTITY)],
        Levels::default(),
    );
    let texture = tile.sea_texture().expect("a derived sea texture");
    let side = texture.width();
    assert_eq!(
        side,
        tuile_sea::DERIVED_SIDE_OPEN,
        "all water: the open side"
    );
    let bytes = read_back(&gpu, texture);
    // The waterline's ramp held every texel of the open sea, three
    // hundred metres each and no shore within the farthest ring, to a
    // metre and a half: the swell dead over the whole tile, and the sea
    // beside a tile with a shore a patchwork of squares.
    let depth_at = |x: u32, y: u32| depth_of(bytes[((y * side + x) * 4 + 3) as usize]);
    let said = {
        // `sea_depth_of_colour` in derive.wgsl, of the deep water's green.
        let t = ((f32::from(DEEP[1]) - 15.0) / 155.0).clamp(0.0, 1.0);
        150.0 * (1.0f32 / 150.0).powf(t)
    };
    for (x, y) in [
        (0, 0),
        (side / 2, side / 2),
        (side - 1, side - 1),
        (3, side / 3),
    ] {
        let depth = depth_at(x, y);
        assert!(
            (depth - said).abs() < said * 0.1,
            "the depth the colour says, {said:.1} m, at ({x}, {y}): {depth:.1} m"
        );
    }
}

#[test]
fn the_same_tile_derives_the_same_bytes() {
    let Some(gpu) = gpu() else { return };
    let (_a, first) = derived(&gpu, true);
    let (_b, second) = derived(&gpu, true);
    assert_eq!(first, second);
}

#[test]
fn a_tile_standing_in_wears_its_ancestors_sea_through_the_same_transform() {
    let Some(gpu) = gpu() else { return };
    // The ancestor, its drape and the sea derived over it.
    let mut ancestor = prepare(&gpu, &coast(), ORIGIN);
    let (resource, drape) = drape_of(&gpu, TileId::from_terrain(5, 3, 7), true);
    drape.derive_sea(&gpu, &ancestor, [None; 4]);
    ancestor.dress(
        &gpu,
        &[(resource, &drape, UvTransform::IDENTITY)],
        Levels::default(),
    );
    // A finer tile with water of its own, dressed with the ancestor's drape
    // through the transform into its quadrant: it wears the ancestor's sea
    // — the very texture — not one of its own, and nothing more is charged.
    let mut finer = prepare(&gpu, &coast(), ORIGIN);
    let quadrant = UvTransform {
        scale: [0.5, 0.5],
        offset: [0.5, 0.0],
    };
    finer.dress(&gpu, &[(resource, &drape, quadrant)], Levels::default());
    let (a, b) = (
        ancestor.sea_texture().expect("the ancestor's sea"),
        finer.sea_texture().expect("the stand-in's sea"),
    );
    assert!(std::ptr::eq(a, b), "one texture, worn by both");
    assert_eq!(drape.sea_bytes(), (SIDE * SIDE * 4 + SIDE * SIDE) as usize);
    // Undressed, it wears none.
    finer.undress(&gpu);
    assert!(finer.sea_texture().is_none());
}

/// A tile of open sea — a uniform mask, one texel across — under black
/// imagery, with a land neighbour lent: the band about the shoreline is
/// two texels of a full grid, so the tile stays water but for its very
/// edge. Measured against the mask's one texel, the band was the tile
/// twice over, every texel saw the neighbour's land, and the black imagery
/// made the whole tile land.
#[test]
fn open_sea_under_black_imagery_stays_water_beside_a_land_neighbour() {
    let Some(gpu) = gpu() else { return };
    let mut open = coast();
    open.water = Some(WaterMask::Uniform(WaterMask::WATER));
    let mut tile = prepare(&gpu, &open, ORIGIN);
    let mut shore = coast();
    shore.water = Some(WaterMask::Uniform(WaterMask::LAND));
    let land = prepare(&gpu, &shore, ORIGIN);
    let id = TileId::from_terrain(5, 3, 7);
    let (resource, drape) = drape_black(&gpu, id);
    let east = [None, Some((&land, SeaNeighbour::WHOLE)), None, None];
    drape.derive_sea(&gpu, &tile, east);
    tile.dress(
        &gpu,
        &[(resource, &drape, UvTransform::IDENTITY)],
        Levels::default(),
    );
    let texture = tile.sea_texture().expect("a sea");
    let side = texture.width();
    let bytes = read_back(&gpu, texture);
    for u in [0.1f32, 0.5, 0.9] {
        let x = ((u * side as f32) as u32).min(side - 1);
        let i = ((side / 2 * side + x) * 4) as usize;
        assert!(
            bytes[i + 3] > 0,
            "open sea is water at {u}: {:?}",
            &bytes[i..i + 4]
        );
    }
}

#[test]
fn a_drape_whose_tile_is_all_land_has_no_sea() {
    let Some(gpu) = gpu() else { return };
    let mut content = coast();
    content.water = Some(WaterMask::Uniform(WaterMask::LAND));
    let mut tile = prepare(&gpu, &content, ORIGIN);
    let (resource, drape) = drape_of(&gpu, TileId::from_terrain(5, 3, 7), true);
    assert_eq!(drape.derive_sea(&gpu, &tile, [None; 4]), 0);
    assert_eq!(drape.sea_bytes(), 0);
    tile.dress(
        &gpu,
        &[(resource, &drape, UvTransform::IDENTITY)],
        Levels::default(),
    );
    assert!(tile.sea_texture().is_none());
}

#[test]
fn a_shore_just_past_the_edge_is_seen_through_the_neighbours_mask() {
    let Some(gpu) = gpu() else { return };
    let id = TileId::from_terrain(5, 3, 7);
    // Deep blue water to the tile's east edge; the tile past it all land.
    let mut tile = prepare(&gpu, &coast(), ORIGIN);
    let mut land = coast();
    land.water = Some(WaterMask::Uniform(WaterMask::LAND));
    let land = prepare(&gpu, &land, ORIGIN);
    let (resource, drape) = drape_of(&gpu, id, true);
    // Without the neighbour the water at the edge is as deep as its colour.
    drape.derive_sea(&gpu, &tile, [None; 4]);
    assert_eq!(drape.sea_lacking(), 0b1111);
    tile.dress(
        &gpu,
        &[(resource, &drape, UvTransform::IDENTITY)],
        Levels::default(),
    );
    let alone = read_back(&gpu, tile.sea_texture().expect("a sea"));
    let at_edge = |bytes: &[u8]| depth_of(texel(bytes, 0.995)[3]);
    assert!(
        at_edge(&alone) > 20.0,
        "deep to the edge, alone: {} m",
        at_edge(&alone)
    );
    // With the east neighbour lent, the shore is a texel past the edge and
    // the sea bed leaves it gently; the other sides are still lacking.
    let east = [None, Some((&land, SeaNeighbour::WHOLE)), None, None];
    let delta = drape.derive_sea(&gpu, &tile, east);
    assert_eq!(
        delta, 0,
        "the same side derived again: nothing more charged"
    );
    assert_eq!(drape.sea_lacking(), 0b1101);
    tile.dress(
        &gpu,
        &[(resource, &drape, UvTransform::IDENTITY)],
        Levels::default(),
    );
    let lent = read_back(&gpu, tile.sea_texture().expect("a sea"));
    assert!(
        at_edge(&lent) > 0.0 && at_edge(&lent) < 3.0,
        "shallow at the edge with the neighbour lent: {} m",
        at_edge(&lent)
    );
    // Well inside, nothing changed.
    assert_eq!(texel(&lent, 0.7), texel(&alone, 0.7));
    // Asked again with the same neighbours, nothing is derived.
    assert_eq!(drape.derive_sea(&gpu, &tile, east), 0);
}

/// Darker than the lagoon by the same share in every channel: the same
/// water under another acquisition — a fifth under, as an acquisition
/// differs; past a third the match fades out, the difference being a
/// reef's, not a tone's.
const DARK: [u8; 3] = [64, 96, 128];

/// A drape of one colour everywhere over `id`.
fn drape_tinted(gpu: &GpuContext, id: TileId, [r, g, b]: [u8; 3]) -> (ResourceId, PreparedDrape) {
    let texture = painted(gpu, 256, 256, |_, _| [r, g, b, 255]);
    let content = whole_drape(id, 5, texture);
    let resource = ResourceId::drape(id, content.layer, content.level);
    (resource, prepare_drape(gpu, &content))
}

/// Two tiles of the same water under two acquisitions, the west one
/// darker: derived alone, each keeps its tone to its edge, and the edge
/// between them is a step. With the east tile's sea lent, the west tile's
/// colour is read across the edge and its tone matched to the east's: at
/// the edge the two agree, a ramp in the west tile is its own again, and
/// the depth read off the colour follows. Derived the other way round, the
/// east tile reads its own tone past the edge and moves nothing.
#[test]
fn the_tone_is_matched_to_a_neighbour_whose_sea_lends_its_colour() {
    let Some(gpu) = gpu() else { return };
    // The west tile as `coast`, land then water; the east tile mirrored,
    // water then land, so that the two meet on water.
    let mut mirrored = coast();
    let coverage: Vec<u8> = (0..MASK_SIDE * MASK_SIDE)
        .map(|i| {
            if i % MASK_SIDE < MASK_SIDE / 2 {
                WaterMask::WATER
            } else {
                WaterMask::LAND
            }
        })
        .collect();
    mirrored.water = Some(WaterMask::grid(MASK_SIDE, coverage).expect("a grid"));
    let mut west = prepare(&gpu, &coast(), ORIGIN);
    let mut east = prepare(&gpu, &mirrored, ORIGIN);
    let (west_resource, west_drape) = drape_tinted(&gpu, TileId::from_terrain(5, 3, 7), DARK);
    let (east_resource, east_drape) = drape_tinted(&gpu, TileId::from_terrain(5, 4, 7), LAGOON);
    // The east tile derived alone and dressed: it wears its sea.
    east_drape.derive_sea(&gpu, &east, [None; 4]);
    east.dress(
        &gpu,
        &[(east_resource, &east_drape, UvTransform::IDENTITY)],
        Levels::default(),
    );
    let east_alone = read_back(&gpu, east.sea_texture().expect("a sea"));
    // The west tile derived without it: dark to its edge.
    west_drape.derive_sea(&gpu, &west, [None; 4]);
    west.dress(
        &gpu,
        &[(west_resource, &west_drape, UvTransform::IDENTITY)],
        Levels::default(),
    );
    let alone = read_back(&gpu, west.sea_texture().expect("a sea"));
    assert!(
        close(texel(&alone, 0.995), DARK, 6),
        "dark to the edge alone: {:?}",
        texel(&alone, 0.995)
    );
    // With the east tile lent, the edge takes the east's tone, the tile
    // well inside keeps its own, and the east side no longer lacks.
    let lent = [None, Some((&east, SeaNeighbour::WHOLE)), None, None];
    west_drape.derive_sea(&gpu, &west, lent);
    assert_eq!(west_drape.sea_lacking(), 0b1101);
    west.dress(
        &gpu,
        &[(west_resource, &west_drape, UvTransform::IDENTITY)],
        Levels::default(),
    );
    let matched = read_back(&gpu, west.sea_texture().expect("a sea"));
    assert!(
        close(texel(&matched, 0.995), LAGOON, 8),
        "the east's tone at the edge: {:?}",
        texel(&matched, 0.995)
    );
    assert!(
        close(texel(&matched, 0.7), DARK, 6),
        "its own well inside: {:?}",
        texel(&matched, 0.7)
    );
    let depth = |bytes: &[u8], u: f32| depth_of(texel(bytes, u)[3]);
    assert!(
        depth(&matched, 0.995) < 8.0 && depth(&matched, 0.7) > 1.5 * depth(&matched, 0.995),
        "a lagoon's depth at the edge, deeper inside: {} m, {} m",
        depth(&matched, 0.995),
        depth(&matched, 0.7)
    );
    // The gain level says by how much: the lagoon over the dark at the
    // edge — its last texel a texel and a half in, a little down the ramp
    // — one well inside: what the imagery seen through the water is read
    // by.
    let level = read_back_level(&gpu, west.sea_texture().expect("a sea"), 1);
    let at_edge = gain_at(&level, 0.999);
    let inside = gain_at(&level, 0.7);
    for c in 0..3 {
        let expected = f32::from(LAGOON[c]) / f32::from(DARK[c]);
        assert!(
            at_edge[c] > expected * 0.85 && at_edge[c] < expected + 0.02,
            "the gain at the edge: {at_edge:?}, the lagoon over the dark {expected}"
        );
        assert!((inside[c] - 1.0).abs() < 0.01, "one inside: {inside:?}");
    }
    // Asked again with the same neighbours, nothing is derived.
    assert_eq!(west_drape.derive_sea(&gpu, &west, lent), 0);
    // The east tile, derived again with the west lent: its own tone past
    // the edge, nothing moved.
    east_drape.derive_sea(
        &gpu,
        &east,
        [Some((&west, SeaNeighbour::WHOLE)), None, None, None],
    );
    assert_eq!(east_drape.sea_lacking(), 0b1110);
    east.dress(
        &gpu,
        &[(east_resource, &east_drape, UvTransform::IDENTITY)],
        Levels::default(),
    );
    let east_matched = read_back(&gpu, east.sea_texture().expect("a sea"));
    let was = texel(&east_alone, 0.005);
    assert!(
        close(texel(&east_matched, 0.005), [was[0], was[1], was[2]], 4),
        "the east keeps its tone at the edge: {:?} was {:?}",
        texel(&east_matched, 0.005),
        was
    );
}

/// A session's turn on a scripted stream: the messages handed in, two
/// frames pumped and resolved.
fn turn(
    gpu: &GpuContext,
    pump: &mut tuile_wgpu::ContentPump,
    stream: &mut support::Scripted,
    messages: impl IntoIterator<Item = tuile_core::protocol::ServerMessage>,
) {
    use tuile_core::budget::FrameDeadline;
    stream.inbox.extend(messages);
    for _ in 0..2 {
        pump.pump(stream, gpu, FrameDeadline::UNBOUNDED);
        let _ = pump.resolve(gpu);
    }
}

/// The budget's order to derive `drape`'s sea at `side`, generation `gen`.
fn order(drape: ResourceId, gen: u64, side: u32) -> tuile_core::protocol::ServerMessage {
    use tuile_core::budget::{Class, Generation, Water};
    use tuile_core::protocol::{ResourceContent, SeaOrder, ServerMessage};
    let sea = ResourceId::sea_of(drape).expect("a drape's sea");
    ServerMessage::Content {
        resource: sea,
        gen: Generation(gen),
        class: Class::Sea,
        ancestry: support::ancestry(sea.tile()),
        content: ResourceContent::Sea(SeaOrder {
            water: Water::Shore,
            side,
        }),
    }
}

/// The tile drawn as itself wearing `drape`, its sea worn or not.
fn wearing_sea(
    id: TileId,
    drape: ResourceId,
    sea: bool,
    generation: u64,
) -> tuile_core::protocol::ServerMessage {
    let mut item = support::wearing(support::exact(id), drape, 5, UvTransform::IDENTITY);
    item.drapes[0].sea = sea;
    support::select(vec![item], generation)
}

/// What the pump said of `resource`: its acknowledged bytes, or `None`
/// for a discard, the first it said.
fn said(stream: &support::Scripted, resource: ResourceId) -> Option<Option<u64>> {
    use tuile_core::protocol::ClientMessage;
    stream
        .sent
        .lock()
        .expect("sent")
        .iter()
        .find_map(|m| match m {
            ClientMessage::Ack {
                resource: r, bytes, ..
            } if *r == resource => Some(Some(*bytes)),
            ClientMessage::Discarded { resource: r, .. } if *r == resource => Some(None),
            _ => None,
        })
}

/// The coast drawn, its drape held: a pump on a scripted stream, the
/// host drawing the sea.
fn coast_drawn(
    gpu: &GpuContext,
) -> (
    tuile_wgpu::ContentPump,
    support::Scripted,
    TileId,
    ResourceId,
) {
    let id = TileId::from_terrain(5, 3, 7);
    let texture = painted(gpu, 256, 256, |_, _| [20, 60, 120, 255]);
    let content = whole_drape(id, 5, texture);
    let drape = ResourceId::drape(id, content.layer, content.level);
    let mut stream = support::Scripted::new([
        support::mesh(id, 1, coast()),
        support::drape(id, 1, content),
        wearing_sea(id, drape, false, 1),
    ]);
    let mut pump = tuile_wgpu::ContentPump::new(ORIGIN);
    pump.set_sea_drawn(gpu, true);
    turn(gpu, &mut pump, &mut stream, []);
    (pump, stream, id, drape)
}

/// Whether the tile drawn wears a drape's sea (rather than its mask's
/// alone).
fn wears_drapes_sea(gpu: &GpuContext, pump: &mut tuile_wgpu::ContentPump) -> bool {
    let (drawn, _) = pump.resolve(gpu);
    drawn.exact[0].sea_texture().is_some()
}

/// **The budget's order derives the sea, acknowledged at its estimate**:
/// derived over the drape and its tile at the order's side, the bytes the
/// pump acknowledges are the order's cost, and they are counted as the
/// sea's; worn once the draw set says so.
#[test]
fn an_order_derives_the_sea_at_its_estimate() {
    use tuile_core::protocol::SeaOrder;
    let Some(gpu) = gpu() else { return };
    let (mut pump, mut stream, id, drape) = coast_drawn(&gpu);
    turn(&gpu, &mut pump, &mut stream, [order(drape, 2, SIDE)]);
    let sea = ResourceId::sea_of(drape).unwrap();
    let estimate = SeaOrder {
        water: tuile_core::budget::Water::Shore,
        side: SIDE,
    }
    .cost()
    .gpu
    .0;
    assert_eq!(said(&stream, sea), Some(Some(estimate)));
    assert_eq!(pump.sea_bytes() as u64, estimate);
    assert!(
        !wears_drapes_sea(&gpu, &mut pump),
        "not worn until the draw set says"
    );
    turn(
        &gpu,
        &mut pump,
        &mut stream,
        [wearing_sea(id, drape, true, 2)],
    );
    assert!(wears_drapes_sea(&gpu, &mut pump), "worn once it does");
}

/// **The pump derives as many seas a frame as its pacing says**: none,
/// and the order waits in the queue, unanswered; the default, and it is
/// derived and acknowledged.
#[test]
fn the_seas_a_frame_derives_are_the_pacings() {
    use tuile_wgpu::SeaPacing;
    let Some(gpu) = gpu() else { return };
    let (mut pump, mut stream, _, drape) = coast_drawn(&gpu);
    pump.set_sea_pacing(SeaPacing {
        derives_per_frame: 0,
        ..SeaPacing::DEFAULT
    });
    turn(&gpu, &mut pump, &mut stream, [order(drape, 2, SIDE)]);
    let sea = ResourceId::sea_of(drape).unwrap();
    assert_eq!(said(&stream, sea), None, "no sea derived");
    assert_eq!(pump.sea_bytes(), 0);
    pump.set_sea_pacing(SeaPacing::DEFAULT);
    turn(&gpu, &mut pump, &mut stream, []);
    assert!(
        matches!(said(&stream, sea), Some(Some(_))),
        "derived once paced"
    );
    assert!(pump.sea_bytes() > 0);
}

/// **An order whose drape is not held is discarded**: nothing to derive
/// from, and the budget is told so.
#[test]
fn an_order_without_its_drape_is_discarded() {
    let Some(gpu) = gpu() else { return };
    let (mut pump, mut stream, id, _) = coast_drawn(&gpu);
    let elsewhere = ResourceId::drape(id, tuile_core::budget::LayerId(0), 9);
    turn(&gpu, &mut pump, &mut stream, [order(elsewhere, 2, SIDE)]);
    assert_eq!(
        said(&stream, ResourceId::sea_of(elsewhere).unwrap()),
        Some(None)
    );
    assert_eq!(pump.sea_bytes(), 0);
}

/// **An evicted sea leaves the sea of the mask alone worn**: the drape
/// lets it go, the tile is dressed again without it, its bytes leave the
/// sea's.
#[test]
fn an_evicted_sea_leaves_the_masks_sea_worn() {
    use tuile_core::protocol::ServerMessage;
    let Some(gpu) = gpu() else { return };
    let (mut pump, mut stream, id, drape) = coast_drawn(&gpu);
    turn(
        &gpu,
        &mut pump,
        &mut stream,
        [order(drape, 2, SIDE), wearing_sea(id, drape, true, 2)],
    );
    assert!(wears_drapes_sea(&gpu, &mut pump));
    let sea = ResourceId::sea_of(drape).unwrap();
    turn(
        &gpu,
        &mut pump,
        &mut stream,
        [
            wearing_sea(id, drape, false, 3),
            ServerMessage::Evict {
                resources: vec![sea],
            },
        ],
    );
    assert!(!wears_drapes_sea(&gpu, &mut pump), "the mask's own sea");
    assert_eq!(pump.sea_bytes(), 0);
    let tile = pump.prepared(id).expect("held");
    assert!(tile.sea_texture().is_none());
}

/// **A choice without its sea wears none**, derived or not: the budget
/// says which drapes wear theirs.
#[test]
fn a_choice_without_its_sea_wears_none() {
    let Some(gpu) = gpu() else { return };
    let (mut pump, mut stream, id, drape) = coast_drawn(&gpu);
    turn(
        &gpu,
        &mut pump,
        &mut stream,
        [order(drape, 2, SIDE), wearing_sea(id, drape, false, 2)],
    );
    assert!(pump.sea_bytes() > 0, "derived");
    assert!(!wears_drapes_sea(&gpu, &mut pump), "not worn");
}

/// **A host that draws no sea derives none, and says it draws one only
/// when it does**: no `Draws` until turned on, then one; nothing derived
/// before; none worn once turned off, though the draw set still says so.
#[test]
fn a_host_that_draws_no_sea_derives_none_and_says_so_when_it_does() {
    use tuile_core::budget::Draws;
    use tuile_core::protocol::ClientMessage;
    let Some(gpu) = gpu() else { return };
    let id = TileId::from_terrain(5, 3, 7);
    let texture = painted(&gpu, 256, 256, |_, _| [20, 60, 120, 255]);
    let content = whole_drape(id, 5, texture);
    let drape = ResourceId::drape(id, content.layer, content.level);
    let mut stream = support::Scripted::new([
        support::mesh(id, 1, coast()),
        support::drape(id, 1, content),
        wearing_sea(id, drape, true, 1),
    ]);
    let mut pump = tuile_wgpu::ContentPump::new(ORIGIN);
    let draws = |stream: &support::Scripted| {
        stream
            .sent
            .lock()
            .expect("sent")
            .iter()
            .filter_map(|m| match m {
                ClientMessage::Draws(d) => Some(*d),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    turn(&gpu, &mut pump, &mut stream, []);
    assert!(draws(&stream).is_empty(), "nothing said by default");
    assert_eq!(pump.sea_bytes(), 0);
    assert!(!wears_drapes_sea(&gpu, &mut pump));
    pump.set_sea_drawn(&gpu, true);
    turn(&gpu, &mut pump, &mut stream, [order(drape, 2, SIDE)]);
    assert_eq!(draws(&stream), [Draws::NONE.with_sea(true)]);
    assert!(wears_drapes_sea(&gpu, &mut pump));
    pump.set_sea_drawn(&gpu, false);
    turn(&gpu, &mut pump, &mut stream, []);
    assert_eq!(
        draws(&stream),
        [Draws::NONE.with_sea(true), Draws::NONE],
        "once each way"
    );
    assert!(!wears_drapes_sea(&gpu, &mut pump), "none worn once off");
}

/// **What water adds to a mesh is acknowledged at its estimate**: its mask
/// and the sea of its mask alone, derived at prepare, are what its cost
/// counts, so a watery mesh's acknowledgement is its estimate, give or take
/// the byte a one-texel texture holds.
#[test]
fn a_watery_mesh_is_acknowledged_at_its_estimate() {
    use tuile_core::budget::FrameDeadline;
    use tuile_core::protocol::ClientMessage;
    let Some(gpu) = gpu() else { return };
    let id = TileId::from_terrain(5, 3, 7);
    let dry = DecodedTileContent {
        water: None,
        ..coast()
    };
    let open = DecodedTileContent {
        water: Some(WaterMask::Uniform(WaterMask::WATER)),
        ..coast()
    };
    let mut offsets = Vec::new();
    for content in [dry, coast(), open] {
        let estimate = content.cost_held(true).gpu.0;
        let mut stream = support::Scripted::new([support::mesh(id, 1, content)]);
        let mut pump = tuile_wgpu::ContentPump::new(ORIGIN);
        for _ in 0..3 {
            pump.pump(&mut stream, &gpu, FrameDeadline::UNBOUNDED);
            pump.acknowledge(&mut stream, &gpu);
        }
        let acked = stream
            .sent
            .lock()
            .expect("sent")
            .iter()
            .find_map(|m| match m {
                ClientMessage::Ack { bytes, .. } => Some(*bytes),
                _ => None,
            })
            .expect("acknowledged");
        offsets.push(acked as i64 - estimate as i64);
    }
    // A byte or so: the one-texel textures a mesh binds when it has no
    // mask, or one of a single value, which the estimate leaves out. The
    // sea of the mask alone is 256² or 64² texels of four bytes.
    assert!(offsets.iter().all(|o| o.abs() <= 4), "{offsets:?}");
}

#[test]
fn the_waterline_is_ramped_a_few_texels_either_way() {
    let Some(gpu) = gpu() else { return };
    let (_tile, bytes) = derived(&gpu, true);
    let alpha = |x: u32| texel(&bytes, (x as f32 + 0.5) / SIDE as f32)[3];
    let strip_end = (SAND_STRIP.1 * SIDE as f32) as u32;
    let first = (strip_end - 2..strip_end + 3)
        .find(|x| alpha(*x) >= SHORE)
        .expect("water east of the sand strip");
    let land: Vec<u8> = (1..4).map(|k| alpha(first - k)).collect();
    let water: Vec<u8> = (0..4).map(|k| alpha(first + k)).collect();
    eprintln!("land side (nearest first): {land:?}; water side: {water:?}; shore {SHORE}");
    // The land side ramps down from the shore alpha over the ramp's texels:
    // over nought at a texel from the water.
    assert!(
        land[0] > 0 && land[0] < SHORE,
        "a texel of land from the water is on the ramp: {land:?}"
    );
    // The water side ramps up from the shore alpha: under a quarter at a
    // texel from the land.
    assert!(
        water[0] < 64,
        "a texel of water from the land is on the ramp: {water:?}"
    );
}
