// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A survey published as files of heights on a national projected grid.
//!
//! Some surveys are served by no service that draws or answers a box: their
//! terrain model is a set of files, one a square of the national grid (a
//! kilometre of the Swiss LV95 grid, say), each a GeoTIFF — cloud-optimized
//! — of heights on that grid. A catalogue of the files (a STAC collection)
//! says which squares exist and where each file is.
//!
//! [`TiledFiles`] samples such a survey at any places of the geographic
//! grid: each place is projected onto the national grid, the file whose
//! square holds it is found ([`FileLocator`]) and read once (kept in a
//! bounded cache of decoded files), and the height there is read bilinearly
//! between the four samples around it. A place no file holds, or beside a
//! sample with no value, is a hole (NaN): a height is never guessed.
//!
//! The projection is the national grid's, by its published formulas
//! ([`Projection`]). Only the grids written here are read; any other is
//! refused when the source is made.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use tuile_core::fetch::TileFetcher;
use url::Url;

/// A national projected grid the files lie on.
///
/// Places are given on WGS 84; the European grids are defined on ETRS89,
/// which parts from it by well under a metre in Europe — less than the
/// finest survey's sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Projection {
    /// The Swiss LV95 grid (EPSG:2056), by swisstopo's approximate formulas
    /// from WGS 84: within about a metre across Switzerland.
    SwissLv95,
    /// A northern zone of the transverse Mercator projection on GRS80
    /// (ETRS89 / UTM, EPSG:258zz): the German Länder's grids.
    Utm { zone: u8 },
    /// The Lambert azimuthal equal-area grid of Europe (ETRS89-LAEA,
    /// EPSG:3035).
    EuropeLaea,
}

/// GRS80's semi-major axis, metres, and flattening.
const GRS80_A: f64 = 6_378_137.0;
const GRS80_F: f64 = 1.0 / 298.257_222_101;

impl Projection {
    /// The grid an EPSG code names, if it is one written here.
    pub fn from_epsg(code: u32) -> Option<Self> {
        match code {
            2056 => Some(Self::SwissLv95),
            3035 => Some(Self::EuropeLaea),
            25828..=25838 => Some(Self::Utm {
                zone: (code - 25800) as u8,
            }),
            _ => None,
        }
    }

    /// The place (`lon`, `lat`, degrees, WGS 84) on the grid: east, north,
    /// metres.
    pub fn forward(self, lon: f64, lat: f64) -> (f64, f64) {
        match self {
            Self::SwissLv95 => {
                // swisstopo, "Approximate formulas for the transformation
                // between Swiss projection coordinates and WGS84": the
                // auxiliary values are arc-seconds from Bern, over 10 000.
                let phi = (lat * 3600.0 - 169_028.66) / 10_000.0;
                let lambda = (lon * 3600.0 - 26_782.5) / 10_000.0;
                let east = 2_600_072.37 + 211_455.93 * lambda
                    - 10_938.51 * lambda * phi
                    - 0.36 * lambda * phi * phi
                    - 44.54 * lambda.powi(3);
                let north = 1_200_147.07
                    + 308_807.95 * phi
                    + 3_745.25 * lambda * lambda
                    + 76.63 * phi * phi
                    - 194.56 * lambda * lambda * phi
                    + 119.79 * phi.powi(3);
                (east, north)
            }
            Self::Utm { zone } => utm(zone, lon, lat),
            Self::EuropeLaea => europe_laea(lon, lat),
        }
    }
}

/// A place on a northern UTM zone of GRS80, by Krüger's series in the third
/// flattening to its fourth order (Karney, "Transverse Mercator with an
/// accuracy of a few nanometers", 2011): far finer than a millimetre within
/// a zone.
fn utm(zone: u8, lon: f64, lat: f64) -> (f64, f64) {
    let n = GRS80_F / (2.0 - GRS80_F);
    let (n2, n3, n4) = (n * n, n * n * n, n * n * n * n);
    let a = GRS80_A / (1.0 + n) * (1.0 + n2 / 4.0 + n4 / 64.0);
    let alpha = [
        n / 2.0 - 2.0 / 3.0 * n2 + 5.0 / 16.0 * n3 + 41.0 / 180.0 * n4,
        13.0 / 48.0 * n2 - 3.0 / 5.0 * n3 + 557.0 / 1440.0 * n4,
        61.0 / 240.0 * n3 - 103.0 / 140.0 * n4,
        49_561.0 / 161_280.0 * n4,
    ];
    let phi = lat.to_radians();
    let dlambda = (lon - (f64::from(zone) * 6.0 - 183.0)).to_radians();
    let c = 2.0 * n.sqrt() / (1.0 + n);
    let t = (phi.sin().atanh() - c * (c * phi.sin()).atanh()).sinh();
    let xi = t.atan2(dlambda.cos());
    let eta = (dlambda.sin() / (1.0 + t * t).sqrt()).atanh();
    let (mut x, mut y) = (eta, xi);
    for (j, a_j) in alpha.iter().enumerate() {
        let k = 2.0 * (j + 1) as f64;
        x += a_j * (k * xi).cos() * (k * eta).sinh();
        y += a_j * (k * xi).sin() * (k * eta).cosh();
    }
    let k0 = 0.9996;
    (500_000.0 + k0 * a * x, k0 * a * y)
}

