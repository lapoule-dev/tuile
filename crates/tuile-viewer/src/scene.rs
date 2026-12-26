// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A scene document, opened by the viewer: the one entry every front end
//! (a window, a terminal, a headless run, a page) reads a scene through.
//!
//! [`open`] reads a document in either notation (`tuile_scene`), compiles
//! it and says what it asks of the viewer in the viewer's own terms: where
//! the eye starts ([`Eye`]), the clock ([`ClockSettings`]), the air and the
//! look ([`AtmosphereParams`], [`LookTuning`]), the relief ([`GroundFrom`]),
//! the imagery ([`Imagery`]) and the 3D Tiles ([`Tileset`]). Each is then
//! handed to what the viewer already has for it — the start view, the
//! clock's settings, the air's tuning, the configuration's sources, the
//! tilesets' switches — never to a second path of its own.
//!
//! What a document says and this viewer cannot honour yet is **refused, by
//! name** ([`Refusal`]): the node, and what the viewer lacks. Nothing a
//! scene says is dropped in silence, so a scene that opens is drawn as it
//! says. What it leaves out stays the viewer's: the person's choices, the
//! flags, the host's sources.

use tuile_atmosphere::{AtmosphereParams, ClockSettings, LookTuning};
use tuile_scene::compile::{Composition, ResolvedAtmosphere, ResolvedExposure, ResolvedSun};
use tuile_scene::sky::Ephemeris;
use tuile_scene::{At, Document, Layer, Provider, ResolvedScene, Scheme, Switch};

pub use tuile_scene::Notation;

/// What a scene asks of the viewer.
#[derive(Debug, Clone, PartialEq)]
pub struct Opened {
    /// The document's digest, `sha256:<hex>`: the scene, whatever its
    /// notation, spacing or key order.
    pub digest: String,
    /// Where the eye starts; `None` leaves it to the viewer.
    pub view: Option<Eye>,
    /// The scene's clock; `None` when the document says nothing of time.
    pub clock: Option<ClockSettings>,
    /// The medium of the air; `None` when the document states no
    /// atmosphere, which leaves the viewer's own.
    pub air: Option<AtmosphereParams>,
    /// The look's values the document states; the rest unset.
    pub look: LookTuning,
    /// Which of the look's values the document states: an exposure stated
    /// `auto` is the engine's own, whatever the viewer was tuned with.
    pub look_stated: LookStated,
    /// Whether the document states an atmosphere or a look: the ground is
    /// then drawn lit, the air over it, as the scene asks.
    pub lit: bool,
    /// The relief; `None` is the viewer's own.
    pub ground: Option<GroundFrom>,
    /// The imagery layer; `None` is the viewer's own.
    pub imagery: Option<Imagery>,
    /// The 3D Tiles over the globe, in the document's order.
    pub tilesets: Vec<Tileset>,
}

/// Which of the look's values a document states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LookStated {
    pub exposure_ev: bool,
    pub contrast: bool,
    pub saturation: bool,
}

impl Opened {
    /// The viewer's air, tuned as the scene says: its medium in place of
    /// the viewer's, and each value of the look it states. What the scene
    /// leaves out stays as the viewer was tuned (its defaults, or the
    /// `TUILE_AIR_*` values of a desktop's environment).
    pub fn tune(&self, air: &mut tuile_atmosphere::AirTuning) {
        if let Some(params) = self.air {
            air.params = params;
        }
        let stated = self.look_stated;
        if stated.exposure_ev {
            air.look.exposure_ev = self.look.exposure_ev;
        }
        if stated.contrast {
            air.look.contrast = self.look.contrast;
        }
        if stated.saturation {
            air.look.saturation = self.look.saturation;
        }
    }
}

/// The eye, in the units the viewer's start view takes: degrees and metres
/// above the ellipsoid, `f64`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Eye {
    pub lon: f64,
    pub lat: f64,
    pub altitude: f64,
    /// Degrees clockwise from north.
    pub heading: f64,
    /// Degrees below the horizon; 90 looks straight down.
    pub pitch: f64,
}

/// An asset of an asset service, by the host's name for the service. The
/// viewer's front end checks the name against its host's own service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub service: String,
    pub asset: i64,
    /// The node the asset was named at, for a refusal.
    pub path: String,
}

/// Where the relief comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum GroundFrom {
    /// A quantized-mesh terrain, by the address of its `layer.json`.
    Url(url::Url),
    /// An asset of the host's asset service.
    Asset(Asset),
}

