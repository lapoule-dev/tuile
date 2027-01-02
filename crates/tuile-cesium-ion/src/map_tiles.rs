// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! # Externally-hosted 2D map tiles
//!
//! An ion imagery asset whose `externalType` is [`EXTERNAL_TYPE`] is a set of
//! 2D map tiles another service hosts: satellite, satellite with labels,
//! roadmap, terrain, or the labels alone as a transparent overlay. ion stands
//! between the two: it holds the account with the service and its endpoint
//! hands out what the tiles are fetched under.
//!
//! ```text
//! options: { url, key, session, expiry, tileWidth, tileHeight, imageFormat }
//! tile:     {url}v1/2dtiles/{z}/{x}/{y}?session=…&key=…
//! viewport: {url}tile/v1/viewport?session=…&key=…&zoom=…&north=…&south=…&east=…&west=…
//! ```
//!
//! ## The session
//!
//! It is held by the provider of the tiles, not made here. The service's
//! documentation states a lifetime ("currently two weeks, but this might
//! change") and describes no renewal call: a renewal is a new session, and
//! the one who makes sessions is ion. So a session is renewed by asking the
//! endpoint again, **past any cache**, and the lifetime in force is the
//! `expiry` the endpoint states, never a number written here. An endpoint
//! that states none (ion's, today) gives a session of unknown lifetime: it
//! is held until the service refuses a tile.
//!
//! - **Before it lapses.** [`Renewal`] says when, as a share of the stated
//!   lifetime or as a margin before the stated expiry; the host specifies it.
//! - **A refused tile.** A 401 or 403 renews once and asks again.
//! - **A renewal that fails** keeps the session in hand: the tiles drawn
//!   stay drawn, and tiles are asked for under the old session for as long
//!   as the service accepts it. A renewal that answers a session no newer
//!   than the one held is a failed renewal.
//! - **Many tiles at once** renew once: the first to find the session lapsing
//!   renews, the others find it renewed.
//!
//! ## Terms, as data
//!
//! [`MapTilesImagery::terms`] states what the service's policies say, for the
//! store, the prefetcher and a scene validator to read: tiles are kept only as
//! the response's caching headers allow ([`Storage::OriginHeadersOnly`]),
//! never fetched ahead ([`Prefetch::Forbidden`]), and not drawn with another
//! provider's maps ([`Mixing::Exclusive`]). The labels-only theme is an
//! overlay ([`Layer::Overlay`]).
//!
//! ## Credits
//!
//! The service requires the attribution of the data in view, which depends on
//! the viewport: [`ImageryProvider::attribution`] asks the viewport endpoint
//! and answers one line — the credits ion lists, then the data's copyright.
//! The service also requires its **logo**; the credit ion lists carries the
//! logo's address ([`tuile_planetary::Credit::logo`]), and drawing it is a
//! host's job.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::lock::Mutex as AsyncMutex;
use serde::Deserialize;
use tuile_core::fetch::{redact, FetchError, Fetched};
use tuile_core::raster::{
    GeoRect, ImageryCoord, ImageryProvider, ImageryTerms, Layer, Mixing, Prefetch, RasterError,
    Storage, TilingScheme,
};
use url::Url;

use crate::{Attribution, ImageryEndpoint, ImageryOptions, IonClient, IonError};
use tuile_core::fetch::{HttpAnswer, HttpGet};

/// The `externalType` of an ion imagery asset served as external 2D map tiles.
pub const EXTERNAL_TYPE: &str = "GOOGLE_2D_MAPS";

/// The deepest zoom the service documents: 0 (the world) to 22.
const DEEPEST_LEVEL: u32 = 22;

/// The theme of a set of tiles, when the endpoint says what the session was
/// made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapTheme {
    Satellite,
    SatelliteWithLabels,
    Roadmap,
    Terrain,
    /// The labels alone, transparent: drawn over another ground.
    LabelsOnly,
}

