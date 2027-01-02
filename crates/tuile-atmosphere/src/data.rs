// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The sky's data: the air tables, the star table and the Moon's surface,
//! retrieved through a trait ([`SkyDataFetcher`]) into a store a renderer
//! reads ([`SkyData`]).
//!
//! # Where it comes from
//!
//! - **Native targets** embed the three files: [`SkyData::default`] holds
//!   them with no call and no network, and [`Embedded`] is the fetcher that
//!   hands them out.
//! - **wasm** embeds none of them: a server serves them, and [`Served`]
//!   retrieves them through a [`TileFetcher`] — the host's own transport.
//!   [`SkyData::default`] is empty there until the host fills it:
//!
//! ```ignore
//! let served = Served::new(base, Arc::new(WebFetcher));
//! let data = renderer.sky_data();
//! spawn_local(async move {
//!     for (asset, error) in load_all(&served, &data).await {
//!         // Say it, and ask again later: the store still lacks it.
//!     }
//! });
//! ```
//!
//! # What is drawn without them
//!
//! Nothing waits for them. Without the **air tables** there is no physical
//! atmosphere: the ground is drawn as without one, and the clear colour past
//! it. Without the **star table**, the sky has no star. Without the **Moon's
//! surface**, the Moon is a smooth, uniform disc of the same light.
//!
//! # Serving them
//!
//! Each is named by its content ([`SkyAsset::file_name`]): a server may let
//! it be cached for ever. `cargo run -p tuile-atmosphere --example
//! export_sky_data -- <directory>` writes the three under those names. Bytes
//! that are not the ones the build names are refused
//! ([`SkyDataError::Content`]).

// `#[async_trait]` puts `#[must_use]` on the boxed future it returns, which is
// must_use already: the expansion's, not ours to remove.
#![allow(clippy::double_must_use)]

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use bytes::Bytes;
use tuile_core::fetch::{FetchError, TileFetcher};
use url::Url;

use crate::hillaire::LutAtmosphere;
use crate::moon_surface::MoonSurface;
use crate::stars::StarTable;

#[cfg_attr(not(feature = "wgpu"), allow(dead_code))]
mod pins {
    include!(concat!(env!("OUT_DIR"), "/data_pins.rs"));
}

/// The star table's grid, texels.
#[cfg(feature = "wgpu")]
pub(crate) const STARS_SIZE: [u32; 2] = pins::STARS_SIZE;
/// The Moon's grid, cells.
#[cfg(feature = "wgpu")]
pub(crate) const MOON_SIZE: [u32; 2] = pins::MOON_SIZE;

/// One of the three files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkyAsset {
    /// A clear day's tables of the air
    /// ([`LutAtmosphere::table_bytes`]): every physical atmosphere is
    /// calibrated against them, whatever its parameters.
    AirTables,
    /// The star catalogue's table ([`StarTable`]).
    Stars,
    /// The Moon's albedo and relief ([`MoonSurface`]).
    Moon,
}

impl SkyAsset {
    /// The three, the one a day side needs first.
    pub const ALL: [Self; 3] = [Self::AirTables, Self::Stars, Self::Moon];

    fn pin(self) -> (&'static str, &'static str, usize, u64) {
        match self {
            Self::AirTables => (
                "air-tables",
                "bin",
                pins::AIR_TABLES_LEN,
                pins::AIR_TABLES_HASH,
            ),
            Self::Stars => ("stars", "bin", pins::STARS_LEN, pins::STARS_HASH),
            Self::Moon => ("moon", "bin", pins::MOON_LEN, pins::MOON_HASH),
        }
    }

    /// The name it is served under: its content hash in it, so that a name
    /// is only ever one content.
    pub fn file_name(self) -> String {
        let (stem, extension, _, hash) = self.pin();
        format!("{stem}.{hash:016x}.{extension}")
    }

    /// Its size, bytes, before any transport's compression.
    pub fn size(self) -> usize {
        self.pin().2
    }