/// The imagery layer.
#[derive(Debug, Clone, PartialEq)]
pub struct Imagery {
    /// The layer's name in the document: its key in the viewer's list.
    pub name: String,
    /// Whose pictures, when the document says.
    pub attribution: Option<String>,
    pub from: ImageryFrom,
}

/// Where the imagery comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum ImageryFrom {
    /// A URL template naming `{z}`, `{x}` and `{y}`, addressed XYZ.
    Template {
        template: String,
        /// On the geographic grid (two tiles at level 0) rather than
        /// web-mercator.
        geographic: bool,
        /// The deepest level it serves, when said.
        max_level: Option<u32>,
    },
    /// A layer of the host's own list, by its key.
    Host { key: String, path: String },
    /// An asset of the host's asset service.
    Asset(Asset),
}

/// A 3D Tiles tileset over the globe.
#[derive(Debug, Clone, PartialEq)]
pub struct Tileset {
    pub name: String,
    pub from: Asset,
    /// Whether it is drawn at the start; the viewer's switch holds it.
    pub visible: bool,
    /// How it joins the scene: how finely it is refined, and what it does
    /// to the ground under it.
    pub fit: TilesetFit,
}

/// How a tileset joins the viewer's scene, as a document says or by
/// default (`crate::surface::options`).
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(
    target_arch = "wasm32",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "camelCase")
)]
pub struct TilesetFit {
    /// How finely it is refined: the screen-space error it is refined to is
    /// the viewer's divided by this. 1 when the document says nothing.
    pub detail: f64,
    /// Whether its content stands for the ground under it, which is then
    /// refined coarser (`tuile_core::SourceOptions::covers_ground`): a
    /// document's `ground: replaced`, the default, or not, `ground: kept`,
    /// for content that stands on the ground.
    pub covers_ground: bool,
}

impl Default for TilesetFit {
    /// Refined at the viewer's error, standing for the ground under it.
    fn default() -> Self {
        Self {
            detail: 1.0,
            covers_ground: true,
        }
    }
}

/// A scene the viewer does not open, and why: the node, as a JSON Pointer
/// into the document (empty for the whole of it), and the sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub path: String,
    pub why: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.path.is_empty() {
            write!(f, "the scene: {}", self.why)
        } else {
            write!(f, "the scene's {}: {}", self.path, self.why)
        }
    }
}

impl std::error::Error for Refusal {}

fn refuse<T>(path: impl Into<String>, why: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal {
        path: path.into(),
        why: why.into(),
    })
}

/// The notation a file's name says: `.json`, or `.yaml` and `.yml`.
pub fn notation_of(path: &std::path::Path) -> Option<Notation> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "json" => Some(Notation::Json),
        "yaml" | "yml" => Some(Notation::Yaml),
        _ => None,
    }
}

/// Reads `text` in `notation` and says what it asks of the viewer, or the
/// first thing it says that the viewer refuses.
pub fn open(text: &str, notation: Notation) -> Result<Opened, Refusal> {
    let document = match notation {
        Notation::Json => tuile_scene::from_json(text),
        Notation::Yaml => tuile_scene::from_yaml(text),
    }
    .map_err(|e| Refusal {
        path: e.path.pointer(),
        why: e.kind.to_string(),
    })?;
    opened(&document)
}

/// What `document` asks of the viewer: see [`open`].
pub fn opened(document: &Document) -> Result<Opened, Refusal> {
    let scene = document.compile();
    sky(&scene)?;
    let (air, look, look_stated) = air_and_look(document, &scene)?;
    Ok(Opened {
        digest: document.digest().to_string(),
        view: view(&scene)?,
        clock: document.time.as_ref().map(|_| ClockSettings {
            start: match &scene.at {
                At::Now => tuile_atmosphere::Start::Now,
                At::Instant { unix_seconds, .. } => tuile_atmosphere::Start::At(*unix_seconds),
            },
            offset: 0.0,
            rate: scene.pace,
        }),
        air,
        look,
        look_stated,
        lit: document.atmosphere.is_some() || document.look.is_some(),
        ground: ground(document)?,
        imagery: imagery(document)?,
        tilesets: tilesets(document)?,
    })
}

