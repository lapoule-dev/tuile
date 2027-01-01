// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A film written as a scene document (`tuile-scene`): its cameras for the
//! bake, and what each frame shows beside the ground — its light, its
//! route, its names — for the render.
//!
//! Frame `n` (from 1) is the picture `(n − 1) / fps` seconds into the film.
//! The view and the marks are the compiled scene's own, those a window
//! plays at that second.
//!
//! No file, no runtime, no thread: a page makes a film through this as a
//! command does. What only the host can do is asked of it: the heights a
//! clearance is over ([`SceneFilm::ground_wanted`], read with
//! `tuile_terrain::heights_at` from the source the film is baked from,
//! given back to [`SceneFilm::over_ground`]).
//!
//! ```text
//! let film = SceneFilm::of(&document, 30.0)?;
//! let film = match film.ground_wanted() {
//!     Some(wanted) => film.over_ground(&heights_at(source, wanted.level, &wanted.places).await?)?,
//!     None => film,
//! };
//! bake(film.views(viewport)?);
//! render(&mut film.overlays(look));
//! ```

use std::collections::BTreeMap;
use std::sync::Arc;

use glam::DVec3;
use tuile_atmosphere::AirTuning;
use tuile_extension::{
    Clock, FrameContext, FrameOut, GeometryOut, GeometrySet, Instance, Light, Offered, Registry,
    Rows, Span, UniformLayout, UniformWriter,
};
use tuile_overlay::name::Letters;
use tuile_overlay::Picture;
use tuile_pack::BakedView;
use tuile_scene::host::{self, refuse, Refusal};
use tuile_scene::NotGiven;
use tuile_scene::{
    AssetService, Document, GroundUnknown, GroundWanted, Layer, LayerKind, Marks, Provider,
    ResolvedScene, Scheme, Signals,
};
use tuile_text::Font;

use crate::{FrameLight, GroundedMesh, Look, OverlayCamera, OverlayMesh, Overlays, Placer};

/// A scene cut into frames.
#[derive(Clone)]
pub struct SceneFilm {
    scene: Arc<ResolvedScene>,
    air: host::Air,
    sources: SceneSources,
    digest: String,
    fps: f64,
    length_s: f64,
    /// The passes of the scene's extension layers, made of what its host
    /// has ([`SceneFilm::of_with`]); `None` for a scene with none.
    passes: Option<Registry>,
    /// The Sun the scene sets by hand ([`SceneFilm::sun`]); `None`: the
    /// date's, which each frame's instant gives.
    sun: Option<host::PlacedSun>,
}

/// By what it is the film of: the document's digest and the cadence. A film
/// is named by it, and two that would not show the same differ in it.
impl std::fmt::Debug for SceneFilm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SceneFilm")
            .field("digest", &self.digest)
            .field("fps", &self.fps)
            .finish()
    }
}

/// The sources a scene names for its ground, each `None` when it leaves it
/// to the film's host.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SceneSources {
    /// The relief: an asset, a `layer.json` by its address, or a catalogue
    /// entry.
    pub terrain: Option<SceneSource>,
    /// The imagery: an asset, a template of tiles, or a catalogue entry.
    pub imagery: Option<SceneSource>,
    /// The reliefs surveyed from the air, laid over `terrain` in order
    /// ([`tuile_scene::source::Ground::surveyed`]): empty where the scene
    /// asks for none, which is how a scene comes.
    pub surveys: Vec<SceneSource>,
    pub tileset: Option<SceneTileset>,
}

/// Where a film's relief or imagery comes from, as its scene names it.
#[derive(Debug, Clone, PartialEq)]
pub enum SceneSource {
    /// An asset of the host's asset service.
    Asset(AssetService),
    /// A quantized-mesh terrain, by the address of its `layer.json`: a
    /// relief's only.
    Url(String),
    /// Tiles by a URL template naming `{z}`, `{x}` and `{y}`, from level 0:
    /// an imagery's only.
    Tiles {
        template: String,
        /// On the geographic grid (two tiles at level 0) rather than
        /// web-mercator.
        geographic: bool,
        /// The deepest level it serves, when said.
        max_level: Option<u32>,
    },
    /// An entry of the host's catalogue, by its id: resolved by the host
    /// the film is made by.
    Catalogue(String),
}

impl SceneSource {
    /// The asset, when it is one.
    pub fn asset(&self) -> Option<&AssetService> {
        match self {
            Self::Asset(asset) => Some(asset),
            _ => None,
        }
    }
}

