// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Real documents: the design's own examples, and scenes written for this
//! crate, read, digested, compiled and mapped to the engine.

#![allow(clippy::unwrap_used, clippy::panic)]

use tuile_atmosphere::AtmosphereParams;
use tuile_scene::compile::{ResolvedAtmosphere, ResolvedSun};
use tuile_scene::engine::air_at;
use tuile_scene::sky::Ephemeris;
use tuile_scene::{from_json, from_yaml, At, Document, ErrorKind, Switch};

/// A fragment of the design, made a document.
fn fragment(text: &str) -> Result<Document, tuile_scene::SceneError> {
    from_yaml(&format!("scene: 0\n{text}"))
}

#[test]
fn the_designs_sky_reads() {
    let document = fragment(include_str!("examples/design-7-sky.yaml")).unwrap();
    let sky = document.compile().sky;
    assert_eq!(sky.sun, ResolvedSun::Real);
    assert_eq!(sky.moon, Ephemeris::Real);
    assert_eq!(sky.stars, Switch::On);
}

#[test]
fn the_designs_look_reads() {
    let document = fragment(include_str!("examples/design-7-look.yaml")).unwrap();
    let look = document.compile().look;
    assert_eq!(look.contrast.at(0.0), 1.05);
    assert_eq!(look.saturation.at(0.0), 0.95);
    assert_eq!(look.white_balance, [1.0; 3]);
}

/// The design's `time` example reads whole: its clock that varies, and its
/// chapters.
#[test]
fn the_designs_time_reads() {
    let document = fragment(include_str!("examples/design-7-time.yaml")).unwrap();
    let chapters = document.time.as_ref().unwrap().chapters.clone().unwrap();
    assert_eq!(chapters["climb"], 30.0);
    // 1200 scene seconds at the 30th shown second, linear between keys, the
    // world held after 90 s.
    let scene = document.compile();
    assert_eq!(scene.scene_s(0.0), 0.0);
    assert_eq!(scene.scene_s(30.0), 1200.0);
    assert_eq!(scene.scene_s(40.0), 1300.0);
    assert_eq!(scene.scene_s(120.0), 5400.0);
    // And read back: the first shown second a scene second is reached at.
    assert_eq!(scene.shown_s(0.0), Some(0.0));
    assert!((scene.shown_s(1300.0).unwrap() - 40.0).abs() < 1e-9);
    assert_eq!(scene.shown_s(5401.0), None);
    // Its date alone reads.
    let document = fragment("time:\n  at: \"2026-06-21T13:05:00Z\"\n").unwrap();
    assert_eq!(
        document.compile().at,
        At::Instant {
            text: "2026-06-21T13:05:00Z".to_owned(),
            unix_seconds: 1_782_047_100.0,
        }
    );
}

/// The design's `atmosphere` example starts from `looks.alpine-evening`, an
/// atmosphere from an import, which nothing in a single document can
/// resolve: refused by capability. Without that line it reads, and its haze
/// and towns are what the engine does not take.
#[test]
fn the_designs_atmosphere_needs_an_import_and_reads_without_it() {
    let text = include_str!("examples/design-7-atmosphere.yaml");
    let error = fragment(text).unwrap_err();
    assert_eq!(error.path.pointer(), "/atmosphere/use");
    assert!(
        matches!(error.kind, ErrorKind::NotInThisVersion { .. }),
        "{error}"
    );

    let without: String = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("use:"))
        .map(|line| format!("{line}\n"))
        .collect();
    let scene = fragment(&without).unwrap().compile();
    let air = air_at(&scene, 0.0, 0.0);
    let not_taken: Vec<String> = air.not_taken.iter().map(|n| n.path.pointer()).collect();
    assert_eq!(
        not_taken,
        [
            "/atmosphere/refraction",
            "/atmosphere/haze",
            "/atmosphere/towns"
        ]
    );
    // Clarity 0.8: four fifths of the way from the hazy preset to the clear.
    let params = air.params.unwrap();
    assert!((params.turbidity() - (0.8 * 1.3 + 0.2 * 4.0)).abs() < 1e-12);
}

/// Section 5b's atmosphere is `use` of a part named in `define`, with its
/// arguments: neither is in this version.
#[test]
fn the_designs_brought_atmosphere_needs_define() {
    let error = fragment(include_str!("examples/design-5b-atmosphere.yaml")).unwrap_err();
    assert!(
        matches!(error.kind, ErrorKind::NotInThisVersion { .. }),
        "{error}"
    );
}

