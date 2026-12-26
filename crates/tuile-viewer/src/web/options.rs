// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What a page asks for when it creates a viewer, read into typed Rust.
//!
//! The package's `createViewer` normalises the host's options — resolves
//! `profile: 'auto'`, reads the device's memory, picks up the token — and
//! hands this module a plain object. Everything a host can get wrong is said
//! here, in one sentence, before a worker is started or a byte fetched.

use serde::{Deserialize, Serialize};

use crate::embed::{ImageryChoice, TerrainChoice};
use crate::start::StartView;

/// A page's `tilesetFilter`: what its tilesets state of the filter on a
/// surface whose colour carries its light (`tuile_atmosphere::baked`).
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TilesetFilterSpec {
    #[serde(default)]
    pub brightness: Option<f32>,
    #[serde(default)]
    pub contrast: Option<f32>,
    #[serde(default)]
    pub pivot: Option<f32>,
}

/// A page's `steepFaces`: `false`, or the numbers it changes
/// ([`tuile_wgpu::SteepFaces`] says what each is for).
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(untagged)]
pub(crate) enum SteepFacesSpec {
    On(bool),
    Stated(SteepFacesNumbers),
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SteepFacesNumbers {
    #[serde(default)]
    pub from: Option<f32>,
    #[serde(default)]
    pub full: Option<f32>,
    #[serde(default)]
    pub blur: Option<f32>,
    #[serde(default)]
    pub grain: Option<f32>,
    #[serde(default)]
    pub coarse: Option<f32>,
    #[serde(default)]
    pub fine: Option<f32>,
}

/// The options, as the package hands them over.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Options {
    /// The application's name, for messages: the host's, never ours.
    #[serde(default = "default_name")]
    pub name: String,
    pub sources: SourcesSpec,
    /// `desktop` or `handheld`; the package resolves `auto`.
    pub profile: ProfileChoice,
    /// The device's memory in gibibytes, when the browser says.
    #[serde(default)]
    pub device_memory: Option<f64>,
    /// The graphics memory the ground may take, in mebibytes, in place of
    /// the profile's own: for a page that takes pictures of a view — a film
    /// — and would rather wait for all its detail than draw it coarser.
    #[serde(default)]
    pub gpu_memory_mib: Option<u32>,
    /// Whether the page is told of every frame (`picture`), and not only
    /// once a second (`progress`): what a page that keeps the frames reads,
    /// to keep only those drawn at the detail their view asks for.
    #[serde(default)]
    pub pictures: bool,
    #[serde(default)]
    pub backend: BackendChoice,
    #[serde(default)]
    pub view: Option<ViewSpec>,
    /// The highest the eye may go, metres above the ellipsoid — as
    /// `--max-altitude`; the camera's own ceiling when left out.
    #[serde(default)]
    pub max_altitude: Option<f64>,
    /// Whether the on-screen controls and the menu are drawn.
    #[serde(default = "yes")]
    pub ui: bool,
    /// Whether those controls have their atmosphere checkbox: left out by a
    /// page with a switch of its own.
    #[serde(default = "yes")]
    pub air_toggle: bool,
    /// Whether the small indicator in the corner is drawn while the view is
    /// still made of coarser tiles: left out by a page that says so itself,
    /// from the `loading` event. The launch's own indicator always is.
    #[serde(default = "yes")]
    pub refining_indicator: bool,
    /// Which bottom corner the caption — whose pictures these are — keeps to.
    #[serde(default)]
    pub attribution: CaptionSide,
    /// Whether a viewer that cannot draw says so in its container.
    #[serde(default = "yes")]
    pub show_unsupported_message: bool,
    /// Whether a viewer opened without a `view` opens where the last one
    /// ended, as a desktop's application does.
    #[serde(default = "yes")]
    pub remember_view: bool,
    /// The most Web Workers that decode imagery and terrain beside the
    /// geometry server's: one per core less one, up to this. 0 decodes on the
    /// geometry server's own thread.
    #[serde(default)]
    pub decode_workers: Option<u32>,
    /// How imagery is held on the GPU: `off` (the default), `auto`, `bc7` or
    /// `astc` — the host's choice, resolved against the page's own adapter.
    /// See [`tuile_wgpu::ImageryCompression`].
    #[serde(default, deserialize_with = "compression")]
    pub imagery_compression: tuile_wgpu::ImageryCompression,
    /// How hard the GPU encoder searches each block when imagery is encoded
    /// on the GPU: 0 (the default, fastest) to
    /// [`tuile_wgpu::MAX_ENCODE_LEVEL`]. See `--imagery-encode-level`.
    #[serde(default = "default_encode_level", deserialize_with = "encode_level")]
    pub imagery_encode_level: u32,
    /// Whether the ground is lit: `off` (the default — the imagery as
    /// sampled) or `on` (lit by the sun and seen through the air), as
    /// `--lighting`. Left out, the person's last choice in the menu holds,
    /// else off: see [`Options::lighting`] and `crate::lighting`.
    #[serde(default, deserialize_with = "lighting")]
    pub lighting: Option<crate::lighting::Lighting>,
    /// What the tilesets state of the filter on a surface whose material
    /// carries its light — `{ brightness, contrast, pivot }`, each a number
    /// above zero and each optional, the law's where left out — as
    /// `--tileset-filter`. See [`Options::tileset_filter`].
    #[serde(default)]
    pub tileset_filter: Option<TilesetFilterSpec>,
    /// How the imagery of a steep face is read — `false` as it is, or
    /// `{ from, full, blur, grain, coarse, fine }`, each optional — as
    /// `--steep-faces`. See [`Options::steep_faces`].
    #[serde(default)]
    pub steep_faces: Option<SteepFacesSpec>,
    /// The instant the scene is lit for: `now` (the default), `sunset`,
    /// `sunrise` or an RFC 3339 instant — as the `--time` flag.
    #[serde(default)]
    pub time: Option<String>,
    /// Added to it: `-3h30m`, `+45m` — as `--time-offset`.
    #[serde(default)]
    pub time_offset: Option<String>,
    /// Scene seconds a second: 1 by default — as `--time-rate`.
    #[serde(default)]
    pub time_rate: Option<f64>,
    /// The 3D Tiles tilesets on offer over the globe, by the catalog's asset
    /// number: each a switch in the menu, off until the person turns it on —
    /// or on from the start with `on: true`, as `--tileset` is.
    #[serde(default)]
    pub tilesets: Vec<TilesetSpec>,
    /// Where the viewer's performance numbers go, if anywhere: see
    /// [`TelemetryOptions`]. Nothing is sent without it.
    #[serde(default)]
    pub telemetry: Option<TelemetryOptions>,
}

