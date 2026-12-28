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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Projection {
    /// The Swiss LV95 grid (EPSG:2056), by swisstopo's approximate formulas
    /// from WGS 84: within about a metre across Switzerland.
    SwissLv95,
}

impl Projection {
    /// The grid an EPSG code names, if it is one written here.
    pub fn from_epsg(code: u32) -> Option<Self> {
        match code {
            2056 => Some(Self::SwissLv95),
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
        }
    }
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
    /// A GeoTIFF's one band and its georeferencing (a tiepoint and a pixel
    /// scale, the samples' cells edge to edge).
    fn read(bytes: &Bytes) -> Result<Self, String> {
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
}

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
        }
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
        for url in urls {
            files.push(self.file(fetcher, url).await?);
        }
        let step_lon = (east - west) / (size - 1) as f64;
        let step_lat = (north - south) / (size - 1) as f64;
        let mut out = Vec::with_capacity(size * size);
        for row in 0..size {
            for col in 0..size {
                let lon = west + col as f64 * step_lon;
                let lat = north - row as f64 * step_lat;
                let (e, n) = self.projection.forward(lon, lat);
                let h = files
                    .iter()
                    .find_map(|f| f.height(e, n, self.no_data))
                    .unwrap_or(f32::NAN);
                out.push(h);
            }
        }
        Ok(out)
    }

    async fn file(&self, fetcher: &dyn TileFetcher, url: Url) -> Result<Arc<GridFile>, String> {
        if let Some(file) = self.kept.lock().expect("files").0.get(&url) {
            return Ok(Arc::clone(file));
        }
        let bytes = fetcher.fetch(&url).await.map_err(|e| e.to_string())?;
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
        Ok(file)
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
