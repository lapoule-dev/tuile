// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The bake: a description and georeferenced inputs, into a corridor
//! (`corridors/<name>/<digest>/`, §3.1 and §3.2 of the flight bench).
//!
//! ```toml
//! name = "pyrenees-north"
//! [bounds]
//! west = 0.0
//! south = 42.5
//! east = 0.5
//! north = 43.0
//!
//! [[layer]]
//! name = "terrain-corridor"          # the archive's file stem
//! role = "terrain"
//! source = "Copernicus DEM GLO-30"
//! licence = "Copernicus DEM licence"
//! attribution = "Copernicus DEM ..."
//! min_level = 0
//! max_level = 12
//! inputs = ["dem/N42E000.tif"]       # relative to the description; first containing file wins
//! vertical = "ellipsoidal"           # or "egm96", "egm2008", "EPSG:<code>": see below
//! # grid = "datum-offsets.tif"       # the datum's height above the ellipsoid, metres
//!
//! [[layer]]
//! name = "imagery-corridor"
//! role = "imagery"
//! ...
//! inputs = ["ortho/a.tif", "ortho/b.tif"]   # per pixel, the first that covers it
//! ```
//!
//! **Vertical datum.** `vertical` is a [`VerticalDatum`] in `tuile_geoid`'s
//! vocabulary, and is always stated: `ellipsoidal`; `egm96` (computed by
//! `tuile_geoid` when no `grid` is given) or `egm2008` (a `grid` of its
//! undulations is required); or `EPSG:<code>` for a code of
//! [`tuile_geoid::EPSG_TABLE`] — a grid-defined datum such as `EPSG:5720`
//! needs `grid`, a GeoTIFF of its surface's height above the ellipsoid, and
//! the bake writes `stated height + grid(lon, lat)`. A grid beside
//! ellipsoidal heights, a datum that needs one without it, an input whose
//! own vertical key states another datum, or a code outside the table:
//! each refused by name, never reinterpreted.
//!
//! **Terrain** is [`HeightfieldSource`] over the DEM, tile by tile. **Imagery**
//! is rendered at the layer's `max_level` from the inputs (each output pixel is
//! the mean of `s × s` samples across its footprint, `s` derived from the ratio
//! of the pixel's ground size to the input's, capped by
//! [`BakeOptions::max_supersample`]); every coarser level down to `min_level` is
//! the 2 × 2 mean of the four children, so a parent is always whole and never
//! resampled from a resampled picture twice. Several layers of one role are the
//! bands of §3.1: a fine one over the corridor, a coarser one over a region.
//!
//! **No hole, no guess.** A pixel, a vertex or a vertical offset that no input
//! covers refuses the bake naming the tile and the place. A tile that straddles
//! a layer's bounds is baked whole, so the inputs must cover it whole.
//!
//! **Deterministic.** A tile depends on its inputs and its address only; the
//! spool is sorted by tile id before the archive is written, whatever order
//! the workers finished in; so two bakes of the same inputs write the same
//! bytes and the same digest.
//!
//! **Memory is bounded by [`BakeOptions::memory_bytes`]**, never by the inputs:
//! [`plan_memory`] splits it into the inputs' chunk caches and the workers'
//! buffers, and refuses a bound under the floor.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tuile_geoid::{ToEllipsoidal, VerticalDatum};
use tuile_raster::geotiff::GeoTiff;
use tuile_raster::offsets::RasterOffsets;
use tuile_raster::raster::{sample_first, Raster};
use tuile_terrain::{GeoRect, HeightfieldSource, Heights, TileCoord, TileSteps};

use crate::corridor::{
    archive_coord, digest_of, mercator_range, write_archive_streaming, Bounds, Layer, Role, Spec,
    Tiles, CORRIDOR_FILE, MAX_LEVEL,
};

/// An imagery tile's side, pixels: the web-mercator grid's.
pub const TILE_PIXELS: usize = 256;
const TILE_BYTES: u64 = (TILE_PIXELS * TILE_PIXELS * 3) as u64;

/// What the command says, beside the description.
#[derive(Debug, Clone)]
pub struct BakeOptions {
    /// Workers.
    pub jobs: usize,
    /// The whole bake's memory, bytes: see [`plan_memory`].
    pub memory_bytes: u64,
    /// The most samples a side of an output pixel is averaged over.
    pub max_supersample: u32,
    /// JPEG quality, 1 to 100.
    pub jpeg_quality: u8,
}

