// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Where the ground and its pictures come from (section 6): `ground`, and
//! the layers of `layers`: `imagery` and `tileset`, drawn from a source,
//! `trail` and `text`, drawn from what `define` holds.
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
//! | `ref` | a trail, a text | a name of `define`: the timed line, the place |
//!
//! `catalogue` and `asset-service` are resolved by the host: from a
//! catalogue file or address it reads itself, or from a server that serves
//! the same catalogue. The document never says which.
//!
//! A scene that writes no `ground` stands on the host's own relief, and one
//! with no imagery layer shows the host's own pictures.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::de::VariantAccess;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::brought::Colour;
use crate::decode::{self, refuse, Result, Shape, Shaped};
use crate::define::{Definitions, Ref};
use crate::document::{Chapters, Moment};
use crate::error::ErrorKind;
use crate::expr::Expr;
use crate::extension::Argument;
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
    /// A name of `define`: the timed line a `trail` draws, the place a
    /// `text` stands at.
    Ref(String),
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
            (Provider::Ref(_), _) => refuse(
                &path.key("ref"),
                ErrorKind::NotInThisVersion {
                    what: "a source named in `define`".to_owned(),
                },
            ),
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
pub(crate) fn check_identifier(name: &str, path: &Path) -> Result<()> {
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
    /// Reliefs surveyed from the air — a region's heights at a metre or
    /// less a sample — **laid over** `from`, in order, the first that has
    /// a tile serving it.
    ///
    /// Empty or left out, and nothing is laid: a scene asks for a survey
    /// or goes without. None is ever laid unasked, because each is read a
    /// box at a time from a service of its own and the ones that cover a
    /// place answer many times over for a view that spans it.
    ///
    /// A survey is never the ground itself. It has no tile at all below
    /// the level it begins at — level 12 for most, which is a few hundred
    /// metres a tile — so a globe whose relief were a survey would have no
    /// ground to draw anywhere outside its box and nothing coarse to draw
    /// inside it: black, everywhere. Over the world's relief it is the
    /// finer ground where it reaches, and the world's where it stops.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub surveyed: Vec<Surveyed>,
    /// The name of the credential the host resolves for this source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    /// Whose relief, as the picture must credit it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
}

/// One surveyed relief laid over the ground ([`Ground::surveyed`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Surveyed {
    pub from: Provider,
    /// The name of the credential the host resolves for this source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    /// Whose relief, as the picture must credit it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
}

impl Surveyed {
    pub(crate) fn check(&self, path: &Path) -> Result<()> {
        self.from.check(&path.key("from"), Gives::Terrain)?;
        if let Some(credential) = &self.credential {
            check_credential(credential, &path.key("credential"))?;
        }
        Ok(())
    }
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
        let at = path.key("surveyed");
        for (i, survey) in self.surveyed.iter().enumerate() {
            survey.check(&at.index(i))?;
        }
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
    /// A timed line of `define`, drawn up to the scene's clock: the route
    /// as it is travelled.
    Trail,
    /// A text at a place of `define`: its name.
    Text,
    /// A use of a host's extension, declared in `define` and named by
    /// `use`, with its arguments in `with` ([`crate::extension`]).
    Extension,
}

impl LayerKind {
    fn name(self) -> &'static str {
        match self {
            LayerKind::Imagery => "imagery",
            LayerKind::Tileset => "tileset",
            LayerKind::Trail => "trail",
            LayerKind::Text => "text",
            LayerKind::Extension => "extension",
        }
    }
}

/// `visible`: whether a layer is drawn, or the event that shows it for a
/// time of the film. Left out, it is drawn for the whole of it.
///
/// An event is the one place where a layer in the world reads the shown
/// clock: `for_s` is seconds of picture, whatever the pace of the scene.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(untagged)]
pub enum Visible {
    /// Drawn, or not.
    Always(bool),
    /// `{ near, within_m, for_s }`: from when a timed line comes near.
    Near(Near),
    /// `{ from, for_s }`: from an instant of the film.
    From(During),
}

/// A `text` shown each time a timed line comes within a distance of its
/// place.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Near {
    /// The timed line of `define` that comes near.
    pub near: Ref,
    /// Metres between the two places on the map, their heights left out,
    /// more than zero.
    pub within_m: f64,
    /// Seconds of picture it is shown for, more than zero.
    pub for_s: f64,
}

