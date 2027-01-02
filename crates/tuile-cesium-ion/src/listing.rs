// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What an account can draw, as a catalogue document.
//!
//! ion lists the assets of the account a token belongs to (`v1/assets`,
//! page by page, each page naming the next in its `link`) and a short list
//! of ready-made assets an account can add (`v1/defaults`,
//! `quickAddAssets`, each saying whether the account has it). It lists no
//! public depot: an asset of the depot shows here once the account has added
//! it.
//!
//! [`IonClient::listing`] reads both; [`Listed::document`] writes what can
//! be drawn as catalogue entries (`reader = "connector"`, `connector =`
//! [`CONNECTOR`], the asset number, the credential by its name only), which
//! a catalogue reader validates like any other document. 3D Tiles, terrain
//! and imagery are entries; the kinds no tuile reader draws (glTF models,
//! KML, CZML, GeoJSON) are counted in [`Listed::skipped`] and left out, and
//! so is an asset ion has not finished preparing.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::{json, Value};
use url::Url;

use crate::{IonClient, IonError};
pub use crate::{CONNECTOR, TOKEN_VARIABLE};
use tuile_core::fetch::HttpGet;

/// What an asset gives, as ion types it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetKind {
    Tiles3d,
    Terrain,
    Imagery,
    /// A kind no tuile reader draws, by ion's name for it.
    Other(String),
}

impl AssetKind {
    fn of(name: &str) -> Self {
        match name {
            "3DTILES" => Self::Tiles3d,
            "TERRAIN" => Self::Terrain,
            "IMAGERY" => Self::Imagery,
            other => Self::Other(other.to_owned()),
        }
    }

    /// The catalogue kind it is listed as, if it is drawn.
    fn catalogue_kind(&self) -> Option<&'static str> {
        match self {
            Self::Tiles3d => Some("tileset"),
            Self::Terrain => Some("terrain"),
            Self::Imagery => Some("imagery"),
            Self::Other(_) => None,
        }
    }
}

/// One asset an account has, or can add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedAsset {
    pub id: u64,
    pub name: String,
    pub description: String,
    /// The credit ion gives it; empty when it gives none.
    pub attribution: String,
    pub kind: AssetKind,
    /// Whether the account has it: `false` for a ready-made asset not added
    /// yet.
    pub in_account: bool,
}

/// What an account can draw, and what it holds that cannot be drawn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listed {
    /// The assets drawn, the account's first, in ion's order.
    pub assets: Vec<ListedAsset>,
    /// The assets left out, by ion's name for their kind, or `not ready`
    /// for one still being prepared.
    pub skipped: BTreeMap<String, usize>,
}

#[derive(Deserialize)]
struct AssetsPage {
    #[serde(default)]
    items: Vec<AssetJson>,
    #[serde(default)]
    link: Option<String>,
}

#[derive(Deserialize)]
struct AssetJson {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    attribution: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    status: String,
}

#[derive(Deserialize)]
struct Defaults {
    #[serde(rename = "quickAddAssets", default)]
    quick_add: Vec<QuickAddJson>,
}

#[derive(Deserialize)]
struct QuickAddJson {
    #[serde(rename = "assetId")]
    asset_id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    subscribed: bool,
}

impl<H: HttpGet> IonClient<H> {
    /// The account's assets, then the ready-made ones it has not added: see
    /// the module. A page that cannot be read ends the listing with its
    /// error; nothing is listed from half an answer.
    pub async fn listing(&self) -> Result<Listed, IonError> {
        let mut listed = Listed::default();
        let mut seen = BTreeSet::new();
        for asset in self.account_assets().await? {
            if asset.status != "COMPLETE" {
                *listed.skipped.entry("not ready".to_owned()).or_default() += 1;
                continue;
            }
            seen.insert(asset.id);
            listed.take(ListedAsset {
                id: asset.id,
                name: asset.name,
                description: asset.description,
                attribution: asset.attribution,
                kind: AssetKind::of(&asset.kind),
                in_account: true,
            });
        }
        for quick in self
            .get_json::<Defaults>(&self.api("v1/defaults")?)
            .await?
            .quick_add
        {
            if seen.contains(&quick.asset_id) {
                continue;
            }
            seen.insert(quick.asset_id);
            listed.take(ListedAsset {
                id: quick.asset_id,
                name: quick.name,
                description: quick.description,
                attribution: String::new(),
                kind: AssetKind::of(&quick.kind),
                in_account: quick.subscribed,
            });
        }
        Ok(listed)
    }