impl Default for BakeOptions {
    fn default() -> Self {
        Self {
            jobs: std::thread::available_parallelism().map_or(1, usize::from),
            memory_bytes: 1 << 30,
            max_supersample: 4,
            jpeg_quality: 90,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Description {
    pub name: String,
    pub bounds: Bounds,
    #[serde(rename = "layer")]
    pub layers: Vec<LayerDescription>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerDescription {
    pub name: String,
    pub role: Role,
    pub source: String,
    pub licence: String,
    pub attribution: String,
    pub min_level: u32,
    pub max_level: u32,
    pub bounds: Option<Bounds>,
    pub inputs: Vec<PathBuf>,
    /// Terrain: what the DEM's heights are measured from, a
    /// [`VerticalDatum`] as text.
    pub vertical: Option<String>,
    /// Terrain: the grid of the datum's height above the ellipsoid, when
    /// `vertical` reads one ([`VerticalDatum::grid_use`]).
    pub grid: Option<PathBuf>,
    /// Terrain baked into a store: a surface model laid over the ground
    /// high up. See `store_layer`.
    pub surface: Option<SurfaceDescription>,
    /// Terrain baked into a store: a coarser model in the holes and at the
    /// rim. See `store_layer`.
    pub fill: Option<FillDescription>,
    /// Terrain baked into a store: vertices along a tile's side, the same
    /// at every level. `tile_steps` says it by level instead; not both.
    pub vertices_per_side: Option<usize>,
    /// Terrain: the steps along a tile's side, by level or level range,
    /// and no vertex finer than the survey's sample spacing
    /// ([`tuile_terrain::TileSteps`]). A corridor's terrain and a store's
    /// alike; unstated, each keeps its own default.
    pub tile_steps: Option<TileSteps>,
    /// Terrain baked into a store: the ground distance the lighting's slopes
    /// are taken over, metres.
    pub normals_over_m: Option<f64>,
}

/// The surface model of a survey (roofs, rock towers, canopy), over its bare
/// ground from one height up.
///
/// A model of the bare ground drops what stands on it, and above the trees
/// that is rock: a summit loses its towers. Lower down it is what one wants,
/// for a surface model draws a forest as a lumpy plateau.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurfaceDescription {
    /// Rasters of the surface, in the layer's own datum.
    pub inputs: Vec<PathBuf>,
    /// Ground at this height or lower is the bare ground's, metres in the
    /// layer's datum.
    pub from_m: f64,
    /// Ground at this height or higher is the surface's, a smooth step
    /// between the two.
    pub to_m: f64,
}

/// A coarser model of the same ground, under a survey.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FillDescription {
    pub inputs: Vec<PathBuf>,
    /// What its heights are measured from: as the layer's `vertical`.
    pub vertical: Option<String>,
    pub grid: Option<PathBuf>,
    /// Metres inside the bounds over which the survey gives way to it:
    /// [`tuile_terrain::DEFAULT_INSET_BLEND_M`] when left out.
    pub blend_m: Option<f64>,
}

impl Description {
    pub fn parse(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| format!("description: {e}"))
    }
}

/// What a layer's heights are measured from: stated, never assumed.
fn described_datum(layer: &str, vertical: Option<&str>) -> Result<VerticalDatum, String> {
    let text = vertical.ok_or_else(|| {
        format!(
            "layer {layer}: `vertical` is not stated (\"ellipsoidal\", \"egm96\", \"egm2008\" \
             or \"EPSG:<code>\", with `grid` where the datum needs one): heights are never \
             taken as ellipsoidal by default"
        )
    })?;
    text.parse().map_err(|e| format!("layer {layer}: {e}"))
}

/// Each input's own statement of its datum, held to the description's.
fn check_inputs_datum(
    layer: DemInputs<'_>,
    files: &[Arc<GeoTiff>],
    described: VerticalDatum,
) -> Result<(), String> {
    for (file, path) in files.iter().zip(layer.inputs) {
        let at =
            |e: tuile_geoid::DatumError| format!("layer {}: {}: {e}", layer.name, path.display());
        if let Some(stated) = file.vertical_datum().map_err(at)? {
            described.check_stated(stated).map_err(at)?;
        }
    }
    Ok(())
}

/// How the memory bound is split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryPlan {
    /// A worker's buffers, bytes: the pyramid's retained tiles and a tile's
    /// samples, for the deepest layer.
    pub per_job_bytes: u64,
    /// What every input's chunk cache may hold together.
    pub cache_pool_bytes: u64,
    /// Each input's share.
    pub cache_per_input_bytes: u64,
}

/// Splits `options.memory_bytes`: the workers' buffers first, the rest to the
/// inputs' caches in equal shares. A worker holds at most three finished
/// children and the one being made at each level of the pyramid below its
/// root, one tile of subsamples, and a megabyte for an encoded tile and the
/// terrain's vertex grid. The bound is refused when nothing is left for the
/// caches.
pub fn plan_memory(
    options: &BakeOptions,
    inputs: usize,
    pyramid_depth: u32,
) -> Result<MemoryPlan, String> {
    let per_job = (3 * u64::from(pyramid_depth) + 3) * TILE_BYTES + (1 << 20);
    let jobs = options.jobs.max(1) as u64;
    let workers = per_job * jobs;
    let pool = options
        .memory_bytes
        .checked_sub(workers)
        .filter(|p| *p > 0)
        .ok_or_else(|| {
            format!(
            "{} bytes of memory is under what {jobs} workers need on their own ({workers} bytes, \
             {per_job} each for a pyramid {pyramid_depth} levels deep): raise the bound or lower \
             --jobs",
            options.memory_bytes
        )
        })?;
    Ok(MemoryPlan {
        per_job_bytes: per_job,
        cache_pool_bytes: pool,
        cache_per_input_bytes: pool / inputs.max(1) as u64,
    })
}

/// What one layer cost and made.
#[derive(Debug, Clone)]
pub struct LayerReport {
    pub name: String,
    pub tiles: u64,
    pub archive_bytes: u64,
    pub sha256: String,
    /// The most the inputs' caches held together, bytes.
    pub cache_peak_bytes: u64,
    pub chunks_decoded: u64,
}

