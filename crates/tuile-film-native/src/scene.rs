// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A film given as a scene file, made ready for the stages every film goes
//! through: the file read ([`read`]), and the bake set out on it
//! ([`set_out`]) — its sources, its camera held over the relief those
//! sources have, a camera a frame. What the frames show is
//! [`tuile_film::scene`]'s.
//!
//! A scene names its relief and its imagery by an asset of the service, by
//! address (a `layer.json`, a template of tiles), or by an entry of the
//! host's catalogue. The bake is asked for each as the viewer asks for it:
//! an asset by its number, an address by a number of its own
//! ([`tuile_bake::addressed`]), a catalogue entry by what its reader names.

use std::path::Path;
use std::sync::Arc;

use tuile_bake::addressed::TemplateLayer;
use tuile_bake::open::Ground;
use tuile_bake::tape::TapeBake;
use tuile_catalogue::entry::Reader;
use tuile_catalogue::{Catalogue, Kind, Source};
use tuile_catalogue_sources::{asset_of as catalogue_asset, covers_part, is_survey};
use tuile_farm::modules::RunModules;
use tuile_farm::RunStore;
use tuile_film::{BakedView, Hosted, SceneFilm, SceneSource};
use tuile_module::Modules;
use tuile_scene::Notation;

use crate::engine::asset_of;
use crate::Error;

/// The scene file at `path`, as a film at `fps` pictures a second. Refused
/// at the node a film cannot show.
pub fn read(path: &Path, fps: f64) -> Result<SceneFilm, Error> {
    read_hosted(path, fps, &Hosted::default())
}

/// The scene file at `path`, as a film at `fps` pictures a second made by a
/// host with `hosted` ([`SceneFilm::of_hosted`]).
pub fn read_hosted(path: &Path, fps: f64, hosted: &Hosted) -> Result<SceneFilm, Error> {
    read_made(path, Some(fps), hosted).map(|(film, _)| film)
}

/// Pictures a second when neither the caller nor the scene says: the one
/// place the number lives.
pub const FPS: f64 = 30.0;

/// The scene file at `path` as a film, with what the scene says is to be
/// made of it ([`tuile_scene::host::picture`]).
///
/// The rate is read before the film, because the film is cut at it: `fps`
/// is what the caller states — a flag on a command line — and stands over
/// the scene's own; under both is [`FPS`]. Everything else of the picture
/// the caller resolves, having both.
pub fn read_made(
    path: &Path,
    fps: Option<f64>,
    hosted: &Hosted,
) -> Result<(SceneFilm, tuile_scene::host::Picture), Error> {
    let named = path.display();
    let document = document(path)?;
    let made = tuile_scene::host::picture(&document).map_err(|e| format!("{named}: {e}"))?;
    let film = SceneFilm::of_hosted(&document, fps.or(made.fps).unwrap_or(FPS), hosted)
        .map_err(|e| format!("{named}: {e}"))?;
    Ok((film, made))
}

/// The scene document at `path`.
fn document(path: &Path) -> Result<tuile_scene::Document, Error> {
    let named = path.display();
    let notation = Notation::of_file(path)
        .ok_or_else(|| format!("{named}: a scene is a .yaml, .yml or .json file"))?;
    let text = std::fs::read_to_string(path).map_err(|e| format!("{named}: {e}"))?;
    match notation {
        Notation::Json => tuile_scene::from_json(&text),
        Notation::Yaml => tuile_scene::from_yaml(&text),
    }
    .map_err(|e| format!("{named}: {e}").into())
}

/// Where a scene's camera module is looked for: in its run, beside the
/// scene, when the scene is read from the run store (`store:<run>/<file>`);
/// at the store's root, where a module is published; then at the address
/// the scene gives. Wherever they come from, the bytes are the digest's.
pub fn modules_of(store: &Arc<dyn RunStore>, scene: &str) -> Modules {
    let mut modules = Modules::default();
    let run = scene
        .strip_prefix("store:")
        .and_then(|key| key.rsplit_once('/'))
        .map(|(run, _)| run);
    if let Some(run) = run {
        modules = modules.with_store(Arc::new(RunModules::new(store.clone(), run)));
    }
    modules
        .with_store(Arc::new(RunModules::new(store.clone(), "")))
        .fetching_by(Arc::new(tuile_core::fetch::HttpFetcher::default()))
}