/// The tileset a scene draws over its globe.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneTileset {
    pub from: AssetService,
    /// How finely it is refined, against the host's own error.
    pub detail: f64,
}

/// What the host a film is made by was built with, beyond the language:
/// the extensions a scene's layers may use, and the implementations of the
/// modules a scene may name as its camera (`pose-signal`), by digest. A
/// scene that names one the host has not is refused, naming it.
#[derive(Clone, Default)]
pub struct Hosted {
    pub extensions: Offered,
    pub signals: Signals,
}

impl SceneFilm {
    /// The film of `document` at `fps` pictures a second, as long as its
    /// camera's last span says. What a film cannot show as the document
    /// says is refused at its node. A host with no extensions of its own:
    /// a scene that uses one is refused, naming it.
    pub fn of(document: &Document, fps: f64) -> Result<Self, Refusal> {
        Self::of_with(document, fps, &Offered::default())
    }

    /// The film of `document`, its extension layers made of what the host
    /// `offered`: each a pass over every picture
    /// ([`crate::Overlays::picture_passes`]). One the host has not, at a
    /// version the scene does not take, or with arguments its declaration
    /// does not take, is refused before anything is baked, naming its node.
    /// A film hands each extension one value of each argument: one that
    /// changes over time is refused.
    pub fn of_with(document: &Document, fps: f64, offered: &Offered) -> Result<Self, Refusal> {
        let hosted = Hosted {
            extensions: offered.clone(),
            signals: Signals::default(),
        };
        Self::of_hosted(document, fps, &hosted)
    }

    /// The film of `document`, made by a host with `hosted`: its extension
    /// layers as [`SceneFilm::of_with`] makes them, and its camera, when it
    /// is a module, flown by the implementation the host offers under its
    /// digest.
    pub fn of_hosted(document: &Document, fps: f64, hosted: &Hosted) -> Result<Self, Refusal> {
        let offered = &hosted.extensions;
        if !(fps.is_finite() && fps > 0.0) {
            return refuse("", format!("{fps} pictures a second is no film"));
        }
        let scene = document.compile();
        let scene = match scene.with_signals(&hosted.signals, fps) {
            Ok(scene) => scene,
            Err(why) => return refuse("/camera", why.to_string()),
        };
        if scene.camera.is_none() {
            return refuse(
                "/camera",
                "left to the host: a film has no camera to give it",
            );
        }
        let Some(length_s) = scene.length_s() else {
            return refuse(
                "/camera",
                "no length: a film ends where the last span of `then` states its `until`",
            );
        };
        let sky = host::sky(&scene)?;
        let passes = passes(&scene, offered, fps, length_s)?;
        Ok(Self {
            air: drawn_air(document, &scene)?,
            sources: SceneSources::of(document)?,
            digest: document.digest().to_string(),
            scene: Arc::new(scene),
            fps,
            length_s,
            passes,
            sun: sky.sun,
        })
    }

    pub fn scene(&self) -> &ResolvedScene {
        &self.scene
    }

    /// The air and the look the scene states, over the host's
    /// ([`host::Air::tune`]).
    pub fn tune(&self, air: &mut AirTuning) {
        self.air.tune(air);
    }

    /// Whether the scene asks for the physical air: it states an atmosphere
    /// or a look.
    pub fn lit(&self) -> bool {
        self.air.lit
    }

    pub fn sources(&self) -> &SceneSources {
        &self.sources
    }

    /// The Sun the scene sets by hand, in degrees of azimuth from true
    /// north and of elevation over the horizon: one Sun, for the whole
    /// film. `None`: the date's, frame by frame
    /// ([`crate::Overlays::light`]).
    pub fn sun(&self) -> Option<(f64, f64)> {
        self.sun.map(|sun| (sun.azimuth_deg, sun.elevation_deg))
    }

    /// Refuses what of the scene a film made in a page cannot draw: a
    /// tileset, which a page has no way to give (its ground is a relief and
    /// an imagery), and a Sun placed by hand, which such a film does not
    /// hand its renderer. The relief and the imagery are the page's own to
    /// resolve, and are not looked at here.
    pub fn made_in_a_page(&self) -> Result<(), Refusal> {
        if self.sources.tileset.is_some() {
            return refuse("/layers", "a tileset: a film made in a page draws none");
        }
        if self.sun.is_some() {
            return refuse(
                "/sky/sun",
                "a Sun placed by hand: a film made in a page places it from the date",
            );
        }
        Ok(())
    }

