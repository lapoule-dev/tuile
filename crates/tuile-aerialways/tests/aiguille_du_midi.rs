// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The lifts over the Aiguille du Midi, Chamonix, as a map database has them
//! (`fixtures/aiguille-du-midi.geojson`: OpenStreetMap, ODbL): read, stood
//! on a ground and drawn.

use glam::DVec3;
use tuile_aerialways::{Aerialways, Kind, Meshes, Role, Style, View};
use tuile_core::geo::ecef_to_geodetic;

const DOCUMENT: &str = include_str!("fixtures/aiguille-du-midi.geojson");

fn document() -> Aerialways {
    Aerialways::from_geojson(DOCUMENT).expect("the fixture reads")
}

fn line<'a>(doc: &'a Aerialways, name: &str) -> &'a tuile_aerialways::Line {
    doc.lines
        .iter()
        .find(|l| l.name.as_deref() == Some(name))
        .expect("a lift of that name")
}

#[test]
fn the_lifts_of_the_valley_are_read() {
    let doc = document();
    // The magic carpet and the old pylon (a building) are not lifts in the
    // air; the pylon Points are pylons, not lines.
    assert_eq!(doc.lines.len(), 8);
    let kinds: Vec<Kind> = doc.lines.iter().map(|l| l.kind).collect();
    assert_eq!(
        kinds.iter().filter(|k| **k == Kind::CableCar).count(),
        4,
        "{kinds:?}"
    );
    assert!(kinds.contains(&Kind::Gondola));
    assert!(kinds.contains(&Kind::DragLift));
    assert!(kinds.contains(&Kind::Goods));
    assert_eq!(doc.skipped, 2);
}

/// The upper section is one span, from the Plan de l'Aiguille to the
/// summit; the lower one has its pylons where the map marks them.
#[test]
fn the_two_sections_of_the_aiguille_du_midi() {
    let doc = document();
    let upper = line(&doc, "TPH Aiguille du Midi");
    assert_eq!(upper.supports.len(), 2);
    assert!(upper.supports.iter().all(|s| s.role == Role::Station));
    let lower = line(&doc, "TPH Plan de l'Aiguille");
    let pylons = lower
        .supports
        .iter()
        .filter(|s| s.role == Role::Pylon)
        .count();
    assert!((1..=4).contains(&pylons), "{pylons}");
    assert_eq!(lower.supports[0].role, Role::Station);
    assert_eq!(lower.supports.last().map(|s| s.role), Some(Role::Station));
}

/// A rough relief for the valley: Chamonix at 1035 m, rising 2.8 km toward
/// the summit, 4 km south-west. Enough to stand the lifts on a slope.
fn relief(_lon: f64, lat: f64) -> Option<f64> {
    let lat = lat.to_degrees();
    let toward_summit = ((45.9237 - lat) * 111_000.0).max(0.0);
    Some((1_035.0 + toward_summit * 0.7).min(3_842.0) + 50.0)
}

#[test]
fn every_lift_is_stood_and_drawn() {
    let doc = document();
    let placed = doc.place(&mut relief);
    assert_eq!(placed.waiting, 0);
    assert_eq!(placed.lines.len(), doc.lines.len());
    // Every pylon's top over its ground by its height.
    for line in &placed.lines {
        for s in &line.supports {
            let ground = ecef_to_geodetic(placed.ecef(s.ground)).height;
            let top = ecef_to_geodetic(placed.ecef(s.top)).height;
            assert!(top > ground, "{:?}", line.name);
        }
    }
    // From over the valley, every lift is drawn and every mesh is whole.
    let upper = placed
        .lines
        .iter()
        .find(|l| l.name.as_deref() == Some("TPH Aiguille du Midi"))
        .expect("upper section");
    let eye = placed.ecef(upper.supports[0].top) + DVec3::new(0.0, 2_000.0, 500.0);
    let mut meshes = Meshes::default();
    let style = Style {
        shadows: true,
        ..Style::default()
    };
    placed.draw(&View::of(eye, 0.7, 1920.0), &style, &mut meshes);
    assert_eq!(meshes.iter().count(), 3);
    for mesh in meshes.iter() {
        assert_eq!(mesh.fault(), None);
    }
    // The single span hangs: its lowest sample is well under the straight
    // line between the two stations.
    let rope = upper.ropes[0];
    let points = &placed.points[rope.first as usize..(rope.first + rope.count) as usize];
    let (first, last) = (points[0], points[points.len() - 1]);
    let middle = points[points.len() / 2];
    let chord = (first + last) * 0.5;
    let up = placed.ecef(chord).normalize();
    let below = (chord - middle).dot(up);
    assert!(below > 50.0, "{below}");
}