/// The sky this viewer draws: the Sun, the Moon and the stars where the
/// date puts them, nothing else.
fn sky(scene: &ResolvedScene) -> Result<(), Refusal> {
    let sky = &scene.sky;
    if sky.backdrop.is_some() {
        return refuse(
            "/sky/backdrop",
            "a backdrop: this viewer runs no module and draws its own stars",
        );
    }
    if !sky.bodies.is_empty() {
        return refuse(
            "/sky/bodies",
            "a body of the author's: this viewer draws only the Sun and the Moon",
        );
    }
    match sky.sun {
        ResolvedSun::Real => {}
        ResolvedSun::Off => {
            return refuse(
                "/sky/sun",
                "the Sun switched off: this viewer places the Sun from the date",
            )
        }
        ResolvedSun::Fixed(_) => {
            return refuse(
                "/sky/sun",
                "a Sun set by hand: this viewer places the Sun from the date",
            )
        }
    }
    if sky.moon == Ephemeris::Off {
        return refuse(
            "/sky/moon",
            "the Moon switched off: this viewer draws the Moon from the date",
        );
    }
    if sky.stars == Switch::Off {
        return refuse(
            "/sky/stars",
            "the stars switched off: this viewer always draws them",
        );
    }
    Ok(())
}

/// The eye of the camera's first pose, held to the start view's bounds.
fn view(scene: &ResolvedScene) -> Result<Option<Eye>, Refusal> {
    let Some(pose) = scene.view else {
        return Ok(None);
    };
    let at = "/camera/pose";
    let (low, high) = crate::start::bounds(crate::start::Bounded::Altitude);
    if !(low..=high).contains(&pose.eye.height_m) {
        return refuse(
            format!("{at}/eye/height_m"),
            format!(
                "a height of {} m: this viewer's eye is from {low} m to {high} m above the ellipsoid",
                pose.eye.height_m
            ),
        );
    }
    let (low, high) = crate::start::bounds(crate::start::Bounded::Pitch);
    if !(low..=high).contains(&pose.pitch_deg) {
        return refuse(
            format!("{at}/pitch_deg"),
            format!(
                "a pitch of {}°: this viewer's eye looks from the horizon ({low}°) to straight down ({high}°)",
                pose.pitch_deg
            ),
        );
    }
    Ok(Some(Eye {
        lon: pose.eye.lon,
        lat: pose.eye.lat,
        altitude: pose.eye.height_m,
        heading: pose.heading_deg,
        pitch: pose.pitch_deg,
    }))
}

/// The air and the look, at the scene's first instant — refused when they
/// change with time, which this viewer's air does not follow yet — and
/// everything the engine does not take, refused by its node.
fn air_and_look(
    document: &Document,
    scene: &ResolvedScene,
) -> Result<(Option<AtmosphereParams>, LookTuning, LookStated), Refusal> {
    if let ResolvedAtmosphere::Air(air) = &scene.atmosphere {
        if let Composition::Shipped(medium) = &air.composition {
            let varies = medium.aerosol_turbidity.depends_on_time()
                || air.thickness_m.depends_on_time()
                || air.ground_albedo.depends_on_time();
            if varies && document.atmosphere.is_some() {
                return refuse(
                    "/atmosphere",
                    "an atmosphere that changes with time: this viewer draws the air of the scene's first instant only",
                );
            }
        }
    } else {
        return refuse(
            "/atmosphere",
            "a scene without air: this viewer draws the air whenever it lights the ground",
        );
    }
    let engine = tuile_scene::engine::air_at(scene, 0.0, 0.0);
    if let Some(first) = engine.not_taken.first() {
        return refuse(first.path.pointer(), first.why);
    }
    let mut look = LookTuning::default();
    let mut said = LookStated::default();
    if let Some(stated) = &document.look {
        if scene.look.white_balance != [1.0; 3] {
            return refuse(
                "/look/white_balance",
                "a white balance other than daylight: this viewer's look has none to set",
            );
        }
        let constant = |varies: bool, key: &str| {
            if varies {
                refuse(
                    format!("/look/{key}"),
                    "a look that changes with time: this viewer grades with the scene's first values only",
                )
            } else {
                Ok(())
            }
        };
        if stated.exposure_ev.is_some() {
            if let ResolvedExposure::Stops(stops) = &scene.look.exposure {
                constant(stops.depends_on_time(), "exposure_ev")?;
            }
            look.exposure_ev = engine.look.exposure_ev;
            said.exposure_ev = true;
        }
        if stated.contrast.is_some() {
            constant(scene.look.contrast.depends_on_time(), "contrast")?;
            look.contrast = engine.look.contrast;
            said.contrast = true;
        }
        if stated.saturation.is_some() {
            constant(scene.look.saturation.depends_on_time(), "saturation")?;
            look.saturation = engine.look.saturation;
            said.saturation = true;
        }
    }
    let air = document.atmosphere.as_ref().and(engine.params);
    Ok((air, look, said))
}