/// A layer shown from an instant of the film.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct During {
    /// A chapter of `time`, or a shown second.
    pub from: Moment,
    /// Seconds of picture it is shown for, more than zero.
    pub for_s: f64,
    /// An imagery layer: the shown seconds it takes to come in from
    /// nothing at `from`, and to go back to nothing at the end of its
    /// `for_s`, at a constant rate; 0, a cut, when left out. At most half
    /// of `for_s`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fade_s: Option<f64>,
}

impl From<bool> for Visible {
    fn from(drawn: bool) -> Self {
        Visible::Always(drawn)
    }
}

impl<'de> Shaped<'de> for Visible {
    const NAME: &'static str = "Visible";

    fn read<A: VariantAccess<'de>>(shape: Shape, node: A) -> std::result::Result<Self, A::Error> {
        match shape {
            Shape::MapWithKey => node.newtype_variant().map(Visible::Near),
            Shape::Map => node.newtype_variant().map(Visible::From),
            _ => node.newtype_variant().map(Visible::Always),
        }
    }
}

impl<'de> Deserialize<'de> for Visible {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        decode::shaped(deserializer)
    }
}

/// `text`: what a `text` layer writes.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(untagged)]
pub enum TextOf {
    /// These words.
    Words(String),
    /// `{ get: name }` or `{ get: altitude_m }`: a field of the place,
    /// when it has one.
    Get(Get),
    /// Words and fields, written one after the other on one line:
    /// `[{ get: name }, " ", { get: altitude_m }]`. Nothing is written
    /// when a field is missing.
    Parts(Vec<Part>),
}

/// One part of a `text` written in parts.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(untagged)]
pub enum Part {
    /// These words.
    Words(String),
    /// A field of the place.
    Get(Get),
}

impl<'de> Shaped<'de> for Part {
    const NAME: &'static str = "Part";

    fn read<A: VariantAccess<'de>>(shape: Shape, node: A) -> std::result::Result<Self, A::Error> {
        match shape {
            Shape::Map => node.newtype_variant().map(Part::Get),
            _ => node.newtype_variant().map(Part::Words),
        }
    }
}

impl<'de> Deserialize<'de> for Part {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        decode::shaped(deserializer)
    }
}

/// `stalk`: a line from a name's place up to its words, drawn in the
/// picture, in the text's colour.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Stalk {
    /// How tall, in lines (thousandths of the picture's height), more
    /// than 0: the words stand that far above the place.
    pub length_ln: f64,
    /// How wide, in lines, more than 0; 2 when left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width_ln: Option<f64>,
}

/// A stalk's width when it states none, in lines.
pub const STALK_WIDTH_LN: f64 = 2.0;

/// `{ get: … }`: a field of what the layer reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Get {
    pub get: Field,
}

/// The fields a layer may read of a place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(rename_all = "lowercase")]
pub enum Field {
    /// The place's name.
    Name,
    /// The place's height above the sea (the EGM96 geoid), to the metre,
    /// with its unit: `3100 m`.
    #[serde(rename = "altitude_m")]
    AltitudeM,
}

impl<'de> Shaped<'de> for TextOf {
    const NAME: &'static str = "TextOf";

    fn read<A: VariantAccess<'de>>(shape: Shape, node: A) -> std::result::Result<Self, A::Error> {
        match shape {
            Shape::Map => node.newtype_variant().map(TextOf::Get),
            Shape::List => node.newtype_variant().map(TextOf::Parts),
            _ => node.newtype_variant().map(TextOf::Words),
        }
    }
}

impl<'de> Deserialize<'de> for TextOf {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        decode::shaped(deserializer)
    }
}

/// What an imagery layer's pictures are: `pictures:` of an `imagery` layer.
/// The words say what a pixel holds, and `reflectance` rather than
/// "albedo", which in this language is one number, the light the whole
/// ground sends back to the air (`atmosphere`'s `ground_albedo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(rename_all = "lowercase")]
pub enum Pictures {
    /// Photographs, which carry the light and the shade of the day they
    /// were taken. The default.
    #[default]
    Photograph,
    /// The ground's own colour, with no light in it: lit by the scene's sky
    /// and Sun alone.
    Reflectance,
}

