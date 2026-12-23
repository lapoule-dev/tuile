// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Aerial lifts over the globe: a document the session was started with
//! (`--aerialways`, a page's `aerialways`), stood on the ground the viewer
//! draws and drawn as one of its overlay layers.
//!
//! # The ground they stand on
//!
//! `HostFrame::ground_at` answers from the terrain's summary — the highest
//! point of the finest tile known — which keeps a camera out of a mountain
//! and floats a pylon over every valley. A pylon has to stand on the
//! triangles on screen, so with lifts the pump keeps each resident mesh's
//! content (`ContentPump::keep_contents`) and the lifts are stood on
//! `tuile_core::surface::Surface`: where a vertical line meets the finest
//! drawn tile. The surface is brought up to date twice a second at most,
//! and the lifts are stood again when it has changed; a line whose ground
//! is not known yet waits.
//!
//! # When they are made again
//!
//! A rope is a ribbon turned to the eye, at least a pixel and a bit wide at
//! its distance (`tuile_aerialways::mesh`), so the triangles are for one
//! eye. They are made again when the lifts were stood again, or when the eye
//! has moved by a twentieth of its distance to the nearest support: the
//! nearest rope is then off by a twentieth of its width at most, and the
//! rest by less. A still eye costs nothing.

use glam::DVec3;
use tuile_aerialways::{Aerialways, Meshes, Placed, Style, View};
use tuile_core::surface::{Resident, Surface};

/// The overlay layer the lifts are drawn in: a name no host chooses by
/// chance.
pub(crate) const LAYER: &str = "tuile.aerialways";

/// How often the ground under the lifts is looked at again.
const GROUND_PERIOD: std::time::Duration = std::time::Duration::from_millis(500);

/// The share of its distance to the nearest support the eye may move before
/// the lifts are made again for it.
const MOVE_SHARE: f64 = 0.05;
/// And at least this far, metres: under it, nothing a pixel shows changes.
const LEAST_MOVE: f64 = 2.0;

/// A session's lifts: the document, as it stands, and what is on screen.
pub(crate) struct Lifts {
    document: Aerialways,
    surface: Surface,
    /// The surface's version the lifts were last stood on.
    stood_on: Option<u64>,
    looked: Option<web_time::Instant>,
    placed: Placed,
    /// The eye and the pixel the triangles on screen were made for.
    made_for: Option<(DVec3, f64)>,
    meshes: Meshes,
    style: Style,
}

impl Lifts {
    pub(crate) fn new(document: Aerialways) -> Self {
        tracing::info!(
            lines = document.lines.len(),
            skipped = document.skipped,
            "aerialways read"
        );
        Self {
            document,
            surface: Surface::default(),
            stood_on: None,
            looked: None,
            placed: Placed::default(),
            made_for: None,
            meshes: Meshes::default(),
            // The viewer draws no map of the sun: no flat twin to make.
            style: Style::default(),
        }
    }

    /// Brings the lifts up to date for this frame: the ground under them
    /// from what `pump` holds and last drew, and the triangles for `eye`,
    /// whose pixel subtends `pixel_angle`. Sets [`LAYER`] in `layers` when
    /// they changed, and leaves it alone otherwise.
    pub(crate) fn frame(
        &mut self,
        pump: &tuile_wgpu::ContentPump,
        eye: DVec3,
        pixel_angle: f64,
        layers: &mut crate::frame_host::OverlayLayers,
    ) {
        let now = web_time::Instant::now();
        if self
            .looked
            .is_none_or(|at| now.duration_since(at) >= GROUND_PERIOD)
        {
            self.looked = Some(now);
            let drawn: std::collections::HashSet<u64> =
                pump.drawn_tiles().iter().map(|t| t.0).collect();
            self.surface = self.surface.with(
                pump.resident_contents()
                    .map(|(tile, level, content)| Resident {
                        key: tile.0,
                        level,
                        content,
                        // Read off the vertices: a tileset's mesh is resident
                        // here too, and its handle is no terrain tile.
                        rect: None,
                    }),
                &drawn,
            );
        }
        let version = self.surface.version();
        // Stood again while some line still waits for its ground, or when
        // the ground changed under them.
        if self.stood_on != Some(version) {
            self.stood_on = Some(version);
            let surface = &self.surface;
            let placed = self.document.place(&mut |lon, lat| {
                let h = surface.height_at(lon, lat);
                h.level.map(|_| h.height)
            });
            if placed != self.placed {
                self.placed = placed;
                self.made_for = None;
            }
        }
        let moved = self.made_for.is_none_or(|(at, pixel)| {
            let reach = (self.placed.nearest(at) * MOVE_SHARE).max(LEAST_MOVE);
            at.distance(eye) > reach || (pixel - pixel_angle).abs() > pixel * 0.05
        });
        if !moved {
            return;
        }
        self.made_for = Some((eye, pixel_angle));
        self.placed
            .draw(&View { eye, pixel_angle }, &self.style, &mut self.meshes);
        layers.set(LAYER, self.meshes.to_vec());
    }
}

/// Reads a document's text, saying in the log what is wrong with it. The
/// desktop's: a page's options carry the document's text and say what is
/// wrong with it to the page.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read(text: &str, from: &str) -> Option<Aerialways> {
    match Aerialways::from_geojson(text) {
        Ok(document) => Some(document),
        Err(e) => {
            tracing::warn!("the aerialways at {from} are not drawn: {e}");
            None
        }
    }
}