/// `telemetry: { endpoint, headers, attributes, intervalSeconds,
/// serviceName }`: the page's side of `tuile_telemetry::Config`. The
/// headers carry the collector's credential; a page that holds one in its
/// source shows it to anyone who opens it, so it must be a push-only token
/// the collector limits by origin and rate — never one that reads.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TelemetryOptions {
    /// The OTLP/HTTP base URL; `/v1/metrics` is appended.
    pub endpoint: String,
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
    /// Resource attributes, held to `tuile_telemetry`'s allow-list.
    #[serde(default)]
    pub attributes: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub interval_seconds: Option<u64>,
    #[serde(default)]
    pub service_name: Option<String>,
}

impl std::fmt::Debug for TelemetryOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelemetryOptions")
            .field("endpoint", &self.endpoint)
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("attributes", &self.attributes)
            .field("interval_seconds", &self.interval_seconds)
            .field("service_name", &self.service_name)
            .finish()
    }
}

impl TelemetryOptions {
    /// The configuration these options state, or the sentence that says
    /// which is wrong — naming the option, never a header's value.
    pub(crate) fn config(&self) -> Result<tuile_telemetry::Config, String> {
        let endpoint = tuile_telemetry::config::endpoint_url(&self.endpoint)
            .map_err(|why| format!("telemetry.endpoint {why}"))?;
        let mut config = tuile_telemetry::Config {
            endpoint: Some(endpoint),
            headers: tuile_telemetry::Headers::new(
                self.headers
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            ),
            attributes: self
                .attributes
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            service_name: self.service_name.clone(),
            ..tuile_telemetry::Config::default()
        };
        if let Some(seconds) = self.interval_seconds {
            config.interval = tuile_telemetry::config::interval_ms(&(seconds * 1000).to_string())
                .map_err(|why| format!("telemetry.intervalSeconds {why}"))?;
        }
        Ok(config)
    }
}

/// A 3D Tiles tileset on offer: `{ asset: 2275207, name: "…", on: false }`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TilesetSpec {
    pub asset: i64,
    /// What the menu calls it; `3D Tiles <asset>` when left out.
    #[serde(default)]
    pub name: Option<String>,
    /// On from the start, whatever the last session left.
    #[serde(default)]
    pub on: bool,
    /// See [`crate::embed::TilesetChoice::footprint`].
    #[serde(default)]
    pub footprint: Option<[[f64; 2]; 4]>,
}

impl TilesetSpec {
    /// The choices on offer, and those on at the start: the ones the page
    /// says are, else the ones `kept` (the last session's) that are on offer.
    pub(crate) fn choose(
        specs: &[TilesetSpec],
        kept: &[i64],
    ) -> (Vec<crate::embed::TilesetChoice>, Vec<i64>) {
        let offered: Vec<crate::embed::TilesetChoice> = specs
            .iter()
            .map(|t| {
                let name = t
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("3D Tiles {}", t.asset));
                crate::embed::TilesetChoice {
                    footprint: t.footprint,
                    ..crate::embed::TilesetChoice::new(&name, t.asset)
                }
            })
            .collect();
        let asked: Vec<i64> = specs.iter().filter(|t| t.on).map(|t| t.asset).collect();
        let on = if asked.is_empty() {
            kept.iter()
                .copied()
                .filter(|a| specs.iter().any(|t| t.asset == *a))
                .collect()
        } else {
            asked
        };
        (offered, on)
    }
}

impl Options {
    /// The tilesets' filter, as `--tileset-filter` reads it: each number
    /// given above zero, the law's for the others.
    pub(crate) fn tileset_filter(&self) -> Result<tuile_atmosphere::baked::BakedFilter, String> {
        let spec = self.tileset_filter.unwrap_or_default();
        crate::start::tileset_filter_of(spec.brightness, spec.contrast, spec.pivot)
            .map_err(|why| why.replace("--tileset-filter", "tilesetFilter"))
    }

    /// How a steep face's imagery is read, as `--steep-faces` reads it.
    pub(crate) fn steep_faces(&self) -> Result<tuile_wgpu::SteepFaces, String> {
        let d = tuile_wgpu::SteepFaces::default();
        let said = match self.steep_faces {
            None | Some(SteepFacesSpec::On(true)) => return Ok(d),
            Some(SteepFacesSpec::On(false)) => return Ok(tuile_wgpu::SteepFaces::OFF),
            Some(SteepFacesSpec::Stated(said)) => said,
        };
        tuile_wgpu::SteepFaces {
            from_deg: said.from.unwrap_or(d.from_deg),
            full_deg: said.full.unwrap_or(d.full_deg),
            blur_levels: said.blur.unwrap_or(d.blur_levels),
            grain: said.grain.unwrap_or(d.grain),
            grain_cells_m: [
                said.coarse.unwrap_or(d.grain_cells_m[0]),
                said.fine.unwrap_or(d.grain_cells_m[1]),
            ],
        }
        .checked()
        .map_err(|why| format!("steepFaces: {why}"))
    }

    /// The camera's ceiling these options state, held to the bounds an
    /// altitude is, or the sentence that says it is out of them.
    pub(crate) fn max_altitude(&self) -> Result<f64, String> {
        self.max_altitude
            .map(|m| {
                crate::start::checked("altitude", m)
                    .map_err(|why| why.replace("--altitude", "maxAltitude"))
            })
            .unwrap_or_else(|| Ok(tuile_camera::default_max_altitude()))
    }

    /// The lighting the viewer opens with: what the page said, else what
    /// the person last chose (`kept`), else off — as a desktop reads its
    /// flag, then its kept choice.
    pub(crate) fn lighting(
        &self,
        kept: impl FnOnce() -> Option<crate::lighting::Lighting>,
    ) -> crate::lighting::Lighting {
        crate::lighting::chosen(self.lighting, kept)
    }

    /// The scene's clock these options state, or the sentence that says
    /// which of them is wrong.
    pub(crate) fn clock(&self) -> Result<tuile_atmosphere::ClockSettings, String> {
        let rate = self.time_rate.map(|r| r.to_string());
        tuile_atmosphere::ClockSettings::parse(
            self.time.as_deref(),
            self.time_offset.as_deref(),
            rate.as_deref(),
        )
    }
}

/// A compression named as the flag names it: `off`, `auto`, `bc7`, `astc`.
fn compression<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<tuile_wgpu::ImageryCompression, D::Error> {
    let name = String::deserialize(d)?;
    tuile_wgpu::compression_named(&name).map_err(serde::de::Error::custom)
}

/// A lighting named as the flag names it: `off` or `on`. Left undefined, as
/// the package passes an option the host did not give, it is none.
fn lighting<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<crate::lighting::Lighting>, D::Error> {
    Option::<String>::deserialize(d)?
        .map(|name| crate::lighting::Lighting::named(&name))
        .transpose()
        .map_err(serde::de::Error::custom)
}

fn default_encode_level() -> u32 {
    tuile_wgpu::DEFAULT_ENCODE_LEVEL
}