    pub fn fps(&self) -> f64 {
        self.fps
    }

    pub fn frames(&self) -> u32 {
        (self.length_s * self.fps).round().max(1.0) as u32
    }

    /// The second of picture `frame` (from 1) shows.
    pub fn shown_s(&self, frame: u32) -> f64 {
        f64::from(frame.saturating_sub(1)) / self.fps
    }

    /// The instant `frame` is lit for, Unix seconds UTC; `None` for a scene
    /// with no date, which the look lights.
    pub fn instant(&self, frame: u32) -> Option<f64> {
        Some(self.scene.at_unix()? + self.scene.scene_s(self.shown_s(frame)))
    }

    /// The ground the film's camera is held over, to be read before it is
    /// baked: see the module.
    pub fn ground_wanted(&self) -> Option<GroundWanted> {
        self.scene.ground_wanted()
    }

    /// The film over its ground ([`ResolvedScene::over_ground`]).
    pub fn over_ground(self, heights: &[Option<f64>]) -> Result<Self, GroundUnknown> {
        let scene = Arc::unwrap_or_clone(self.scene).over_ground(heights)?;
        Ok(Self {
            scene: Arc::new(scene),
            ..self
        })
    }

    /// Every frame's camera: what the bake reads. Refused while the ground
    /// the camera is held over was not given.
    pub fn views(&self, viewport_px: [f64; 2]) -> Result<Vec<BakedView>, NotGiven> {
        let views = (1..=self.frames()).map(|frame| self.scene.view_at(self.shown_s(frame)));
        views
            .filter_map(Result::transpose)
            .map(|view| {
                let camera = view?.camera();
                Ok(BakedView {
                    position: camera.position.to_array(),
                    direction: camera.direction.to_array(),
                    up: camera.up.to_array(),
                    viewport_px,
                    fovy_rad: camera.fovy,
                })
            })
            .collect()
    }

    /// What the render asks for beside the ground, lit by `look` where the
    /// scene says nothing.
    pub fn overlays(&self, look: Look) -> SceneOverlays {
        let (shapers, refused) = self.shapers();
        SceneOverlays {
            film: self.clone(),
            look,
            routes: Vec::new(),
            shapers,
            refused,
        }
    }

    /// The marks of `frame` on the picture `seen` takes.
    pub fn marks(&self, frame: u32, seen: &BakedView) -> Marks {
        let [width_px, height_px] = seen.viewport_px;
        let picture = Picture {
            eye: DVec3::from_array(seen.position),
            forward: DVec3::from_array(seen.direction),
            up: DVec3::from_array(seen.up),
            fovy: seen.fovy_rad,
            width_px,
            height_px,
        };
        self.scene
            .marks(self.shown_s(frame), &picture, &|words, em| {
                let mask = Font::bundled().rasterize(words, em);
                Letters {
                    width: mask.width,
                    height: mask.height,
                    coverage: mask.coverage,
                }
            })
    }
}

/// A scene's light and marks, frame by frame. A copy asks instances of
/// its own of the extensions that contribute shapes.
pub struct SceneOverlays {
    film: SceneFilm,
    look: Look,
    /// The routes of the frame last asked for, made with its names.
    routes: Vec<(String, Vec<GroundedMesh>)>,
    /// The instances of the extensions that contribute shapes, asked for
    /// them once a frame.
    shapers: Vec<Shaper>,
    /// Why the frame last asked for cannot be drawn.
    refused: Option<String>,
}

impl Clone for SceneOverlays {
    fn clone(&self) -> Self {
        let (shapers, refused) = self.film.shapers();
        Self {
            film: self.film.clone(),
            look: self.look,
            routes: self.routes.clone(),
            shapers,
            refused: self.refused.clone().or(refused),
        }
    }
}

impl std::fmt::Debug for SceneOverlays {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SceneOverlays")
            .field("film", &self.film)
            .field("look", &self.look)
            .field("routes", &self.routes)
            .field("shapers", &self.shapers.len())
            .field("refused", &self.refused)
            .finish()
    }
}