/// Section 5b's sky lists the shipped Sun among the bodies, where this model
/// keeps it under `sky.sun`.
#[test]
fn the_designs_bodies_list_the_sun_twice() {
    let error = fragment(include_str!("examples/design-5b-sky-bodies.yaml")).unwrap_err();
    assert_eq!(error.path.pointer(), "/sky/bodies/0");
    assert_eq!(
        error.kind,
        ErrorKind::Conflict {
            other: "/sky/sun".to_owned()
        }
    );
}

#[test]
fn one_scene_in_two_notations_has_one_digest() {
    let yaml = from_yaml(include_str!("examples/evening.yaml")).unwrap();
    let json = from_json(include_str!("examples/evening.json")).unwrap();
    assert_eq!(yaml, json);
    assert_eq!(yaml.digest(), json.digest());
    assert_eq!(yaml.to_canonical_json(), json.to_canonical_json());
}

/// The digest is pinned: a change to the canonical form, the model's
/// serialisation or the hash moves it, and every film named by a digest
/// with it. Computed independently of this crate, by RFC 8785 over the JSON
/// file and SHA-256.
#[test]
fn the_evening_digest_is_stable() {
    let document = from_json(include_str!("examples/evening.json")).unwrap();
    assert_eq!(
        document.to_canonical_json(),
        concat!(
            r#"{"atmosphere":{"aerial_perspective":"on","clarity":{"keys":[[0,0.4],[3600,0.85]]},"#,
            r#""refraction":"off","use":"clear"},"#,
            r#""look":{"contrast":1.05,"exposure_ev":{"keys":[[0,0.5],[20,1]]},"ground":"lit","#,
            r#""saturation":0.95,"white_balance":"daylight"},"#,
            r#""scene":0,"sky":{"moon":"real","stars":"on","sun":"real"},"#,
            r#""time":{"at":"2026-06-21T18:30:00+02:00"}}"#
        )
    );
    assert_eq!(
        document.digest().to_string(),
        "sha256:a0275bee2a43ad297f39a448188530f4dbc63d73a75fffe398aba89d21e9f00d"
    );
}

#[test]
fn the_evening_compiles_and_maps_to_the_engine() {
    let scene = from_yaml(include_str!("examples/evening.yaml"))
        .unwrap()
        .compile();
    assert_eq!(
        scene.at,
        At::Instant {
            text: "2026-06-21T18:30:00+02:00".to_owned(),
            unix_seconds: 1_782_059_400.0,
        }
    );
    let start = air_at(&scene, 0.0, 0.0);
    assert!(start.not_taken.is_empty(), "{:?}", start.not_taken);
    let params = start.params.unwrap();
    assert!((params.turbidity() - (0.4 * 1.3 + 0.6 * 4.0)).abs() < 1e-12);
    // Every other number is the engine's own.
    assert_eq!(
        params,
        AtmosphereParams::default().with_turbidity(0.4 * 1.3 + 0.6 * 4.0)
    );
    assert_eq!(start.look.exposure_ev, Some(0.5));
    assert_eq!(start.look.contrast, Some(1.05f64 as f32));

    let later = air_at(&scene, 3600.0, 10.0);
    let params = later.params.unwrap();
    assert!((params.turbidity() - (0.85 * 1.3 + 0.15 * 4.0)).abs() < 1e-12);
    assert_eq!(later.look.exposure_ev, Some(0.75));
}

#[test]
fn the_empty_document_is_todays_sky_and_air() {
    let scene = from_yaml("scene: 0\n").unwrap().compile();
    assert_eq!(scene.at, At::Now);
    assert_eq!(scene.sky.sun, ResolvedSun::Real);
    assert_eq!(scene.sky.moon, Ephemeris::Real);
    assert_eq!(scene.sky.stars, Switch::On);
    let air = air_at(&scene, 0.0, 0.0);
    // Bit for bit the engine's default atmosphere.
    assert_eq!(air.params, Some(AtmosphereParams::default()));
    assert_eq!(air.look.exposure_ev, None);
    assert_eq!(air.look.contrast, Some(1.0));
    assert_eq!(air.look.saturation, Some(1.0));
    assert!(air.not_taken.is_empty());
}

#[test]
fn the_presets_are_the_engines_presets() {
    for (name, params) in [
        ("clear", AtmosphereParams::clear()),
        ("hazy", AtmosphereParams::hazy()),
    ] {
        let scene = from_yaml(&format!("scene: 0\natmosphere:\n  use: {name}\n"))
            .unwrap()
            .compile();
        assert_eq!(air_at(&scene, 0.0, 0.0).params, Some(params), "{name}");
    }
}