/// An asset of a service, as the viewer numbers its host's assets.
fn asset(service: &tuile_scene::AssetService, path: String) -> Asset {
    Asset {
        service: service.service.clone(),
        // At most 2^53 - 1: the document's own bound.
        asset: service.asset as i64,
        path,
    }
}

fn no_credential(credential: &Option<String>, at: &str) -> Result<(), Refusal> {
    match credential {
        Some(_) => refuse(
            format!("{at}/credential"),
            "a credential named by the scene: this viewer finds a source's token in its configuration, by the source's own key",
        ),
        None => Ok(()),
    }
}

fn ground(document: &Document) -> Result<Option<GroundFrom>, Refusal> {
    let Some(ground) = &document.ground else {
        return Ok(None);
    };
    let at = "/ground";
    no_credential(&ground.credential, at)?;
    if ground.attribution.is_some() {
        return refuse(
            format!("{at}/attribution"),
            "a relief's credit: this viewer shows the credits of its imagery and its tilesets, none for a relief yet",
        );
    }
    let from = format!("{at}/from");
    match &ground.from {
        Provider::Url(text) => match url::Url::parse(text) {
            Ok(url) => Ok(Some(GroundFrom::Url(url))),
            Err(e) => refuse(format!("{from}/url"), format!("not an address: {e}")),
        },
        Provider::AssetService(service) => Ok(Some(GroundFrom::Asset(asset(
            service,
            format!("{from}/asset-service"),
        )))),
        Provider::Catalogue(_) => refuse(
            format!("{from}/catalogue"),
            "a relief from the catalogue: this viewer has its host's relief, or one by `url` or `asset-service`",
        ),
        // The document refuses a relief from a template.
        Provider::Tiles(_) => refuse(
            format!("{from}/tiles"),
            "a relief from a template of tiles",
        ),
    }
}

/// The document's layers with their places in `layers`.
fn placed(
    document: &Document,
    kind: tuile_scene::LayerKind,
) -> impl Iterator<Item = (String, &Layer)> {
    document
        .layers
        .iter()
        .flatten()
        .enumerate()
        .filter(move |(_, layer)| layer.kind == kind)
        .map(|(i, layer)| (format!("/layers/{i}"), layer))
}

fn imagery(document: &Document) -> Result<Option<Imagery>, Refusal> {
    let mut layers = placed(document, tuile_scene::LayerKind::Imagery);
    let Some((at, layer)) = layers.next() else {
        return Ok(None);
    };
    if let Some((second, _)) = layers.next() {
        return refuse(
            second,
            "a second imagery layer: this viewer draws one imagery layer at a time",
        );
    }
    no_credential(&layer.credential, &at)?;
    let from = format!("{at}/from");
    let from = match &layer.from {
        Provider::Tiles(tiles) => {
            let (first, max_level) = match tiles.levels {
                Some([first, last]) => (first, Some(last)),
                None => (0, None),
            };
            if first != 0 {
                return refuse(
                    format!("{from}/tiles/levels/0"),
                    "a template whose first level is not 0: this viewer asks a template from level 0",
                );
            }
            ImageryFrom::Template {
                template: tiles.template.clone(),
                geographic: tiles.scheme == Some(Scheme::Geographic),
                max_level,
            }
        }
        Provider::Catalogue(key) => ImageryFrom::Host {
            key: key.clone(),
            path: format!("{from}/catalogue"),
        },
        Provider::AssetService(service) => {
            ImageryFrom::Asset(asset(service, format!("{from}/asset-service")))
        }
        // The document refuses imagery from the address of a description.
        Provider::Url(_) => {
            return refuse(
                format!("{from}/url"),
                "an imagery layer from the address of a description",
            )
        }
    };
    Ok(Some(Imagery {
        name: layer.name.clone(),
        attribution: layer.attribution.clone(),
        from,
    }))
}

