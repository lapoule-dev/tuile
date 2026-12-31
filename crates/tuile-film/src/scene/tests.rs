// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

use super::*;
use tuile_scene::camera::ecef;

const FILM: &str = include_str!("../../../tuile-scene/tests/shared/film.json");
const PICTURE: [f64; 2] = [1920.0, 1080.0];

fn read(text: &str) -> Result<SceneFilm, Refusal> {
    SceneFilm::of(&tuile_scene::from_json(text).expect("a scene"), 25.0)
}

/// The film over a plane at 1 500 m, which its first eyes are under.
fn film() -> SceneFilm {
    let film = read(FILM).expect("a film");
    let places = film.ground_wanted().expect("a clearance").places.len();
    film.over_ground(&vec![Some(1_500.0); places])
        .expect("a ground")
}

/// The frames' cameras are the scene's own views, one for one, held over
/// the ground given.
#[test]
fn a_films_cameras_are_the_scenes_views() {
    let film = film();
    let views = film.views(PICTURE).expect("a ground");
    assert_eq!((film.frames(), views.len()), (600, 600));
    for (frame, seen) in (1..).zip(&views) {
        let view = film.scene().view_at(film.shown_s(frame));
        let view = view.expect("a ground").expect("a camera");
        assert!(view.eye.height_m >= 1_560.0 - 1e-6);
        assert!(ecef(view.eye).distance(DVec3::from_array(seen.position)) < 1e-6);
        assert!(view.forward().distance(DVec3::from_array(seen.direction)) < 1e-9);
        assert_eq!(
            Some(seen.fovy_rad),
            view.field_deg.map(f64::to_radians),
            "frame {frame}"
        );
    }
}

/// No camera is given before the ground the scene is held over was.
#[test]
fn a_film_whose_ground_was_not_given_has_no_cameras() {
    assert!(read(FILM).expect("a film").views(PICTURE).is_err());
}

/// The light follows the scene's keyed clock: no one step a frame says it.
#[test]
fn a_frame_is_lit_for_its_own_instant() {
    let film = film();
    let instant = |frame: u32| film.instant(frame).expect("a date");
    // 8 s in, an hour later; 14 s in, two and a half.
    assert!((instant(201) - instant(1) - 3_600.0).abs() < 1e-6);
    assert!((instant(351) - instant(1) - 9_000.0).abs() < 1e-6);
    let mut overlays = film.overlays(Look::default());
    for frame in [1, 201, 351] {
        let light = overlays.light(frame).expect("a light");
        assert_eq!(light.instant, Some(instant(frame)));
    }
}

/// The route is laid on every frame once it has left its start, and the
/// name is there while the walk passes: under a tenth of its em over its
/// place, and as tall as it says.
#[test]
fn a_frame_shows_its_route_and_its_name() {
    let film = film();
    let views = film.views(PICTURE).expect("a ground");
    let mut overlays = film.overlays(Look::default());
    let mut layers = Placer::default();
    let (mut routes, mut names) = (0, 0);
    for (frame, seen) in (1u32..).zip(&views).step_by(5) {
        let mut shapes = Vec::new();
        overlays.frame(frame, &OverlayCamera::of(*seen, 16.0 / 9.0), &mut shapes);
        overlays.grounded(frame, &mut layers);
        routes += u32::from(!layers.is_empty());
        let shown = film.scene().texts[0].shown_at(film.shown_s(frame));
        assert_eq!(!shapes.is_empty(), shown, "frame {frame}");
        names += shapes.len() as u32;
        for name in &shapes {
            let tall = height_px(name, seen);
            // 30 lines of 1080: 32.4 px an em, and a capital 0.73 of it.
            assert!((0.7 * 32.4..=32.4).contains(&tall), "{tall} px");
        }
    }
    assert!(routes >= 118, "the route is on {routes} of 120 frames");
    assert!((10..=20).contains(&names), "3 s of 24: {names} of 120");
}

fn height_px(mesh: &OverlayMesh, seen: &BakedView) -> f64 {
    let up = DVec3::from_array(seen.up);
    let origin = DVec3::from_array(mesh.origin_ecef);
    let away = (origin - DVec3::from_array(seen.position)).dot(DVec3::from_array(seen.direction));
    let (low, high) = mesh
        .positions
        .iter()
        .map(|p| DVec3::from_array(p.map(f64::from)).dot(up))
        .fold((f64::MAX, f64::MIN), |(low, high), y| {
            (low.min(y), high.max(y))
        });
    (high - low) / (2.0 * (seen.fovy_rad / 2.0).tan() * away) * seen.viewport_px[1]
}