#[derive(Debug, Clone)]
pub struct BakeReport {
    pub dir: PathBuf,
    pub digest: String,
    pub layers: Vec<LayerReport>,
    /// The memory bound asked for, and the caches' limits as opened (a cache
    /// is raised to one chunk at least).
    pub memory_bytes: u64,
    pub cache_limit_bytes: u64,
}

/// Tiles encoded and spooled to a file, read back in tile-id order.
struct Spool {
    file: BufWriter<File>,
    offset: u64,
    entries: Vec<(u32, u64, u64, u64, u32)>,
}

struct SpoolFile {
    path: PathBuf,
    inner: Mutex<Spool>,
}

impl SpoolFile {
    fn create(path: PathBuf) -> Result<Self, String> {
        let file = File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self {
            path,
            inner: Mutex::new(Spool {
                file: BufWriter::new(file),
                offset: 0,
                entries: Vec::new(),
            }),
        })
    }

    fn push(&self, level: u32, x: u64, y: u64, bytes: &[u8]) -> Result<(), String> {
        let mut s = self.inner.lock().expect("spool");
        s.file
            .write_all(bytes)
            .map_err(|e| format!("{}: {e}", self.path.display()))?;
        let at = s.offset;
        s.entries.push((level, x, y, at, bytes.len() as u32));
        s.offset += bytes.len() as u64;
        Ok(())
    }

    /// Writes the archive, tiles in id order, and returns the tile count.
    fn archive(self, role: Role, name: &str, out: &Path) -> Result<u64, String> {
        let SpoolFile { path, inner } = self;
        let mut spool = inner.into_inner().expect("spool");
        spool
            .file
            .flush()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        drop(spool.file);
        let mut items = Vec::with_capacity(spool.entries.len());
        for (level, x, y, off, len) in &spool.entries {
            let coord = archive_coord(role, *level, *x, *y)
                .ok_or_else(|| format!("{name}: tile {level}/{x}/{y} is not on the grid"))?;
            let id = pmtiles::TileId::from(coord).value();
            items.push((id, coord, *off, *len));
        }
        items.sort_by_key(|i| i.0);
        let ids: Vec<(u64, pmtiles::TileCoord)> = items.iter().map(|i| (i.0, i.1)).collect();
        let mut f = File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let count = ids.len() as u64;
        write_archive_streaming(out, role, name, &ids, |i| {
            let (_, _, off, len) = items[i];
            let mut buf = vec![0u8; len as usize];
            f.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
            f.read_exact(&mut buf).map_err(|e| e.to_string())?;
            Ok(buf)
        })?;
        std::fs::remove_file(&path).ok();
        Ok(count)
    }
}

/// Runs `work(i)` for `i` in `0..count` on `jobs` threads; the first error
/// stops the others.
pub(crate) fn parallel(
    count: usize,
    jobs: usize,
    work: &(dyn Fn(usize) -> Result<(), String> + Sync),
) -> Result<(), String> {
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let first: Mutex<Option<String>> = Mutex::new(None);
    std::thread::scope(|scope| {
        for _ in 0..jobs.max(1).min(count.max(1)) {
            scope.spawn(|| loop {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= count {
                    return;
                }
                if let Err(e) = work(i) {
                    stop.store(true, Ordering::Relaxed);
                    first.lock().expect("first").get_or_insert(e);
                    return;
                }
            });
        }
    });
    match first.into_inner().expect("first") {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

// ---- terrain ---------------------------------------------------------------

/// A DEM as [`Heights`]: first containing input, made ellipsoidal through
/// its datum. A place nothing covers, or where the datum's grid has no
/// value, is recorded as a failure (the trait cannot return one) and the
/// bake refuses.
pub(crate) struct DemHeights {
    rasters: Vec<Arc<dyn Raster>>,
    vertical: Arc<ToEllipsoidal<RasterOffsets>>,
    footprint: GeoRect,
    /// The DEM's finest pixel, degrees (for the box average's sample count).
    pixel_deg: f64,
    max_sub: u32,
    surface: Option<Surface>,
    uncovered: Uncovered,
    failure: Mutex<Option<String>>,
}

/// What a place no input covers is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Uncovered {
    /// The end of the bake, naming the place.
    Refused,
    /// A hole: NaN, never a height.
    #[cfg_attr(
        not(feature = "store"),
        allow(dead_code, reason = "a store's layer alone is baked with it")
    )]
    Hole,
}

/// The surface model over a survey's ground: see [`SurfaceDescription`].
struct Surface {
    rasters: Vec<Arc<dyn Raster>>,
    from_m: f64,
    to_m: f64,
}

impl Surface {
    /// The height over ground at `ground` metres. Where the surface has no
    /// data the ground stands: it was measured.
    fn over(&self, lon: f64, lat: f64, ground: f64) -> Result<f64, String> {
        let t = (ground - self.from_m) / (self.to_m - self.from_m);
        if t <= 0.0 {
            return Ok(ground);
        }
        let mut h = [0.0f32];
        if sample_first(&self.rasters, lon, lat, &mut h)?.is_none() {
            return Ok(ground);
        }
        let t = t.min(1.0);
        Ok(ground + t * t * (3.0 - 2.0 * t) * (f64::from(h[0]) - ground))
    }
}