/// What the host offers, and the runner of the camera module the scene at
/// `path` names when the host has no implementation of its own under its
/// digest: its bytes found by `modules`, checked, run in the sandbox.
pub async fn with_modules(
    path: &Path,
    hosted: &Hosted,
    modules: &Modules,
) -> Result<Hosted, Error> {
    let scene = document(path)?.compile();
    let signals = modules
        .signals(&scene, hosted.signals.clone())
        .await
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Hosted {
        extensions: hosted.extensions.clone(),
        signals,
    })
}

/// The catalogue document at `path`; an entry it refuses is said, and the
/// rest is read.
pub fn catalogue(path: &Path) -> Result<Catalogue, Error> {
    let named = path.display();
    let bytes = std::fs::read(path).map_err(|e| format!("{named}: {e}"))?;
    let loaded = Catalogue::read(&bytes).map_err(|e| format!("{named}: {e}"))?;
    for refusal in &loaded.refusals {
        tracing::warn!("{named}: an entry refused: {refusal}");
    }
    Ok(loaded.catalogue)
}

/// Sets `bake` to bake `film`: the relief and the imagery the scene names,
/// where the bake does not name others — a catalogue entry read from
/// `catalogue`; then the scene's camera, held over that relief
/// ([`TapeBake::relief`]), a frame a pose. Returns the film over its
/// ground.
pub async fn set_out(
    film: SceneFilm,
    bake: &mut TapeBake,
    catalogue: Option<&Catalogue>,
) -> Result<SceneFilm, Error> {
    let sources = film.sources();
    let stated = [&sources.terrain, &sources.imagery];
    if bake.ground != Ground::Ion && stated.iter().any(|source| source.is_some()) {
        return Err("the scene names its ground's sources, and the film is asked another".into());
    }
    // An entry the bake reads itself needs the catalogue it is read from.
    let mut catalogued = false;
    if bake.terrain.is_none() {
        if let Some(source) = &sources.terrain {
            match relief(source, catalogue)? {
                Named::Asset(asset) => bake.terrain = Some(asset),
                Named::Address(url) => bake.addressed.terrain = Some(url),
                Named::Catalogued(asset) => {
                    bake.terrain = Some(asset);
                    catalogued = true;
                }
            }
        }
    }
    if bake.imagery.is_none() {
        if let Some(source) = &sources.imagery {
            match imagery(source, catalogue)? {
                Named::Asset(asset) => bake.imagery = Some(asset),
                Named::Address(layer) => bake.addressed.imagery = Some(layer),
                Named::Catalogued(asset) => {
                    bake.imagery = Some(asset);
                    catalogued = true;
                }
            }
        }
    }
    // Each survey the scene asks for, laid over the relief above in the
    // scene's own order. None where it asks for none.
    if bake.surveys.is_empty() {
        for source in &sources.surveys {
            bake.surveys.push(survey(source, catalogue)?);
            catalogued = true;
        }
    }
    if catalogued {
        bake.catalogue = catalogue.cloned();
    }
    let film = match film.ground_wanted() {
        Some(wanted) => {
            let heights = bake.relief(wanted.level, &wanted.places).await?;
            film.over_ground(&heights)?
        }
        None => film,
    };
    let viewport = [bake.viewport.0, bake.viewport.1];
    bake.poses = film.views(viewport)?.iter().map(posed).collect();
    Ok(film)
}

/// How the bake asks for a source: an asset of the service by its number,
/// or an address ([`tuile_bake::addressed::Addressed`]).
#[derive(Debug, Clone, PartialEq)]
enum Named<A> {
    Asset(i64),
    Address(A),
    /// An entry of the catalogue the bake reads itself, by the number its
    /// id gives ([`catalogue_asset`]): a relief surveyed from the air, an
    /// imagery over part of the world. A film hands the bake a
    /// [`CatalogueSources`] to answer those numbers.
    Catalogued(i64),
}