    /// Every page of `v1/assets`, following each page's `link` until one
    /// names none, or names a page already read.
    async fn account_assets(&self) -> Result<Vec<AssetJson>, IonError> {
        let mut assets = Vec::new();
        let mut read = BTreeSet::new();
        let mut next = Some(self.api("v1/assets")?);
        while let Some(url) = next.take() {
            if !read.insert(url.to_string()) {
                break;
            }
            let page: AssetsPage = self.get_json(&url).await?;
            assets.extend(page.items);
            next = page.link.as_deref().and_then(|link| next_page(&url, link));
        }
        Ok(assets)
    }

    fn api(&self, path: &str) -> Result<Url, IonError> {
        Ok(self.api_base.join(path)?)
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, url: &Url) -> Result<T, IonError> {
        let response = self.http.get(url, Some(&self.account_token)).await?;
        if response.status != 200 {
            return Err(IonError::Status {
                status: response.status,
                url: url.clone(),
            });
        }
        Ok(serde_json::from_slice(&response.body)?)
    }
}

/// The next page a `link` names: a URL, or a web link (`<url>; rel="next"`,
/// RFC 8288) of which the `next` one is taken; relative to the page.
fn next_page(page: &Url, link: &str) -> Option<Url> {
    let link = link.trim();
    if link.is_empty() {
        return None;
    }
    if !link.contains('<') {
        return page.join(link).ok();
    }
    link.split(',').find_map(|part| {
        let (target, params) = part.split_once(';')?;
        let target = target.trim().strip_prefix('<')?.strip_suffix('>')?;
        params
            .split(';')
            .any(|p| {
                let p = p.trim().replace(' ', "");
                p == "rel=\"next\"" || p == "rel=next"
            })
            .then(|| page.join(target).ok())?
    })
}

impl Listed {
    fn take(&mut self, asset: ListedAsset) {
        match &asset.kind {
            AssetKind::Other(kind) => *self.skipped.entry(kind.clone()).or_default() += 1,
            _ => self.assets.push(asset),
        }
    }

    /// The assets as a catalogue document (JSON), each read by this
    /// connector with the credential named `credential` — its name only.
    ///
    /// What ion does not say is written `unknown`: the terms of an
    /// account's own asset are its owner's, and a ready-made asset's are the
    /// service's. A terrain is said to be measured from the ellipsoid, as
    /// every terrain ion serves is.
    pub fn document(&self, credential: &str) -> Value {
        let entries: Vec<Value> = self
            .assets
            .iter()
            .filter_map(|asset| entry(asset, credential))
            .collect();
        json!({
            "schema_version": 1,
            "version": format!("{CONNECTOR}-listing"),
            "source": entries,
        })
    }
}