impl DemHeights {
    pub(crate) fn new(dem: &Dem, footprint: GeoRect, max_sub: u32, uncovered: Uncovered) -> Self {
        let rasters = as_rasters(&dem.files);
        let pixel_deg = rasters
            .iter()
            .map(|r| pixel_degrees(r.as_ref()))
            .fold(f64::INFINITY, f64::min);
        Self {
            rasters,
            vertical: dem.vertical.clone(),
            footprint,
            pixel_deg,
            max_sub: max_sub.max(1),
            surface: None,
            uncovered,
            failure: Mutex::new(None),
        }
    }

    /// The same relief with `surface`, read from `files`, over its ground.
    #[cfg_attr(
        not(feature = "store"),
        allow(dead_code, reason = "a store's layer alone is baked with it")
    )]
    pub(crate) fn with_surface(
        mut self,
        files: &[Arc<GeoTiff>],
        surface: &SurfaceDescription,
    ) -> Self {
        self.surface = Some(Surface {
            rasters: as_rasters(files),
            from_m: surface.from_m,
            to_m: surface.to_m,
        });
        self
    }

    fn fail(&self, message: String) {
        self.failure.lock().expect("failure").get_or_insert(message);
    }

    pub(crate) fn take_failure(&self) -> Option<String> {
        self.failure.lock().expect("failure").take()
    }

    /// The height at a place, or `None` where no input covers it.
    fn point(&self, lon: f64, lat: f64) -> Result<Option<f64>, String> {
        let mut h = [0.0f32];
        if sample_first(&self.rasters, lon, lat, &mut h)?.is_none() {
            return Ok(None);
        }
        let ground = f64::from(h[0]);
        let stated = match &self.surface {
            Some(surface) => surface.over(lon, lat, ground)?,
            None => ground,
        };
        self.vertical
            .ellipsoidal(lon, lat, stated)
            .map(Some)
            .map_err(|e| e.to_string())
    }
}

impl Heights for DemHeights {
    fn height(&self, lon_deg: f64, lat_deg: f64) -> f64 {
        match (self.point(lon_deg, lat_deg), self.uncovered) {
            (Ok(Some(height)), _) => height,
            (Ok(None), Uncovered::Hole) => f64::NAN,
            (Ok(None), Uncovered::Refused) => {
                self.fail(format!(
                    "no DEM input covers lon {lon_deg:.6}, lat {lat_deg:.6}"
                ));
                0.0
            }
            (Err(why), _) => {
                self.fail(why);
                0.0
            }
        }
    }

    fn footprint(&self) -> GeoRect {
        self.footprint
    }

    /// The mean over the box, on `n × n` samples with `n` the box's side in
    /// DEM pixels, rounded up and capped: a vertex standing for 400 m of
    /// ground averages the 30 m pixels it stands for, rather than reading
    /// one.
    fn mean_height(&self, lon: f64, lat: f64, span_lon: f64, span_lat: f64) -> f64 {
        let across = |span: f64| ((span / self.pixel_deg).ceil() as u32).clamp(1, self.max_sub);
        let (nx, ny) = (across(span_lon), across(span_lat));
        let mut sum = 0.0;
        for j in 0..ny {
            for i in 0..nx {
                let dx = (f64::from(i) + 0.5) / f64::from(nx) - 0.5;
                let dy = (f64::from(j) + 0.5) / f64::from(ny) - 0.5;
                sum += self.height(
                    lon + dx * span_lon,
                    (lat + dy * span_lat).clamp(-90.0, 90.0),
                );
            }
        }
        sum / f64::from(nx * ny)
    }
}

/// The DEM's pixel in degrees, for the sample count only.
fn pixel_degrees(r: &dyn Raster) -> f64 {
    let g = r.georef();
    let size = g.pixel_w.min(g.pixel_h);
    if g.crs.is_geographic() {
        size
    } else {
        size / 111_320.0
    }
}

fn as_rasters(files: &[Arc<GeoTiff>]) -> Vec<Arc<dyn Raster>> {
    files.iter().map(|f| f.clone() as Arc<dyn Raster>).collect()
}

/// What a description says of one model of the ground.
#[derive(Clone, Copy)]
pub(crate) struct DemInputs<'a> {
    /// What it is, in an error: the layer, or the layer's fill.
    pub(crate) name: &'a str,
    pub(crate) inputs: &'a [PathBuf],
    pub(crate) vertical: Option<&'a str>,
    pub(crate) grid: Option<&'a PathBuf>,
}

impl LayerDescription {
    /// Whether it says what only a store's layer is baked with.
    fn is_a_store_s(&self) -> bool {
        self.surface.is_some()
            || self.fill.is_some()
            || self.vertices_per_side.is_some()
            || self.normals_over_m.is_some()
    }

    pub(crate) fn dem(&self) -> DemInputs<'_> {
        DemInputs {
            name: &self.name,
            inputs: &self.inputs,
            vertical: self.vertical.as_deref(),
            grid: self.grid.as_ref(),
        }
    }
}

/// A terrain layer's inputs, opened, with what makes their heights
/// ellipsoidal.
pub(crate) struct Dem {
    pub(crate) files: Vec<Arc<GeoTiff>>,
    /// The datum's grid, when it reads one.
    pub(crate) grid: Option<Arc<GeoTiff>>,
    vertical: Arc<ToEllipsoidal<RasterOffsets>>,
    /// What the files' caches may hold together, bytes.
    pub(crate) cache_limit_bytes: u64,
}

