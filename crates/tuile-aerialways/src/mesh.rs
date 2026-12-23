// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The lifts as triangles, for an eye.
//!
//! A rope a few centimetres across is under a pixel from a hundred metres
//! away, and a lift seen from a valley away is ropes and nothing else; drawn
//! at its true width it flickers in and out between pixels, then vanishes.
//! So each rope is a **ribbon turned to the eye**, as wide as the rope or as
//! [`Style::min_px`] pixels at its distance, whichever is wider: it reads as
//! a line one pixel and a bit across however far away, and never thinner.
//! Pylons and stations are boxes, lit by their faces' normals, widened the
//! same way so that a pylon far off is still a stroke and not nothing.
//!
//! Everything turned to the eye or widened by its distance is made for one
//! eye, so it is made again when the eye has moved: the host decides how
//! often ([`Placed::draw`] is cheap — no allocation once [`Meshes`] has
//! grown to the lifts' size).
//!
//! # Shadows
//!
//! Pylons and stations project their shadows ([`OverlayShadow::Project`])
//! when [`Style::shadows`] is on, and receive those of the ground. A ribbon
//! turned to the eye would cast a shadow as thin as it is edge-on to the
//! sun, so a rope's shadow is cast by a second ribbon, **laid flat**, as
//! wide as the one drawn and itself invisible: a level band casts a band of
//! its own width on level ground whatever the sun's height. A renderer that
//! draws no shadows (the interactive viewer) is handed no flat ribbon.

use glam::DVec3;
use tuile_overlay::{OverlayBlend, OverlayDepth, OverlayMesh, OverlayShadow};

use crate::input::Role;
use crate::place::{narrow, Placed, Stood};

/// The eye the triangles are made for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    /// ECEF metres.
    pub eye: DVec3,
    /// The angle a pixel subtends at the middle of the picture, radians.
    pub pixel_angle: f64,
}

impl View {
    /// An eye at `eye` whose picture is `height_px` pixels tall over a
    /// vertical field of view of `fovy_rad`.
    pub fn of(eye: DVec3, fovy_rad: f64, height_px: f64) -> Self {
        Self {
            eye,
            pixel_angle: 2.0 * (fovy_rad / 2.0).tan() / height_px.max(1.0),
        }
    }
}

/// How the lifts are drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    /// The least width of a rope, a pylon or a station's side on screen,
    /// pixels.
    pub min_px: f64,
    /// What is further from the eye than this is not drawn, metres.
    pub max_distance: f64,
    /// Whether the lifts cast their shadows: see the module.
    pub shadows: bool,
    /// Whether the stations are drawn, as plain boxes at the lines' ends.
    pub stations: bool,
    /// Display-linear RGB and alpha, **not** premultiplied: the rope's, the
    /// pylons' and the stations'.
    pub rope: [f32; 4],
    pub pylon: [f32; 4],
    pub station: [f32; 4],
}

impl Default for Style {
    fn default() -> Self {
        Self {
            min_px: 1.25,
            max_distance: 60_000.0,
            shadows: false,
            stations: true,
            // Steel in shade, a little see-through where widened past
            // its true width.
            rope: [0.09, 0.09, 0.1, 0.9],
            pylon: [0.5, 0.51, 0.53, 1.0],
            station: [0.62, 0.6, 0.57, 1.0],
        }
    }
}

fn premultiplied(c: [f32; 4]) -> [f32; 4] {
    [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]]
}

/// The meshes the lifts are drawn with, kept from one frame to the next so
/// that their buffers are reused.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Meshes {
    /// The ropes, turned to the eye: translucent, unlit.
    pub ropes: OverlayMesh,
    /// The ropes' shadows: flat ribbons, invisible, that project. Empty
    /// without [`Style::shadows`].
    pub rope_shadows: OverlayMesh,
    /// Pylons and stations: opaque, lit.
    pub structures: OverlayMesh,
}

impl Meshes {
    /// The meshes that have triangles, structures first (opaque before
    /// translucent, as a renderer draws them anyway).
    pub fn iter(&self) -> impl Iterator<Item = &OverlayMesh> {
        [&self.structures, &self.ropes, &self.rope_shadows]
            .into_iter()
            .filter(|m| !m.indices.is_empty())
    }

    /// [`Self::iter`], owned: what a host hands a renderer that keeps them.
    pub fn to_vec(&self) -> Vec<OverlayMesh> {
        self.iter().cloned().collect()
    }

