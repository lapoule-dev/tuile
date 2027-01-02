// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Imagery layers stacked into one: a base that covers the world, and
//! layers above it that cover what they cover.
//!
//! A national orthophoto starts at level 6 and stops at its borders; a
//! labels layer is transparent but for its words. Neither may leave ground
//! uncovered: shallower than a layer's first level, outside its box, where
//! its server has no tile, the layer below shows, down to the base. Black
//! ground is never an answer.
//!
//! [`StackedImagery`] is an [`ImageryProvider`] like any other: the engine
//! drapes its tiles, and the graphics budget counts each draped tile once,
//! in the imagery class, as it counts any imagery tile. The layers' own
//! tiles are fetched, laid over one another on the CPU and let go; only the
//! result reaches the GPU.
//!
//! A tile is answered, from the top layer down:
//!
//! - a layer **contributes** at a tile when the tile is at or deeper than
//!   its first level, meets its box, and its server has the tile; deeper
//!   than its last level, its deepest ancestor is cut and enlarged;
//! - when the topmost contributing layer is opaque (a JPEG, or an image
//!   with no transparent texel), its bytes are the answer as served;
//! - when no layer above the base contributes, the base's bytes are the
//!   answer as served;
//! - otherwise the contributing layers are laid over the base, each by its
//!   alpha, and the result is encoded once, as PNG.
//!
//! All layers share the base's projection: laying a tile of one grid over a
//! tile of another would need a reprojection the stack does not do, and a
//! stack of mixed grids is refused ([`StackError::Grid`]). A layer of
//! another tile size is resampled to the base's.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use image::{imageops, RgbaImage};

use crate::content::DecodedTexture;
use crate::fetch::{FetchError, Fetched};
use crate::raster::{
    decode_image, GeoRect, ImageryCoord, ImageryProvider, ImageryTerms, RasterError, Storage,
    TilingScheme,
};

/// One layer above the base: its tiles, and the box it covers.
#[derive(Clone)]
pub struct Layer {
    pub imagery: Arc<dyn ImageryProvider>,
    /// Radians. `None`: wherever its server has tiles.
    pub bounds: Option<GeoRect>,
}

/// Why layers cannot be stacked.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StackError {
    /// A layer is cut on another projection than the base's.
    #[error("layer {0} is on another grid than the base")]
    Grid(usize),
    /// A layer's terms forbid it a view with another provider's imagery.
    #[error("layer {0} may not share a view with the imagery under it")]
    Mixing(usize),
}

/// The base and the layers above it, as one imagery: see the module.
pub struct StackedImagery {
    base: Arc<dyn ImageryProvider>,
    above: Vec<Layer>,
    scheme: TilingScheme,
    terms: ImageryTerms,
}

impl StackedImagery {
    /// `above` laid over `base`, bottom first.
    pub fn new(base: Arc<dyn ImageryProvider>, above: Vec<Layer>) -> Result<Self, StackError> {
        let mut scheme = base.tiling_scheme();
        let mut terms = base.terms();
        for (i, layer) in above.iter().enumerate() {
            let own = layer.imagery.tiling_scheme();
            if own.projection != scheme.projection || own.root_tiles_x != scheme.root_tiles_x {
                return Err(StackError::Grid(i));
            }
            scheme.maximum_level = scheme.maximum_level.max(own.maximum_level);
            let layer_terms = layer.imagery.terms();
            let others = std::iter::once(&base).chain(above[..i].iter().map(|l| &l.imagery));
            for other in others {
                if !layer_terms.may_share_a_view_with(&other.terms()) {
                    return Err(StackError::Mixing(i));
                }
            }
            terms = terms.joined_with(&layer_terms);
        }
        Ok(Self {
            base,
            above,
            scheme,
            terms,
        })
    }

    /// Whether `layer` may have a tile at `c`.
    fn reaches(&self, layer: &Layer, c: ImageryCoord) -> bool {
        let own = layer.imagery.tiling_scheme();
        c.level >= own.minimum_level
            && layer
                .bounds
                .is_none_or(|b| meets(&b, &self.scheme.tile_rect(c)))
    }