#[test]
fn brought_parts_are_declared_and_not_taken() {
    let document = from_yaml(include_str!("examples/brought.yaml")).unwrap();
    let scene = document.compile();
    assert_eq!(scene.sky.bodies.len(), 2);
    assert_eq!(scene.sky.bodies[0].name(), "second-moon");
    // A backdrop replaces the stars.
    assert_eq!(scene.sky.stars, Switch::Off);
    assert!(scene.sky.backdrop.is_some());
    let air = air_at(&scene, 0.0, 0.0);
    assert_eq!(air.params, None);
    let not_taken: Vec<String> = air.not_taken.iter().map(|n| n.path.pointer()).collect();
    assert_eq!(not_taken, ["/atmosphere/medium"]);
}

#[test]
fn a_diagram_has_no_air_and_a_sun_that_turns() {
    let scene = from_yaml(include_str!("examples/diagram.yaml"))
        .unwrap()
        .compile();
    assert_eq!(scene.atmosphere, ResolvedAtmosphere::Off);
    // A Sun set by hand keeps no Moon unless the document sets one.
    assert_eq!(scene.sky.moon, Ephemeris::Off);
    let ResolvedSun::Fixed(direction) = &scene.sky.sun else {
        panic!("a Sun set by hand");
    };
    assert_eq!(direction.azimuth_deg.at(10.0).0, 60.0);
    assert_eq!(direction.azimuth_deg.at(50.0).0, 240.0 + 119.0 / 2.0);
    let air = air_at(&scene, 0.0, 0.0);
    assert_eq!(air.params, None);
    let not_taken: Vec<String> = air.not_taken.iter().map(|n| n.path.pointer()).collect();
    assert_eq!(not_taken, ["/look/ground"]);
}

/// Every example written for this crate reads back from its own canonical
/// form and from its own YAML to the same document.
#[test]
fn every_example_reads_back_from_both_notations() {
    for text in [
        include_str!("examples/evening.yaml"),
        include_str!("examples/brought.yaml"),
        include_str!("examples/diagram.yaml"),
    ] {
        let document = from_yaml(text).unwrap();
        assert_eq!(from_json(&document.to_canonical_json()).unwrap(), document);
        assert_eq!(from_yaml(&document.to_yaml()).unwrap(), document);
        document.validate().unwrap();
    }
}

/// The documents every surface builds (Rust, TypeScript, Python), with the
/// digest each must reach. The digests were computed outside this crate.
/// `authoring` is `evening` with an authoring tool's value beside it, and
/// reaches the evening's digest.
const SHARED: [(&str, &str); 13] = [
    ("empty", include_str!("shared/empty.json")),
    ("evening", include_str!("shared/evening.json")),
    ("diagram", include_str!("shared/diagram.json")),
    ("bodies", include_str!("shared/bodies.json")),
    ("view", include_str!("shared/view.json")),
    ("tilesets", include_str!("shared/tilesets.json")),
    ("authoring", include_str!("shared/authoring.json")),
    ("flyover", include_str!("shared/flyover.json")),
    ("turn", include_str!("shared/turn.json")),
    ("film", include_str!("shared/film.json")),
    ("reflectance", include_str!("shared/reflectance.json")),
    ("opened", include_str!("shared/opened.json")),
    ("photographs", include_str!("shared/photographs.json")),
];

#[test]
fn the_shared_documents_reach_their_digests() {
    let digests: serde_json::Value =
        serde_json::from_str(include_str!("shared/digests.json")).unwrap();
    assert_eq!(digests.as_object().unwrap().len(), SHARED.len());
    for (name, text) in SHARED {
        let document = from_json(text).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            document.digest().to_string(),
            digests[name].as_str().unwrap(),
            "{name}"
        );
        // Each is already canonical but for layout: the model keeps every key.
        let written: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(
            document.to_canonical_json(),
            tuile_scene::write::canonical(&written),
            "{name}"
        );
    }
}

