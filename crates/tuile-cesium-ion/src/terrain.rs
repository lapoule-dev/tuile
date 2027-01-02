// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Cesium ion terrain source: resolves a TERRAIN asset endpoint, fetches its
//! `layer.json` (parsed by `tuile-terrain`, source-agnostic), and fetches
//! `.terrain` tiles with the asset-scoped bearer, the extensions query, and
//! token refresh on expiry.
//!
//! This is transport + auth only. Decoding the quantized-mesh bytes is the
//! caller's job (`tuile_terrain::decode`, which also gunzips).

use crate::{Attribution, IonClient, IonError};
use bytes::Bytes;
use futures_util::lock::Mutex;
use tuile_core::fetch::Fetched;
use tuile_core::fetch::HttpGet;
use tuile_terrain::{LayerJson, TileCoord, TileUrlError};

/// A terrain asset served by ion (e.g. Cesium World Terrain = asset 1).
pub struct IonTerrainSource<H: HttpGet> {
    client: IonClient<H>,
    asset_id: u64,
    state: Mutex<Option<State>>,
}

struct State {
    base_url: url::Url,
    token: String,
    layer: LayerJson,
    attributions: Vec<Attribution>,
}

impl<H: HttpGet> IonTerrainSource<H> {
    pub fn new(client: IonClient<H>, asset_id: u64) -> Self {
        Self {
            client,
            asset_id,
            state: Mutex::new(None),
        }
    }

    /// The parsed `layer.json` (resolves the endpoint and fetches it once).
    pub async fn layer(&self) -> Result<LayerJson, IonError> {
        self.ensure().await?;
        Ok(self
            .state
            .lock()
            .await
            .as_ref()
            .expect("ensured")
            .layer
            .clone())
    }

    /// Attributions to display for this terrain asset.
    pub async fn attributions(&self) -> Result<Vec<Attribution>, IonError> {
        self.ensure().await?;
        Ok(self
            .state
            .lock()
            .await
            .as_ref()
            .expect("ensured")
            .attributions
            .clone())
    }

    /// Fetches the raw bytes of a `.terrain` tile: ion serves it with
    /// `Content-Encoding: gzip`, which the transport undoes. Refreshes the
    /// asset token once on 401/403.
    pub async fn fetch_tile(&self, coord: TileCoord) -> Result<Fetched<Bytes>, IonError> {
        self.ensure().await?;
        let (url, mut token) = {
            let guard = self.state.lock().await;
            let s = guard.as_ref().expect("ensured");
            (self.tile_url(s, coord)?, s.token.clone())
        };
        for attempt in 0..2 {
            let response = self.client.http().get(&url, Some(&token)).await?;
            match response.status {
                200 => {
                    return Ok(Fetched {
                        value: response.body,
                        ttl: response.max_age,
                    })
                }
                404 => return Err(IonError::Status { status: 404, url }),
                401 | 403 if attempt == 0 => token = self.refresh_token().await?,
                status => return Err(IonError::Status { status, url }),
            }
        }
        Err(IonError::Status { status: 401, url })
    }

    /// Builds the tile URL: `base + layer template`, with the extensions
    /// query the layer advertises appended — the address every HTTP terrain
    /// source builds ([`LayerJson::tile_request_url`]).
    fn tile_url(&self, s: &State, coord: TileCoord) -> Result<url::Url, IonError> {
        s.layer
            .tile_request_url(&s.base_url, coord)
            .map_err(|e| match e {
                TileUrlError::NoTemplate => IonError::Transport(e.to_string()),
                TileUrlError::Url(e) => IonError::from(e),
            })
    }

    /// Resolves the endpoint and fetches+parses `layer.json` once.
    async fn ensure(&self) -> Result<(), IonError> {
        if self.state.lock().await.is_some() {
            return Ok(());
        }
        let endpoint = self.client.terrain_endpoint(self.asset_id).await?;
        let layer_url = endpoint.url.join("layer.json")?;
        let response = self
            .client
            .http()
            .get(&layer_url, Some(&endpoint.access_token))
            .await?;
        if response.status != 200 {
            return Err(IonError::Status {
                status: response.status,
                url: layer_url,
            });
        }
        let layer = LayerJson::from_slice(&response.body)
            .map_err(|e| IonError::Transport(e.to_string()))?;
        *self.state.lock().await = Some(State {
            base_url: endpoint.url,
            token: endpoint.access_token,
            layer,
            attributions: endpoint.attributions,
        });
        Ok(())
    }

    /// Re-resolves the endpoint to get a fresh asset token (the layer.json
    /// stays put).
    async fn refresh_token(&self) -> Result<String, IonError> {
        let endpoint = self.client.terrain_endpoint(self.asset_id).await?;
        let mut guard = self.state.lock().await;
        if let Some(s) = guard.as_mut() {
            s.token = endpoint.access_token.clone();
        }
        Ok(endpoint.access_token)
    }
}