impl SceneFilm {
    /// An instance of each use that contributes shapes, and why one could
    /// not be made.
    fn shapers(&self) -> (Vec<Shaper>, Option<String>) {
        let mut refused = None;
        let uses = self.passes.as_ref().map_or(&[][..], Registry::uses);
        let shapers = uses
            .iter()
            .enumerate()
            .filter(|(_, held)| held.manifest().geometry)
            .filter_map(|(i, held)| match held.instance() {
                Ok((instance, _)) => Some(Shaper {
                    held: i,
                    instance,
                    sets: BTreeMap::new(),
                }),
                Err(why) => {
                    refused.get_or_insert(why.0);
                    None
                }
            })
            .collect();
        (shapers, refused)
    }
}

/// One use of an extension that contributes shapes, and the sets it has
/// set: one it does not name again on a frame stays as it was.
struct Shaper {
    /// Its place among the film's uses.
    held: usize,
    instance: Box<dyn Instance>,
    sets: BTreeMap<String, GeometrySet>,
}

impl SceneOverlays {
    /// Each shaper asked for `frame`, seen by `camera`; a set it changes
    /// replaces the one of that name.
    fn shape(&mut self, frame: u32, camera: &OverlayCamera) {
        let Some(registry) = &self.film.passes else {
            return;
        };
        let [width, height] = camera
            .view
            .viewport_px
            .map(|side| side.round().max(1.0) as u32);
        let view = crate::extension_view(&camera.camera, [width, height]);
        let clock = self.film.clock(frame);
        let light = Light::default();
        let layout = UniformLayout::default();
        for shaper in &mut self.shapers {
            let held = &registry.uses()[shaper.held];
            let rows: &dyn Rows = match held.rows() {
                Some(baked) => baked,
                None => &(),
            };
            let cx = FrameContext {
                clock,
                params: &held.used().with,
                camera: &view,
                eyes: None,
                light: &light,
                rows,
                quality: 1.0,
            };
            let mut changed = BTreeMap::new();
            let mut out = FrameOut {
                geometry: GeometryOut::new(&mut changed),
                uniform: UniformWriter::new(&layout),
            };
            let readiness = shaper.instance.frame(&cx, &mut out);
            if let Err(why) = readiness.in_a_film(&held.manifest().id, frame) {
                self.refused.get_or_insert(why.0);
            }
            shaper.sets.extend(changed);
        }
    }
}

impl Overlays for SceneOverlays {
    fn frame(&mut self, frame: u32, camera: &OverlayCamera, out: &mut Vec<OverlayMesh>) {
        let marks = self.film.marks(frame, &camera.view);
        out.extend(marks.names.into_iter().map(|(_, mesh)| mesh));
        self.routes = marks.routes;
        self.shape(frame, camera);
        for shaper in &self.shapers {
            for set in shaper.sets.values() {
                if let GeometrySet::Placed(meshes) = set {
                    out.extend(meshes.iter().cloned());
                }
            }
        }
    }

    fn grounded(&mut self, _: u32, layers: &mut Placer) {
        for trail in &self.film.scene.trails {
            let shown = self.routes.iter().position(|(name, _)| *name == trail.name);
            let meshes = shown.map(|i| self.routes.swap_remove(i).1);
            // A mesh with a fault is never made: `set` has nothing to refuse.
            if meshes.is_none_or(|meshes| layers.set(&trail.name, meshes).is_err()) {
                layers.clear(&trail.name);
            }
        }
        let Some(registry) = &self.film.passes else {
            return;
        };
        for shaper in &self.shapers {
            let id = &registry.uses()[shaper.held].manifest().id;
            for (name, set) in &shaper.sets {
                let layer = format!("{id}/{name}");
                if let GeometrySet::Grounded(meshes) = set {
                    if let Err(why) = layers.set(&layer, meshes.clone()) {
                        self.refused
                            .get_or_insert(format!("extension `{id}`: shapes `{name}`: {why}"));
                    }
                }
            }
        }
    }

    fn refused(&mut self, _: u32) -> Option<String> {
        self.refused.take()
    }