impl Dem {
    /// Opens the inputs of terrain layer `l`, each cache of `cache` bytes,
    /// their datum stated by the description and held to the files' own.
    pub(crate) fn open(l: DemInputs<'_>, base: &Path, cache: u64) -> Result<Self, String> {
        let mut limit = 0;
        let files = open_inputs(base, l.inputs, cache, &mut limit)?;
        let described = described_datum(l.name, l.vertical)?;
        check_inputs_datum(l, &files, described)?;
        if files.iter().any(|f| f.channels() != 1) {
            return Err(format!("layer {}: a DEM has one channel", l.name));
        }
        let at = |e: tuile_geoid::DatumError| format!("layer {}: {e}", l.name);
        let grid = match described.check_grid(l.grid).map_err(at)? {
            None => None,
            Some(p) => open_inputs(base, std::slice::from_ref(p), cache, &mut limit)?
                .into_iter()
                .next()
                .map(|file| (p, file)),
        };
        let offsets = match &grid {
            None => None,
            Some((p, file)) => Some(
                RasterOffsets::new(file.clone() as Arc<dyn Raster>)
                    .map_err(|e| format!("layer {}: {}: {e}", l.name, p.display()))?,
            ),
        };
        Ok(Self {
            files,
            grid: grid.map(|(_, file)| file),
            vertical: Arc::new(described.to_ellipsoidal(offsets).map_err(at)?),
            cache_limit_bytes: limit,
        })
    }
}

fn bake_terrain(
    layer: &Layer,
    dem: &Dem,
    steps: &TileSteps,
    options: &BakeOptions,
    spool: &SpoolFile,
) -> Result<(), String> {
    let heights = Arc::new(DemHeights::new(
        dem,
        layer.bounds.rect(),
        options.max_supersample,
        Uncovered::Refused,
    ));
    let source = HeightfieldSource {
        tile_steps: steps.clone(),
        ..HeightfieldSource::new(heights.clone(), layer.max_level)
    };
    let coords: Vec<TileCoord> = source
        .tiles()
        .filter(|c| c.level >= layer.min_level)
        .collect();
    parallel(coords.len(), options.jobs, &|i| {
        let c = coords[i];
        let bytes = source
            .tile(c)
            .map_err(|e| format!("terrain {}/{}/{}: {e}", c.level, c.x, c.y))?;
        if let Some(why) = heights.take_failure() {
            return Err(format!(
                "terrain layer {}: tile {}/{}/{} cannot be baked whole: {why}",
                layer.name, c.level, c.x, c.y
            ));
        }
        spool.push(c.level, c.x, c.y, &bytes)
    })
}

// ---- imagery ---------------------------------------------------------------

type Pixels = Vec<u8>;

/// The longitude and latitude (degrees) of a point in tile `(level, x, y)`,
/// `u` and `v` in tiles (0 to 1) from its north-west corner.
fn mercator_lonlat(level: u32, x: u64, y: u64, u: f64, v: f64) -> (f64, f64) {
    let n = (1u64 << level) as f64;
    let lon = (x as f64 + u) / n * 360.0 - 180.0;
    let t = std::f64::consts::PI * (1.0 - 2.0 * (y as f64 + v) / n);
    (lon, t.sinh().atan().to_degrees())
}

/// The samples a side of an output pixel is averaged over: the pixel's size
/// in input pixels (at the tile's centre, east and south), rounded up and
/// capped; one when the input is coarser than the output.
fn supersample(rasters: &[Arc<dyn Raster>], level: u32, x: u64, y: u64, cap: u32) -> u32 {
    let step = 1.0 / TILE_PIXELS as f64;
    let (lon, lat) = mercator_lonlat(level, x, y, 0.5, 0.5);
    let (lon_e, _) = mercator_lonlat(level, x, y, 0.5 + step, 0.5);
    let (_, lat_s) = mercator_lonlat(level, x, y, 0.5, 0.5 + step);
    let mut probe = [0.0f32; 4];
    for r in rasters {
        let channels = r.channels();
        if !matches!(
            tuile_raster::raster::sample(r.as_ref(), lon, lat, &mut probe[..channels]),
            Ok(true)
        ) {
            continue;
        }
        let g = r.georef();
        let (x0, y0) = g.crs.forward(lon, lat);
        let (x1, _) = g.crs.forward(lon_e, lat);
        let (_, y1) = g.crs.forward(lon, lat_s);
        let across = ((x1 - x0).abs() / g.pixel_w).max((y1 - y0).abs() / g.pixel_h);
        return (across.ceil() as u32).clamp(1, cap.max(1));
    }
    1
}