impl MapTheme {
    /// The theme the options describe; `None` when they do not say.
    pub fn of(options: &ImageryOptions) -> Option<Self> {
        let labelled = options.layer_types.iter().any(|l| l == "layerRoadmap");
        if labelled && options.overlay == Some(true) {
            return Some(Self::LabelsOnly);
        }
        match options.map_type.as_deref()? {
            "satellite" if labelled => Some(Self::SatelliteWithLabels),
            "satellite" => Some(Self::Satellite),
            "roadmap" => Some(Self::Roadmap),
            "terrain" => Some(Self::Terrain),
            _ => None,
        }
    }

    /// What the theme is drawn as.
    pub fn layer(self) -> Layer {
        match self {
            Self::LabelsOnly => Layer::Overlay,
            _ => Layer::Base,
        }
    }
}

/// The terms of the service's policies, as data. `layer` is what the tiles
/// are drawn as. Every theme is one family: the themes may share a view
/// (satellite under labels), nothing else may.
pub fn terms(layer: Layer) -> ImageryTerms {
    ImageryTerms {
        storage: Storage::OriginHeadersOnly,
        prefetch: Prefetch::Forbidden,
        mixing: Mixing::Exclusive,
        layer,
        family: Some(EXTERNAL_TYPE),
    }
}

/// Seconds since the epoch: what a session's expiry is read against.
pub trait Clock: Send + Sync {
    fn epoch_seconds(&self) -> u64;
}

/// The wall clock, on every target.
#[derive(Debug, Clone, Copy, Default)]
pub struct WallClock;

impl Clock for WallClock {
    fn epoch_seconds(&self) -> u64 {
        web_time::SystemTime::now()
            .duration_since(web_time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }
}

/// When a session is renewed, relative to the lifetime it states.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Renewal {
    /// Once this share of the lifetime (seen from the moment the session was
    /// received to the stated expiry) has gone.
    Fraction(f64),
    /// This long before the stated expiry.
    Margin(Duration),
}

impl Default for Renewal {
    /// Half the stated lifetime: a host that knows better says so
    /// ([`MapTilesImagery::with_renewal`]).
    fn default() -> Self {
        Self::Fraction(0.5)
    }
}

/// What the endpoint hands out, and what tiles are fetched under.
#[derive(Debug, Clone)]
struct Session {
    base: Url,
    key: String,
    token: String,
    received: u64,
    /// When it lapses, where the endpoint says; `None`, an unknown
    /// lifetime: held until the service refuses it.
    expiry: Option<u64>,
}

impl Session {
    fn of(endpoint: &ImageryEndpoint, now: u64) -> Result<Self, IonError> {
        let o = &endpoint.options;
        let text = |value: &Option<String>, what: &str| {
            value
                .as_deref()
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| IonError::Transport(format!("the endpoint carries no {what}")))
        };
        let mut base = Url::parse(&text(&o.url, "service url")?)?;
        if !base.path().ends_with('/') {
            let path = format!("{}/", base.path());
            base.set_path(&path);
        }
        let (key, token) = (text(&o.key, "key")?, text(&o.session, "session")?);
        let expiry = o.expiry.as_ref().and_then(crate::Expiry::seconds);
        Ok(Self {
            base,
            key,
            token,
            received: now,
            expiry,
        })
    }

    fn with_credentials(&self, mut url: Url) -> Url {
        url.query_pairs_mut()
            .append_pair("session", &self.token)
            .append_pair("key", &self.key);
        url
    }

    fn tile_url(&self, c: ImageryCoord) -> Result<Url, IonError> {
        let path = format!("v1/2dtiles/{}/{}/{}", c.level, c.x, c.y);
        Ok(self.with_credentials(self.base.join(&path)?))
    }

    fn viewport_url(&self, level: u32, view: GeoRect) -> Result<Url, IonError> {
        let mut url = self.with_credentials(self.base.join("tile/v1/viewport")?);
        let degrees = |radians: f64, limit: f64| {
            // The service's bounds are open: strictly inside the limit.
            let inside = limit - limit * f64::EPSILON;
            radians.to_degrees().clamp(-inside, inside)
        };
        url.query_pairs_mut()
            .append_pair("zoom", &level.to_string())
            .append_pair("north", &degrees(view.north, 90.0).to_string())
            .append_pair("south", &degrees(view.south, 90.0).to_string())
            .append_pair("east", &degrees(view.east, 180.0).to_string())
            .append_pair("west", &degrees(view.west, 180.0).to_string());
        Ok(url)
    }

    /// The second at which it is renewed: never, for a session of unknown
    /// lifetime, until the service refuses it.
    fn renew_at(&self, renewal: Renewal) -> Option<u64> {
        let expiry = self.expiry?;
        Some(match renewal {
            Renewal::Fraction(share) => {
                let lifetime = expiry.saturating_sub(self.received) as f64;
                self.received + (lifetime * share.clamp(0.0, 1.0)) as u64
            }
            Renewal::Margin(margin) => expiry.saturating_sub(margin.as_secs()),
        })
    }
}

