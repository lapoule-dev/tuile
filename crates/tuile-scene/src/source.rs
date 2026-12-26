// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Where the ground and its pictures come from (section 6): `ground`, and
//! the `imagery` and `tileset` layers of `layers`.
//!
//! A source is written where it is used. It has a provider (`from`) and,
//! at most, the *name* of a credential that the host resolves: never a
//! key, a token or a password.
//!
//! ```yaml
//! ground:
//!   from: { url: "https://tiles.example/terrain/layer.json" }
//! layers:
//!   - name: aerial
//!     kind: imagery
//!     from: { tiles: { template: "https://tiles.example/{z}/{x}/{y}.webp",
//!                      scheme: webmercator, levels: [0, 19] } }
//!     attribution: "© Example"
//!   - name: survey
//!     kind: imagery
//!     from: { catalogue: example.aerial }
//! ```
//!
//! Providers read by this version:
//!
//! | provider | for | names a thing by |
//! |---|---|---|
//! | `url` | the ground, a tileset | the address of a quantized-mesh terrain's `layer.json`, or of a 3D Tiles `tileset.json` |
//! | `tiles` | an imagery layer | a URL template with `{z}`, `{x}` and `{y}`, a tiling scheme, a level range |
//! | `catalogue` | every place | the id of an entry of the source catalogue the host loaded |
//! | `asset-service` | every place | an asset service the host configured, by the name the host gave it, and an asset number |
//!
//! `catalogue` and `asset-service` are resolved by the host: from a
//! catalogue file or address it reads itself, or from a server that serves
//! the same catalogue. The document never says which.
//!
//! A scene that writes no `ground` stands on the host's own relief, and one
//! with no imagery layer shows the host's own pictures.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::decode::{self, refuse, Result};
use crate::error::ErrorKind;
use crate::path::Path;

/// Query parameters that carry a credential in an address. An address that
/// holds one is refused: a document is shared, a credential never is. The
/// source names its credential instead (`credential:`), and the host
/// resolves it. Compared without regard to case.
pub const CREDENTIAL_PARAMETERS: &[&str] = &[
    "key",
    "apikey",
    "api_key",
    "token",
    "access_token",
    "accesstoken",
    "secret",
    "password",
    "signature",
    "sig",
];

/// A tiling scheme of an imagery template.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(rename_all = "lowercase")]
pub enum Scheme {
    /// Web Mercator (EPSG:3857), one tile at level 0, row 0 in the north.
    Webmercator,
    /// Geographic (EPSG:4326), two tiles at level 0, row 0 in the north.
    Geographic,
}

/// Imagery from a URL template.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Tiles {
    /// An `http` or `https` address naming `{z}`, `{x}` and `{y}`.
    pub template: String,
    /// `webmercator` when left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheme: Option<Scheme>,
    /// The first and last level the template serves, each from 0 to 30.
    /// Deeper than the last, its tiles are stretched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub levels: Option<[u32; 2]>,
}

/// The deepest level a template may name: a tile of level 30 is about
/// four centimetres at the equator, past any imagery that exists.
pub const DEEPEST_LEVEL: u32 = 30;

/// A template's form, on the tree: an address naming `{z}`, `{x}` and
/// `{y}`, and levels that are whole, from 0 to the deepest, the last at or
/// after the first.
pub(crate) fn check_tiles(value: &Value, path: &Path) -> Result<()> {
    let Value::Object(entries) = value else {
        return Ok(());
    };
    if let Some(template) = entries.get("template") {
        let at = path.key("template");
        let text = decode::string(template, &at)?;
        check_address(text, &at)?;
        for placeholder in ["{z}", "{x}", "{y}"] {
            if !text.contains(placeholder) {
                return refuse(
                    &at,
                    ErrorKind::BadAddress {
                        text: text.to_owned(),
                        why: "a tile template names `{z}`, `{x}` and `{y}`",
                    },
                );
            }
        }
    }
    let Some(levels) = entries.get("levels") else {
        return Ok(());
    };
    let at = path.key("levels");
    let Some([first, last]) = levels.as_array().map(Vec::as_slice) else {
        return decode::wrong(&at, "a list of numbers of the right length", levels);
    };
    let mut whole = [0.0; 2];
    for (i, level) in [first, last].into_iter().enumerate() {
        let at = at.index(i);
        let level = decode::number(level, &at)?;
        decode::within(level, &at, 0.0, f64::from(DEEPEST_LEVEL), "a tile level")?;
        if level.fract() != 0.0 {
            return decode::wrong(&at, "a whole tile level", &Value::from(level));
        }
        whole[i] = level;
    }
    if whole[0] > whole[1] {
        return refuse(
            &at.index(1),
            ErrorKind::OutOfRange {
                value: whole[1],
                min: whole[0],
                max: f64::from(DEEPEST_LEVEL),
                bound: "the last level, at or after the first",
            },
        );
    }
    Ok(())
}

