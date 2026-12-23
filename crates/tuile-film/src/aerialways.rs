// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Aerial lifts in a film: a [`tuile_aerialways`] document as the frame's
//! overlays, stood on the ground the frame draws.
//!
//! [`Lifts`] is an [`Overlays`]: a film of lifts alone renders with it, and
//! a host with overlays of its own hands each frame's [`Overlays::ground`]
//! and [`Overlays::frame`] on to it beside its own.
//!
//! Each frame the lifts are stood on that frame's ground ([`Ground`]: its
//! tiles as drawn, stitched), so that a pylon's foot meets the triangles on
//! screen whatever their level of detail, and made for that frame's camera
//! — a rope at least [`Style::min_px`] pixels wide at the film's own
//! picture size (the baked viewport), turned to the cyclopean eye of a
//! stereo pair as every film overlay is. With [`Style::shadows`], pylons
//! and stations project their shadows, and a flat twin of each rope
//! projects the rope's: what the film's shadow pass draws exactly, for
//! shapes too thin for the sun's map.

use tuile_aerialways::{Aerialways, Meshes, Placed, Style, View};

use crate::ground::Ground;
use crate::{OverlayCamera, OverlayMesh, Overlays};

/// A document's lifts, as a film's overlays.
#[derive(Debug, Clone)]
pub struct Lifts {
    document: Aerialways,
    style: Style,
    placed: Placed,
    meshes: Meshes,
}

impl Lifts {
    pub fn new(document: Aerialways, style: Style) -> Self {
        Self {
            document,
            style,
            placed: Placed::default(),
            meshes: Meshes::default(),
        }
    }

    /// The lifts as stood on the last ground told.
    pub fn placed(&self) -> &Placed {
        &self.placed
    }
}

impl Overlays for Lifts {
    fn wants_ground(&self, _: u32) -> bool {
        true
    }

    fn ground(&mut self, _: u32, ground: &Ground) {
        self.placed = self
            .document
            .place(&mut |lon, lat| ground.height_at(lon, lat));
    }

    fn frame(&mut self, _: u32, camera: &OverlayCamera, out: &mut Vec<OverlayMesh>) {
        let view = View::of(
            camera.camera.eye,
            camera.view.fovy_rad,
            camera.view.viewport_px[1],
        );
        self.placed.draw(&view, &self.style, &mut self.meshes);
        out.extend(self.meshes.iter().cloned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BakedView;
    use glam::DVec3;
    use tuile_core::geo::{geodetic_to_ecef, Geodetic};

    fn document() -> Aerialways {
        Aerialways::from_geojson(
            r#"{ "type": "Feature", "properties": { "aerialway": "chair_lift" },
                 "geometry": { "type": "LineString",
                               "coordinates": [[6.0, 45.0, 1000.0], [6.0, 45.002, 1100.0],
                                               [6.0, 45.004, 1200.0]] } }"#,
        )
        .expect("a lift")
    }

    fn camera() -> OverlayCamera {
        let at = geodetic_to_ecef(Geodetic {
            lon: 6.01_f64.to_radians(),
            lat: 45.002_f64.to_radians(),
            height: 1_600.0,
        });
        let target = geodetic_to_ecef(Geodetic {
            lon: 6.0_f64.to_radians(),
            lat: 45.002_f64.to_radians(),
            height: 1_100.0,
        });
        let direction = (target - at).normalize();
        let up = at.normalize();
        OverlayCamera::of(
            BakedView {
                position: at.to_array(),
                direction: direction.to_array(),
                up: (up - direction * up.dot(direction)).normalize().to_array(),
                viewport_px: [1920.0, 1080.0],
                fovy_rad: 0.7,
            },
            16.0 / 9.0,
        )
    }

    /// The document gives every height here, so the empty ground of a frame
    /// with no tile stands them all, and every frame draws them.
    #[test]
    fn a_frame_draws_the_lifts_for_its_camera() {
        let mut lifts = Lifts::new(
            document(),
            Style {
                shadows: true,
                ..Style::default()
            },
        );
        assert!(lifts.wants_ground(0));
        lifts.ground(0, &Ground::default());
        assert_eq!(lifts.placed().lines.len(), 1);
        let mut out = Vec::new();
        lifts.frame(0, &camera(), &mut out);
        assert_eq!(out.len(), 3, "structures, ropes and the ropes' shadows");
        assert!(out.iter().all(|m| m.fault().is_none()));
        let eye = DVec3::from_array(camera().view.position);
        assert!(eye.distance(DVec3::from_array(out[0].origin_ecef)) < 2_000.0);
    }

    /// Where the ground is not known, nothing is stood: a line waits rather
    /// than floats.
    #[test]
    fn a_lift_on_ground_not_drawn_waits() {
        let doc = Aerialways::from_geojson(
            r#"{ "type": "Feature", "properties": { "aerialway": "gondola" },
                 "geometry": { "type": "LineString",
                               "coordinates": [[6.0, 45.0], [6.0, 45.004]] } }"#,
        )
        .expect("a lift");
        let mut lifts = Lifts::new(doc, Style::default());
        lifts.ground(0, &Ground::default());
        assert_eq!(lifts.placed().waiting, 1);
        let mut out = Vec::new();
        lifts.frame(0, &camera(), &mut out);
        assert!(out.is_empty());
    }
}