fn encode_level<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let level = u32::deserialize(d)?;
    tuile_wgpu::encode_level_named(&level.to_string()).map_err(serde::de::Error::custom)
}

/// Which bottom corner the caption keeps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum CaptionSide {
    BottomLeft,
    #[default]
    BottomRight,
}

fn default_name() -> String {
    "Globe".to_owned()
}

fn yes() -> bool {
    true
}

/// Which numbers the session runs with: see `Profile::browser`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ProfileChoice {
    Desktop,
    Handheld,
}

/// Which graphics backend to draw with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum BackendChoice {
    /// WebGPU where the browser has it, WebGL2 otherwise.
    #[default]
    Auto,
    Webgpu,
    Webgl2,
}

impl BackendChoice {
    /// The backends the instance may choose from.
    pub(crate) fn backends(self) -> wgpu::Backends {
        match self {
            Self::Auto => wgpu::Backends::BROWSER_WEBGPU | wgpu::Backends::GL,
            Self::Webgpu => wgpu::Backends::BROWSER_WEBGPU,
            Self::Webgl2 => wgpu::Backends::GL,
        }
    }
}

/// Where the eye opens: degrees and metres, as the start flags speak.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ViewSpec {
    pub lon: f64,
    pub lat: f64,
    pub altitude: f64,
    #[serde(default)]
    pub heading: f64,
    #[serde(default = "straight_down")]
    pub pitch: f64,
}

fn straight_down() -> f64 {
    90.0
}

impl ViewSpec {
    /// The view, held to the same bounds as the flags.
    pub(crate) fn view(self) -> Result<StartView, String> {
        Ok(StartView {
            lon: crate::start::checked("lon", self.lon)?,
            lat: crate::start::checked("lat", self.lat)?,
            altitude: crate::start::checked("altitude", self.altitude)?,
            heading: crate::start::checked("heading", self.heading)?,
            pitch: crate::start::checked("pitch", self.pitch)?,
        })
    }
}

/// Where terrain and imagery come from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SourcesSpec {
    /// The catalog that resolves asset numbers to endpoints: the address of
    /// the proxy that holds its token. A page never holds one. Required only
    /// when some source is named by an asset number.
    #[serde(default)]
    pub catalog: Option<CatalogSpec>,
    pub terrain: TerrainSpec,
    pub imagery: Vec<LayerSpec>,
}

/// The catalog: the proxy that answers for it and holds its token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CatalogSpec {
    pub url: String,
}

/// The terrain: an asset of the catalog, by number, or quantized-mesh terrain
/// at the URL of its `layer.json` — `{ "asset": 1 }` or
/// `{ "url": "https://…/layer.json" }`, one or the other.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "TerrainFields", into = "TerrainFields")]
pub(crate) enum TerrainSpec {
    Asset(i64),
    Url(String),
}

/// The terrain's object as the page writes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TerrainFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    asset: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

impl TryFrom<TerrainFields> for TerrainSpec {
    type Error = String;

    fn try_from(fields: TerrainFields) -> Result<Self, String> {
        match (fields.asset, fields.url) {
            (Some(asset), None) => Ok(Self::Asset(asset)),
            (None, Some(url)) => Ok(Self::Url(url)),
            (Some(_), Some(_)) => {
                Err("`sources.terrain` gives both an `asset` and a `url`: give one".to_owned())
            }
            (None, None) => Err(
                "`sources.terrain` needs a catalog `asset` or the `url` of a layer.json".to_owned(),
            ),
        }
    }
}

impl From<TerrainSpec> for TerrainFields {
    fn from(spec: TerrainSpec) -> Self {
        match spec {
            TerrainSpec::Asset(asset) => Self {
                asset: Some(asset),
                url: None,
            },
            TerrainSpec::Url(url) => Self {
                asset: None,
                url: Some(url),
            },
        }
    }
}

/// One imagery layer: from the catalog by asset number, or from a URL
/// template.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LayerSpec {
    pub key: String,
    pub name: String,
    /// Whose pictures these are: kept on screen while the layer is.
    pub attribution: String,
    #[serde(default)]
    pub asset: Option<i64>,
    /// `https://…/{z}/{x}/{y}.png`.
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default)]
    pub scheme: Option<Grid>,
    #[serde(default)]
    pub max_level: Option<u32>,
    /// A template server's credential, sent with every tile — in the page's
    /// source, so a token that reads nothing but these tiles, limited by
    /// origin and rate by the server. Never printed.
    #[serde(default)]
    pub token: Option<Withheld>,
    /// The header the token goes in: `Authorization` (as `Bearer <token>`)
    /// unless the page names another. The server must allow it in its CORS
    /// answer.
    #[serde(default)]
    pub token_header: Option<String>,
    /// Where the token is handed out instead, renewed before it runs out
    /// and when the server refuses it, kept in memory only: a URL answering
    /// a JSON object (`tokenField`, with `expires_in` in seconds), allowed
    /// to the page's origin (CORS). A cookie cannot serve here: a page does
    /// not see the cookies another site sets.
    #[serde(default)]
    pub token_url: Option<String>,
    /// The JSON field of `tokenUrl`'s answer that holds the token.
    #[serde(default)]
    pub token_field: Option<String>,
    /// Another layer of the list its far tiles are drawn from: `None`, the
    /// default, substitutes nothing.
    #[serde(default)]
    pub substitute: Option<SubstituteSpec>,
}

/// A value a page gives that is never printed: a `Debug` that withholds it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Withheld(pub String);

impl std::fmt::Debug for Withheld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<withheld>")
    }
}

/// A layer's substitute: another layer of `sources.imagery`, by key, and
/// the fallback rule's numbers (defaults: a gap of 4, a level of
/// hysteresis). See `docs/explorations/imagery-layer-substitution.md`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SubstituteSpec {
    pub layer: String,
    #[serde(default)]
    pub gap: Option<u32>,
    #[serde(default)]
    pub hysteresis: Option<u32>,
}

/// The grid a template's tiles are cut on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Grid {
    Webmercator,
    Geographic,
}