/// A place on ETRS89-LAEA (centre 52° N 10° E, false easting 4 321 000 m,
/// northing 3 210 000 m), by the ellipsoidal formulas of Snyder, "Map
/// Projections — A Working Manual" (1987), §24.
fn europe_laea(lon: f64, lat: f64) -> (f64, f64) {
    let e2 = GRS80_F * (2.0 - GRS80_F);
    let e = e2.sqrt();
    let q = |phi: f64| {
        let s = phi.sin();
        (1.0 - e2) * (s / (1.0 - e2 * s * s) - ((1.0 - e * s) / (1.0 + e * s)).ln() / (2.0 * e))
    };
    let qp = q(std::f64::consts::FRAC_PI_2);
    let phi0 = 52f64.to_radians();
    let beta = (q(lat.to_radians()) / qp).asin();
    let beta0 = (q(phi0) / qp).asin();
    let rq = GRS80_A * (qp / 2.0).sqrt();
    let d = GRS80_A * phi0.cos() / (1.0 - e2 * phi0.sin().powi(2)).sqrt() / (rq * beta0.cos());
    let dlambda = (lon - 10.0).to_radians();
    let b = rq
        * (2.0 / (1.0 + beta0.sin() * beta.sin() + beta0.cos() * beta.cos() * dlambda.cos()))
            .sqrt();
    let east = 4_321_000.0 + b * d * beta.cos() * dlambda.sin();
    let north = 3_210_000.0
        + (b / d) * (beta0.cos() * beta.sin() - beta0.sin() * beta.cos() * dlambda.cos());
    (east, north)
}

/// The box a coverage server is asked for, on its projected grid, so that
/// `size × size` geographic places can be read from its answer: every
/// place's projection inside it with a sample to spare, at about the
/// places' own spacing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectedBox {
    /// `west`, `south`, `east`, `north`, metres: the outer edges of the
    /// answer's cells.
    pub bbox: (f64, f64, f64, f64),
    pub width: u32,
    pub height: u32,
    /// The places' spacing on the grid, metres.
    pub step: f64,
}

/// The most cells a side a projected box is asked with: a terrain tile's
/// places are a few hundred a side at most.
const MAX_BOX_SIDE: u32 = 2048;

impl ProjectedBox {
    /// The box holding the projections of `size × size` places spread edge
    /// to edge over `places` (degrees `west`, `south`, `east`, `north`).
    pub fn around(projection: Projection, places: (f64, f64, f64, f64), size: usize) -> Self {
        let (west, south, east, north) = places;
        let (lo, hi) = extent(projection, places, size);
        let last = (size.max(2) - 1) as f64;
        // The places' spacing on the grid, at the middle: the answer is
        // asked as fine as the places are near.
        let (mid_lon, mid_lat) = ((west + east) / 2.0, (south + north) / 2.0);
        let o = projection.forward(mid_lon, mid_lat);
        let along = projection.forward(mid_lon + (east - west) / last, mid_lat);
        let up = projection.forward(mid_lon, mid_lat + (north - south) / last);
        let step = (along.0 - o.0)
            .hypot(along.1 - o.1)
            .min((up.0 - o.0).hypot(up.1 - o.1))
            .max(0.01);
        let pad = 2.0 * step;
        let (w, s, e, n) = (lo.0 - pad, lo.1 - pad, hi.0 + pad, hi.1 + pad);
        let cells = |span: f64| ((span / step).ceil() as u32).clamp(2, MAX_BOX_SIDE);
        Self {
            bbox: (w, s, e, n),
            width: cells(e - w),
            height: cells(n - s),
            step,
        }
    }

    /// The heights at the `size × size` places over `places`, read
    /// bilinearly from `values` — the server's answer for this box, row 0
    /// north; NaN beside a sample equal to `no_data`.
    pub fn sample(
        &self,
        projection: Projection,
        values: Vec<f32>,
        places: (f64, f64, f64, f64),
        size: usize,
        no_data: f32,
    ) -> Result<Vec<f32>, String> {
        let (w, s, e, n) = self.bbox;
        let (width, height) = (self.width as usize, self.height as usize);
        if values.len() != width * height {
            return Err(format!("{} values, not {width}×{height}", values.len()));
        }
        let grid = GridFile {
            west: w,
            north: n,
            step_e: (e - w) / width as f64,
            step_n: (n - s) / height as f64,
            width,
            height,
            values,
        };
        Ok(sample_at(projection, places, size, |e, n| {
            grid.height(e, n, no_data)
        }))
    }
}

/// The projections of `size × size` places spread edge to edge over
/// `places` (degrees), row 0 north.
fn sample_points(
    projection: Projection,
    (west, south, east, north): (f64, f64, f64, f64),
    size: usize,
) -> Vec<(f64, f64)> {
    let step_lon = (east - west) / (size - 1) as f64;
    let step_lat = (north - south) / (size - 1) as f64;
    let mut out = Vec::with_capacity(size * size);
    for row in 0..size {
        for col in 0..size {
            let lon = west + col as f64 * step_lon;
            let lat = north - row as f64 * step_lat;
            out.push(projection.forward(lon, lat));
        }
    }
    out
}

/// `size × size` places spread edge to edge over `places` (degrees), row 0
/// north, each read by `height` at its projection; NaN where it has none.
fn sample_at(
    projection: Projection,
    (west, south, east, north): (f64, f64, f64, f64),
    size: usize,
    height: impl Fn(f64, f64) -> Option<f32>,
) -> Vec<f32> {
    let step_lon = (east - west) / (size - 1) as f64;
    let step_lat = (north - south) / (size - 1) as f64;
    let mut out = Vec::with_capacity(size * size);
    for row in 0..size {
        for col in 0..size {
            let lon = west + col as f64 * step_lon;
            let lat = north - row as f64 * step_lat;
            let (e, n) = projection.forward(lon, lat);
            out.push(height(e, n).unwrap_or(f32::NAN));
        }
    }
    out
}

/// Where the files covering a box are: their addresses, the latest of each
/// square.
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
pub trait FileLocator: Send + Sync {
    /// The files that hold any part of the box (`west`, `south`, `east`,
    /// `north`, degrees).
    async fn files(&self, bbox: (f64, f64, f64, f64)) -> Result<Vec<Url>, String>;
}

