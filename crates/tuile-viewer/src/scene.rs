// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A scene document, opened by the viewer: the one entry every front end
//! (a window, a terminal, a headless run, a page) reads a scene through.
//!
//! [`open`] reads a document in either notation (`tuile_scene`), compiles
//! it and says what it asks of the viewer in the viewer's own terms: where
//! the eye starts ([`Eye`]), the clock ([`ClockSettings`]), the air and the
//! look ([`Air`]), the relief ([`GroundFrom`]),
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

use tuile_atmosphere::ClockSettings;
use tuile_core::raster::Pictures;
use tuile_scene::host::{self, refuse};
use tuile_scene::{
    At, Degrees, Document, Expr, Heading, Layer, Provider, ResolvedPace, ResolvedScene, Scheme,
    Signals, Track,
};

pub use tuile_scene::host::{Air, LookStated, Refusal};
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
    /// The air and the look the document states, over the viewer's
    /// ([`tuile_scene::host::Air::tune`]).
    pub air: Air,
    /// The relief; `None` is the viewer's own.
    pub ground: Option<GroundFrom>,
    /// The imagery layer; `None` is the viewer's own.
    pub imagery: Option<Imagery>,
    /// The 3D Tiles over the globe, in the document's order.
    pub tilesets: Vec<Tileset>,
    /// The scene played, when its camera moves, its clock is keyed or it
    /// draws a trail or a name:
    /// what each frame shows, on the shown clock ([`Played`]). `None`: a
    /// start view, and the viewer's clock.
    pub played: Option<Played>,
}

/// A scene the viewer plays: each frame drawn at its own second of picture
/// ([`ResolvedScene::view_at`] and [`ResolvedScene::clocks`] on the shown
/// clock), played, paused and moved along by whoever drives the viewer.
#[derive(Debug, Clone, PartialEq)]
pub struct Played {
    /// The compiled scene.
    pub scene: std::sync::Arc<ResolvedScene>,
    /// Its length in shown seconds, when its camera states one: where it
    /// stops.
    pub length_s: Option<f64>,
    /// Whether its camera moves: the eye is the scene's on every frame
    /// played. A still camera with a keyed clock leaves the eye to the
    /// person after the start.
    pub drives_the_eye: bool,
    /// Whether the document states its time: the instant is then the
    /// scene's on every frame played. One that states none leaves the
    /// viewer's clock as the person has it.
    pub sets_the_instant: bool,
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
    /// An entry of the catalogue, by its id: the relief its reader names.
    Catalogue { id: String, path: String },
}