    fn light(&mut self, frame: u32) -> Option<FrameLight> {
        // A Sun the scene set by hand is one Sun for the whole film, placed
        // once where the first camera stands (`tuile_film_native::setup`):
        // the film's look carries it, and no frame is lit by its instant.
        let dated = self.film.sun.is_none();
        let over = &self.film.air.over_time;
        let moving = !over.is_empty() || self.film.air.compensation_ev.is_some();
        if dated && !moving {
            // Nothing moves and the date lights the frame: as before.
            return Some(FrameLight::at_instant(
                self.film.instant(frame)?,
                &self.look,
            ));
        }
        if !dated && !moving {
            return None;
        }
        // The air on the scene's clock, the grade on the shown one — the
        // two clocks the language reads them in.
        // The grade is read authored, as `engine::air_at` reads it: an
        // ending that comes to rest slows the shown clock, and the grade
        // comes to rest with it.
        let shown_s = self.film.scene.authored_s(self.film.shown_s(frame));
        let scene_s = self.film.scene.scene_s(self.film.shown_s(frame));
        let mut light = match dated.then(|| self.film.instant(frame)).flatten() {
            Some(instant) => FrameLight::at_instant(instant, &self.look),
            None => FrameLight::of(&self.look),
        };
        let at = |expr: &Option<tuile_scene::Expr<f64>>, t: f64| {
            expr.as_ref().map(|expr| expr.at(t) as f32)
        };
        light.air.turbidity = at(&over.turbidity, scene_s).or(light.air.turbidity);
        light.grade = crate::FrameGrade {
            exposure_ev: at(&over.exposure_ev, shown_s),
            contrast: at(&over.contrast, shown_s),
            saturation: at(&over.saturation, shown_s),
        };
        if let Some(stops) = at(&self.film.air.compensation_ev, shown_s) {
            light.illumination.compensation_ev = stops;
        }
        Some(light)
    }

    fn picture_passes(&mut self) -> Option<Registry> {
        self.film.passes.clone()
    }

    fn pass_clock(&mut self, frame: u32) -> Clock {
        self.film.clock(frame)
    }
}

impl SceneFilm {
    /// What the passes are told of time at `frame`: the scene's instant,
    /// the one it began at, and the picture's.
    pub fn clock(&self, frame: u32) -> Clock {
        let start = self.scene.at_unix().unwrap_or(0.0);
        Clock {
            scene_s: self.instant(frame).unwrap_or(start),
            scene_start_s: start,
            shown_s: self.shown_s(frame),
            frame,
        }
    }
}

/// The passes of the scene's extension layers, made of what `offered` has
/// and held to the contract over the film's pictures.
fn passes(
    scene: &ResolvedScene,
    offered: &Offered,
    fps: f64,
    length_s: f64,
) -> Result<Option<Registry>, Refusal> {
    if scene.extensions.iter().all(|layer| !layer.drawn) {
        return Ok(None);
    }
    let named = |e: tuile_scene::SceneError| Refusal {
        path: e.path.pointer(),
        why: e.kind.to_string(),
    };
    let uses = scene.uses(offered, 0.0).map_err(named)?;
    let drawn = scene.extensions.iter().filter(|layer| layer.drawn);
    for (layer, used) in drawn.zip(&uses) {
        if layer
            .changes_over_time(&used.extension.manifest().params)
            .map_err(named)?
        {
            return refuse(
                format!("{}/with", layer.node()),
                "an argument that changes over time: a film hands an extension one value of each",
            );
        }
    }
    let last = Clock {
        shown_s: length_s,
        frame: (length_s * fps).round().max(1.0) as u32,
        ..Clock::default()
    };
    let span = Span {
        first: Clock::default(),
        last: Some(last),
    };
    Registry::of(uses, &span).map(Some).map_err(|why| Refusal {
        path: "/layers".to_owned(),
        why: why.0,
    })
}

/// The engine's air and look ([`host::air`]), less what a film does not
/// draw of them.
fn drawn_air(document: &Document, scene: &ResolvedScene) -> Result<host::Air, Refusal> {
    let air = host::air(document, scene)?;
    if air.stated.photo_shade {
        return refuse(
            "/look/photo_shade",
            "photographs shaded: a film lights them as a reflectance",
        );
    }
    Ok(air)
}