    /// Whether `bytes` are the file this build names.
    fn check(self, bytes: &[u8]) -> Result<(), SkyDataError> {
        let (_, _, len, hash) = self.pin();
        let found = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
        });
        if bytes.len() == len && found == hash {
            Ok(())
        } else {
            Err(SkyDataError::Content {
                asset: self,
                message: format!(
                    "{} bytes of hash {found:016x}, not {}",
                    bytes.len(),
                    self.file_name()
                ),
            })
        }
    }
}

/// Why an asset is not held.
#[derive(Debug, thiserror::Error)]
pub enum SkyDataError {
    #[error(transparent)]
    Fetch(#[from] FetchError),
    /// What arrived is not the file this build names.
    #[error("{asset:?}: {message}")]
    Content { asset: SkyAsset, message: String },
}

/// Where the bytes of the sky's data come from: [`TileFetcher`]'s shape,
/// asked for by what it is rather than by where it is.
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
pub trait SkyDataFetcher: Send + Sync {
    async fn fetch(&self, asset: SkyAsset) -> Result<Bytes, FetchError>;
}

/// The files compiled into the program: native targets.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default, Clone, Copy)]
pub struct Embedded;

#[cfg(not(target_arch = "wasm32"))]
#[async_trait]
impl SkyDataFetcher for Embedded {
    async fn fetch(&self, asset: SkyAsset) -> Result<Bytes, FetchError> {
        Ok(Bytes::from_static(embedded::bytes(asset)))
    }
}

/// The files served under one directory, each by [`SkyAsset::file_name`],
/// retrieved through a [`TileFetcher`].
pub struct Served<F: ?Sized> {
    directory: Url,
    fetcher: Arc<F>,
}

impl<F: TileFetcher + ?Sized> Served<F> {
    /// The files under `directory`, with or without its closing `/`.
    pub fn new(mut directory: Url, fetcher: Arc<F>) -> Self {
        if !directory.path().ends_with('/') {
            let path = format!("{}/", directory.path());
            directory.set_path(&path);
        }
        Self { directory, fetcher }
    }