/// The files of a STAC collection: its items intersecting the box, the
/// latest of each square, and of each the asset whose key ends as asked
/// (one resolution's GeoTIFF among the item's assets).
pub struct StacLocator {
    pub fetcher: Arc<dyn TileFetcher>,
    /// The collection's `items` endpoint.
    pub items: Url,
    /// How the wanted asset's key ends: `_2_2056_5728.tif`.
    pub asset_suffix: String,
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl FileLocator for StacLocator {
    async fn files(&self, (w, s, e, n): (f64, f64, f64, f64)) -> Result<Vec<Url>, String> {
        let mut next = Some({
            let mut url = self.items.clone();
            url.query_pairs_mut()
                .append_pair("bbox", &format!("{w},{s},{e},{n}"))
                .append_pair("limit", "100");
            url
        });
        let mut items = Vec::new();
        // A box a terrain tile spans holds a few squares: a few pages at
        // most, bounded so a catalogue that pages forever is not followed
        // forever.
        for _ in 0..16 {
            let Some(url) = next.take() else { break };
            let bytes = self.fetcher.fetch(&url).await.map_err(|e| e.to_string())?;
            let page: serde_json::Value =
                serde_json::from_slice(&bytes).map_err(|e| format!("a STAC page: {e}"))?;
            items.extend(page["features"].as_array().cloned().unwrap_or_default());
            next = page["links"]
                .as_array()
                .and_then(|links| links.iter().find(|l| l["rel"] == "next"))
                .and_then(|l| l["href"].as_str())
                .and_then(|href| Url::parse(href).ok());
        }
        Ok(latest_assets(&items, &self.asset_suffix))
    }
}

/// Files named by their square of a national grid: a template with the
/// square's south-west corner in kilometres, `{e}` and `{n}` (or in
/// metres, `{e_m}` and `{n_m}`) — the way
/// most surveys publish their terrain model as files to download, one a
/// kilometre (or two) square.
///
/// A template that also names `{year}` is of a survey whose squares were
/// flown in different years: the files are those an index document lists
/// (a directory listing, a metalink), the latest of each square, read once.
/// A square no file holds — the sea, the next country — is answered as
/// absent by the server, and read as no heights.
pub struct TemplateLocator {
    pub projection: Projection,
    pub template: String,
    /// The side of a square, metres.
    pub square_m: f64,
    /// The document listing the files, for a template with `{year}`.
    pub index: Option<(Arc<dyn TileFetcher>, Url)>,
    listed: Mutex<Option<Arc<Listed>>>,
}

/// The file of each square an index lists, by its south-west corner
/// (kilometres).
type Listed = HashMap<(i64, i64), String>;

/// The most files a terrain tile is read from: a tile across more squares
/// than this is the coarser relief's to draw.
const FILES_A_TILE: usize = 16;

impl TemplateLocator {
    pub fn new(
        projection: Projection,
        template: &str,
        square_m: f64,
        index: Option<(Arc<dyn TileFetcher>, Url)>,
    ) -> Self {
        Self {
            projection,
            template: template.to_owned(),
            square_m,
            index,
            listed: Mutex::new(None),
        }
    }

    /// The squares (south-west corners, kilometres) the box's projection
    /// touches.
    fn squares(&self, bbox: (f64, f64, f64, f64)) -> Vec<(i64, i64)> {
        let (lo, hi) = extent(self.projection, bbox, 9);
        let side = self.square_m;
        let km = (side / 1000.0).round() as i64;
        let first = |v: f64| (v / side).floor() as i64;
        let mut out = Vec::new();
        for n in first(lo.1)..=first(hi.1) {
            for e in first(lo.0)..=first(hi.0) {
                out.push((e * km, n * km));
            }
        }
        out
    }