fn render_tile(
    rasters: &[Arc<dyn Raster>],
    layer: &str,
    level: u32,
    x: u64,
    y: u64,
    cap: u32,
) -> Result<Pixels, String> {
    let s = supersample(rasters, level, x, y, cap);
    let mut out = vec![0u8; TILE_PIXELS * TILE_PIXELS * 3];
    let mut px = [0.0f32; 4];
    let mut gray = [0.0f32; 1];
    for j in 0..TILE_PIXELS {
        for i in 0..TILE_PIXELS {
            let mut sum = [0.0f64; 3];
            for b in 0..s {
                for a in 0..s {
                    let u = (i as f64 + (f64::from(a) + 0.5) / f64::from(s)) / TILE_PIXELS as f64;
                    let v = (j as f64 + (f64::from(b) + 0.5) / f64::from(s)) / TILE_PIXELS as f64;
                    let (lon, lat) = mercator_lonlat(level, x, y, u, v);
                    let mut found = None;
                    for r in rasters {
                        let c = r.channels();
                        let buf: &mut [f32] = if c == 1 { &mut gray } else { &mut px[..c] };
                        if tuile_raster::raster::sample(r.as_ref(), lon, lat, buf)? {
                            found = Some(c);
                            break;
                        }
                    }
                    let Some(c) = found else {
                        return Err(format!(
                            "imagery layer {layer}: tile {level}/{x}/{y} cannot be baked whole: no \
                             input covers lon {lon:.6}, lat {lat:.6} (pixel {i},{j}); a tile is \
                             never baked with a hole"
                        ));
                    };
                    for k in 0..3 {
                        sum[k] += f64::from(if c == 1 { gray[0] } else { px[k] });
                    }
                }
            }
            let n = f64::from(s * s);
            let at = (j * TILE_PIXELS + i) * 3;
            for k in 0..3 {
                out[at + k] = (sum[k] / n).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Ok(out)
}

/// A parent: the 2 × 2 mean of its children, `(a + b + c + d + 2) / 4`.
/// `children` are north-west, north-east, south-west, south-east.
fn average(children: [&Pixels; 4]) -> Pixels {
    let half = TILE_PIXELS / 2;
    let mut out = vec![0u8; TILE_PIXELS * TILE_PIXELS * 3];
    for (q, child) in children.iter().enumerate() {
        let (ox, oy) = ((q % 2) * half, (q / 2) * half);
        for j in 0..half {
            for i in 0..half {
                for k in 0..3 {
                    let at = |dx: usize, dy: usize| {
                        u32::from(child[((2 * j + dy) * TILE_PIXELS + 2 * i + dx) * 3 + k])
                    };
                    let v = (at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) / 4;
                    out[((oy + j) * TILE_PIXELS + ox + i) * 3 + k] = v as u8;
                }
            }
        }
    }
    out
}

fn jpeg(pixels: &[u8], quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .encode(
            pixels,
            TILE_PIXELS as u32,
            TILE_PIXELS as u32,
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| format!("jpeg: {e}"))?;
    Ok(out)
}

struct Imagery<'a> {
    layer: &'a Layer,
    rasters: &'a [Arc<dyn Raster>],
    options: &'a BakeOptions,
    spool: &'a SpoolFile,
}

impl Imagery<'_> {
    /// Tile `(level, x, y)`'s pixels, depth first; emitted when the layer
    /// declares it.
    fn build(&self, level: u32, x: u64, y: u64) -> Result<Pixels, String> {
        let pixels = if level >= self.layer.max_level {
            render_tile(
                self.rasters,
                &self.layer.name,
                level,
                x,
                y,
                self.options.max_supersample,
            )?
        } else {
            let nw = self.build(level + 1, 2 * x, 2 * y)?;
            let ne = self.build(level + 1, 2 * x + 1, 2 * y)?;
            let sw = self.build(level + 1, 2 * x, 2 * y + 1)?;
            let se = self.build(level + 1, 2 * x + 1, 2 * y + 1)?;
            average([&nw, &ne, &sw, &se])
        };
        if self.layer.declares(level, x, y) {
            let bytes = jpeg(&pixels, self.options.jpeg_quality)?;
            self.spool.push(level, x, y, &bytes)?;
        }
        Ok(pixels)
    }
}

fn bake_imagery(
    layer: &Layer,
    rasters: &[Arc<dyn Raster>],
    options: &BakeOptions,
    spool: &SpoolFile,
) -> Result<(), String> {
    let range = mercator_range(&layer.bounds, layer.min_level)
        .ok_or_else(|| format!("layer {}: no tile of level {}", layer.name, layer.min_level))?;
    let roots: Vec<(u64, u64)> = (range.start_y..=range.end_y)
        .flat_map(|y| (range.start_x..=range.end_x).map(move |x| (x, y)))
        .collect();
    let job = Imagery {
        layer,
        rasters,
        options,
        spool,
    };
    parallel(roots.len(), options.jobs, &|i| {
        let (x, y) = roots[i];
        job.build(layer.min_level, x, y).map(|_| ())
    })
}

// ---- the corridor ----------------------------------------------------------

pub(crate) fn sha256_file(path: &Path) -> Result<(String, u64), String> {
    let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
        total,
    ))
}

fn toml_string(s: &str) -> String {
    toml::Value::String(s.to_owned()).to_string()
}

fn bounds_inline(b: &Bounds) -> String {
    format!(
        "{{ west = {:?}, south = {:?}, east = {:?}, north = {:?} }}",
        b.west, b.south, b.east, b.north
    )
}