    /// Where `asset` is asked for.
    pub fn url(&self, asset: SkyAsset) -> Url {
        // A name of letters, digits and dots is a path segment as it is.
        let mut url = self.directory.clone();
        let path = format!("{}{}", url.path(), asset.file_name());
        url.set_path(&path);
        url
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<F: TileFetcher + ?Sized> SkyDataFetcher for Served<F> {
    async fn fetch(&self, asset: SkyAsset) -> Result<Bytes, FetchError> {
        self.fetcher.fetch(&self.url(asset)).await
    }
}

/// The Moon's surface as held, with the mean its disc is divided by.
#[derive(Debug, Clone, PartialEq)]
pub struct HeldMoon {
    pub surface: MoonSurface,
    /// [`MoonSurface::near_side_mean`] of it.
    pub near_side_mean: f64,
}

impl HeldMoon {
    fn of(surface: MoonSurface) -> Self {
        let near_side_mean = surface.near_side_mean();
        Self {
            surface,
            near_side_mean,
        }
    }
}

#[derive(Debug, Default)]
struct Held {
    /// Whether what is not installed is read from the program.
    embedded: bool,
    air: OnceLock<LutAtmosphere>,
    stars: OnceLock<StarTable>,
    moon: OnceLock<HeldMoon>,
}

/// What has arrived of the sky's data. A handle: its clones share one store,
/// which is filled while a renderer draws from it, and kept by a host that
/// builds a renderer again.
#[derive(Debug, Clone)]
pub struct SkyData(Arc<Held>);

impl Default for SkyData {
    /// On native targets the embedded files; on wasm, [`Self::empty`].
    fn default() -> Self {
        Self(Arc::new(Held {
            embedded: cfg!(not(target_arch = "wasm32")),
            ..Held::default()
        }))
    }
}

impl SkyData {
    /// A store holding nothing until it is installed, on any target.
    pub fn empty() -> Self {
        Self(Arc::new(Held::default()))
    }

    /// A clear day's air, once held.
    pub fn air(&self) -> Option<&LutAtmosphere> {
        let installed = self.0.air.get();
        #[cfg(not(target_arch = "wasm32"))]
        let installed = installed.or_else(|| self.0.embedded.then(embedded::air));
        installed
    }

    /// The star table, once held.
    pub fn stars(&self) -> Option<&StarTable> {
        let installed = self.0.stars.get();
        #[cfg(not(target_arch = "wasm32"))]
        let installed = installed.or_else(|| self.0.embedded.then(embedded::stars));
        installed
    }

    /// The Moon's surface, once held.
    pub fn moon(&self) -> Option<&HeldMoon> {
        let installed = self.0.moon.get();
        #[cfg(not(target_arch = "wasm32"))]
        let installed = installed.or_else(|| self.0.embedded.then(embedded::moon));
        installed
    }

    /// Whether `asset` is held.
    pub fn holds(&self, asset: SkyAsset) -> bool {
        // Without reading an embedded file that nothing has asked for yet.
        self.0.embedded
            || match asset {
                SkyAsset::AirTables => self.0.air.get().is_some(),
                SkyAsset::Stars => self.0.stars.get().is_some(),
                SkyAsset::Moon => self.0.moon.get().is_some(),
            }
    }

    /// Holds `asset`, read from `bytes`: refused unless they are the file
    /// this build names, and then the store is as it was.
    pub fn install(&self, asset: SkyAsset, bytes: &[u8]) -> Result<(), SkyDataError> {
        asset.check(bytes)?;
        let unread = |message| SkyDataError::Content { asset, message };
        match asset {
            SkyAsset::AirTables => {
                let air = LutAtmosphere::from_table_bytes(bytes).map_err(unread)?;
                #[cfg(feature = "wgpu")]
                crate::frame_light::prime_reference(&air);
                let _ = self.0.air.set(air);
            }
            SkyAsset::Stars => {
                let _ = self
                    .0
                    .stars
                    .set(StarTable::from_bytes(bytes).map_err(unread)?);
            }
            SkyAsset::Moon => {
                let surface = MoonSurface::from_bytes(bytes).map_err(unread)?;
                let _ = self.0.moon.set(HeldMoon::of(surface));
            }
        }
        Ok(())
    }
}

/// Retrieves `asset` into `data`, unless it is held already.
pub async fn load(
    fetcher: &(impl SkyDataFetcher + ?Sized),
    data: &SkyData,
    asset: SkyAsset,
) -> Result<(), SkyDataError> {
    if data.holds(asset) {
        return Ok(());
    }
    let bytes = fetcher.fetch(asset).await?;
    data.install(asset, &bytes)
}

/// Retrieves all three into `data` at once, each held as it arrives: what
/// failed, and why. One that fails holds nothing back.
pub async fn load_all(
    fetcher: &(impl SkyDataFetcher + ?Sized),
    data: &SkyData,
) -> Vec<(SkyAsset, SkyDataError)> {
    let [air, stars, moon] = SkyAsset::ALL;
    let (a, s, m) = futures_util::future::join3(
        load(fetcher, data, air),
        load(fetcher, data, stars),
        load(fetcher, data, moon),
    )
    .await;
    [(air, a), (stars, s), (moon, m)]
        .into_iter()
        .filter_map(|(asset, loaded)| loaded.err().map(|e| (asset, e)))
        .collect()
}

/// The embedded files, each read once per process.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod embedded {
    use super::*;

    pub(super) fn bytes(asset: SkyAsset) -> &'static [u8] {
        match asset {
            SkyAsset::AirTables => crate::hillaire::TODAY_TABLES,
            SkyAsset::Stars => include_bytes!("stars.table"),
            SkyAsset::Moon => include_bytes!("moon.surface"),
        }
    }

    pub(crate) fn air() -> &'static LutAtmosphere {
        static AIR: OnceLock<LutAtmosphere> = OnceLock::new();
        AIR.get_or_init(LutAtmosphere::today)
    }