/// A whole first scene — date, pace, eye, relief, pictures — reads the same
/// in both notations, and compiles to what a host opens on.
#[test]
fn the_first_scene_reads_in_both_notations_and_compiles() {
    use tuile_scene::{Camera, Place, Pose, Provider, ResolvedPace, Scheme, Tiles, View};

    let yaml = from_yaml(include_str!("examples/view.yaml")).unwrap();
    let json = from_json(include_str!("examples/view.json")).unwrap();
    assert_eq!(yaml, json);
    assert_eq!(yaml.digest(), json.digest());

    let scene = yaml.compile();
    assert_eq!(scene.pace, ResolvedPace::Rate(30.0));
    assert_eq!(
        scene.at,
        At::Instant {
            text: "2026-06-21T19:12:00+02:00".to_owned(),
            unix_seconds: 1_782_061_920.0,
        }
    );
    // The pose as written, bit for bit, at every instant.
    for shown_s in [0.0, 1.5, 3600.0] {
        assert_eq!(
            scene.view_at(shown_s),
            Ok(Some(View {
                eye: Place {
                    lon: 0.1418,
                    lat: 42.9365,
                    height_m: 3100.0,
                },
                heading_deg: 290.0,
                pitch_deg: 8.0,
                field_deg: None,
                exact: None,
            }))
        );
    }
    assert_eq!(
        scene.camera,
        Some(Camera::fixed(Pose::fixed(
            Place {
                lon: 0.1418,
                lat: 42.9365,
                height_m: 3100.0,
            },
            290.0,
            8.0
        )))
    );
    let ground = scene.ground.unwrap();
    assert_eq!(
        ground.from,
        Provider::Url("https://tiles.example/terrain/layer.json".to_owned())
    );
    assert_eq!(ground.attribution.as_deref(), Some("Example relief"));
    assert_eq!(scene.imagery.len(), 1);
    assert_eq!(scene.imagery[0].name, "aerial");
    assert_eq!(
        scene.imagery[0].from,
        Some(Provider::Tiles(Tiles {
            template: "https://tiles.example/aerial/{z}/{x}/{y}.webp?v=2".to_owned(),
            scheme: Some(Scheme::Webmercator),
            levels: Some([0, 19]),
        }))
    );
}

/// Sources named by a catalogue's ids, one with the name of a credential.
#[test]
fn sources_are_named_by_the_hosts_catalogue() {
    use tuile_scene::Provider;

    let scene = from_yaml(include_str!("examples/catalogue.yaml"))
        .unwrap()
        .compile();
    assert_eq!(
        scene.ground.unwrap().from,
        Provider::Catalogue("example.terrain".to_owned())
    );
    let names: Vec<&str> = scene.imagery.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["survey", "topo"]);
    assert_eq!(
        scene.imagery[0].credential.as_deref(),
        Some("EXAMPLE_TILES_KEY")
    );
    assert_eq!(scene.imagery[1].credential, None);
}

/// The empty document leaves the eye, the relief and the pictures to the
/// host, and runs in real time.
#[test]
fn the_empty_document_leaves_the_view_and_the_sources_to_the_host() {
    let scene = from_yaml("scene: 0\n").unwrap().compile();
    assert_eq!(
        scene.pace,
        tuile_scene::ResolvedPace::Rate(tuile_scene::compile::REAL_TIME_PACE)
    );
    assert_eq!(scene.camera, None);
    assert_eq!(scene.view_at(0.0), Ok(None));
    assert_eq!(scene.ground, None);
    assert!(scene.imagery.is_empty());
}

/// Tilesets from an address, the host's catalogue and an asset service,
/// kept in their order beside the imagery, with their detail and whether
/// they are drawn.
#[test]
fn tilesets_come_from_three_places_and_keep_their_order() {
    use tuile_scene::{AssetService, Provider};

    let scene = from_yaml(include_str!("examples/tilesets.yaml"))
        .unwrap()
        .compile();
    assert_eq!(scene.imagery.len(), 1);
    let names: Vec<&str> = scene.tilesets.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["city", "survey", "campus"]);
    assert_eq!(
        scene.tilesets[0].from,
        Some(Provider::Url(
            "https://tiles.example/city/tileset.json".to_owned()
        ))
    );
    assert_eq!(scene.tilesets[1].detail, Some(2.0));
    assert_eq!(
        scene.tilesets[2].from,
        Some(Provider::AssetService(AssetService {
            service: "main".to_owned(),
            asset: 96188,
        }))
    );
    assert_eq!(scene.tilesets[2].visible, Some(false.into()));
    assert!(!scene.tilesets[2].drawn() && scene.tilesets[0].drawn());
    assert_eq!(scene.tilesets[0].visible, None);
}

/// An imagery layer says what its pictures are, in the engine's own value;
/// left out, they are photographs, as before the key existed.
#[test]
fn an_imagery_layers_pictures_are_the_engines() {
    use tuile_core::raster::Pictures;
    let read = |rest: &str| {
        let text = format!(
            "scene: 0\nlayers:\n  - {{ name: a, kind: imagery, from: {{ catalogue: x }}{rest} }}\n"
        );
        let document = from_yaml(&text).unwrap();
        assert_eq!(from_json(&document.to_canonical_json()).unwrap(), document);
        assert_eq!(from_yaml(&document.to_yaml()).unwrap(), document);
        let pictures = document.compile().imagery[0].pictures;
        (
            Pictures::from(pictures.unwrap_or_default()),
            document.to_canonical_json(),
        )
    };
    assert_eq!(read(", pictures: reflectance").0, Pictures::Reflectance);
    assert_eq!(read(", pictures: photograph").0, Pictures::Photograph);
    let (left_out, written) = read("");
    assert_eq!(left_out, Pictures::Photograph);
    assert!(!written.contains("pictures"), "{written}");
}