    fn clear(&mut self, origin: DVec3, style: &Style) {
        let origin = origin.to_array();
        for mesh in [
            &mut self.ropes,
            &mut self.rope_shadows,
            &mut self.structures,
        ] {
            mesh.origin_ecef = origin;
            mesh.positions.clear();
            mesh.colors.clear();
            mesh.normals.clear();
            mesh.indices.clear();
            mesh.depth = OverlayDepth::Terrain;
        }
        self.ropes.blend = OverlayBlend::Translucent;
        self.ropes.shadow = if style.shadows {
            OverlayShadow::Receive
        } else {
            OverlayShadow::None
        };
        self.rope_shadows.blend = OverlayBlend::Translucent;
        self.rope_shadows.shadow = OverlayShadow::Project;
        self.structures.blend = OverlayBlend::Opaque;
        self.structures.shadow = if style.shadows {
            OverlayShadow::ProjectAndReceive
        } else {
            OverlayShadow::None
        };
    }
}

/// Appends a box: its four bottom corners and four top corners, each ring
/// going round the same way. Each side and the top has its own normal,
/// turned away from the box's middle; the bottom is under the ground and
/// left out.
fn push_box(mesh: &mut OverlayMesh, bottom: [DVec3; 4], top: [DVec3; 4], color: [f32; 4]) {
    let middle = (bottom.iter().sum::<DVec3>() + top.iter().sum::<DVec3>()) / 8.0;
    let mut face = |corners: [DVec3; 4]| {
        let centre = corners.iter().sum::<DVec3>() / 4.0;
        let mut normal = (corners[1] - corners[0])
            .cross(corners[2] - corners[0])
            .normalize_or_zero();
        if normal.dot(centre - middle) < 0.0 {
            normal = -normal;
        }
        let base = mesh.positions.len() as u32;
        for c in corners {
            mesh.positions.push(narrow(c));
            mesh.normals.push(narrow(normal));
            mesh.colors.push(color);
        }
        mesh.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    };
    for i in 0..4 {
        let j = (i + 1) % 4;
        face([bottom[i], bottom[j], top[j], top[i]]);
    }
    face(top);
}

/// The four corners of a rectangle about `centre`, `along` and `across`
/// half-lengths out, going round.
fn ring(centre: DVec3, s: &Stood, half_along: f64, half_across: f64) -> [DVec3; 4] {
    let (a, c) = (s.along * half_along, s.across * half_across);
    [
        centre + a + c,
        centre + a - c,
        centre - a - c,
        centre - a + c,
    ]
}

impl Placed {
    /// Makes the lifts' triangles for `view` into `out`, emptied first.
    pub fn draw(&self, view: &View, style: &Style, out: &mut Meshes) {
        out.clear(self.origin, style);
        let eye = view.eye - self.origin;
        // Half the least width, a metre of distance away.
        let least = 0.5 * style.min_px * view.pixel_angle;
        let far = style.max_distance;
        let (pylon, station) = (premultiplied(style.pylon), premultiplied(style.station));
        for line in &self.lines {
            let build = &line.build;
            for s in &line.supports {
                if s.ground.distance(eye) > far + build.station[0] {
                    continue;
                }
                let widened = |half: f64, at: DVec3| half.max(least * at.distance(eye));
                match s.role {
                    Role::Pylon => {
                        let head = s.top + s.up * 0.6;
                        let (foot, top) = (
                            widened(build.pylon_foot, s.foot),
                            widened(build.pylon_head, head),
                        );
                        push_box(
                            &mut out.structures,
                            ring(s.foot, s, foot, foot),
                            ring(head, s, top, top),
                            pylon,
                        );
                        if build.strand_spacing > 0.0 {
                            // The cross-arm the ropes hang from.
                            let half = build.strand_spacing / 2.0 + top.max(0.8);
                            let thick = widened(0.35, s.top);
                            let centre = s.top + s.up * 0.2;
                            push_box(
                                &mut out.structures,
                                ring(centre - s.up * thick, s, thick, half),
                                ring(centre + s.up * thick, s, thick, half),
                                pylon,
                            );
                        }
                    }
                    Role::Station if style.stations => {
                        let [length, width, height] = build.station;
                        let (l, w) = (
                            widened(length / 2.0, s.ground),
                            widened(width / 2.0, s.ground),
                        );
                        push_box(
                            &mut out.structures,
                            ring(s.foot, s, l, w),
                            ring(s.ground + s.up * height, s, l, w),
                            station,
                        );
                    }
                    Role::Station => {}
                }
            }
            for rope in &line.ropes {
                if rope.centre.distance(eye) - rope.radius > far {
                    continue;
                }
                let points = &self.points[rope.first as usize..(rope.first + rope.count) as usize];
                self.ribbon(
                    points,
                    f64::from(rope.diameter) / 2.0,
                    least,
                    eye,
                    style,
                    out,
                );
            }
        }
    }