    /// The file of each square in the index, the latest year's.
    async fn listed(&self) -> Result<Arc<Listed>, String> {
        if let Some(listed) = self.listed.lock().expect("listed").as_ref() {
            return Ok(Arc::clone(listed));
        }
        let (fetcher, url) = self
            .index
            .as_ref()
            .ok_or("a template naming {year} is read from an index")?;
        let bytes = fetcher.fetch(url).await.map_err(|e| e.to_string())?;
        let listed = Arc::new(names_listed(
            &self.template,
            &String::from_utf8_lossy(&bytes),
        ));
        *self.listed.lock().expect("listed") = Some(Arc::clone(&listed));
        Ok(listed)
    }
}

/// The files `text` lists that `template`'s file name (after its last `/`
/// or `=`) matches, by square: the latest `{year}` of each. A file listed
/// within a whole address (an index of links) is that address; one listed
/// by its name alone is found beside the template.
fn names_listed(template: &str, text: &str) -> HashMap<(i64, i64), String> {
    let name = template.rsplit(['/', '=']).next().unwrap_or(template);
    let mut latest: HashMap<(i64, i64), (i64, String)> = HashMap::new();
    // Every run of the file name's characters is a candidate: the template's
    // literal parts between its numbers must match it exactly.
    let allowed = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    let quoted = |c: char| c.is_whitespace() || "\"'<>,[]{}()".contains(c);
    for token in text.split(quoted) {
        for word in token.split(|c: char| !allowed(c)) {
            let Some((e, n, year)) = match_name(name, word) else {
                continue;
            };
            let listed = if token.starts_with("https://") || token.starts_with("http://") {
                token.to_owned()
            } else {
                word.to_owned()
            };
            match latest.get(&(e, n)) {
                Some((kept, _)) if *kept >= year => {}
                _ => {
                    latest.insert((e, n), (year, listed));
                }
            }
        }
    }
    latest.into_iter().map(|(k, (_, v))| (k, v)).collect()
}

/// The square and year `word` names if it is `name` with numbers for its
/// `{e}`, `{n}` and `{year}`.
fn match_name(name: &str, word: &str) -> Option<(i64, i64, i64)> {
    let (mut e, mut n, mut year) = (None, None, 0);
    let mut rest = word;
    let mut pattern = name;
    while !pattern.is_empty() {
        if let Some(after) = pattern.strip_prefix('{') {
            let (field, after) = after.split_once('}')?;
            let digits = rest.chars().take_while(char::is_ascii_digit).count();
            let value: i64 = rest[..digits].parse().ok()?;
            match field {
                "e" => e = Some(value),
                "n" => n = Some(value),
                "year" => year = value,
                _ => return None,
            }
            rest = &rest[digits..];
            pattern = after;
        } else {
            let literal = pattern.find('{').unwrap_or(pattern.len());
            rest = rest.strip_prefix(&pattern[..literal])?;
            pattern = &pattern[literal..];
        }
    }
    rest.is_empty().then_some((e?, n?, year))
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl FileLocator for TemplateLocator {
    async fn files(&self, bbox: (f64, f64, f64, f64)) -> Result<Vec<Url>, String> {
        let squares = self.squares(bbox);
        if squares.len() > FILES_A_TILE {
            return Err(format!(
                "{} files for one tile: the coarser relief draws it",
                squares.len()
            ));
        }
        let fill = |(e, n): (i64, i64)| {
            self.template
                .replace("{e}", &e.to_string())
                .replace("{n}", &n.to_string())
                .replace("{e_m}", &(e * 1000).to_string())
                .replace("{n_m}", &(n * 1000).to_string())
        };
        let texts: Vec<String> = if self.template.contains("{year}") {
            let listed = self.listed().await?;
            let base = self.template.rsplit_once('/').map_or("", |(b, _)| b);
            squares
                .into_iter()
                .filter_map(|square| listed.get(&square))
                .map(|name| {
                    if name.contains("://") {
                        name.clone()
                    } else {
                        format!("{base}/{name}")
                    }
                })
                .collect()
        } else {
            squares.into_iter().map(fill).collect()
        };
        texts
            .iter()
            .map(|t| Url::parse(t).map_err(|e| format!("a file's address {t}: {e}")))
            .collect()
    }
}

/// The lowest and highest east and north the box's projection reaches,
/// `points` a side along its edges.
fn extent(
    projection: Projection,
    (west, south, east, north): (f64, f64, f64, f64),
    points: usize,
) -> ((f64, f64), (f64, f64)) {
    let mut lo = (f64::INFINITY, f64::INFINITY);
    let mut hi = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    let last = (points.max(2) - 1) as f64;
    for i in 0..points.max(2) {
        let f = i as f64 / last;
        for (lon, lat) in [
            (west + f * (east - west), north),
            (west + f * (east - west), south),
            (west, south + f * (north - south)),
            (east, south + f * (north - south)),
        ] {
            let (e, n) = projection.forward(lon, lat);
            lo = (lo.0.min(e), lo.1.min(n));
            hi = (hi.0.max(e), hi.1.max(n));
        }
    }
    (lo, hi)
}

/// Of `items`, the latest of each square — an item's id is
/// `<name>_<year>_<square>` — and of each the asset whose key ends with
/// `suffix`.
fn latest_assets(items: &[serde_json::Value], suffix: &str) -> Vec<Url> {
    let mut latest: HashMap<String, (String, Url)> = HashMap::new();
    for item in items {
        let Some(id) = item["id"].as_str() else {
            continue;
        };
        let mut parts = id.rsplitn(3, '_');
        let (Some(square), Some(year)) = (parts.next(), parts.next()) else {
            continue;
        };
        let href = item["assets"].as_object().and_then(|assets| {
            assets
                .iter()
                .find(|(key, _)| key.ends_with(suffix))
                .and_then(|(_, a)| a["href"].as_str())
                .and_then(|h| Url::parse(h).ok())
        });
        let Some(href) = href else { continue };
        match latest.get(square) {
            Some((kept, _)) if kept.as_str() >= year => {}
            _ => {
                latest.insert(square.to_owned(), (year.to_owned(), href));
            }
        }
    }
    let mut urls: Vec<Url> = latest.into_values().map(|(_, url)| url).collect();
    urls.sort();
    urls
}

/// One file's heights and where they lie on the grid.
#[derive(Debug)]
struct GridFile {
    /// The north-west corner of the first sample's cell, metres.
    west: f64,
    north: f64,
    /// Metres between samples.
    step_e: f64,
    step_n: f64,
    width: usize,
    height: usize,
    values: Vec<f32>,
}

impl GridFile {
    /// A survey file, told apart by its bytes: a GeoTIFF, a zip holding
    /// one ([`crate::archive`]), or the text of its samples' places and
    /// heights (XYZ).
    fn read(bytes: &Bytes) -> Result<Self, String> {
        if crate::archive::is_zip(bytes) {
            return Self::read(&crate::archive::unzipped(
                bytes,
                &[".tif", ".tiff", ".xyz"],
            )?);
        }
        match bytes.get(..4) {
            Some(b"II*\0" | b"MM\0*" | b"II+\0" | b"MM\0+") => Self::geotiff(bytes),
            _ => Self::xyz(bytes),
        }
    }

    /// The samples' places and heights, a line each (`east north height`,
    /// the places the cells' centres): their lattice is found from the
    /// places, a place no line gives a hole.
    fn xyz(bytes: &Bytes) -> Result<Self, String> {
        let text =
            std::str::from_utf8(bytes).map_err(|_| "a survey file neither GeoTIFF nor text")?;
        let mut points = Vec::new();
        for line in text.lines() {
            let mut fields = line
                .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
                .filter(|f| !f.is_empty());
            let (Some(e), Some(n), Some(h)) = (fields.next(), fields.next(), fields.next()) else {
                continue;
            };
            let (Ok(e), Ok(n), Ok(h)) = (e.parse::<f64>(), n.parse::<f64>(), h.parse::<f32>())
            else {
                continue;
            };
            points.push((e, n, h));
        }
        let step = |pick: fn(&(f64, f64, f32)) -> f64| {
            let mut values: Vec<f64> = points.iter().map(pick).collect();
            values.sort_by(f64::total_cmp);
            values.dedup();
            let step = values
                .windows(2)
                .map(|w| w[1] - w[0])
                .fold(f64::INFINITY, f64::min);
            (values.first().copied(), values.last().copied(), step)
        };
        let (Some(e0), Some(e1), step_e) = step(|p| p.0) else {
            return Err("a survey file of no samples".into());
        };
        let (Some(n0), Some(n1), step_n) = step(|p| p.1) else {
            return Err("a survey file of no samples".into());
        };
        if !(step_e.is_finite() && step_n.is_finite()) {
            return Err("a survey file of one row or column".into());
        }
        let width = ((e1 - e0) / step_e).round() as usize + 1;
        let height = ((n1 - n0) / step_n).round() as usize + 1;
        if width.saturating_mul(height) > 64 << 20 {
            return Err(format!("a survey file of {width} × {height} samples"));
        }
        let mut values = vec![f32::NAN; width * height];
        for (e, n, h) in points {
            let col = ((e - e0) / step_e).round() as usize;
            let row = ((n1 - n) / step_n).round() as usize;
            values[row * width + col] = h;
        }
        Ok(Self {
            west: e0 - step_e / 2.0,
            north: n1 + step_n / 2.0,
            step_e,
            step_n,
            width,
            height,
            values,
        })
    }

    /// A GeoTIFF's one band and its georeferencing (a tiepoint and a pixel
    /// scale, the samples' cells edge to edge).
    fn geotiff(bytes: &Bytes) -> Result<Self, String> {
        use tiff::decoder::{Decoder, DecodingResult};
        use tiff::tags::Tag;
        let fault = |e: tiff::TiffError| format!("a survey file: {e}");
        let mut decoder = Decoder::new(std::io::Cursor::new(&bytes[..])).map_err(fault)?;
        let (width, height) = decoder.dimensions().map_err(fault)?;
        let scale = decoder
            .get_tag_f64_vec(Tag::ModelPixelScaleTag)
            .map_err(fault)?;
        let tie = decoder
            .get_tag_f64_vec(Tag::ModelTiepointTag)
            .map_err(fault)?;
        if scale.len() < 2 || tie.len() < 6 || scale[0] <= 0.0 || scale[1] <= 0.0 {
            return Err("a survey file without a pixel scale and a tiepoint".into());
        }
        let values: Vec<f32> = match decoder.read_image().map_err(fault)? {
            DecodingResult::F32(v) => v,
            DecodingResult::F64(v) => v.into_iter().map(|x| x as f32).collect(),
            DecodingResult::I16(v) => v.into_iter().map(f32::from).collect(),
            DecodingResult::U16(v) => v.into_iter().map(f32::from).collect(),
            _ => return Err("a survey file of a sample type heights are not given in".into()),
        };
        let (width, height) = (width as usize, height as usize);
        if values.len() != width * height {
            return Err("a survey file of more than one band".into());
        }
        Ok(Self {
            west: tie[3] - tie[0] * scale[0],
            north: tie[4] + tie[1] * scale[1],
            step_e: scale[0],
            step_n: scale[1],
            width,
            height,
            values,
        })
    }

    /// The height at (`east`, `north`), bilinear between the four samples
    /// around it; `None` outside the samples' centres or beside a sample
    /// equal to `no_data`.
    fn height(&self, east: f64, north: f64, no_data: f32) -> Option<f32> {
        let c = (east - self.west) / self.step_e - 0.5;
        let r = (self.north - north) / self.step_n - 0.5;
        let (last_c, last_r) = ((self.width - 1) as f64, (self.height - 1) as f64);
        if !(0.0..=last_c).contains(&c) || !(0.0..=last_r).contains(&r) {
            return None;
        }
        let (c0, r0) = (c.floor().min(last_c - 1.0), r.floor().min(last_r - 1.0));
        let (fc, fr) = (c - c0, r - r0);
        let (c0, r0) = (c0 as usize, r0 as usize);
        let at = |col: usize, row: usize| {
            let v = self.values[row * self.width + col];
            (v != no_data && v.is_finite()).then_some(f64::from(v))
        };
        let top = at(c0, r0)? * (1.0 - fc) + at(c0 + 1, r0)? * fc;
        let bottom = at(c0, r0 + 1)? * (1.0 - fc) + at(c0 + 1, r0 + 1)? * fc;
        Some((top * (1.0 - fr) + bottom * fr) as f32)
    }
}

/// The decoded files kept, and the order they came in: the first goes
/// first.
type Kept = (HashMap<Url, Arc<GridFile>>, VecDeque<Url>);

/// Decoded files kept between tiles: a terrain tile holds a part of one
/// file, its neighbours the rest.
const FILES_KEPT: usize = 32;

/// A survey of files on a projected grid, sampled at geographic places:
/// see the module.
pub struct TiledFiles {
    pub projection: Projection,
    pub locator: Arc<dyn FileLocator>,
    pub no_data: f32,
    kept: Mutex<Kept>,
    /// Of each file asked, whether it is read by parts: its header once
    /// read, or `None` for a file read whole (not tiled, or a transport
    /// that reads no parts) or absent.
    parts: Mutex<(HashMap<Url, Reading>, VecDeque<Url>)>,
    /// Files too big to fetch whole: read by parts or not at all.
    parts_only: bool,
}

/// How a file is read.
#[derive(Clone)]
enum Reading {
    /// By the blocks a tile needs ([`crate::ranged`]).
    Parts(Arc<crate::ranged::RangedTiff>),
    /// Whole, decoded and kept.
    Whole,
    /// Not at all: the server has no such file.
    Absent,
}

/// Files read by parts whose headers are kept: each keeps its blocks'
/// offsets and a few decoded blocks.
const PARTS_KEPT: usize = 8;

impl std::fmt::Debug for TiledFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TiledFiles")
            .field("projection", &self.projection)
            .field("no_data", &self.no_data)
            .finish_non_exhaustive()
    }
}