/// The film is named by its document and its cadence.
#[test]
fn a_film_is_named_by_its_scene() {
    let name = |text: &str| format!("{:?}", read(text).expect("a film"));
    assert_eq!(name(FILM), name(FILM));
    assert_ne!(name(FILM), name(&FILM.replace("#f2c14e", "#f2c14f")));
}

/// What a film cannot show as the scene says is refused at its node.
#[test]
fn what_a_film_cannot_show_is_refused_by_name() {
    let then = r##""camera":{"then":[{"pose":{"eye":{"lon":0,"lat":0,"height_m":900},"heading_deg":0,"pitch_deg":5},"until":4}]}"##;
    let asset = r##"{"asset-service":{"service":"ion","asset":7}}"##;
    for (body, at) in [
        (String::new(), "/camera"),
        (
            r##""camera":{"pose":{"eye":{"lon":0,"lat":0,"height_m":900},"heading_deg":0,"pitch_deg":5}}"##.to_owned(),
            "/camera",
        ),
        (format!(r##"{then},"sky":{{"sun":"off"}}"##), "/sky/sun"),
        (
            format!(r##"{then},"look":{{"photo_shade":{{}}}}"##),
            "/look/photo_shade",
        ),
        (
            format!(r##"{then},"layers":[{{"name":"a","kind":"imagery","from":{{"tiles":{{"template":"https://t.example/{{z}}/{{x}}/{{y}}.png","levels":[3,12]}}}}}}]"##),
            "/layers/0/from/tiles/levels/0",
        ),
        (
            format!(r##"{then},"ground":{{"from":{asset},"attribution":"x"}}"##),
            "/ground/attribution",
        ),
        (
            format!(r##"{then},"layers":[{{"name":"a","kind":"imagery","from":{asset}}},{{"name":"b","kind":"imagery","from":{asset}}}]"##),
            "/layers/1",
        ),
        (
            format!(r##"{then},"layers":[{{"name":"a","kind":"tileset","from":{asset},"ground":"kept"}}]"##),
            "/layers/0/ground",
        ),
    ] {
        let comma = if body.is_empty() { "" } else { "," };
        let e = read(&format!(r##"{{"scene":0{comma}{body}}}"##)).expect_err(at);
        assert_eq!(e.path, at, "{e}");
    }
    // And what it can: its sources, a hidden tileset left out.
    let film = read(&format!(
        r##"{{"scene":0,{then},"ground":{{"from":{asset}}},"layers":[{{"name":"a","kind":"tileset","from":{asset},"visible":false}},{{"name":"b","kind":"tileset","from":{asset},"detail":2}}]}}"##
    ))
    .expect("a film");
    let sources = film.sources();
    assert_eq!(
        sources
            .terrain
            .as_ref()
            .and_then(SceneSource::asset)
            .map(|a| a.asset),
        Some(7)
    );
    assert_eq!(sources.imagery, None);
    assert_eq!(sources.tileset.as_ref().map(|t| t.detail), Some(2.0));
}

/// **A film reads every source the model names**: a relief by its
/// `layer.json` or a catalogue entry, an imagery by a template of tiles or a
/// catalogue entry — each handed to the host as the scene says it.
#[test]
fn a_film_reads_its_sources_by_address_and_by_catalogue() {
    let then = r##""camera":{"then":[{"pose":{"eye":{"lon":0,"lat":0,"height_m":900},"heading_deg":0,"pitch_deg":5},"until":4}]}"##;
    let film = read(&format!(
        r##"{{"scene":0,{then},"ground":{{"from":{{"url":"https://t.example/relief/layer.json"}}}},"layers":[{{"name":"a","kind":"imagery","from":{{"tiles":{{"template":"https://t.example/{{z}}/{{x}}/{{y}}.webp","scheme":"geographic","levels":[0,17]}}}}}}]}}"##
    ))
    .expect("a film");
    let sources = film.sources();
    assert_eq!(
        sources.terrain,
        Some(SceneSource::Url(
            "https://t.example/relief/layer.json".to_owned()
        ))
    );
    assert_eq!(
        sources.imagery,
        Some(SceneSource::Tiles {
            template: "https://t.example/{z}/{x}/{y}.webp".to_owned(),
            geographic: true,
            max_level: Some(17),
        })
    );
    let film = read(&format!(
        r##"{{"scene":0,{then},"ground":{{"from":{{"catalogue":"example.relief"}}}},"layers":[{{"name":"a","kind":"imagery","from":{{"catalogue":"example.aerial"}}}}]}}"##
    ))
    .expect("a film");
    let sources = film.sources();
    assert_eq!(
        sources.terrain,
        Some(SceneSource::Catalogue("example.relief".to_owned()))
    );
    assert_eq!(
        sources.imagery,
        Some(SceneSource::Catalogue("example.aerial".to_owned()))
    );
}

/// A host's extension, as far as a film sees it: its manifest.
struct Spans(tuile_extension::Manifest);

impl tuile_extension::Extension for Spans {
    fn manifest(&self) -> &tuile_extension::Manifest {
        &self.0
    }

    fn instance(
        &self,
        _: &mut tuile_extension::Setup<'_>,
    ) -> Result<Box<dyn tuile_extension::Instance>, tuile_extension::Refusal> {
        Err(tuile_extension::Refusal("not drawn here".to_owned()))
    }
}

const WIDTH: &[tuile_extension::ParamDecl] = &[tuile_extension::ParamDecl::number("width")
    .above(0.0)
    .default(&[2.0])
    .over_time()];

fn spans() -> Offered {
    let spans = Spans(tuile_extension::Manifest {
        id: "example.spans".into(),
        version: tuile_extension::Version(1, 0, 0),
        prefix: "spans".into(),
        params: WIDTH.into(),
        geometry: true,
        pass: None,
        scales: false,
    });
    Offered(vec![
        std::sync::Arc::new(spans) as std::sync::Arc<dyn tuile_extension::Extension>
    ])
}

/// A scene's extension layer is made of what the film's host has: a use
/// of it in the passes, its argument taken; refused, at its node, by a
/// host that has it not, and where its argument changes over time.
#[test]
fn a_films_extension_layers_are_made_of_its_hosts() {
    let then = r##""camera":{"then":[{"pose":{"eye":{"lon":0,"lat":0,"height_m":900},"heading_deg":0,"pitch_deg":5},"until":4}]}"##;
    let scene = |width: &str| {
        tuile_scene::from_json(&format!(
            r##"{{"scene":0,{then},"define":{{"spans":{{"extension":{{"id":"example.spans","version":"1"}}}}}},"layers":[{{"name":"lines","kind":"extension","use":"spans","with":{{"width":{width}}}}}]}}"##
        ))
        .expect("a scene")
    };
    let e = SceneFilm::of(&scene("3"), 25.0).expect_err("a host with none");
    assert_eq!(e.path, "/define/spans/extension", "{e}");
    assert!(e.why.contains("none"), "{e}");
    let film = SceneFilm::of_with(&scene("3"), 25.0, &spans()).expect("a film");
    let mut overlays = film.overlays(Look::default());
    let registry = overlays.picture_passes().expect("its uses");
    let [held] = registry.uses() else {
        panic!("one use")
    };
    assert_eq!(held.manifest().id, "example.spans");
    assert_eq!(held.used().with.number("width"), 3.0);
    assert_eq!(overlays.pass_clock(26).shown_s, 1.0);
    let e = SceneFilm::of_with(&scene(r#"{"keys":[[0,1],[4,2]]}"#), 25.0, &spans())
        .expect_err("a width that changes");
    assert_eq!(e.path, "/layers/0/with", "{e}");
    let e = SceneFilm::of_with(&scene("-1"), 25.0, &spans()).expect_err("out of range");
    assert_eq!(e.path, "/layers/0/with", "{e}");
    // A scene with none needs no host's.
    assert!(read(FILM)
        .expect("a film")
        .overlays(Look::default())
        .picture_passes()
        .is_none());
}

mod module_camera {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use tuile_scene::camera::place;
    use tuile_scene::{
        PoseSignal, PoseSignalFactory, SignalFrame, SignalInit, SignalPose, Signals,
    };

    use super::*;

    const DIGEST: &str = "sha256:2b7e9c41d05a8f36e1c4b9a7d3f05e82c6a1b4d9e7f3a05c8b2d6e1f4a9c7b30";

    /// A film of 4 s whose camera is the module `rig`, over a route.
    fn document() -> Document {
        tuile_scene::from_yaml(&format!(
            "scene: 0\n\
             time: {{ at: \"2026-06-21T06:00:00Z\", chapters: {{ end: 4 }} }}\n\
             define:\n  \
               route: {{ line: [[6.20, 45.80, 500], [6.21, 45.80, 600]] }}\n  \
               rig:\n    \
                 module: {{ from: {{ url: \"https://example.org/rig.wasm\" }}, digest: \"{DIGEST}\", implements: pose-signal, params: {{ back_m: number }} }}\n\
             camera:\n  \
               use: rig\n  \
               with: {{ back_m: 400 }}\n  \
               inputs: {{ subject: {{ ref: route }} }}\n  \
               until: end\n"
        ))
        .expect("a scene")
    }

    /// East along the 45.8th parallel, 1000 m up, looking down ahead.
    fn pose_at(shown_s: f64) -> SignalPose {
        let at = |lon: f64, height_m: f64| {
            ecef(tuile_scene::Place {
                lon,
                lat: 45.8,
                height_m,
            })
        };
        let eye = at(6.2 + shown_s * 1e-4, 1000.0);
        let forward = (at(6.21 + shown_s * 1e-4, 500.0) - eye).normalize();
        let radial = eye.normalize();
        let up = (radial - forward * radial.dot(forward)).normalize();
        SignalPose {
            eye_ecef: eye.to_array(),
            forward: forward.to_array(),
            up: up.to_array(),
            fovy_deg: 50.0,
        }
    }

    struct Rig;

    impl PoseSignal for Rig {
        fn at(&self, shown_s: f64) -> Result<SignalFrame, String> {
            let mark = place(DVec3::from_array(pose_at(shown_s).eye_ecef));
            Ok(SignalFrame {
                pose: pose_at(shown_s),
                places: BTreeMap::from([("mark".to_owned(), [mark.lon, mark.lat, 0.0])]),
                at_unix: None,
            })
        }
    }

    struct RigFactory;

    impl PoseSignalFactory for RigFactory {
        fn init(&self, _: &SignalInit) -> Result<Box<dyn PoseSignal>, String> {
            Ok(Box::new(Rig))
        }
    }

    fn hosted() -> Hosted {
        Hosted {
            signals: Signals::default().with(DIGEST, Arc::new(RigFactory)),
            ..Hosted::default()
        }
    }

    /// **A film's camera may be the host's module**: every frame's camera
    /// is the pose the implementation registered under the module's digest
    /// gives at that frame's second.
    #[test]
    fn a_films_cameras_are_the_poses_of_the_hosts_module() {
        let film = SceneFilm::of_hosted(&document(), 25.0, &hosted()).expect("a film");
        let views = film.views(PICTURE).expect("the module's cameras");
        assert_eq!((film.frames(), views.len()), (100, 100));
        for (frame, seen) in (1..).zip(&views) {
            let pose = pose_at(film.shown_s(frame));
            let eye = DVec3::from_array(pose.eye_ecef);
            assert!(
                eye.distance(DVec3::from_array(seen.position)) < 1e-6,
                "frame {frame}"
            );
            let forward = DVec3::from_array(pose.forward);
            assert!(forward.distance(DVec3::from_array(seen.direction)) < 1e-9);
            assert!((seen.fovy_rad - 50f64.to_radians()).abs() < 1e-12);
        }
    }

    /// A module the host has not is refused when the film is made, naming
    /// the camera's node and the digest: never at the first frame baked.
    #[test]
    fn a_module_the_host_has_not_is_refused_before_anything_is_baked() {
        let refused = SceneFilm::of(&document(), 25.0).expect_err("no module offered");
        assert_eq!(refused.path, "/camera");
        assert!(refused.why.contains(DIGEST), "{}", refused.why);
    }
}

mod extension_shapes {
    use std::sync::Arc;

    use tuile_extension::{
        Extension, FrameContext, FrameOut, GeometrySet, Instance, Manifest, Readiness, Refusal,
        Setup, Version,
    };

    use super::*;

    /// An extension that lays one triangle a frame, `frame` metres east of
    /// the eye, and is not ready on frame `late`.
    struct Marker {
        manifest: Manifest,
        late: u32,
    }

    struct Marking(u32);

    impl Extension for Marker {
        fn manifest(&self) -> &Manifest {
            &self.manifest
        }

        fn instance(&self, _: &mut Setup<'_>) -> Result<Box<dyn Instance>, Refusal> {
            Ok(Box::new(Marking(self.late)))
        }
    }

    impl Instance for Marking {
        fn frame(&mut self, cx: &FrameContext<'_>, out: &mut FrameOut<'_>) -> Readiness {
            if cx.clock.frame == self.0 {
                return Readiness::Waiting("its tiles are not in");
            }
            let mesh = OverlayMesh {
                origin_ecef: (cx.camera.eye + DVec3::X * f64::from(cx.clock.frame)).to_array(),
                positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                colors: vec![[1.0; 4]; 3],
                indices: vec![0, 1, 2],
                ..OverlayMesh::default()
            };
            out.geometry.set("marks", GeometrySet::Placed(vec![mesh]));
            Readiness::Ready
        }
    }

    fn offered(late: u32) -> Offered {
        let manifest = Manifest {
            id: "example.marker".into(),
            version: Version(1, 0, 0),
            prefix: "marker".into(),
            params: (&[][..]).into(),
            geometry: true,
            pass: None,
            scales: false,
        };
        Offered(vec![
            Arc::new(Marker { manifest, late }) as Arc<dyn Extension>
        ])
    }

    fn film(late: u32) -> SceneFilm {
        let then = r##""camera":{"then":[{"pose":{"eye":{"lon":0,"lat":0,"height_m":900},"heading_deg":0,"pitch_deg":5},"until":4}]}"##;
        let scene = tuile_scene::from_json(&format!(
            r##"{{"scene":0,{then},"define":{{"marker":{{"extension":{{"id":"example.marker","version":"1"}}}}}},"layers":[{{"name":"marks","kind":"extension","use":"marker"}}]}}"##
        ))
        .expect("a scene");
        SceneFilm::of_with(&scene, 25.0, &offered(late)).expect("a film")
    }

    /// **A film draws an extension's shapes**: what its instance sets on a
    /// frame, from that frame's camera and clock, is among the frame's
    /// overlays.
    #[test]
    fn an_extensions_shapes_are_among_the_frames_overlays() {
        let film = film(0);
        let views = film.views(PICTURE).expect("its cameras");
        let mut overlays = film.overlays(Look::default());
        for frame in [1u32, 2, 50] {
            let seen = views[frame as usize - 1];
            let mut shapes = Vec::new();
            overlays.frame(frame, &OverlayCamera::of(seen, 16.0 / 9.0), &mut shapes);
            assert_eq!(overlays.refused(frame), None);
            let [mesh] = &shapes[..] else {
                panic!("frame {frame}: one shape, not {}", shapes.len())
            };
            let eye = DVec3::from_array(seen.position);
            let east = DVec3::from_array(mesh.origin_ecef) - eye;
            assert!(
                (east - DVec3::X * f64::from(frame)).length() < 1e-6,
                "frame {frame}: {east}"
            );
        }
    }

    /// One that is not ready on a frame fails that frame, naming itself: a
    /// film is exact.
    #[test]
    fn an_extension_not_ready_fails_its_frame() {
        let film = film(3);
        let views = film.views(PICTURE).expect("its cameras");
        let mut overlays = film.overlays(Look::default());
        let mut shapes = Vec::new();
        overlays.frame(3, &OverlayCamera::of(views[2], 16.0 / 9.0), &mut shapes);
        let why = overlays.refused(3).expect("refused");
        assert!(why.contains("example.marker"), "{why}");
    }
}

/// A scene that sets its Sun by hand places the film's one Sun, and its
/// frames are no longer dated for their light: the shot is lit by that Sun
/// from the first picture to the last.
#[test]
fn a_scene_that_sets_its_sun_places_the_films_sun() {
    let then = r##""camera":{"then":[{"pose":{"eye":{"lon":0,"lat":0,"height_m":900},"heading_deg":0,"pitch_deg":5},"until":4}]}"##;
    let placed = read(&format!(
        r##"{{"scene":0,{then},"sky":{{"sun":{{"azimuth_deg":145,"elevation_deg":22.5}},"stars":"off"}}}}"##
    ))
    .expect("a film");
    assert_eq!(placed.sun(), Some((145.0, 22.5)));
    // The light of such a film is its one Sun, not the instant's: the
    // overlay places none of its own.
    let mut overlays = placed.overlays(Look::default());
    assert!(overlays.light(1).is_none());

    // A scene that says nothing of its Sun follows the date, as before.
    let dated = read(&format!(
        r##"{{"scene":0,"time":{{"at":"2026-06-21T09:20:00+02:00"}},{then}}}"##
    ))
    .expect("a film");
    assert_eq!(dated.sun(), None);
    assert!(dated.overlays(Look::default()).light(1).is_some());
}

/// A film follows the air and the grade its scene states, frame by frame:
/// the haze lifts, the exposure opens, and the light of a frame carries
/// the values of its own second rather than the first's.
#[test]
fn a_films_light_follows_the_air_and_the_grade_of_its_second() {
    let then = r##""camera":{"then":[{"pose":{"eye":{"lon":0,"lat":0,"height_m":900},"heading_deg":0,"pitch_deg":5},"until":4}]}"##;
    let film = read(&format!(
        r##"{{"scene":0,"time":{{"at":"2026-06-21T09:20:00+02:00"}},{then},
            "atmosphere":{{"use":"clear","clarity":{{"keys":[[0,0.2],[4,0.95]]}}}},
            "look":{{"exposure_ev":{{"keys":[[0,0],[4,2]]}},
                     "contrast":{{"keys":[[0,1],[4,1.4]]}},
                     "saturation":{{"keys":[[0,1],[4,0.5]]}}}}}}"##
    ))
    .expect("a film");
    let mut overlays = film.overlays(Look::default());
    let first = overlays.light(1).expect("the first frame's light");
    let last = overlays.light(film.frames()).expect("the last frame's light");

    // The air: clarity rises, so the aerosols thin out.
    let (a, b) = (
        first.air.turbidity.expect("the first frame's air"),
        last.air.turbidity.expect("the last frame's air"),
    );
    assert!(b < a, "the haze lifts: {a} then {b}");

    // The grade: the shot opens up, hardens and desaturates.
    assert!(last.grade.exposure_ev.expect("exposure") > first.grade.exposure_ev.expect("exposure"));
    assert!(last.grade.contrast.expect("contrast") > first.grade.contrast.expect("contrast"));
    assert!(last.grade.saturation.expect("saturation") < first.grade.saturation.expect("saturation"));

    // A scene that states one air and one grade states them once: nothing
    // of the frame's own overrides the film's look.
    let steady = read(&format!(
        r##"{{"scene":0,"time":{{"at":"2026-06-21T09:20:00+02:00"}},{then},
            "atmosphere":{{"use":"clear","clarity":0.8}},"look":{{"contrast":1.1}}}}"##
    ))
    .expect("a film");
    let light = steady
        .overlays(Look::default())
        .light(1)
        .expect("a light");
    assert_eq!(light.grade.contrast, None);
}

/// The look a frame is drawn with is the ordered one under the frame's
/// own: a stated exposure replaces the film's, a stated contrast and
/// saturation replace the film's, and what the frame leaves unsaid stays
/// as ordered.
#[test]
fn a_frames_grade_replaces_the_looks_where_it_states_one() {
    let look = Look {
        exposure_ev: 1.0,
        contrast: 1.0,
        saturation: 1.0,
        ..Look::default()
    };
    let mut light = FrameLight::new(Default::default(), Default::default());
    light.grade = crate::FrameGrade {
        exposure_ev: Some(3.0),
        contrast: Some(1.5),
        saturation: Some(0.25),
    };
    let lit = look.clone().lit_by(light);
    assert_eq!(lit.contrast, 1.5);
    assert_eq!(lit.saturation, 0.25);
    // The camera's own offset is added to the stated exposure, not to the
    // film's.
    assert!((lit.exposure_ev - 3.0).abs() < 1e-6);

    // Nothing stated: the look as ordered.
    let plain = look.clone().lit_by(FrameLight::new(Default::default(), Default::default()));
    assert_eq!(plain.contrast, 1.0);
    assert_eq!(plain.saturation, 1.0);
}