impl SourcesSpec {
    /// The terrain, and the layers as the application lists them.
    ///
    /// A template layer has no catalog number, so it is given one the catalog
    /// never uses — negative, by its place in the list — which is what the
    /// worker's sources answer it by.
    ///
    /// The catalog is asked for only when some source is named by its number:
    /// a terrain at a URL under template layers needs none.
    pub(crate) fn choices(&self) -> Result<(TerrainChoice, Vec<ImageryChoice>), String> {
        if self.needs_catalog() {
            self.catalog_base()?;
        }
        if self.imagery.is_empty() {
            return Err("`sources.imagery` lists no layer".to_owned());
        }
        let mut layers = Vec::with_capacity(self.imagery.len());
        for (index, layer) in self.imagery.iter().enumerate() {
            if layer.token_url.is_some() != layer.token_field.is_some() {
                return Err(format!(
                    "imagery {:?}: `tokenUrl` and `tokenField` go together",
                    layer.key
                ));
            }
            if layer.token_url.is_some() && layer.token.is_some() {
                return Err(format!(
                    "imagery {:?}: a `token` or a `tokenUrl`, not both",
                    layer.key
                ));
            }
            if let Some(url) = &layer.token_url {
                crate::open::absolute_url(&format!("imagery {:?}: `tokenUrl`", layer.key), url)?;
            }
            if layer.template.is_none()
                && (layer.token.is_some()
                    || layer.token_header.is_some()
                    || layer.token_url.is_some())
            {
                return Err(format!(
                    "imagery {:?}: `token` and `tokenHeader` go with a `template` only",
                    layer.key
                ));
            }
            if layer.token.as_ref().is_some_and(|t| t.0.trim().is_empty()) {
                return Err(format!("imagery {:?}: `token` is empty", layer.key));
            }
            let asset = match (&layer.asset, &layer.template) {
                (Some(asset), None) if *asset >= 0 => *asset,
                (None, Some(template)) => {
                    crate::open::check_template(&format!("imagery {:?}:", layer.key), template)?;
                    template_asset(index)
                }
                _ => {
                    return Err(format!(
                        "imagery {:?}: give either a catalog `asset` or a `template`",
                        layer.key
                    ))
                }
            };
            if layers.iter().any(|l: &ImageryChoice| l.key == layer.key) {
                return Err(format!("imagery {:?} is listed twice", layer.key));
            }
            layers.push(ImageryChoice::new(
                &layer.key,
                &layer.name,
                asset,
                &layer.attribution,
            ));
        }
        // A substitute is another layer of the list, by its key.
        for (i, layer) in self.imagery.iter().enumerate() {
            let Some(spec) = &layer.substitute else {
                continue;
            };
            let of = layers
                .iter()
                .find(|l| l.key == spec.layer)
                .cloned()
                .ok_or_else(|| {
                    format!(
                        "imagery {:?}: its substitute {:?} is not a layer of the list",
                        layer.key, spec.layer
                    )
                })?;
            if of.key == layer.key {
                return Err(format!(
                    "imagery {:?} cannot stand in for itself",
                    layer.key
                ));
            }
            let choice = layers[i]
                .clone()
                .with_substitute(crate::embed::SubstituteChoice {
                    asset: of.asset,
                    cache: of.cache.clone(),
                    gap: spec.gap.unwrap_or(tuile_core::budget::FallbackRule::GAP),
                    hysteresis: spec
                        .hysteresis
                        .unwrap_or(tuile_core::budget::FallbackRule::HYSTERESIS),
                });
            choice
                .fallbacks()
                .validate()
                .map_err(|e| format!("imagery {:?}: {e}", layer.key))?;
            layers[i] = choice;
        }
        let terrain = match &self.terrain {
            TerrainSpec::Asset(asset) => TerrainChoice {
                asset: *asset,
                cache: format!("terrain-{asset}"),
            },
            TerrainSpec::Url(url) => {
                crate::open::absolute_url("`sources.terrain.url`", url)?;
                TerrainChoice::at_url(url)
            }
        };
        Ok((terrain, layers))
    }

    /// Whether some source is named by a catalog's asset number.
    pub(crate) fn needs_catalog(&self) -> bool {
        matches!(self.terrain, TerrainSpec::Asset(_))
            || self.imagery.iter().any(|l| l.asset.is_some())
    }

    /// The terrain's `layer.json`, when it is named by its address.
    pub(crate) fn terrain_url(&self) -> Option<&str> {
        match &self.terrain {
            TerrainSpec::Url(url) => Some(url),
            TerrainSpec::Asset(_) => None,
        }
    }

    /// The template layer an asset number stands for, if it is one.
    pub(crate) fn template_of(&self, asset: i64) -> Option<&LayerSpec> {
        let index = usize::try_from(-1 - asset).ok()?;
        self.imagery.get(index).filter(|l| l.template.is_some())
    }

    /// The catalog proxy's address, ending in `/` so that the catalog's
    /// paths are read under it.
    pub(crate) fn catalog_base(&self) -> Result<url::Url, String> {
        let Some(url) = self.catalog.as_ref().map(|c| c.url.as_str()) else {
            return Err("a source is named by a catalog asset number: \
                 `sources.catalog.url` is required (or name the terrain by `url` \
                 and the imagery by `template`)"
                .to_owned());
        };
        let mut base = url::Url::parse(url).map_err(|e| format!("catalog url {url:?}: {e}"))?;
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        Ok(base)
    }
}

impl LayerSpec {
    /// The grid a template layer's tiles are cut on, as deep as the page
    /// says they go.
    pub(crate) fn tiling(&self) -> tuile_core::raster::TilingScheme {
        crate::open::template_tiling(self.scheme == Some(Grid::Geographic), self.max_level)
    }

    /// The header a template layer's credential goes in.
    pub(crate) fn credential_header(&self) -> &str {
        self.token_header
            .as_deref()
            .unwrap_or(tuile_core::fetch::Credential::AUTHORIZATION)
    }

    /// The credential a template layer's tiles are asked with, if any.
    pub(crate) fn credential(&self) -> Option<tuile_core::fetch::Credential> {
        let token = self.token.as_ref()?;
        let header = self
            .token_header
            .as_deref()
            .unwrap_or(tuile_core::fetch::Credential::AUTHORIZATION);
        Some(tuile_core::fetch::Credential::under(header, &token.0))
    }
}