impl SceneSources {
    fn of(document: &Document) -> Result<Self, Refusal> {
        let mut sources = Self {
            terrain: document
                .ground
                .as_ref()
                .map(|ground| {
                    spoken_for(&ground.credential, &ground.attribution, "/ground")?;
                    relief(&ground.from, "/ground")
                })
                .transpose()?,
            ..Self::default()
        };
        for (i, survey) in document
            .ground
            .as_ref()
            .map(|ground| ground.surveyed.as_slice())
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            let at = format!("/ground/surveyed/{i}");
            spoken_for(&survey.credential, &survey.attribution, &at)?;
            sources.surveys.push(relief(&survey.from, &at)?);
        }
        for (i, layer) in document.layers.iter().flatten().enumerate() {
            sources.add(layer, &format!("/layers/{i}"))?;
        }
        Ok(sources)
    }

    fn add(&mut self, layer: &Layer, at: &str) -> Result<(), Refusal> {
        match layer.kind {
            LayerKind::Imagery if layer.drawn() => {
                spoken_for(&layer.credential, &layer.attribution, at)?;
                if self.imagery.is_some() {
                    return refuse(
                        at,
                        "a second imagery layer, laid over the first: a film draws one",
                    );
                }
                self.imagery = Some(imagery(sourced(layer, at)?, at)?);
            }
            LayerKind::Tileset if layer.drawn() => {
                spoken_for(&layer.credential, &layer.attribution, at)?;
                if self.tileset.is_some() {
                    return refuse(at, "a second tileset: a film draws one");
                }
                if !layer.replaces_ground() {
                    return refuse(
                        format!("{at}/ground"),
                        "a tileset that stands on the ground: a film's replaces it",
                    );
                }
                self.tileset = Some(SceneTileset {
                    from: asset(sourced(layer, at)?, at, "a tileset")?,
                    detail: layer.detail.unwrap_or(1.0),
                });
            }
            LayerKind::Imagery
            | LayerKind::Tileset
            | LayerKind::Trail
            | LayerKind::Text
            | LayerKind::Extension => {}
        }
        Ok(())
    }
}

/// A layer's source: a valid document's imagery and tileset have one.
fn sourced<'a>(layer: &'a Layer, at: &str) -> Result<&'a Provider, Refusal> {
    match &layer.from {
        Some(from) => Ok(from),
        None => refuse(format!("{at}/from"), "a layer with no source"),
    }
}

/// What a film has no place for beside a source.
fn spoken_for(
    credential: &Option<String>,
    attribution: &Option<String>,
    at: &str,
) -> Result<(), Refusal> {
    if credential.is_some() {
        return refuse(
            format!("{at}/credential"),
            "a credential named by the scene: a film's host has its sources' own",
        );
    }
    if attribution.is_some() {
        return refuse(
            format!("{at}/attribution"),
            "a credit from the scene: a film shows only those its tileset carries",
        );
    }
    Ok(())
}

/// A relief's source: an asset, a `layer.json` by its address, or a
/// catalogue entry.
fn relief(from: &Provider, at: &str) -> Result<SceneSource, Refusal> {
    let from_at = format!("{at}/from");
    match from {
        Provider::AssetService(asset) => Ok(SceneSource::Asset(asset.clone())),
        Provider::Url(url) => Ok(SceneSource::Url(url.clone())),
        Provider::Catalogue(id) => Ok(SceneSource::Catalogue(id.clone())),
        // The document refuses a relief from a template or a definition.
        Provider::Tiles(_) | Provider::Ref(_) => refuse(
            from_at,
            "a relief from an asset, a `layer.json` by its address, or a catalogue entry",
        ),
    }
}

/// An imagery's source: an asset, a template of tiles from level 0, or a
/// catalogue entry.
fn imagery(from: &Provider, at: &str) -> Result<SceneSource, Refusal> {
    let from_at = format!("{at}/from");
    match from {
        Provider::AssetService(asset) => Ok(SceneSource::Asset(asset.clone())),
        Provider::Tiles(tiles) => {
            let (first, max_level) = match tiles.levels {
                Some([first, last]) => (first, Some(last)),
                None => (0, None),
            };
            if first != 0 {
                return refuse(
                    format!("{from_at}/tiles/levels/0"),
                    "a template whose first level is not 0: a film asks a template from level 0",
                );
            }
            Ok(SceneSource::Tiles {
                template: tiles.template.clone(),
                geographic: tiles.scheme == Some(Scheme::Geographic),
                max_level,
            })
        }
        Provider::Catalogue(id) => Ok(SceneSource::Catalogue(id.clone())),
        // The document refuses imagery from an address or a definition.
        Provider::Url(_) | Provider::Ref(_) => refuse(
            from_at,
            "an imagery from an asset, a template of tiles, or a catalogue entry",
        ),
    }
}

fn asset(from: &Provider, at: &str, what: &str) -> Result<AssetService, Refusal> {
    match from {
        Provider::AssetService(asset) => Ok(asset.clone()),
        _ => refuse(
            format!("{at}/from"),
            format!("{what} other than an asset of the host's service: a film is baked from that service only"),
        ),
    }
}

#[cfg(test)]
mod tests;