fn tilesets(document: &Document) -> Result<Vec<Tileset>, Refusal> {
    placed(document, tuile_scene::LayerKind::Tileset)
        .map(|(at, layer)| {
            no_credential(&layer.credential, &at)?;
            if layer.attribution.is_some() {
                return refuse(
                    format!("{at}/attribution"),
                    "a tileset's credit from the scene: this viewer shows the credits the tileset carries",
                );
            }
            let from = format!("{at}/from");
            let from = match &layer.from {
                Provider::AssetService(service) => asset(service, format!("{from}/asset-service")),
                Provider::Url(_) => {
                    return refuse(
                        format!("{from}/url"),
                        "a tileset by its address: this viewer opens its host's tilesets, by `asset-service`",
                    )
                }
                Provider::Catalogue(_) => {
                    return refuse(
                        format!("{from}/catalogue"),
                        "a tileset from the catalogue: this viewer opens its host's tilesets, by `asset-service`",
                    )
                }
                // The document refuses a tileset from a template.
                Provider::Tiles(_) => {
                    return refuse(format!("{from}/tiles"), "a tileset from a template of tiles")
                }
            };
            Ok(Tileset {
                name: layer.name.clone(),
                from,
                visible: layer.visible.unwrap_or(true),
                fit: TilesetFit {
                    detail: layer.detail.unwrap_or(1.0),
                    covers_ground: layer.replaces_ground(),
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALLEY: &str = include_str!("../scenes/valley.yaml");
    const VALLEY_JSON: &str = include_str!("../scenes/valley.json");

    fn yaml(text: &str) -> Result<Opened, Refusal> {
        open(text, Notation::Yaml)
    }

    fn refused(text: &str) -> Refusal {
        yaml(text).expect_err("refused")
    }

    /// The example scene, every part the viewer takes, in the viewer's terms.
    #[test]
    fn the_valley_opens_in_the_viewers_terms() {
        let opened = yaml(VALLEY).expect("opens");
        assert_eq!(
            opened.view,
            Some(Eye {
                lon: 6.8652,
                lat: 45.8326,
                altitude: 4200.0,
                heading: 135.0,
                pitch: 12.0,
            })
        );
        let clock = opened.clock.expect("a clock");
        // 2026-06-21T19:12:00+02:00
        assert_eq!(clock.start, tuile_atmosphere::Start::At(1_782_061_920.0));
        assert_eq!(clock.rate, 30.0);
        assert_eq!(clock.offset, 0.0);
        assert!(opened.lit);
        // `clarity: 0.75` between the clear (1.3) and hazy (4.0) presets.
        let turbidity = 0.75 * 1.3 + 0.25 * 4.0;
        let expected = tuile_atmosphere::AtmosphereParams::default().with_turbidity(turbidity);
        let air = opened.air.expect("an air");
        assert_eq!(air.mie_scattering, expected.mie_scattering);
        assert_eq!(opened.look.contrast, Some(1.1));
        assert_eq!(opened.look.saturation, None, "not stated: the viewer's own");
        assert_eq!(opened.look.exposure_ev, None);
        assert_eq!(
            opened.ground,
            Some(GroundFrom::Url(
                url::Url::parse("https://tiles.example/terrain/layer.json").unwrap()
            ))
        );
        assert_eq!(
            opened.imagery,
            Some(Imagery {
                name: "aerial".into(),
                attribution: Some("© Example aerial survey".into()),
                from: ImageryFrom::Template {
                    template: "https://tiles.example/aerial/{z}/{x}/{y}.webp".into(),
                    geographic: false,
                    max_level: Some(19),
                },
            })
        );
        assert_eq!(
            opened.tilesets,
            vec![
                Tileset {
                    name: "village".into(),
                    from: Asset {
                        service: "main".into(),
                        asset: 96188,
                        path: "/layers/1/from/asset-service".into(),
                    },
                    visible: true,
                    fit: TilesetFit {
                        detail: 2.0,
                        covers_ground: true,
                    },
                },
                Tileset {
                    name: "dam".into(),
                    from: Asset {
                        service: "main".into(),
                        asset: 75343,
                        path: "/layers/2/from/asset-service".into(),
                    },
                    visible: false,
                    fit: TilesetFit::default(),
                },
            ]
        );
    }

    /// A tileset says what it does to the ground under it: `kept`, its
    /// content stands on it; `replaced` or nothing, it stands for it.
    #[test]
    fn a_tilesets_ground_is_the_fit_it_opens_with() {
        let opened = yaml(
            "scene: 0\n\
             layers:\n\
             \x20 - { name: trees, kind: tileset, from: { asset-service: { service: main, asset: 41 } }, ground: kept }\n\
             \x20 - { name: face, kind: tileset, from: { asset-service: { service: main, asset: 42 } }, ground: replaced, detail: 2 }\n\
             \x20 - { name: city, kind: tileset, from: { asset-service: { service: main, asset: 43 } } }\n",
        )
        .expect("opens");
        let fits: Vec<TilesetFit> = opened.tilesets.iter().map(|t| t.fit).collect();
        assert_eq!(
            fits,
            [
                TilesetFit {
                    detail: 1.0,
                    covers_ground: false
                },
                TilesetFit {
                    detail: 2.0,
                    covers_ground: true
                },
                TilesetFit::default(),
            ]
        );
    }

    /// The scene's air and stated look replace the viewer's; what it leaves
    /// out stays as the viewer was tuned.
    #[test]
    fn the_scene_tunes_the_viewers_air_where_it_speaks() {
        let tuned_before = tuile_atmosphere::AirTuning {
            look: LookTuning {
                exposure_ev: Some(0.5),
                saturation: Some(0.9),
                contrast: Some(0.8),
                ..LookTuning::default()
            },
            ..tuile_atmosphere::AirTuning::default()
        };
        let mut air = tuned_before;
        let opened = yaml(VALLEY).expect("opens");
        opened.tune(&mut air);
        assert_eq!(air.params, opened.air.expect("an air"));
        assert_eq!(air.look.contrast, Some(1.1), "stated");
        assert_eq!(air.look.saturation, Some(0.9), "left as tuned");
        assert_eq!(air.look.exposure_ev, Some(0.5), "left as tuned");
        // `auto` is stated: the engine's own, not the tuned one.
        let mut air = tuned_before;
        yaml("scene: 0\nlook:\n  exposure_ev: auto\n")
            .expect("opens")
            .tune(&mut air);
        assert_eq!(air.look.exposure_ev, None);
        assert_eq!(air.params, tuned_before.params, "no atmosphere stated");
        // Nothing said, nothing changed.
        let mut air = tuned_before;
        yaml("scene: 0\n").expect("opens").tune(&mut air);
        assert_eq!(air, tuned_before);
    }

    /// The two notations of one scene open alike, digest included.
    #[test]
    fn both_notations_open_alike() {
        assert_eq!(
            yaml(VALLEY).expect("yaml"),
            open(VALLEY_JSON, Notation::Json).expect("json")
        );
    }

    /// A scene that says nothing leaves everything to the viewer.
    #[test]
    fn the_empty_scene_leaves_everything_to_the_viewer() {
        let opened = yaml("scene: 0\n").expect("opens");
        assert_eq!(opened.view, None);
        assert_eq!(opened.clock, None);
        assert_eq!(opened.air, None);
        assert_eq!(opened.look, LookTuning::default());
        assert!(!opened.lit);
        assert_eq!(opened.ground, None);
        assert_eq!(opened.imagery, None);
        assert!(opened.tilesets.is_empty());
    }

    /// A document's own refusal reaches the viewer with its node.
    #[test]
    fn a_documents_refusal_keeps_its_node() {
        let e = refused("scene: 0\ntime:\n  pace: -1\n");
        assert_eq!(e.path, "/time/pace");
        assert!(e.to_string().starts_with("the scene's /time/pace: "), "{e}");
    }

    /// Each thing the viewer cannot honour yet is refused at its node.
    #[test]
    fn what_the_viewer_cannot_honour_is_refused_by_name() {
        let pose =
            "camera:\n  pose:\n    eye: { lon: 0, lat: 0, height_m: 1000 }\n    heading_deg: 0\n";
        for (body, at) in [
            ("sky:\n  sun: off\n", "/sky/sun"),
            (
                "sky:\n  sun: { azimuth_deg: 10, elevation_deg: 20 }\n",
                "/sky/sun",
            ),
            ("sky:\n  moon: off\n", "/sky/moon"),
            ("sky:\n  stars: off\n", "/sky/stars"),
            ("atmosphere: off\n", "/atmosphere"),
            (
                "atmosphere:\n  clarity: { keys: [[0, 1], [60, 0]] }\n",
                "/atmosphere",
            ),
            ("atmosphere:\n  refraction: on\n", "/atmosphere/refraction"),
            ("atmosphere:\n  haze: { density: 1, top_m: 900 }\n", "/atmosphere/haze"),
            ("look:\n  ground: flat\n", "/look/ground"),
            ("look:\n  white_balance: [1, 0.9, 0.8]\n", "/look/white_balance"),
            (
                "look:\n  contrast: { keys: [[0, 1], [10, 1.2]] }\n",
                "/look/contrast",
            ),
            (
                &format!("{pose}    pitch_deg: -5\n"),
                "/camera/pose/pitch_deg",
            ),
            (
                "camera:\n  pose:\n    eye: { lon: 0, lat: 0, height_m: 0.5 }\n    heading_deg: 0\n    pitch_deg: 10\n",
                "/camera/pose/eye/height_m",
            ),
            (
                "ground:\n  from: { catalogue: example.terrain }\n",
                "/ground/from/catalogue",
            ),
            (
                "ground:\n  from: { url: \"https://t.example/layer.json\" }\n  attribution: x\n",
                "/ground/attribution",
            ),
            (
                "ground:\n  from: { url: \"https://t.example/layer.json\" }\n  credential: KEY\n",
                "/ground/credential",
            ),
            (
                "layers:\n  - { name: a, kind: imagery, from: { catalogue: a } }\n  - { name: b, kind: imagery, from: { catalogue: b } }\n",
                "/layers/1",
            ),
            (
                "layers:\n  - { name: a, kind: imagery, from: { tiles: { template: \"https://t.example/{z}/{x}/{y}.png\", levels: [3, 12] } } }\n",
                "/layers/0/from/tiles/levels/0",
            ),
            (
                "layers:\n  - { name: a, kind: imagery, from: { catalogue: a }, credential: KEY }\n",
                "/layers/0/credential",
            ),
            (
                "layers:\n  - { name: c, kind: tileset, from: { url: \"https://t.example/tileset.json\" } }\n",
                "/layers/0/from/url",
            ),
            (
                "layers:\n  - { name: c, kind: tileset, from: { catalogue: c } }\n",
                "/layers/0/from/catalogue",
            ),
            (
                "layers:\n  - { name: c, kind: tileset, from: { asset-service: { service: s, asset: 1 } }, attribution: x }\n",
                "/layers/0/attribution",
            ),
        ] {
            let e = refused(&format!("scene: 0\n{body}"));
            assert_eq!(e.path, at, "{body}");
        }
    }

    /// The repository's own examples: each opens, or is refused at the node
    /// this viewer cannot honour.
    #[test]
    fn the_languages_examples_open_or_are_refused_by_name() {
        let examples = [
            (
                include_str!("../../tuile-scene/tests/examples/view.yaml"),
                Some("/ground/attribution"),
            ),
            (
                include_str!("../../tuile-scene/tests/examples/catalogue.yaml"),
                Some("/ground/from/catalogue"),
            ),
            (
                include_str!("../../tuile-scene/tests/examples/tilesets.yaml"),
                Some("/layers/1/attribution"),
            ),
            (
                include_str!("../../tuile-scene/tests/examples/evening.yaml"),
                Some("/atmosphere"),
            ),
        ];
        for (text, refused_at) in examples {
            match (yaml(text), refused_at) {
                (Ok(_), None) => {}
                (Err(e), Some(at)) => assert_eq!(e.path, at, "{e}"),
                (outcome, expected) => panic!("{expected:?}: {outcome:?}"),
            }
        }
        // The design's look and sky sections are parts of a document: under
        // `scene: 0`, both open.
        for part in [
            include_str!("../../tuile-scene/tests/examples/design-7-look.yaml"),
            include_str!("../../tuile-scene/tests/examples/design-7-sky.yaml"),
        ] {
            yaml(&format!("scene: 0\n{part}")).expect("opens");
        }
    }

    #[test]
    fn a_files_name_says_its_notation() {
        use std::path::Path;
        assert_eq!(
            notation_of(Path::new("a/valley.yaml")),
            Some(Notation::Yaml)
        );
        assert_eq!(notation_of(Path::new("valley.YML")), Some(Notation::Yaml));
        assert_eq!(notation_of(Path::new("valley.json")), Some(Notation::Json));
        assert_eq!(notation_of(Path::new("valley.toml")), None);
        assert_eq!(notation_of(Path::new("valley")), None);
    }
}
