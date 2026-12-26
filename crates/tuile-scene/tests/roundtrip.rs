// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Properties: a valid document survives both notations unchanged, its
//! canonical form is a fixed point, and both readers read a number alike.

#![allow(clippy::unwrap_used, clippy::panic)]

use proptest::prelude::*;
use tuile_scene::atmosphere::{Haze, Towns};
use tuile_scene::brought::Colour;
use tuile_scene::camera::{Camera, Place, Pose};
use tuile_scene::look::{Auto, Daylight, Exposure, GroundLight, WhiteBalance};
use tuile_scene::sky::{Body, ConstantBody, Direction, Ephemeris, Sun};
use tuile_scene::source::{
    AssetService, Ground, Layer, LayerKind, Provider, Scheme, Tiles, TilesetGround,
};
use tuile_scene::{
    from_json, from_yaml, read, write, Air, At, Atmosphere, Authoring, Degrees, Document, Expr,
    Look, Preset, Sky, Switch, Time,
};

fn expr(lo: f64, hi: f64) -> BoxedStrategy<Expr<f64>> {
    prop_oneof![
        (lo..=hi).prop_map(Expr::constant),
        prop::collection::vec((-100.0f64..10_000.0, lo..=hi), 1..5).prop_map(|mut pairs| {
            pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
            pairs.dedup_by(|a, b| a.0 == b.0);
            Expr::keys(pairs).unwrap()
        }),
    ]
    .boxed()
}

fn degrees() -> BoxedStrategy<Expr<Degrees>> {
    prop_oneof![
        (-720.0f64..720.0).prop_map(|a| Expr::constant(Degrees(a))),
        prop::collection::vec((0.0f64..600.0, -720.0f64..720.0), 1..4).prop_map(|mut pairs| {
            pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
            pairs.dedup_by(|a, b| a.0 == b.0);
            Expr::keys(pairs.into_iter().map(|(t, a)| (t, Degrees(a))).collect()).unwrap()
        }),
    ]
    .boxed()
}

fn direction() -> impl Strategy<Value = Direction> {
    (degrees(), expr(-90.0, 90.0)).prop_map(|(azimuth_deg, elevation_deg)| Direction {
        azimuth_deg,
        elevation_deg,
    })
}

fn sky() -> impl Strategy<Value = Sky> {
    let sun = prop_oneof![
        Just(Sun::Ephemeris(Ephemeris::Real)),
        Just(Sun::Ephemeris(Ephemeris::Off)),
        direction().prop_map(Sun::Fixed),
    ];
    let moon = prop_oneof![Just(Ephemeris::Real), Just(Ephemeris::Off)];
    let stars = prop_oneof![Just(Switch::On), Just(Switch::Off)];
    let body = (direction(), expr(0.0, 100.0), expr(0.01, 180.0), 0usize..2);
    (
        proptest::option::of(sun),
        proptest::option::of(moon),
        proptest::option::of(stars),
        prop::collection::vec(body, 0..3),
    )
        .prop_map(|(sun, moon, stars, bodies)| Sky {
            sun,
            moon,
            stars,
            bodies: bodies
                .into_iter()
                .enumerate()
                .map(|(i, (direction, radiance, size_deg, colour))| {
                    Body::Constant(ConstantBody {
                        name: format!("light-{i}"),
                        direction,
                        radiance,
                        colour: if colour == 0 {
                            Colour::Hex("#fff1dc".to_owned())
                        } else {
                            Colour::Linear([0.9, 0.8, 0.7, 1.0])
                        },
                        size_deg,
                    })
                })
                .collect(),
            backdrop: None,
        })
}

fn haze() -> impl Strategy<Value = Haze> {
    (expr(0.0, 10.0), expr(0.0, 12_000.0)).prop_map(|(density, top_m)| Haze { density, top_m })
}

fn atmosphere() -> impl Strategy<Value = Atmosphere> {
    let switch = || proptest::option::of(prop_oneof![Just(Switch::On), Just(Switch::Off)]);
    let air = (
        proptest::option::of(prop_oneof![Just(Preset::Clear), Just(Preset::Hazy)]),
        proptest::option::of(expr(0.0, 1.0)),
        switch(),
        switch(),
        proptest::option::of(expr(0.0, 10.0)),
        proptest::option::of(haze()),
    )
        .prop_map(
            |(preset, clarity, refraction, aerial_perspective, glow, haze)| {
                Atmosphere::Air(Box::new(Air {
                    preset,
                    clarity,
                    refraction,
                    aerial_perspective,
                    towns: glow.map(|glow| Towns { glow }),
                    haze,
                    ..Air::default()
                }))
            },
        );
    prop_oneof![
        1 => Just(Atmosphere::Off(tuile_scene::atmosphere::Off::Off)),
        4 => air,
    ]
}