    pub(crate) fn stars() -> &'static StarTable {
        static STARS: OnceLock<StarTable> = OnceLock::new();
        STARS.get_or_init(|| {
            StarTable::from_bytes(bytes(SkyAsset::Stars)).expect("stars.table, as committed")
        })
    }

    pub(crate) fn moon() -> &'static HeldMoon {
        static MOON: OnceLock<HeldMoon> = OnceLock::new();
        MOON.get_or_init(|| {
            HeldMoon::of(
                MoonSurface::from_bytes(bytes(SkyAsset::Moon)).expect("moon.surface, as committed"),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// A server of the embedded files by their names, less the ones it is
    /// told to lack; what it was asked for, kept.
    #[derive(Default)]
    struct Server {
        lacking: Vec<SkyAsset>,
        asked: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl TileFetcher for Server {
        async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
            self.asked.lock().expect("asked").push(url.to_string());
            let asset = SkyAsset::ALL
                .into_iter()
                .filter(|a| !self.lacking.contains(a))
                .find(|a| url.path().ends_with(&format!("/sky/{}", a.file_name())))
                .ok_or_else(|| FetchError::NotFound(url.clone()))?;
            Ok(Bytes::from_static(embedded::bytes(asset)))
        }
    }

    fn served(server: &Arc<Server>) -> Served<Server> {
        let directory = Url::parse("https://host.test/sky").expect("url");
        Served::new(directory, Arc::clone(server))
    }

    #[test]
    fn an_empty_store_holds_nothing_and_the_default_one_the_embedded_files() {
        let (empty, embedded) = (SkyData::empty(), SkyData::default());
        assert!(empty.air().is_none() && empty.stars().is_none() && empty.moon().is_none());
        assert!(SkyAsset::ALL.iter().all(|&a| !empty.holds(a)));
        assert!(
            embedded.air().is_some() && embedded.stars().is_some() && embedded.moon().is_some()
        );
        assert!(SkyAsset::ALL.iter().all(|&a| embedded.holds(a)));
    }

    /// What is served under the names of a build is held as the embedded
    /// files are, and one file missing holds none of the others back.
    #[test]
    fn served_files_arrive_as_the_embedded_ones() {
        let server = Arc::new(Server {
            lacking: vec![SkyAsset::Stars],
            ..Server::default()
        });
        let data = SkyData::empty();
        let failed = pollster::block_on(load_all(&served(&server), &data));
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert!(matches!(
            failed[0],
            (
                SkyAsset::Stars,
                SkyDataError::Fetch(FetchError::NotFound(_))
            )
        ));
        assert!(data.stars().is_none());
        let whole = SkyData::default();
        assert_eq!(
            data.air().map(LutAtmosphere::table_bytes),
            whole.air().map(LutAtmosphere::table_bytes)
        );
        assert_eq!(data.moon(), whole.moon());
        let mut asked = server.asked.lock().expect("asked").clone();
        asked.sort();
        let mut names = SkyAsset::ALL.map(|a| format!("https://host.test/sky/{}", a.file_name()));
        names.sort();
        assert_eq!(asked, names);
    }

    /// What is held is not asked for again.
    #[test]
    fn a_held_file_is_not_asked_for_again() {
        let server = Arc::new(Server::default());
        let data = SkyData::empty();
        let from = served(&server);
        pollster::block_on(load(&from, &data, SkyAsset::Stars)).expect("served");
        pollster::block_on(load(&from, &data, SkyAsset::Stars)).expect("held");
        assert_eq!(server.asked.lock().expect("asked").len(), 1);
        assert_eq!(data.stars(), SkyData::default().stars());
    }

    /// Another content under a name — a byte changed, one short, a page in
    /// its place — is refused, and the store is as it was.
    #[test]
    fn bytes_that_are_not_the_named_file_are_refused() {
        let data = SkyData::empty();
        for asset in SkyAsset::ALL {
            let whole = embedded::bytes(asset);
            assert_eq!(whole.len(), asset.size());
            let mut changed = whole.to_vec();
            *changed.last_mut().expect("bytes") ^= 1;
            for other in [&changed[..], &whole[..whole.len() - 1], b"<html></html>"] {
                let refused = data.install(asset, other);
                assert!(
                    matches!(refused, Err(SkyDataError::Content { .. })),
                    "{asset:?}: {refused:?}"
                );
                assert!(!data.holds(asset), "{asset:?}");
            }
            data.install(asset, whole).expect("the file itself");
            assert!(data.holds(asset), "{asset:?}");
        }
    }
}