/// The imagery layer.
#[derive(Debug, Clone, PartialEq)]
pub struct Imagery {
    /// The layer's name in the document: its key in the viewer's list.
    pub name: String,
    /// Whose pictures, when the document says.
    pub attribution: Option<String>,
    /// What its pictures are, when the document says; a layer of the
    /// host's list is otherwise what the host says it is.
    pub pictures: Option<Pictures>,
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

/// Reads `text` in `notation` and says what it asks of the viewer, or the
/// first thing it says that the viewer refuses.
pub fn open(text: &str, notation: Notation) -> Result<Opened, Refusal> {
    open_with(text, notation, &Signals::default())
}

/// [`open`], its camera's module, when it is one, made ready by what the
/// host offers (`signals`): see [`opened_with`].
pub fn open_with(text: &str, notation: Notation, signals: &Signals) -> Result<Opened, Refusal> {
    opened_with(&read(text, notation)?, signals)
}

/// The document `text` is in `notation`, or where it is not one.
pub fn read(text: &str, notation: Notation) -> Result<Document, Refusal> {
    match notation {
        Notation::Json => tuile_scene::from_json(text),
        Notation::Yaml => tuile_scene::from_yaml(text),
    }
    .map_err(|e| Refusal {
        path: e.path.pointer(),
        why: e.kind.to_string(),
    })
}

/// The layers this viewer does not draw yet: a host's extension.
fn extensions(document: &Document) -> Result<(), Refusal> {
    for (i, layer) in document.layers.iter().flatten().enumerate() {
        if layer.kind == tuile_scene::LayerKind::Extension {
            return refuse(
                format!("/layers/{i}"),
                "a host's extension: this viewer does not play a scene's extension layers yet",
            );
        }
    }
    Ok(())
}

/// The pictures a second a played camera module is asked on the grid of
/// ([`tuile_scene::SignalInit::frame_rate`]): a window's usual refresh.
/// Between them the module gives what it chooses.
pub const MODULE_PICTURES_A_SECOND: f64 = 60.0;

/// What `document` asks of the viewer: see [`open`]. A host that offers no
/// camera module.
pub fn opened(document: &Document) -> Result<Opened, Refusal> {
    opened_with(document, &Signals::default())
}

/// What `document` asks of the viewer, its camera's module, when it is
/// one, made ready by what the host offers (`signals`): one it does not
/// offer, or that refuses the scene, is refused at the camera's `use`.
pub fn opened_with(document: &Document, signals: &Signals) -> Result<Opened, Refusal> {
    let scene = document
        .compile()
        .with_signals(signals, MODULE_PICTURES_A_SECOND)
        .or_else(|why| refuse("/camera/use", why.to_string()))?;
    // This viewer lights its globe from the date alone: a Sun the scene
    // sets by hand is refused here, at its node, rather than dropped.
    host::sky(&scene)?.no_placed_sun()?;
    // This viewer draws into a window of its own, at the display's rate,
    // and keeps no picture: what the scene asks of the picture that a
    // window cannot give is refused at its node.
    let picture = host::picture(document)?;
    picture.drawn_into_a_window()?;
    for (stated, at, why) in [
        (
            picture.samples.is_some(),
            "/picture/samples",
            "a supersampling: this viewer takes none from a scene",
        ),
        (
            picture.error_px.is_some(),
            "/picture/error_px",
            "a screen-space error: this viewer keeps its own",
        ),
    ] {
        if stated {
            return refuse(at, why);
        }
    }
    let moving = moves(&scene)?;
    let keyed = matches!(scene.pace, ResolvedPace::Clock(_));
    extensions(document)?;
    // A trail and a name change with the shown second: played, on a still
    // camera too.
    let marked = !scene.trails.is_empty() || !scene.texts.is_empty();
    let view = if moving {
        start_of(&scene)?
    } else {
        view(&scene)?
    };
    let played = (moving || keyed || marked).then(|| Played {
        length_s: scene.length_s(),
        drives_the_eye: moving,
        sets_the_instant: document.time.is_some(),
        scene: std::sync::Arc::new(scene.clone()),
    });
    Ok(Opened {
        digest: document.digest().to_string(),
        view,
        clock: clock(document, &scene)?,
        // This viewer draws one air and one grade for a whole scene: what
        // changes as it plays is refused here, at the node that changes,
        // rather than dropped. A film follows them frame by frame.
        air: {
            let air = host::air(document, &scene)?;
            air.steady_only()?;
            air
        },
        ground: ground(document)?,
        imagery: imagery(document)?,
        tilesets: tilesets(document)?,
        played,
    })
}

/// Whether the scene's camera moves: it follows a subject, has several
/// spans, or its pose changes with time. What a playing camera states that
/// this viewer cannot honour yet is refused at its node.
fn moves(scene: &ResolvedScene) -> Result<bool, Refusal> {
    if scene.signal.is_some() {
        // An author's module: its eye on every frame, as it gives it.
        return Ok(true);
    }
    let Some(camera) = &scene.camera else {
        return Ok(false);
    };
    let posed = camera.pose.as_ref().is_some_and(|pose| {
        !matches!(&pose.eye, Track::Expr(Expr::Constant(_)))
            || !matches!(&pose.heading_deg, Heading::Expr(Expr::Constant(_)))
            || !matches!(&pose.pitch_deg, Expr::Constant(_))
    });
    let moving = camera.follow.is_some() || camera.then.is_some() || posed;
    if moving && camera.clear.is_some() {
        return refuse(
            "/camera/clear",
            "a camera held over the ground: this viewer reads no heights for it yet",
        );
    }
    Ok(moving)
}

/// The eye a moving camera starts from: its view at the first picture,
/// held to the start view's bounds.
fn start_of(scene: &ResolvedScene) -> Result<Option<Eye>, Refusal> {
    let Ok(Some(view)) = scene.view_at(0.0) else {
        return Ok(None);
    };
    let (low, high) = crate::start::bounds(crate::start::Bounded::Altitude);
    let altitude = view.eye.height_m.clamp(low, high);
    let (low, high) = crate::start::bounds(crate::start::Bounded::Pitch);
    Ok(Some(Eye {
        lon: view.eye.lon,
        lat: view.eye.lat,
        altitude,
        heading: view.heading_deg,
        pitch: view.pitch_deg.clamp(low, high),
    }))
}

/// The scene's clock, at the one rate this viewer's clock runs.
fn clock(document: &Document, scene: &ResolvedScene) -> Result<Option<ClockSettings>, Refusal> {
    if document.time.is_none() {
        return Ok(None);
    }
    let rate = match scene.pace {
        ResolvedPace::Rate(rate) => rate,
        // Keyed: the scene's own instant is set on every frame played
        // ([`Played`]); the clock starts where the keys start, in real time.
        ResolvedPace::Clock(_) => 1.0,
        // The module's: its instant is set on every frame played, as the
        // keyed clock's is.
        ResolvedPace::Signal => 1.0,
    };
    Ok(Some(ClockSettings {
        start: match &scene.at {
            At::Now => tuile_atmosphere::Start::Now,
            At::Instant { unix_seconds, .. } => {
                tuile_atmosphere::Start::At(*unix_seconds + scene.scene_s(0.0))
            }
        },
        offset: 0.0,
        rate,
    }))
}

/// A value of the camera that does not move, or the refusal at its node.
fn still<V: Copy>(expr: &Expr<V>, at: &str) -> Result<V, Refusal> {
    match expr {
        Expr::Constant(value) => Ok(*value),
        _ => refuse(at, "a camera that moves: this viewer takes one start view"),
    }
}

/// The eye of the camera's pose, held to the start view's bounds.
fn view(scene: &ResolvedScene) -> Result<Option<Eye>, Refusal> {
    let Some(camera) = &scene.camera else {
        return Ok(None);
    };
    if camera.follow.is_some() {
        return refuse(
            "/camera/follow",
            "a camera that follows a subject: this viewer takes one start view",
        );
    }
    if camera.then.is_some() {
        return refuse(
            "/camera/then",
            "a camera of several spans: this viewer takes one start view",
        );
    }
    if camera.field_deg.is_some() {
        return refuse(
            "/camera/field_deg",
            "a field of view: this viewer keeps its own",
        );
    }
    let Some(pose) = &camera.pose else {
        return Ok(None);
    };
    let at = "/camera/pose";
    let eye = match &pose.eye {
        Track::Expr(eye) => still(eye, &format!("{at}/eye"))?,
        _ => {
            return refuse(
                format!("{at}/eye"),
                "a camera that moves: this viewer takes one start view",
            )
        }
    };
    let Degrees(heading_deg) = match &pose.heading_deg {
        Heading::Expr(heading) => still(heading, &format!("{at}/heading_deg"))?,
        _ => {
            return refuse(
                format!("{at}/heading_deg"),
                "a camera that turns: this viewer takes one start view",
            )
        }
    };
    let pitch_deg = still(&pose.pitch_deg, &format!("{at}/pitch_deg"))?;
    let pose = tuile_scene::View {
        eye,
        heading_deg,
        pitch_deg,
        field_deg: None,
        exact: None,
    };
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
    if !ground.surveyed.is_empty() {
        return refuse(
            format!("{at}/surveyed"),
            "surveyed reliefs: this viewer takes none from a scene, yet",
        );
    }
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
        Provider::Catalogue(id) => Ok(Some(GroundFrom::Catalogue {
            id: id.clone(),
            path: format!("{from}/catalogue"),
        })),
        // The document refuses a relief from a template.
        // The document refuses a relief from a definition.
        Provider::Ref(_) => refuse("/ground/from/ref", "a relief from a definition"),
        Provider::Tiles(_) => refuse(format!("{from}/tiles"), "a relief from a template of tiles"),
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
    // A layer that is not drawn is no layer here.
    let mut layers =
        placed(document, tuile_scene::LayerKind::Imagery).filter(|(_, layer)| layer.drawn());
    let Some((at, layer)) = layers.next() else {
        return Ok(None);
    };
    if let Some((second, _)) = layers.next() {
        return refuse(
            second,
            "a second imagery layer, laid over the first: this viewer draws one imagery layer at a time",
        );
    }
    no_credential(&layer.credential, &at)?;
    let from = format!("{at}/from");
    // A valid document's imagery layer has a source.
    let Some(source) = &layer.from else {
        return refuse(at, "an imagery layer with no source");
    };
    let from = match source {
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
        // The document refuses imagery from a definition.
        Provider::Ref(_) => {
            return refuse(format!("{from}/ref"), "an imagery layer from a definition")
        }
    };
    Ok(Some(Imagery {
        name: layer.name.clone(),
        attribution: layer.attribution.clone(),
        pictures: layer.pictures.map(Pictures::from),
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
            // A valid document's tileset layer has a source.
            let Some(source) = &layer.from else {
                return refuse(at, "a tileset layer with no source");
            };
            let from = match source {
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
                // The document refuses a tileset from a definition.
                Provider::Ref(_) => {
                    return refuse(format!("{from}/ref"), "a tileset from a definition")
                }
            };
            Ok(Tileset {
                name: layer.name.clone(),
                from,
                visible: layer.drawn(),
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
    use tuile_atmosphere::LookTuning;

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
        assert!(opened.air.lit);
        // `clarity: 0.75` between the clear (1.3) and hazy (4.0) presets.
        let turbidity = 0.75 * 1.3 + 0.25 * 4.0;
        let expected = tuile_atmosphere::AtmosphereParams::default().with_turbidity(turbidity);
        let air = opened.air.params.expect("an air");
        assert_eq!(air.mie_scattering, expected.mie_scattering);
        assert_eq!(opened.air.look.contrast, Some(1.1));
        assert_eq!(
            opened.air.look.saturation, None,
            "not stated: the viewer's own"
        );
        assert_eq!(opened.air.look.exposure_ev, None);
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
                pictures: None,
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
        opened.air.tune(&mut air);
        assert_eq!(air.params, opened.air.params.expect("an air"));
        assert_eq!(air.look.contrast, Some(1.1), "stated");
        assert_eq!(air.look.saturation, Some(0.9), "left as tuned");
        assert_eq!(air.look.exposure_ev, Some(0.5), "left as tuned");
        // `auto` is stated: the engine's own, not the tuned one.
        let mut air = tuned_before;
        yaml("scene: 0\nlook:\n  exposure_ev: auto\n")
            .expect("opens")
            .air
            .tune(&mut air);
        assert_eq!(air.look.exposure_ev, None);
        assert_eq!(air.params, tuned_before.params, "no atmosphere stated");
        // A compensation is the look's, and one that moves is followed.
        let opened = yaml("scene: 0\nlook:\n  compensation_ev: 0.7\n").expect("opens");
        opened.air.tune(&mut air);
        assert_eq!(air.look.compensation_ev, Some(0.7));
        assert_eq!(opened.air.compensation_ev, None);
        let moving = "scene: 0\nlook:\n  compensation_ev: { keys: [[0, 0.2], [4, 1]] }\n";
        let opened = yaml(moving).expect("opens");
        opened.air.tune(&mut air);
        assert_eq!(air.look.compensation_ev, Some(0.2));
        let stops = opened.air.compensation_ev.expect("one that moves");
        assert!((stops.at(2.0) - 0.6).abs() < 1e-12);
        // Photographs shaded, by the numbers stated and the engine's own.
        yaml("scene: 0\nlook:\n  photo_shade: { own_facing: 0.25 }\n")
            .expect("opens")
            .air
            .tune(&mut air);
        let look = tuile_atmosphere::SkyLook::default().tuned(&air);
        let expected = tuile_atmosphere::PhotoShade {
            own_facing: 0.25,
            ..Default::default()
        };
        assert_eq!(look.photo_shade, Some(expected));
        // Nothing said, nothing changed.
        let mut air = tuned_before;
        yaml("scene: 0\n").expect("opens").air.tune(&mut air);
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
        assert_eq!(opened.air.params, None);
        assert_eq!(opened.air.look, LookTuning::default());
        assert!(!opened.air.lit);
        assert_eq!(opened.ground, None);
        assert_eq!(opened.imagery, None);
        assert!(opened.tilesets.is_empty());
    }

    /// **A scene that moves is played**: a camera of several spans, one
    /// that follows a subject or one whose pose changes, and a keyed clock.
    /// The eye starts at the first picture's view; only a moving camera
    /// drives the eye.
    #[test]
    fn a_scene_that_moves_is_played() {
        let spans = "scene: 0\ncamera:\n  then:\n    - { pose: { eye: { lon: 0, lat: 0, height_m: 1000 }, heading_deg: 0, pitch_deg: 10 }, until: 5 }\n    - { pose: { eye: { lon: 1, lat: 0, height_m: 2000 }, heading_deg: 90, pitch_deg: 20 }, until: 10 }\n";
        let opened = yaml(spans).expect("played");
        let played = opened.played.expect("a scene that moves");
        assert!(played.drives_the_eye);
        assert_eq!(played.length_s, Some(10.0));
        let eye = opened.view.expect("a start view");
        assert_eq!((eye.lon, eye.lat, eye.altitude), (0.0, 0.0, 1000.0));
        let later = played.scene.view_at(10.0).unwrap().expect("a view");
        assert!((later.eye.lon - 1.0).abs() < 1e-9, "{later:?}");

        let pitched = "scene: 0\ncamera:\n  pose:\n    eye: { lon: 0, lat: 0, height_m: 1000 }\n    heading_deg: { turn: { from_deg: 0, rate_deg_s: 3 } }\n    pitch_deg: { keys: [[0, 10], [5, 20]] }\n";
        let opened = yaml(pitched).expect("played");
        assert!(opened.played.expect("a turning camera").drives_the_eye);

        let followed = "scene: 0\ncamera:\n  follow:\n    subject: { lon: 0, lat: 0, height_m: 1000 }\n    heading_deg: 0\n    pitch_deg: 20\n    distance_m: 500\n";
        assert!(yaml(followed).expect("played").played.is_some());

        let keyed = "scene: 0\ntime:\n  at: \"2026-06-21T12:00:00Z\"\n  pace: { keys: [[0, 0], [10, 600]] }\n";
        let opened = yaml(keyed).expect("played");
        let played = opened.played.expect("a keyed clock");
        assert!(!played.drives_the_eye);
        assert_eq!(opened.view, None);
        let clocks = played.scene.clocks(10.0);
        assert_eq!(clocks.scene_s, 600.0);
        assert!(opened.clock.is_some());

        // A still scene is a start view, as it always was.
        let still = "scene: 0\ncamera:\n  pose:\n    eye: { lon: 0, lat: 0, height_m: 1000 }\n    heading_deg: 0\n    pitch_deg: 10\n";
        assert_eq!(yaml(still).expect("opens").played, None);
    }

    /// **A scene's trail and text are played**, on a still camera too: what
    /// they draw changes with the shown second. A scene that states no time
    /// leaves the viewer's clock alone while it plays.
    #[test]
    fn a_scene_with_marks_is_played() {
        let marks = "scene: 0\ndefine:\n  peak: { lon: 0, lat: 0, height_m: 9 }\n  walk: { timed: { of: { line: [[0, 0, 0], [1, 0, 0]] }, stops: [[0, 0], [1, 9]] } }\nlayers:\n  - { name: peak, kind: text, from: { ref: peak }, text: Peak, size_ln: 30, colour: \"#ffffff\", visible: { from: 2, for_s: 3 } }\n  - { name: walk, kind: trail, from: { ref: walk }, width_ln: 4, colour: \"#ffffff\" }\n";
        let opened = yaml(marks).expect("drawn");
        let played = opened.played.expect("marks are played");
        assert!(!played.drives_the_eye);
        assert!(!played.sets_the_instant, "no time: the viewer's clock");
        assert_eq!(played.scene.texts.len(), 1);
        assert_eq!(played.scene.trails.len(), 1);

        let timed = format!("{marks}time:\n  at: \"2026-06-21T12:00:00Z\"\n");
        assert!(
            yaml(&timed)
                .expect("drawn")
                .played
                .expect("played")
                .sets_the_instant
        );
    }

    /// A host's camera module: its eye along the Earth's x axis, looking
    /// at the centre, its instant ten scene seconds a shown second after
    /// `time.at`.
    struct Rig;

    impl tuile_scene::PoseSignal for Rig {
        fn at(&self, shown_s: f64) -> Result<tuile_scene::SignalFrame, String> {
            Ok(tuile_scene::SignalFrame {
                pose: tuile_scene::SignalPose {
                    eye_ecef: [7e6 + shown_s, 0.0, 0.0],
                    forward: [-1.0, 0.0, 0.0],
                    up: [0.0, 0.0, 1.0],
                    fovy_deg: 40.0,
                },
                places: Default::default(),
                at_unix: Some(1_782_021_600.0 + 10.0 * shown_s),
            })
        }
    }

    impl tuile_scene::PoseSignalFactory for Rig {
        fn init(
            &self,
            _init: &tuile_scene::SignalInit,
        ) -> Result<Box<dyn tuile_scene::PoseSignal>, String> {
            Ok(Box::new(Rig))
        }
    }

    /// **A camera that is an author's module is played**, once the host
    /// offers it: the eye the module gives on every frame, to the bit, and
    /// the module's clock. Offered nothing, it is refused at its `use`,
    /// naming the module.
    #[test]
    fn a_camera_module_is_played() {
        let digest = format!("sha256:{}", "7".repeat(64));
        let text = format!(
            "scene: 0\n\
             time: {{ at: \"2026-06-21T06:00:00Z\", chapters: {{ end: 4 }}, pace: {{ use: rig }} }}\n\
             define:\n  \
               rig: {{ module: {{ from: {{ url: \"https://example.org/rig.wasm\" }}, digest: \"{digest}\", implements: pose-signal }} }}\n\
             camera: {{ use: rig, until: end }}\n"
        );
        let document = tuile_scene::from_yaml(&text).expect("a document");
        let e = opened(&document).expect_err("no module offered");
        assert_eq!(e.path, "/camera/use");
        assert!(e.why.contains(&digest), "{}", e.why);
        let signals = Signals::default().with(&digest, std::sync::Arc::new(Rig));
        let played_scene = opened_with(&document, &signals).expect("played");
        let played = played_scene.played.expect("a module's camera");
        assert!(played.drives_the_eye);
        assert_eq!(played.length_s, Some(4.0));
        let camera = played.scene.view_at(2.0).unwrap().expect("a view").camera();
        assert_eq!(camera.position.to_array(), [7e6 + 2.0, 0.0, 0.0]);
        assert_eq!(camera.direction.to_array(), [-1.0, 0.0, 0.0]);
        let clocks = played.scene.clocks(2.0);
        let instant = clocks.at_unix.expect("a date") + clocks.scene_s;
        assert!(
            (instant - (1_782_021_600.0 + 20.0)).abs() < 1e-6,
            "{instant}"
        );
        assert_eq!(played_scene.clock.expect("a clock").rate, 1.0);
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
            // An undated sky with its stars still on is refused by the
            // engine, before this viewer is asked.
            (
                "sky:\n  sun: { azimuth_deg: 10, elevation_deg: 20 }\n",
                "/sky/stars",
            ),
            // One the engine draws, which this viewer does not place.
            (
                "sky:\n  sun: { azimuth_deg: 10, elevation_deg: 20 }\n  stars: off\n",
                "/sky/sun",
            ),
            ("sky:\n  moon: off\n", "/sky/moon"),
            ("sky:\n  stars: off\n", "/sky/stars"),
            ("picture:\n  width_px: 1280\n", "/picture/width_px"),
            ("picture:\n  fps: 24\n", "/picture/fps"),
            ("picture:\n  encode: { codec: h264 }\n", "/picture/encode"),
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
                &format!("{pose}    pitch_deg: 10\n  field_deg: 40\n"),
                "/camera/field_deg",
            ),
            (
                "camera:\n  pose:\n    eye: { lon: 0, lat: 0, height_m: 0.5 }\n    heading_deg: 0\n    pitch_deg: 10\n",
                "/camera/pose/eye/height_m",
            ),
            (
                "camera:\n  then: [{ pose: { eye: { lon: 0, lat: 0, height_m: 1000 }, heading_deg: 0, pitch_deg: 10 }, until: 5 }]\n  clear: { clearance_m: 60, level: 12 }\n",
                "/camera/clear",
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
                Some("/layers/1"),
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
}