/// The `corridor.toml` of what was baked, canonical: the same layers give the
/// same bytes.
fn corridor_toml(desc: &Description, shas: &[String]) -> String {
    let b = &desc.bounds;
    let mut t = format!(
        "name = {}\n\n[bounds]\nwest = {:?}\nsouth = {:?}\neast = {:?}\nnorth = {:?}\n",
        toml_string(&desc.name),
        b.west,
        b.south,
        b.east,
        b.north
    );
    for (l, sha) in desc.layers.iter().zip(shas) {
        t.push_str(&format!(
            "\n[[layer]]\nrole = {}\nsource = {}\nlicence = {}\nattribution = {}\nmin_level = {}\nmax_level = {}\n",
            toml_string(l.role.route()),
            toml_string(&l.source),
            toml_string(&l.licence),
            toml_string(&l.attribution),
            l.min_level,
            l.max_level
        ));
        if let Some(b) = &l.bounds {
            t.push_str(&format!("bounds = {}\n", bounds_inline(b)));
        }
        t.push_str(&format!(
            "archive = {}\nsha256 = {}\n",
            toml_string(&format!("{}.pmtiles", l.name)),
            toml_string(sha)
        ));
    }
    t
}

/// Checks the description against what a layer can be.
pub(crate) fn check(desc: &Description) -> Result<(), String> {
    let mut names = BTreeSet::new();
    for l in &desc.layers {
        if !names.insert(l.name.as_str()) {
            return Err(format!("layer {} is stated twice", l.name));
        }
        if l.inputs.is_empty() {
            return Err(format!("layer {}: no inputs", l.name));
        }
        if l.max_level > MAX_LEVEL || l.min_level > l.max_level {
            return Err(format!(
                "layer {}: levels {}..={} are not within 0..={MAX_LEVEL} in order",
                l.name, l.min_level, l.max_level
            ));
        }
        if l.role == Role::Imagery && (l.vertical.is_some() || l.grid.is_some()) {
            return Err(format!(
                "layer {}: `vertical` and `grid` are terrain's",
                l.name
            ));
        }
        if l.role == Role::Imagery && l.tile_steps.is_some() {
            return Err(format!("layer {}: `tile_steps` is terrain's", l.name));
        }
        if l.tile_steps.is_some() && l.vertices_per_side.is_some() {
            return Err(format!(
                "layer {}: `vertices_per_side` and `tile_steps` say the same thing: one of them",
                l.name
            ));
        }
    }
    Ok(())
}

pub(crate) fn open_inputs(
    base: &Path,
    paths: &[PathBuf],
    cache: u64,
    limit: &mut u64,
) -> Result<Vec<Arc<GeoTiff>>, String> {
    paths
        .iter()
        .map(|p| {
            let t = GeoTiff::open(&base.join(p), cache)?;
            *limit += t.cache_limit_bytes();
            Ok(Arc::new(t))
        })
        .collect()
}

