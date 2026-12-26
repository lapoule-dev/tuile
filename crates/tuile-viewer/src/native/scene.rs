// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A scene file on a desktop's or a phone's command line (`--scene`): read,
//! opened ([`crate::scene::open`]) and handed to what the command line and
//! the configuration file already fill — the start view, the clock, the
//! lighting, the sources by address, the configuration's terrain and
//! layers, the tilesets' switches — so that a window, a terminal and a
//! headless run open it alike, through the paths they already have.
//!
//! The order of precedence is the configuration file's, one step further:
//! a flag wins over the scene, and the scene over the configuration file.
//! What the scene leaves out stays the flags', the file's or the host's.

use std::path::Path;

use crate::config_file::{Settings, TemplateLayer, FIRST_TEMPLATE_ASSET};
use crate::embed::{ImageryChoice, TilesetChoice};
use crate::scene::{Asset, GroundFrom, ImageryFrom, Opened, Refusal};
use crate::start::{given, Invocation};

/// The longest scene file read: a document is a few kilobytes, and
/// anything much larger is not one.
const LONGEST_SCENE: u64 = 1024 * 1024;

/// What a scene says that the session takes once the command line and the
/// configuration are read: the air, and the tilesets.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Taken {
    /// The scene, for its air and its look ([`Opened::tune`], through
    /// `settings::scene`).
    pub opened: Option<Opened>,
    /// The scene's tilesets, on offer beside the host's.
    pub offered: Vec<TilesetChoice>,
    /// Those switched on at the start: the scene's visible ones, when it
    /// names tilesets and `--tileset` does not.
    pub on: Option<Vec<i64>>,
    /// How each joins the scene, by asset (`crate::surface::options`).
    pub fit: Vec<(i64, crate::scene::TilesetFit)>,
}

impl Taken {
    /// The tilesets on offer: the host's, then the scene's it does not have.
    pub(crate) fn offered(&self, host: Vec<TilesetChoice>) -> Vec<TilesetChoice> {
        let mut offered = host;
        for choice in &self.offered {
            if !offered.iter().any(|o| o.asset == choice.asset) {
                offered.push(choice.clone());
            }
        }
        offered
    }
}

/// The scene file at `path`, opened, or the sentence that says why not.
pub(crate) fn read(path: &Path) -> Result<Opened, String> {
    let named = path.display();
    let notation = crate::scene::notation_of(path)
        .ok_or_else(|| format!("--scene {named}: a scene is a .yaml, .yml or .json file"))?;
    let size = std::fs::metadata(path)
        .map_err(|e| format!("--scene {named}: {e}"))?
        .len();
    if size > LONGEST_SCENE {
        return Err(format!(
            "--scene {named}: {size} bytes, more than a scene's {LONGEST_SCENE}"
        ));
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("--scene {named}: {e}"))?;
    crate::scene::open(&text, notation).map_err(|refusal| format!("--scene {named}: {refusal}"))
}

/// The asset `asset` names, if it names the host's own service: `service`,
/// the host's name for it (`Identity::config_section`).
fn of_the_host(asset: &Asset, service: &str) -> Result<i64, Refusal> {
    if asset.service == service {
        Ok(asset.asset)
    } else {
        Err(Refusal {
            path: format!("{}/service", asset.path),
            why: format!(
                "no asset service {:?} here: this viewer's is {service:?}",
                asset.service
            ),
        })
    }
}