/// The viewport endpoint's answer, as far as the attribution goes.
#[derive(Debug, Deserialize)]
struct Viewport {
    #[serde(default)]
    copyright: String,
}

/// The last attribution answered, good for every view inside the one it was
/// asked for at the same zoom.
struct Known {
    level: u32,
    view: GeoRect,
    copyright: String,
}

impl Known {
    fn covers(&self, level: u32, view: GeoRect) -> bool {
        self.level == level
            && self.view.west <= view.west
            && self.view.east >= view.east
            && self.view.south <= view.south
            && self.view.north >= view.north
    }
}

struct State {
    session: Session,
    known: Option<Known>,
}

/// 2D map tiles an ion asset points at: see the module.
pub struct MapTilesImagery<H: HttpGet> {
    client: IonClient<H>,
    asset_id: u64,
    clock: Arc<dyn Clock>,
    renewal: Renewal,
    scheme: TilingScheme,
    terms: ImageryTerms,
    credits: Vec<Attribution>,
    state: Mutex<State>,
    /// One renewal at a time.
    renewing: AsyncMutex<()>,
}

impl<H: HttpGet> MapTilesImagery<H> {
    /// The tiles of an endpoint already resolved, read against `clock`.
    pub fn from_endpoint(
        client: IonClient<H>,
        asset_id: u64,
        endpoint: ImageryEndpoint,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, IonError> {
        let session = Session::of(&endpoint, clock.epoch_seconds())?;
        let o = &endpoint.options;
        let mut scheme = TilingScheme::web_mercator();
        scheme.tile_size = o.tile_width.unwrap_or(scheme.tile_size).max(1);
        scheme.minimum_level = 0;
        scheme.maximum_level = DEEPEST_LEVEL;
        let layer = MapTheme::of(o).map_or(Layer::Base, MapTheme::layer);
        Ok(Self {
            client,
            asset_id,
            clock,
            renewal: Renewal::default(),
            scheme,
            terms: terms(layer),
            credits: endpoint.attributions,
            state: Mutex::new(State {
                session,
                known: None,
            }),
            renewing: AsyncMutex::new(()),
        })
    }

    /// When the session is renewed.
    #[must_use]
    pub fn with_renewal(mut self, renewal: Renewal) -> Self {
        self.renewal = renewal;
        self
    }

    fn session(&self) -> Session {
        self.state.lock().expect("not poisoned").session.clone()
    }

    /// The session to fetch under now: renewed first if it is due. A renewal
    /// that fails leaves the one in hand, and is said.
    async fn current(&self) -> Session {
        let held = self.session();
        if held
            .renew_at(self.renewal)
            .is_some_and(|due| self.clock.epoch_seconds() >= due)
        {
            if let Err(why) = self.renew(&held.token).await {
                tracing::warn!(
                    asset = self.asset_id,
                    "map-tiles session not renewed: {why}"
                );
            }
        }
        self.session()
    }

    /// A new session, unless another fetch has renewed the one `seen` since.
    async fn renew(&self, seen: &str) -> Result<(), IonError> {
        let _one_at_a_time = self.renewing.lock().await;
        let held = self.session();
        if held.token != seen {
            return Ok(());
        }
        let endpoint = match self.client.asset_endpoint_fresh(self.asset_id).await? {
            crate::AssetEndpoint::Imagery(endpoint) => *endpoint,
            _ => {
                return Err(IonError::Transport(
                    "the asset is no longer imagery".to_owned(),
                ))
            }
        };
        let renewed = Session::of(&endpoint, self.clock.epoch_seconds())?;
        // Where both lifetimes are stated, the new one must outlast the
        // one held; where either is unknown, a different session is new.
        let stale = match (renewed.expiry, held.expiry) {
            (Some(renewed), Some(held)) => renewed <= held,
            _ => renewed.token == held.token,
        };
        if stale {
            return Err(IonError::Transport(
                "the renewed session lapses no later than the one held".into(),
            ));
        }
        self.state.lock().expect("not poisoned").session = renewed;
        Ok(())
    }

    async fn ask(&self, url: &Url) -> Result<HttpAnswer, RasterError> {
        // The service's own address: no ion bearer goes there.
        self.client
            .http()
            .get(url, None)
            .await
            .map_err(|e| RasterError::Provider(e.to_string()))
    }

    fn refused(url: &Url, status: u16) -> RasterError {
        RasterError::Provider(format!("{} answered {status}", redact(url.as_str())))
    }

    /// The credits ion lists, then `copyright`, each once, on one line.
    fn line(&self, copyright: &str) -> String {
        let mut names: Vec<String> = Vec::new();
        let listed = self.credits.iter().map(|a| a.credit().text);
        for name in listed.chain(std::iter::once(copyright.trim().to_owned())) {
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
        names.join("; ")
    }

    async fn copyright(&self, view: GeoRect, level: u32) -> Option<String> {
        let session = self.current().await;
        let url = session.viewport_url(level, view).ok()?;
        let answered = self.ask(&url).await.ok().filter(|r| r.status == 200)?;
        let viewport: Viewport = serde_json::from_slice(&answered.body).ok()?;
        Some(viewport.copyright)
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<H: HttpGet> ImageryProvider for MapTilesImagery<H> {
    fn tiling_scheme(&self) -> TilingScheme {
        self.scheme
    }

    fn terms(&self) -> ImageryTerms {
        self.terms
    }

    /// The attribution of what `view` shows: asked of the viewport endpoint
    /// unless the last answer already covers it. When the endpoint cannot
    /// answer, the last answer stands — the credit is never dropped.
    async fn attribution(&self, view: GeoRect, level: u32) -> Option<String> {
        let level = level.min(DEEPEST_LEVEL);
        {
            let state = self.state.lock().expect("not poisoned");
            if let Some(known) = state.known.as_ref().filter(|k| k.covers(level, view)) {
                return Some(self.line(&known.copyright));
            }
        }
        let fresh = self.copyright(view, level).await;
        let mut state = self.state.lock().expect("not poisoned");
        if let Some(copyright) = fresh {
            state.known = Some(Known {
                level,
                view,
                copyright,
            });
        }
        let copyright = state.known.as_ref().map(|k| k.copyright.as_str());
        Some(self.line(copyright.unwrap_or_default())).filter(|line| !line.is_empty())
    }

    async fn fetch_tile_bytes(&self, coord: ImageryCoord) -> Result<Fetched<Bytes>, RasterError> {
        if coord.level > self.scheme.maximum_level {
            return Err(RasterError::Provider(format!(
                "level {} is past the service's {}",
                coord.level, self.scheme.maximum_level
            )));
        }
        let mut session = self.current().await;
        for attempt in 0..2 {
            let url = session
                .tile_url(coord)
                .map_err(|e| RasterError::Provider(e.to_string()))?;
            let response = self.ask(&url).await?;
            match response.status {
                200 => {
                    return Ok(Fetched {
                        value: response.body,
                        ttl: response.max_age,
                    })
                }
                404 => return Err(RasterError::Fetch(FetchError::NotFound(url))),
                401 | 403 if attempt == 0 => {
                    self.renew(&session.token)
                        .await
                        .map_err(|e| RasterError::Provider(e.to_string()))?;
                    session = self.session();
                }
                status => return Err(Self::refused(&url, status)),
            }
        }
        Err(RasterError::Provider(
            "the service still refused the renewed session".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_support::MockHttp;
    use std::sync::atomic::{AtomicU64, Ordering};

    const ENDPOINT: &str = "https://catalog.test/v1/assets/9/endpoint";

    /// A clock the tests set.
    struct Set(AtomicU64);

    impl Clock for Set {
        fn epoch_seconds(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    /// An endpoint answer: the session and when it lapses.
    fn endpoint(session: &str, expiry: u64) -> String {
        format!(
            r#"{{"type":"IMAGERY","externalType":"GOOGLE_2D_MAPS",
                "attributions":[{{"html":"<span>Cesium ion</span>"}}],
                "options":{{"url":"https://maps.test/","key":"K","session":"{session}",
                "expiry":"{expiry}","tileWidth":512,"tileHeight":512,"imageFormat":"jpeg",
                "mapType":"roadmap"}}}}"#
        )
    }

    fn tile(session: &str) -> String {
        format!("https://maps.test/v1/2dtiles/3/4/5?session={session}&key=K")
    }

    const HERE: ImageryCoord = ImageryCoord {
        level: 3,
        x: 4,
        y: 5,
    };

    /// A provider over a fake service, its clock at 1000 and its first
    /// session `S1` lapsing at 2000 (renewed at 1500, by default).
    async fn open(http: &Arc<MockHttp>) -> (MapTilesImagery<MockHttp>, Arc<Set>) {
        let client = IonClient::new(Arc::clone(http), "account")
            .with_api_base(Url::parse("https://catalog.test/").expect("a url"));
        let clock = Arc::new(Set(AtomicU64::new(1000)));
        let crate::AssetEndpoint::Imagery(endpoint) =
            client.asset_endpoint(9).await.expect("an endpoint")
        else {
            unreachable!("imagery")
        };
        let provider =
            MapTilesImagery::from_endpoint(client, 9, *endpoint, clock.clone()).expect("a session");
        (provider, clock)
    }

    fn block<T>(f: impl std::future::Future<Output = T>) -> T {
        futures_executor::block_on(f)
    }

    /// The tile is addressed under the session and the key, at the size the
    /// endpoint states, with no ion bearer, and comes with the lifetime the
    /// service stated.
    #[test]
    fn a_tile_is_addressed_under_the_session_at_the_stated_size() {
        let http = Arc::new(MockHttp::default());
        http.push(ENDPOINT, 200, &endpoint("S1", 2000));
        http.push_aged(&tile("S1"), "jpeg-bytes", Duration::from_secs(300));
        let (provider, _) = block(open(&http));
        assert_eq!(provider.tiling_scheme().tile_size, 512);
        assert_eq!(provider.tiling_scheme().maximum_level, 22);
        let got = block(provider.fetch_tile_bytes(HERE)).expect("a tile");
        assert_eq!(got.value, Bytes::from_static(b"jpeg-bytes"));
        assert_eq!(got.ttl, Some(Duration::from_secs(300)));
        let calls = http.calls();
        assert_eq!(calls.last(), Some(&(tile("S1"), None)), "no ion bearer");
        let too_deep = ImageryCoord { level: 23, ..HERE };
        assert!(block(provider.fetch_tile_bytes(too_deep)).is_err());
    }

    /// The session is renewed once it is due, past any cache, and the tiles
    /// are asked for under the new one.
    #[test]
    fn a_session_is_renewed_before_it_lapses() {
        let http = Arc::new(MockHttp::default());
        http.push(ENDPOINT, 200, &endpoint("S1", 2000));
        http.push(ENDPOINT, 200, &endpoint("S2", 3000));
        http.push(&tile("S1"), 200, "one");
        http.push(&tile("S2"), 200, "two");
        let (provider, clock) = block(open(&http));
        assert_eq!(
            block(provider.fetch_tile_bytes(HERE)).expect("S1").value,
            "one"
        );
        assert!(http.fresh().is_empty(), "not due yet: no renewal");
        clock.0.store(1500, Ordering::SeqCst);
        assert_eq!(
            block(provider.fetch_tile_bytes(HERE)).expect("S2").value,
            "two"
        );
        assert_eq!(http.fresh(), [ENDPOINT], "asked past any cache");
    }

    /// A renewal that fails, or answers a session no newer, leaves the one in
    /// hand: the tile is still fetched.
    #[test]
    fn a_failed_renewal_keeps_the_session_in_hand() {
        let http = Arc::new(MockHttp::default());
        http.push(ENDPOINT, 200, &endpoint("S1", 2000));
        http.push(ENDPOINT, 503, "unavailable");
        http.push(&tile("S1"), 200, "one");
        let (provider, clock) = block(open(&http));
        clock.0.store(1500, Ordering::SeqCst);
        assert_eq!(
            block(provider.fetch_tile_bytes(HERE)).expect("S1").value,
            "one"
        );
        assert_eq!(provider.session().token, "S1");

        let http = Arc::new(MockHttp::default());
        http.push(ENDPOINT, 200, &endpoint("S1", 2000));
        http.push(ENDPOINT, 200, &endpoint("S1b", 2000));
        http.push(&tile("S1"), 200, "one");
        let (provider, clock) = block(open(&http));
        clock.0.store(1500, Ordering::SeqCst);
        assert_eq!(
            block(provider.fetch_tile_bytes(HERE)).expect("S1").value,
            "one"
        );
        assert_eq!(provider.session().token, "S1", "no newer: not taken");
    }

    /// The renewal margin is the host's to state.
    #[test]
    fn the_renewal_margin_is_specifiable() {
        let http = Arc::new(MockHttp::default());
        http.push(ENDPOINT, 200, &endpoint("S1", 2000));
        let (provider, _) = block(open(&http));
        let session = provider.session();
        assert_eq!(session.renew_at(Renewal::Fraction(0.5)), Some(1500));
        assert_eq!(
            session.renew_at(Renewal::Margin(Duration::from_secs(60))),
            Some(1940)
        );
    }

    /// A session the service refuses, even renewed, is an error that names
    /// the status and carries neither the session nor the key.
    #[test]
    fn a_refused_session_is_an_error_without_its_secrets() {
        let http = Arc::new(MockHttp::default());
        http.push(ENDPOINT, 200, &endpoint("S1", 2000));
        http.push(ENDPOINT, 200, &endpoint("S2", 3000));
        for session in ["S1", "S2"] {
            let url = tile(session);
            http.push(&url, 403, "");
        }
        let (provider, _) = block(open(&http));
        let refused = block(provider.fetch_tile_bytes(HERE)).expect_err("refused");
        let said = refused.to_string();
        assert!(said.contains("403"), "{said}");
        assert!(!said.contains("S1") && !said.contains("S2"), "{said}");
        assert!(!said.contains("key=K"), "{said}");
    }

    /// An endpoint that states no expiry — what ion answers today — still
    /// draws: its session is held until the service refuses a tile, which
    /// renews it once and asks again.
    #[test]
    fn a_session_without_an_expiry_draws_until_refused() {
        let unstated = |session: &str| endpoint(session, 0).replace(r#""expiry":"0","#, "");
        let http = Arc::new(MockHttp::default());
        http.push(ENDPOINT, 200, &unstated("S1"));
        http.push(ENDPOINT, 200, &unstated("S2"));
        http.push(&tile("S1"), 200, "one");
        http.push(&tile("S1"), 200, "one");
        http.push(&tile("S1"), 403, "");
        http.push(&tile("S2"), 200, "two");
        let (provider, clock) = block(open(&http));
        assert_eq!(
            block(provider.fetch_tile_bytes(HERE)).expect("S1").value,
            "one"
        );
        clock.0.store(u64::from(u32::MAX), Ordering::SeqCst);
        assert_eq!(
            block(provider.fetch_tile_bytes(HERE)).expect("S1").value,
            "one"
        );
        assert!(
            http.fresh().is_empty(),
            "no stated lifetime: no renewal due"
        );
        assert_eq!(
            block(provider.fetch_tile_bytes(HERE)).expect("S2").value,
            "two"
        );
        assert_eq!(provider.session().token, "S2");
    }

    /// An endpoint with no session is refused in words.
    #[test]
    fn an_endpoint_without_a_session_is_refused() {
        let bare = ImageryEndpoint {
            url: None,
            access_token: String::new(),
            external_type: Some(EXTERNAL_TYPE.into()),
            options: ImageryOptions {
                url: Some("https://maps.test/".into()),
                key: Some("K".into()),
                ..ImageryOptions::default()
            },
            attributions: Vec::new(),
        };
        let refused = Session::of(&bare, 0).expect_err("no session");
        assert!(refused.to_string().contains("no session"), "{refused}");
    }

    /// The attribution is the credits ion lists then the copyright of the
    /// viewport; one answer serves every view inside it, and the last answer
    /// stands when the endpoint stops answering.
    #[test]
    fn the_attribution_follows_the_viewport() {
        let http = Arc::new(MockHttp::default());
        http.push(ENDPOINT, 200, &endpoint("S1", 2000));
        let (provider, _) = block(open(&http));
        let view = |half: f64| GeoRect {
            west: -half,
            south: -half,
            east: half,
            north: half,
        };
        let wide = provider
            .session()
            .viewport_url(3, view(0.2))
            .expect("a viewport url");
        let query: std::collections::HashMap<_, _> = wide.query_pairs().into_owned().collect();
        assert_eq!(query["zoom"], "3");
        let north: f64 = query["north"].parse().expect("degrees");
        assert!((north - 0.2f64.to_degrees()).abs() < 1e-9);
        http.push(
            wide.as_str(),
            200,
            r#"{"copyright":"Map data 2026 Example"}"#,
        );
        let line = block(provider.attribution(view(0.2), 3)).expect("a line");
        assert_eq!(line, "Cesium ion; Map data 2026 Example");
        let asked = |http: &MockHttp| {
            http.calls()
                .iter()
                .filter(|(u, _)| u.contains("viewport"))
                .count()
        };
        assert_eq!(asked(&http), 1);
        block(provider.attribution(view(0.1), 3)).expect("covered");
        assert_eq!(asked(&http), 1, "a view inside the last is not asked again");
        let other = provider
            .session()
            .viewport_url(4, view(0.1))
            .expect("a viewport url");
        http.push(other.as_str(), 500, "");
        let kept = block(provider.attribution(view(0.1), 4)).expect("kept");
        assert_eq!(kept, line, "the last answer stands");
    }

    /// The terms are data on the provider, and the theme says what is drawn
    /// as an overlay.
    #[test]
    fn the_terms_are_data_and_the_theme_says_the_layer() {
        let http = Arc::new(MockHttp::default());
        http.push(ENDPOINT, 200, &endpoint("S1", 2000));
        let (provider, _) = block(open(&http));
        assert_eq!(provider.terms(), terms(Layer::Base));
        assert_eq!(provider.terms().storage, Storage::OriginHeadersOnly);
        assert_eq!(provider.terms().mixing, Mixing::Exclusive);
        let options = |map_type: &str, layers: &[&str], overlay| ImageryOptions {
            map_type: Some(map_type.into()),
            layer_types: layers.iter().map(|l| (*l).to_owned()).collect(),
            overlay,
            ..ImageryOptions::default()
        };
        let themes = [
            (options("satellite", &[], None), MapTheme::Satellite),
            (
                options("satellite", &["layerRoadmap"], None),
                MapTheme::SatelliteWithLabels,
            ),
            (options("roadmap", &[], None), MapTheme::Roadmap),
            (
                options("terrain", &["layerRoadmap"], None),
                MapTheme::Terrain,
            ),
            (
                options("satellite", &["layerRoadmap"], Some(true)),
                MapTheme::LabelsOnly,
            ),
        ];
        for (o, theme) in themes {
            assert_eq!(MapTheme::of(&o), Some(theme));
        }
        assert_eq!(MapTheme::LabelsOnly.layer(), Layer::Overlay);
        assert_eq!(MapTheme::Roadmap.layer(), Layer::Base);
    }
}