impl PartialEq for TiledFiles {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl TiledFiles {
    pub fn new(projection: Projection, locator: Arc<dyn FileLocator>, no_data: f32) -> Self {
        Self {
            projection,
            locator,
            no_data,
            kept: Mutex::new((HashMap::new(), VecDeque::new())),
            parts: Mutex::new((HashMap::new(), VecDeque::new())),
            parts_only: false,
        }
    }

    /// The same survey, its files too big to fetch whole: a transport that
    /// reads no parts, or a file that is not tiled, fails the tile — the
    /// coarser relief draws it — and never fetches gigabytes.
    #[must_use]
    pub fn parts_only(mut self) -> Self {
        self.parts_only = true;
        self
    }

    /// How the file at `url` is read: by parts where it is tiled and the
    /// transport reads parts — a file of gigabytes is never fetched whole —
    /// whole otherwise.
    async fn reading(&self, fetcher: &dyn TileFetcher, url: &Url) -> Result<Reading, String> {
        if let Some(reading) = self.parts.lock().expect("parts").0.get(url) {
            return Ok(reading.clone());
        }
        use tuile_core::fetch::FetchError;
        let reading = match fetcher.fetch_range(url, 0..16).await {
            Err(FetchError::NotFound(_) | FetchError::Status { status: 404, .. }) => {
                Reading::Absent
            }
            Err(e) if self.parts_only => return Err(format!("read by parts only: {e}")),
            Err(_) => Reading::Whole,
            Ok(_) => match crate::ranged::RangedTiff::open(fetcher, url).await? {
                Some(file) => Reading::Parts(Arc::new(file)),
                None if self.parts_only => {
                    return Err("a file too big to read whole is not tiled".into())
                }
                None => Reading::Whole,
            },
        };
        let mut parts = self.parts.lock().expect("parts");
        let (map, order) = &mut *parts;
        if map.insert(url.clone(), reading.clone()).is_none() {
            order.push_back(url.clone());
            while order.len() > PARTS_KEPT * 4 {
                if let Some(old) = order.pop_front() {
                    map.remove(&old);
                }
            }
        }
        Ok(reading)
    }