    /// The layers above the base that have a tile at `c`, top first, each
    /// with its bytes as served or, past its last level, its ancestor cut
    /// and enlarged.
    async fn contributions(&self, c: ImageryCoord) -> Result<Vec<Answer>, RasterError> {
        let mut found = Vec::new();
        for layer in self.above.iter().rev() {
            if !self.reaches(layer, c) {
                continue;
            }
            match tile_of(layer.imagery.as_ref(), c)
                .await
                .and_then(Answer::seen)
            {
                Ok(answer) => {
                    let opaque = answer.is_opaque();
                    found.push(answer);
                    if opaque {
                        break;
                    }
                }
                Err(RasterError::Fetch(FetchError::NotFound(_))) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(found)
    }
}

/// A layer's tile: its bytes as served, the same decoded, or a picture
/// made from an ancestor.
enum Answer {
    Served(Fetched<Bytes>),
    Seen(Fetched<Bytes>, RgbaImage),
    Made(Fetched<RgbaImage>),
}

impl Answer {
    /// The same, decoded unless it is a JPEG, which has no alpha: whether
    /// it hides what is under it is then known.
    fn seen(self) -> Result<Self, RasterError> {
        match self {
            Self::Served(f) if !is_jpeg(&f.value) => {
                let img = rgba(decode_image(&f.value)?)?;
                Ok(Self::Seen(f, img))
            }
            other => Ok(other),
        }
    }

    fn is_opaque(&self) -> bool {
        match self {
            Self::Served(f) => is_jpeg(&f.value),
            Self::Seen(_, img) => img.pixels().all(|p| p[3] == 255),
            Self::Made(f) => f.value.pixels().all(|p| p[3] == 255),
        }
    }

    fn picture(self, size: u32) -> Result<Fetched<RgbaImage>, RasterError> {
        let made = match self {
            Self::Served(f) => f.try_map(|bytes| decode_image(&bytes).and_then(rgba))?,
            Self::Seen(f, img) => f.map(|_| img),
            Self::Made(f) => f,
        };
        Ok(made.map(|img| {
            if img.width() == size && img.height() == size {
                img
            } else {
                imageops::resize(&img, size, size, imageops::FilterType::Triangle)
            }
        }))
    }

    fn into_bytes(self) -> Result<Fetched<Bytes>, RasterError> {
        match self {
            Self::Served(f) | Self::Seen(f, _) => Ok(f),
            Self::Made(f) => f.try_map(|img| png(&img)),
        }
    }
}

/// `imagery`'s tile at `c`; past its last level, its deepest ancestor's
/// quarter, enlarged.
async fn tile_of(imagery: &dyn ImageryProvider, c: ImageryCoord) -> Result<Answer, RasterError> {
    let deepest = imagery.tiling_scheme().maximum_level;
    if c.level <= deepest {
        return imagery.fetch_tile_bytes(c).await.map(Answer::Served);
    }
    let up = c.level - deepest;
    let ancestor = ImageryCoord {
        level: deepest,
        x: c.x >> up,
        y: c.y >> up,
    };
    let fetched = imagery.fetch_tile_bytes(ancestor).await?;
    fetched
        .try_map(|bytes| {
            let img = rgba(decode_image(&bytes)?)?;
            let span = 1u64 << up;
            let (w, h) = (img.width(), img.height());
            let (cw, ch) = (
                (u64::from(w) / span).max(1) as u32,
                (u64::from(h) / span).max(1) as u32,
            );
            let (ox, oy) = ((c.x % span) as u32 * cw, (c.y % span) as u32 * ch);
            let part = imageops::crop_imm(&img, ox.min(w - cw), oy.min(h - ch), cw, ch).to_image();
            Ok(imageops::resize(
                &part,
                w,
                h,
                imageops::FilterType::Triangle,
            ))
        })
        .map(Answer::Made)
}

fn is_jpeg(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xD8])
}

fn rgba(texture: DecodedTexture) -> Result<RgbaImage, RasterError> {
    let (w, h) = (texture.width, texture.height);
    let pixels = texture
        .rgba8()
        .ok_or_else(|| RasterError::Image("a layer decoded to compressed texels".into()))?
        .to_vec();
    RgbaImage::from_raw(w, h, pixels)
        .ok_or_else(|| RasterError::Image("texels short of the size".into()))
}