/// Where a source comes from: its provider, and that provider's own way of
/// naming the thing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    /// An address that speaks a protocol the engine knows: for the ground,
    /// a quantized-mesh terrain's `layer.json`.
    Url(String),
    /// Imagery from a URL template.
    Tiles(Tiles),
    /// The id of an entry of the source catalogue the host loaded:
    /// lower case, `[a-z0-9._-]`.
    Catalogue(String),
    /// An asset of an asset service the host configured.
    #[serde(rename = "asset-service")]
    AssetService(AssetService),
}

/// An asset of an asset service: the service by the name the host gave it
/// (its address, account and credential are the host's configuration,
/// never the document's), and the asset's number in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct AssetService {
    /// The service, by the host's name for it: `[A-Za-z0-9._-]`.
    pub service: String,
    /// The asset's number in that service, at least 1.
    pub asset: u64,
}

/// The largest asset number a document carries: the largest integer a
/// double holds exactly, so that every surface reads it alike.
pub const LARGEST_ASSET: u64 = (1 << 53) - 1;

/// An asset service's form, on the tree: the service a name, the asset a
/// whole number from 1 to [`LARGEST_ASSET`].
pub(crate) fn check_asset_service(value: &Value, path: &Path) -> Result<()> {
    if let Some(service) = value.get("service") {
        let at = path.key("service");
        check_identifier(decode::string(service, &at)?, &at)?;
    }
    if let Some(asset) = value.get("asset") {
        let at = path.key("asset");
        let x = decode::number(asset, &at)?;
        decode::within(x, &at, 1.0, LARGEST_ASSET as f64, "an asset number")?;
        if x.fract() != 0.0 {
            return decode::wrong(&at, "a whole asset number", asset);
        }
    }
    Ok(())
}

pub(crate) const FROM_LATER: &[(&str, &str)] = &[
    ("archive", "a single-file tile archive, `archive`,"),
    ("inline", "a value written in the document, `inline`,"),
    ("tile-service", "a tile service's layer, `tile-service`,"),
    ("host", "data the host provides, `host`,"),
    (
        "collection",
        "a collection of dated acquisitions, `collection`,",
    ),
];

/// What a source is for: what it must give.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gives {
    Terrain,
    Raster,
    Tileset,
}

/// A provider's form, on the tree: one provider, its address or its
/// catalogue id well formed.
pub(crate) fn check_provider(value: &Value, path: &Path) -> Result<()> {
    let Value::Object(entries) = value else {
        return Ok(());
    };
    if entries.len() != 1 {
        return refuse(
            path,
            ErrorKind::OneProvider {
                count: entries.len(),
            },
        );
    }
    if let Some(url) = entries.get("url") {
        let at = path.key("url");
        check_address(decode::string(url, &at)?, &at)?;
    }
    if let Some(id) = entries.get("catalogue") {
        let at = path.key("catalogue");
        let id = decode::string(id, &at)?;
        if id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c))
        {
            return refuse(
                &at,
                ErrorKind::BadIdentifier {
                    text: id.to_owned(),
                },
            );
        }
    }
    Ok(())
}