    /// The heights at `size × size` places spread edge to edge over
    /// `places` (degrees `west`, `south`, `east`, `north`), row 0 north; NaN
    /// where no file holds a height.
    pub async fn sample(
        &self,
        fetcher: &dyn TileFetcher,
        (west, south, east, north): (f64, f64, f64, f64),
        size: usize,
    ) -> Result<Vec<f32>, String> {
        let urls = self.locator.files((west, south, east, north)).await?;
        let mut files = Vec::with_capacity(urls.len());
        let mut by_parts = Vec::new();
        for url in urls {
            match self.reading(fetcher, &url).await? {
                Reading::Absent => {}
                Reading::Parts(file) => by_parts.push(file),
                Reading::Whole => {
                    if let Some(file) = self.file(fetcher, url).await? {
                        files.push(file);
                    }
                }
            }
        }
        let mut out = sample_at(self.projection, (west, south, east, north), size, |e, n| {
            files.iter().find_map(|f| f.height(e, n, self.no_data))
        });
        if by_parts.is_empty() {
            return Ok(out);
        }
        // The places' spacing on the grid: the image read is as fine as
        // that, and no finer.
        let step = ProjectedBox::around(self.projection, (west, south, east, north), size).step;
        let points = sample_points(self.projection, (west, south, east, north), size);
        for file in by_parts {
            let (w, s, e, n) = file.extent();
            let open: Vec<usize> = (0..points.len())
                .filter(|&i| out[i].is_nan())
                .filter(|&i| {
                    let (pe, pn) = points[i];
                    (w..=e).contains(&pe) && (s..=n).contains(&pn)
                })
                .collect();
            if open.is_empty() {
                continue;
            }
            let asked: Vec<(f64, f64)> = open.iter().map(|&i| points[i]).collect();
            let heights = file.heights(fetcher, &asked, step, self.no_data).await?;
            for (i, h) in open.into_iter().zip(heights) {
                if let Some(h) = h {
                    out[i] = h;
                }
            }
        }
        Ok(out)
    }