/// Bakes the corridor `description` states into `out_dir`
/// (`corridors/<name>/<digest>/`), inputs read relative to `base`.
pub fn bake(
    description: &str,
    base: &Path,
    out_dir: &Path,
    options: &BakeOptions,
) -> Result<BakeReport, String> {
    let desc = Description::parse(description)?;
    check(&desc)?;
    if let Some(l) = desc.layers.iter().find(|l| l.is_a_store_s()) {
        return Err(format!(
            "layer {}: `surface`, `fill`, `vertices_per_side` and `normals_over_m` are a store \
             layer's: a corridor's terrain has none",
            l.name
        ));
    }
    let total_inputs: usize = desc
        .layers
        .iter()
        .map(|l| l.inputs.len() + usize::from(l.grid.is_some()))
        .sum();
    let depth = desc
        .layers
        .iter()
        .map(|l| l.max_level - l.min_level)
        .max()
        .unwrap_or(0);
    let plan = plan_memory(options, total_inputs, depth)?;

    let staging = out_dir
        .join("corridors")
        .join(&desc.name)
        .join(format!(".staging-{}", std::process::id()));
    std::fs::create_dir_all(&staging).map_err(|e| format!("{}: {e}", staging.display()))?;
    let result = bake_into(&desc, base, &staging, options, &plan);
    let (shas, layers, limit) = match result {
        Ok(v) => v,
        Err(e) => {
            std::fs::remove_dir_all(&staging).ok();
            return Err(e);
        }
    };

    let text = corridor_toml(&desc, &shas);
    Spec::parse(&text)
        .map_err(|e| format!("the corridor.toml written is refused by its own reader: {e}"))?;
    let digest = digest_of(text.as_bytes());
    let dir = out_dir.join("corridors").join(&desc.name).join(&digest);
    std::fs::write(staging.join(CORRIDOR_FILE), &text)
        .map_err(|e| format!("{CORRIDOR_FILE}: {e}"))?;
    if dir.exists() {
        // The same corridor already stands: its bytes must be these.
        for l in &desc.layers {
            let name = format!("{}.pmtiles", l.name);
            if sha256_file(&dir.join(&name))?.0 != sha256_file(&staging.join(&name))?.0 {
                std::fs::remove_dir_all(&staging).ok();
                return Err(format!("{} exists with another {name}", dir.display()));
            }
        }
        std::fs::remove_dir_all(&staging).ok();
    } else {
        std::fs::rename(&staging, &dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    Ok(BakeReport {
        dir,
        digest,
        layers,
        memory_bytes: options.memory_bytes,
        cache_limit_bytes: limit,
    })
}

type Baked = (Vec<String>, Vec<LayerReport>, u64);

fn bake_into(
    desc: &Description,
    base: &Path,
    staging: &Path,
    options: &BakeOptions,
    plan: &MemoryPlan,
) -> Result<Baked, String> {
    let mut shas = Vec::new();
    let mut reports = Vec::new();
    let mut limit_total = 0u64;
    for l in &desc.layers {
        let layer = Layer {
            name: l.name.clone(),
            role: l.role,
            source: l.source.clone(),
            licence: l.licence.clone(),
            attribution: l.attribution.clone(),
            min_level: l.min_level,
            max_level: l.max_level,
            bounds: l.bounds.unwrap_or(desc.bounds),
            tiles: Tiles::Archive {
                file: format!("{}.pmtiles", l.name),
                // The archive is written below; its digest is taken then.
                sha256: String::new(),
            },
        };
        let mut limit = 0u64;
        let spool = SpoolFile::create(staging.join(format!(".{}.spool", l.name)))?;
        let all: Vec<Arc<GeoTiff>> = match l.role {
            Role::Terrain => {
                let dem = Dem::open(l.dem(), base, plan.cache_per_input_bytes)?;
                limit += dem.cache_limit_bytes;
                let steps = l.tile_steps.clone().unwrap_or_default();
                bake_terrain(&layer, &dem, &steps, options, &spool)?;
                dem.files.into_iter().chain(dem.grid).collect()
            }
            Role::Imagery => {
                let files = open_inputs(base, &l.inputs, plan.cache_per_input_bytes, &mut limit)?;
                for f in &files {
                    if !matches!(f.channels(), 1 | 3 | 4) {
                        return Err(format!("layer {}: an image has 1, 3 or 4 channels", l.name));
                    }
                }
                let rasters = as_rasters(&files);
                bake_imagery(&layer, &rasters, options, &spool)?;
                files
            }
        };
        let path = staging.join(layer.tiles.archive().unwrap_or_default());
        let tiles = spool.archive(l.role, &l.name, &path)?;
        let (sha, bytes) = sha256_file(&path)?;
        limit_total += limit;
        reports.push(LayerReport {
            name: l.name.clone(),
            tiles,
            archive_bytes: bytes,
            sha256: sha.clone(),
            cache_peak_bytes: all.iter().map(|f| f.cache_peak_bytes()).sum(),
            chunks_decoded: all.iter().map(|f| f.chunks_decoded()).sum(),
        });
        shas.push(sha);
    }
    Ok((shas, reports, limit_total))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(f: impl Fn(usize, usize, usize) -> u8) -> Pixels {
        let mut p = vec![0u8; TILE_PIXELS * TILE_PIXELS * 3];
        for j in 0..TILE_PIXELS {
            for i in 0..TILE_PIXELS {
                for k in 0..3 {
                    p[(j * TILE_PIXELS + i) * 3 + k] = f(i, j, k);
                }
            }
        }
        p
    }

    /// Each child is a quadrant of the parent, in the order north-west,
    /// north-east, south-west, south-east, and a parent pixel is the rounded
    /// mean of the 2 × 2 it stands for.
    #[test]
    fn a_parent_places_each_child_in_its_quadrant_and_averages_exactly() {
        let flat = |v: u8| tile(move |_, _, _| v);
        let (nw, ne, sw, se) = (flat(10), flat(20), flat(30), flat(250));
        let parent = average([&nw, &ne, &sw, &se]);
        let at = |i: usize, j: usize| parent[(j * TILE_PIXELS + i) * 3];
        assert_eq!((at(0, 0), at(127, 127)), (10, 10), "north-west");
        assert_eq!((at(128, 0), at(255, 127)), (20, 20), "north-east");
        assert_eq!((at(0, 128), at(127, 255)), (30, 30), "south-west");
        assert_eq!((at(128, 128), at(255, 255)), (250, 250), "south-east");

        // The 2 × 2 of values 0, 1, 1, 1 is 0.75: rounds to 1; 0, 0, 0, 1 is
        // 0.25: rounds to 0; 0, 0, 1, 1 is 0.5: rounds up to 1.
        let spots = tile(|i, j, _| match (i, j) {
            (0, 0) => 0,
            (1, 0) | (0, 1) | (1, 1) => 1,
            (2, 0) => 1,
            (4, 0) | (5, 0) => 0,
            (4, 1) | (5, 1) => 1,
            _ => 0,
        });
        let zero = flat(0);
        let parent = average([&spots, &zero, &zero, &zero]);
        assert_eq!(parent[0], 1, "0.75 rounds to 1");
        assert_eq!(parent[3], 0, "0.25 rounds to 0");
        assert_eq!(parent[2 * 3], 1, "0.5 rounds up to 1");
    }

    #[test]
    fn a_mercator_tile_corner_is_where_the_grid_puts_it() {
        let (lon, lat) = mercator_lonlat(1, 1, 0, 0.0, 0.0);
        assert!(
            (lon - 0.0).abs() < 1e-12 && (lat - 85.051_128_779_806_6).abs() < 1e-9,
            "{lon} {lat}"
        );
        let (lon, lat) = mercator_lonlat(1, 1, 1, 1.0, 1.0);
        assert!(
            (lon - 180.0).abs() < 1e-12 && (lat + 85.051_128_779_806_6).abs() < 1e-9,
            "{lon} {lat}"
        );
        let (_, lat) = mercator_lonlat(2, 0, 1, 0.0, 1.0);
        assert!(
            lat.abs() < 1e-12,
            "the equator is the middle row's south edge: {lat}"
        );
    }
}