fn entry(asset: &ListedAsset, credential: &str) -> Option<Value> {
    let kind = asset.kind.catalogue_kind()?;
    let name = if asset.name.trim().is_empty() {
        format!("Asset {}", asset.id)
    } else {
        asset.name.clone()
    };
    let attribution = if asset.attribution.trim().is_empty() {
        name.clone()
    } else {
        asset.attribution.clone()
    };
    let mut entry = json!({
        "id": format!("{CONNECTOR}.{}", asset.id),
        "name": name,
        "kind": kind,
        "reader": "connector",
        "connector": CONNECTOR,
        "asset": asset.id,
        "licence": "LicenseRef-asset-service-terms",
        "attribution": attribution,
        "credential": { "name": credential },
    });
    let fields = entry.as_object_mut()?;
    if !asset.description.trim().is_empty() {
        fields.insert("description".into(), json!(asset.description));
    }
    if asset.kind == AssetKind::Terrain {
        fields.insert("vertical_datum".into(), json!("ellipsoid"));
    }
    if !asset.in_account {
        fields.insert("in_account".into(), json!(false));
    }
    Some(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_support::MockHttp;
    use std::sync::Arc;

    const API: &str = "https://api.example.test/";

    fn client(http: &Arc<MockHttp>) -> IonClient<MockHttp> {
        IonClient::new(Arc::clone(http), "account-secret")
            .with_api_base(Url::parse(API).expect("url"))
    }

    fn listed(http: &Arc<MockHttp>) -> Listed {
        futures_executor::block_on(client(http).listing()).expect("listing")
    }

    fn scripted() -> Arc<MockHttp> {
        let http = Arc::new(MockHttp::default());
        http.push(
            &format!("{API}v1/assets"),
            200,
            r#"{"items":[
                {"id":11,"name":"Survey mesh","type":"3DTILES","status":"COMPLETE","attribution":"Survey office"},
                {"id":12,"name":"Valley relief","type":"TERRAIN","status":"COMPLETE"},
                {"id":13,"name":"Half done","type":"IMAGERY","status":"IN_PROGRESS"}
            ],"link":"<https://api.example.test/v1/assets?page=2>; rel=\"next\""}"#,
        );
        http.push(
            &format!("{API}v1/assets?page=2"),
            200,
            r#"{"items":[
                {"id":14,"name":"Mosaic","type":"IMAGERY","status":"COMPLETE"},
                {"id":15,"name":"A car","type":"GLTF","status":"COMPLETE"},
                {"id":16,"name":"Paths","type":"GEOJSON","status":"COMPLETE"}
            ]}"#,
        );
        http.push(
            &format!("{API}v1/defaults"),
            200,
            r#"{"defaultAssets":{"terrain":1},"quickAddAssets":[
                {"assetId":11,"name":"Survey mesh","type":"3DTILES","subscribed":true},
                {"assetId":21,"name":"Ready buildings","type":"3DTILES","subscribed":false},
                {"assetId":22,"name":"Ready relief","type":"TERRAIN","subscribed":true}
            ]}"#,
        );
        http
    }

    #[test]
    fn every_page_of_the_account_is_listed_then_what_it_can_add() {
        let http = scripted();
        let listed = listed(&http);
        let ids: Vec<(u64, bool)> = listed.assets.iter().map(|a| (a.id, a.in_account)).collect();
        assert_eq!(
            ids,
            vec![(11, true), (12, true), (14, true), (21, false), (22, true)]
        );
        assert_eq!(listed.skipped.get("GLTF"), Some(&1));
        assert_eq!(listed.skipped.get("GEOJSON"), Some(&1));
        assert_eq!(listed.skipped.get("not ready"), Some(&1));
        // The account's token goes to the service, and only there.
        assert!(http.calls().iter().all(
            |(url, bearer)| url.starts_with(API) && bearer.as_deref() == Some("account-secret")
        ));
    }

    #[test]
    fn a_page_naming_one_already_read_ends_the_listing() {
        let http = Arc::new(MockHttp::default());
        http.push(
            &format!("{API}v1/assets"),
            200,
            r#"{"items":[{"id":1,"name":"a","type":"TERRAIN","status":"COMPLETE"}],"link":"/v1/assets"}"#,
        );
        http.push(&format!("{API}v1/defaults"), 200, "{}");
        assert_eq!(listed(&http).assets.len(), 1);
    }

    #[test]
    fn a_refused_listing_lists_nothing() {
        let http = Arc::new(MockHttp::default());
        http.push(&format!("{API}v1/assets"), 401, "{}");
        let error = futures_executor::block_on(client(&http).listing()).expect_err("refused");
        assert!(matches!(error, IonError::Status { status: 401, .. }));
    }

    #[test]
    fn the_document_names_the_credential_and_never_its_value() {
        let http = scripted();
        let document = listed(&http).document("SERVICE_TOKEN");
        let text = document.to_string();
        assert!(!text.contains("account-secret"));
        let loaded = tuile_catalogue::Catalogue::read(text.as_bytes()).expect("a catalogue");
        assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
        let sources = loaded.catalogue.sources();
        assert_eq!(sources.len(), 5);
        for source in sources {
            let credential = source.credential.as_ref().expect("a credential");
            assert_eq!(credential.name, "SERVICE_TOKEN");
            assert_eq!(source.level(), tuile_catalogue::Level::Connector);
        }
        let relief = loaded.catalogue.get("cesium-ion.12").expect("the terrain");
        assert_eq!(relief.kind, tuile_catalogue::Kind::Terrain);
        assert!(relief.ellipsoidal_heights().is_ok());
        let ready = loaded
            .catalogue
            .get("cesium-ion.21")
            .expect("the ready-made");
        assert_eq!(
            ready.needs(),
            vec![tuile_catalogue::entry::Need::AddedToAccount]
        );
        let survey = loaded
            .catalogue
            .get("cesium-ion.11")
            .expect("the account's");
        assert_eq!(survey.attribution, "Survey office");
        assert!(survey.needs().is_empty());
    }

    #[test]
    fn a_web_link_names_its_next_page() {
        let page = Url::parse("https://api.example.test/v1/assets").expect("url");
        let next = |link: &str| next_page(&page, link).map(|u| u.to_string());
        assert_eq!(
            next(
                r#"<https://api.example.test/v1/assets?page=1>; rel="prev", </v1/assets?page=3>; rel="next""#
            ),
            Some("https://api.example.test/v1/assets?page=3".to_owned())
        );
        assert_eq!(next(r#"<v1/assets?page=1>; rel="prev""#), None);
        assert_eq!(next(""), None);
    }
}