impl Provider {
    /// What it gives fits what its place needs.
    fn check(&self, path: &Path, gives: Gives) -> Result<()> {
        match (self, gives) {
            (Provider::Url(_), Gives::Raster) => refuse(
                &path.key("url"),
                ErrorKind::NotInThisVersion {
                    what: "an imagery layer from the address of a description (TileJSON)"
                        .to_owned(),
                },
            ),
            (Provider::Tiles(_), Gives::Tileset) => refuse(
                &path.key("tiles"),
                ErrorKind::NotForThisKind {
                    field: "tiles".to_owned(),
                    kind: "tileset",
                },
            ),
            (Provider::Tiles(_), Gives::Terrain) => refuse(
                &path.key("tiles"),
                ErrorKind::NotInThisVersion {
                    what: "a relief from a template of elevation tiles".to_owned(),
                },
            ),
            _ => Ok(()),
        }
    }
}

/// An address: `http` or `https`, with no credential in its query.
fn check_address(text: &str, path: &Path) -> Result<()> {
    let rest = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"));
    let Some(rest) = rest.filter(|r| !r.is_empty()) else {
        return refuse(
            path,
            ErrorKind::BadAddress {
                text: text.to_owned(),
                why: "an address starts with `https://` or `http://`",
            },
        );
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return refuse(
            path,
            ErrorKind::CredentialInAddress {
                parameter: "the address's user information".to_owned(),
            },
        );
    }
    if let Some((_, query)) = rest.split_once('?') {
        let query = query.split('#').next().unwrap_or_default();
        for pair in query.split('&') {
            let name = pair.split('=').next().unwrap_or_default();
            if CREDENTIAL_PARAMETERS
                .iter()
                .any(|c| c.eq_ignore_ascii_case(name))
            {
                return refuse(
                    path,
                    ErrorKind::CredentialInAddress {
                        parameter: name.to_owned(),
                    },
                );
            }
        }
    }
    Ok(())
}

/// The name of a credential, which the host resolves with the rights of
/// whoever is watching. Never its value.
fn check_credential(name: &str, path: &Path) -> Result<()> {
    check_identifier(name, path)
}

/// A name: `[A-Za-z0-9._-]`, at least one.
fn check_identifier(name: &str, path: &Path) -> Result<()> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    {
        return refuse(
            path,
            ErrorKind::BadIdentifier {
                text: name.to_owned(),
            },
        );
    }
    Ok(())
}

/// `ground`: the relief everything stands on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Ground {
    pub from: Provider,
    /// The name of the credential the host resolves for this source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    /// Whose relief, as the picture must credit it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
}

pub(crate) const GROUND_LATER: &[(&str, &str)] = &[
    ("ref", "a relief named in `define`, `ref`,"),
    (
        "accept",
        "what may be given up when frames run late, `accept`,",
    ),
];

impl Ground {
    pub(crate) fn check(&self, path: &Path) -> Result<()> {
        self.from.check(&path.key("from"), Gives::Terrain)?;
        if let Some(credential) = &self.credential {
            check_credential(credential, &path.key("credential"))?;
        }
        Ok(())
    }
}

/// The kinds of layer this version reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(rename_all = "lowercase")]
pub enum LayerKind {
    /// Pictures by tile, draped on the ground.
    Imagery,
    /// OGC 3D Tiles content, drawn over the globe: where it has content it
    /// takes the ground's place, unless it says it stands on the ground
    /// ([`TilesetGround`]); elsewhere the globe shows.
    Tileset,
}

/// What a tileset does to the ground under it: `ground:` of a `tileset`
/// layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(rename_all = "lowercase")]
pub enum TilesetGround {
    /// Its content is the surface where it has content — a mesh of the
    /// whole of it, the ground and what stands on it — and the ground under
    /// it, drawn where its tiles have not arrived, is refined coarser. The
    /// default.
    #[default]
    Replaced,
    /// Its content stands on the ground — trees, buildings — and the ground
    /// between them is refined as finely as anywhere else.
    Kept,
}