/// The asset number of the template layer at `index`.
fn template_asset(index: usize) -> i64 {
    -1 - i64::try_from(index).unwrap_or(i64::MAX - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(json: &str) -> Result<Options, String> {
        serde_json::from_str(json).map_err(|e| e.to_string())
    }

    const CATALOG: &str = r#"{
        "name": "Atlas",
        "profile": "desktop",
        "sources": {
            "catalog": { "url": "https://tiles.test/catalog" },
            "terrain": { "asset": 1 },
            "imagery": [
                { "key": "aerial", "name": "Aerial", "attribution": "© survey", "asset": 2 },
                { "key": "streets", "name": "Streets", "attribution": "© maps",
                  "template": "https://tiles.test/{z}/{x}/{y}.png", "scheme": "webmercator" }
            ]
        }
    }"#;

    /// The corner's indicator is drawn unless the page says it has its own.
    #[test]
    fn a_page_may_leave_the_refining_indicator_out() {
        assert!(options(CATALOG).expect("a page").refining_indicator);
        let said = CATALOG.replacen('{', "{ \"refiningIndicator\": false,", 1);
        assert!(!options(&said).expect("a page").refining_indicator);
    }

    /// A template layer takes a token, under the header the page names, as
    /// another layer's substitute; the token is never printed, and goes
    /// with a template only.
    #[test]
    fn a_template_layer_takes_a_token() {
        const PAGE: &str = r#"{
            "name": "Atlas",
            "profile": "desktop",
            "sources": {
                "catalog": { "url": "https://tiles.test/catalog" },
                "terrain": { "asset": 1 },
                "imagery": [
                    { "key": "aerial", "name": "Aerial", "attribution": "© survey", "asset": 2,
                      "substitute": { "layer": "coarse" } },
                    { "key": "coarse", "name": "Coarse", "attribution": "© survey",
                      "template": "https://tiles.test/{z}/{x}/{y}.webp", "maxLevel": 18,
                      "token": "s3cr3t-tiles", "tokenHeader": "X-Tile-Token" }
                ]
            }
        }"#;
        let o = options(PAGE).expect("valid");
        let (_, layers) = o.sources.choices().expect("valid");
        let sub = layers[0].substitute.clone().expect("a substitute");
        assert_eq!(sub.asset, layers[1].asset);
        let coarse = o.sources.template_of(layers[1].asset).expect("a template");
        let credential = coarse.credential().expect("a credential");
        assert_eq!(credential.header(), "X-Tile-Token");
        assert_eq!(credential.expose(), "s3cr3t-tiles");
        assert!(!format!("{o:?}").contains("s3cr3t"), "the token printed");
        let bearer = PAGE.replace(r#", "tokenHeader": "X-Tile-Token""#, "");
        let o = options(&bearer).expect("valid");
        let (_, layers) = o.sources.choices().expect("valid");
        let coarse = o.sources.template_of(layers[1].asset).expect("a template");
        assert_eq!(
            coarse.credential().expect("bearer").expose(),
            "Bearer s3cr3t-tiles"
        );
        let misplaced = PAGE.replace(r#""asset": 2,"#, r#""asset": 2, "token": "x","#);
        let e = options(&misplaced)
            .expect("parsed")
            .sources
            .choices()
            .expect_err("misplaced");
        assert!(
            e.contains("`template` only") && !e.contains("s3cr3t"),
            "{e}"
        );
    }

    /// A template layer's token may be handed out by a JSON issuer, renewed
    /// in memory; with its field, never with a `token`.
    #[test]
    fn a_template_layer_names_its_token_issuer() {
        const PAGE: &str = r#"{
            "name": "Atlas",
            "profile": "desktop",
            "sources": {
                "terrain": { "url": "https://tiles.test/layer.json" },
                "imagery": [
                    { "key": "far", "name": "Far", "attribution": "©",
                      "template": "https://tiles.test/{z}/{x}/{y}.webp",
                      "tokenUrl": "https://tiles.test/visitor", "tokenField": "token",
                      "tokenHeader": "X-Tile-Token" }
                ]
            }
        }"#;
        let o = options(PAGE).expect("valid");
        let (_, layers) = o.sources.choices().expect("valid");
        let far = o.sources.template_of(layers[0].asset).expect("a template");
        assert_eq!(far.token_url.as_deref(), Some("https://tiles.test/visitor"));
        assert_eq!(far.credential_header(), "X-Tile-Token");
        assert!(far.credential().is_none(), "no token given once");
        for wrong in [
            PAGE.replace(r#", "tokenField": "token""#, ""),
            PAGE.replace(
                r#""tokenField": "token","#,
                r#""tokenField": "token", "token": "x","#,
            ),
        ] {
            let o = options(&wrong).expect("parsed");
            assert!(o.sources.choices().is_err(), "{wrong}");
        }
        assert!(options(&PAGE.replace("tokenField", "tokenCookie")).is_err());
    }

    /// Catalog layers keep their numbers, template layers get numbers the
    /// catalog never uses, and the worker finds each template by its number.
    #[test]
    fn layers_from_a_catalog_and_from_templates() {
        let o = options(CATALOG).expect("valid");
        let (terrain, layers) = o.sources.choices().expect("valid");
        assert_eq!(terrain.asset, 1);
        assert_eq!(layers[0].asset, 2);
        assert!(layers[1].asset < 0);
        assert_eq!(layers[1].attribution, "© maps");
        let template = o.sources.template_of(layers[1].asset).expect("a template");
        assert_eq!(template.key, "streets");
        assert!(o.sources.template_of(layers[0].asset).is_none());
        assert!(o.sources.template_of(-99).is_none());
        assert!(o.ui, "the controls are on unless the page says otherwise");
        assert_eq!(o.attribution, CaptionSide::BottomRight);
        assert!(o.show_unsupported_message && o.remember_view);
        assert_eq!(o.backend, BackendChoice::Auto);
        assert_eq!(o.profile, ProfileChoice::Desktop);
        assert_eq!(
            o.imagery_compression,
            tuile_wgpu::ImageryCompression::Off,
            "compression is off unless the page asks"
        );
        assert_eq!(o.lighting, None, "the page said nothing of the lighting");
        assert_eq!(
            o.lighting(|| None),
            crate::lighting::Lighting::Off,
            "the ground is unlit unless the page or the person asks"
        );
        assert_eq!(
            template.tiling(),
            tuile_core::raster::TilingScheme::web_mercator()
        );
        assert_eq!(
            o.sources.catalog_base().map(String::from).as_deref(),
            Ok("https://tiles.test/catalog/"),
            "a base the catalog's paths are read under"
        );
    }

    /// A key-value tile service's template — its placeholders in the query
    /// string, beside fixed parameters — listed with catalog layers resolves
    /// as a template on its own grid, as deep as it says, and the catalog
    /// layers keep their numbers: the web page's open French
    /// orthophotography beside its catalog imagery.
    #[test]
    fn a_key_value_template_layer_resolves_beside_catalog_layers() {
        const PAGE: &str = r#"{
            "name": "Atlas",
            "profile": "desktop",
            "sources": {
                "catalog": { "url": "https://tiles.test/catalog" },
                "terrain": { "asset": 1 },
                "imagery": [
                    { "key": "aerial", "name": "Aerial", "attribution": "© survey", "asset": 2 },
                    { "key": "ortho", "name": "Ortho", "attribution": "© open",
                      "template": "https://tiles.test/wmts?SERVICE=WMTS&TILEMATRIXSET=PM&TILEMATRIX={z}&TILEROW={y}&TILECOL={x}&FORMAT=image/jpeg",
                      "scheme": "webmercator", "maxLevel": 19 }
                ]
            }
        }"#;
        let o = options(PAGE).expect("valid");
        let (_, layers) = o.sources.choices().expect("valid");
        assert_eq!(layers[0].asset, 2);
        assert!(layers[1].asset < 0, "a number the catalog never uses");
        let ortho = o.sources.template_of(layers[1].asset).expect("a template");
        assert_eq!(ortho.key, "ortho");
        assert_eq!(ortho.tiling().maximum_level, 19);
        assert_eq!(
            ortho.tiling(),
            tuile_core::raster::TilingScheme {
                maximum_level: 19,
                ..tuile_core::raster::TilingScheme::web_mercator()
            }
        );
    }

    /// A layer names another of the list as its substitute — a catalog
    /// asset or a template alike — with the rule's numbers; a layer
    /// without one has none, and an unknown key is refused. The web reads
    /// the same `ImageryChoice` the desktop does, so the session it runs is
    /// the same.
    #[test]
    fn a_layer_names_its_substitute() {
        let with = CATALOG.replace(
            r#""asset": 2 }"#,
            r#""asset": 2, "substitute": { "layer": "streets", "gap": 3 } }"#,
        );
        let o = options(&with).expect("valid");
        let (_, layers) = o.sources.choices().expect("valid");
        let sub = layers[0].substitute.clone().expect("a substitute");
        assert_eq!(sub.asset, layers[1].asset, "the template's number");
        assert_eq!((sub.gap, sub.hysteresis), (3, 1));
        assert_eq!(
            layers[0].fallbacks().to_query(),
            "layer=0&gap=3&hysteresis=1"
        );
        assert!(layers[1].fallbacks().is_none());
        let unknown = with.replace(r#""layer": "streets""#, r#""layer": "nowhere""#);
        assert!(options(&unknown)
            .expect("parses")
            .sources
            .choices()
            .is_err());
        let (_, plain) = options(CATALOG)
            .expect("valid")
            .sources
            .choices()
            .expect("valid");
        assert!(
            plain.iter().all(|l| l.substitute.is_none()),
            "none by default"
        );
    }

    /// Every option the package documents reaches Rust as it was given.
    #[test]
    fn every_option_is_read() {
        let o = options(
            r#"{
            "name": "Atlas", "profile": "handheld", "deviceMemory": 4, "backend": "webgl2",
            "ui": false, "view": { "lon": 6.86, "lat": 45.83, "altitude": 6000 },
            "attribution": "bottom-left", "showUnsupportedMessage": false, "rememberView": false,
            "decodeWorkers": 0, "imageryCompression": "astc",
            "gpuMemoryMib": 6144, "pictures": true, "airToggle": false,
            "sources": {
                "catalog": { "url": "https://catalog.test/" },
                "terrain": { "asset": 7 },
                "imagery": [{ "key": "s", "name": "S", "attribution": "©", "template":
                    "https://t.test/{z}/{x}/{y}.jpg", "scheme": "geographic", "maxLevel": 12 }]
            }}"#,
        )
        .expect("valid");
        assert_eq!(o.name, "Atlas");
        assert_eq!(o.profile, ProfileChoice::Handheld);
        assert_eq!(o.device_memory, Some(4.0));
        assert_eq!(o.backend, BackendChoice::Webgl2);
        assert!(!o.ui);
        assert_eq!(o.attribution, CaptionSide::BottomLeft);
        assert!(!o.show_unsupported_message);
        assert!(!o.remember_view);
        assert_eq!(o.decode_workers, Some(0));
        assert_eq!(o.gpu_memory_mib, Some(6144));
        assert!(o.pictures);
        assert!(!o.air_toggle);
        assert_eq!(
            o.imagery_compression,
            tuile_wgpu::ImageryCompression::Format(tuile_core::texels::BlockFormat::Astc4x4)
        );
        let view = o.view.expect("a view").view().expect("in bounds");
        assert_eq!((view.heading, view.pitch), (0.0, 90.0));
        assert_eq!(
            String::from(o.sources.catalog_base().expect("a url")),
            "https://catalog.test/"
        );
        let tiling = o.sources.imagery[0].tiling();
        assert_eq!(
            tiling.projection,
            tuile_core::raster::TilingScheme::geographic().projection
        );
        assert_eq!(tiling.maximum_level, 12);
        assert_eq!(o.sources.imagery[0].scheme, Some(Grid::Geographic));
        assert_ne!(
            BackendChoice::Webgpu.backends(),
            BackendChoice::Webgl2.backends()
        );
    }

    /// Each compression the package documents reads as the flag's; anything
    /// else is refused, naming the four.
    /// The scene's clock, as the flags give it: the present in real time by
    /// default, or a start, an offset and a rate; a wrong one refused.
    #[test]
    fn the_max_altitude_is_an_altitude() {
        let with = |extra: &str| {
            options(&CATALOG.replacen(
                r#""name": "Atlas","#,
                &format!(r#""name": "Atlas", {extra}"#),
                1,
            ))
            .expect("valid")
            .max_altitude()
        };
        assert_eq!(
            options(CATALOG).expect("valid").max_altitude(),
            Ok(tuile_camera::default_max_altitude())
        );
        assert_eq!(with(r#""maxAltitude": 500000,"#), Ok(500_000.0));
        let why = with(r#""maxAltitude": 0,"#).expect_err("out of bounds");
        assert!(why.contains("maxAltitude"), "{why}");
    }

    /// A page's `steepFaces` is `false`, or the numbers it changes, and what
    /// cannot be drawn or is not known is refused.
    #[test]
    fn the_steep_faces_are_read_as_the_flag_reads_them() {
        use tuile_wgpu::SteepFaces;
        let read = |value: &str| {
            options(&CATALOG.replacen(
                r#""name": "Atlas","#,
                &format!(r#""name": "Atlas", "steepFaces": {value},"#),
                1,
            ))
        };
        let with = |value: &str| read(value).expect("valid").steep_faces();
        let left_out = options(CATALOG).expect("valid").steep_faces();
        assert_eq!(left_out, Ok(SteepFaces::default()));
        assert_eq!(with("true"), Ok(SteepFaces::default()));
        assert_eq!(with("false"), Ok(SteepFaces::OFF));
        assert_eq!(
            with(r#"{ "blur": 2, "coarse": 8 }"#),
            Ok(SteepFaces {
                blur_levels: 2.0,
                grain_cells_m: [8.0, 1.0],
                ..SteepFaces::default()
            })
        );
        let why = with(r#"{ "grain": 7 }"#).expect_err("out of bounds");
        assert!(why.contains("steepFaces"), "{why}");
        assert!(read(r#"{ "tint": 1 }"#).is_err(), "an unknown key");
    }

    /// A page's `tilesetFilter` states the tilesets' filter as
    /// `--tileset-filter` does: the law's for what it leaves out, and
    /// refused, in the option's own name, when a number is not above zero.
    #[test]
    fn the_tileset_filter_is_read_as_the_flag_reads_it() {
        let with = |extra: &str| {
            options(&CATALOG.replacen(
                r#""name": "Atlas","#,
                &format!(r#""name": "Atlas", {extra}"#),
                1,
            ))
            .expect("valid")
            .tileset_filter()
        };
        assert_eq!(
            options(CATALOG).expect("valid").tileset_filter(),
            Ok(tuile_atmosphere::baked::BakedFilter::default())
        );
        assert_eq!(
            with(r#""tilesetFilter": { "brightness": 0.8, "pivot": 0.2 },"#),
            Ok(tuile_atmosphere::baked::BakedFilter {
                brightness: Some(0.8),
                contrast: None,
                pivot: Some(0.2),
            })
        );
        let why = with(r#""tilesetFilter": { "contrast": 0 },"#).expect_err("not above zero");
        assert!(why.contains("tilesetFilter"), "{why}");
        assert!(
            options(&CATALOG.replacen(
                r#""name": "Atlas","#,
                r#""name": "Atlas", "tilesetFilter": { "gain": 2 },"#,
                1,
            ))
            .is_err(),
            "an unknown key is refused"
        );
    }

    #[test]
    fn the_clock_is_read_as_the_flags_read_it() {
        let with = |extra: &str| {
            options(&CATALOG.replacen(
                r#""name": "Atlas","#,
                &format!(r#""name": "Atlas", {extra}"#),
                1,
            ))
            .expect("valid")
            .clock()
        };
        let none = options(CATALOG).expect("valid").clock();
        assert_eq!(none, Ok(tuile_atmosphere::ClockSettings::default()));
        let set =
            with(r#""time": "sunset", "timeOffset": "-30m", "timeRate": 30,"#).expect("valid");
        assert_eq!(set.start, tuile_atmosphere::Start::Sunset);
        assert_eq!((set.offset, set.rate), (-1800.0, 30.0));
        assert!(with(r#""time": "teatime","#).is_err());
    }

    /// `lighting` is `off` or `on`; the page's word wins over the person's
    /// last choice, which wins over off — the desktop's order, flag first.
    #[test]
    fn lighting_is_named_and_off_by_default() {
        use crate::lighting::Lighting;
        let with = |value: &str| {
            options(&CATALOG.replacen(
                r#""name": "Atlas","#,
                &format!(r#""name": "Atlas", "lighting": {value},"#),
                1,
            ))
        };
        let on = || Some(Lighting::On);
        let none = || None;
        assert_eq!(with(r#""on""#).expect("on").lighting(none), Lighting::On);
        assert_eq!(with(r#""OFF""#).expect("off").lighting(on), Lighting::Off);
        assert_eq!(with("null").expect("null").lighting(none), Lighting::Off);
        let page = options(CATALOG).expect("valid");
        assert_eq!(page.lighting(on), Lighting::On, "the last choice");
        assert_eq!(page.lighting(none), Lighting::Off);
        let refused = with(r#""dim""#).expect_err("not a lighting");
        assert!(refused.contains("on or off"), "{refused}");
        assert!(with("true").is_err());
    }

    #[test]
    fn imagery_compression_is_named() {
        use tuile_core::texels::BlockFormat;
        use tuile_wgpu::ImageryCompression;
        let with = |value: &str| {
            options(&CATALOG.replacen(
                r#""name": "Atlas","#,
                &format!(r#""name": "Atlas", "imageryCompression": {value},"#),
                1,
            ))
        };
        for (value, wanted) in [
            (r#""off""#, ImageryCompression::Off),
            (r#""auto""#, ImageryCompression::Auto),
            (r#""bc7""#, ImageryCompression::Format(BlockFormat::Bc7)),
            (
                r#""ASTC""#,
                ImageryCompression::Format(BlockFormat::Astc4x4),
            ),
        ] {
            assert_eq!(
                with(value).expect(value).imagery_compression,
                wanted,
                "{value}"
            );
        }
        let refused = with(r#""etc2""#).expect_err("not a compression");
        assert!(refused.contains("off, auto, bc7, astc"), "{refused}");
        assert!(with("true").is_err());
    }

    /// `imageryEncodeLevel` is a number from 0 to the encoder's highest; the
    /// default level when left out.
    #[test]
    fn imagery_encode_level_is_a_number() {
        let with = |value: &str| {
            options(&CATALOG.replacen(
                r#""name": "Atlas","#,
                &format!(r#""name": "Atlas", "imageryEncodeLevel": {value},"#),
                1,
            ))
        };
        assert_eq!(
            options(CATALOG).expect("valid").imagery_encode_level,
            tuile_wgpu::DEFAULT_ENCODE_LEVEL
        );
        assert_eq!(with("1").expect("1").imagery_encode_level, 1);
        assert_eq!(with("4").expect("4").imagery_encode_level, 4);
        for bad in ["5", "-1", "1.5", r#""high""#] {
            assert!(with(bad).is_err(), "{bad}");
        }
    }

    /// What a host can get wrong is refused in a sentence that names it.
    #[test]
    fn a_wrong_source_is_named() {
        let mut o = options(CATALOG).expect("valid");
        o.sources.imagery[0].template = Some("https://x/{z}/{x}/{y}".into());
        assert!(o.sources.choices().unwrap_err().contains("\"aerial\""));
        o.sources.imagery[0].template = None;
        o.sources.imagery[1].template = Some("https://x/tile.png".into());
        assert!(o.sources.choices().unwrap_err().contains("{z}"));
        o.sources.imagery.clear();
        assert!(o.sources.choices().is_err());
        let mut o = options(CATALOG).expect("valid");
        o.sources.catalog = None;
        assert!(o.sources.choices().unwrap_err().contains("catalog"));
        let mut o = options(CATALOG).expect("valid");
        o.sources.imagery[1].key = "aerial".into();
        assert!(o.sources.choices().unwrap_err().contains("twice"));
        assert!(options(
            r#"{"profile":"desktop","sources":{"terrain":{"asset":1},"imagery":[]},"tokn":"x"}"#
        )
        .unwrap_err()
        .contains("tokn"));
    }

    /// A terrain named by its `layer.json` under template layers needs no
    /// catalog; the worker is handed the same spec it was given.
    #[test]
    fn a_terrain_at_a_url_needs_no_catalog() {
        let o = options(
            r#"{"profile":"desktop","sources":{
                "terrain": { "url": "http://127.0.0.1:8092/terrain/layer.json" },
                "imagery": [{ "key": "relief", "name": "Relief", "attribution": "synthetic",
                    "template": "http://127.0.0.1:8092/imagery/{z}/{x}/{y}.png",
                    "scheme": "geographic", "maxLevel": 15 }]
            }}"#,
        )
        .expect("valid");
        assert!(!o.sources.needs_catalog());
        let (terrain, layers) = o.sources.choices().expect("no catalog is needed");
        assert_eq!(
            terrain,
            TerrainChoice::at_url("http://127.0.0.1:8092/terrain/layer.json")
        );
        assert_eq!(
            o.sources.terrain_url(),
            Some("http://127.0.0.1:8092/terrain/layer.json")
        );
        assert!(layers[0].asset < 0);
        assert_eq!(o.sources.imagery[0].tiling().maximum_level, 15);
        // What the page posts to the worker reads back as the same spec.
        let posted = serde_json::to_string(&o.sources).expect("serialisable");
        assert!(posted.contains(r#""terrain":{"url":"#), "{posted}");
        let read: SourcesSpec = serde_json::from_str(&posted).expect("readable");
        assert_eq!(read, o.sources);
    }

    /// An asset number without a catalog, a terrain with both or neither of
    /// its two names, and an address that is not one: each refused in a
    /// sentence that says what to give.
    #[test]
    fn a_wrong_terrain_is_named() {
        let asset_without_catalog = options(
            r#"{"profile":"desktop","sources":{"terrain":{"asset":1},
                "imagery":[{"key":"a","name":"A","attribution":"©",
                "template":"https://t.test/{z}/{x}/{y}.png"}]}}"#,
        )
        .expect("readable");
        let why = asset_without_catalog.sources.choices().unwrap_err();
        assert!(why.contains("`sources.catalog.url` is required"), "{why}");
        let imagery_asset_without_catalog = options(
            r#"{"profile":"desktop","sources":{"terrain":{"url":"https://t.test/layer.json"},
                "imagery":[{"key":"a","name":"A","attribution":"©","asset":2}]}}"#,
        )
        .expect("readable");
        assert!(imagery_asset_without_catalog
            .sources
            .choices()
            .unwrap_err()
            .contains("catalog"));
        let both = options(
            r#"{"profile":"desktop","sources":{"terrain":{"asset":1,"url":"https://t.test/layer.json"},"imagery":[]}}"#,
        )
        .unwrap_err();
        assert!(both.contains("give one"), "{both}");
        let neither =
            options(r#"{"profile":"desktop","sources":{"terrain":{},"imagery":[]}}"#).unwrap_err();
        assert!(neither.contains("layer.json"), "{neither}");
        let unknown = options(
            r#"{"profile":"desktop","sources":{"terrain":{"href":"https://t.test/layer.json"},"imagery":[]}}"#,
        )
        .unwrap_err();
        assert!(unknown.contains("href"), "{unknown}");
        let relative = options(
            r#"{"profile":"desktop","sources":{"terrain":{"url":"terrain/layer.json"},
                "imagery":[{"key":"a","name":"A","attribution":"©",
                "template":"https://t.test/{z}/{x}/{y}.png"}]}}"#,
        )
        .expect("readable");
        assert!(relative
            .sources
            .choices()
            .unwrap_err()
            .contains("not a URL"));
    }

    /// A view is held to the flags' bounds; the backend choice maps to the
    /// instance's backends.
    #[test]
    fn views_and_backends() {
        let view = ViewSpec {
            lon: 6.86,
            lat: 45.83,
            altitude: 6000.0,
            heading: 120.0,
            pitch: 25.0,
        };
        assert_eq!(view.view().expect("in bounds").lat, 45.83);
        assert!(ViewSpec { lat: 95.0, ..view }.view().is_err());
        assert_eq!(BackendChoice::Webgl2.backends(), wgpu::Backends::GL);
        assert!(BackendChoice::Auto
            .backends()
            .contains(wgpu::Backends::BROWSER_WEBGPU | wgpu::Backends::GL));
    }

    /// A page offers tilesets by asset number: off unless it says `on`, or
    /// the last session left them on — and none by default, the viewer as
    /// it was before tilesets existed.
    #[test]
    fn tilesets_are_offered_off_unless_on() {
        let o = options(CATALOG).expect("valid");
        assert!(o.tilesets.is_empty());
        let (offered, on) = TilesetSpec::choose(&o.tilesets, &[2275207]);
        assert!(
            offered.is_empty() && on.is_empty(),
            "nothing offered, nothing on"
        );

        let page = CATALOG.replacen(
            "\"profile\"",
            r#""tilesets": [{ "asset": 2275207, "name": "Photorealistic 3D Tiles" },
                            { "asset": 96188, "footprint":
                              [[6.88, 45.87], [6.89, 45.87], [6.89, 45.88], [6.88, 45.88]] }],
               "profile""#,
            1,
        );
        let o = options(&page).expect("valid");
        let (offered, on) = TilesetSpec::choose(&o.tilesets, &[]);
        let names: Vec<&str> = offered.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Photorealistic 3D Tiles", "3D Tiles 96188"]);
        assert_eq!(offered[0].footprint, None);
        assert_eq!(offered[1].footprint.map(|c| c[2]), Some([6.89, 45.88]));
        assert!(on.is_empty(), "off by default");
        let (_, on) = TilesetSpec::choose(&o.tilesets, &[96188, 5]);
        assert_eq!(on, vec![96188], "the last session's, among those offered");

        let asked = page.replacen("\"asset\": 96188,", "\"asset\": 96188, \"on\": true,", 1);
        let o = options(&asked).expect("valid");
        assert_eq!(TilesetSpec::choose(&o.tilesets, &[2275207]).1, vec![96188]);
        assert!(
            options(&page.replacen("\"asset\": 96188", "\"asset\": 96188, \"x\": 1", 1)).is_err()
        );
    }

    /// A page's telemetry: off unless given, read into the one
    /// configuration, its headers never printed.
    #[test]
    fn telemetry_options() {
        let o = options(CATALOG).expect("valid");
        assert!(
            o.telemetry.is_none(),
            "nothing is sent unless the page says"
        );
        let with = CATALOG.replacen(
            r#""name": "Atlas","#,
            r#""name": "Atlas", "telemetry": {
                "endpoint": "https://collector.example/otlp/",
                "headers": { "Authorization": "Bearer s3cret" },
                "attributes": { "deployment.environment": "demo" },
                "intervalSeconds": 30
            },"#,
            1,
        );
        let o = options(&with).expect("valid");
        let t = o.telemetry.expect("telemetry");
        assert!(!format!("{t:?}").contains("s3cret"));
        let config = t.config().expect("a configuration");
        assert_eq!(
            config.endpoint.as_deref(),
            Some("https://collector.example/otlp")
        );
        assert_eq!(config.interval, std::time::Duration::from_secs(30));
        assert_eq!(config.headers.expose().len(), 1);
        let bad = TelemetryOptions {
            endpoint: "https://collector.example/otlp?token=s3cret".into(),
            ..t.clone()
        };
        let e = bad.config().expect_err("a token in the URL");
        assert!(
            e.starts_with("telemetry.endpoint") && !e.contains("s3cret"),
            "{e}"
        );
        let zero = TelemetryOptions {
            interval_seconds: Some(0),
            ..t
        };
        assert!(zero.config().is_err());
    }
}