impl From<Pictures> for tuile_core::raster::Pictures {
    fn from(pictures: Pictures) -> Self {
        match pictures {
            Pictures::Photograph => Self::Photograph,
            Pictures::Reflectance => Self::Reflectance,
        }
    }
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
///
/// Two of them are what new content arrives as, and both are named here
/// rather than left to be read as a misspelling:
///
/// - **`model`** — one asset placed in the world, a glTF or a GLB of its
///   own rather than content inside a tileset's tiles. glTF 2.1 is what
///   makes it worth having: a model may name **external files**, so one
///   address brings a whole scene of them, and a node of it may be hidden
///   or shown. A `model` layer therefore needs `from` (an address or a
///   catalogue entry), where it stands, how it is turned, and what of it
///   is drawn — and `visible`, which every layer already has, times it.
///   What it waits on: an engine that draws an asset outside a tileset's
///   traversal, and the glTF 2.1 reader.
/// - **`splats`** — a cloud of Gaussian splats, which is neither a mesh
///   nor a point cloud: each splat is an oriented ellipsoid with a colour
///   that changes with the direction it is seen from. A `splats` layer
///   needs `from`, where it stands, and the two things that decide what it
///   costs: how many degrees of its spherical harmonics are drawn (0 is a
///   flat colour, 3 is every one of them, and the difference is most of
///   the memory) and how much of the cloud is drawn at all. What it waits
///   on: everything — nothing in this workspace reads or draws a splat
///   yet.
///
/// Both are drawn in the world, so both take the same `visible` as any
/// layer; neither is a reason for a surface of its own beside `layers`.
const LATER_KINDS: &[&str] = &[
    "path", "scatter", "icon", "polygon", "mesh", "column", "arc", "grid", "model", "splats",
    "picture", "card", "sea",
];

/// One layer of `layers`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Layer {
    /// The layer's name, unique in the scene: `[A-Za-z0-9._-]`.
    pub name: String,
    pub kind: LayerKind,
    /// Where its content comes from; every kind but `extension` has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Provider>,
    /// The name of the credential the host resolves for this source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    /// Whose content, as the picture must credit it. Credits the source
    /// itself carries (a tileset's, a catalogue entry's) are shown too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
    /// An imagery layer: whether its pictures are a `photograph` (the
    /// default) or a `reflectance`, the ground's own colour.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pictures: Option<Pictures>,
    /// Whether it is drawn, or for a trail and a text the event that shows
    /// it for a time of the film; drawn throughout when left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visible: Option<Visible>,
    /// An imagery layer above the first: how much of it is laid over the
    /// layers under it, from 0 (none) to 1 (all of it, the default), on
    /// the shown clock. The first imagery layer is the ground and is drawn
    /// whole.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opacity: Option<Expr<f64>>,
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
    /// A trail: its width in lines, thousandths of the picture's
    /// height, more than 0: the same drawing on a phone and in a 4K film.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width_ln: Option<f64>,
    /// A text: what it writes. A place with no name to `get` is written
    /// nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<TextOf>,
    /// A text: the height of its letters' em in lines, thousandths of the
    /// picture's height, more than 0.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_ln: Option<f64>,
    /// A text: a second line under the first, as `text` writes it, at
    /// three quarters of its size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub under: Option<TextOf>,
    /// A text: a line from its place up to its words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stalk: Option<Stalk>,
    /// A trail or a text: its colour.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colour: Option<Colour>,
    /// An extension layer: the name of its extension in `define`.
    #[serde(rename = "use", skip_serializing_if = "Option::is_none")]
    pub use_: Option<String>,
    /// An extension layer: its arguments, by the name of the parameter the
    /// host's extension declares.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub with: Option<BTreeMap<String, Argument>>,
}

pub(crate) const LAYER_LATER: &[(&str, &str)] = &[
    ("width_m", "a width on the ground, `width_m`,"),
    ("width_px", "a width in pixels, `width_px`,"),
    ("size_px", "a size in pixels, `size_px`,"),
    (
        "accept",
        "what may be given up when frames run late, `accept`,",
    ),
    ("space", "a layer's space, `space`,"),
    ("tap", "what a tap on a layer does, `tap`,"),
];

impl Layer {
    fn check(&self, path: &Path, definitions: &Definitions, chapters: &Chapters) -> Result<()> {
        check_identifier(&self.name, &path.key("name"))?;
        self.check_from(&path.key("from"), definitions)?;
        self.check_visible(&path.key("visible"), definitions, chapters)?;
        self.check_keys(path)?;
        if let Some(detail) = self.detail {
            decode::within(
                detail,
                &path.key("detail"),
                f64::MIN_POSITIVE,
                f64::MAX,
                "a tileset's detail, more than 0",
            )?;
        }
        for (key, size) in [("width_ln", self.width_ln), ("size_ln", self.size_ln)] {
            if let Some(size) = size {
                decode::within(
                    size,
                    &path.key(key),
                    f64::MIN_POSITIVE,
                    f64::MAX,
                    "lines of the picture, more than 0",
                )?;
            }
        }
        if let Some(colour) = &self.colour {
            colour.check(&path.key("colour"))?;
        }
        if let Some(opacity) = &self.opacity {
            opacity.within(&path.key("opacity"), 0.0, 1.0, "an opacity, 0 to 1")?;
        }
        if let Some(stalk) = &self.stalk {
            let path = path.key("stalk");
            for (key, lines) in [
                ("length_ln", Some(stalk.length_ln)),
                ("width_ln", stalk.width_ln),
            ] {
                if let Some(lines) = lines {
                    decode::within(
                        lines,
                        &path.key(key),
                        f64::MIN_POSITIVE,
                        f64::MAX,
                        "lines of the picture, more than 0",
                    )?;
                }
            }
        }
        if let Some(credential) = &self.credential {
            check_credential(credential, &path.key("credential"))?;
        }
        if let Some(name) = &self.use_ {
            definitions.extension(name, &path.key("use"))?;
        }
        for (name, argument) in self.with.iter().flatten() {
            argument.check(&path.key("with").key(name))?;
        }
        Ok(())
    }