/// A layer kind of the design that this version does not read is refused
/// by capability.
pub(crate) fn check_kind(value: &Value, path: &Path) -> Result<()> {
    match value {
        Value::String(word) if LATER_KINDS.contains(&word.as_str()) => refuse(
            path,
            ErrorKind::NotInThisVersion {
                what: format!("the layer kind `{word}`"),
            },
        ),
        _ => Ok(()),
    }
}

/// Layer kinds of the design that this version does not read.
const LATER_KINDS: &[&str] = &[
    "path", "trail", "scatter", "icon", "text", "polygon", "mesh", "column", "arc", "grid",
    "model", "picture", "card", "sea",
];

/// One layer of `layers`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Layer {
    /// The layer's name, unique in the scene: `[A-Za-z0-9._-]`.
    pub name: String,
    pub kind: LayerKind,
    pub from: Provider,
    /// The name of the credential the host resolves for this source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    /// Whose content, as the picture must credit it. Credits the source
    /// itself carries (a tileset's, a catalogue entry's) are shown too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
    /// A tileset: whether it is drawn; `true` when left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visible: Option<bool>,
    /// A tileset: how finely it is refined, more than 0; 1 when left out.
    /// The screen-space error it is refined to is the host's threshold
    /// divided by `detail`: 2 refines until errors are half as large, 0.5
    /// stops at errors twice as large.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<f64>,
    /// A tileset: whether the ground under it is `replaced` by its content
    /// (the default) or `kept`, its content standing on it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ground: Option<TilesetGround>,
}

pub(crate) const LAYER_LATER: &[(&str, &str)] = &[
    ("opacity", "a layer's opacity, `opacity`,"),
    (
        "accept",
        "what may be given up when frames run late, `accept`,",
    ),
    ("space", "a layer's space, `space`,"),
    ("tap", "what a tap on a layer does, `tap`,"),
];

impl Layer {
    fn check(&self, path: &Path) -> Result<()> {
        check_identifier(&self.name, &path.key("name"))?;
        let gives = match self.kind {
            LayerKind::Imagery => Gives::Raster,
            LayerKind::Tileset => Gives::Tileset,
        };
        self.from.check(&path.key("from"), gives)?;
        if self.visible.is_some() && self.kind == LayerKind::Imagery {
            return refuse(
                &path.key("visible"),
                ErrorKind::NotInThisVersion {
                    what: "an imagery layer's visibility, `visible`,".to_owned(),
                },
            );
        }
        if let Some(detail) = self.detail {
            let at = path.key("detail");
            if self.kind != LayerKind::Tileset {
                return refuse(
                    &at,
                    ErrorKind::NotForThisKind {
                        field: "detail".to_owned(),
                        kind: "imagery",
                    },
                );
            }
            decode::within(
                detail,
                &at,
                f64::MIN_POSITIVE,
                f64::MAX,
                "a tileset's detail, more than 0",
            )?;
        }
        if self.ground.is_some() && self.kind != LayerKind::Tileset {
            return refuse(
                &path.key("ground"),
                ErrorKind::NotForThisKind {
                    field: "ground".to_owned(),
                    kind: "imagery",
                },
            );
        }
        if let Some(credential) = &self.credential {
            check_credential(credential, &path.key("credential"))?;
        }
        Ok(())
    }

    /// A tileset: whether its content stands for the ground under it, as
    /// the document says or by default — the engine's
    /// `SourceOptions::covers_ground`.
    pub fn replaces_ground(&self) -> bool {
        self.ground.unwrap_or_default() == TilesetGround::Replaced
    }

    /// `layers`: each layer at its place, each name once.
    pub(crate) fn check_list(layers: &[Self], path: &Path) -> Result<()> {
        let mut names = BTreeSet::new();
        for (i, layer) in layers.iter().enumerate() {
            let at = path.index(i);
            layer.check(&at)?;
            if !names.insert(layer.name.as_str()) {
                return refuse(
                    &at.key("name"),
                    ErrorKind::DuplicateName {
                        name: layer.name.clone(),
                    },
                );
            }
        }
        Ok(())
    }
}