    /// The file at `url`, decoded; `None` where the server says there is
    /// none — a square of sea, of the next country.
    async fn file(
        &self,
        fetcher: &dyn TileFetcher,
        url: Url,
    ) -> Result<Option<Arc<GridFile>>, String> {
        if let Some(file) = self.kept.lock().expect("files").0.get(&url) {
            return Ok(Some(Arc::clone(file)));
        }
        let bytes = match fetcher.fetch(&url).await {
            Ok(bytes) => bytes,
            Err(tuile_core::fetch::FetchError::NotFound(_))
            | Err(tuile_core::fetch::FetchError::Status { status: 404, .. }) => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        let file = Arc::new(GridFile::read(&bytes)?);
        let mut kept = self.kept.lock().expect("files");
        let (map, order) = &mut *kept;
        if map.insert(url.clone(), Arc::clone(&file)).is_none() {
            order.push_back(url);
            while order.len() > FILES_KEPT {
                if let Some(old) = order.pop_front() {
                    map.remove(&old);
                }
            }
        }
        Ok(Some(file))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuile_core::fetch::FetchError;

    /// swisstopo's published worked example: Bern's old observatory area,
    /// 46°02'38.87" N 8°43'49.79" E is E 2 699 999.76, N 1 099 999.97.
    #[test]
    fn the_swiss_grid_reads_its_published_example() {
        let lat = 46.0 + 2.0 / 60.0 + 38.87 / 3600.0;
        let lon = 8.0 + 43.0 / 60.0 + 49.79 / 3600.0;
        let (e, n) = Projection::SwissLv95.forward(lon, lat);
        assert!((e - 2_699_999.76).abs() < 1.0, "{e}");
        assert!((n - 1_099_999.97).abs() < 1.0, "{n}");
        assert_eq!(Projection::from_epsg(2056), Some(Projection::SwissLv95));
        assert_eq!(Projection::from_epsg(31287), None);
    }

    /// **The European grids put places where the EPSG definitions do**:
    /// reference values from PROJ (ETRS89 to EPSG:25832, 25833 and 3035),
    /// to a millimetre.
    #[test]
    fn the_european_grids_read_the_reference_values() {
        let cases = [
            (25832, 9.0, 51.0, 500_000.0, 5_649_824.888_1),
            (25832, 8.68, 50.11, 477_118.925_6, 5_550_910.148_4),
            (25832, 6.1, 47.6, 282_014.458_5, 5_275_918.889_1),
            (25833, 13.4, 52.5, 391_390.731_3, 5_817_855.240_7),
            (3035, 10.0, 52.0, 4_321_000.0, 3_210_000.0),
            (3035, 16.37, 48.21, 4_793_982.419_9, 2_808_914.513_7),
            (3035, 9.5, 47.0, 4_282_939.719_5, 2_654_181.773_7),
        ];
        for (code, lon, lat, east, north) in cases {
            let (e, n) = Projection::from_epsg(code).unwrap().forward(lon, lat);
            assert!(
                (e - east).abs() < 0.001 && (n - north).abs() < 0.001,
                "EPSG:{code} {lon},{lat}: {e},{n}"
            );
        }
        assert_eq!(
            Projection::from_epsg(25832),
            Some(Projection::Utm { zone: 32 })
        );
    }

    /// **A box asked on the projected grid holds every place, and the
    /// places are read from its answer where they fall**: a plane on the
    /// grid answered for the box is read back at each place.
    #[test]
    fn places_are_read_from_a_box_asked_on_the_grid() {
        let projection = Projection::Utm { zone: 32 };
        let places = (8.66, 50.10, 8.67, 50.106);
        let size = 9;
        let ask = ProjectedBox::around(projection, places, size);
        let (w, s, e, n) = ask.bbox;
        let plane = |e: f64, n: f64| 100.0 + 0.003 * (e - 476_000.0) + 0.002 * (n - 5_550_000.0);
        let (width, height) = (ask.width as usize, ask.height as usize);
        assert!(width > size && height > size, "{ask:?}");
        let (step_e, step_n) = ((e - w) / width as f64, (n - s) / height as f64);
        let mut values = Vec::new();
        for row in 0..height {
            for col in 0..width {
                let ce = w + (col as f64 + 0.5) * step_e;
                let cn = n - (row as f64 + 0.5) * step_n;
                values.push(if row == 0 && col == 0 {
                    -9999.0
                } else {
                    plane(ce, cn) as f32
                });
            }
        }
        let got = ask
            .sample(projection, values, places, size, -9999.0)
            .unwrap();
        for (i, h) in got.iter().enumerate() {
            let lon = places.0 + (i % size) as f64 * (places.2 - places.0) / 8.0;
            let lat = places.3 - (i / size) as f64 * (places.3 - places.1) / 8.0;
            let (pe, pn) = projection.forward(lon, lat);
            assert!(
                (f64::from(*h) - plane(pe, pn)).abs() < 0.01,
                "{h} at {lon},{lat}"
            );
        }
        assert!(ask
            .sample(projection, vec![0.0; 3], places, size, -9999.0)
            .is_err());
    }

    /// **The latest file of each square**, the asset asked for.
    #[test]
    fn the_latest_file_of_each_square_is_read() {
        let item = |id: &str| {
            serde_json::json!({
                "id": id,
                "assets": {
                    format!("{id}_0.5_2056_5728.tif"): { "href": format!("https://f.example/{id}_0.5.tif") },
                    format!("{id}_2_2056_5728.tif"): { "href": format!("https://f.example/{id}_2.tif") },
                }
            })
        };
        let items = [
            item("alti_2019_2600-1198"),
            item("alti_2025_2600-1198"),
            item("alti_2019_2601-1198"),
        ];
        let urls: Vec<String> = latest_assets(&items, "_2_2056_5728.tif")
            .iter()
            .map(Url::to_string)
            .collect();
        assert_eq!(
            urls,
            [
                "https://f.example/alti_2019_2601-1198_2.tif",
                "https://f.example/alti_2025_2600-1198_2.tif"
            ]
        );
    }

    /// **A square's file is named by its corner in kilometres**; a tile
    /// across a few squares asks each, one across too many is the coarser
    /// relief's.
    #[test]
    fn squares_are_named_by_their_corner() {
        let locator = TemplateLocator::new(
            Projection::Utm { zone: 32 },
            "https://f.example/dgm1/{e}_{n}.tif",
            1000.0,
            None,
        );
        // Around E 607 500, N 5 483 500 (Bavaria), a few hundred metres.
        let (lon, lat) = (11.95, 49.495);
        let (e, n) = Projection::Utm { zone: 32 }.forward(lon, lat);
        let got = futures_executor::block_on(locator.files((lon, lat, lon + 0.001, lat + 0.001)))
            .unwrap();
        let want = format!(
            "https://f.example/dgm1/{}_{}.tif",
            (e / 1000.0).floor(),
            (n / 1000.0).floor()
        );
        assert!(got.iter().any(|u| u.as_str() == want), "{got:?} vs {want}");
        assert!(got.len() <= 4, "{got:?}");
        let wide = futures_executor::block_on(locator.files((11.0, 49.0, 11.5, 49.5)));
        assert!(wide.is_err());
    }

    /// **A template naming `{year}` is read from its index**: of each
    /// square, the latest year's file; names of other shapes are not
    /// files.
    #[test]
    fn the_latest_listed_file_of_each_square_is_read() {
        let page = r#"<a href="dgm1_32_292_5548_1_rp_2023.tif">x</a>
            <a href="dgm1_32_292_5548_1_rp_2025.tif">x</a>
            <a href="dgm1_32_293_5548_1_rp_2024.tif">x</a>
            <a href="dgm1_32_293_5548_1_rp_2024.tif.md5">x</a>
            <a href="dom1_32_294_5548_1_rp_2026.tif">x</a>"#;
        let listed = names_listed(
            "https://f.example/tif/dgm1_32_{e}_{n}_1_rp_{year}.tif",
            page,
        );
        assert_eq!(listed.len(), 2, "{listed:?}");
        assert_eq!(listed[&(292, 5548)], "dgm1_32_292_5548_1_rp_2025.tif");
        assert_eq!(listed[&(293, 5548)], "dgm1_32_293_5548_1_rp_2024.tif");
        // An index of whole links: the link is the file's address.
        let links = r#"{"features": [
            {"properties": {"link_data": "https://d.example/m.php?file=dgm1_32_424_6002_1_sh_2005.xyz&id=2&km=32420_6000"}},
            {"properties": {"link_data": "https://d.example/m.php?file=dgm1_32_424_6002_1_sh_2019.xyz&id=2&km=32420_6000"}}
        ]}"#;
        let template = "https://d.example/m.php?file=dgm1_32_{e}_{n}_1_sh_{year}.xyz";
        let listed = names_listed(template, links);
        assert_eq!(
            listed[&(424, 6002)],
            "https://d.example/m.php?file=dgm1_32_424_6002_1_sh_2019.xyz&id=2&km=32420_6000"
        );
    }