    fn check_from(&self, path: &Path, definitions: &Definitions) -> Result<()> {
        let from = match (&self.from, self.kind) {
            (None, LayerKind::Extension) => return Ok(()),
            (Some(_), LayerKind::Extension) => {
                return refuse(
                    path,
                    ErrorKind::NotInThisVersion {
                        what: "an extension layer's source of rows, `from`,".to_owned(),
                    },
                )
            }
            (None, _) => return Ok(()),
            (Some(from), _) => from,
        };
        let read = match self.kind {
            LayerKind::Imagery => return from.check(path, Gives::Raster),
            LayerKind::Tileset => return from.check(path, Gives::Tileset),
            LayerKind::Extension => return Ok(()),
            LayerKind::Trail | LayerKind::Text => match from {
                Provider::Ref(name) => Ref { name: name.clone() },
                _ => {
                    return refuse(
                        path,
                        ErrorKind::NotInThisVersion {
                            what: format!(
                                "a `{}` layer from anything but a `ref` to `define`",
                                self.kind.name()
                            ),
                        },
                    )
                }
            },
        };
        match self.kind {
            LayerKind::Trail => definitions.series(&read, path).map(|_| ()),
            _ => definitions.place(&read, path).map(|_| ()),
        }
    }

    fn check_visible(
        &self,
        path: &Path,
        definitions: &Definitions,
        chapters: &Chapters,
    ) -> Result<()> {
        let for_s = |for_s: f64| {
            decode::within(
                for_s,
                &path.key("for_s"),
                f64::MIN_POSITIVE,
                f64::MAX,
                "seconds of picture, more than 0",
            )
        };
        match (&self.visible, self.kind) {
            (None, _) => Ok(()),
            (Some(Visible::Near(_)), LayerKind::Imagery) => refuse(
                &path.key("near"),
                ErrorKind::NotForThisKind {
                    field: "near".to_owned(),
                    kind: self.kind.name(),
                },
            ),
            (Some(Visible::From(during)), _)
                if during.fade_s.is_some() && self.kind != LayerKind::Imagery =>
            {
                refuse(
                    &path.key("fade_s"),
                    ErrorKind::NotForThisKind {
                        field: "fade_s".to_owned(),
                        kind: self.kind.name(),
                    },
                )
            }
            (Some(Visible::Always(_)), _) => Ok(()),
            (Some(_), LayerKind::Extension) => refuse(
                path,
                ErrorKind::NotInThisVersion {
                    what: "an extension layer shown for a time of the film".to_owned(),
                },
            ),
            (Some(_), LayerKind::Tileset) => refuse(
                path,
                ErrorKind::NotInThisVersion {
                    what: "a tileset shown for a time of the film".to_owned(),
                },
            ),
            (Some(Visible::Near(_)), LayerKind::Trail) => refuse(
                &path.key("near"),
                ErrorKind::NotForThisKind {
                    field: "near".to_owned(),
                    kind: self.kind.name(),
                },
            ),
            (Some(Visible::Near(near)), LayerKind::Text) => {
                definitions.series(&near.near, &path.key("near"))?;
                decode::within(
                    near.within_m,
                    &path.key("within_m"),
                    f64::MIN_POSITIVE,
                    f64::MAX,
                    "a distance, more than 0",
                )?;
                for_s(near.for_s)
            }
            (Some(Visible::From(during)), _) => {
                during.from.shown_s(chapters, &path.key("from"))?;
                for_s(during.for_s)?;
                match during.fade_s {
                    Some(fade_s) => decode::within(
                        fade_s,
                        &path.key("fade_s"),
                        0.0,
                        during.for_s / 2.0,
                        "seconds of picture, at most half of `for_s`",
                    ),
                    None => Ok(()),
                }
            }
        }
    }