/// A tileset says whether the ground under it is replaced or kept; left
/// out, it is replaced, as before the key existed.
#[test]
fn a_tileset_replaces_the_ground_unless_it_keeps_it() {
    use tuile_scene::TilesetGround;
    let document = from_yaml(
        "\
scene: 0
layers:
  - { name: face, kind: tileset, from: { url: \"https://tiles.example/face/tileset.json\" }, ground: replaced }
  - { name: trees, kind: tileset, from: { url: \"https://tiles.example/trees/tileset.json\" }, ground: kept }
  - { name: city, kind: tileset, from: { catalogue: example.city } }
",
    )
    .unwrap();
    let scene = document.compile();
    let grounds: Vec<_> = scene.tilesets.iter().map(|t| t.ground).collect();
    assert_eq!(
        grounds,
        [
            Some(TilesetGround::Replaced),
            Some(TilesetGround::Kept),
            None
        ]
    );
    let replaces: Vec<bool> = scene.tilesets.iter().map(|t| t.replaces_ground()).collect();
    assert_eq!(replaces, [true, false, true]);
    // Both notations carry it.
    assert_eq!(from_json(&document.to_canonical_json()).unwrap(), document);
    assert_eq!(from_yaml(&document.to_yaml()).unwrap(), document);
    assert!(document.to_canonical_json().contains(r#""ground":"kept""#));
}

/// Every document written before the key existed keeps its meaning: each
/// of its tilesets replaces the ground under it.
#[test]
fn every_existing_tileset_still_replaces_the_ground() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../tuile-scene/tests");
    let mut tilesets = 0;
    for sub in ["examples", "shared"] {
        for entry in std::fs::read_dir(format!("{dir}/{sub}")).unwrap() {
            let path = entry.unwrap().path();
            let text = std::fs::read_to_string(&path).unwrap();
            let document = match path.extension().and_then(|e| e.to_str()) {
                Some("yaml") => from_yaml(&text),
                Some("json") if !path.ends_with("digests.json") => from_json(&text),
                _ => continue,
            };
            // The design's fragments are read where they are tested.
            let Ok(document) = document else { continue };
            for tileset in document.compile().tilesets {
                assert_eq!(tileset.ground, None, "{}", path.display());
                assert!(tileset.replaces_ground(), "{}", path.display());
                tilesets += 1;
            }
        }
    }
    assert!(
        tilesets >= 5,
        "the fixtures' tilesets were read: {tilesets}"
    );
}

/// The scenes the documentation site runs in a page: each reads, compiles and
/// names no source of its own, since a page draws its own and refuses a scene
/// that names one. What else a page refuses is the viewer's to say, in its own
/// repository.
#[test]
fn every_scene_of_the_site_reads_and_names_no_source() {
    // The detour through `..` is not redundant: this module is compiled twice,
    // once here and once into `tuile-tests`, which includes it. `CARGO_MANIFEST_DIR`
    // is then that crate's directory, so only a path that climbs to `crates/` and
    // comes back down resolves in both. Shortening it to `/tests/site` builds and
    // passes here, and fails in the archived run with `NotFound`.
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../tuile-scene/tests/site");
    let mut seen = 0;
    for entry in
        std::fs::read_dir(dir).unwrap_or_else(|why| panic!("the site's scenes, in {dir}: {why}"))
    {
        let path = entry.unwrap().path();
        // A directory listing also yields whatever the filesystem left there.
        if path.extension().is_none_or(|kind| kind != "yaml") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let document = from_yaml(&text).unwrap_or_else(|why| panic!("{}: {why}", path.display()));
        assert!(document.ground.is_none(), "{}", path.display());
        assert!(document.compile().tilesets.is_empty(), "{}", path.display());
        assert!(
            !document.to_canonical_json().contains(r#""kind":"imagery""#),
            "{}",
            path.display()
        );
        seen += 1;
    }
    // The count is spelled out, not merely `> 0`: a scene that disappears from
    // the page is the failure this test exists to catch, and a run that read one
    // file out of nine would otherwise pass exactly like a run that read them
    // all. When the page gains or loses a scene, this number moves with it.
    assert_eq!(seen, 9, "the site's scenes, in {dir}");
}