    /// One rope span as a ribbon turned to `eye`, and its flat twin for the
    /// shadow.
    fn ribbon(
        &self,
        points: &[DVec3],
        half: f64,
        least: f64,
        eye: DVec3,
        style: &Style,
        out: &mut Meshes,
    ) {
        let color = premultiplied(style.rope);
        let last = points.len() - 1;
        let base = out.ropes.positions.len() as u32;
        let shadow_base = out.rope_shadows.positions.len() as u32;
        for (k, &p) in points.iter().enumerate() {
            let tangent =
                (points[(k + 1).min(last)] - points[k.saturating_sub(1)]).normalize_or_zero();
            let to_eye = eye - p;
            let up = (self.origin + p).normalize_or_zero();
            let width = half.max(least * to_eye.length());
            let side = tangent
                .cross(to_eye)
                .normalize_or(tangent.cross(up).normalize_or_zero())
                * width;
            for edge in [p - side, p + side] {
                out.ropes.positions.push(narrow(edge));
                out.ropes.colors.push(color);
            }
            if style.shadows {
                let flat = tangent.cross(up).normalize_or_zero() * width;
                for edge in [p - flat, p + flat] {
                    out.rope_shadows.positions.push(narrow(edge));
                    out.rope_shadows.colors.push([0.0; 4]);
                }
            }
        }
        for k in 0..last as u32 {
            let v = base + 2 * k;
            out.ropes
                .indices
                .extend_from_slice(&[v, v + 1, v + 2, v + 2, v + 1, v + 3]);
            if style.shadows {
                let v = shadow_base + 2 * k;
                out.rope_shadows
                    .indices
                    .extend_from_slice(&[v, v + 1, v + 2, v + 2, v + 1, v + 3]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Aerialways;
    use serde_json::json;

    fn placed() -> Placed {
        Aerialways::from_value(&json!({
            "type": "Feature",
            "properties": { "aerialway": "gondola" },
            "geometry": { "type": "LineString",
                          "coordinates": [[6.0, 45.0, 1000.0], [6.0, 45.003, 1100.0],
                                          [6.0, 45.006, 1200.0]] }
        }))
        .expect("a lift")
        .place(&mut |_, _| None)
    }

    fn eye_at(placed: &Placed, metres_east: f64) -> DVec3 {
        let pylon = placed.lines[0].supports[1];
        placed.ecef(pylon.top + pylon.across * metres_east)
    }

    fn rope_width(meshes: &Meshes, vertex: usize) -> f64 {
        let a = glam::Vec3::from_array(meshes.ropes.positions[2 * vertex]);
        let b = glam::Vec3::from_array(meshes.ropes.positions[2 * vertex + 1]);
        f64::from(a.distance(b))
    }

    #[test]
    fn every_mesh_made_is_whole() {
        let placed = placed();
        let mut meshes = Meshes::default();
        let style = Style {
            shadows: true,
            ..Style::default()
        };
        placed.draw(
            &View::of(eye_at(&placed, 500.0), 0.8, 1080.0),
            &style,
            &mut meshes,
        );
        assert_eq!(meshes.iter().count(), 3);
        for mesh in meshes.iter() {
            assert_eq!(mesh.fault(), None);
        }
        assert_eq!(
            meshes.structures.normals.len(),
            meshes.structures.positions.len()
        );
        assert_eq!(meshes.structures.shadow, OverlayShadow::ProjectAndReceive);
        assert_eq!(meshes.rope_shadows.shadow, OverlayShadow::Project);
        assert!(meshes.rope_shadows.colors.iter().all(|c| *c == [0.0; 4]));
        // Two ropes (a loop's two strands) over two spans.
        assert_eq!(
            meshes.ropes.positions.len(),
            meshes.rope_shadows.positions.len()
        );
    }

    /// Up close a rope is its own width; far off it is the least width on
    /// screen, which grows with the distance.
    #[test]
    fn a_rope_is_never_thinner_than_the_least_width_on_screen() {
        let placed = placed();
        let mut meshes = Meshes::default();
        let style = Style::default();
        let view = View::of(eye_at(&placed, 2.0), 0.8, 1080.0);
        placed.draw(&view, &style, &mut meshes);
        // The rope's first sample is at the first station, about 330 m from
        // a pylon's top: widened to the least width there.
        let near_pylon_vertex = 0;
        let width = rope_width(&meshes, near_pylon_vertex);
        let distance = placed
            .ecef(DVec3::from_array(meshes.ropes.positions[0].map(f64::from)))
            .distance(view.eye);
        let least = style.min_px * view.pixel_angle * distance;
        assert!(
            (width - least).abs() < 0.01 * least + 1e-4,
            "{width} {least}"
        );
        // Ten kilometres away, the same rope is wider in metres: the same
        // pixels.
        let far = View::of(eye_at(&placed, 10_000.0), 0.8, 1080.0);
        placed.draw(&far, &style, &mut meshes);
        assert!(rope_width(&meshes, near_pylon_vertex) > 5.0 * width);
    }

    #[test]
    fn up_close_a_rope_is_as_wide_as_it_is() {
        let placed = placed();
        let mut meshes = Meshes::default();
        // A pixel so small nothing is widened.
        let view = View {
            eye: eye_at(&placed, 3.0),
            pixel_angle: 1e-9,
        };
        placed.draw(&view, &Style::default(), &mut meshes);
        let width = rope_width(&meshes, 0);
        assert!((width - 0.05).abs() < 1e-4, "{width}");
    }

    /// The ribbon is turned to the eye: across it is square to the line of
    /// sight.
    #[test]
    fn a_rope_faces_the_eye() {
        let placed = placed();
        let mut meshes = Meshes::default();
        let view = View::of(eye_at(&placed, 800.0), 0.8, 1080.0);
        placed.draw(&view, &Style::default(), &mut meshes);
        let eye = view.eye - placed.origin;
        for k in [0usize, 5, 10] {
            let a = DVec3::from_array(meshes.ropes.positions[2 * k].map(f64::from));
            let b = DVec3::from_array(meshes.ropes.positions[2 * k + 1].map(f64::from));
            let side = (b - a).normalize();
            let sight = (eye - (a + b) * 0.5).normalize();
            assert!(side.dot(sight).abs() < 1e-3, "{k}");
        }
    }

    #[test]
    fn what_is_past_the_furthest_distance_is_not_drawn() {
        let placed = placed();
        let mut meshes = Meshes::default();
        let style = Style {
            max_distance: 1_000.0,
            ..Style::default()
        };
        placed.draw(
            &View::of(eye_at(&placed, 50_000.0), 0.8, 1080.0),
            &style,
            &mut meshes,
        );
        assert_eq!(meshes.iter().count(), 0);
    }

    #[test]
    fn without_shadows_nothing_projects_and_no_flat_ribbon_is_made() {
        let placed = placed();
        let mut meshes = Meshes::default();
        placed.draw(
            &View::of(eye_at(&placed, 500.0), 0.8, 1080.0),
            &Style::default(),
            &mut meshes,
        );
        assert!(meshes.rope_shadows.indices.is_empty());
        assert_eq!(meshes.structures.shadow, OverlayShadow::None);
        assert_eq!(meshes.iter().count(), 2);
    }

    /// Drawn again for another eye, the meshes keep their buffers: what a
    /// host that draws every frame pays is the arithmetic.
    #[test]
    fn drawing_again_reuses_the_buffers() {
        let placed = placed();
        let mut meshes = Meshes::default();
        let style = Style::default();
        placed.draw(
            &View::of(eye_at(&placed, 500.0), 0.8, 1080.0),
            &style,
            &mut meshes,
        );
        let (capacity, len) = (
            meshes.ropes.positions.capacity(),
            meshes.ropes.positions.len(),
        );
        placed.draw(
            &View::of(eye_at(&placed, 700.0), 0.8, 1080.0),
            &style,
            &mut meshes,
        );
        assert_eq!(meshes.ropes.positions.len(), len);
        assert_eq!(meshes.ropes.positions.capacity(), capacity);
    }
}