/// Exposes the ion terrain source through the backend-agnostic
/// [`tuile_terrain::TerrainSource`] seam, so `tuile-planetary` consumes it
/// without knowing about ion.
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl<H: HttpGet> tuile_terrain::TerrainSource for IonTerrainSource<H> {
    async fn fetch_tile(
        &self,
        coord: TileCoord,
    ) -> Result<Fetched<Vec<u8>>, tuile_terrain::TerrainSourceError> {
        // Disambiguate from the trait method of the same name (inherent call).
        IonTerrainSource::fetch_tile(self, coord)
            .await
            .map(|fetched| fetched.map(|b| b.to_vec()))
            // ion answering 404 is a statement about the data — that tile is
            // not served — and is worth remembering. Anything else is a
            // statement about this moment and must not be.
            .map_err(|e| match &e {
                // 404 is a statement about the data — ion does not serve that
                // tile — and is worth remembering. Every other status, and every
                // transport failure, is a statement about this moment and must
                // not be cached as though the planet had a hole in it.
                IonError::Status { status: 404, .. } => {
                    tuile_terrain::TerrainSourceError::no_such_tile(e.to_string())
                }
                _ => tuile_terrain::TerrainSourceError::failed(e.to_string()),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_support::MockHttp;
    use std::sync::Arc;

    const ENDPOINT: &str = "https://api.cesium.com/v1/assets/1/endpoint";
    const BASE: &str = "https://assets.ion.cesium.com/1/CesiumWorldTerrain/v1.2/";

    fn endpoint_body(token: &str) -> String {
        format!(
            r#"{{ "type": "TERRAIN", "url": "{BASE}", "accessToken": "{token}",
                  "attributions": [{{ "html": "<span>USGS</span>", "collapsible": true }}] }}"#
        )
    }

    const LAYER: &str = r#"{
      "format": "quantized-mesh-1.0", "version": "1.2.0", "scheme": "tms",
      "projection": "EPSG:4326", "tiles": ["{z}/{x}/{y}.terrain?v={version}"],
      "maxzoom": 19, "extensions": ["watermask", "octvertexnormals"],
      "available": [[{ "startX": 0, "startY": 0, "endX": 1, "endY": 0 }]]
    }"#;

    #[test]
    fn fetches_layer_and_tile_with_bearer_and_extensions() {
        let http = Arc::new(MockHttp::default());
        http.push(ENDPOINT, 200, &endpoint_body("asset-tok"));
        http.push(&format!("{BASE}layer.json"), 200, LAYER);
        // The tile URL must carry v=1.2.0 (template) AND extensions (appended).
        let tile = format!("{BASE}9/541/386.terrain?v=1.2.0&extensions=octvertexnormals-watermask");
        http.push(&tile, 200, "QMTILE");

        let source = IonTerrainSource::new(IonClient::new(Arc::clone(&http), "account-tok"), 1);
        futures_executor::block_on(async {
            let layer = source.layer().await.expect("layer");
            assert!(layer.is_quantized_mesh());
            let bytes = source
                .fetch_tile(TileCoord::new(9, 541, 386))
                .await
                .expect("tile");
            assert_eq!(&bytes.value[..], b"QMTILE");
            assert_eq!(source.attributions().await.expect("attr").len(), 1);
        });

        let calls = http.calls();
        // Endpoint resolution uses the account token…
        assert_eq!(calls[0].1.as_deref(), Some("account-tok"));
        // …layer.json and tiles use the asset token.
        assert!(calls
            .iter()
            .skip(1)
            .all(|c| c.1.as_deref() == Some("asset-tok")));
    }

    #[test]
    fn refreshes_token_once_on_401() {
        let http = Arc::new(MockHttp::default());
        http.push(ENDPOINT, 200, &endpoint_body("expired"));
        http.push(ENDPOINT, 200, &endpoint_body("fresh"));
        http.push(&format!("{BASE}layer.json"), 200, LAYER);
        let tile = format!("{BASE}0/0/0.terrain?v=1.2.0&extensions=octvertexnormals-watermask");
        http.push(&tile, 401, "");
        http.push(&tile, 200, "OK");

        let source = IonTerrainSource::new(IonClient::new(Arc::clone(&http), "account-tok"), 1);
        let bytes = futures_executor::block_on(source.fetch_tile(TileCoord::new(0, 0, 0)))
            .expect("after refresh");
        assert_eq!(&bytes.value[..], b"OK");
        let tile_calls: Vec<_> = http.calls().into_iter().filter(|c| c.0 == tile).collect();
        assert_eq!(tile_calls.len(), 2);
        assert_eq!(tile_calls[0].1.as_deref(), Some("expired"));
        assert_eq!(tile_calls[1].1.as_deref(), Some("fresh"));
    }
}