fn look() -> impl Strategy<Value = Look> {
    (
        proptest::option::of(prop_oneof![
            Just(Exposure::Auto(Auto::Auto)),
            expr(-10.0, 10.0).prop_map(Exposure::Stops),
        ]),
        proptest::option::of(expr(0.25, 4.0)),
        proptest::option::of(expr(0.0, 4.0)),
        proptest::option::of(prop_oneof![
            Just(WhiteBalance::Daylight(Daylight::Daylight)),
            [0.1f64..4.0, 0.1f64..4.0, 0.1f64..4.0].prop_map(WhiteBalance::Gains),
        ]),
        proptest::option::of(prop_oneof![Just(GroundLight::Lit), Just(GroundLight::Flat)]),
    )
        .prop_map(
            |(exposure_ev, contrast, saturation, white_balance, ground)| Look {
                exposure_ev,
                contrast,
                saturation,
                white_balance,
                ground,
            },
        )
}

fn document() -> impl Strategy<Value = Document> {
    let at = prop_oneof![
        Just("now"),
        Just("2026-06-21T13:05:00Z"),
        Just("2026-12-21T07:45:30.5+01:00"),
    ]
    .prop_map(|text| At::parse(text).unwrap());
    let time = (
        proptest::option::of(at),
        proptest::option::of(prop_oneof![Just(0.0), Just(1.0), 0.0f64..10_000.0]),
    )
        .prop_map(|(at, pace)| Time { at, pace });
    (
        (
            proptest::option::of(time),
            proptest::option::of(sky()),
            proptest::option::of(atmosphere()),
            proptest::option::of(look()),
        ),
        (
            proptest::option::of(ground()),
            proptest::option::of(layers()),
            proptest::option::of(camera()),
            proptest::option::of(authoring()),
        ),
    )
        .prop_map(
            |((time, sky, atmosphere, look), (ground, layers, camera, authoring))| Document {
                time,
                sky,
                atmosphere,
                look,
                ground,
                layers,
                camera,
                authoring,
                ..Document::default()
            },
        )
}

/// An authoring tool's value: any JSON, its numbers doubles.
fn authoring() -> impl Strategy<Value = Authoring> {
    use serde_json::{Number, Value};
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        (-1e12f64..1e12).prop_map(|x| Number::from_f64(x).map_or(Value::Null, Value::Number)),
        "[ -~é]{0,10}".prop_map(Value::String),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            prop::collection::btree_map("[ -~]{0,8}", inner, 0..4)
                .prop_map(|entries| Value::Object(entries.into_iter().collect())),
        ]
    })
    .prop_map(Authoring)
}

fn camera() -> impl Strategy<Value = Camera> {
    (
        -180.0f64..=180.0,
        -90.0f64..=90.0,
        -500.0f64..1e8,
        -360.0f64..=360.0,
        -90.0f64..=90.0,
    )
        .prop_map(|(lon, lat, height_m, heading_deg, pitch_deg)| {
            Camera::Pose(Pose {
                eye: Place { lon, lat, height_m },
                heading_deg,
                pitch_deg,
            })
        })
}

fn catalogue_id() -> impl Strategy<Value = String> {
    "[a-z0-9][a-z0-9._-]{0,20}"
}

fn ground() -> impl Strategy<Value = Ground> {
    (
        prop_oneof![
            Just(Provider::Url(
                "https://tiles.example/terrain/layer.json".to_owned()
            )),
            catalogue_id().prop_map(Provider::Catalogue),
        ],
        proptest::option::of("[A-Za-z0-9._-]{1,12}"),
        proptest::option::of("[ -~]{0,24}"),
    )
        .prop_map(|(from, credential, attribution)| Ground {
            from,
            credential,
            attribution,
        })
}

