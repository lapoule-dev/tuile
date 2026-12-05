// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The ground a path is flown over, read from a quantized-mesh terrain
//! source: the tile that holds the place, at the level asked for (or the
//! deepest coarser one the source has), its surface read at the place
//! ([`tuile_terrain::QuantizedMesh::height_at_uv`]). Tiles are fetched once
//! and kept for the run.
//!
//! The source is [`tuile_terrain::TerrainSource`], the seam the renderer's
//! terrain sits behind; the binary opens an HTTP one at a `layer.json`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use tuile_core::fetch::HttpFetcher;
use tuile_tape::follow::Ground;
use tuile_terrain::{
    decode, GeographicTilingScheme, HttpTerrainSource, QuantizedMesh, TerrainSource, TileCoord,
};

/// A tile's surface, or that the source has none of it.
type Held = Option<Rc<QuantizedMesh>>;

/// A terrain read as a [`Ground`].
pub struct TerrainGround {
    source: Arc<dyn TerrainSource>,
    level: u32,
    runtime: tokio::runtime::Runtime,
    tiles: RefCell<HashMap<TileCoord, Held>>,
}

impl TerrainGround {
    /// Over `source`, reading the tiles of `level`.
    pub fn new(source: Arc<dyn TerrainSource>, level: u32) -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("no runtime to fetch terrain with: {e}"))?;
        Ok(Self {
            source,
            level,
            runtime,
            tiles: RefCell::new(HashMap::new()),
        })
    }

    /// Over the terrain whose `layer.json` is at `url`.
    pub fn open(url: &str, level: u32) -> Result<Self, String> {
        let url = url::Url::parse(url).map_err(|e| format!("--terrain-url {url}: {e}"))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("no runtime to fetch terrain with: {e}"))?;
        let source = runtime
            .block_on(HttpTerrainSource::open(
                Arc::new(HttpFetcher::default()),
                url,
            ))
            .map_err(|e| e.to_string())?;
        Self::new(Arc::new(source), level)
    }

    /// The tile of `level` holding the place, radians.
    fn tile_at(level: u32, lon: f64, lat: f64) -> TileCoord {
        use std::f64::consts::{FRAC_PI_2, PI};
        let scheme = GeographicTilingScheme::default();
        let (nx, ny) = (scheme.tiles_x(level), scheme.tiles_y(level));
        let x = ((lon + PI) / (2.0 * PI) * nx as f64).floor();
        let y = ((lat + FRAC_PI_2) / PI * ny as f64).floor();
        TileCoord::new(level, (x as u64).min(nx - 1), (y as u64).min(ny - 1))
    }

    fn mesh(&self, coord: TileCoord) -> Held {
        if let Some(held) = self.tiles.borrow().get(&coord) {
            return held.clone();
        }
        let held = match self.runtime.block_on(self.source.fetch_tile(coord)) {
            Ok(fetched) => match decode(&fetched.value) {
                Ok(mesh) => Some(Rc::new(mesh)),
                Err(e) => {
                    tracing::warn!("terrain tile {coord:?} does not decode: {e}");
                    None
                }
            },
            Err(e) => {
                if !e.is_absence() {
                    tracing::warn!("terrain tile {coord:?} not fetched: {e}");
                }
                None
            }
        };
        self.tiles.borrow_mut().insert(coord, held.clone());
        held
    }
}

impl Ground for TerrainGround {
    fn height(&self, lon_deg: f64, lat_deg: f64) -> Option<f64> {
        let (lon, lat) = (lon_deg.to_radians(), lat_deg.to_radians());
        let scheme = GeographicTilingScheme::default();
        (0..=self.level).rev().find_map(|level| {
            let coord = Self::tile_at(level, lon, lat);
            let rect = scheme.tile_rect(coord);
            let u = ((lon - rect.west) / rect.width()).clamp(0.0, 1.0);
            let v = ((lat - rect.south) / rect.height()).clamp(0.0, 1.0);
            self.mesh(coord)?.height_at_uv(u, v)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuile_terrain::{GeoRect, HeightfieldSource, Heights};

    /// `500 + 1000 (lon° − 1)` metres, over two degrees of longitude.
    struct Slope;

    impl Heights for Slope {
        fn height(&self, lon_deg: f64, _lat_deg: f64) -> f64 {
            500.0 + 1000.0 * (lon_deg - 1.0)
        }
        fn footprint(&self) -> GeoRect {
            GeoRect::from_degrees(0.0, 43.0, 2.0, 45.0)
        }
    }

    /// The ground read through a source is the relief's, at the level asked
    /// for and, where the source has no tile that deep, from a coarser one.
    #[test]
    fn a_terrain_source_is_read_as_a_ground() {
        let source = Arc::new(HeightfieldSource::new(Slope, 7));
        for level in [7, 11] {
            let ground = TerrainGround::new(source.clone(), level).expect("ground");
            for lon in [0.3, 1.0, 1.77] {
                let got = ground.height(lon, 43.9).expect("a height");
                let want = Slope.height(lon, 43.9);
                assert!(
                    (got - want).abs() < 1.0,
                    "{got} against {want}, level {level}"
                );
            }
        }
        // Off the footprint the source's tiles are the ellipsoid's.
        let ground = TerrainGround::new(source, 7).expect("ground");
        let off = ground.height(-100.0, 10.0).expect("the ellipsoid's");
        assert!(off.abs() < 1.0, "{off}");
    }
}