/// Hands `opened` to what `invocation` and `settings` already hold, under
/// the flags of `arguments`. `service` is the host's name for its asset
/// service and `layers` its imagery list, the configuration's in place of
/// its own when the file names layers.
pub(crate) fn apply(
    opened: Opened,
    arguments: &[String],
    service: &str,
    layers: &[ImageryChoice],
    invocation: &mut Invocation,
    settings: &mut Settings,
) -> Result<Taken, Refusal> {
    let Invocation::Run {
        view,
        clock,
        addresses,
        imagery,
        tilesets,
        lighting,
        ..
    } = invocation
    else {
        return Ok(Taken::default());
    };
    if let Some(eye) = opened.view {
        crate::start::fill_in(
            view,
            arguments,
            &[
                ("lon".to_owned(), eye.lon),
                ("lat".to_owned(), eye.lat),
                ("altitude".to_owned(), eye.altitude),
                ("heading".to_owned(), eye.heading),
                ("pitch".to_owned(), eye.pitch),
            ],
        );
    }
    if let Some(scene) = opened.clock {
        if !given(arguments, "--time") && !given(arguments, "--time-offset") {
            clock.start = scene.start;
            clock.offset = scene.offset;
        }
        if !given(arguments, "--time-rate") {
            clock.rate = scene.rate;
        }
    }
    if opened.lit && lighting.is_none() {
        *lighting = Some(crate::lighting::Lighting::On);
    }
    match &opened.ground {
        // `--terrain-url` wins: it is the outer of the two.
        Some(GroundFrom::Url(url)) if addresses.terrain.is_none() => {
            addresses.terrain = Some(url.clone());
        }
        Some(GroundFrom::Url(_)) => {}
        Some(GroundFrom::Asset(asset)) => {
            settings.terrain = Some(of_the_host(asset, service)?);
        }
        None => {}
    }
    // `--imagery-template` and `--imagery` win: each names the layer.
    if let Some(layer) = &opened.imagery {
        if addresses.imagery.is_none() && imagery.is_none() {
            let attribution = layer.attribution.as_deref().unwrap_or("");
            let choice = match &layer.from {
                ImageryFrom::Template {
                    template,
                    geographic,
                    max_level,
                } => {
                    settings.templates = vec![TemplateLayer {
                        key: layer.name.clone(),
                        asset: FIRST_TEMPLATE_ASSET,
                        template: template.clone(),
                        geographic: *geographic,
                        max_level: *max_level,
                        token_header: None,
                        issuer: None,
                    }];
                    ImageryChoice::from_template(
                        &layer.name,
                        &layer.name,
                        FIRST_TEMPLATE_ASSET,
                        attribution,
                        template,
                    )
                }
                ImageryFrom::Host { key, path } => {
                    let index = crate::steer::layer_named(layers, key).map_err(|why| Refusal {
                        path: path.clone(),
                        why,
                    })?;
                    let mut choice = layers[index].clone();
                    if let Some(attribution) = &layer.attribution {
                        choice.attribution = attribution.clone();
                    }
                    choice
                }
                ImageryFrom::Asset(asset) => ImageryChoice::new(
                    &layer.name,
                    &layer.name,
                    of_the_host(asset, service)?,
                    attribution,
                ),
            };
            settings.imagery = vec![choice];
        }
    }
    let mut taken = Taken::default();
    for tileset in &opened.tilesets {
        let asset = of_the_host(&tileset.from, service)?;
        taken.offered.push(TilesetChoice::new(&tileset.name, asset));
        taken.fit.push((asset, tileset.fit));
    }
    if !opened.tilesets.is_empty() && tilesets.is_none() {
        taken.on = Some(
            opened
                .tilesets
                .iter()
                .zip(&taken.offered)
                .filter(|(tileset, _)| tileset.visible)
                .map(|(_, choice)| choice.asset)
                .collect(),
        );
    }
    taken.opened = Some(opened);
    Ok(taken)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::TilesetFit;
    use crate::start::{parse, StartView};

    const VALLEY: &str = include_str!("../../scenes/valley.yaml");

    fn valley() -> Opened {
        crate::scene::open(VALLEY, crate::scene::Notation::Yaml).expect("opens")
    }

    fn typed(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    fn host_layers() -> Vec<ImageryChoice> {
        vec![
            ImageryChoice::new("aerial", "Aerial", 2, "© host"),
            ImageryChoice::new("roads", "Roads", 3, "© host"),
        ]
    }

    /// Applies `opened` under `args`; the invocation, settings and what was
    /// taken.
    fn applied(opened: Opened, args: &[&str]) -> (Invocation, Settings, Result<Taken, Refusal>) {
        let args = typed(args);
        let mut invocation = parse(&args).expect("a command line");
        let mut settings = Settings::default();
        let taken = apply(
            opened,
            &args,
            "main",
            &host_layers(),
            &mut invocation,
            &mut settings,
        );
        (invocation, settings, taken)
    }

    /// A tileset whose content stands on the ground reaches the session
    /// so: the ground under it is not refined coarser.
    #[test]
    fn a_tileset_that_keeps_the_ground_is_taken_so() {
        let opened = crate::scene::open(
            "scene: 0\n\
             layers:\n\
             \x20 - { name: trees, kind: tileset, from: { asset-service: { service: main, asset: 41 } }, ground: kept }\n\
             \x20 - { name: face, kind: tileset, from: { asset-service: { service: main, asset: 42 } } }\n",
            crate::scene::Notation::Yaml,
        )
        .expect("opens");
        let (_, _, taken) = applied(opened, &[]);
        let taken = taken.expect("applied");
        assert_eq!(
            taken.fit,
            vec![
                (
                    41,
                    TilesetFit {
                        detail: 1.0,
                        covers_ground: false
                    }
                ),
                (42, TilesetFit::default())
            ]
        );
    }

    /// Every part of the scene reaches the path the viewer already has for
    /// it.
    #[test]
    fn a_scene_fills_what_the_command_line_and_the_file_fill() {
        let (invocation, settings, taken) = applied(valley(), &[]);
        let taken = taken.expect("applied");
        let Invocation::Run {
            view,
            clock,
            addresses,
            lighting,
            ..
        } = invocation
        else {
            panic!("a run")
        };
        assert_eq!(
            view,
            StartView {
                lon: 6.8652,
                lat: 45.8326,
                altitude: 4200.0,
                heading: 135.0,
                pitch: 12.0,
            }
        );
        assert_eq!(clock.start, tuile_atmosphere::Start::At(1_782_061_920.0));
        assert_eq!(clock.rate, 30.0);
        assert_eq!(lighting, Some(crate::lighting::Lighting::On));
        assert_eq!(
            addresses.terrain.map(|u| u.to_string()),
            Some("https://tiles.example/terrain/layer.json".to_owned())
        );
        assert!(addresses.imagery.is_none(), "the configuration's path");
        assert_eq!(settings.imagery.len(), 1);
        assert_eq!(settings.imagery[0].key, "aerial");
        assert_eq!(settings.imagery[0].asset, FIRST_TEMPLATE_ASSET);
        assert_eq!(settings.imagery[0].attribution, "© Example aerial survey");
        assert_eq!(settings.templates.len(), 1);
        assert_eq!(settings.templates[0].asset, FIRST_TEMPLATE_ASSET);
        assert_eq!(settings.templates[0].max_level, Some(19));
        assert!(!settings.templates[0].geographic);
        assert_eq!(
            taken.offered,
            vec![
                TilesetChoice::new("village", 96188),
                TilesetChoice::new("dam", 75343)
            ]
        );
        assert_eq!(taken.on, Some(vec![96188]), "the dam is switched off");
        assert_eq!(
            taken.fit,
            vec![
                (
                    96188,
                    TilesetFit {
                        detail: 2.0,
                        covers_ground: true
                    }
                ),
                (75343, TilesetFit::default())
            ]
        );
        // The host's offer comes first; a tileset it has already is not
        // offered twice.
        assert_eq!(
            taken.offered(vec![TilesetChoice::new("Dam", 75343)]),
            vec![
                TilesetChoice::new("Dam", 75343),
                TilesetChoice::new("village", 96188)
            ]
        );
        let mut air = tuile_atmosphere::AirTuning::default();
        taken.opened.as_ref().expect("the scene").tune(&mut air);
        assert_eq!(air.look.contrast, Some(1.1));
    }

    /// A flag wins over the scene, each for what it says.
    #[test]
    fn a_flag_wins_over_the_scene() {
        let (invocation, settings, taken) = applied(
            valley(),
            &[
                "--lon",
                "2",
                "--time-rate",
                "1",
                "--lighting",
                "off",
                "--terrain-url",
                "https://flag.example/layer.json",
                "--imagery-template",
                "https://flag.example/{z}/{x}/{y}.png",
                "--tileset",
                "7",
            ],
        );
        let taken = taken.expect("applied");
        let Invocation::Run {
            view,
            clock,
            addresses,
            lighting,
            ..
        } = invocation
        else {
            panic!("a run")
        };
        assert_eq!(view.lon, 2.0, "--lon");
        assert_eq!(view.lat, 45.8326, "the scene's, no flag");
        assert_eq!(clock.rate, 1.0, "--time-rate");
        assert_eq!(clock.start, tuile_atmosphere::Start::At(1_782_061_920.0));
        assert_eq!(lighting, Some(crate::lighting::Lighting::Off));
        assert_eq!(
            addresses.terrain.map(|u| u.to_string()),
            Some("https://flag.example/layer.json".to_owned())
        );
        assert!(settings.imagery.is_empty(), "--imagery-template's");
        assert_eq!(taken.on, None, "--tileset's");
    }

    /// A layer of the host's list by key, an asset of the host's service;
    /// anything else is refused at its node.
    #[test]
    fn the_hosts_layers_and_service_are_named_or_refused() {
        let open = |text: &str| {
            crate::scene::open(&format!("scene: 0\n{text}"), crate::scene::Notation::Yaml)
                .expect("opens")
        };
        let (_, settings, taken) = applied(
            open("layers:\n  - { name: base, kind: imagery, from: { catalogue: roads } }\nground:\n  from: { asset-service: { service: main, asset: 1 } }\n"),
            &[],
        );
        taken.expect("applied");
        assert_eq!(settings.imagery[0].asset, 3, "the host's roads");
        assert_eq!(settings.terrain, Some(1));
        let (_, settings, _) = applied(
            open("layers:\n  - { name: base, kind: imagery, from: { asset-service: { service: main, asset: 9 } } }\n"),
            &[],
        );
        assert_eq!(settings.imagery[0].asset, 9);
        assert!(settings.templates.is_empty());
        let (_, _, taken) = applied(
            open("layers:\n  - { name: base, kind: imagery, from: { catalogue: topo } }\n"),
            &[],
        );
        let refusal = taken.expect_err("no such layer");
        assert_eq!(refusal.path, "/layers/0/from/catalogue");
        assert!(refusal.why.contains("aerial, roads"), "{refusal}");
        let (_, _, taken) = applied(
            open("ground:\n  from: { asset-service: { service: other, asset: 1 } }\n"),
            &[],
        );
        assert_eq!(
            taken.expect_err("another service").path,
            "/ground/from/asset-service/service"
        );
        let (_, _, taken) = applied(
            open("layers:\n  - { name: c, kind: tileset, from: { asset-service: { service: other, asset: 1 } } }\n"),
            &[],
        );
        assert_eq!(
            taken.expect_err("another service").path,
            "/layers/0/from/asset-service/service"
        );
    }

    /// A scene whose tilesets are all switched off starts with none on,
    /// not with the last session's.
    #[test]
    fn a_scene_with_every_tileset_off_starts_with_none_on() {
        let opened = crate::scene::open(
            "scene: 0\nlayers:\n  - { name: c, kind: tileset, from: { asset-service: { service: main, asset: 5 } }, visible: false }\n",
            crate::scene::Notation::Yaml,
        )
        .expect("opens");
        let (_, _, taken) = applied(opened, &[]);
        let taken = taken.expect("applied");
        assert_eq!(taken.on, Some(Vec::new()));
        assert_eq!(taken.offered, vec![TilesetChoice::new("c", 5)]);
    }

    /// A host named `main`'s service, its layers, and nothing to connect to.
    struct Host;

    #[async_trait::async_trait]
    impl crate::embed::ViewerHost for Host {
        fn identity(&self) -> crate::embed::Identity {
            crate::embed::Identity {
                config_section: "main".into(),
                ..crate::embed::Identity::default()
            }
        }
        fn terrain(&self) -> crate::embed::TerrainChoice {
            crate::embed::TerrainChoice {
                asset: 1,
                cache: "host".into(),
            }
        }
        fn imagery(&self) -> Vec<ImageryChoice> {
            host_layers()
        }
        async fn connect(&self) -> Result<std::sync::Arc<dyn crate::embed::Sources>, String> {
            Err("not connected in this test".into())
        }
    }

    /// The window's entry: `--scene` read from the command line, its file
    /// opened and applied for the host's service; nothing without it; a
    /// refusal names the file and the node.
    #[test]
    fn the_window_opens_the_scene_its_command_line_names() {
        let dir = tempfile::tempdir().expect("a directory");
        let file = dir.path().join("valley.yaml");
        std::fs::write(&file, VALLEY).expect("written");
        let args = typed(&["--scene", file.to_str().expect("a path"), "--pitch", "45"]);
        let mut invocation = parse(&args);
        let mut settings = Settings::default();
        let taken =
            crate::native::taken_from_the_scene(&Host, &args, &mut invocation, &mut settings)
                .expect("taken");
        assert_eq!(taken.on, Some(vec![96188]));
        assert_eq!(settings.templates.len(), 1);
        let Ok(Invocation::Run { view, .. }) = invocation else {
            panic!("a run")
        };
        assert_eq!(
            (view.lon, view.pitch),
            (6.8652, 45.0),
            "the scene's, the flag's"
        );

        let args = typed(&["--lon", "3"]);
        let mut invocation = parse(&args);
        let mut settings = Settings::default();
        let taken =
            crate::native::taken_from_the_scene(&Host, &args, &mut invocation, &mut settings)
                .expect("nothing to take");
        assert_eq!(taken, Taken::default());
        assert_eq!(settings, Settings::default());

        let other = dir.path().join("other.yaml");
        std::fs::write(
            &other,
            "scene: 0\nground:\n  from: { asset-service: { service: elsewhere, asset: 4 } }\n",
        )
        .expect("written");
        let args = typed(&["--scene", other.to_str().expect("a path")]);
        let mut invocation = parse(&args);
        let why = crate::native::taken_from_the_scene(
            &Host,
            &args,
            &mut invocation,
            &mut Settings::default(),
        )
        .expect_err("another service");
        assert!(
            why.contains("other.yaml") && why.contains("/ground/from/asset-service/service"),
            "{why}"
        );
    }

    /// A headless run opens the same scene through the same reading: its
    /// eye, its date and pace, its air, its tilesets and their details, and
    /// its sources in place of the host's.
    #[cfg(feature = "control")]
    #[test]
    fn a_headless_run_opens_the_scene_alike() {
        let dir = tempfile::tempdir().expect("a directory");
        let file = dir.path().join("valley.yaml");
        std::fs::write(&file, VALLEY).expect("written");
        let start = crate::control::Start::new(std::sync::Arc::new(Host), dir.path())
            .scene(&file)
            .expect("opens");
        assert_eq!(
            (start.view.lon, start.view.lat, start.view.altitude),
            (6.8652, 45.8326, 4200.0)
        );
        assert_eq!((start.view.heading, start.view.pitch), (135.0, 12.0));
        assert_eq!(start.lit_at, 1_782_061_920.0);
        assert_eq!(start.pace, 30.0);
        assert_eq!(start.air.look.contrast, Some(1.1));
        assert_eq!(start.tilesets, vec![96188]);
        assert_eq!(
            start.tilesets_offered,
            vec![
                TilesetChoice::new("village", 96188),
                TilesetChoice::new("dam", 75343)
            ]
        );
        assert_eq!(
            start.tileset_fit,
            vec![
                (
                    96188,
                    TilesetFit {
                        detail: 2.0,
                        covers_ground: true
                    }
                ),
                (75343, TilesetFit::default())
            ]
        );
        let imagery = start.host.imagery();
        assert_eq!(imagery.len(), 1);
        assert_eq!(imagery[0].asset, FIRST_TEMPLATE_ASSET);
        // A scene lit for `now` keeps the run's stated instant.
        let now = dir.path().join("now.yaml");
        std::fs::write(&now, "scene: 0\ntime:\n  at: now\n").expect("written");
        let start = crate::control::Start::new(std::sync::Arc::new(Host), dir.path())
            .scene(&now)
            .expect("opens");
        assert_eq!(start.lit_at, crate::control::MIDSUMMER_NOON);
        assert_eq!(start.pace, 1.0);
        let refused = dir.path().join("refused.yaml");
        std::fs::write(&refused, "scene: 0\nsky:\n  stars: off\n").expect("written");
        let why = crate::control::Start::new(std::sync::Arc::new(Host), dir.path())
            .scene(&refused)
            .expect_err("refused")
            .to_string();
        assert!(why.contains("/sky/stars"), "{why}");
    }

    /// A file is read by its notation, and refused with its name.
    #[test]
    fn a_scene_file_is_read_by_its_name() {
        let dir = tempfile::tempdir().expect("a directory");
        let yaml = dir.path().join("valley.yaml");
        std::fs::write(&yaml, VALLEY).expect("written");
        assert_eq!(read(&yaml).expect("opens"), valley());
        let toml = dir.path().join("valley.toml");
        std::fs::write(&toml, VALLEY).expect("written");
        assert!(read(&toml).expect_err("not a scene").contains(".yaml"));
        let wrong = dir.path().join("wrong.yaml");
        std::fs::write(&wrong, "scene: 0\nsky:\n  moon: off\n").expect("written");
        let why = read(&wrong).expect_err("refused");
        assert!(
            why.contains("wrong.yaml") && why.contains("/sky/moon"),
            "{why}"
        );
        let missing = read(&dir.path().join("gone.yaml")).expect_err("no file");
        assert!(missing.contains("gone.yaml"), "{missing}");
    }
}
