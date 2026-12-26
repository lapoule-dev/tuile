// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

pub mod grid;
pub mod world;

use async_trait::async_trait;
use bytes::Bytes;
use url::Url;

pub use grid::{OffsetGrid, OffsetGridSource};
pub use world::{WorldGeoid, EGM96_EPSG, NODE_STEP_DEG};

/// What a relief's heights are measured from.
#[derive(Debug, Clone, PartialEq)]
pub enum VerticalReference {
    /// The WGS84 ellipsoid: nothing to add.
    Ellipsoid,
    /// The EGM96 geoid ([`EGM96_EPSG`]), computed with no download.
    Egm96,
    /// A national or regional datum designated by its EPSG code, given as a
    /// grid of offsets fetched at run time; the world geoid answers outside
    /// it.
    Grid { epsg: u32, source: OffsetGridSource },
}

/// Why a fetch failed: the host's words.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct GridFetchError(pub String);

/// Fetches an offset grid's bytes. The host's, over its transport — and
/// where the host keeps its cache: a model fetches its grid once, when it
/// is made, and keeps nothing between two models.
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
pub trait GridFetcher: Send + Sync {
    async fn fetch_grid(&self, url: &Url) -> Result<Bytes, GridFetchError>;
}

/// Why a [`VerticalModel`] could not be made.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum GeoidError {
    #[error("fetching the vertical grid {url}: {error}")]
    Fetch { url: String, error: GridFetchError },
    #[error("the vertical grid {url} holds {len} bytes, {expected} were described")]
    Length {
        url: String,
        expected: usize,
        len: usize,
    },
    #[error("the vertical grid {url}: {why}")]
    Layout { url: String, why: String },
}

/// The surface a [`VerticalReference`] names, ready to be read.
#[derive(Debug)]
enum Surface {
    Ellipsoid,
    World(WorldGeoid),
    Grid { grid: OffsetGrid, world: WorldGeoid },
}

/// Heights above a vertical reference made heights above the WGS84
/// ellipsoid.
///
/// Made by [`VerticalModel::new`], which fetches the reference's grid, if it
/// has one, through the host's [`GridFetcher`] — at run time, never at
/// build time; no national grid is embedded. The world geoid needs no
/// download.
#[derive(Debug)]
pub struct VerticalModel {
    surface: Surface,
}

impl VerticalModel {
    /// The model of `reference`, its grid fetched by `fetcher`.
    pub async fn new<F: GridFetcher + ?Sized>(
        reference: &VerticalReference,
        fetcher: &F,
    ) -> Result<Self, GeoidError> {
        let surface =
            match reference {
                VerticalReference::Ellipsoid => Surface::Ellipsoid,
                VerticalReference::Egm96 => Surface::World(WorldGeoid::new()),
                VerticalReference::Grid { source, .. } => {
                    source.check()?;
                    let bytes = fetcher.fetch_grid(&source.url).await.map_err(|error| {
                        GeoidError::Fetch {
                            url: source.url.to_string(),
                            error,
                        }
                    })?;
                    Surface::Grid {
                        grid: OffsetGrid::from_le_bytes(source, &bytes)?,
                        world: WorldGeoid::new(),
                    }
                }
            };
        Ok(Self { surface })
    }

    /// The reference surface's height above the ellipsoid at a point
    /// (degrees), metres: the regional grid's where it has a value, the
    /// world geoid's elsewhere, zero for the ellipsoid itself.
    pub fn offset(&self, lon_deg: f64, lat_deg: f64) -> f64 {
        match &self.surface {
            Surface::Ellipsoid => 0.0,
            Surface::World(world) => world.undulation(lon_deg, lat_deg),
            Surface::Grid { grid, world } => grid
                .offset(lon_deg, lat_deg)
                .unwrap_or_else(|| world.undulation(lon_deg, lat_deg)),
        }
    }