fn png(img: &RgbaImage) -> Result<Bytes, RasterError> {
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| RasterError::Image(e.to_string()))?;
    Ok(Bytes::from(out.into_inner()))
}

/// Whether two rectangles share ground. Longitudes across the antimeridian
/// (west > east) are taken as two spans.
fn meets(a: &GeoRect, b: &GeoRect) -> bool {
    let spans = |r: &GeoRect| -> Vec<(f64, f64)> {
        if r.west <= r.east {
            vec![(r.west, r.east)]
        } else {
            vec![
                (r.west, std::f64::consts::PI),
                (-std::f64::consts::PI, r.east),
            ]
        }
    };
    let lon = spans(a)
        .iter()
        .any(|x| spans(b).iter().any(|y| x.0 < y.1 && y.0 < x.1));
    lon && a.south < b.north && b.south < a.north
}

/// `top` laid over `bottom` by its alpha.
fn over(bottom: &mut RgbaImage, top: &RgbaImage) {
    for (b, t) in bottom.pixels_mut().zip(top.pixels()) {
        let a = u32::from(t[3]);
        if a == 0 {
            continue;
        }
        let keep = 255 - a;
        for (bc, tc) in b.0.iter_mut().zip(t.0).take(3) {
            *bc = ((u32::from(tc) * a + u32::from(*bc) * keep + 127) / 255) as u8;
        }
        b[3] = (a + (u32::from(b[3]) * keep + 127) / 255) as u8;
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl ImageryProvider for StackedImagery {
    fn tiling_scheme(&self) -> TilingScheme {
        self.scheme
    }

    /// The stricter of every layer's, as a ground.
    fn terms(&self) -> ImageryTerms {
        self.terms
    }

    /// The layers' generations, folded: any layer's new tiles are a new
    /// stack.
    fn generation(&self) -> u64 {
        self.above.iter().fold(self.base.generation(), |g, layer| {
            g.wrapping_mul(0x0100_0000_01B3) ^ layer.imagery.generation()
        })
    }

    async fn fetch_tile_bytes(&self, c: ImageryCoord) -> Result<Fetched<Bytes>, RasterError> {
        let mut found = self.contributions(c).await?;
        // The lowest contributor hides the base when it is opaque.
        let ground = match found.pop() {
            Some(lowest) if lowest.is_opaque() => lowest,
            lowest => {
                found.extend(lowest);
                tile_of(self.base.as_ref(), c).await?
            }
        };
        if found.is_empty() {
            return ground.into_bytes();
        }
        let size = self.scheme.tile_size;
        let mut ground = ground.picture(size)?;
        for layer in found.into_iter().rev() {
            let top = layer.picture(size)?;
            over(&mut ground.value, &top.value);
            ground.ttl = match (ground.ttl, top.ttl) {
                (Some(a), Some(b)) => Some(a.min(b)),
                // A lifetime the origin did not state is not the other's:
                // under header-only terms the stack has none.
                (_, _) if self.terms.storage == Storage::OriginHeadersOnly => None,
                (a, b) => a.or(b),
            };
        }
        ground.try_map(|img| png(&img))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::DecodedImagery;
    use std::sync::Mutex;
    use url::Url;

    /// A layer of one colour, served as PNG, from `first` to `last` level,
    /// absent where `missing` says.
    struct Painted {
        colour: [u8; 4],
        scheme: TilingScheme,
        missing: Vec<ImageryCoord>,
        asked: Mutex<Vec<ImageryCoord>>,
    }

    impl Painted {
        fn new(colour: [u8; 4], first: u32, last: u32, size: u32) -> Arc<Self> {
            Arc::new(Self {
                colour,
                scheme: TilingScheme::web_mercator()
                    .with_tile_size(size)
                    .with_levels(first, last),
                missing: Vec::new(),
                asked: Mutex::new(Vec::new()),
            })
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    impl ImageryProvider for Painted {
        fn tiling_scheme(&self) -> TilingScheme {
            self.scheme
        }

        async fn fetch_tile_bytes(&self, c: ImageryCoord) -> Result<Fetched<Bytes>, RasterError> {
            self.asked.lock().unwrap().push(c);
            if self.missing.contains(&c)
                || c.level < self.scheme.minimum_level
                || c.level > self.scheme.maximum_level
            {
                return Err(RasterError::Fetch(FetchError::NotFound(
                    Url::parse("https://tiles.example.org/none").unwrap(),
                )));
            }
            let size = self.scheme.tile_size;
            png(&RgbaImage::from_pixel(size, size, image::Rgba(self.colour))).map(Fetched::undated)
        }
    }

    fn colour_at(stack: &StackedImagery, c: ImageryCoord) -> [u8; 4] {
        let tile = futures_executor::block_on(stack.fetch_tile(c)).expect("a tile");
        let rgba = tile.value.rgba8().unwrap();
        [rgba[0], rgba[1], rgba[2], rgba[3]]
    }

    const BLUE: [u8; 4] = [0, 0, 200, 255];
    const ORTHO: [u8; 4] = [90, 120, 60, 255];

    fn c(level: u32, x: u64, y: u64) -> ImageryCoord {
        ImageryCoord { level, x, y }
    }

    /// Shallower than a layer's first level, outside its box, and where its
    /// server has no tile, the base is drawn: never a hole.
    #[test]
    fn below_its_floor_and_outside_its_box_the_base_shows() {
        let base = Painted::new(BLUE, 0, 18, 256);
        let mut ortho = Painted::new(ORTHO, 6, 19, 256);
        Arc::get_mut(&mut ortho).unwrap().missing = vec![c(8, 129, 90)];
        // About 5°W..10°E, 41°N..51.5°N.
        let bounds = GeoRect {
            west: (-5.0f64).to_radians(),
            south: 41.0f64.to_radians(),
            east: 10.0f64.to_radians(),
            north: 51.5f64.to_radians(),
        };
        let stack = StackedImagery::new(
            base.clone(),
            vec![Layer {
                imagery: ortho.clone(),
                bounds: Some(bounds),
            }],
        )
        .unwrap();
        assert_eq!(stack.tiling_scheme().minimum_level, 0);
        assert_eq!(stack.tiling_scheme().maximum_level, 19);
        // Level 3: shallower than the floor.
        assert_eq!(colour_at(&stack, c(3, 4, 2)), BLUE);
        // Level 8 inside the box: 2.8°E..4.2°E, 46.2°N..47.1°N.
        assert_eq!(colour_at(&stack, c(8, 130, 90)), ORTHO);
        // Level 8, a tile the server lacks.
        assert_eq!(colour_at(&stack, c(8, 129, 90)), BLUE);
        // Level 8 over the Pacific: outside the box, never asked.
        let asked_before = ortho.asked.lock().unwrap().len();
        assert_eq!(colour_at(&stack, c(8, 10, 100)), BLUE);
        assert_eq!(ortho.asked.lock().unwrap().len(), asked_before);
    }

    /// An opaque layer's tile is the answer as served: the base is not
    /// asked. Past the base's last level, a translucent layer is laid over
    /// the base's ancestor, enlarged.
    #[test]
    fn an_opaque_layer_hides_the_base_and_a_translucent_one_is_laid_over_it() {
        let base = Painted::new(BLUE, 0, 18, 256);
        let ortho = Painted::new(ORTHO, 6, 19, 256);
        let labels = Painted::new([255, 255, 255, 0], 0, 19, 512);
        let stack = StackedImagery::new(
            base.clone(),
            vec![
                Layer {
                    imagery: ortho.clone(),
                    bounds: None,
                },
                Layer {
                    imagery: labels,
                    bounds: None,
                },
            ],
        )
        .unwrap();
        // The labels are fully transparent here: the ortho shows through,
        // and the base is never asked.
        assert_eq!(colour_at(&stack, c(10, 500, 300)), ORTHO);
        assert!(base.asked.lock().unwrap().is_empty());
        // Below the ortho's floor the labels lie over the base.
        assert_eq!(colour_at(&stack, c(2, 1, 1)), BLUE);
        // Level 19 is past the base's last: its level-18 ancestor is used.
        let only_base = StackedImagery::new(
            base.clone(),
            vec![Layer {
                imagery: Painted::new([255, 0, 0, 128], 0, 19, 256),
                bounds: None,
            }],
        )
        .unwrap();
        let mixed = colour_at(&only_base, c(19, 1000, 1000));
        assert_eq!(mixed[3], 255);
        assert!(mixed[0] > 100 && mixed[2] > 80, "{mixed:?}");
        assert!(base.asked.lock().unwrap().contains(&c(18, 500, 500)));
    }

    /// Layers on another projection are refused, by position.
    #[test]
    fn a_layer_on_another_grid_is_refused() {
        struct Geographic;
        #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
        #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
        impl ImageryProvider for Geographic {
            fn tiling_scheme(&self) -> TilingScheme {
                TilingScheme::geographic()
            }
            async fn fetch_tile_bytes(
                &self,
                _: ImageryCoord,
            ) -> Result<Fetched<Bytes>, RasterError> {
                Err(RasterError::Provider("never asked".into()))
            }
        }
        let refused = StackedImagery::new(
            Painted::new(BLUE, 0, 18, 256),
            vec![Layer {
                imagery: Arc::new(Geographic),
                bounds: None,
            }],
        );
        assert_eq!(refused.err(), Some(StackError::Grid(0)));
    }

    /// A painted layer under stated terms, its tiles with a stated lifetime.
    struct Bound {
        inner: Arc<Painted>,
        terms: ImageryTerms,
        ttl: Option<std::time::Duration>,
    }

    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    impl ImageryProvider for Bound {
        fn tiling_scheme(&self) -> TilingScheme {
            self.inner.tiling_scheme()
        }
        fn terms(&self) -> ImageryTerms {
            self.terms
        }
        async fn fetch_tile_bytes(&self, c: ImageryCoord) -> Result<Fetched<Bytes>, RasterError> {
            let tile = self.inner.fetch_tile_bytes(c).await?;
            Ok(Fetched {
                ttl: self.ttl,
                ..tile
            })
        }
    }

    fn held(family: Option<&'static str>, ttl: Option<u64>, colour: [u8; 4]) -> Arc<Bound> {
        Arc::new(Bound {
            inner: Painted::new(colour, 0, 18, 256),
            terms: ImageryTerms {
                storage: Storage::OriginHeadersOnly,
                prefetch: crate::raster::Prefetch::Forbidden,
                mixing: crate::raster::Mixing::Exclusive,
                layer: crate::raster::Layer::Base,
                family,
            },
            ttl: ttl.map(std::time::Duration::from_secs),
        })
    }

    /// Imagery that may be drawn with its own family only is refused beside
    /// another's, by position; beside its own it is stacked, the terms of
    /// the stack are the stricter, and a layer with no stated lifetime
    /// leaves the composite none.
    #[test]
    fn exclusive_imagery_is_stacked_with_its_own_family_only() {
        let alone = StackedImagery::new(
            held(Some("maps"), Some(60), BLUE),
            vec![Layer {
                imagery: Painted::new([200, 0, 0, 128], 0, 18, 256),
                bounds: None,
            }],
        );
        assert_eq!(alone.err(), Some(StackError::Mixing(0)));
        let other = StackedImagery::new(
            held(Some("maps"), Some(60), BLUE),
            vec![Layer {
                imagery: held(Some("elsewhere"), Some(60), [200, 0, 0, 128]),
                bounds: None,
            }],
        );
        assert_eq!(other.err(), Some(StackError::Mixing(0)));

        let stack = |overlay_ttl| {
            StackedImagery::new(
                held(Some("maps"), Some(60), BLUE),
                vec![Layer {
                    imagery: held(Some("maps"), overlay_ttl, [200, 0, 0, 128]),
                    bounds: None,
                }],
            )
            .expect("one family")
        };
        let terms = stack(Some(30)).terms();
        assert_eq!(terms.storage, Storage::OriginHeadersOnly);
        assert_eq!(terms.mixing, crate::raster::Mixing::Exclusive);
        let at = c(3, 1, 1);
        let ttl = |stack: StackedImagery| {
            futures_executor::block_on(stack.fetch_tile_bytes(at))
                .expect("a tile")
                .ttl
        };
        assert_eq!(
            ttl(stack(Some(30))),
            Some(std::time::Duration::from_secs(30))
        );
        assert_eq!(ttl(stack(None)), None, "no stated lifetime, none kept");
    }
}