/// The relief `source` names, `catalogue` reading its entry.
fn relief(source: &SceneSource, catalogue: Option<&Catalogue>) -> Result<Named<url::Url>, Error> {
    match source {
        SceneSource::Asset(asset) => Ok(Named::Asset(asset_of(asset)?)),
        SceneSource::Url(text) => Ok(Named::Address(address(text)?)),
        SceneSource::Catalogue(id) => {
            let entry = entry(catalogue, id)?;
            if entry.kind != Kind::Terrain {
                return Err(format!("the catalogue's {id:?} is no relief").into());
            }
            entry
                .ellipsoidal_heights()
                .map_err(|why| format!("{id}: {why}"))?;
            match &entry.reader {
                Reader::QuantizedMesh { url } => Ok(Named::Address(url.clone())),
                Reader::AssetService { asset } => Ok(Named::Asset(*asset)),
                // A survey is laid over the ground, never the ground
                // itself: it has no tile below the level it begins at, so
                // a globe whose relief were one would have nothing coarse
                // to draw anywhere — black, everywhere.
                _ if is_survey(entry) => Err(format!(
                    "the catalogue's {id:?} is a relief surveyed from the air, which is laid over \
                     the ground and is not one: name it under `ground.surveyed`"
                )
                .into()),
                _ => Err(format!(
                    "the catalogue's {id:?}: a relief a film reads from a `layer.json` or an asset"
                )
                .into()),
            }
        }
        SceneSource::Tiles { .. } => Err("a relief from a template of tiles".into()),
    }
}

/// A relief `source` names to be **laid over** the ground: a survey, and
/// nothing else. Read by the bake's own sources, by the number the
/// catalogue's id gives.
fn survey(source: &SceneSource, catalogue: Option<&Catalogue>) -> Result<i64, Error> {
    let SceneSource::Catalogue(id) = source else {
        return Err("a survey laid over the ground is named in the catalogue".into());
    };
    let entry = entry(catalogue, id)?;
    if !is_survey(entry) {
        return Err(format!(
            "the catalogue's {id:?} is no survey: what is laid over the ground is a relief \
             surveyed from the air, read from a coverage service, a catalogue of scenes or a \
             grid of files"
        )
        .into());
    }
    entry
        .ellipsoidal_heights()
        .map_err(|why| format!("{id}: {why}"))?;
    Ok(catalogue_asset(id))
}

/// The imagery `source` names, `catalogue` reading its entry.
fn imagery(
    source: &SceneSource,
    catalogue: Option<&Catalogue>,
) -> Result<Named<TemplateLayer>, Error> {
    match source {
        SceneSource::Asset(asset) => Ok(Named::Asset(asset_of(asset)?)),
        SceneSource::Tiles {
            template,
            geographic,
            max_level,
        } => {
            address(template)?;
            Ok(Named::Address(template_layer(
                template,
                *geographic,
                *max_level,
            )))
        }
        SceneSource::Catalogue(id) => {
            let entry = entry(catalogue, id)?;
            if !matches!(entry.kind, Kind::Imagery | Kind::Map) {
                return Err(format!("the catalogue's {id:?} is no imagery").into());
            }
            // An imagery of one country, or of any part of the world, is
            // read by the catalogue's own sources: there it is drawn as a
            // layer over the imagery under it, and where it stops that one
            // shows. Never a hole.
            if covers_part(entry) {
                return Ok(Named::Catalogued(catalogue_asset(id)));
            }
            let latest = entry
                .date
                .as_ref()
                .map_or(0, |d| d.vintages.len().saturating_sub(1));
            match entry.reader_for(latest) {
                Reader::AssetService { asset } => Ok(Named::Asset(asset)),
                Reader::TileTemplate(reader) => {
                    let text = reader.template.as_str();
                    let plain = tuile_core::template::TileTemplate::parse(text) == reader.template;
                    let (first, max_level) = match entry.coverage.zoom {
                        Some((first, last)) => (first, Some(last)),
                        None => (0, None),
                    };
                    let geographic = match reader.grid {
                        tuile_catalogue::entry::Grid::WebMercator => false,
                        tuile_catalogue::entry::Grid::Geographic => true,
                        tuile_catalogue::entry::Grid::Projected(_) => {
                            return Err(format!(
                            "the catalogue's {id:?}: a projected grid, which a film does not read"
                        )
                            .into())
                        }
                    };
                    if !plain || first != 0 || reader.tile_size != 256 {
                        return Err(format!(
                            "the catalogue's {id:?}: a template a film reads is plain, from level 0, of 256-pixel tiles"
                        )
                        .into());
                    }
                    address(text)?;
                    Ok(Named::Address(template_layer(text, geographic, max_level)))
                }
                _ => Err(format!(
                    "the catalogue's {id:?}: an imagery a film reads from a template or an asset"
                )
                .into()),
            }
        }
        SceneSource::Url(_) => Err("an imagery from the address of a description".into()),
    }
}