fn layers() -> impl Strategy<Value = Vec<Layer>> {
    let from = prop_oneof![
        (
            proptest::option::of(prop_oneof![
                Just(Scheme::Webmercator),
                Just(Scheme::Geographic)
            ]),
            proptest::option::of((0u32..=10, 10u32..=30)),
        )
            .prop_map(|(scheme, levels)| Provider::Tiles(Tiles {
                template: "https://tiles.example/{z}/{x}/{y}.webp?v=2".to_owned(),
                scheme,
                levels: levels.map(|(a, b)| [a, b]),
            })),
        catalogue_id().prop_map(Provider::Catalogue),
        asset_service(),
    ];
    let imagery = (
        from,
        proptest::option::of("[A-Za-z0-9._-]{1,12}"),
        proptest::option::of("[ -~]{0,24}"),
    )
        .prop_map(|(from, credential, attribution)| Layer {
            name: String::new(),
            kind: LayerKind::Imagery,
            from,
            credential,
            attribution,
            visible: None,
            detail: None,
            ground: None,
        });
    let tileset = (
        prop_oneof![
            Just(Provider::Url(
                "https://tiles.example/city/tileset.json".to_owned()
            )),
            catalogue_id().prop_map(Provider::Catalogue),
            asset_service(),
        ],
        proptest::option::of(any::<bool>()),
        proptest::option::of(0.01f64..16.0),
        proptest::option::of("[ -~]{0,24}"),
        proptest::option::of(prop_oneof![
            Just(TilesetGround::Replaced),
            Just(TilesetGround::Kept)
        ]),
    )
        .prop_map(|(from, visible, detail, attribution, ground)| Layer {
            name: String::new(),
            kind: LayerKind::Tileset,
            from,
            credential: None,
            attribution,
            visible,
            detail,
            ground,
        });
    prop::collection::vec(prop_oneof![imagery, tileset], 0..5).prop_map(|items| {
        items
            .into_iter()
            .enumerate()
            .map(|(i, layer)| Layer {
                name: format!("layer-{i}"),
                ..layer
            })
            .collect()
    })
}

fn asset_service() -> impl Strategy<Value = Provider> {
    ("[A-Za-z0-9._-]{1,12}", 1u64..=(1 << 53) - 1)
        .prop_map(|(service, asset)| Provider::AssetService(AssetService { service, asset }))
}

proptest! {
    #[test]
    fn a_document_survives_both_notations(document in document()) {
        document.validate().unwrap();
        let canonical = document.to_canonical_json();
        let from_canonical = from_json(&canonical).unwrap();
        prop_assert_eq!(&from_canonical, &document);
        let yaml = document.to_yaml();
        let from_yaml_text = from_yaml(&yaml).unwrap();
        prop_assert_eq!(&from_yaml_text, &document);
        prop_assert_eq!(from_yaml_text.digest(), document.digest());
        // The canonical form is a fixed point.
        prop_assert_eq!(from_canonical.to_canonical_json(), canonical);
    }

    #[test]
    fn keys_stay_between_their_extremes(e in expr(-50.0, 50.0), t in -1_000.0f64..20_000.0) {
        let values: Vec<f64> = match &e {
            Expr::Keys(keys) => keys.pairs().iter().map(|(_, v)| *v).collect(),
            _ => vec![e.at(0.0)],
        };
        let lo = values.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let v = e.at(t);
        prop_assert!(lo - 1e-9 <= v && v <= hi + 1e-9, "{} not in [{}, {}]", v, lo, hi);
    }

    #[test]
    fn a_number_reads_back_from_its_canonical_text(x in any::<f64>().prop_filter("finite", |x| x.is_finite())) {
        let mut text = String::new();
        write::write_number(x, &mut text);
        let read: f64 = text.parse().unwrap();
        prop_assert!(read == x, "{} wrote {}", x, text);
    }

    /// Both readers give one double for one text: JSON's with
    /// `float_roundtrip`, YAML's with Rust's own parser.
    #[test]
    fn both_notations_read_a_number_alike(x in any::<f64>().prop_filter("finite", |x| x.is_finite()), form in 0usize..3) {
        let text = match form {
            0 => format!("{x:e}"),
            1 => format!("{x:.17e}"),
            _ => format!("{x}"),
        };
        let json = read::read_json(&text).unwrap();
        let yaml = read::read_yaml(&text).unwrap();
        prop_assert_eq!(json.as_f64(), yaml.as_f64(), "{}", text);
        prop_assert_eq!(json.as_f64(), text.parse::<f64>().ok(), "{}", text);
    }
}
