// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

pub mod budget_board;
pub mod budget_text;
mod credits;
mod nav;
mod panel;
pub mod reservoir;
mod spinner;
#[cfg(feature = "statusbar")]
mod statusbar;

pub use budget_board::{Drawing, Layer};
pub use credits::{BarLayout, CreditBar};
pub use nav::{NavWidget, Part};
pub use panel::{Panel, PanelLayout, BACKGROUND as PANEL_BACKGROUND};
pub use spinner::{Spinner, SPOKES};
// Text is `tuile-text`'s: re-exported, as what the widgets' labels are made of.
pub use tuile_text::{Fitted, Font, Mask};

/// A 2-D vertex in **pixel** coordinates, with a straight (non-premultiplied)
/// RGBA colour.
///
/// The origin is the top-left of the viewport and y grows downward — the
/// convention every windowing system reports cursors in, so hit-testing and
/// drawing share one space with no flip in between.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vertex {
    pub position: [f32; 2],
    pub color: [f32; 4],
}

impl Vertex {
    pub fn new(x: f64, y: f64, color: [f32; 4]) -> Self {
        Self {
            position: [x as f32, y as f32],
            color,
        }
    }
}

/// A mask placed on screen: its top-left corner in pixels (origin top-left,
/// y down, as [`Vertex`]), drawn one mask pixel to one screen pixel,
/// in a straight RGBA colour whose alpha the coverage multiplies.
#[derive(Debug, Clone, PartialEq)]
pub struct Label {
    pub mask: Mask,
    pub position: [f32; 2],
    pub color: [f32; 4],
}

/// Triangles to draw, in submission order. Later triangles paint over earlier
/// ones; nothing is depth-tested.
pub type Mesh = Vec<Vertex>;

#[cfg(feature = "statusbar")]
pub use statusbar::StatusBar;