/// The catalogue's entry `id`: one a film can read with no credential.
fn entry<'a>(catalogue: Option<&'a Catalogue>, id: &str) -> Result<&'a Source, Error> {
    let catalogue = catalogue.ok_or_else(|| {
        format!("the scene names the catalogue's {id:?}, and the film is given no catalogue")
    })?;
    let entry = catalogue
        .get(id)
        .ok_or_else(|| format!("the catalogue has no {id:?}"))?;
    if entry.credential.is_some() {
        return Err(format!(
            "the catalogue's {id:?} is read with a credential: a film reads its sources with none"
        )
        .into());
    }
    Ok(entry)
}

/// `text`, an `http` or `https` address.
fn address(text: &str) -> Result<url::Url, Error> {
    let url = url::Url::parse(text).map_err(|e| format!("{text}: not an address: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("{text}: not an http or https address").into());
    }
    Ok(url)
}

/// An imagery template a scene names, fetched with no credential.
fn template_layer(template: &str, geographic: bool, max_level: Option<u32>) -> TemplateLayer {
    TemplateLayer {
        key: "scene".to_owned(),
        asset: 0,
        template: template.to_owned(),
        geographic,
        max_level,
        token_header: None,
        issuer: None,
    }
}

fn posed(view: &BakedView) -> tuile_tape::Frame {
    tuile_tape::Frame {
        position: view.position,
        direction: view.direction,
        up: view.up,
        fovy: view.fovy_rad,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CATALOGUE: &str = r#"
schema_version = 1

[[source]]
id = "example.aerial"
name = "Aerial"
kind = "imagery"
reader = "tile-template"
template = "https://a.example.org/{z}/{x}/{y}.jpg"
crs = 3857
licence = "CC-BY-4.0"
attribution = "(c) Aerial"

[[source]]
id = "example.keyed"
name = "Keyed aerial"
kind = "imagery"
reader = "tile-template"
template = "https://k.example.org/{z}/{x}/{y}.jpg"
crs = 3857
licence = "proprietary"
attribution = "(c) Keyed aerial"
credential = { name = "EXAMPLE_KEY", header = "X-Key" }

[[source]]
id = "example.relief"
name = "Relief"
kind = "terrain"
reader = "quantized-mesh"
url = "https://t.example.org/layer.json"
vertical_datum = "ellipsoid"
licence = "CC-BY-4.0"
attribution = "(c) Relief"

[[source]]
id = "example.survey"
name = "Survey relief"
kind = "terrain"
reader = "file-grid"
template = "https://s.example.org/{e}_{n}.tif"
crs = 2154
square_size = 1000.0
elevation_encoding = "geotiff"
vertical_datum = "ellipsoid"
bbox = [2.0, 42.4, 3.2, 42.9]
zoom = [12, 18]
licence = "etalab-2.0"
attribution = "(c) Survey"

[[source]]
id = "example.ortho"
name = "National ortho"
kind = "imagery"
reader = "tile-template"
template = "https://o.example.org/{z}/{x}/{y}.jpg"
crs = 3857
bbox = [-5.3, 41.2, 9.7, 51.2]
zoom = [0, 19]
licence = "etalab-2.0"
attribution = "(c) National ortho"
"#;

    fn catalogue() -> Catalogue {
        let loaded = Catalogue::read(CATALOGUE.as_bytes()).expect("a document");
        assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
        loaded.catalogue
    }

    fn id(id: &str) -> SceneSource {
        SceneSource::Catalogue(id.to_owned())
    }

    /// **A scene's sources are asked for as the viewer asks for them**: an
    /// address by itself, a catalogue entry by what its reader names, an
    /// asset by its number.
    #[test]
    fn a_scenes_sources_are_named_to_the_bake() {
        let catalogue = catalogue();
        let relief_at = "https://t.example/relief/layer.json";
        assert_eq!(
            relief(&SceneSource::Url(relief_at.to_owned()), None).unwrap(),
            Named::Address(url::Url::parse(relief_at).unwrap())
        );
        assert_eq!(
            relief(&id("example.relief"), Some(&catalogue)).unwrap(),
            Named::Address(url::Url::parse("https://t.example.org/layer.json").unwrap())
        );
        let tiles = SceneSource::Tiles {
            template: "https://t.example/{z}/{x}/{y}.webp".to_owned(),
            geographic: true,
            max_level: Some(17),
        };
        let Named::Address(layer) = imagery(&tiles, None).unwrap() else {
            panic!("an address");
        };
        assert_eq!(layer.template, "https://t.example/{z}/{x}/{y}.webp");
        assert!(layer.geographic);
        assert_eq!(layer.max_level, Some(17));
        let Named::Address(layer) = imagery(&id("example.aerial"), Some(&catalogue)).unwrap()
        else {
            panic!("an address");
        };
        assert_eq!(layer.template, "https://a.example.org/{z}/{x}/{y}.jpg");
        assert!(!layer.geographic);
        let asset = SceneSource::Asset(tuile_scene::AssetService {
            service: "ion".to_owned(),
            asset: 3954,
        });
        assert_eq!(imagery(&asset, None).unwrap(), Named::Asset(3954));
    }

    /// **A relief surveyed from the air and an imagery of one country are
    /// drawn by a film**: both are asked of the film's own sources by the
    /// number the catalogue's id gives, which is how the viewer asks for
    /// them. A film that refused them drew the world's coarse relief under
    /// a scene that named the fine one, and drew no national imagery at
    /// all.
    #[test]
    fn a_survey_and_a_part_of_the_world_are_read_by_a_film() {
        let catalogue = catalogue();
        assert_eq!(
            survey(&id("example.survey"), Some(&catalogue)).unwrap(),
            catalogue_asset("example.survey")
        );
        assert_eq!(
            imagery(&id("example.ortho"), Some(&catalogue)).unwrap(),
            Named::Catalogued(catalogue_asset("example.ortho"))
        );
        // And the world's own sources are still named as they were: the
        // covering layer is read beside them, not in place of them.
        assert_eq!(
            relief(&id("example.relief"), Some(&catalogue)).unwrap(),
            Named::Address(url::Url::parse("https://t.example.org/layer.json").unwrap())
        );
    }

    /// **A survey is laid over the ground and is never the ground**: it
    /// has no tile below the level it begins at, so a globe whose relief
    /// were one would have nothing coarse to draw anywhere — black,
    /// everywhere. Named as the ground it is refused, and the refusal says
    /// where to name it instead; a world relief named as a survey is
    /// refused as no survey.
    #[test]
    fn a_survey_is_laid_over_the_ground_and_is_never_the_ground() {
        let catalogue = catalogue();
        let why = relief(&id("example.survey"), Some(&catalogue))
            .expect_err("a survey is no ground")
            .to_string();
        assert!(why.contains("ground.surveyed"), "{why}");
        let why = survey(&id("example.relief"), Some(&catalogue))
            .expect_err("a world relief is no survey")
            .to_string();
        assert!(why.contains("no survey"), "{why}");
        let why = survey(
            &SceneSource::Url("https://t.example/layer.json".to_owned()),
            None,
        )
        .expect_err("a survey is named in the catalogue")
        .to_string();
        assert!(why.contains("catalogue"), "{why}");
    }

    /// What a film cannot read is refused by name: an entry with no
    /// catalogue, one it lacks, one read with a credential, one of the
    /// wrong kind, and an address that is none.
    #[test]
    fn a_source_a_film_cannot_read_is_refused() {
        let catalogue = catalogue();
        for (refused, says) in [
            (relief(&id("example.relief"), None), "no catalogue"),
            (
                relief(&id("example.none"), Some(&catalogue)),
                "no \"example.none\"",
            ),
            (relief(&id("example.aerial"), Some(&catalogue)), "no relief"),
            (
                imagery(&id("example.keyed"), Some(&catalogue)).map(|_| Named::Asset(0)),
                "credential",
            ),
            (
                imagery(&id("example.relief"), Some(&catalogue)).map(|_| Named::Asset(0)),
                "no imagery",
            ),
            (
                relief(
                    &SceneSource::Url("ftp://t.example/layer.json".to_owned()),
                    None,
                ),
                "http",
            ),
        ] {
            let why = refused.expect_err(says).to_string();
            assert!(why.contains(says), "{why}");
        }
    }
}