    /// **A file of places and heights is read as its lattice**, a place no
    /// line gives a hole; the lines may come in any order.
    #[test]
    fn a_text_file_of_places_and_heights_is_read() {
        let text = "500001.5 5600000.5 12.25\n500000.5 5600000.5 11.0\n\
                    500000.5 5600001.5 10.5\n";
        let file = GridFile::read(&Bytes::from(text)).unwrap();
        assert_eq!((file.width, file.height), (2, 2));
        assert_eq!((file.west, file.north), (500_000.0, 5_600_002.0));
        assert_eq!(file.values[0], 10.5);
        assert!(file.values[1].is_nan(), "{:?}", file.values);
        assert_eq!(&file.values[2..], [11.0, 12.25]);
        assert_eq!(
            file.height(500_000.6, 5_600_000.6, -9999.0),
            None,
            "beside a hole"
        );
    }

    /// A fetcher whose every file is absent: the sea, the next country.
    struct Absent;

    #[async_trait::async_trait]
    impl TileFetcher for Absent {
        async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
            Err(FetchError::NotFound(url.clone()))
        }
    }

    /// **A square the server has no file for holds no heights**: the
    /// places there are holes, and the tile is not failed.
    #[test]
    fn an_absent_file_is_no_heights() {
        let locator = Arc::new(TemplateLocator::new(
            Projection::Utm { zone: 32 },
            "https://f.example/dgm1/{e}_{n}.tif",
            1000.0,
            None,
        ));
        let files = TiledFiles::new(Projection::Utm { zone: 32 }, locator, -9999.0);
        let got =
            futures_executor::block_on(files.sample(&Absent, (11.95, 49.495, 11.951, 49.496), 3))
                .unwrap();
        assert!(got.iter().all(|h| h.is_nan()), "{got:?}");
    }

    /// One file of a plane over a square of the grid, and a locator that
    /// answers it.
    struct One(Bytes);

    #[async_trait::async_trait]
    impl FileLocator for One {
        async fn files(&self, _: (f64, f64, f64, f64)) -> Result<Vec<Url>, String> {
            Ok(vec![Url::parse("https://f.example/one.tif").unwrap()])
        }
    }

    #[async_trait::async_trait]
    impl TileFetcher for One {
        async fn fetch(&self, _: &Url) -> Result<Bytes, FetchError> {
            Ok(self.0.clone())
        }
    }

    /// The plane the file holds: metres east and north of its corner.
    fn plane(e: f64, n: f64) -> f64 {
        500.0 + 0.01 * (e - 2_600_000.0) - 0.02 * (n - 1_199_000.0)
    }

    /// A 2 m GeoTIFF of [`plane`] over the square 2600-1198, its last row
    /// no data.
    fn file() -> Bytes {
        use tiff::encoder::{colortype::Gray32Float, TiffEncoder};
        use tiff::tags::Tag;
        let size = 500u32;
        let mut values = Vec::new();
        for row in 0..size {
            for col in 0..size {
                let e = 2_600_000.0 + (f64::from(col) + 0.5) * 2.0;
                let n = 1_199_000.0 - (f64::from(row) + 0.5) * 2.0;
                values.push(if row == size - 1 {
                    -9999.0
                } else {
                    plane(e, n) as f32
                });
            }
        }
        let mut out = std::io::Cursor::new(Vec::new());
        let mut encoder = TiffEncoder::new(&mut out).unwrap();
        let mut image = encoder.new_image::<Gray32Float>(size, size).unwrap();
        image
            .encoder()
            .write_tag(Tag::ModelPixelScaleTag, &[2.0f64, 2.0, 0.0][..])
            .unwrap();
        image
            .encoder()
            .write_tag(
                Tag::ModelTiepointTag,
                &[0.0f64, 0.0, 0.0, 2_600_000.0, 1_199_000.0, 0.0][..],
            )
            .unwrap();
        image.write_data(&values).unwrap();
        Bytes::from(out.into_inner())
    }

    /// **A place is read where its projection falls in the file**, by the
    /// plane the file holds; a place beside a sample with no value, or that
    /// no file holds, is a hole.
    #[test]
    fn places_are_read_where_they_fall_in_the_file() {
        let one = Arc::new(One(file()));
        let files = TiledFiles::new(Projection::SwissLv95, one.clone(), -9999.0);
        // A small box inside the square 2600-1198 (Bern), and one beside it.
        let inside = (7.442, 46.936, 7.448, 46.940);
        let got = futures_executor::block_on(files.sample(one.as_ref(), inside, 5)).unwrap();
        for (i, h) in got.iter().enumerate() {
            let (row, col) = (i / 5, i % 5);
            let lon = inside.0 + col as f64 * (inside.2 - inside.0) / 4.0;
            let lat = inside.3 - row as f64 * (inside.3 - inside.1) / 4.0;
            let (e, n) = Projection::SwissLv95.forward(lon, lat);
            assert!(
                (f64::from(*h) - plane(e, n)).abs() < 0.01,
                "{h} at {lon}, {lat}"
            );
        }
        let beside = (7.47, 46.936, 7.471, 46.937);
        let got = futures_executor::block_on(files.sample(one.as_ref(), beside, 2)).unwrap();
        assert!(got.iter().all(|h| h.is_nan()), "{got:?}");
    }
}