    /// The keys a layer's kind does not take, and those it cannot do
    /// without.
    fn check_keys(&self, path: &Path) -> Result<()> {
        use LayerKind::{Extension, Imagery, Text, Tileset, Trail};
        let sourced: &[LayerKind] = &[Imagery, Tileset];
        let written: [(&'static str, bool, &[LayerKind]); 15] = [
            (
                "from",
                self.from.is_some(),
                &[Imagery, Tileset, Trail, Text],
            ),
            ("credential", self.credential.is_some(), sourced),
            ("attribution", self.attribution.is_some(), sourced),
            ("pictures", self.pictures.is_some(), &[Imagery]),
            ("opacity", self.opacity.is_some(), &[Imagery]),
            ("detail", self.detail.is_some(), &[Tileset]),
            ("ground", self.ground.is_some(), &[Tileset]),
            ("width_ln", self.width_ln.is_some(), &[Trail]),
            ("text", self.text.is_some(), &[Text]),
            ("size_ln", self.size_ln.is_some(), &[Text]),
            ("under", self.under.is_some(), &[Text]),
            ("stalk", self.stalk.is_some(), &[Text]),
            ("colour", self.colour.is_some(), &[Trail, Text]),
            ("use", self.use_.is_some(), &[Extension]),
            ("with", self.with.is_some(), &[Extension]),
        ];
        for (key, stated, kinds) in written {
            if stated && !kinds.contains(&self.kind) {
                return refuse(
                    &path.key(key),
                    ErrorKind::NotForThisKind {
                        field: key.to_owned(),
                        kind: self.kind.name(),
                    },
                );
            }
        }
        let required: &[&'static str] = match self.kind {
            Imagery | Tileset => &["from"],
            Trail => &["from", "width_ln", "colour"],
            Text => &["from", "text", "size_ln", "colour"],
            Extension => &["use"],
        };
        for (key, stated, _) in written {
            if !stated && required.contains(&key) {
                return refuse(path, ErrorKind::Missing { field: key });
            }
        }
        Ok(())
    }

    /// The first imagery layer drawn is the ground: drawn whole, throughout.
    /// A ground that fades or is laid at less than all of itself would show
    /// the empty globe through it.
    fn check_ground(&self, path: &Path) -> Result<()> {
        let field = match (&self.opacity, &self.visible) {
            (Some(_), _) => "opacity",
            (_, Some(Visible::From(_))) => "visible",
            _ => return Ok(()),
        };
        refuse(
            &path.key(field),
            ErrorKind::NotForTheGround {
                field: field.to_owned(),
            },
        )
    }

    /// The opacity of an imagery layer at `shown_s` seconds of picture:
    /// its `opacity` there, times how far its window has come in, `windows`
    /// as the scene's chapters place them ([`crate::marks::Window`]).
    pub(crate) fn opacity_at(&self, shown_s: f64, windows: Option<&[crate::marks::Window]>) -> f64 {
        let opacity = self.opacity.as_ref().map_or(1.0, |o| o.at(shown_s));
        let fade_s = match &self.visible {
            Some(Visible::From(during)) => during.fade_s.unwrap_or(0.0),
            _ => 0.0,
        };
        let shown = windows.map_or(1.0, |windows| {
            windows
                .iter()
                .map(|w| w.weight(shown_s, fade_s))
                .fold(0.0, f64::max)
        });
        (opacity * shown).clamp(0.0, 1.0)
    }

    /// Whether it is drawn at all: only a `visible` of `false` says no.
    pub fn drawn(&self) -> bool {
        self.visible != Some(Visible::Always(false))
    }

    /// A tileset: whether its content stands for the ground under it, as
    /// the document says or by default — the engine's
    /// `SourceOptions::covers_ground`.
    pub fn replaces_ground(&self) -> bool {
        self.ground.unwrap_or_default() == TilesetGround::Replaced
    }

    /// `layers`: each layer at its place, each name once.
    pub(crate) fn check_list(
        layers: &[Self],
        path: &Path,
        definitions: &Definitions,
        chapters: &Chapters,
    ) -> Result<()> {
        let mut names = BTreeSet::new();
        let ground = layers
            .iter()
            .position(|layer| layer.kind == LayerKind::Imagery && layer.drawn());
        for (i, layer) in layers.iter().enumerate() {
            let at = path.index(i);
            layer.check(&at, definitions, chapters)?;
            if Some(i) == ground {
                layer.check_ground(&at)?;
            }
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