    /// A height above the reference made a height above the ellipsoid.
    pub fn ellipsoidal(&self, lon_deg: f64, lat_deg: f64, height: f64) -> f64 {
        height + self.offset(lon_deg, lat_deg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_executor::block_on;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    /// A grid of 5 × 4 offsets over 2°–6° E, 44°–47° N: the plane
    /// `40 + 0.5·lon + 0.25·lat`, which bilinear reads exactly.
    fn source() -> OffsetGridSource {
        OffsetGridSource {
            url: Url::parse("https://grids.example/datum.f32").expect("url"),
            columns: 5,
            rows: 4,
            west: 2.0,
            south: 44.0,
            east: 6.0,
            north: 47.0,
            no_data: Some(-88.888),
        }
    }

    fn plane(lon: f64, lat: f64) -> f64 {
        40.0 + 0.5 * lon + 0.25 * lat
    }

    fn bytes(hole: Option<(usize, usize)>) -> Bytes {
        let s = source();
        let mut out = Vec::new();
        for row in 0..s.rows {
            for column in 0..s.columns {
                let lon = s.west + column as f64;
                let lat = s.north - row as f64;
                let v = if hole == Some((column, row)) {
                    -88.888
                } else {
                    plane(lon, lat) as f32
                };
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        Bytes::from(out)
    }

    /// Serves one grid, and counts what it is asked: a download each.
    struct Server {
        body: Bytes,
        asked: AtomicUsize,
    }

    #[async_trait]
    impl GridFetcher for Server {
        async fn fetch_grid(&self, url: &Url) -> Result<Bytes, GridFetchError> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            if url.path().ends_with("datum.f32") {
                Ok(self.body.clone())
            } else {
                Err(GridFetchError(format!("404 for {url}")))
            }
        }
    }

    fn serving(body: Bytes) -> Server {
        Server {
            body,
            asked: AtomicUsize::new(0),
        }
    }

    /// The host's cache in front of the server.
    struct Cached<'a> {
        inner: &'a Server,
        kept: Mutex<HashMap<Url, Bytes>>,
    }

    #[async_trait]
    impl GridFetcher for Cached<'_> {
        async fn fetch_grid(&self, url: &Url) -> Result<Bytes, GridFetchError> {
            if let Some(b) = self.kept.lock().expect("cache").get(url) {
                return Ok(b.clone());
            }
            let b = self.inner.fetch_grid(url).await?;
            self.kept
                .lock()
                .expect("cache")
                .insert(url.clone(), b.clone());
            Ok(b)
        }
    }

    fn reference() -> VerticalReference {
        VerticalReference::Grid {
            epsg: 5720,
            source: source(),
        }
    }

    /// Inside its footprint the grid answers, bilinearly: on a plane, the
    /// plane, to the f32 the values are kept in.
    #[test]
    fn the_grid_answers_inside_its_footprint() {
        let server = serving(bytes(None));
        let model = block_on(VerticalModel::new(&reference(), &server)).expect("model");
        for (lon, lat) in [
            (2.0, 44.0),
            (6.0, 47.0),
            (3.3, 45.7),
            (5.9, 44.1),
            (4.0, 46.5),
        ] {
            let got = model.offset(lon, lat);
            assert!((got - plane(lon, lat)).abs() < 1e-4, "{lon}, {lat}: {got}");
        }
        assert!((model.ellipsoidal(3.3, 45.7, 1000.0) - 1000.0 - plane(3.3, 45.7)).abs() < 1e-4);
    }

    /// Outside the footprint, and beside a sample with no value, the world
    /// geoid answers — never the no-data value mixed in.
    #[test]
    fn the_world_geoid_answers_outside_the_grid_and_in_its_holes() {
        let world = WorldGeoid::new();
        let server = serving(bytes(None));
        let model = block_on(VerticalModel::new(&reference(), &server)).expect("model");
        for (lon, lat) in [(1.9, 45.0), (6.1, 45.0), (4.0, 47.2), (-60.0, -20.0)] {
            assert_eq!(
                model.offset(lon, lat),
                world.undulation(lon, lat),
                "{lon}, {lat}"
            );
        }
        let holed = serving(bytes(Some((2, 1))));
        let model = block_on(VerticalModel::new(&reference(), &holed)).expect("model");
        // Sample (2, 1) lies at 4° E, 46° N: the four cells around it.
        for (lon, lat) in [(3.5, 46.5), (4.5, 46.5), (3.5, 45.5), (4.5, 45.5)] {
            assert_eq!(
                model.offset(lon, lat),
                world.undulation(lon, lat),
                "{lon}, {lat}"
            );
        }
        assert!((model.offset(2.5, 44.5) - plane(2.5, 44.5)).abs() < 1e-4);
    }

    /// The grid is fetched when the model is made, through the host's
    /// fetcher: made twice through a caching fetcher, one download.
    #[test]
    fn the_host_s_cache_serves_the_second_model() {
        let server = serving(bytes(None));
        let cached = Cached {
            inner: &server,
            kept: Mutex::new(HashMap::new()),
        };
        let a = block_on(VerticalModel::new(&reference(), &cached)).expect("first");
        let b = block_on(VerticalModel::new(&reference(), &cached)).expect("second");
        assert_eq!(server.asked.load(Ordering::SeqCst), 1);
        assert_eq!(a.offset(3.3, 45.7), b.offset(3.3, 45.7));
        // Without the cache, a model is one download.
        let bare = serving(bytes(None));
        block_on(VerticalModel::new(&reference(), &bare)).expect("bare");
        assert_eq!(bare.asked.load(Ordering::SeqCst), 1);
        // The world geoid and the ellipsoid download nothing.
        block_on(VerticalModel::new(&VerticalReference::Egm96, &server)).expect("world");
        let flat = block_on(VerticalModel::new(&VerticalReference::Ellipsoid, &server));
        assert_eq!(flat.expect("ellipsoid").ellipsoidal(3.0, 45.0, 12.5), 12.5);
        assert_eq!(server.asked.load(Ordering::SeqCst), 1);
    }

    /// A grid whose bytes do not fit its description, one that cannot be
    /// fetched, one described with no area: refused, saying why.
    #[test]
    fn a_grid_that_does_not_fit_is_refused() {
        let short = serving(bytes(None).slice(..40));
        let refused = block_on(VerticalModel::new(&reference(), &short)).expect_err("short");
        assert!(matches!(
            refused,
            GeoidError::Length {
                expected: 80,
                len: 40,
                ..
            }
        ));

        let elsewhere = VerticalReference::Grid {
            epsg: 5720,
            source: OffsetGridSource {
                url: Url::parse("https://grids.example/missing.f32").expect("url"),
                ..source()
            },
        };
        let server = serving(bytes(None));
        let refused = block_on(VerticalModel::new(&elsewhere, &server)).expect_err("absent");
        assert!(refused.to_string().contains("404"), "{refused}");

        let flat = VerticalReference::Grid {
            epsg: 5720,
            source: OffsetGridSource {
                east: 2.0,
                ..source()
            },
        };
        let before = server.asked.load(Ordering::SeqCst);
        let refused = block_on(VerticalModel::new(&flat, &server)).expect_err("no area");
        assert!(matches!(refused, GeoidError::Layout { .. }));
        assert_eq!(
            server.asked.load(Ordering::SeqCst),
            before,
            "nothing fetched"
        );
    }

    /// A description whose size in bytes overflows is refused, saying why,
    /// before anything is fetched or allocated — not a panic, and not a
    /// size wrapped round to a small one that some bytes could match.
    #[test]
    fn a_grid_of_absurd_dimensions_is_refused_before_its_fetch() {
        let server = serving(bytes(None));
        for (columns, rows) in [(usize::MAX, 2), (2, usize::MAX), (usize::MAX / 4 + 1, 2)] {
            let absurd = OffsetGridSource {
                columns,
                rows,
                ..source()
            };
            let reference = VerticalReference::Grid {
                epsg: 5720,
                source: absurd.clone(),
            };
            let refused = block_on(VerticalModel::new(&reference, &server)).expect_err("absurd");
            assert!(
                matches!(&refused, GeoidError::Layout { why, .. } if why.contains("bytes")),
                "{columns} × {rows}: {refused}"
            );
            assert!(absurd.check().is_err());
            // Read straight from bytes, the same refusal.
            let direct = OffsetGrid::from_le_bytes(&absurd, &[]).expect_err("absurd, direct");
            assert!(matches!(direct, GeoidError::Layout { .. }), "{direct}");
        }
        assert_eq!(server.asked.load(Ordering::SeqCst), 0, "nothing fetched");
    }
}
